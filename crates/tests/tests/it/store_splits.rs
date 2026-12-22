//! A budget's state when its window has more splits than an answer shows: the ones that spent the
//! most, how many there are, and what all of them spent together, from every call that answers a
//! budget's state.

use serde_json::{Value, json};
use tidegate_domain::access::Caller;
use tidegate_domain::model::{BudgetState, BudgetStatus, KeyRole};
use tidegate_domain::num::Quantity;
use tidegate_domain::rules::budget::MAX_SPLITS;

use crate::store_ledger_fixture::{
    DAY, HOUR, MEMBER_EACH, Org, admin, allowed, create_key, decode, json_of, make_reservations,
    october,
};
use crate::store_support::statements;

/// How many splits a budget here has, unless its test says otherwise: two more than one answer
/// shows.
const MADE: u64 = MAX_SPLITS as u64 + 2;

/// What every split together spent: one unit for the first, two for the second, and so on.
const SPENT: u64 = MADE * (MADE + 1) / 2;

/// An organization at 09:00 on October 1, with reservations of `tokens` in its first hour, a
/// millisecond apart, each its own `member`'s: `m00001` spent 1, `m00002` spent 2, and so on.
struct Crowd {
    org: Org,
    manager: Caller,
}

impl Crowd {
    /// One with `made` members.
    async fn of(made: u64) -> Self {
        let org = Org::new(october() + 9 * HOUR).await;
        let manager = create_key(&org.tenant(), "manager", KeyRole::Manager, None, None).await;
        let meter = decode(json!({ "id": "tokens", "vendor": "acme", "vendorMeter": "tokens" }));
        allowed(org.tenant().define_meter(&manager, &meter).await).unwrap();
        let pool = &org.database.pool;
        let made = usize::try_from(made).unwrap();
        make_reservations(pool, &org.id, "tokens", october() + HOUR, made, MEMBER_EACH).await;
        sqlx::query(
            "UPDATE reservation_lines SET estimate = substr(reservation_id, 6)::bigint
             WHERE tenant_id = $1",
        )
        .bind(org.id.as_str())
        .execute(pool)
        .await
        .unwrap();
        Self { org, manager }
    }

    /// Defines a day-long budget of `tokens` in units, split by the labels `by`.
    async fn budget(&self, id: &str, by: Value) -> BudgetState {
        self.narrowed(id, json!({}), by).await
    }

    /// Defines one that counts only the reservations with `labels`.
    async fn narrowed(&self, id: &str, labels: Value, by: Value) -> BudgetState {
        let definition = decode(json!({
            "id": id, "name": id, "meters": ["tokens"], "unit": "units", "limit": 1_000_000,
            "labels": labels, "splitBy": by,
            "window": { "length": { "_tag": "Duration", "milliseconds": DAY }, "anchor": october() },
        }));
        allowed(
            self.org
                .tenant()
                .define_budget(&self.manager, &definition)
                .await,
        )
        .unwrap()
    }

    async fn price(&self, starts_at: i64, microdollars: u64) {
        let price = decode(json!({
            "meter": "tokens", "startsAt": starts_at, "microdollars": microdollars, "units": 1,
        }));
        allowed(self.org.tenant().set_price(&self.manager, &price).await).unwrap();
    }

    async fn read(&self, id: &str, caller: &Caller) -> BudgetState {
        allowed(self.org.tenant().budget(caller, &decode(json!(id))).await).unwrap()
    }

    /// The list, which a person reads in a transaction, and a key, once its organization is
    /// cached, in one statement: both answer the same.
    async fn list(&self) -> Vec<BudgetState> {
        let tenant = self.org.tenant();
        let read = allowed(tenant.budgets(&admin()).await);
        allowed(tenant.budgets(&self.manager).await);
        let (cached, sent) = statements(tenant.budgets(&self.manager)).await;
        assert_eq!(sent, 1);
        assert!(
            allowed(cached) == read,
            "the cached list isn't the one a person reads"
        );
        read
    }
}

/// The quantities a budget's state shows, the least first.
fn quantities(state: &BudgetState) -> Vec<u64> {
    let mut shown = state
        .spend
        .iter()
        .map(|spend| spend.quantity)
        .collect::<Vec<_>>();
    shown.sort_unstable();
    shown
}

#[tokio::test]
async fn every_answer_of_a_budget_shows_the_splits_that_spent_the_most_and_totals_them_all() {
    let crowd = Crowd::of(MADE).await;
    let tenant = crowd.org.tenant();
    let id = decode(json!("by-member"));

    let defined = crowd.budget("by-member", json!(["member"])).await;

    // The two that spent the least are left out, though every one is counted.
    assert_eq!(quantities(&defined), (3..=MADE).collect::<Vec<_>>());
    assert_eq!(defined.splits, MADE);
    assert_eq!(
        json_of(&defined.total),
        json!({ "quantity": SPENT, "microdollars": 0, "unpriced": SPENT }),
    );

    // A person reads it in a transaction, and a key, once its organization is cached, in one
    // statement; both answer the same.
    assert_eq!(crowd.read("by-member", &admin()).await, defined);
    crowd.read("by-member", &crowd.manager).await;
    let (cached, sent) = statements(crowd.read("by-member", &crowd.manager)).await;
    assert_eq!((cached, sent), (defined.clone(), 1));

    // So does every call that changes it.
    let raised = allowed(
        tenant
            .set_budget_limit(&admin(), &id, Quantity::new(2_000_000).unwrap())
            .await,
    )
    .unwrap();
    let frozen = allowed(
        tenant
            .set_budget_status(&admin(), &id, BudgetStatus::Frozen)
            .await,
    )
    .unwrap();
    let renamed = allowed(
        tenant
            .rename_budget(&admin(), &id, &decode(json!("Members")))
            .await,
    )
    .unwrap();
    let alerted = allowed(
        tenant
            .set_budget_alerts(&admin(), &id, &decode(json!([])))
            .await,
    )
    .unwrap();
    for changed in [raised, frozen, renamed, alerted] {
        assert_eq!(changed.spend, defined.spend);
        assert_eq!((changed.splits, changed.total), (MADE, defined.total));
    }
}

/// Takes each budget's first split, then each one's second, and so on, until it holds the most an
/// answer shows, over every budget.
#[tokio::test]
async fn a_list_with_more_splits_than_it_shows_shares_them_equally() {
    let crowd = Crowd::of(MADE).await;
    crowd.budget("a-whole", json!([])).await;
    crowd.budget("b-split", json!(["member"])).await;
    crowd.budget("c-split", json!(["member"])).await;

    let list = crowd.list().await;

    let shown = list.iter().map(quantities).collect::<Vec<_>>();
    let highest = |count: u64| (MADE - count + 1..=MADE).collect::<Vec<_>>();
    let half = u64::try_from(MAX_SPLITS / 2).unwrap();
    assert_eq!(shown, [vec![SPENT], highest(half), highest(half - 1)]);
    assert_eq!(
        list.iter().map(|state| state.splits).collect::<Vec<_>>(),
        [1, MADE, MADE]
    );
    assert!(list.iter().all(|state| state.total.quantity == SPENT));
}

/// However unevenly the budgets split, and whether or not one is archived.
#[tokio::test]
async fn a_list_leaves_no_split_out_while_they_all_fit() {
    let made = u64::try_from(MAX_SPLITS).unwrap() - 2;
    let crowd = Crowd::of(made).await;
    let one = json!({ "member": "m00001" });
    crowd.budget("every", json!(["member"])).await;
    crowd.narrowed("one", one.clone(), json!(["member"])).await;
    crowd.narrowed("shelved", one, json!(["member"])).await;
    let shelved = decode(json!("shelved"));
    allowed(
        crowd
            .org
            .tenant()
            .set_budget_status(&admin(), &shelved, BudgetStatus::Archived)
            .await,
    )
    .unwrap();

    let list = crowd.list().await;

    let shown = list.iter().map(quantities).collect::<Vec<_>>();
    assert_eq!(shown, [(1..=made).collect(), vec![1], vec![1]]);
}

#[tokio::test]
async fn a_list_shows_every_budgets_highest_split_however_many_budgets_there_are() {
    let crowd = Crowd::of(2).await;
    crowd.budget("b", json!(["member"])).await;
    // As many more like it as one answer shows splits, copied row for row.
    for copied in [
        "INSERT INTO budgets SELECT (jsonb_populate_record(b, jsonb_build_object(
           'id', 'b' || n, 'name', 'b' || n, 'name_key', 'b' || n))).*
         FROM budgets b, generate_series(1, $2::int) n WHERE b.tenant_id = $1 AND b.id = 'b'",
        "INSERT INTO spend SELECT (jsonb_populate_record(s, jsonb_build_object(
           'budget_id', 'b' || n))).*
         FROM spend s, generate_series(1, $2::int) n WHERE s.tenant_id = $1 AND s.budget_id = 'b'",
    ] {
        sqlx::query(copied)
            .bind(crowd.org.id.as_str())
            .bind(i32::try_from(MAX_SPLITS).unwrap())
            .execute(&crowd.org.database.pool)
            .await
            .unwrap();
    }

    let list = crowd.list().await;

    assert_eq!(list.len(), MAX_SPLITS + 1);
    assert!(list.iter().all(|state| quantities(state) == [2]));
    assert!(list.iter().all(|state| state.splits == 2));
}

/// A window whose meter's price changes in it is priced from its charges, not its spend: each
/// split shown at the prices of its own reservations, and the total at those of every one, with
/// what was reserved before the first price.
#[tokio::test]
async fn a_total_prices_every_split_when_the_price_changes_inside_the_window() {
    let crowd = Crowd::of(MADE).await;
    // Members 1 to 400 reserved before there was a price, 401 to 700 at the first, and the rest at
    // the second.
    let start = october() + HOUR;
    crowd.price(start + 400, 2).await;
    crowd.price(start + 700, 5).await;

    let state = crowd.budget("by-member", json!(["member"])).await;

    let up_to = |n: u64| n * (n + 1) / 2;
    assert_eq!(state.splits, MADE);
    assert_eq!(
        json_of(&state.total),
        json!({
            "quantity": SPENT,
            "microdollars": 2 * (up_to(700) - up_to(400)) + 5 * (SPENT - up_to(700)),
            "unpriced": up_to(400),
        }),
    );
    let of = |member: &str| {
        let split = decode(json!({ "member": member }));
        let shown = state.spend.iter().find(|spend| spend.split == split);
        shown.map(|spend| (spend.quantity, spend.microdollars, spend.unpriced))
    };
    assert_eq!(of("m00002"), None);
    assert_eq!(of("m00400"), Some((400, 0, 400)));
    assert_eq!(of("m00401"), Some((401, 802, 0)));
    assert_eq!(of("m00701"), Some((701, 3_505, 0)));
}
