//! Price tiers: a price that rises for a large request, at the step the request's quantities on
//! the tiers' meters reach, for every unit of it. Reserving prices a request at the step its
//! estimates reach, settling at the step its actual quantities reach, and the reconciling job,
//! budgets in units, and spend reports price it the same way.

use serde_json::{Value, json};
use tidegate_domain::access::Caller;
use tidegate_domain::errors::{PriceConflict, SetPriceError, UnknownMeter};
use tidegate_domain::model::{KeyRole, Price};

use crate::store_ledger_fixture::{
    DAY, HOUR, Org, allowed, charges_off_their_lines, create_key, decode, json_of, october,
    spend_off_its_charges,
};
use crate::store_reconcile::{Pass, next_turn};
use tidegate_domain::rules::spend::MAX_REPORT_BYTES;
use tidegate_store::clock::Clock;

/// A tenant at 09:00 on October 1, with meters `input`, `cache`, and `output`, priced from
/// midnight a micro-dollar a unit at the ordinary rate:
///
/// - `input`: 1, 2 from a prompt of 100, and 3 from 500;
/// - `cache`: 1, with no tiers, though its quantity counts toward the prompt;
/// - `output`: 10, 15 from a prompt of 100, and 20 from 500.
///
/// The prompt is a request's `input` and `cache` together.
struct Books {
    org: Org,
    manager: Caller,
}

/// The prompt's meters, as a price's tiers name them.
const PROMPT: [&str; 2] = ["cache", "input"];

impl Books {
    async fn new() -> Self {
        let org = Org::new(october() + 9 * HOUR).await;
        let manager = create_key(&org.tenant(), "manager", KeyRole::Manager, None, None).await;
        let books = Self { org, manager };
        for meter in ["input", "cache", "output"] {
            let definition = decode(json!({ "id": meter, "vendor": "acme", "vendorMeter": meter }));
            allowed(
                books
                    .org
                    .tenant()
                    .define_meter(&books.manager, &definition)
                    .await,
            )
            .unwrap();
        }
        books
            .set(tiered("input", october(), [1, 2, 3]))
            .await
            .unwrap();
        books.set(price("cache", october(), 1)).await.unwrap();
        books
            .set(tiered("output", october(), [10, 15, 20]))
            .await
            .unwrap();
        books
    }

    async fn set(&self, price: Value) -> Result<Price, SetPriceError> {
        allowed(
            self.org
                .tenant()
                .set_price(&self.manager, &decode(price))
                .await,
        )
    }

    /// Defines a budget with no labels, no split, a day-long window anchored at October 1, and a
    /// limit nothing here reaches: on `meters` in micro-dollars, or on one in its units.
    async fn budget(&self, id: &str, meters: &[&str], unit: &str) {
        let definition = decode(json!({
            "id": id,
            "meters": meters,
            "unit": unit,
            "limit": 1_000_000_000,
            "labels": {},
            "splitBy": [],
            "window": { "length": { "_tag": "Duration", "milliseconds": DAY }, "anchor": october() },
        }));
        allowed(
            self.org
                .tenant()
                .define_budget(&self.manager, &definition)
                .await,
        )
        .unwrap();
    }

    async fn reserve(&self, id: &str, quantities: Value) {
        let request = decode(json!({ "id": id, "quantities": quantities, "labels": {} }));
        allowed(self.org.tenant().reserve(&self.manager, &request).await)
            .unwrap_or_else(|error| panic!("reserving {id}: {error:?}"));
    }

    async fn settle(&self, id: &str, quantities: Value) {
        let request = decode(json!({ "id": id, "quantities": quantities }));
        allowed(self.org.tenant().settle(&self.manager, &request).await)
            .unwrap_or_else(|error| panic!("settling {id}: {error:?}"));
    }

    /// The budget's spend in its current window: its quantity, and what that cost.
    async fn spent(&self, id: &str) -> (u64, u64) {
        let state = allowed(
            self.org
                .tenant()
                .budget(&self.manager, &decode(json!(id)))
                .await,
        )
        .unwrap();
        let spend = state.spend.first().expect("the budget has spent");
        (spend.quantity, spend.microdollars)
    }

    /// A pass over `budget` by the reconciling job, which it claims once marked due.
    async fn pass(&self, budget: &str) -> Pass {
        sqlx::query(
            "UPDATE budgets SET reconcile_due = true, due_at = 0 WHERE tenant_id = $1 AND id = $2",
        )
        .bind(self.org.id.as_str())
        .bind(budget)
        .execute(&self.org.database.pool)
        .await
        .unwrap();
        let (claimed, pass) =
            next_turn(&self.org.database.pool, &Clock::new(self.org.clock.clone()))
                .await
                .expect("the budget is due");
        assert_eq!(claimed, budget);
        pass.expect("the pass succeeds")
    }

    /// Asserts that every charge is what its line adds and every spend row is the sum of its
    /// charges, as the operating guide's queries check.
    async fn assert_whole(&self) {
        let pool = &self.org.database.pool;
        assert_eq!(charges_off_their_lines(pool).await, Vec::<String>::new());
        assert_eq!(spend_off_its_charges(pool).await, Vec::<String>::new());
    }
}

/// A price of a micro-dollar per `microdollars` units, with no tiers.
fn price(meter: &str, starts_at: i64, microdollars: u64) -> Value {
    json!({ "meter": meter, "startsAt": starts_at, "microdollars": microdollars, "units": 1 })
}

/// A price of `rates` micro-dollars a unit: the ordinary rate, then from a prompt of 100, then
/// from 500.
fn tiered(meter: &str, starts_at: i64, rates: [u64; 3]) -> Value {
    let mut tiered = price(meter, starts_at, rates[0]);
    tiered["tiers"] = json!({
        "over": PROMPT,
        "steps": [
            { "from": 100, "microdollars": rates[1], "units": 1 },
            { "from": 500, "microdollars": rates[2], "units": 1 },
        ],
    });
    tiered
}

#[tokio::test]
async fn a_reservation_is_charged_at_the_step_its_estimates_reach_for_every_unit() {
    let books = Books::new().await;
    books
        .budget("model", &["cache", "input", "output"], "microdollars")
        .await;

    // A prompt of 99 reaches no step: 60 + 39 + 10 × 10.
    books
        .reserve("short", json!({ "input": 60, "cache": 39, "output": 10 }))
        .await;
    assert_eq!(books.spent("model").await, (199, 199));
    // A prompt of exactly 100 reaches the first step, which prices every unit, the output's and
    // the prompt's below 100 alike; the cache's price has no tiers, so it stays: 61 × 2 + 39 +
    // 10 × 15.
    books
        .reserve("long", json!({ "input": 61, "cache": 39, "output": 10 }))
        .await;
    assert_eq!(books.spent("model").await, (199 + 311, 199 + 311));
    // A prompt of 500 reaches the second: 500 × 3 + 10 × 20.
    books
        .reserve("longest", json!({ "input": 500, "output": 10 }))
        .await;
    assert_eq!(books.spent("model").await, (2_210, 2_210));
    books.assert_whole().await;
    // The job, which prices in Rust, finds every charge as reserving made it.
    assert_eq!(books.pass("model").await, Pass::default());
}

#[tokio::test]
async fn settling_reprices_every_line_at_the_step_the_actual_quantities_reach() {
    let books = Books::new().await;
    books
        .budget("model", &["cache", "input", "output"], "microdollars")
        .await;
    books
        .reserve("call", json!({ "input": 90, "cache": 0, "output": 10 }))
        .await;
    assert_eq!(books.spent("model").await.1, 90 + 100);

    // The prompt came back past both steps, from an estimate below the first: 400 × 3 + 120 + 8 ×
    // 20.
    books
        .settle("call", json!({ "input": 400, "cache": 120, "output": 8 }))
        .await;
    assert_eq!(books.spent("model").await.1, 1_200 + 120 + 160);
    books.assert_whole().await;
    assert_eq!(books.pass("model").await, Pass::default());

    // And one estimated past a step that came back below it pays the ordinary rate.
    books
        .reserve("shorter", json!({ "input": 600, "cache": 0, "output": 10 }))
        .await;
    assert_eq!(books.spent("model").await.1, 1_480 + 1_800 + 200);
    books
        .settle("shorter", json!({ "input": 50, "cache": 0, "output": 10 }))
        .await;
    assert_eq!(books.spent("model").await.1, 1_480 + 50 + 100);
    books.assert_whole().await;
    assert_eq!(books.pass("model").await, Pass::default());
}

#[tokio::test]
async fn a_budget_in_units_reports_its_spend_in_dollars_at_each_requests_step() {
    let books = Books::new().await;
    books.budget("output", &["output"], "units").await;
    books
        .reserve("short", json!({ "input": 10, "output": 10 }))
        .await;
    books
        .reserve("long", json!({ "input": 200, "output": 10 }))
        .await;
    books
        .reserve("longest", json!({ "cache": 700, "output": 10 }))
        .await;
    // 30 tokens, each request's at its own step: 10 × 10 + 10 × 15 + 10 × 20.
    assert_eq!(books.spent("output").await, (30, 450));

    // Settling moves a request's step, and so the dollars, but not the units.
    books
        .settle("short", json!({ "input": 100, "output": 10 }))
        .await;
    assert_eq!(books.spent("output").await, (30, 500));
}

#[tokio::test]
async fn a_spend_report_prices_each_steps_spend_apart() {
    let books = Books::new().await;
    books
        .reserve("short", json!({ "input": 10, "output": 10 }))
        .await;
    books
        .reserve("long", json!({ "input": 200, "output": 10 }))
        .await;
    books
        .reserve("longest", json!({ "cache": 700, "output": 10 }))
        .await;
    let report = allowed(
        books
            .org
            .tenant()
            .spend(
                &books.manager,
                &decode(json!({
                    "boundaries": [october(), october() + DAY],
                    "groupBy": [{ "_tag": "Meter" }],
                })),
                MAX_REPORT_BYTES,
            )
            .await,
    )
    .unwrap();
    let rows = report
        .rows
        .iter()
        .map(|row| (row.meter.as_str(), row.quantity, row.microdollars))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            ("cache", 700, 700),
            ("input", 210, 10 + 400),
            ("output", 30, 100 + 150 + 200),
        ]
    );
}

#[tokio::test]
async fn a_tiered_price_set_later_reprices_the_spend_in_its_time() {
    let books = Books::new().await;
    books.set(price("plain", 0, 1)).await.unwrap_err();
    let definition = decode(json!({ "id": "plain", "vendor": "acme", "vendorMeter": "plain" }));
    allowed(
        books
            .org
            .tenant()
            .define_meter(&books.manager, &definition)
            .await,
    )
    .unwrap();
    books.set(price("plain", october(), 1)).await.unwrap();
    books.budget("plain", &["plain"], "microdollars").await;
    books
        .reserve("call", json!({ "input": 300, "plain": 10 }))
        .await;
    assert_eq!(books.spent("plain").await.1, 10);

    // From 08:00, `plain` costs 4 a unit once the prompt reaches 100, which this call's did.
    let mut later = price("plain", october() + 8 * HOUR, 1);
    later["tiers"] =
        json!({ "over": PROMPT, "steps": [{ "from": 100, "microdollars": 4, "units": 1 }] });
    books.set(later).await.unwrap();
    assert_eq!(books.spent("plain").await.1, 40);
    books.assert_whole().await;
}

#[tokio::test]
async fn a_price_keeps_its_tiers_and_refuses_tiers_on_a_meter_it_doesnt_have() {
    let books = Books::new().await;

    let mut unknown = tiered("output", october() + HOUR, [10, 15, 20]);
    unknown["tiers"]["over"] = json!(["input", "prompt"]);
    assert_eq!(
        books.set(unknown).await,
        Err(SetPriceError::UnknownMeter(UnknownMeter {
            meter: decode(json!("prompt")),
        }))
    );

    // Setting it again with the same tiers finds it; with others, it conflicts.
    let same = tiered("output", october(), [10, 15, 20]);
    assert_eq!(json_of(&books.set(same.clone()).await.unwrap()), same);
    assert_eq!(
        books.set(tiered("output", october(), [10, 15, 25])).await,
        Err(SetPriceError::PriceConflict(PriceConflict {
            meter: decode(json!("output")),
            starts_at: decode(json!(october())),
        }))
    );

    // Listing, removing, and the history keep them.
    let prices = json_of(&allowed(books.org.tenant().prices(&books.manager).await));
    let mut listed = same.clone();
    listed["listPrice"] = json!(false);
    assert_eq!(prices[2], listed);
    let removed = allowed(
        books
            .org
            .tenant()
            .remove_price(
                &books.manager,
                &decode(json!("output")),
                decode(json!(october())),
            )
            .await,
    )
    .unwrap();
    assert_eq!(json_of(&removed), same);
    let history = json_of(&allowed(
        books
            .org
            .tenant()
            .history(&crate::store_ledger_fixture::admin(), None)
            .await,
    ));
    assert_eq!(history["entries"][0]["change"]["_tag"], "PriceRemoved");
    assert_eq!(history["entries"][0]["change"]["price"], same);
}

#[tokio::test]
async fn a_spend_report_matches_the_domains_totals_across_tiers_cuts_vendors_and_labels() {
    use tidegate_domain::ids::{LabelKey, MeterId};
    use tidegate_domain::model::{Boundaries, Price, SpendQuery};
    use tidegate_domain::num::Quantity;
    use tidegate_domain::rules::prices::Schedules;
    use tidegate_domain::rules::spend::{SpendTotals, spend_parts};
    use tidegate_domain::rules::totals::Total;

    let books = Books::new().await;
    let tenant = books.org.tenant();

    // Add a second vendor `beta` with a meter whose tiers measure `acme`'s `input` meter.
    let beta_meter = decode(json!({
        "id": "beta-out", "vendor": "beta", "vendorMeter": "out",
    }));
    allowed(tenant.define_meter(&books.manager, &beta_meter).await).unwrap();

    // Multi-cut prices on `output` and `beta-out`:
    // - [october, +4h): `output` uses Books::new's tiered [10, 15, 20]; `beta-out` is untiered at 5.
    // - [+4h, +8h): `output` changes to untiered at 7; `beta-out` becomes tiered over ["input"]
    //   at [5, 12] (step 1 from 100).
    // - [+8h, +24h): `output` becomes tiered again over ["input", "cache"] at [11, 17, 25].
    books.set(price("beta-out", october(), 5)).await.unwrap();
    books
        .set(price("output", october() + 4 * HOUR, 7))
        .await
        .unwrap();
    let mut beta_tiered = price("beta-out", october() + 4 * HOUR, 5);
    beta_tiered["tiers"] = json!({
        "over": ["input"],
        "steps": [{ "from": 100, "microdollars": 12, "units": 1 }],
    });
    books.set(beta_tiered).await.unwrap();
    books
        .set(tiered("output", october() + 8 * HOUR, [11, 17, 25]))
        .await
        .unwrap();

    // Reservation 1 at +1h (cut 1): no labels, input=200 (step 1 for output), output=10, beta-out=10.
    books.org.clock.set(october() + HOUR);
    let r1 = decode(json!({
        "id": "r1",
        "quantities": { "input": 200, "output": 10, "beta-out": 10 },
        "labels": {},
    }));
    allowed(tenant.reserve(&books.manager, &r1).await).unwrap();

    // Reservation 2 at +5h (cut 2): labels {"zeta": "z", "alpha": "a"}, input=150 (step 1 for beta-out),
    // output=10 (untiered=7), beta-out=10 (tiered step 1=12).
    books.org.clock.set(october() + 5 * HOUR);
    let r2 = decode(json!({
        "id": "r2",
        "quantities": { "input": 150, "output": 10, "beta-out": 10 },
        "labels": { "zeta": "z", "alpha": "a" },
    }));
    allowed(tenant.reserve(&books.manager, &r2).await).unwrap();

    // Reservation 3 at +9h (cut 3): labels {"beta": "b"}, cache=600 (step 2 for output),
    // output=10 (tiered step 2=25), no beta-out.
    books.org.clock.set(october() + 9 * HOUR);
    let r3 = decode(json!({
        "id": "r3",
        "quantities": { "cache": 600, "output": 10 },
        "labels": { "beta": "b" },
    }));
    allowed(tenant.reserve(&books.manager, &r3).await).unwrap();

    // Build reference Schedules from the tenant's stored prices.
    let stored_prices: Vec<Price> = allowed(tenant.prices(&books.manager).await)
        .into_iter()
        .map(|ep| ep.price())
        .collect();
    let schedules = Schedules::new(stored_prices);
    let boundaries: Boundaries = decode(json!([october(), october() + 6 * HOUR, october() + DAY]));
    let parts = spend_parts(&boundaries, &schedules);

    // Helper computing exact reference SpendTotals for a reservation list grouped by [Vendor, Meter].
    let vendor_of = |meter: &str| match meter {
        "beta-out" => "beta",
        _ => "acme",
    };
    let records: Vec<(i64, Vec<(&str, u64)>)> = vec![
        (
            october() + HOUR,
            vec![("input", 200), ("output", 10), ("beta-out", 10)],
        ),
        (
            october() + 5 * HOUR,
            vec![("input", 150), ("output", 10), ("beta-out", 10)],
        ),
        (october() + 9 * HOUR, vec![("cache", 600), ("output", 10)]),
    ];
    let compute_ref = |vendor_filter: Option<&str>, meter_filter: Option<&str>| {
        let mut totals = SpendTotals::new(&schedules, MAX_REPORT_BYTES);
        for (at, lines) in &records {
            let part = parts
                .iter()
                .find(|p| p.start.get() <= *at && *at < p.end.get())
                .unwrap();
            for &(meter, qty) in lines {
                if vendor_filter.is_some_and(|v| vendor_of(meter) != v) {
                    continue;
                }
                if meter_filter.is_some_and(|m| meter != m) {
                    continue;
                }
                let step = schedules
                    .price_at(meter, part.start.get())
                    .map_or(0, |price| {
                        price.step_for(|over: &MeterId| {
                            lines
                                .iter()
                                .find(|&&(lm, _)| lm == over.as_str())
                                .map(|&(_, q)| Quantity::try_from(q.cast_signed()).unwrap())
                        })
                    });
                totals
                    .add(
                        part,
                        &[Some(vendor_of(meter).to_owned()), Some(meter.to_owned())],
                        MeterId::parse(meter).unwrap(),
                        step,
                        Total::from(qty),
                    )
                    .unwrap();
            }
        }
        totals.report(None).unwrap().rows
    };

    // 1. The unfiltered query matches the reference exactly, with label keys sorted bytewise.
    let full_query: SpendQuery = decode(json!({
        "boundaries": [october(), october() + 6 * HOUR, october() + DAY],
        "groupBy": [{ "_tag": "Vendor" }, { "_tag": "Meter" }],
    }));
    let full_report = allowed(
        tenant
            .spend(&books.manager, &full_query, MAX_REPORT_BYTES)
            .await,
    )
    .unwrap();
    assert_eq!(full_report.rows, compute_ref(None, None));
    assert_eq!(
        full_report
            .label_keys
            .iter()
            .map(LabelKey::as_str)
            .collect::<Vec<_>>(),
        vec!["alpha", "beta", "zeta"]
    );

    // 2. Vendor-filtered query ("beta") still computes `beta-out` step from `acme`'s `input`,
    //    and only returns label keys from reservations that have `beta` lines (excluding "beta" from r3).
    let vendor_query: SpendQuery = decode(json!({
        "boundaries": [october(), october() + 6 * HOUR, october() + DAY],
        "groupBy": [{ "_tag": "Vendor" }, { "_tag": "Meter" }],
        "filter": { "vendors": ["beta"] },
    }));
    let vendor_report = allowed(
        tenant
            .spend(&books.manager, &vendor_query, MAX_REPORT_BYTES)
            .await,
    )
    .unwrap();
    assert_eq!(vendor_report.rows, compute_ref(Some("beta"), None));
    assert_eq!(
        vendor_report
            .label_keys
            .iter()
            .map(LabelKey::as_str)
            .collect::<Vec<_>>(),
        vec!["alpha", "zeta"]
    );

    // 3. Meter-filtered query ("output") still computes `output` step from `input` + `cache`.
    let meter_query: SpendQuery = decode(json!({
        "boundaries": [october(), october() + 6 * HOUR, october() + DAY],
        "groupBy": [{ "_tag": "Vendor" }, { "_tag": "Meter" }],
        "filter": { "meters": ["output"] },
    }));
    let meter_report = allowed(
        tenant
            .spend(&books.manager, &meter_query, MAX_REPORT_BYTES)
            .await,
    )
    .unwrap();
    assert_eq!(meter_report.rows, compute_ref(None, Some("output")));

    // 4. Range covering only r1 (empty label set `{}`) returns empty `label_keys`.
    let empty_labels_query: SpendQuery = decode(json!({
        "boundaries": [october(), october() + 3 * HOUR],
        "groupBy": [{ "_tag": "Meter" }],
    }));
    let empty_labels_report = allowed(
        tenant
            .spend(&books.manager, &empty_labels_query, MAX_REPORT_BYTES)
            .await,
    )
    .unwrap();
    assert_eq!(empty_labels_report.label_keys, Vec::<LabelKey>::new());
    assert_eq!(empty_labels_report.rows.len(), 3);
}
