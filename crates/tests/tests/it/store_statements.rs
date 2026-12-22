//! How many statements each call to a tenant sends: the round trips it makes to Postgres, which
//! set how long it takes, and how long a write holds the rows it changes. Each test pins one
//! call's count, so a change that adds a statement to a call fails here, and one that removes
//! some changes a number in its diff. None of them grows with how many budgets or meters a call
//! touches, except the passes a change runs over each budget it affects.
//!
//! A count is every statement but a transaction's `BEGIN`, which sqlx sends unlogged (see
//! `store_support`): finding the caller, the call's own statements, and any `COMMIT`. The callers
//! here are keys, whose lookup is one statement, as a person's membership is.

use serde_json::{Value, json};
use tidegate_domain::access::Caller;
use tidegate_domain::errors::{ReserveError, UnknownMeter};
use tidegate_domain::ids::Email;
use tidegate_domain::model::{AlertSet, KeyRole, Reservation};
use tidegate_domain::rules::spend::MAX_REPORT_BYTES;
use tidegate_domain::site::Origin;

use crate::store_ledger_fixture::{
    HOUR, Org, admin, allowed, create_key, decode, hash_of, member, october,
};
use crate::store_support::statements;

/// A day-long window anchored at October 1, in a budget definition's JSON.
fn daily() -> Value {
    json!({ "length": { "_tag": "Duration", "milliseconds": 24 * HOUR }, "anchor": october() })
}

/// A tenant at 09:00 on October 1, with a manager key.
struct Shop {
    org: Org,
    manager: Caller,
}

impl Shop {
    async fn new() -> Self {
        let org = Org::new(october() + 9 * HOUR).await;
        let manager = create_key(&org.tenant(), "manager", KeyRole::Manager, None, None).await;
        Self { org, manager }
    }

    /// Defines a meter of vendor `acme`, priced from the epoch at `microdollars` a million.
    async fn priced_meter(&self, id: &str, microdollars: u64) {
        let meter = decode(json!({ "id": id, "vendor": "acme", "vendorMeter": id }));
        allowed(self.org.tenant().define_meter(&self.manager, &meter).await).unwrap();
        let price = decode(json!({
            "meter": id, "startsAt": 0, "microdollars": microdollars, "units": 1_000_000,
        }));
        allowed(self.org.tenant().set_price(&self.manager, &price).await).unwrap();
    }

    /// The definition of a budget from the fields given, over no labels, with no app,
    /// environment, or split, and a day-long window anchored at October 1, unless they say
    /// otherwise.
    fn definition(fields: &Value) -> Value {
        let mut definition = json!({
            "limit": 1_000_000_000_000_u64,
            "app": null,
            "environment": null,
            "labels": {},
            "splitBy": [],
            "window": daily(),
        });
        for (key, value) in fields.as_object().expect("an object of fields") {
            definition[key] = value.clone();
        }
        definition
    }

    async fn budget(&self, fields: &Value) {
        let definition = decode(Self::definition(fields));
        allowed(
            self.org
                .tenant()
                .define_budget(&self.manager, &definition)
                .await,
        )
        .unwrap();
    }

    async fn reserve(&self, key: &Caller, request: &Value) -> Result<Reservation, ReserveError> {
        allowed(
            self.org
                .tenant()
                .reserve(key, &decode(request.clone()))
                .await,
        )
    }

    /// A key for app `summarizer`, defining the app.
    async fn summarizer(&self) -> Caller {
        let app = decode(json!({ "id": "summarizer" }));
        allowed(self.org.tenant().define_app(&self.manager, &app).await);
        create_key(
            &self.org.tenant(),
            "summarizer-key",
            KeyRole::Spender,
            Some("summarizer"),
            None,
        )
        .await
    }
}

/// The bench's tenant: meters `tokens-in` and `tokens-out`, priced; a monthly budget in
/// micro-dollars over both, anchored at its first reservation; and a daily budget in units on
/// `tokens-in`, split by customer.
async fn bench() -> Shop {
    let shop = Shop::new().await;
    shop.priced_meter("tokens-in", 2_500_000).await;
    shop.priced_meter("tokens-out", 10_000_000).await;
    shop.budget(&json!({
        "id": "monthly-dollars",
        "meters": ["tokens-in", "tokens-out"],
        "unit": "microdollars",
        "window": { "length": { "_tag": "Months", "count": 1 }, "anchor": null },
    }))
    .await;
    shop.budget(&json!({
        "id": "daily-by-customer",
        "meters": ["tokens-in"],
        "unit": "units",
        "splitBy": ["customer"],
    }))
    .await;
    shop
}

/// The bench's reservation: one meter, which both budgets count.
fn bench_reservation(id: &str) -> Value {
    json!({ "id": id, "quantities": { "tokens-in": 1000 }, "labels": { "customer": "c1" } })
}

#[tokio::test]
async fn a_reservation_in_the_benchs_shape() {
    let shop = bench().await;
    // The first reservation anchors the monthly budget, which then has its anchor.
    shop.reserve(&shop.manager, &bench_reservation("warm"))
        .await
        .unwrap();

    let (first, cold) = statements(shop.reserve(&shop.manager, &bench_reservation("r1"))).await;
    let (second, warm) = statements(shop.reserve(&shop.manager, &bench_reservation("r2"))).await;

    // On a cold tenant snapshot, loading the snapshot and writing the reservation (2 statements);
    // once warm, one auto-committed statement verifies the key, tenant generation, budgets, and
    // spend atomically in Postgres.
    first.unwrap();
    second.unwrap();
    assert_eq!((cold, warm), (2, 1));
}

#[tokio::test]
async fn a_reservation_that_anchors_a_budget() {
    let shop = bench().await;

    let (granted, count) = statements(shop.reserve(&shop.manager, &bench_reservation("r1"))).await;

    // The monthly budget's first reservation anchors it, which Rust checks before the commit:
    // finding the key, reading the facts, the write, inside a transaction, and the commit.
    granted.unwrap();
    assert_eq!(count, 4);
}

#[tokio::test]
async fn a_record_of_spend() {
    let shop = bench().await;
    let request = decode(bench_reservation("s1"));

    let tenant = shop.org.tenant();
    let key = hash_of("manager");
    let (recorded, count) = statements(tenant.record_spent(&key, &request)).await;

    // As a reservation that anchors a budget, whichever budgets it touches: finding the key,
    // reading the facts, the write, inside a transaction, and the commit.
    allowed(recorded).unwrap();
    assert_eq!(count, 4);
}

#[tokio::test]
async fn a_refused_reservation() {
    let shop = bench().await;
    shop.reserve(&shop.manager, &bench_reservation("warm"))
        .await
        .unwrap();
    shop.budget(&json!({ "id": "small", "meters": ["tokens-in"], "unit": "units", "limit": 10 }))
        .await;

    let (refused, count) = statements(shop.reserve(&shop.manager, &bench_reservation("r1"))).await;

    // Finding the key and reading the facts; the write alone, which fails itself, not granting
    // the reservation whole; the write again, inside a transaction, which finds the refusal; its
    // rollback; and the denial's record, which counts it as a request.
    assert!(
        matches!(refused, Err(ReserveError::Denied(ref denied)) if denied.budget.as_str() == "small"),
        "{refused:?}"
    );
    assert_eq!(count, 6);
}

#[tokio::test]
async fn a_reservation_in_an_llm_calls_shape() {
    let shop = Shop::new().await;
    shop.priced_meter("input", 2_500_000).await;
    shop.priced_meter("output", 10_000_000).await;
    let summarizer = shop.summarizer().await;
    for (id, app) in [("org-dollars", None), ("app-dollars", Some("summarizer"))] {
        shop.budget(&json!({
            "id": id, "meters": ["input", "output"], "unit": "microdollars", "app": app,
        }))
        .await;
    }
    shop.budget(&json!({
        "id": "member-input", "meters": ["input"], "unit": "units", "splitBy": ["member"],
    }))
    .await;
    let request = json!({
        "id": "r1",
        "quantities": { "input": 4000, "output": 800 },
        "labels": { "member": "ada" },
    });
    let second = json!({
        "id": "r2",
        "quantities": { "input": 4000, "output": 800 },
        "labels": { "member": "ada" },
    });

    let (granted_cold, cold) = statements(shop.reserve(&summarizer, &request)).await;
    let (granted_warm, warm) = statements(shop.reserve(&summarizer, &second)).await;

    granted_cold.unwrap();
    granted_warm.unwrap();
    assert_eq!((cold, warm), (2, 1));
}

/// A tenant with meters `a`, `b`, and `c`, priced, and four budgets in micro-dollars over all
/// three.
async fn three_by_four() -> Shop {
    let shop = Shop::new().await;
    for meter in ["a", "b", "c"] {
        shop.priced_meter(meter, 1_000_000).await;
    }
    for id in ["w", "x", "y", "z"] {
        shop.budget(&json!({ "id": id, "meters": ["a", "b", "c"], "unit": "microdollars" }))
            .await;
    }
    shop
}

fn three_meters(id: &str) -> Value {
    json!({ "id": id, "quantities": { "a": 10, "b": 20, "c": 30 }, "labels": {} })
}

#[tokio::test]
async fn a_reservation_of_three_meters_four_budgets_count() {
    let shop = three_by_four().await;

    let (granted_cold, cold) = statements(shop.reserve(&shop.manager, &three_meters("r1"))).await;
    let (granted_warm, warm) = statements(shop.reserve(&shop.manager, &three_meters("r2"))).await;

    granted_cold.unwrap();
    granted_warm.unwrap();
    assert_eq!((cold, warm), (2, 1));
}

#[tokio::test]
async fn a_retried_reservation() {
    let shop = bench().await;
    // Anchor the monthly budget, then warm the tenant snapshot with `r1`.
    shop.reserve(&shop.manager, &bench_reservation("warm"))
        .await
        .unwrap();
    let first = shop
        .reserve(&shop.manager, &bench_reservation("r1"))
        .await
        .unwrap();

    let (again, count) = statements(shop.reserve(&shop.manager, &bench_reservation("r1"))).await;

    // On a warm cache, the fast write self-aborts on the duplicate id, then `reserve_facts` reads
    // and replays the existing reservation.
    assert_eq!(again.unwrap(), first);
    assert_eq!(count, 2);
}

#[tokio::test]
async fn a_reservation_of_an_unknown_meter() {
    let shop = bench().await;
    let request = json!({ "id": "r1", "quantities": { "nope": 1 }, "labels": {} });

    let (refused, count) = statements(shop.reserve(&shop.manager, &request)).await;

    assert_eq!(
        refused,
        Err(ReserveError::UnknownMeter(UnknownMeter {
            meter: decode(json!("nope")),
        }))
    );
    assert_eq!(count, 2);
}

#[tokio::test]
async fn a_settlement_of_one_line_and_of_three_and_a_retried_one() {
    let shop = three_by_four().await;
    shop.reserve(&shop.manager, &three_meters("three"))
        .await
        .unwrap();
    shop.reserve(
        &shop.manager,
        &json!({ "id": "one", "quantities": { "a": 10 }, "labels": {} }),
    )
    .await
    .unwrap();
    let settle = |id: &str, quantities: Value| {
        let request = decode(json!({ "id": id, "quantities": quantities }));
        let tenant = shop.org.tenant();
        let manager = shop.manager.clone();
        async move { allowed(tenant.settle(&manager, &request).await) }
    };

    let (one, one_line) = statements(settle("one", json!({ "a": 5 }))).await;
    let (three, three_lines) = statements(settle("three", json!({ "a": 5, "b": 5, "c": 5 }))).await;
    let (again, retried) = statements(settle("one", json!({ "a": 5 }))).await;

    let one = one.unwrap();
    three.unwrap();
    assert_eq!(again.unwrap(), one);
    // With the key cached, settling verifies the key and settles in one statement, outside a
    // transaction; a retry also reads the settlement it repeats.
    assert_eq!((one_line, three_lines, retried), (1, 1, 2));
}

#[tokio::test]
async fn the_budgets_list_of_the_benchs_two_budgets_and_of_twenty() {
    let shop = bench().await;
    shop.reserve(&shop.manager, &bench_reservation("r1"))
        .await
        .unwrap();

    let (two_cold, of_two_cold) = statements(shop.org.tenant().budgets(&shop.manager)).await;
    let (two_warm, of_two_warm) = statements(shop.org.tenant().budgets(&shop.manager)).await;
    assert_eq!(allowed(two_cold).len(), 2);
    assert_eq!(allowed(two_warm).len(), 2);

    // Eighteen more, each in units, anchored.
    for index in 0..18 {
        shop.budget(&json!({
            "id": format!("daily-{index:02}"), "meters": ["tokens-in"], "unit": "units",
        }))
        .await;
    }
    let (twenty_cold, of_twenty_cold) = statements(shop.org.tenant().budgets(&shop.manager)).await;
    let (twenty_warm, of_twenty_warm) = statements(shop.org.tenant().budgets(&shop.manager)).await;
    assert_eq!(allowed(twenty_cold).len(), 20);
    assert_eq!(allowed(twenty_warm).len(), 20);

    // Loading the snapshot after a change plus reading spend (2 statements); once warm, one
    // verified statement reads every budget's spend regardless of how many budgets exist.
    assert_eq!(
        (of_two_cold, of_two_warm, of_twenty_cold, of_twenty_warm),
        (2, 1, 2, 1)
    );
}

#[tokio::test]
async fn defining_a_budget_in_units_that_counts_three_lines_already_in_its_window() {
    let shop = bench().await;
    for id in ["r1", "r2", "r3"] {
        shop.reserve(&shop.manager, &bench_reservation(id))
            .await
            .unwrap();
    }
    let definition = decode(Shop::definition(&json!({
        "id": "daily-in", "meters": ["tokens-in"], "unit": "units",
    })));

    let (defined, count) =
        statements(shop.org.tenant().define_budget(&shop.manager, &definition)).await;

    // The definition, the fence against reservations, its history, and the commit; a pass that
    // counts the three lines, reading its window's reservations and then their lines, and
    // finishes by marking the budget due once more, for a settlement that raced the charges it
    // added; and the state it answers with.
    let state = allowed(defined).unwrap();
    assert_eq!(state.spend.len(), 1, "the three lines, counted: {state:?}");
    assert_eq!(count, 15);
}

#[tokio::test]
async fn defining_a_budget_in_microdollars_over_two_meters_with_no_anchor() {
    let shop = bench().await;
    let definition = decode(Shop::definition(&json!({
        "id": "both",
        "meters": ["tokens-in", "tokens-out"],
        "unit": "microdollars",
        "window": { "length": { "_tag": "Months", "count": 1 }, "anchor": null },
    })));

    let (defined, count) =
        statements(shop.org.tenant().define_budget(&shop.manager, &definition)).await;

    // Its pass finds no window yet, and finishes by clearing the mark its definition made.
    allowed(defined).unwrap();
    assert_eq!(count, 12);
}

#[tokio::test]
async fn setting_a_price() {
    let shop = bench().await;
    shop.reserve(&shop.manager, &bench_reservation("r1"))
        .await
        .unwrap();
    let price = decode(json!({
        "meter": "tokens-in", "startsAt": october(), "microdollars": 3_000_000, "units": 1_000_000,
    }));

    let (set, count) = statements(shop.org.tenant().set_price(&shop.manager, &price)).await;

    // The price, marking the monthly budget in micro-dollars due, the history, and the commit;
    // then that budget's pass, which recounts the reservation at the new price.
    allowed(set).unwrap();
    assert_eq!(count, 10);
}

#[tokio::test]
async fn removing_a_meter_with_a_budget_and_two_prices() {
    let shop = Shop::new().await;
    shop.priced_meter("tokens", 2_500_000).await;
    let price = decode(json!({
        "meter": "tokens", "startsAt": october(), "microdollars": 3_000_000, "units": 1_000_000,
    }));
    allowed(shop.org.tenant().set_price(&shop.manager, &price).await).unwrap();
    shop.budget(&json!({ "id": "dollars", "meters": ["tokens"], "unit": "microdollars" }))
        .await;

    let (removed, count) = statements(
        shop.org
            .tenant()
            .remove_meter(&shop.manager, &decode(json!("tokens"))),
    )
    .await;

    // Checking the meter, finding its budget, removing that budget's meters and then the budget
    // (two statements, to lock in the same order as everything else), removing its prices and
    // itself, the history, and the commit.
    allowed(removed).unwrap();
    assert_eq!(count, 8);
}

#[tokio::test]
async fn the_environments() {
    let shop = bench().await;

    let (environments, count) = statements(shop.org.tenant().environments(&shop.manager)).await;

    assert_eq!(allowed(environments).len(), 1);
    assert_eq!(count, 1);
}

#[tokio::test]
async fn setting_a_budgets_alerts_and_setting_them_again() {
    let shop = Shop::new().await;
    shop.priced_meter("a", 1).await;
    shop.budget(&json!({ "id": "daily", "meters": ["a"], "unit": "units" }))
        .await;
    let alerts: AlertSet = decode(json!([{ "kind": "spent", "percent": 80 }]));
    let tenant = shop.org.tenant();
    let id = decode(json!("daily"));
    let set = || tenant.set_budget_alerts(&shop.manager, &id, &alerts);

    let (changed, changing) = statements(set()).await;
    let (unchanged, again) = statements(set()).await;

    assert_eq!(allowed(changed).unwrap(), allowed(unchanged).unwrap());
    // The same set again skips the alerts' replacement and the history's entry.
    assert_eq!((changing, again), (7, 5));
}

#[tokio::test]
async fn a_members_alert_setting_read_and_set() {
    let shop = Shop::new().await;
    let tenant = shop.org.tenant();

    let (_, read) = statements(tenant.alert_preference(&member(), true)).await;
    let (_, set) = statements(tenant.set_alert_preference(&member(), Some(true), true)).await;

    // The caller's membership, then one statement each, outside a transaction.
    assert_eq!((read, set), (2, 2));
}

#[tokio::test]
async fn setting_the_alert_address() {
    let shop = Shop::new().await;
    let origin = Origin::parse("https://tidegate.example.test").unwrap();
    let address = Email::parse("alerts@example.test").unwrap();

    let (set, count) = statements(shop.org.tenant().set_alert_address(
        &admin(),
        &address,
        Some(&origin),
    ))
    .await;

    allowed(set).unwrap();
    // The address and its confirmation's mail are a statement each.
    assert_eq!(count, 5);
}

#[tokio::test]
async fn a_spend_report() {
    let shop = bench().await;
    for id in ["r1", "r2"] {
        shop.reserve(&shop.manager, &bench_reservation(id))
            .await
            .unwrap();
    }
    let query = decode(json!({
        "boundaries": [october(), october() + 24 * HOUR],
        "groupBy": [{ "_tag": "App" }, { "_tag": "Meter" }],
    }));

    let (by_key, of_key) = statements(shop.org.tenant().spend(
        &shop.manager,
        &query,
        MAX_REPORT_BYTES,
    ))
    .await;
    let (as_person, of_person) =
        statements(shop.org.tenant().spend(&admin(), &query, MAX_REPORT_BYTES)).await;

    // Finding the caller; the prices, where the kept spend starts, and the report's timeout; the
    // spend; the label keys; and the commit. A key's report reads its prices from the database as
    // a person's does, never from the replica's cache.
    let by_key = allowed(by_key).unwrap();
    assert_eq!(by_key.rows.len(), 1);
    assert_eq!(by_key.label_keys.len(), 1);
    assert_eq!(allowed(as_person).unwrap(), by_key);
    assert_eq!((of_key, of_person), (5, 5));
}
