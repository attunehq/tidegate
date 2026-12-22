//! The ledger under concurrency, across replicas: each replica is a pool of its own, as each
//! server process has, all calling one tenant at once on one clock, which ticks on with every
//! call that reads it. No lock runs a tenant's calls one at a time: these check that each fact
//! two calls could race on keeps the guarantee that lock once gave, held by a guarded row, a
//! constraint, ordered row locks, or the reconciling job, with calls truly overlapping in the
//! database. A race that matters only in one interleaving is made to run that way every time,
//! by holding a row the other call must take until Postgres shows it waiting.

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;
use std::time::Duration;

use serde_json::{Map, Value, json};
use sqlx::PgPool;
use tidegate_domain::access::{Caller, Refused};
use tidegate_domain::errors::{DefineBudgetError, ReserveError, SetMemberRoleError};
use tidegate_domain::ids::{PersonId, TenantId};
use tidegate_domain::model::{
    BudgetState, BudgetStatus, KeyRole, Member, MeterDefinition, NewBudget, PersonRole, Price,
    Reservation,
};
use tidegate_domain::num::Timestamp;
use tidegate_domain::policy::Closed;
use tidegate_store::clock::{Clock, RawClock};
use tidegate_store::ledger::SETTLE_MS;
use tidegate_store::pool::{self, DatabaseConfig};
use tidegate_store::tenants::{Called, Tenant, Tenants};
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, JoinSet};

use crate::store_ledger_fixture::{
    DAY, HOUR, Org, TestClock, admin, admin_id, allowed, assert_matches, charges_off_their_lines,
    create_key, deadlocks_once_closed, decode, hold_spend, json_of, new_member, new_organization,
    october, refusal, spend_off_its_charges, wait_for_lock_waits,
};
use crate::store_reconcile::{Books, Pass, next_turn};
use crate::support::TestDatabase;

const REPLICAS: usize = 4;
const CONNECTIONS: u32 = 6;

/// How many keys the tenant's services spend with. Calls are spread over many keys, as many
/// services make them: every call records its key's use, so calls with one key would wait on
/// each other there, and hide a race between keys.
const KEYS: usize = 8;

/// The start of the day the replicas' clock starts in, where budgets' windows are anchored.
fn today() -> i64 {
    october()
}

/// A clock that starts an hour into [`today`] and moves on a millisecond each time it is read,
/// so calls on every replica see distinct, increasing times, all within today's window.
#[derive(Clone)]
struct Ticking(TestClock);

impl Ticking {
    fn new() -> Self {
        let clock = TestClock::default();
        clock.set(today() + HOUR);
        Self(clock)
    }
}

impl RawClock for Ticking {
    fn now(&self) -> Timestamp {
        let now = self.0.now();
        self.0.advance(1);
        now
    }
}

/// The replicas' clock as their reconciling jobs read it: [`SETTLE_MS`] ahead, so a job claims a
/// budget a change marked due as it would once the change had settled, while the changes still
/// run.
#[derive(Clone)]
struct Settled(Ticking);

impl RawClock for Settled {
    fn now(&self) -> Timestamp {
        Timestamp::try_from(self.0.now().get() + SETTLE_MS)
            .expect("the test clock is within the model's times")
    }
}

/// A tenant as each replica reaches it, with meters `tokens` and `calls`, a manager key that
/// defines its budgets, and the keys its services spend with.
struct Replicas {
    /// Dropped last, with everything on it.
    database: TestDatabase,
    /// Each replica's pool, which its tenants call through and its reconciling job claims on.
    pools: Vec<PgPool>,
    replicas: Vec<Tenants>,
    /// Their reconciling jobs' clock: the replicas' one clock, [`Settled`].
    job_clock: Clock,
    id: TenantId,
    manager: Caller,
    keys: Vec<Caller>,
}

async fn set_up() -> Replicas {
    let database = TestDatabase::new().await;
    let ticking = Ticking::new();
    let clock = Clock::new(ticking.clone());
    let job_clock = Clock::new(Settled(ticking));
    let pools = (0..REPLICAS)
        .map(|_| {
            pool::connect(&DatabaseConfig {
                url: database.url(),
                pool_size: CONNECTIONS,
                timeout: Duration::from_secs(30),
            })
            .unwrap()
        })
        .collect::<Vec<_>>();
    let replicas = pools
        .iter()
        .map(|pool| Tenants::new(pool.clone(), clock.clone()))
        .collect::<Vec<_>>();
    let id = new_organization(&database.pool).await;
    let first = replicas[0].get(id.clone());
    let manager = create_key(&first, "manager", KeyRole::Manager, None, None).await;
    for meter in ["tokens", "calls"] {
        let definition = decode(json!({ "id": meter, "vendor": "acme", "vendorMeter": meter }));
        allowed(first.define_meter(&manager, &definition).await).unwrap();
    }
    let mut keys = Vec::new();
    for index in 0..KEYS {
        let name = format!("spender{index}");
        keys.push(create_key(&first, &name, KeyRole::Spender, None, None).await);
    }
    Replicas {
        database,
        pools,
        replicas,
        job_clock,
        id,
        manager,
        keys,
    }
}

impl Replicas {
    /// The tenant on the first replica.
    fn first(&self) -> Tenant<'_> {
        self.replicas[0].get(self.id.clone())
    }

    /// Spreads `count` calls over the replicas and the keys, all started at once, each on a
    /// task of its own. Each call is given its replica, the tenant's id, its key, and its index.
    async fn on_all<T, F, Fut>(&self, count: usize, call: F) -> Vec<T>
    where
        T: Send + 'static,
        F: Fn(Tenants, TenantId, Caller, usize) -> Fut,
        Fut: Future<Output = T> + Send + 'static,
    {
        let mut calls = JoinSet::new();
        for index in 0..count {
            calls.spawn(call(
                self.replicas[index % REPLICAS].clone(),
                self.id.clone(),
                self.keys[index % KEYS].clone(),
                index,
            ));
        }
        let mut results = Vec::with_capacity(count);
        while let Some(result) = calls.join_next().await {
            results.push(result.expect("no call panicked"));
        }
        results
    }

    /// Reserves `quantities` with id `r<index>` for each of `count` calls, all at once.
    async fn reserve_all(
        &self,
        count: usize,
        prefix: &'static str,
        quantities: impl Fn(usize) -> Value,
    ) -> Vec<Result<Reservation, ReserveError>> {
        self.on_all(count, |tenants, id, key, index| {
            let request = decode(json!({
                "id": format!("{prefix}{index}"),
                "quantities": quantities(index),
                "labels": {},
            }));
            async move { allowed(tenants.get(id).reserve(&key, &request).await) }
        })
        .await
    }

    /// Defines a budget on the first replica, with a day-long window anchored at `anchor`.
    async fn budget(
        &self,
        id: &str,
        meter: &str,
        limit: u64,
        anchor: Option<i64>,
    ) -> Result<BudgetState, DefineBudgetError> {
        self.budget_counting(id, meter, limit, anchor, json!({}))
            .await
    }

    /// [`Self::budget`], counting only the reservations that carry `labels`.
    async fn budget_counting(
        &self,
        id: &str,
        meter: &str,
        limit: u64,
        anchor: Option<i64>,
        labels: Value,
    ) -> Result<BudgetState, DefineBudgetError> {
        let definition = decode(json!({
            "id": id,
            "meters": [meter],
            "unit": "units",
            "limit": limit,
            "labels": labels,
            "splitBy": [],
            "window": { "length": { "_tag": "Duration", "milliseconds": DAY }, "anchor": anchor },
        }));
        allowed(self.first().define_budget(&self.manager, &definition).await)
    }

    /// A budget's state, in its current window.
    async fn spent_on(&self, id: &str) -> BudgetState {
        allowed(self.first().budget(&self.manager, &decode(json!(id))).await)
            .unwrap_or_else(|error| panic!("reading {id}: {error:?}"))
    }

    /// The quantity of a budget's only split, in its current window.
    async fn quantity(&self, id: &str) -> u64 {
        self.spent_on(id).await.spend[0].quantity
    }

    /// Defines a meter on the first replica.
    async fn meter(&self, id: &str) {
        let definition = decode(json!({ "id": id, "vendor": "acme", "vendorMeter": id }));
        allowed(self.first().define_meter(&self.manager, &definition).await).unwrap();
    }

    /// Sets a meter's price on the first replica, a unit for `microdollars`, from `starts_at`.
    async fn price(&self, meter: &str, starts_at: i64, microdollars: u64) {
        let price = decode(json!({
            "meter": meter, "startsAt": starts_at, "microdollars": microdollars, "units": 1,
        }));
        allowed(self.first().set_price(&self.manager, &price).await).unwrap();
    }

    /// Defines a budget in micro-dollars on the first replica, on `meters`, with a day-long
    /// window anchored at the start of today.
    async fn dollars(&self, id: &str, meters: &[&str]) {
        let definition = decode(json!({
            "id": id,
            "meters": meters,
            "unit": "microdollars",
            "limit": 1_000_000_000,
            "labels": {},
            "splitBy": [],
            "window": { "length": { "_tag": "Duration", "milliseconds": DAY }, "anchor": today() },
        }));
        allowed(self.first().define_budget(&self.manager, &definition).await).unwrap();
    }

    /// Adds a person by email, as the admin, in `role`, answering their id.
    async fn add(&self, email: &str, role: PersonRole) -> PersonId {
        let request = new_member(json!({ "email": email, "role": role }));
        allowed(
            self.first()
                .add_member(&admin(), &request, &Closed, None)
                .await,
        )
        .unwrap()
        .member
        .person
    }

    /// Changes `person`'s role on replica `replica`, as `by`.
    async fn set_role(
        &self,
        replica: usize,
        by: &PersonId,
        person: &PersonId,
        role: PersonRole,
    ) -> Result<Result<Member, SetMemberRoleError>, Refused> {
        answer(
            self.replicas[replica % REPLICAS]
                .get(self.id.clone())
                .set_member_role(&crate::support::session_caller(by.clone()), person, role)
                .await,
        )
    }

    /// The tenant's count of its admins, and how many of its members are admins.
    async fn admins(&self) -> (i64, i64) {
        sqlx::query_as(
            "SELECT t.admins::bigint,
                    (SELECT count(*) FROM memberships m WHERE m.tenant_id = t.id AND m.role = 'admin')
             FROM tenants t WHERE t.id = $1",
        )
        .bind(self.id.as_str())
        .fetch_one(&self.database.pool)
        .await
        .unwrap()
    }
}

/// What the tenant answered a call, failing the test if the call failed: a deadlock, or any
/// other error, is a 500.
fn answer<T: Debug>(called: Called<T>) -> Result<T, Refused> {
    match called {
        Ok(answer) => answer,
        Err(error) => panic!("the call failed: {error:?}"),
    }
}

/// Runs `work`, checking the database over and over while it runs with `check`, one statement
/// that sees the database at one moment and lists what is wrong in it: it must list nothing,
/// however the work's calls interleave.
async fn checked_throughout<T, C, F>(check: C, work: impl Future<Output = T>) -> T
where
    C: Fn() -> F,
    F: Future<Output = Vec<String>>,
{
    let done = AtomicBool::new(false);
    let working = async {
        let answer = work.await;
        done.store(true, Ordering::SeqCst);
        answer
    };
    let checking = async {
        let mut checks = 0_u32;
        while !done.load(Ordering::SeqCst) {
            let wrong = check().await;
            assert!(wrong.is_empty(), "while the calls ran: {wrong:?}");
            checks += 1;
        }
        checks
    };
    let (answer, checks) = tokio::join!(working, checking);
    assert!(checks > 0, "the database was never checked");
    answer
}

/// A check for [`checked_throughout`]: every spend row is the sum of its charges.
fn books_agree(
    pool: &PgPool,
) -> impl Fn() -> std::pin::Pin<Box<dyn Future<Output = Vec<String>> + Send>> {
    let pool = pool.clone();
    move || {
        let pool = pool.clone();
        Box::pin(async move { spend_off_its_charges(&pool).await })
    }
}

fn granted(results: &[Result<Reservation, ReserveError>]) -> usize {
    results.iter().filter(|result| result.is_ok()).count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn grants_exactly_what_a_budgets_limit_allows_however_many_replicas_reserve_at_once() {
    let replicas = set_up().await;
    replicas
        .budget("daily", "tokens", 1000, Some(today()))
        .await
        .unwrap();

    let results = replicas
        .reserve_all(200, "r", |_| json!({ "tokens": 7 }))
        .await;

    let granted = granted(&results);
    assert_eq!(granted, 1000 / 7);
    let denied = results
        .iter()
        .filter(|result| matches!(result, Err(ReserveError::Denied(_))))
        .count();
    assert_eq!(denied, 200 - granted);
    let spent = granted * 7;
    assert_eq!(
        json_of(&replicas.spent_on("daily").await.spend),
        json!([{ "split": {}, "quantity": spent, "microdollars": 0, "unpriced": spent }])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn charges_every_budget_a_reservation_touches_or_none_with_no_deadlock() {
    let replicas = set_up().await;
    replicas
        .budget("a-tokens", "tokens", 500, Some(today()))
        .await
        .unwrap();
    replicas
        .budget("b-calls", "calls", 60, Some(today()))
        .await
        .unwrap();

    // Each reservation charges both meters. A request's quantities are a map, so the order they
    // are named in reaches the ledger as the same request; the budgets' ids order the charges.
    let results = replicas
        .reserve_all(120, "r", |index| {
            if index % 2 == 0 {
                json!({ "tokens": 5, "calls": 1 })
            } else {
                json!({ "calls": 1, "tokens": 5 })
            }
        })
        .await;

    let granted = granted(&results);
    // Tokens allow 100 and calls 60: calls run out first.
    assert_eq!(granted, 60);
    assert_eq!(replicas.quantity("a-tokens").await, 60 * 5);
    assert_eq!(replicas.quantity("b-calls").await, 60);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn records_a_reservation_retried_on_every_replica_at_once_only_once() {
    let replicas = set_up().await;
    replicas
        .budget("daily", "tokens", 1000, Some(today()))
        .await
        .unwrap();

    let results = replicas
        .on_all(40, |tenants, id, key, _| async move {
            let request =
                decode(json!({ "id": "retried", "quantities": { "tokens": 10 }, "labels": {} }));
            allowed(tenants.get(id).reserve(&key, &request).await)
        })
        .await;

    let grants = results
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .expect("every retry is granted");
    assert_eq!(grants.len(), 40);
    let moments = grants
        .iter()
        .map(|grant| grant.reserved_at)
        .collect::<BTreeSet<_>>();
    assert_eq!(moments.len(), 1, "every retry has the first one's time");
    assert_eq!(replicas.quantity("daily").await, 10);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn records_spend_retried_on_every_replica_at_once_only_once() {
    let replicas = set_up().await;
    replicas
        .budget("tokens", "tokens", 100, Some(today()))
        .await
        .unwrap();

    let results = replicas
        .on_all(40, |tenants, id, key, index| {
            let request = decode(json!({
                "id": format!("s{}", index % 4), "quantities": { "tokens": 60 }, "labels": {},
            }));
            async move {
                let Caller::Key(key) = key else {
                    panic!("the replicas' keys are keys");
                };
                allowed(tenants.get(id).record_spent(&key, &request).await)
            }
        })
        .await;

    assert_eq!(results, vec![Ok(()); 40]);
    assert_eq!(
        json_of(&replicas.spent_on("tokens").await.spend)[0]["quantity"],
        json!(240)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keeps_spend_equal_to_its_reservations_while_they_settle_and_others_reserve() {
    let replicas = set_up().await;
    replicas
        .budget("daily", "tokens", 1_000_000, Some(today()))
        .await
        .unwrap();
    let old = replicas
        .reserve_all(50, "old", |_| json!({ "tokens": 100 }))
        .await;
    assert_eq!(granted(&old), 50);

    // Settle each old reservation (some up, some down) while new ones reserve.
    let (settled, reserved) = tokio::join!(
        replicas.on_all(50, |tenants, id, key, index| async move {
            let request = decode(
                json!({ "id": format!("old{index}"), "quantities": { "tokens": index * 3 } }),
            );
            allowed(tenants.get(id).settle(&key, &request).await)
        }),
        replicas.reserve_all(50, "new", |_| json!({ "tokens": 9 })),
    );

    assert!(settled.iter().all(Result::is_ok), "{settled:?}");
    assert_eq!(granted(&reserved), 50);
    let settled: u64 = (0..50).map(|index| index * 3).sum();
    assert_eq!(replicas.quantity("daily").await, settled + 50 * 9);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn counts_in_a_new_budget_every_reservation_made_while_it_is_defined() {
    let replicas = set_up().await;

    // The budget is defined, with its anchor, in the middle of the reservations: it counts those
    // before it by backfilling, and those after by charging them, so it misses none.
    let (results, defined) = tokio::join!(
        replicas.reserve_all(80, "r", |_| json!({ "tokens": 3 })),
        async {
            tokio::time::sleep(Duration::from_millis(5)).await;
            replicas
                .budget("late", "tokens", 1_000_000, Some(today()))
                .await
        },
    );

    assert_eq!(granted(&results), 80);
    defined.unwrap();
    // Every reservation committed before the definition, which its own pass counted, or after,
    // charging the budget itself: so the definition counts all of them by the time it answers,
    // and its pass may stop the budget counting its past, which no reservation can add to.
    assert_eq!(replicas.quantity("late").await, 80 * 3);
    let backfilling: bool = sqlx::query_scalar(
        "SELECT backfill_allowed FROM budgets WHERE tenant_id = $1 AND id = 'late'",
    )
    .bind(replicas.id.as_str())
    .fetch_one(&replicas.database.pool)
    .await
    .unwrap();
    assert!(!backfilling);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn anchors_a_budgets_windows_at_its_first_reservation_once_however_many_race_to_be_first() {
    let replicas = set_up().await;
    replicas
        .budget("unanchored", "tokens", 1_000_000, None)
        .await
        .unwrap();

    let results = replicas
        .reserve_all(40, "r", |_| json!({ "tokens": 1 }))
        .await;

    assert_eq!(granted(&results), 40);
    assert_eq!(
        json_of(&replicas.spent_on("unanchored").await.spend),
        json!([{ "split": {}, "quantity": 40, "microdollars": 0, "unpriced": 40 }])
    );
}

/// Revoking a key waits for a reservation it is writing, which holds a share of it, so once the
/// revocation commits, nothing the key started is still to write.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revoking_a_key_waits_for_a_reservation_it_is_writing() {
    let books = Books::new().await;
    books.units("daily", "tokens").await;
    books.reserve("first", "tokens", 1).await;
    // The reservation finds its key, then waits at the budget's spend, which the test holds.
    let holding = hold_spend(books.pool(), &books.org.id, "daily").await;
    let reserving = {
        let pool = pool::connect(&DatabaseConfig {
            url: books.org.database.url(),
            pool_size: 2,
            timeout: Duration::from_secs(30),
        })
        .unwrap();
        let tenants = Tenants::new(pool, books.clock.clone());
        let tenant = books.org.id.clone();
        let manager = books.manager.clone();
        tokio::spawn(async move {
            let request = Books::request("in-flight", "tokens", 1);
            tenants.get(tenant).reserve(&manager, &request).await
        })
    };
    wait_for_lock_waits(books.pool(), 1).await;

    let mut revoking = pin!(async {
        allowed(
            books
                .tenant()
                .revoke_key(&admin(), &decode(json!("manager")))
                .await,
        )
    });
    // The revocation waits on the key's share, with the reservation still waiting on the spend.
    tokio::select! {
        revoked = &mut revoking => panic!("revoked under a reservation in flight: {revoked:?}"),
        () = wait_for_lock_waits(books.pool(), 2) => {}
    }
    holding.rollback().await.unwrap();

    assert!(
        matches!(reserving.await.unwrap(), Ok(Ok(Ok(_)))),
        "the reservation in flight wasn't granted"
    );
    assert_eq!(revoking.await, Ok(()));
    let request = Books::request("after", "tokens", 1);
    assert_eq!(
        refusal(books.tenant().reserve(&books.manager, &request).await),
        Err(Refused::Unauthenticated)
    );
}

/// A call that waits for a connection, while a call on another replica begins after it and
/// commits first, takes its moment once it runs: the time it was made would fall before the
/// window the other call opened, and charge an empty window instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn times_a_call_when_it_runs_not_when_it_waited_for_a_connection() {
    let org = Org::new(october()).await;
    let first = org.tenant();
    let spender = create_key(&first, "spender", KeyRole::Spender, None, None).await;
    let tokens = decode(json!({ "id": "tokens", "vendor": "acme", "vendorMeter": "tokens" }));
    allowed(first.define_meter(&admin(), &tokens).await).unwrap();
    // Unanchored: the budget's windows start at its first reservation.
    let hourly = decode(json!({
        "id": "hourly", "meters": ["tokens"], "unit": "units", "limit": 10, "labels": {},
        "splitBy": [],
        "window": { "length": { "_tag": "Duration", "milliseconds": HOUR }, "anchor": null },
    }));
    allowed(first.define_budget(&admin(), &hourly).await).unwrap();

    // A second replica, on the same clock, whose only connection the test holds.
    let pool = pool::connect(&DatabaseConfig {
        url: org.database.url(),
        pool_size: 1,
        timeout: Duration::from_secs(30),
    })
    .unwrap();
    let held = pool.acquire().await.unwrap();
    let waiting = Tenants::new(pool.clone(), Clock::new(org.clock.clone()));
    let early = decode(json!({ "id": "early", "quantities": { "tokens": 10 }, "labels": {} }));
    let mut early =
        pin!(async { allowed(waiting.get(org.id.clone()).reserve(&spender, &early).await,) });
    // Started once, it is left waiting for the held connection.
    std::future::poll_fn(|context| {
        assert!(early.as_mut().poll(context).is_pending());
        Poll::Ready(())
    })
    .await;

    org.clock.advance(1000);
    let late = decode(json!({ "id": "late", "quantities": { "tokens": 10 }, "labels": {} }));
    let late = allowed(first.reserve(&spender, &late).await);
    assert_eq!(
        late.map(|grant| grant.reserved_at.get()),
        Ok(october() + 1000)
    );
    drop(held);

    // It runs in the window the late call opened, which that call filled.
    let early = early.await;
    assert!(
        matches!(early, Err(ReserveError::Denied(_))),
        "the call that waited was answered {early:?}"
    );
}

/// The unanchored budgets each round defines, in the order it defines them: not their ids'
/// order, so the table holds them in an order of its own.
const UNANCHORED: [usize; 8] = [5, 2, 7, 0, 3, 6, 1, 4];

/// Whether unanchored budget `budget` counts reservation `reservation`: each counts most
/// reservations, and the reservations' sets of budgets overlap in many ways.
fn counts(reservation: usize, budget: usize) -> bool {
    !(reservation * 7 + budget * 3).is_multiple_of(4)
}

/// Each reservation's first grant on an unanchored budget, or record of spend, anchors it, taking the budgets it
/// anchors in id order, whatever order the table and the request hold them in: reservations
/// that each touch several unanchored budgets, in overlapping sets, never deadlock, every budget
/// anchors once and keeps one window, and spend stays the sum of its charges throughout.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn anchors_many_unanchored_budgets_once_each_however_their_reservations_overlap() {
    let replicas = set_up().await;
    for round in 0..4 {
        for budget in UNANCHORED {
            let meter = if budget.is_multiple_of(2) {
                "tokens"
            } else {
                "calls"
            };
            replicas
                .budget_counting(
                    &format!("r{round}-u{budget}"),
                    meter,
                    1_000_000,
                    None,
                    json!({ format!("b{budget}"): "on" }),
                )
                .await
                .unwrap();
        }

        let reserving = replicas.on_all(96, |tenants, id, key, index| {
            let labels = UNANCHORED
                .iter()
                .filter(|budget| counts(index, **budget))
                .map(|budget| (format!("b{budget}"), json!("on")))
                .collect::<Map<_, _>>();
            let request = decode(json!({
                "id": format!("r{round}-{index}"),
                "quantities": { "tokens": 1 + index % 3, "calls": 1 },
                "labels": labels,
            }));
            async move {
                let tenant = tenants.get(id);
                // One in four records spend already made.
                match key {
                    Caller::Key(key) if index % 4 == 3 => {
                        allowed(tenant.record_spent(&key, &request).await).is_ok()
                    }
                    key @ (Caller::Key(_) | Caller::Person { .. }) => {
                        allowed(tenant.reserve(&key, &request).await).is_ok()
                    }
                }
            }
        });
        let results = checked_throughout(books_agree(&replicas.database.pool), reserving).await;

        assert_eq!(results, [true; 96]);
        let budgets: Vec<(String, Option<i64>, Vec<i64>, i64)> = sqlx::query_as(
            "SELECT b.id, b.first_charged_at, array_agg(DISTINCT s.window_start),
                    sum(s.quantity)::bigint
             FROM budgets b JOIN spend s ON s.tenant_id = b.tenant_id AND s.budget_id = b.id
             WHERE b.tenant_id = $1 AND b.id LIKE $2
             GROUP BY b.id, b.first_charged_at ORDER BY b.id",
        )
        .bind(replicas.id.as_str())
        .bind(format!("r{round}-%"))
        .fetch_all(&replicas.database.pool)
        .await
        .unwrap();
        assert_eq!(budgets.len(), UNANCHORED.len());
        for (id, anchor, windows, spent) in budgets {
            let budget: usize = id[id.len() - 1..].parse().unwrap();
            let expected = (0..96)
                .filter(|index| counts(*index, budget))
                .map(|index| {
                    if budget.is_multiple_of(2) {
                        1 + index % 3
                    } else {
                        1
                    }
                })
                .sum::<usize>();
            let anchor = anchor.unwrap_or_else(|| panic!("{id} never anchored"));
            assert_eq!(windows, [anchor], "{id}'s windows");
            assert_eq!(spent, i64::try_from(expected).unwrap(), "{id}'s spend");
        }
    }
    assert_eq!(
        spend_off_its_charges(&replicas.database.pool).await,
        Vec::<String>::new()
    );
}

/// Reserving and settling post to the spend rows of a reservation's budgets in one order, the
/// bytes of their ids: `gpt-5` before `gpt4`, though a language's collation, which passes over
/// the hyphen, puts `gpt4` first. Reservations and settlements over both, at once, never
/// deadlock and count exactly.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reserves_and_settles_on_budgets_whose_ids_sort_apart_by_bytes_and_by_language() {
    let replicas = set_up().await;
    let (bytes, language): (bool, bool) =
        sqlx::query_as("SELECT 'gpt-5' < 'gpt4' COLLATE \"C\", 'gpt-5' > 'gpt4'")
            .fetch_one(&replicas.database.pool)
            .await
            .unwrap();
    assert!(
        bytes && language,
        "the database's collation must sort the pair apart from their bytes for this test to \
         mean anything"
    );
    for id in ["gpt-5", "gpt4"] {
        replicas.meter(id).await;
        replicas
            .budget(id, id, 1_000_000_000, Some(today()))
            .await
            .unwrap();
    }
    let quantities = |index: usize| json!({ "gpt-5": 1 + index % 4, "gpt4": 1 + index % 3 });
    let settle = |prefix: &'static str| {
        replicas.on_all(60, move |tenants, id, key, index| {
            let request = decode(json!({
                "id": format!("{prefix}{index}"),
                "quantities": { "gpt-5": index % 5, "gpt4": index % 7 },
            }));
            async move { allowed(tenants.get(id).settle(&key, &request).await) }
        })
    };

    let old = replicas.reserve_all(60, "old", quantities).await;
    assert_eq!(granted(&old), 60);
    let (settled, reserved) =
        tokio::join!(settle("old"), replicas.reserve_all(60, "new", quantities));
    assert!(settled.iter().all(Result::is_ok), "{settled:?}");
    assert_eq!(granted(&reserved), 60);
    let (settled, reserved) =
        tokio::join!(settle("new"), replicas.reserve_all(60, "more", quantities));
    assert!(settled.iter().all(Result::is_ok), "{settled:?}");
    assert_eq!(granted(&reserved), 60);

    let sum = |each: fn(usize) -> usize| u64::try_from((0..60).map(each).sum::<usize>()).unwrap();
    assert_eq!(
        replicas.quantity("gpt-5").await,
        2 * sum(|index| index % 5) + sum(|index| 1 + index % 4)
    );
    assert_eq!(
        replicas.quantity("gpt4").await,
        2 * sum(|index| index % 7) + sum(|index| 1 + index % 3)
    );
    assert_eq!(
        spend_off_its_charges(&replicas.database.pool).await,
        Vec::<String>::new()
    );
}

/// A minute, in milliseconds.
const MINUTE: i64 = 60 * 1000;

/// How many price changes the three-way load makes; each replica's job takes a quarter as many
/// turns meanwhile.
const PRICE_CHANGES: usize = 240;

/// Every charge of a budget in micro-dollars whose line had no price when it was reserved.
async fn unpriced_charges(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT c.budget_id || ' counts ' || c.reservation_id || ' ' || c.meter_id
                || ' with no price'
         FROM charges c
         JOIN budgets b ON b.tenant_id = c.tenant_id AND b.id = c.budget_id
         JOIN reservations r ON r.tenant_id = c.tenant_id AND r.id = c.reservation_id
         WHERE b.meter_id IS NULL
           AND NOT EXISTS (SELECT 1 FROM prices p
                           WHERE p.tenant_id = c.tenant_id AND p.meter_id = c.meter_id
                             AND p.starts_at <= r.reserved_at)",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Setting a price (some before a meter's first, which moves the price its budgets hold),
/// removing one, and the job's passes (each first moving its budget's held prices down to their
/// meters' first) take prices, then budget meters, then budgets, each in one order: under all
/// three at once, nothing deadlocks, every budget in micro-dollars counts only priced lines
/// throughout, and once the job has passed over each budget, every held price is its meter's
/// first and every charge its line's cost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keeps_every_budget_priced_with_no_deadlock_while_prices_change_and_the_job_passes() {
    let replicas = set_up().await;
    for meter in ["tokens", "calls"] {
        replicas.price(meter, today(), 1).await;
    }
    replicas.dollars("m-both", &["tokens", "calls"]).await;
    replicas.dollars("m-tokens", &["tokens"]).await;
    replicas.dollars("m-calls", &["calls"]).await;
    replicas.dollars("m-gone", &["tokens"]).await;
    allowed(
        replicas
            .first()
            .set_budget_status(
                &replicas.manager,
                &decode(json!("m-gone")),
                BudgetStatus::Archived,
            )
            .await,
    )
    .unwrap();
    let reserved = replicas
        .reserve_all(
            40,
            "r",
            |index| json!({ "tokens": 1 + index % 4, "calls": 1 }),
        )
        .await;
    assert_eq!(granted(&reserved), 40);

    // Even calls change tokens' prices and odd ones calls'. A third set a price before the
    // meter's first, a third one inside today's window, and a third remove the price the
    // call two before set, if it is there and no budget holds it.
    let manager = replicas.manager.clone();
    let changing = replicas.on_all(PRICE_CHANGES, |tenants, id, _, index| {
        let manager = manager.clone();
        async move {
            let tenant = tenants.get(id);
            let meter = ["tokens", "calls"][index % 2];
            let at = i64::try_from(index).unwrap();
            let set = |starts_at: i64| {
                decode(json!({
                    "meter": meter, "startsAt": starts_at,
                    "microdollars": 1 + index % 5, "units": 1,
                }))
            };
            match (index / 2) % 3 {
                0 => format!(
                    "{:?}",
                    answer(
                        tenant
                            .set_price(&manager, &set(today() - (at + 1) * MINUTE))
                            .await
                    )
                ),
                1 => format!(
                    "{:?}",
                    answer(
                        tenant
                            .set_price(&manager, &set(today() + (at + 1) * 1000))
                            .await
                    )
                ),
                _ => format!(
                    "{:?}",
                    answer(
                        tenant
                            .remove_price(
                                &manager,
                                &decode(json!(meter)),
                                decode(json!(today() - (at - 3) * MINUTE)),
                            )
                            .await
                    )
                ),
            }
        }
    });
    let passing = async {
        let mut turns = JoinSet::new();
        for pool in &replicas.pools {
            let pool = pool.clone();
            let clock = replicas.job_clock.clone();
            turns.spawn(async move {
                let mut passes = Vec::new();
                for _ in 0..PRICE_CHANGES / 4 {
                    passes.extend(next_turn(&pool, &clock).await);
                }
                passes
            });
        }
        turns.join_all().await
    };
    let pool = replicas.database.pool.clone();
    let check = || {
        let pool = pool.clone();
        async move {
            let mut wrong = spend_off_its_charges(&pool).await;
            wrong.extend(unpriced_charges(&pool).await);
            wrong
        }
    };
    let (changes, passes) =
        checked_throughout(check, async { tokio::join!(changing, passing) }).await;

    assert!(
        changes.iter().all(|change| change.starts_with("Ok(")),
        "{changes:?}"
    );
    for (budget, pass) in passes.into_iter().flatten() {
        pass.unwrap_or_else(|error| panic!("a pass over {budget} failed: {error}"));
    }
    // Once the changes stop, and the leases of passes that raced them have run out, the job
    // passes over every budget they left due, each until a pass finishes with nothing left to
    // add, which clears its mark, and none races with nothing running.
    sqlx::query("UPDATE budgets SET due_at = 0 WHERE reconcile_due")
        .execute(&pool)
        .await
        .unwrap();
    let mut turns = 0;
    while let Some((budget, pass)) = next_turn(&replicas.pools[0], &replicas.job_clock).await {
        let pass = pass.unwrap_or_else(|error| panic!("a pass over {budget} failed: {error}"));
        assert!(
            !pass.raced,
            "the pass over {budget} raced with nothing running"
        );
        turns += 1;
        assert!(turns <= 8, "the job never ran out of budgets to pass over");
    }
    let held_late: Vec<String> = sqlx::query_scalar(
        "SELECT bm.budget_id || ' holds ' || bm.meter_id || ' from ' || bm.price_from
                || ', not its first, ' || f.first
         FROM budget_meters bm
         JOIN (SELECT tenant_id, meter_id, min(starts_at) AS first FROM prices GROUP BY 1, 2) f
           ON f.tenant_id = bm.tenant_id AND f.meter_id = bm.meter_id
         WHERE bm.price_from <> f.first",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(held_late, Vec::<String>::new());
    assert_eq!(charges_off_their_lines(&pool).await, Vec::<String>::new());
    assert_eq!(spend_off_its_charges(&pool).await, Vec::<String>::new());
    assert_eq!(
        deadlocks_once_closed(&replicas.database, &replicas.pools).await,
        0
    );
}

/// A settlement racing a pass that adds the settled line's charge leaves that charge at the
/// estimate the pass read: the settlement can't see the charge the pass hasn't committed. Having
/// added a charge, the pass leaves the budget due, and its next turn puts it right, though it was
/// archived since, which stops its count, and restored.
#[tokio::test]
async fn heals_a_charge_a_settlement_left_at_its_estimate_once_its_budget_is_archived_and_restored()
{
    let books = Books::new().await;
    books.units("a-units", "tokens").await;
    books.reserve("r0", "tokens", 5).await;
    books.reserve("r1", "tokens", 7).await;
    books.units("b-units", "tokens").await;
    // As if b-units' own pass had failed before counting r1: its next turn adds it.
    books.uncharge("b-units", "r1").await;
    books.as_if_its_own_pass_failed("b-units").await;

    // The pass over b-units has read r1's estimate and charged it, but not yet committed, when
    // r1 settles.
    let ((claimed, pass), ()) = books
        .turn_across("b-units", books.settle("r1", "tokens", 20))
        .await;
    assert_eq!(claimed, "b-units");
    assert_eq!(
        pass,
        Pass {
            added: 1,
            ..Pass::default()
        }
    );
    assert_eq!(
        charges_off_their_lines(books.pool()).await,
        ["b-units charges r1 tokens 7, not 20"]
    );
    assert_eq!(books.spent("a-units").await, 25);
    assert_eq!(books.spent("b-units").await, 12);

    books.set_status("b-units", BudgetStatus::Archived).await;
    books.set_status("b-units", BudgetStatus::Active).await;
    assert_eq!(
        books.turn_of("b-units").await,
        Pass {
            corrected: 1,
            ..Pass::default()
        }
    );
    assert_eq!(books.spent("b-units").await, 25);
    books.assert_books_agree().await;
}

/// The admins two of them leave, or three, after each demotes the other at once.
async fn demote_each_other(replicas: &Replicas, one: &PersonId, other: &PersonId, admins: i64) {
    for round in 0..8 {
        let (first, second) = tokio::join!(
            replicas.set_role(round, one, other, PersonRole::Member),
            replicas.set_role(round + 1, other, one, PersonRole::Member),
        );
        let (winner, loser) = match (&first, &second) {
            (Ok(Ok(_)), Err(Refused::Forbidden)) => (one, other),
            (Err(Refused::Forbidden), Ok(Ok(_))) => (other, one),
            _ => panic!("round {round}: one answered {first:?}, the other {second:?}"),
        };
        assert_eq!(replicas.admins().await, (admins - 1, admins - 1));
        replicas
            .set_role(round, winner, loser, PersonRole::Admin)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(replicas.admins().await, (admins, admins));
    }
}

/// A change of a membership locks the caller's row and the target's, in one order, so two
/// admins demoting each other at once run one after the other: the first succeeds, and the
/// second finds its caller no longer an admin. Of two admins that keeps one; of three, two.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lets_only_one_of_two_admins_demoting_each_other_at_once_succeed() {
    let replicas = set_up().await;
    let xena = replicas.add("xena@example.test", PersonRole::Admin).await;
    demote_each_other(&replicas, &admin_id(), &xena, 2).await;

    let yuri = replicas.add("yuri@example.test", PersonRole::Admin).await;
    demote_each_other(&replicas, &xena, &yuri, 3).await;
}

/// Several admins demoting one admin at once move the count of admins once: the first changes
/// the role, and the others find it already changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn counts_an_admin_several_admins_demote_at_once_out_once() {
    let replicas = set_up().await;
    let ada = admin_id();
    let xena = replicas.add("xena@example.test", PersonRole::Admin).await;
    let yuri = replicas.add("yuri@example.test", PersonRole::Admin).await;
    let zoe = replicas.add("zoe@example.test", PersonRole::Admin).await;

    for round in 0..8 {
        let demoted = tokio::join!(
            replicas.set_role(0, &ada, &zoe, PersonRole::Member),
            replicas.set_role(1, &xena, &zoe, PersonRole::Member),
            replicas.set_role(2, &yuri, &zoe, PersonRole::Member),
        );
        for answer in [demoted.0, demoted.1, demoted.2] {
            assert_eq!(answer.unwrap().unwrap().role, PersonRole::Member);
        }
        assert_eq!(replicas.admins().await, (3, 3));
        let recorded: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM changes
             WHERE tenant_id = $1 AND change->>'_tag' = 'MemberRoleChanged'
               AND change->>'person' = $2 AND change->>'after' = 'member'",
        )
        .bind(replicas.id.as_str())
        .bind(zoe.as_str())
        .fetch_one(&replicas.database.pool)
        .await
        .unwrap();
        assert_eq!(recorded, round + 1, "each round records one demotion");

        replicas
            .set_role(0, &ada, &zoe, PersonRole::Admin)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(replicas.admins().await, (4, 4));
    }
}

/// The tenant's count of its admins, against its admins, wherever they differ or it has none.
async fn admins_off(pool: &PgPool, tenant: &TenantId) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT 'counted ' || t.admins || ' admins, of ' || a.admins FROM tenants t,
           LATERAL (SELECT count(*) AS admins FROM memberships m
                    WHERE m.tenant_id = t.id AND m.role = 'admin') a
         WHERE t.id = $1 AND (t.admins <> a.admins OR t.admins < 1)",
    )
    .bind(tenant.as_str())
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Members promoted, demoted, removed, and added back, by one another, and leaving, all at once:
/// the count of admins moves with each change in the change's own statement, so it equals the
/// tenant's admins at every moment, and never falls below one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keeps_the_admin_count_exact_and_above_none_while_roles_change_at_once() {
    let replicas = set_up().await;
    let mut people = vec![(admin_id(), "admin@example.test".to_owned())];
    for (index, role) in [
        PersonRole::Admin,
        PersonRole::Admin,
        PersonRole::Member,
        PersonRole::Member,
        PersonRole::Member,
    ]
    .into_iter()
    .enumerate()
    {
        let email = format!("p{index}@example.test");
        people.push((replicas.add(&email, role).await, email));
    }

    let changing = replicas.on_all(400, |tenants, id, _, index| {
        let caller = crate::support::session_caller(people[index % people.len()].0.clone());
        // Every other removal is the caller's own: leaving.
        let (target, email) = if index % 8 == 2 {
            people[index % people.len()].clone()
        } else {
            people[(index * 5 + 1) % people.len()].clone()
        };
        async move {
            let tenant = tenants.get(id);
            match index % 4 {
                0 => format!(
                    "{:?}",
                    answer(
                        tenant
                            .set_member_role(&caller, &target, PersonRole::Admin)
                            .await
                    )
                ),
                1 => format!(
                    "{:?}",
                    answer(
                        tenant
                            .set_member_role(&caller, &target, PersonRole::Member)
                            .await
                    )
                ),
                2 => format!("{:?}", answer(tenant.remove_member(&caller, &target).await)),
                _ => {
                    let role = if index % 8 == 3 { "admin" } else { "member" };
                    let request = new_member(json!({ "email": email, "role": role }));
                    format!(
                        "{:?}",
                        answer(tenant.add_member(&caller, &request, &Closed, None).await)
                    )
                }
            }
        }
    });
    let pool = replicas.database.pool.clone();
    let tenant = replicas.id.clone();
    let changes = checked_throughout(
        || {
            let pool = pool.clone();
            let tenant = tenant.clone();
            async move { admins_off(&pool, &tenant).await }
        },
        changing,
    )
    .await;

    assert!(
        changes.iter().any(|change| change.starts_with("Ok(Ok(")),
        "no change succeeded: {changes:?}"
    );
    let (counted, admins) = replicas.admins().await;
    assert_eq!(counted, admins);
    assert!(admins >= 1);
}

/// Holds one call's inserts into a table where the test wants them, so a race the stress tests
/// find only by chance happens every time. Triggers on the table make the first transaction to
/// insert into it (the one that takes advisory lock [`Self::CALL`]) wait, before its insert, while
/// the test holds [`Self::BEFORE`], and after it, while the test holds [`Self::AFTER`]. A
/// statement-level trigger fires even when the insert makes no row. Every other transaction's
/// inserts pass.
struct Paused {
    pool: PgPool,
    holder: sqlx::pool::PoolConnection<sqlx::Postgres>,
}

impl Paused {
    const CALL: i64 = 1;
    const BEFORE: i64 = 2;
    const AFTER: i64 = 3;

    /// Pauses inserts into `table`, holding both locks.
    async fn inserts_into(pool: &PgPool, table: &str) -> Self {
        // `table` is the test's own constant.
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "CREATE OR REPLACE FUNCTION pause_insert() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
               IF pg_try_advisory_xact_lock({call}) THEN
                 PERFORM pg_advisory_xact_lock_shared(TG_ARGV[0]::bigint);
               END IF;
               RETURN NULL;
             END $$;
             CREATE TRIGGER pause_before BEFORE INSERT ON {table}
               FOR EACH STATEMENT EXECUTE FUNCTION pause_insert({before});
             CREATE TRIGGER pause_after AFTER INSERT ON {table}
               FOR EACH STATEMENT EXECUTE FUNCTION pause_insert({after});",
            call = Self::CALL,
            before = Self::BEFORE,
            after = Self::AFTER,
        )))
        .execute(pool)
        .await
        .unwrap();
        let mut holder = pool.acquire().await.unwrap();
        sqlx::query("SELECT pg_advisory_lock($1), pg_advisory_lock($2)")
            .bind(Self::BEFORE)
            .bind(Self::AFTER)
            .execute(&mut *holder)
            .await
            .unwrap();
        Self {
            pool: pool.clone(),
            holder,
        }
    }

    /// Waits until the paused call waits on `lock`.
    async fn waiting_on(&self, lock: i64) {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM pg_locks
                            WHERE locktype = 'advisory' AND objid = $1 AND NOT granted)",
        )
        .bind(lock)
        .fetch_one(&self.pool)
        .await
        .unwrap()
        {
            tokio::task::yield_now().await;
        }
    }

    /// Lets the paused call go on past `lock`.
    async fn release(&mut self, lock: i64) {
        sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(lock)
            .execute(&mut *self.holder)
            .await
            .unwrap();
    }
}

/// The last `count` changes the tenant's history recorded, newest first, by tag.
async fn last_changes(replicas: &Replicas, count: i64) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT change->>'_tag' FROM changes WHERE tenant_id = $1 ORDER BY sequence DESC LIMIT $2",
    )
    .bind(replicas.id.as_str())
    .bind(count)
    .fetch_all(&replicas.database.pool)
    .await
    .unwrap()
}

/// A race [`keeps_the_admin_count_exact_and_above_none_while_roles_change_at_once`] finds only by
/// chance, made to happen: an addition's insert finds the person a member, then a removal by
/// another admin ends that membership before the addition reads it back. The addition comes after
/// the removal, so it makes the membership again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_addition_whose_found_membership_is_removed_before_it_reads_it_adds_them_again() {
    let replicas = set_up().await;
    let other = replicas.add("other@example.test", PersonRole::Admin).await;
    let email = "ada@example.test";
    let ada = replicas.add(email, PersonRole::Member).await;
    let mut paused = Paused::inserts_into(&replicas.database.pool, "memberships").await;
    paused.release(Paused::BEFORE).await;

    let adding = tokio::spawn({
        let tenants = replicas.replicas[0].clone();
        let id = replicas.id.clone();
        async move {
            let request = new_member(json!({ "email": email, "role": "member" }));
            answer(
                tenants
                    .get(id)
                    .add_member(&admin(), &request, &Closed, None)
                    .await,
            )
        }
    });
    // The addition's insert has found Ada's membership, and waits.
    paused.waiting_on(Paused::AFTER).await;
    answer(
        replicas.replicas[1]
            .get(replicas.id.clone())
            .remove_member(&crate::support::session_caller(other), &ada)
            .await,
    )
    .unwrap()
    .unwrap();
    paused.release(Paused::AFTER).await;

    let added = adding.await.unwrap().unwrap().unwrap();
    assert_eq!(
        (added.member.person, added.member.role),
        (ada.clone(), PersonRole::Member)
    );
    let role: Option<String> =
        sqlx::query_scalar("SELECT role FROM memberships WHERE tenant_id = $1 AND person_id = $2")
            .bind(replicas.id.as_str())
            .bind(ada.as_str())
            .fetch_optional(&replicas.database.pool)
            .await
            .unwrap();
    assert_eq!(role.as_deref(), Some("member"));
    // The history has the removal, then the addition that came after it.
    assert_eq!(
        last_changes(&replicas, 2).await,
        ["MemberAdded", "MemberRemoved"]
    );
}

/// The same race for a meter: a definition's insert finds the meter defined, then its removal
/// ends it before the definition reads it back. The definition comes after the removal, so it
/// defines the meter again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_definition_whose_found_meter_is_removed_before_it_reads_it_defines_it_again() {
    let replicas = set_up().await;
    replicas.meter("credits").await;
    let mut paused = Paused::inserts_into(&replicas.database.pool, "meters").await;
    paused.release(Paused::BEFORE).await;
    let definition: MeterDefinition =
        decode(json!({ "id": "credits", "vendor": "acme", "vendorMeter": "credits" }));

    let defining = tokio::spawn({
        let tenants = replicas.replicas[0].clone();
        let id = replicas.id.clone();
        let manager = replicas.manager.clone();
        let definition = definition.clone();
        async move { answer(tenants.get(id).define_meter(&manager, &definition).await) }
    });
    paused.waiting_on(Paused::AFTER).await;
    answer(
        replicas.replicas[1]
            .get(replicas.id.clone())
            .remove_meter(&replicas.manager, &decode(json!("credits")))
            .await,
    )
    .unwrap()
    .unwrap();
    paused.release(Paused::AFTER).await;

    assert_eq!(defining.await.unwrap().unwrap().unwrap(), definition);
    assert_eq!(
        last_changes(&replicas, 2).await,
        ["MeterDefined", "MeterRemoved"]
    );
}

/// The same race for a price: setting it finds it set, then its removal ends it before the
/// setting reads it back. The setting comes after the removal, so it sets the price again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn setting_a_price_found_set_and_removed_before_it_reads_it_sets_it_again() {
    let replicas = set_up().await;
    let starts_at = today() - DAY;
    replicas.price("tokens", starts_at, 3).await;
    let mut paused = Paused::inserts_into(&replicas.database.pool, "prices").await;
    paused.release(Paused::BEFORE).await;
    let price: Price = decode(json!({
        "meter": "tokens", "startsAt": starts_at, "microdollars": 3, "units": 1,
    }));

    let setting = tokio::spawn({
        let tenants = replicas.replicas[0].clone();
        let id = replicas.id.clone();
        let manager = replicas.manager.clone();
        let price = price.clone();
        async move { answer(tenants.get(id).set_price(&manager, &price).await) }
    });
    paused.waiting_on(Paused::AFTER).await;
    answer(
        replicas.replicas[1]
            .get(replicas.id.clone())
            .remove_price(
                &replicas.manager,
                &decode(json!("tokens")),
                Timestamp::try_from(starts_at).unwrap(),
            )
            .await,
    )
    .unwrap()
    .unwrap();
    paused.release(Paused::AFTER).await;

    assert_eq!(setting.await.unwrap().unwrap().unwrap(), price);
    assert_eq!(
        last_changes(&replicas, 2).await,
        ["PriceSet", "PriceRemoved"]
    );
}

/// The same race for a budget, which a definition first looks for: it finds none, another call
/// defines it before the insert, so the insert finds it, and a removal of its meter ends it
/// before the definition reads it back. The definition comes after the removal, so it is tried
/// from the start, and finds its meter gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_definition_whose_found_budget_is_removed_before_it_reads_it_is_tried_again() {
    let replicas = set_up().await;
    let mut paused = Paused::inserts_into(&replicas.database.pool, "budgets").await;
    let definition: NewBudget = decode(json!({
        "id": "daily",
        "meters": ["calls"],
        "unit": "units",
        "limit": 100,
        "labels": {},
        "splitBy": [],
        "window": { "length": { "_tag": "Duration", "milliseconds": DAY }, "anchor": null },
    }));

    let defining = tokio::spawn({
        let tenants = replicas.replicas[0].clone();
        let id = replicas.id.clone();
        let manager = replicas.manager.clone();
        let definition = definition.clone();
        async move { answer(tenants.get(id).define_budget(&manager, &definition).await) }
    });
    // It found no budget, and waits to insert one; another call defines it meanwhile.
    paused.waiting_on(Paused::BEFORE).await;
    answer(
        replicas.replicas[1]
            .get(replicas.id.clone())
            .define_budget(&replicas.manager, &definition)
            .await,
    )
    .unwrap()
    .unwrap();
    paused.release(Paused::BEFORE).await;
    // Its insert found that budget; the meter goes, and the budget with it.
    paused.waiting_on(Paused::AFTER).await;
    answer(
        replicas.replicas[1]
            .get(replicas.id.clone())
            .remove_meter(&replicas.manager, &decode(json!("calls")))
            .await,
    )
    .unwrap()
    .unwrap();
    paused.release(Paused::AFTER).await;

    assert!(
        matches!(
            defining.await.unwrap().unwrap(),
            Err(DefineBudgetError::UnknownMeter(ref unknown)) if unknown.meter.as_str() == "calls"
        ),
        "the definition, tried again, found its meter gone"
    );
}

/// The sequence of a person's last recorded change, and of the change that demoted or removed
/// them.
async fn last_change_by_and_demotion_of(
    replicas: &Replicas,
    person: &PersonId,
) -> (Option<i64>, Option<i64>) {
    sqlx::query_as(
        "SELECT
           (SELECT max(sequence) FROM changes WHERE tenant_id = $1 AND actor->>'user' = $2),
           (SELECT min(sequence) FROM changes WHERE tenant_id = $1
              AND ((change->>'_tag' = 'MemberRoleChanged' AND change->>'person' = $2
                    AND change->>'after' = 'member')
                   OR (change->>'_tag' = 'MemberRemoved'
                       AND change->'member'->>'person' = $2)))",
    )
    .bind(replicas.id.as_str())
    .bind(person.as_str())
    .fetch_one(&replicas.database.pool)
    .await
    .unwrap()
}

/// A person's admin change holds a share lock on their membership until it commits, so their
/// demotion or removal waits for each change already under way, and every change after it
/// finds them no longer an admin: in the history, which is in commit order, none of their
/// changes comes after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn commits_no_admin_change_of_a_person_after_their_demotion_or_removal() {
    let replicas = set_up().await;
    for round in 0_u32..8 {
        let xena = replicas
            .add(&format!("xena{round}@example.test"), PersonRole::Admin)
            .await;

        // Xena defines apps on three replicas, one after another on each; once her first has
        // committed, the admin demotes her, or removes her.
        let (started, mut start) = oneshot::channel();
        let mut started = Some(started);
        let mut writes = JoinSet::new();
        for replica in 0..3 {
            let tenants = replicas.replicas[replica].clone();
            let id = replicas.id.clone();
            let caller = crate::support::session_caller(xena.clone());
            let started = if replica == 0 { started.take() } else { None };
            writes.spawn(async move {
                let mut started = started;
                let mut answers = Vec::new();
                for index in 0..8 {
                    let app = decode(json!({ "id": format!("x{round}-{replica}-{index}") }));
                    let answer = refusal(tenants.get(id.clone()).define_app(&caller, &app).await);
                    if let (Ok(()), Some(started)) = (&answer, started.take()) {
                        started.send(()).unwrap();
                    }
                    answers.push(answer);
                }
                answers
            });
        }
        (&mut start).await.expect("Xena's first change commits");
        let removed = if round.is_multiple_of(2) {
            replicas
                .set_role(3, &admin_id(), &xena, PersonRole::Member)
                .await
                .map(|answer| answer.map(|_| ()).map_err(|error| format!("{error:?}")))
        } else {
            answer(
                replicas.replicas[3]
                    .get(replicas.id.clone())
                    .remove_member(&admin(), &xena)
                    .await,
            )
            .map(|answer| answer.map_err(|error| format!("{error:?}")))
        };
        assert_eq!(removed, Ok(Ok(())));
        let answers = writes
            .join_all()
            .await
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();

        let (last, demoted) = last_change_by_and_demotion_of(&replicas, &xena).await;
        let (last, demoted) = (last.expect("Xena changed something"), demoted.unwrap());
        assert!(
            last < demoted,
            "round {round}: Xena's change {last} committed after her demotion, {demoted}"
        );
        let committed = answers.iter().filter(|answer| answer.is_ok()).count();
        let recorded: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM changes WHERE tenant_id = $1 AND actor->>'user' = $2",
        )
        .bind(replicas.id.as_str())
        .bind(xena.as_str())
        .fetch_one(&replicas.database.pool)
        .await
        .unwrap();
        assert_eq!(usize::try_from(recorded).unwrap(), committed);
        assert!(
            answers
                .iter()
                .all(|answer| matches!(answer, Ok(()) | Err(Refused::Forbidden))),
            "{answers:?}"
        );
    }
}

/// Each change takes the next numbers from the tenant's row, which it holds until it commits:
/// so changes made at once from every replica, by people and by keys, are numbered without a
/// gap, and each caller's changes in the order it made them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn numbers_the_history_without_gaps_in_the_order_each_caller_made_its_changes() {
    let replicas = set_up().await;
    let manager = replicas.manager.clone();
    replicas
        .on_all(8, |tenants, id, _, caller| {
            let by = if caller.is_multiple_of(2) {
                admin()
            } else {
                manager.clone()
            };
            async move {
                for index in 0..12 {
                    let app = decode(json!({ "id": format!("h{caller}-{index}") }));
                    allowed(tenants.get(id.clone()).define_app(&by, &app).await);
                }
            }
        })
        .await;

    let changes: Vec<(i64, Option<String>)> = sqlx::query_as(
        "SELECT sequence, change->'app'->>'id' FROM changes WHERE tenant_id = $1 ORDER BY sequence",
    )
    .bind(replicas.id.as_str())
    .fetch_all(&replicas.database.pool)
    .await
    .unwrap();
    let last: i64 = sqlx::query_scalar("SELECT last_change FROM tenants WHERE id = $1")
        .bind(replicas.id.as_str())
        .fetch_one(&replicas.database.pool)
        .await
        .unwrap();
    let sequences = changes
        .iter()
        .map(|(sequence, _)| *sequence)
        .collect::<Vec<_>>();
    assert_eq!(sequences, (1..=last).collect::<Vec<_>>());
    for caller in 0..8 {
        let prefix = format!("h{caller}-");
        let apps = changes
            .iter()
            .filter_map(|(_, app)| app.as_deref()?.strip_prefix(&prefix))
            .map(|index| index.parse::<usize>().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            apps,
            (0..12).collect::<Vec<_>>(),
            "caller {caller}'s changes"
        );
    }
}

/// A client whose first try waits on a full budget's spend retries with the same id, and an
/// admin freezes the budget in between. The freeze judges only writes that start after it, so
/// the first try, which started before, is granted once the budget has room again; the retry
/// must then answer that same grant, not a refusal of its own, or the client would skip the
/// call and never settle a reservation that is charged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answers_a_retry_racing_its_first_try_with_the_first_trys_grant() {
    let org = Org::new(october()).await;
    let tenant = org.tenant();
    let spender = create_key(&tenant, "spender", KeyRole::Spender, None, None).await;
    let tokens = decode(json!({ "id": "tokens", "vendor": "acme", "vendorMeter": "tokens" }));
    allowed(tenant.define_meter(&admin(), &tokens).await).unwrap();
    let budget = decode(json!({
        "id": "daily", "meters": ["tokens"], "unit": "units", "limit": 100, "labels": {},
        "splitBy": [], "window": { "length": { "_tag": "Duration", "milliseconds": DAY },
        "anchor": october() },
    }));
    allowed(tenant.define_budget(&admin(), &budget).await).unwrap();
    let first = decode(json!({ "id": "first", "quantities": { "tokens": 50 }, "labels": {} }));
    allowed(tenant.reserve(&spender, &first).await).unwrap();

    let holding = hold_spend(&org.database.pool, &org.id, "daily").await;
    let try_once = || {
        let (tenants, id, key) = (org.tenants.clone(), org.id.clone(), spender.clone());
        tokio::spawn(async move {
            let request =
                decode(json!({ "id": "retried", "quantities": { "tokens": 40 }, "labels": {} }));
            allowed(tenants.get(id).reserve(&key, &request).await)
        })
    };
    let first_try = try_once();
    wait_for_lock_waits(&org.database.pool, 1).await;
    allowed(
        tenant
            .set_budget_status(&admin(), &decode(json!("daily")), BudgetStatus::Frozen)
            .await,
    )
    .unwrap();
    let retry = try_once();
    wait_for_lock_waits(&org.database.pool, 2).await;
    holding.rollback().await.unwrap();

    let first_answer = first_try
        .await
        .unwrap()
        .expect("the first try started before the freeze");
    let retry_answer = retry
        .await
        .unwrap()
        .expect("the retry answers the first try's grant");
    assert_eq!(json_of(&retry_answer), json_of(&first_answer));
    assert_eq!(
        spend_off_its_charges(&org.database.pool).await,
        Vec::<String>::new()
    );
}

/// The first reservation of a budget with no anchor reads the time, then stalls (here, behind a
/// lock on the budget) for longer than the budget's window, while another call reads the time,
/// plans the budget as never charged, and waits behind it. The first anchors the budget at its
/// own time; the other then finds it anchored a window and more before its own time, and counts
/// in the window that holds its time, never in the first one, which is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn counts_a_reservation_in_its_own_window_when_the_first_anchored_a_window_earlier() {
    let org = Org::new(october()).await;
    let tenant = org.tenant();
    let spender = create_key(&tenant, "spender", KeyRole::Spender, None, None).await;
    let tokens = decode(json!({ "id": "tokens", "vendor": "acme", "vendorMeter": "tokens" }));
    allowed(tenant.define_meter(&admin(), &tokens).await).unwrap();
    let budget = decode(json!({
        "id": "per-second", "meters": ["tokens"], "unit": "units", "limit": 10, "labels": {},
        "splitBy": [], "window": { "length": { "_tag": "Duration", "milliseconds": 1000 },
        "anchor": null },
    }));
    allowed(tenant.define_budget(&admin(), &budget).await).unwrap();

    let mut holding = org.database.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM budgets WHERE tenant_id = $1 AND id = 'per-second' FOR UPDATE")
        .bind(org.id.as_str())
        .fetch_one(&mut *holding)
        .await
        .unwrap();
    let reserve = |id: &'static str| {
        let (tenants, tenant, key) = (org.tenants.clone(), org.id.clone(), spender.clone());
        tokio::spawn(async move {
            let request = decode(json!({ "id": id, "quantities": { "tokens": 10 }, "labels": {} }));
            allowed(tenants.get(tenant).reserve(&key, &request).await)
        })
    };
    let stalled = reserve("stalled");
    wait_for_lock_waits(&org.database.pool, 1).await;
    org.clock.set(october() + 2_300);
    let later = reserve("later");
    wait_for_lock_waits(&org.database.pool, 2).await;
    holding.rollback().await.unwrap();

    assert_eq!(stalled.await.unwrap().unwrap().reserved_at.get(), october());
    assert_eq!(
        later.await.unwrap().unwrap().reserved_at.get(),
        october() + 2_300
    );
    let windows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT window_start, quantity FROM spend WHERE tenant_id = $1 ORDER BY window_start",
    )
    .bind(org.id.as_str())
    .fetch_all(&org.database.pool)
    .await
    .unwrap();
    assert_eq!(windows, [(october(), 10), (october() + 2_000, 10)]);
    assert_eq!(
        spend_off_its_charges(&org.database.pool).await,
        Vec::<String>::new()
    );
}

/// Waits until `task` has finished, or `sessions` sessions on the test's database wait on locks
/// others hold: whichever the code under test does first.
async fn until_done_or_waiting<T>(pool: &PgPool, sessions: i64, task: &JoinHandle<T>) {
    let mut connection = pool.acquire().await.unwrap();
    for _ in 0..500 {
        if task.is_finished() {
            return;
        }
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(&mut *connection)
        .await
        .unwrap();
        if waiting >= sessions {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the task neither finished nor waited on a lock within five seconds");
}

/// A tenant with meter `tokens`, a key to spend with, and budget `daily` over it, with spend of
/// 3 from reservation `seed`.
async fn with_spend() -> (Org, Caller) {
    let org = Org::new(october()).await;
    let tenant = org.tenant();
    let spender = create_key(&tenant, "spender", KeyRole::Spender, None, None).await;
    let tokens = decode(json!({ "id": "tokens", "vendor": "acme", "vendorMeter": "tokens" }));
    allowed(tenant.define_meter(&admin(), &tokens).await).unwrap();
    allowed(tenant.define_budget(&admin(), &day_long("daily")).await).unwrap();
    let seed = decode(json!({ "id": "seed", "quantities": { "tokens": 3 }, "labels": {} }));
    allowed(tenant.reserve(&spender, &seed).await).unwrap();
    (org, spender)
}

/// A budget on `tokens` with room for anything, its windows a day long from the start of
/// October.
fn day_long(id: &str) -> NewBudget {
    decode(json!({
        "id": id, "meters": ["tokens"], "unit": "units", "limit": 1_000_000, "labels": {},
        "splitBy": [], "window": { "length": { "_tag": "Duration", "milliseconds": DAY },
        "anchor": october() },
    }))
}

/// Reserves 3 tokens as `stalled`, on a task of its own.
fn reserve_stalled(org: &Org, spender: &Caller) -> JoinHandle<Result<Reservation, ReserveError>> {
    let (tenants, id, key) = (org.tenants.clone(), org.id.clone(), spender.clone());
    tokio::spawn(async move {
        let request =
            decode(json!({ "id": "stalled", "quantities": { "tokens": 3 }, "labels": {} }));
        allowed(tenants.get(id).reserve(&key, &request).await)
    })
}

/// Defines `late`, as the admin, on a task of its own.
fn define_late(org: &Org) -> JoinHandle<Result<BudgetState, DefineBudgetError>> {
    let (tenants, id) = (org.tenants.clone(), org.id.clone());
    tokio::spawn(async move {
        allowed(
            tenants
                .get(id)
                .define_budget(&admin(), &day_long("late"))
                .await,
        )
    })
}

/// A reservation reads its budgets, then stalls in its write (here, behind a lock on another
/// budget's spend) while a new budget that counts it is defined and passed over. It read the
/// budgets before the new one existed, so it doesn't charge it, and it hasn't committed when the
/// new budget's first pass reads the lines to count, so that pass doesn't see it: unless the
/// definition waits for it, the new budget never counts it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn counts_in_a_new_budget_a_reservation_writing_while_it_is_defined() {
    let (org, spender) = with_spend().await;

    let holding = hold_spend(&org.database.pool, &org.id, "daily").await;
    let stalled = reserve_stalled(&org, &spender);
    wait_for_lock_waits(&org.database.pool, 1).await;
    let defined = define_late(&org);
    until_done_or_waiting(&org.database.pool, 2, &defined).await;
    holding.rollback().await.unwrap();

    stalled.await.unwrap().unwrap();
    let late = defined.await.unwrap().unwrap();
    assert_eq!(late.spend[0].quantity, 6, "late counts seed and stalled");
    assert_eq!(
        allowed(org.tenant().budget(&admin(), &decode(json!("late"))).await)
            .unwrap()
            .spend[0]
            .quantity,
        6
    );
    assert_eq!(
        spend_off_its_charges(&org.database.pool).await,
        Vec::<String>::new()
    );
}

/// A reservation reads its budgets, then reaches its write while a new budget that counts it is
/// being defined, after the definition has fenced reservations off and before it commits. A
/// definition holds its fence only for the moment before its commit, so the test plays its last
/// statements itself: the fence, the history's next number, and the new budget, `late`, a copy
/// of `daily`. The reservation waits for them to commit, finds the organization changed since it
/// read, and plans again, with `late`, which it charges itself: nothing else counts it, since no
/// pass runs over `late`, so had it gone ahead with its first plan, `late` would have no spend.
/// `daily` is anchored, so the reservation writes alone first: that write, finding the
/// organization changed, fails itself, and the write in a transaction finds the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plans_again_a_reservation_that_read_its_budgets_before_a_new_one_committed() {
    let (org, spender) = with_spend().await;

    let mut defining = org.database.pool.begin().await.unwrap();
    for statement in [
        "SELECT 1 FROM tenants WHERE id = $1 FOR UPDATE",
        "UPDATE tenants SET last_change = last_change + 1 WHERE id = $1",
        r#"INSERT INTO budgets
           SELECT (jsonb_populate_record(NULL::budgets, to_jsonb(b)
                                                || '{"id": "late", "name": "late", "name_key": "late"}')).*
           FROM budgets b WHERE b.tenant_id = $1 AND b.id = 'daily'"#,
    ] {
        sqlx::query(statement)
            .bind(org.id.as_str())
            .execute(&mut *defining)
            .await
            .unwrap();
    }
    let stalled = reserve_stalled(&org, &spender);
    wait_for_lock_waits(&org.database.pool, 1).await;
    defining.commit().await.unwrap();

    stalled.await.unwrap().unwrap();
    assert_eq!(
        allowed(org.tenant().budget(&admin(), &decode(json!("late"))).await)
            .unwrap()
            .spend[0]
            .quantity,
        3,
        "stalled charged late itself"
    );
    assert_eq!(
        spend_off_its_charges(&org.database.pool).await,
        Vec::<String>::new()
    );
}

/// A reservation whose budgets are all anchored writes alone, outside a transaction, and charges
/// its budgets' spend rows in id order: here it charges `a-first`, then waits at `b-second`,
/// which another transaction holds and fills. Once that commits, `b-second` has no room, so the
/// write fails itself, and the charge it already made to `a-first` fails with it; the write in a
/// transaction then answers the refusal, as it would have had it come first. Nothing of the
/// reservation is left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writes_nothing_of_a_reservation_that_charged_one_budget_and_found_the_next_full() {
    let org = Org::new(october()).await;
    let pool = &org.database.pool;
    let tenant = org.tenant();
    let spender = create_key(&tenant, "spender", KeyRole::Spender, None, None).await;
    let tokens = decode(json!({ "id": "tokens", "vendor": "acme", "vendorMeter": "tokens" }));
    allowed(tenant.define_meter(&admin(), &tokens).await).unwrap();
    for id in ["a-first", "b-second"] {
        let budget = decode(json!({
            "id": id, "meters": ["tokens"], "unit": "units", "limit": 100, "labels": {},
            "splitBy": [], "window": { "length": { "_tag": "Duration", "milliseconds": DAY },
            "anchor": october() },
        }));
        allowed(tenant.define_budget(&admin(), &budget).await).unwrap();
    }
    let seed = decode(json!({ "id": "seed", "quantities": { "tokens": 3 }, "labels": {} }));
    allowed(tenant.reserve(&spender, &seed).await).unwrap();

    let mut filling = pool.begin().await.unwrap();
    sqlx::query("UPDATE spend SET quantity = 100 WHERE tenant_id = $1 AND budget_id = 'b-second'")
        .bind(org.id.as_str())
        .execute(&mut *filling)
        .await
        .unwrap();
    let stalled = reserve_stalled(&org, &spender);
    wait_for_lock_waits(pool, 1).await;
    // It charged `a-first` before it waited: it holds that row.
    let held = sqlx::query(
        "SELECT 1 FROM spend WHERE tenant_id = $1 AND budget_id = 'a-first' FOR UPDATE NOWAIT",
    )
    .bind(org.id.as_str())
    .execute(pool)
    .await
    .unwrap_err();
    assert_eq!(
        held.as_database_error().unwrap().code().as_deref(),
        Some("55P03"),
        "a-first's spend row isn't held: {held}"
    );
    filling.commit().await.unwrap();

    let answer = stalled.await.unwrap();
    assert_matches(
        &answer,
        &json!({ "Err": {
            "_tag": "Denied", "budget": "b-second", "unit": "units", "limit": 100, "spent": 100,
            "requested": 3, "frozen": false,
        } }),
    );
    let spend: Vec<(String, i64)> = sqlx::query_as(
        "SELECT budget_id, quantity FROM spend WHERE tenant_id = $1 ORDER BY budget_id",
    )
    .bind(org.id.as_str())
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(spend, [("a-first".into(), 3), ("b-second".into(), 100)]);
    let left: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM reservations WHERE tenant_id = $1 AND id = 'stalled')
              + (SELECT count(*) FROM reservation_lines
                 WHERE tenant_id = $1 AND reservation_id = 'stalled')
              + (SELECT count(*) FROM charges WHERE tenant_id = $1 AND reservation_id = 'stalled')",
    )
    .bind(org.id.as_str())
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(left, 0, "the refused reservation left rows");
}

/// Waits until `sessions` sessions on the test's database wait on a lock held by a session that
/// itself waits on a lock.
async fn wait_for_waits_behind_a_waiter(pool: &PgPool, sessions: i64) {
    let mut connection = pool.acquire().await.unwrap();
    for _ in 0..500 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity a
             WHERE a.datname = current_database() AND a.wait_event_type = 'Lock'
               AND EXISTS (SELECT 1 FROM pg_stat_activity b
                           WHERE b.pid = ANY (pg_blocking_pids(a.pid))
                             AND b.wait_event_type = 'Lock')",
        )
        .fetch_one(&mut *connection)
        .await
        .unwrap();
        if waiting >= sessions {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("fewer than {sessions} sessions waited behind a waiting session within five seconds");
}

/// A reservation's first try, writing alone, takes its id before it charges anything, so retries
/// with the same id that arrive while it waits at a spend row wait on the id, behind it. Once it
/// commits, each retry finds the id taken: its write alone fails itself, and the write in a
/// transaction answers as it always has, the first try's grant again for the same request, and a
/// conflict for another. A retry after the first try committed answers the grant from its read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answers_retries_waiting_on_a_first_try_that_writes_alone_with_its_grant_or_a_conflict() {
    let (org, spender) = with_spend().await;
    let pool = &org.database.pool;
    let try_with = |tokens: u64| {
        let (tenants, id, key) = (org.tenants.clone(), org.id.clone(), spender.clone());
        tokio::spawn(async move {
            let request = decode(
                json!({ "id": "retried", "quantities": { "tokens": tokens }, "labels": {} }),
            );
            allowed(tenants.get(id).reserve(&key, &request).await)
        })
    };

    let holding = hold_spend(pool, &org.id, "daily").await;
    let first = try_with(40);
    wait_for_lock_waits(pool, 1).await;
    let same = try_with(40);
    let other = try_with(41);
    wait_for_waits_behind_a_waiter(pool, 2).await;
    holding.rollback().await.unwrap();

    let first = first.await.unwrap().expect("the first try is granted");
    assert_eq!(json_of(&same.await.unwrap()), json_of(&Ok::<_, ()>(&first)));
    assert!(
        matches!(
            other.await.unwrap(),
            Err(ReserveError::ReservationConflict(_))
        ),
        "a retry with other quantities isn't a conflict"
    );
    let after = try_with(40).await.unwrap();
    assert_eq!(json_of(&after), json_of(&Ok::<_, ()>(&first)));
    let spent: i64 = sqlx::query_scalar(
        "SELECT quantity FROM spend WHERE tenant_id = $1 AND budget_id = 'daily'",
    )
    .bind(org.id.as_str())
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(spent, 3 + 40, "charged once");
    assert_eq!(spend_off_its_charges(pool).await, Vec::<String>::new());
}
