//! The reconciling job, one turn at a time, as each replica's server takes it: which budget a
//! turn claims, when, and what its pass makes of that budget's charges and of whether it is still
//! due or still counting its window's past. A test that needs the state a race leaves behind (a reservation priced before a price change it committed after, a charge
//! left at its estimate) makes the race run one way every time: it holds a row the other call
//! must take, waits until Postgres shows that call waiting on it, acts, then lets the call go.

use std::time::Duration;

use serde_json::json;
use sqlx::PgPool;
use tidegate_domain::access::Caller;
use tidegate_domain::errors::RemovePriceError;
use tidegate_domain::model::{BudgetState, BudgetStatus, KeyRole, Reservation, ReserveRequest};
use tidegate_store::clock::Clock;
use tidegate_store::ledger::{AUDIT_AFTER_MS, CLOCK_SKEW_MS, LEASE_MS, SETTLE_MS, reconcile_next};
use tidegate_store::pool::{self, DatabaseConfig};
use tidegate_store::tenants::Tenant;
use tokio::task::JoinSet;

use crate::store_ledger_fixture::{
    DAY, HOUR, Org, allowed, charges_off_their_lines, create_key, deadlocks_once_closed, decode,
    hold_spend, list_prices, observe_once_closed, october, spend_off_its_charges,
    wait_for_a_lock_wait,
};

/// What a pass did, as the job's turn reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pass {
    pub added: u64,
    pub corrected: u64,
    pub skipped: u64,
    pub raced: bool,
}

/// The job's next turn on `pool`: the budget it claimed and what its pass did, or why the pass
/// failed. `None` if no budget needs passes.
pub async fn next_turn(pool: &PgPool, clock: &Clock) -> Option<(String, Result<Pass, String>)> {
    let turn = reconcile_next(pool, clock)
        .await
        .unwrap_or_else(|error| panic!("the job couldn't claim a budget: {error:?}"))?;
    let pass = turn
        .outcome
        .map(|outcome| Pass {
            added: outcome.added,
            corrected: outcome.corrected,
            skipped: outcome.skipped,
            raced: outcome.raced,
        })
        .map_err(|error| format!("{error:?}"));
    Some((turn.budget.as_str().to_owned(), pass))
}

/// A tenant at 09:00 on October 1, with meters `tokens` and `calls`, tokens priced at a
/// micro-dollar each from midnight, and a manager key, which also spends.
pub struct Books {
    pub org: Org,
    pub manager: Caller,
    pub clock: Clock,
}

impl Books {
    pub async fn new() -> Self {
        let org = Org::new(october() + 9 * HOUR).await;
        let manager = create_key(&org.tenant(), "manager", KeyRole::Manager, None, None).await;
        let clock = Clock::new(org.clock.clone());
        let books = Self {
            org,
            manager,
            clock,
        };
        for meter in ["tokens", "calls"] {
            let definition = decode(json!({ "id": meter, "vendor": "acme", "vendorMeter": meter }));
            allowed(
                books
                    .tenant()
                    .define_meter(&books.manager, &definition)
                    .await,
            )
            .unwrap();
        }
        books.price("tokens", october(), 1).await;
        books
    }

    pub fn tenant(&self) -> Tenant<'_> {
        self.org.tenant()
    }

    pub fn pool(&self) -> &PgPool {
        &self.org.database.pool
    }

    /// Defines a budget, with no labels, no split, and a day-long window anchored at October 1.
    async fn define(&self, id: &str, meters: &[&str], unit: &str) -> BudgetState {
        let definition = decode(json!({
            "id": id,
            "meters": meters,
            "unit": unit,
            "limit": 1_000_000_000,
            "labels": {},
            "splitBy": [],
            "window": {
                "length": { "_tag": "Duration", "milliseconds": DAY },
                "anchor": october(),
            },
        }));
        allowed(
            self.tenant()
                .define_budget(&self.manager, &definition)
                .await,
        )
        .unwrap_or_else(|error| panic!("defining {id}: {error:?}"))
    }

    /// Defines a budget on one meter, in its units.
    pub async fn units(&self, id: &str, meter: &str) -> BudgetState {
        self.define(id, &[meter], "units").await
    }

    /// Defines a budget on `meters`, in micro-dollars.
    pub async fn dollars(&self, id: &str, meters: &[&str]) -> BudgetState {
        self.define(id, meters, "microdollars").await
    }

    /// Sets a meter's price, a unit for `microdollars`, from `starts_at`.
    pub async fn price(&self, meter: &str, starts_at: i64, microdollars: u64) {
        let price = decode(json!({
            "meter": meter, "startsAt": starts_at, "microdollars": microdollars, "units": 1,
        }));
        allowed(self.tenant().set_price(&self.manager, &price).await)
            .unwrap_or_else(|error| panic!("setting {meter}'s price: {error:?}"));
    }

    /// Removes a meter's price.
    pub async fn unprice(&self, meter: &str, starts_at: i64) {
        allowed(
            self.tenant()
                .remove_price(
                    &self.manager,
                    &decode(json!(meter)),
                    decode(json!(starts_at)),
                )
                .await,
        )
        .unwrap_or_else(|error| panic!("removing {meter}'s price: {error:?}"));
    }

    /// A reservation of `quantity` of `meter`, with no labels.
    pub fn request(id: &str, meter: &str, quantity: u64) -> ReserveRequest {
        decode(json!({ "id": id, "quantities": { meter: quantity }, "labels": {} }))
    }

    /// Reserves `quantity` of `meter`, which every budget allows.
    pub async fn reserve(&self, id: &str, meter: &str, quantity: u64) -> Reservation {
        let request = Self::request(id, meter, quantity);
        allowed(self.tenant().reserve(&self.manager, &request).await)
            .unwrap_or_else(|error| panic!("reserving {id}: {error:?}"))
    }

    /// Settles a reservation at `quantity` of `meter`.
    pub async fn settle(&self, id: &str, meter: &str, quantity: u64) {
        let request = decode(json!({ "id": id, "quantities": { meter: quantity } }));
        allowed(self.tenant().settle(&self.manager, &request).await)
            .unwrap_or_else(|error| panic!("settling {id}: {error:?}"));
    }

    pub async fn set_status(&self, id: &str, status: BudgetStatus) {
        allowed(
            self.tenant()
                .set_budget_status(&self.manager, &decode(json!(id)), status)
                .await,
        )
        .unwrap_or_else(|error| panic!("setting {id}'s status: {error:?}"));
    }

    /// What a budget has spent in its current window, over all its splits.
    pub async fn spent(&self, id: &str) -> u64 {
        allowed(
            self.tenant()
                .budget(&self.manager, &decode(json!(id)))
                .await,
        )
        .unwrap_or_else(|error| panic!("reading {id}: {error:?}"))
        .spend
        .iter()
        .map(|spend| spend.quantity)
        .sum()
    }

    /// The job's next turn, `SETTLE_MS` after the last, so each claim has a time of its own and
    /// every change before it has settled.
    pub async fn turn(&self) -> (String, Pass) {
        self.org.clock.advance(SETTLE_MS);
        let (budget, pass) = next_turn(self.pool(), &self.clock)
            .await
            .expect("a budget needs passes");
        let pass = pass.unwrap_or_else(|error| panic!("the pass over {budget} failed: {error}"));
        (budget, pass)
    }

    /// Asserts that the job, `SETTLE_MS` after its last turn, finds no budget that needs a pass.
    pub async fn assert_idle(&self) {
        self.org.clock.advance(SETTLE_MS);
        let turn = next_turn(self.pool(), &self.clock).await;
        assert!(turn.is_none(), "the job claimed {turn:?}");
    }

    /// Takes the job's turns until one claims `budget`, answering what its pass did.
    pub async fn turn_of(&self, budget: &str) -> Pass {
        for _ in 0..20 {
            let (claimed, pass) = self.turn().await;
            if claimed == budget {
                return pass;
            }
        }
        panic!("the job never claimed {budget}");
    }

    /// The order the job's next `count` turns claim budgets in.
    pub async fn claims(&self, count: usize) -> Vec<String> {
        let mut claimed = Vec::with_capacity(count);
        for _ in 0..count {
            claimed.push(self.turn().await.0);
        }
        claimed
    }

    /// Reserves `quantity` of `meter` as `id`, the reservation waiting, after it has read the
    /// budgets and written its own row but before it posts to `held`'s spend, while `meanwhile`
    /// runs: so it commits after `meanwhile` without having seen anything `meanwhile` did.
    /// `meanwhile` must not wait for the reservation, as defining a budget does.
    pub async fn reserve_across<T>(
        &self,
        held: &str,
        id: &str,
        meter: &str,
        quantity: u64,
        meanwhile: impl Future<Output = T>,
    ) -> (Reservation, T) {
        let holding = hold_spend(self.pool(), &self.org.id, held).await;
        let tenants = self.org.tenants.clone();
        let tenant = self.org.id.clone();
        let key = self.manager.clone();
        let request = Self::request(id, meter, quantity);
        let reserving =
            tokio::spawn(async move { allowed(tenants.get(tenant).reserve(&key, &request).await) });
        wait_for_a_lock_wait(self.pool()).await;
        let during = meanwhile.await;
        holding.rollback().await.unwrap();
        let reserved = reserving
            .await
            .unwrap()
            .unwrap_or_else(|error| panic!("reserving {id}: {error:?}"));
        (reserved, during)
    }

    /// The job's next turn, its pass waiting, once it has read its page and written its
    /// charges but before it posts them to `held`'s spend, while `meanwhile` runs.
    pub async fn turn_across<T>(
        &self,
        held: &str,
        meanwhile: impl Future<Output = T>,
    ) -> ((String, Pass), T) {
        let holding = hold_spend(self.pool(), &self.org.id, held).await;
        self.org.clock.advance(SETTLE_MS);
        let pool = self.pool().clone();
        let clock = self.clock.clone();
        let turning = tokio::spawn(async move { next_turn(&pool, &clock).await });
        wait_for_a_lock_wait(self.pool()).await;
        let during = meanwhile.await;
        holding.rollback().await.unwrap();
        let (budget, pass) = turning.await.unwrap().expect("a budget needs passes");
        let pass = pass.unwrap_or_else(|error| panic!("the pass over {budget} failed: {error}"));
        ((budget, pass), during)
    }

    /// Writes `count` reservations of a token each, made at `at`, with ids `prefix0` on, straight
    /// to the database, charging no budget: the lines in a budget's window it doesn't yet charge,
    /// which a new budget's own pass that failed leaves for the job, here in numbers only the
    /// database can make quickly.
    pub async fn uncharged_lines(&self, prefix: &str, count: i64, at: i64) {
        self.uncharged(prefix, count, at, &["tokens"]).await;
    }

    /// [`Books::uncharged_lines`], each reservation a unit of each of `meters`.
    pub async fn uncharged(&self, prefix: &str, count: i64, at: i64, meters: &[&str]) {
        sqlx::query(
            "INSERT INTO reservations (tenant_id, id, app_id, environment, labels, reserved_at)
             SELECT $1, $2 || n, NULL, 'production', '{}', $4 FROM generate_series(0, $3 - 1) n",
        )
        .bind(self.org.id.as_str())
        .bind(prefix)
        .bind(count)
        .bind(at)
        .execute(self.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO reservation_lines (tenant_id, reservation_id, meter_id, estimate)
             SELECT $1, $2 || n, m, 1 FROM generate_series(0, $3 - 1) n, unnest($4::text[]) m",
        )
        .bind(self.org.id.as_str())
        .bind(prefix)
        .bind(count)
        .bind(meters)
        .execute(self.pool())
        .await
        .unwrap();
    }

    /// Puts `budget` back as its definition leaves it until its own pass finishes: due, and
    /// still counting the lines already in its window. With [`Books::uncharge`] or
    /// [`Books::uncharged_lines`], the state a new budget's own pass that failed partway leaves.
    pub async fn as_if_its_own_pass_failed(&self, budget: &str) {
        sqlx::query(
            "UPDATE budgets SET reconcile_due = true, backfill_allowed = true
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(self.org.id.as_str())
        .bind(budget)
        .execute(self.pool())
        .await
        .unwrap();
    }

    /// Takes back `budget`'s charge for reservation `id`, and moves its spend back with it,
    /// straight in the database: a line in its window it doesn't yet charge, as a new budget's
    /// own pass that failed leaves for the job.
    pub async fn uncharge(&self, budget: &str, id: &str) {
        let moved = sqlx::query(
            "WITH gone AS (
               DELETE FROM charges WHERE tenant_id = $1 AND budget_id = $2 AND reservation_id = $3
               RETURNING window_start, split, amount
             )
             UPDATE spend s SET quantity = s.quantity - g.amount FROM gone g
             WHERE s.tenant_id = $1 AND s.budget_id = $2 AND s.window_start = g.window_start
               AND s.split = g.split",
        )
        .bind(self.org.id.as_str())
        .bind(budget)
        .bind(id)
        .execute(self.pool())
        .await
        .unwrap();
        assert_eq!(moved.rows_affected(), 1, "{budget} charged {id} once");
    }

    /// Whether a budget is marked due for a pass.
    pub async fn due(&self, id: &str) -> bool {
        sqlx::query_scalar("SELECT reconcile_due FROM budgets WHERE tenant_id = $1 AND id = $2")
            .bind(self.org.id.as_str())
            .bind(id)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    /// Whether a budget may still add charges for the lines already in its window.
    pub async fn backfilling(&self, id: &str) -> bool {
        sqlx::query_scalar("SELECT backfill_allowed FROM budgets WHERE tenant_id = $1 AND id = $2")
            .bind(self.org.id.as_str())
            .bind(id)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    /// Marks `budget` due and claimable now, as a change made a while ago would leave it.
    pub async fn mark_due(&self, budget: &str) {
        mark_due(self.pool(), self.org.id.as_str(), budget).await;
    }

    /// Asserts that every spend row is the sum of its charges, and every charge what its line
    /// adds.
    pub async fn assert_books_agree(&self) {
        assert_eq!(
            spend_off_its_charges(self.pool()).await,
            Vec::<String>::new()
        );
        assert_eq!(
            charges_off_their_lines(self.pool()).await,
            Vec::<String>::new()
        );
    }
}

/// Marks a budget due and claimable now, as a change made a while ago would leave it, or as a
/// claim whose lease has run out does.
pub async fn mark_due(pool: &PgPool, tenant: &str, budget: &str) {
    sqlx::query(
        "UPDATE budgets SET reconcile_due = true, due_at = 0, due_marks = due_marks + 1
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant)
    .bind(budget)
    .execute(pool)
    .await
    .unwrap();
}

fn added(added: u64) -> Pass {
    Pass {
        added,
        ..Pass::default()
    }
}

fn corrected(corrected: u64) -> Pass {
    Pass {
        corrected,
        ..Pass::default()
    }
}

/// The job claims only the budgets a change marked due, each once the reservations in flight at
/// the change have settled, and the one it claimed longest ago first. A pass that finishes clean
/// clears the mark, so the job then claims nothing. A budget in micro-dollars is marked archived
/// too, since a price change reprices it.
#[tokio::test]
async fn claims_only_due_budgets_once_settled_the_one_claimed_longest_ago_first() {
    let books = Books::new().await;
    books.price("calls", october(), 1).await;
    books.units("a-units", "tokens").await;
    books.dollars("b-dollars", &["tokens"]).await;
    books.units("c-units", "calls").await;
    books.dollars("e-dollars", &["calls"]).await;
    books.set_status("e-dollars", BudgetStatus::Archived).await;

    // Each definition's own pass counted its window, which was empty, and cleared its mark.
    for id in ["a-units", "b-dollars", "c-units", "e-dollars"] {
        assert!(!books.due(id).await, "{id} is still due");
    }
    books.assert_idle().await;

    // A price on calls marks e-dollars, which the job claims only once the change has settled.
    books.price("calls", october() + HOUR, 2).await;
    assert!(books.due("e-dollars").await);
    books.org.clock.advance(SETTLE_MS - 1);
    assert!(next_turn(books.pool(), &books.clock).await.is_none());
    books.org.clock.advance(1);
    assert_eq!(
        next_turn(books.pool(), &books.clock).await,
        Some(("e-dollars".to_owned(), Ok(Pass::default())))
    );
    assert!(!books.due("e-dollars").await);
    books.assert_idle().await;

    // One on tokens marks b-dollars, which the job claims, so it has been claimed since
    // e-dollars was.
    books.price("tokens", october() + 2 * HOUR, 2).await;
    assert_eq!(books.claims(1).await, ["b-dollars"]);

    // Prices on both meters mark both micro-dollar budgets: e-dollars, claimed before b-dollars,
    // goes first, though b-dollars comes first by id.
    books.price("tokens", october() + 3 * HOUR, 3).await;
    books.price("calls", october() + 3 * HOUR, 3).await;
    assert_eq!(books.claims(2).await, ["e-dollars", "b-dollars"]);
    books.assert_idle().await;
}

/// A new budget whose own pass failed partway, leaving a line in its window uncounted and the
/// budget due, counts it on its next turn. Having added a charge, the pass leaves the budget due
/// once more, for a settlement that raced it; that pass finds nothing to do, and clears the mark.
#[tokio::test]
async fn adds_a_line_a_new_budgets_own_pass_left_on_its_next_turn() {
    let books = Books::new().await;
    books.units("a-units", "tokens").await;
    books.reserve("r0", "tokens", 5).await;
    books.reserve("straggler", "tokens", 7).await;
    books.units("b-units", "tokens").await;
    books.uncharge("b-units", "straggler").await;
    books.as_if_its_own_pass_failed("b-units").await;
    assert_eq!(books.spent("b-units").await, 5);

    assert_eq!(books.turn_of("b-units").await, added(1));
    assert_eq!(books.spent("b-units").await, 12);
    assert_eq!(books.spent("a-units").await, 12);
    assert!(!books.backfilling("b-units").await);
    assert!(books.due("b-units").await);
    assert_eq!(books.turn().await, ("b-units".to_owned(), Pass::default()));
    assert!(!books.due("b-units").await);
    books.assert_idle().await;
    books.assert_books_agree().await;
}

/// A price set back to before every reservation reprices them at once, but a reservation in
/// flight meanwhile has already priced its charge at the price before. The change leaves the
/// budget due, and the job reprices that one too, on a pass it claims only once the change has
/// settled, which clears the mark.
#[tokio::test]
async fn reprices_a_reservation_made_at_the_old_price_while_a_retroactive_price_was_set() {
    let books = Books::new().await;
    books.units("a-units", "tokens").await;
    books.dollars("m-dollars", &["tokens"]).await;
    for id in ["r0", "r1", "r2"] {
        books.reserve(id, "tokens", 10).await;
    }
    assert_eq!(books.spent("m-dollars").await, 30);

    books
        .reserve_across(
            "a-units",
            "late",
            "tokens",
            10,
            books.price("tokens", october() + HOUR, 5),
        )
        .await;

    // The three before it at 5, and the late one at 1, where it was priced.
    assert_eq!(books.spent("m-dollars").await, 160);
    assert_eq!(
        charges_off_their_lines(books.pool()).await,
        ["m-dollars charges late tokens 10, not 50"]
    );
    assert!(books.due("m-dollars").await);
    books.org.clock.advance(SETTLE_MS - 1);
    assert!(next_turn(books.pool(), &books.clock).await.is_none());
    books.org.clock.advance(1);
    assert_eq!(
        next_turn(books.pool(), &books.clock).await,
        Some(("m-dollars".to_owned(), Ok(corrected(1))))
    );
    assert_eq!(books.spent("m-dollars").await, 200);
    assert!(!books.due("m-dollars").await);
    books.assert_idle().await;
    books.assert_books_agree().await;
}

/// Archiving a budget stops its count of the lines already in its window: a pass already
/// writing a page when the archive commits finishes that page, judged as it began, and adds
/// nothing after it; and once archived, its passes add nothing at all.
#[tokio::test]
async fn adds_nothing_to_an_archived_budget_even_from_a_pass_under_way_when_it_was_archived() {
    let books = Books::new().await;
    books.dollars("m-dollars", &["tokens"]).await;
    books.reserve("r0", "tokens", 1).await;
    let uncharged = 2500;
    books
        .uncharged_lines("bulk", uncharged, october() + 8 * HOUR)
        .await;
    books.as_if_its_own_pass_failed("m-dollars").await;

    let ((claimed, pass), ()) = books
        .turn_across(
            "m-dollars",
            books.set_status("m-dollars", BudgetStatus::Archived),
        )
        .await;

    assert_eq!(claimed, "m-dollars");
    assert!(
        pass.added > 0 && pass.added < u64::try_from(uncharged).unwrap(),
        "the pass added {} of {uncharged} lines, not just the page under way when the budget \
         was archived",
        pass.added
    );
    let charges: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM charges WHERE tenant_id = $1 AND budget_id = 'm-dollars'",
    )
    .bind(books.org.id.as_str())
    .fetch_one(books.pool())
    .await
    .unwrap();
    assert_eq!(charges, 1 + i64::try_from(pass.added).unwrap());
    books.assert_books_agree().await;

    // Archived, it still takes its turns, as every budget in micro-dollars does; it adds none.
    assert_eq!(books.turn_of("m-dollars").await, Pass::default());
    assert_eq!(books.spent("m-dollars").await, 1 + pass.added);
}

/// Passes over one budget from several replicas at once, and again after, count each line
/// once and each correction once: a charge is added only where none is, and corrected only
/// from the amount its pass read. A claim holds a budget from other replicas, so here each
/// replica marks it due before each claim, as a change mid-pass or a lease run out would.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn counts_each_line_once_however_many_replicas_pass_over_a_budget_at_once() {
    let books = Books::new().await;
    books.dollars("m-dollars", &["tokens"]).await;
    books.reserve("r0", "tokens", 1).await;
    // More than a pass reads in one page.
    let uncharged = 2200;
    books
        .uncharged_lines("bulk", uncharged, october() + 8 * HOUR)
        .await;
    books.as_if_its_own_pass_failed("m-dollars").await;
    let replicas = (0..4)
        .map(|_| {
            pool::connect(&DatabaseConfig {
                url: books.org.database.url(),
                pool_size: 2,
                timeout: Duration::from_secs(30),
            })
            .unwrap()
        })
        .collect::<Vec<_>>();
    let spin = |turns: usize| {
        let mut passes = JoinSet::new();
        for pool in &replicas {
            let pool = pool.clone();
            let clock = books.clock.clone();
            let tenant = books.org.id.as_str().to_owned();
            passes.spawn(async move {
                let mut done = Vec::new();
                for _ in 0..turns {
                    mark_due(&pool, &tenant, "m-dollars").await;
                    done.extend(next_turn(&pool, &clock).await);
                }
                done
            });
        }
        passes.join_all()
    };

    // Every replica claims the one budget, over and over, counting its lines at once.
    let passes = spin(2).await.into_iter().flatten().collect::<Vec<_>>();
    let passes = passes
        .into_iter()
        .map(|(budget, pass)| {
            assert_eq!(budget, "m-dollars");
            pass.unwrap_or_else(|error| panic!("a pass failed: {error}"))
        })
        .collect::<Vec<_>>();
    assert!(passes.iter().all(|pass| !pass.raced), "{passes:?}");
    assert_eq!(
        passes.iter().map(|pass| pass.added).sum::<u64>(),
        u64::try_from(uncharged).unwrap()
    );
    assert_eq!(books.spent("m-dollars").await, 2201);
    books.assert_books_agree().await;

    // A retroactive price reprices every line, at once and by every replica's passes together.
    let (passes, ()) = tokio::join!(spin(2), books.price("tokens", october() + HOUR, 3));
    for (_, pass) in passes.into_iter().flatten() {
        let pass = pass.unwrap_or_else(|error| panic!("a pass failed: {error}"));
        assert_eq!(pass.added, 0);
        assert!(!pass.raced, "{pass:?}");
    }
    assert_eq!(books.spent("m-dollars").await, 3 * 2201);
    books.assert_books_agree().await;

    // And a pass after them all finds nothing left to do.
    books.mark_due("m-dollars").await;
    assert_eq!(books.turn_of("m-dollars").await, Pass::default());
    assert_eq!(
        deadlocks_once_closed(&books.org.database, &replicas).await,
        0
    );
}

/// A pass whose repair of a budget's held price loses a race with that price's removal ends
/// quietly, changing nothing: the foreign key refuses the price it would hold. It leaves the
/// budget due, which the removal marked again after the claim, so the job claims it once the
/// removal has settled, rather than when the claim's hold runs out.
#[tokio::test]
async fn ends_a_pass_that_loses_a_race_with_a_removal_quietly_and_leaves_the_budget_due() {
    let books = Books::new().await;
    let first = october() + HOUR;
    let second = october() + 2 * HOUR;
    books.price("calls", first, 2).await;
    books.price("calls", second, 3).await;
    books.units("a-units", "tokens").await;
    books.dollars("m-dollars", &["calls"]).await;
    books.reserve("r0", "calls", 10).await;
    books.mark_due("m-dollars").await;
    // The budget holds calls' second price, not its first: the state a definition racing a
    // price set before the meter's first leaves, until a pass moves it down.
    let held = |books: &Books| {
        let tenant = books.org.id.clone();
        let pool = books.pool().clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT price_from FROM budget_meters
                 WHERE tenant_id = $1 AND budget_id = 'm-dollars' AND meter_id = 'calls'",
            )
            .bind(tenant.as_str())
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    sqlx::query(
        "UPDATE budget_meters SET price_from = $2
         WHERE tenant_id = $1 AND budget_id = 'm-dollars'",
    )
    .bind(books.org.id.as_str())
    .bind(second)
    .execute(books.pool())
    .await
    .unwrap();

    // The pass waits to move the held price down to the first, which is removed meanwhile.
    let mut holding = books.pool().begin().await.unwrap();
    sqlx::query(
        "SELECT 1 FROM budget_meters WHERE tenant_id = $1 AND budget_id = 'm-dollars' FOR UPDATE",
    )
    .bind(books.org.id.as_str())
    .execute(&mut *holding)
    .await
    .unwrap();
    books.org.clock.advance(1);
    let pool = books.pool().clone();
    let clock = books.clock.clone();
    let turning = tokio::spawn(async move { next_turn(&pool, &clock).await });
    wait_for_a_lock_wait(books.pool()).await;
    books.unprice("calls", first).await;
    holding.rollback().await.unwrap();
    let (claimed, pass) = turning.await.unwrap().expect("a budget needs passes");

    assert_eq!(claimed, "m-dollars");
    assert_eq!(
        pass,
        Ok(Pass {
            raced: true,
            ..Pass::default()
        })
    );
    assert_eq!(held(&books).await, second);
    assert!(books.due("m-dollars").await);
    assert_eq!(
        books.turn().await,
        ("m-dollars".to_owned(), Pass::default())
    );
    assert_eq!(books.spent("m-dollars").await, 30);
    assert!(!books.due("m-dollars").await);
    books.assert_books_agree().await;
}

/// A pass that fails leaves its budget due, held from other replicas for the claim's lease: the
/// job claims the other due budgets meanwhile, and this one again once the lease has run out,
/// so a budget that fails every time takes one claim a lease, and one that recovers is then
/// passed over and cleared.
#[tokio::test]
async fn leaves_a_budget_whose_pass_failed_due_and_claims_it_again_once_its_lease_runs_out() {
    let books = Books::new().await;
    books.units("a-units", "tokens").await;
    books.units("b-units", "tokens").await;
    books.mark_due("a-units").await;
    books.mark_due("b-units").await;
    // A window the pass can't read, so it fails, as a pass that times out does.
    let window: String = sqlx::query_scalar(
        "SELECT window_length::text FROM budgets WHERE tenant_id = $1 AND id = 'a-units'",
    )
    .bind(books.org.id.as_str())
    .fetch_one(books.pool())
    .await
    .unwrap();
    let set_window = |window: String| {
        let tenant = books.org.id.clone();
        let pool = books.pool().clone();
        async move {
            sqlx::query(
                "UPDATE budgets SET window_length = $2::jsonb
                 WHERE tenant_id = $1 AND id = 'a-units'",
            )
            .bind(tenant.as_str())
            .bind(window)
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    set_window(r#""broken""#.to_owned()).await;
    let fails = |books: &Books| {
        let pool = books.pool().clone();
        let clock = books.clock.clone();
        async move {
            let (claimed, pass) = next_turn(&pool, &clock)
                .await
                .expect("a budget needs passes");
            assert_eq!(claimed, "a-units");
            assert!(pass.is_err(), "the pass over a-units succeeded: {pass:?}");
        }
    };

    // Both are due and were claimed at the same moment, never: a-units first, by id.
    fails(&books).await;
    assert!(books.due("a-units").await);
    assert_eq!(books.claims(1).await, ["b-units"]);
    books.assert_idle().await;

    // Once its lease has run out, the job claims a-units again, and it fails again.
    books.org.clock.advance(LEASE_MS);
    fails(&books).await;
    assert!(books.due("a-units").await);

    // Mended, its next claim passes over it and clears the mark.
    set_window(window).await;
    books.org.clock.advance(LEASE_MS);
    assert_eq!(books.claims(1).await, ["a-units"]);
    assert!(!books.due("a-units").await);
    books.assert_idle().await;
}

/// A budget stops counting the lines already in its window once a pass has counted every one it
/// may, and never while a line is left uncounted: a budget in micro-dollars skips a line from
/// before its meter's first price, and keeps counting its past until a price before the line
/// lets a pass count it. Every reservation after its definition charges it itself.
#[tokio::test]
async fn stops_counting_its_windows_past_once_a_pass_has_counted_every_line_and_skipped_none() {
    let books = Books::new().await;
    // Calls is priced only from 06:00; two lines on it from 05:00, before any price.
    books.price("calls", october() + 6 * HOUR, 2).await;
    books
        .uncharged("early", 2, october() + 5 * HOUR, &["calls"])
        .await;
    books.reserve("r0", "tokens", 5).await;
    books.reserve("r1", "calls", 3).await;
    books.units("u-tokens", "tokens").await;
    books.dollars("m-both", &["tokens", "calls"]).await;

    // The budget in units counted every line in its window, so it is done with its past. The
    // budget in micro-dollars skipped the two early lines, so keeps counting its past.
    assert_eq!(books.spent("u-tokens").await, 5);
    assert!(!books.backfilling("u-tokens").await);
    assert_eq!(books.spent("m-both").await, 5 + 6);
    assert!(books.backfilling("m-both").await);

    // Each pass added charges, so leaves its budget due once more, for a settlement that raced
    // them: the job's pass over m-both skips the early lines again, and the one over u-tokens
    // finds nothing; each clears its mark.
    assert_eq!(
        books.turn().await,
        (
            "m-both".to_owned(),
            Pass {
                skipped: 2,
                ..Pass::default()
            }
        )
    );
    assert_eq!(books.turn().await, ("u-tokens".to_owned(), Pass::default()));
    assert!(books.backfilling("m-both").await);
    assert!(!books.due("m-both").await);
    assert!(!books.due("u-tokens").await);
    books.assert_idle().await;

    // A price from before them lets the change's own pass count them, and with none left to
    // skip, the budget is done with its past.
    books.price("calls", october() + 4 * HOUR, 1).await;
    assert_eq!(books.spent("m-both").await, 5 + 6 + 2);
    assert!(!books.backfilling("m-both").await);
    assert_eq!(books.claims(1).await, ["m-both"]);
    books.assert_idle().await;

    // From then on, its passes add nothing: a line written straight to the database, which no
    // reservation charged, stays uncounted. Every reservation, in this window or the next,
    // charges it itself.
    books
        .uncharged("unseen", 1, october() + 9 * HOUR, &["tokens"])
        .await;
    books.mark_due("m-both").await;
    assert_eq!(books.turn_of("m-both").await, Pass::default());
    books.reserve("r2", "tokens", 4).await;
    assert_eq!(books.spent("m-both").await, 5 + 6 + 2 + 4);
    books.org.clock.advance(DAY);
    books.reserve("r3", "calls", 1).await;
    assert_eq!(books.spent("m-both").await, 2);
    books.assert_books_agree().await;
}

/// A pass in its window's last minute leaves the budget counting its past, since a reservation
/// timed by a clock ahead of the pass's can have committed before the definition and still fall
/// in the next window. A pass in that window counts it.
#[tokio::test]
async fn counts_a_line_timed_in_the_next_window_by_a_clock_ahead_of_the_definitions() {
    let books = Books::new().await;
    let midnight = october() + DAY;
    books.org.clock.set(midnight - CLOCK_SKEW_MS / 2);
    books.reserve("r0", "tokens", 5).await;
    // A reservation timed a second into the next window, by a replica whose clock is ahead.
    books
        .uncharged("ahead", 1, midnight + 1_000, &["tokens"])
        .await;
    books.units("u-tokens", "tokens").await;
    assert_eq!(books.spent("u-tokens").await, 5);
    assert!(books.backfilling("u-tokens").await);

    // The next day, a pass over the new window counts it, and with that window's end far off,
    // the budget is done with its past.
    books.org.clock.set(midnight + 12 * HOUR);
    books.mark_due("u-tokens").await;
    assert_eq!(books.turn_of("u-tokens").await, added(1));
    assert_eq!(books.spent("u-tokens").await, 1);
    assert!(!books.backfilling("u-tokens").await);
}

/// A pass reads its window a page of reservations at a time, each page starting just past the
/// last one's last reservation, by when it was made and then its id: so it counts every line
/// once, however many reservations share a moment across a page's edge, and a page with none of
/// the budget's lines doesn't end it.
#[tokio::test]
async fn counts_every_line_once_across_pages_of_reservations_made_at_one_moment() {
    let books = Books::new().await;
    books.price("calls", october(), 1).await;
    let at = october() + 8 * HOUR;
    // All at one moment, the first page's worth and more on calls alone, by id before the rest,
    // then more than a page on both meters.
    books.uncharged("a", 2_500, at, &["calls"]).await;
    books.uncharged("b", 2_100, at, &["tokens", "calls"]).await;

    books.units("u-tokens", "tokens").await;
    books.dollars("m-both", &["tokens", "calls"]).await;

    assert_eq!(books.spent("u-tokens").await, 2_100);
    assert_eq!(books.spent("m-both").await, 2_500 + 2 * 2_100);
    assert!(!books.backfilling("u-tokens").await);
    assert!(!books.backfilling("m-both").await);
    books.assert_books_agree().await;
}

/// A pass finds each line's charges by the line, not by reading all of the budget's into every
/// page, so counting a window's past takes time in proportion to its lines. The planner's
/// statistics say a new budget has no charges, which makes the other look free.
#[tokio::test]
async fn a_pass_reads_no_more_of_a_budgets_charges_for_each_page_it_has_already_counted() {
    const LINES: i64 = 10_000;
    let books = Books::new().await;
    books
        .uncharged_lines("r", LINES, october() + 8 * HOUR)
        .await;
    sqlx::query("ANALYZE").execute(books.pool()).await.unwrap();

    books.units("tokens-a-day", "tokens").await;

    assert_eq!(books.spent("tokens-a-day").await, LINES.unsigned_abs());
    let mut observer = observe_once_closed(&books.org.database, &[]).await;
    let read: i64 = sqlx::query_scalar(
        "SELECT (t.seq_tup_read + (SELECT sum(i.idx_tup_read) FROM pg_stat_user_indexes i
                                   WHERE i.relid = t.relid))::bigint
         FROM pg_stat_user_tables t WHERE t.relname = 'charges'",
    )
    .fetch_one(&mut observer)
    .await
    .unwrap();
    assert!(
        read <= 2 * LINES,
        "read {read} charges to count {LINES} lines"
    );
}

/// Budgets no change marks due take a turn a day after their last, as the job's audit: one a
/// turn, the one claimed longest ago first, every budget but an archived one in units, which
/// nothing changes; then none until a day after that.
#[tokio::test]
async fn audits_every_budget_a_day_after_its_last_turn_one_a_turn() {
    let books = Books::new().await;
    books.units("a-units", "tokens").await;
    books.org.clock.advance(1);
    books.dollars("b-dollars", &["tokens"]).await;
    books.org.clock.advance(1);
    books.units("c-units", "calls").await;
    books.org.clock.advance(1);
    books.units("d-units", "tokens").await;
    books.set_status("d-units", BudgetStatus::Archived).await;
    books.org.clock.advance(1);
    books.dollars("e-dollars", &["tokens"]).await;
    books.set_status("e-dollars", BudgetStatus::Archived).await;
    books.assert_idle().await;

    // A day after their definitions, each takes its turn, in the order they were defined.
    books.org.clock.advance(AUDIT_AFTER_MS);
    let audited = ["a-units", "b-dollars", "c-units", "e-dollars"];
    assert_eq!(books.claims(4).await, audited);
    books.assert_idle().await;

    // A budget marked due goes before the audit's.
    books.org.clock.advance(AUDIT_AFTER_MS);
    books.mark_due("c-units").await;
    assert_eq!(
        books.claims(4).await,
        ["c-units", "a-units", "b-dollars", "e-dollars"]
    );
    books.assert_idle().await;
}

#[tokio::test]
async fn an_own_price_set_before_a_meters_list_prices_takes_over_a_budget_holding_them() {
    let books = Books::new().await;
    list_prices(books.pool(), &[(october(), 2, 1)], books.org.clock.get())
        .await
        .unwrap();
    let meter = decode(json!({ "id": "acme.tokens", "vendor": "acme", "vendorMeter": "tokens" }));
    allowed(books.tenant().define_meter(&books.manager, &meter).await).unwrap();
    books.dollars("dollars", &["acme.tokens"]).await;
    books.reserve("r0", "acme.tokens", 10).await;
    assert_eq!(books.spent("dollars").await, 20);
    let held = || async {
        sqlx::query_scalar::<_, Option<i64>>(
            "SELECT price_from FROM budget_meters WHERE tenant_id = $1 AND budget_id = 'dollars'",
        )
        .bind(books.org.id.as_str())
        .fetch_one(books.pool())
        .await
        .unwrap()
    };
    assert_eq!(held().await, None);

    // The organization's own price, from before the list price, which it hides.
    books.price("acme.tokens", october() - HOUR, 1).await;
    books.turn_of("dollars").await;

    // The pass recounted the spend at it, and the budget holds it now, so it stays.
    assert_eq!(books.spent("dollars").await, 10);
    assert_eq!(held().await, Some(october() - HOUR));
    let removed = allowed(
        books
            .tenant()
            .remove_price(
                &books.manager,
                &decode(json!("acme.tokens")),
                decode(json!(october() - HOUR)),
            )
            .await,
    );
    assert!(
        matches!(removed, Err(RemovePriceError::PriceInUse(_))),
        "{removed:?}"
    );
}
