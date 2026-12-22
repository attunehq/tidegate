//! The ledger's accounting, through the tenant as a manager key, which may
//! make every call here and belongs to no app. Each test has its own database and sets its clock.

use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use tidegate_domain::access::{Caller, Refused};
use tidegate_domain::errors::{
    AlreadySettled, AppHasKeys, AppHasSpend, AppNotFound, BudgetConflict, BudgetError,
    BudgetNameTaken, BudgetNotFound, DefineBudgetError, DefineMeterError, Denied, ErrorEnvelope,
    MeterConflict, MeterHasSpend, MeterNotFound, MetersMismatch, PriceConflict, PriceNotFound,
    RemoveAppError, RemoveMeterError, RemovePriceError, RenameBudgetError, ReservationConflict,
    ReservationNotFound, ReserveError, RevokeKeyError, SetBudgetLimitError, SetBudgetStatusError,
    SetPriceError, SettleError, SpendError, SpendReportTooLarge, UnknownApp, UnknownMeter,
    UnpricedMeter,
};
use tidegate_domain::maps::Split;
use tidegate_domain::model::{
    AppDefinition, BudgetState, BudgetStatus, BudgetUnit, KeyRole, MeterDefinition, Price,
    Reservation, Settlement, SpendReport, Window,
};
use tidegate_domain::num::{MAX_SAFE, Timestamp};
use tidegate_domain::rules::spend::MAX_REPORT_BYTES;
use tidegate_store::clock::Clock;
use tidegate_store::ledger::RecordError;
use tidegate_store::organizations::request_count;
use tidegate_store::tenants::{Called, Tenants};

use crate::store_ledger_fixture::{
    DAY, HOUR, LABEL_KEYS_BYTES, LABEL_KEYS_OF_ITS_OWN, Org, admin, allowed, assert_matches, at,
    charges_off_their_lines, create_key, decode, hash_of, json_of, list_prices, make_reservations,
    october, refusal, spend_off_its_charges,
};

/// A day-long window, in a budget definition's JSON.
fn day() -> Value {
    json!({ "_tag": "Duration", "milliseconds": 24 * HOUR })
}

/// A tenant at 09:00 on October 1, with meters `tokens` and `calls` and a manager key.
struct Books {
    org: Org,
    manager: Caller,
}

async fn books() -> Books {
    let org = Org::new(october() + 9 * HOUR).await;
    let manager = create_key(&org.tenant(), "manager", KeyRole::Manager, None, None).await;
    let books = Books { org, manager };
    for id in ["tokens", "calls"] {
        books.meter(id, "acme", id).await.expect("the meter is new");
    }
    books
}

impl Books {
    fn set_now(&self, now: i64) {
        self.org.clock.set(now);
    }

    async fn meter(
        &self,
        id: &str,
        vendor: &str,
        vendor_meter: &str,
    ) -> Result<MeterDefinition, DefineMeterError> {
        let meter = decode(json!({ "id": id, "vendor": vendor, "vendorMeter": vendor_meter }));
        allowed(self.org.tenant().define_meter(&self.manager, &meter).await)
    }

    /// Defines a budget from the fields given: on one `meter`, in its units, or on `meters`, in
    /// micro-dollars; with no labels, no split, and a day-long window anchored at October 1
    /// unless they say otherwise.
    async fn budget(&self, fields: Value) -> Result<BudgetState, DefineBudgetError> {
        let mut definition = json!({
            "labels": {},
            "splitBy": [],
            "window": { "length": day(), "anchor": october() },
            "unit": "microdollars",
        });
        for (key, value) in fields.as_object().expect("an object of fields") {
            if key == "meter" {
                definition["meters"] = json!([value]);
                definition["unit"] = json!("units");
            } else {
                definition[key] = value.clone();
            }
        }
        let definition = decode(definition);
        allowed(
            self.org
                .tenant()
                .define_budget(&self.manager, &definition)
                .await,
        )
    }

    async fn reserve(
        &self,
        id: &str,
        quantities: Value,
        labels: Value,
    ) -> Result<Reservation, ReserveError> {
        self.reserve_as(&self.manager, id, quantities, labels).await
    }

    async fn reserve_as(
        &self,
        key: &Caller,
        id: &str,
        quantities: Value,
        labels: Value,
    ) -> Result<Reservation, ReserveError> {
        let request = decode(json!({ "id": id, "quantities": quantities, "labels": labels }));
        allowed(self.org.tenant().reserve(key, &request).await)
    }

    /// Records spend already made, as the key `name`, which the test created.
    async fn record_as(&self, name: &str, request: &Value) -> Called<Result<(), RecordError>> {
        self.org
            .tenant()
            .record_spent(&hash_of(name), &decode(request.clone()))
            .await
    }

    async fn record(&self, id: &str, quantities: Value, labels: Value) -> Result<(), RecordError> {
        let request = json!({ "id": id, "quantities": quantities, "labels": labels });
        allowed(self.record_as("manager", &request).await)
    }

    async fn settle(&self, id: &str, quantities: Value) -> Result<Settlement, SettleError> {
        let request = decode(json!({ "id": id, "quantities": quantities }));
        allowed(self.org.tenant().settle(&self.manager, &request).await)
    }

    async fn app(&self, id: &str) -> AppDefinition {
        let app = decode(json!({ "id": id }));
        allowed(self.org.tenant().define_app(&self.manager, &app).await)
    }

    async fn remove_app(&self, id: &str) -> Result<(), RemoveAppError> {
        allowed(
            self.org
                .tenant()
                .remove_app(&self.manager, &decode(json!(id)))
                .await,
        )
    }

    async fn apps(&self) -> Vec<AppDefinition> {
        allowed(self.org.tenant().apps(&self.manager).await)
    }

    /// A spender key named `<app>-key` that belongs to an app.
    async fn key_of(&self, app: &str) -> Caller {
        let name = format!("{app}-key");
        create_key(&self.org.tenant(), &name, KeyRole::Spender, Some(app), None).await
    }

    /// A spender key that spends in an environment, named `<environment>-key`, or
    /// `<app>-<environment>-key` for an app's.
    async fn key_in(&self, environment: &str, app: Option<&str>) -> Caller {
        let name = match app {
            Some(app) => format!("{app}-{environment}-key"),
            None => format!("{environment}-key"),
        };
        create_key(
            &self.org.tenant(),
            &name,
            KeyRole::Spender,
            app,
            Some(environment),
        )
        .await
    }

    async fn environments(&self) -> Value {
        json_of(&allowed(
            self.org.tenant().environments(&self.manager).await,
        ))
    }

    async fn revoke(&self, key: &str) -> Result<(), RevokeKeyError> {
        allowed(
            self.org
                .tenant()
                .revoke_key(&admin(), &decode(json!(key)))
                .await,
        )
    }

    async fn state(&self, id: &str) -> Result<BudgetState, BudgetError> {
        allowed(
            self.org
                .tenant()
                .budget(&self.manager, &decode(json!(id)))
                .await,
        )
    }

    /// Each split's spend in the budget's current window, in the meter's units, or the error.
    async fn spend(&self, id: &str) -> Value {
        match self.state(id).await {
            Ok(state) => state
                .spend
                .iter()
                .map(|spend| json!({ "split": spend.split, "quantity": spend.quantity }))
                .collect(),
            Err(BudgetError::BudgetNotFound(_)) => json!("BudgetNotFound"),
        }
    }

    async fn price(
        &self,
        meter: &str,
        starts_at: i64,
        microdollars: u64,
        units: u64,
    ) -> Result<Price, SetPriceError> {
        let price = decode(json!({
            "meter": meter,
            "startsAt": starts_at,
            "microdollars": microdollars,
            "units": units,
        }));
        allowed(self.org.tenant().set_price(&self.manager, &price).await)
    }

    async fn unprice(&self, meter: &str, starts_at: i64) -> Result<Price, RemovePriceError> {
        allowed(
            self.org
                .tenant()
                .remove_price(
                    &self.manager,
                    &decode(json!(meter)),
                    decode(json!(starts_at)),
                )
                .await,
        )
    }

    async fn prices(&self) -> Value {
        json_of(&allowed(self.org.tenant().prices(&self.manager).await))
    }

    async fn set_limit(&self, id: &str, limit: u64) -> Result<BudgetState, SetBudgetLimitError> {
        allowed(
            self.org
                .tenant()
                .set_budget_limit(&self.manager, &decode(json!(id)), decode(json!(limit)))
                .await,
        )
    }

    async fn set_status(
        &self,
        id: &str,
        status: BudgetStatus,
    ) -> Result<BudgetState, SetBudgetStatusError> {
        allowed(
            self.org
                .tenant()
                .set_budget_status(&self.manager, &decode(json!(id)), status)
                .await,
        )
    }

    async fn rename(&self, id: &str, name: &str) -> Result<BudgetState, RenameBudgetError> {
        allowed(
            self.org
                .tenant()
                .rename_budget(&self.manager, &decode(json!(id)), &decode(json!(name)))
                .await,
        )
    }

    /// The budget's status now.
    async fn status(&self, id: &str) -> BudgetStatus {
        self.state(id).await.expect("the budget exists").status
    }

    async fn remove_meter(&self, id: &str) -> Result<(), RemoveMeterError> {
        allowed(
            self.org
                .tenant()
                .remove_meter(&self.manager, &decode(json!(id)))
                .await,
        )
    }

    async fn meters(&self) -> Value {
        json_of(&allowed(self.org.tenant().meters(&self.manager).await))
    }

    /// A spend report, for a query as a caller would send it.
    async fn report(&self, query: Value) -> SpendReport {
        allowed(
            self.org
                .tenant()
                .spend(&self.manager, &decode(query), MAX_REPORT_BYTES)
                .await,
        )
        .unwrap()
    }

    /// Runs `statement` straight on the database, with the tenant's id as `$1`, to put rows
    /// there that the ledger would never write, such as one that breaks a value rule.
    async fn tamper(&self, statement: &'static str) {
        sqlx::query(statement)
            .bind(self.org.id.as_str())
            .execute(&self.org.database.pool)
            .await
            .unwrap();
    }

    /// Every budget's id, in order.
    async fn budgets(&self) -> Vec<String> {
        allowed(self.org.tenant().budgets(&self.manager).await)
            .iter()
            .map(|state| state.definition.id.as_str().to_owned())
            .collect()
    }
}

fn denied(fields: Value) -> Value {
    let Value::Object(mut expected) = fields else {
        panic!("{fields} is not an object of fields");
    };
    expected.insert("_tag".to_owned(), json!("Denied"));
    json!({ "Err": expected })
}

fn granted() -> Value {
    json!({ "Ok": {} })
}

// reserve

#[tokio::test]
async fn charges_every_budget_each_quantity_touches() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap();
    books
        .budget(json!({ "id": "calls-daily", "meter": "calls", "limit": 10 }))
        .await
        .unwrap();

    let reserved = books
        .reserve("r1", json!({ "tokens": 400, "calls": 1 }), json!({}))
        .await;

    assert_matches(&reserved, &json!({ "Ok": { "id": "r1" } }));
    assert_eq!(
        books.spend("tokens-daily").await,
        json!([{ "split": {}, "quantity": 400 }])
    );
    assert_eq!(
        books.spend("calls-daily").await,
        json!([{ "split": {}, "quantity": 1 }])
    );
}

#[tokio::test]
async fn grants_up_to_the_limit_and_denies_past_it_charging_none_of_the_request() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap();
    books
        .budget(json!({ "id": "calls-daily", "meter": "calls", "limit": 2 }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 900, "calls": 1 }), json!({}))
        .await
        .unwrap();

    assert_eq!(
        books
            .reserve("r2", json!({ "tokens": 101, "calls": 1 }), json!({}))
            .await,
        Err(ReserveError::Denied(Denied {
            budget: decode(json!("tokens-daily")),
            budget_name: decode(json!("tokens-daily")),
            split: Split::empty(),
            window: Window {
                start: october(),
                end: october() + 24 * HOUR,
            },
            unit: BudgetUnit::Units,
            limit: 1000,
            spent: 900,
            requested: 101,
            frozen: false,
            meter: Some(decode(json!("tokens"))),
            scheduled: true,
        }))
    );
    assert_eq!(
        books.spend("calls-daily").await,
        json!([{ "split": {}, "quantity": 1 }])
    );
    assert_matches(
        &books
            .reserve("r3", json!({ "tokens": 100, "calls": 1 }), json!({}))
            .await,
        &granted(),
    );
    assert_eq!(
        books.spend("tokens-daily").await,
        json!([{ "split": {}, "quantity": 1000 }])
    );
}

#[tokio::test]
async fn counts_only_reservations_that_carry_a_budgets_labels() {
    let books = books().await;
    books
        .budget(json!({
            "id": "summaries", "meter": "tokens", "limit": 1000, "labels": { "job": "summary" },
        }))
        .await
        .unwrap();

    books
        .reserve(
            "r1",
            json!({ "tokens": 300 }),
            json!({ "job": "summary", "member": "ada" }),
        )
        .await
        .unwrap();
    books
        .reserve("r2", json!({ "tokens": 500 }), json!({ "job": "chat" }))
        .await
        .unwrap();
    books
        .reserve("r3", json!({ "tokens": 700 }), json!({}))
        .await
        .unwrap();

    assert_eq!(
        books.spend("summaries").await,
        json!([{ "split": {}, "quantity": 300 }])
    );
}

#[tokio::test]
async fn caps_each_value_of_a_split_label_apart_and_skips_reservations_without_it() {
    let books = books().await;
    books
        .budget(
            json!({ "id": "per-member", "meter": "tokens", "limit": 500, "splitBy": ["member"] }),
        )
        .await
        .unwrap();

    books
        .reserve("r1", json!({ "tokens": 400 }), json!({ "member": "ada" }))
        .await
        .unwrap();
    books
        .reserve("r2", json!({ "tokens": 400 }), json!({ "member": "grace" }))
        .await
        .unwrap();
    books
        .reserve("r3", json!({ "tokens": 9000 }), json!({ "job": "nightly" }))
        .await
        .unwrap();

    assert_matches(
        &books
            .reserve("r4", json!({ "tokens": 200 }), json!({ "member": "ada" }))
            .await,
        &denied(json!({ "split": { "member": "ada" }, "spent": 400 })),
    );
    assert_eq!(
        books.spend("per-member").await,
        json!([
            { "split": { "member": "ada" }, "quantity": 400 },
            { "split": { "member": "grace" }, "quantity": 400 },
        ])
    );
}

#[tokio::test]
async fn returns_the_first_grant_when_retried_with_the_same_id_charging_once() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap();
    let first = books
        .reserve("r1", json!({ "tokens": 400 }), json!({ "member": "ada" }))
        .await;
    books.org.clock.advance(HOUR);

    assert_eq!(
        books
            .reserve("r1", json!({ "tokens": 400 }), json!({ "member": "ada" }))
            .await,
        first
    );
    assert_eq!(
        books
            .reserve("r1", json!({ "tokens": 401 }), json!({ "member": "ada" }))
            .await,
        Err(ReserveError::ReservationConflict(ReservationConflict {
            id: decode(json!("r1")),
        }))
    );
    assert_matches(
        &books
            .reserve("r1", json!({ "tokens": 400 }), json!({ "member": "grace" }))
            .await,
        &json!({ "Err": { "_tag": "ReservationConflict" } }),
    );
    assert_eq!(
        books.spend("tokens-daily").await,
        json!([{ "split": {}, "quantity": 400 }])
    );
}

#[tokio::test]
async fn checks_a_denied_id_again_when_it_is_retried() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 100 }))
        .await
        .unwrap();
    assert_matches(
        &books
            .reserve("r1", json!({ "tokens": 200 }), json!({}))
            .await,
        &denied(json!({})),
    );

    books.set_limit("tokens-daily", 200).await.unwrap();

    assert_matches(
        &books
            .reserve("r1", json!({ "tokens": 200 }), json!({}))
            .await,
        &granted(),
    );
}

/// A request is a reservation a budget decided: each grant once, however often it is retried,
/// and each denial, retries included, since each is checked afresh. A request refused before any
/// budget decided, for a conflicting id or an unknown meter, is not one.
#[tokio::test]
async fn counts_each_grant_once_and_each_denial_as_a_request() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 100 }))
        .await
        .unwrap();
    let start = books.org.clock.get();
    books
        .reserve("r1", json!({ "tokens": 100 }), json!({}))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 100 }), json!({}))
        .await
        .unwrap();
    assert_matches(
        &books.reserve("r1", json!({ "tokens": 1 }), json!({})).await,
        &json!({ "Err": { "_tag": "ReservationConflict" } }),
    );
    assert_matches(
        &books
            .reserve("r2", json!({ "minutes": 1 }), json!({}))
            .await,
        &json!({ "Err": { "_tag": "UnknownMeter" } }),
    );
    for _ in 0..2 {
        assert_matches(
            &books.reserve("r2", json!({ "tokens": 1 }), json!({})).await,
            &denied(json!({})),
        );
    }

    let denials: Vec<i64> =
        sqlx::query_scalar("SELECT denied_at FROM denials WHERE tenant_id = $1")
            .bind(books.org.id.as_str())
            .fetch_all(&books.org.database.pool)
            .await
            .unwrap();
    assert_eq!(denials, [start, start]);
    let requests = request_count(
        &books.org.database.pool,
        &books.org.id,
        Timestamp::try_from(start).unwrap(),
        Timestamp::try_from(start + 1).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(requests, 3, "one grant and two denials");
}

#[tokio::test]
async fn refuses_a_meter_the_tenant_has_not_defined() {
    let books = books().await;
    assert_eq!(
        books
            .reserve("r1", json!({ "tokens": 1, "minutes": 5 }), json!({}))
            .await,
        Err(ReserveError::UnknownMeter(UnknownMeter {
            meter: decode(json!("minutes")),
        }))
    );
}

#[tokio::test]
async fn starts_a_fresh_window_when_the_last_one_ends() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 1000 }), json!({}))
        .await
        .unwrap();
    assert_matches(
        &books.reserve("r2", json!({ "tokens": 1 }), json!({})).await,
        &denied(json!({})),
    );

    books.set_now(october() + 24 * HOUR);

    assert_matches(
        &books
            .reserve("r3", json!({ "tokens": 1000 }), json!({}))
            .await,
        &granted(),
    );
}

/// A budget with no anchor that refuses its first reservation has no window of its own yet, so
/// its refusal names no reset: the window the message would name was only the one that
/// reservation would have started.
#[tokio::test]
async fn a_budget_refusing_its_first_reservation_names_no_reset() {
    let books = books().await;
    books
        .budget(json!({
            "id": "tokens-daily", "meter": "tokens", "limit": 100,
            "window": { "length": day(), "anchor": null },
        }))
        .await
        .unwrap();
    let Err(ReserveError::Denied(first)) = books
        .reserve("r1", json!({ "tokens": 101 }), json!({}))
        .await
    else {
        panic!("the first reservation past the limit was granted");
    };
    assert!(!first.scheduled);
    assert_eq!(
        first.message(),
        "budget tokens-daily has 0 of its 100 tokens spent in this window, so it refused 101 more."
    );
    // Once charged, it has windows of its own, and a refusal says when this one resets.
    books
        .reserve("r2", json!({ "tokens": 60 }), json!({}))
        .await
        .unwrap();
    let Err(ReserveError::Denied(later)) = books
        .reserve("r3", json!({ "tokens": 41 }), json!({}))
        .await
    else {
        panic!("a reservation past the limit was granted");
    };
    assert!(later.scheduled);
    assert!(
        later.message().contains(" It resets "),
        "{}",
        later.message()
    );
}

/// Nothing orders calls, so a call can read the time, then find the budget anchored by a call
/// that read it later. A budget anchored at its first reservation has no window before it: such
/// a call counts in, and is refused by, the first window, never one before the anchor, and is
/// priced in its first part when a price change cuts it.
#[tokio::test]
async fn counts_a_reservation_timed_before_its_budgets_first_in_the_first_window() {
    let books = books().await;
    let first = october() + 9 * HOUR;
    books.price("tokens", october(), 1, 1).await.unwrap();
    books.price("tokens", first + 2 * HOUR, 2, 1).await.unwrap();
    books
        .budget(json!({
            "id": "tokens-daily", "meter": "tokens", "limit": 100,
            "window": { "length": day(), "anchor": null },
        }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 10 }), json!({}))
        .await
        .unwrap();

    books.set_now(first - 5);
    books
        .reserve("r2", json!({ "tokens": 20 }), json!({}))
        .await
        .unwrap();
    assert_matches(
        &books
            .reserve("r3", json!({ "tokens": 71 }), json!({}))
            .await,
        &denied(json!({ "window": { "start": first, "end": first + DAY }, "spent": 30 })),
    );

    books.set_now(first + HOUR);
    assert_eq!(
        books.spend("tokens-daily").await,
        json!([{ "split": {}, "quantity": 30 }])
    );
    assert_matches(
        &books.state("tokens-daily").await,
        &json!({ "Ok": {
            "spend": [{ "split": {}, "quantity": 30, "microdollars": 30, "unpriced": 0 }],
        } }),
    );
    let windows: Vec<i64> = sqlx::query_scalar("SELECT DISTINCT window_start FROM spend")
        .fetch_all(&books.org.database.pool)
        .await
        .unwrap();
    assert_eq!(windows, [first]);
}

#[tokio::test]
async fn anchors_a_budget_without_an_anchor_at_its_first_reservation() {
    let books = books().await;
    books
        .budget(json!({
            "id": "monthly",
            "meter": "tokens",
            "limit": 1000,
            "window": { "length": { "_tag": "Months", "count": 1 }, "anchor": null },
        }))
        .await
        .unwrap();
    assert_matches(
        &books.state("monthly").await,
        &json!({ "Ok": { "window": null, "anchor": null } }),
    );

    books.set_now(at("2026-10-15T08:00:00Z"));
    books
        .reserve("r1", json!({ "tokens": 600 }), json!({}))
        .await
        .unwrap();

    assert_matches(
        &books.state("monthly").await,
        &json!({ "Ok": {
            "window": { "start": at("2026-10-15T08:00:00Z"), "end": at("2026-11-15T08:00:00Z") },
            "anchor": at("2026-10-15T08:00:00Z"),
            "spend": [{ "split": {}, "quantity": 600 }],
        } }),
    );
    books.set_now(at("2026-11-15T07:59:00Z"));
    assert_matches(
        &books
            .reserve("r2", json!({ "tokens": 401 }), json!({}))
            .await,
        &denied(json!({})),
    );
    books.set_now(at("2026-11-15T08:00:00Z"));
    assert_matches(
        &books
            .reserve("r3", json!({ "tokens": 1000 }), json!({}))
            .await,
        &granted(),
    );
}

// record_spent

#[tokio::test]
async fn records_spend_in_every_budget_that_counts_it_whatever_room_or_status_it_has() {
    let books = priced().await;
    let one = |id: &str, limit: u64| json!({ "id": id, "meter": "tokens", "limit": limit });
    let mut split = one("split", 10);
    split["splitBy"] = json!(["customer"]);
    let mut unanchored = one("unanchored", 10);
    unanchored["window"] = json!({ "length": day(), "anchor": null });
    let mut other = one("other", 10);
    other["labels"] = json!({ "customer": "c2" });
    let dollars = json!({ "id": "dollars", "meters": ["tokens", "calls"], "limit": 1 });
    let budgets = [
        one("full", 10),
        one("frozen", 1_000),
        one("archived", 1_000),
    ];
    for fields in budgets
        .into_iter()
        .chain([split, unanchored, other, dollars])
    {
        books.budget(fields).await.unwrap();
    }
    books
        .set_status("frozen", BudgetStatus::Frozen)
        .await
        .unwrap();
    books
        .set_status("archived", BudgetStatus::Archived)
        .await
        .unwrap();
    let now = october() + 10 * HOUR;
    books.set_now(now);

    let customer = json!({ "customer": "c1" });
    // Twice, as a caller that lost the first answer would: once is counted.
    for _ in 0..2 {
        let recorded = books
            .record("s1", json!({ "tokens": 40 }), customer.clone())
            .await;
        assert_eq!(recorded, Ok(()));
    }

    let whole = json!([{ "split": {}, "quantity": 40 }]);
    for id in ["full", "frozen", "unanchored"] {
        assert_eq!(books.spend(id).await, whole, "{id}");
    }
    assert_eq!(
        books.spend("split").await,
        json!([{ "split": { "customer": "c1" }, "quantity": 40 }])
    );
    // At 1.5 micro-dollars a token.
    assert_eq!(
        books.spend("dollars").await,
        json!([{ "split": {}, "quantity": 60 }])
    );
    for id in ["archived", "other"] {
        assert_eq!(books.spend(id).await, json!([]), "{id}");
    }
    assert_matches(
        &books.state("unanchored").await,
        &json!({ "Ok": { "anchor": now } }),
    );
    let pool = &books.org.database.pool;
    assert_eq!(spend_off_its_charges(pool).await, Vec::<String>::new());
    assert_eq!(charges_off_their_lines(pool).await, Vec::<String>::new());

    // It is settled, so no settlement takes it back, and reservations see it.
    assert_eq!(
        books.settle("s1", json!({ "tokens": 0 })).await,
        Err(SettleError::AlreadySettled(AlreadySettled {
            id: decode(json!("s1")),
        }))
    );
    books
        .set_status("frozen", BudgetStatus::Active)
        .await
        .unwrap();
    assert_matches(
        &books.reserve("r1", json!({ "tokens": 1 }), customer).await,
        &denied(json!({ "budget": "dollars", "limit": 1, "spent": 60 })),
    );
}

#[tokio::test]
async fn records_no_spend_under_an_id_in_use_on_an_unknown_or_unpriced_meter_or_for_a_revoked_key()
{
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 100 }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 5 }), json!({}))
        .await
        .unwrap();
    let conflict = Err(RecordError::ReservationConflict(ReservationConflict {
        id: decode(json!("r1")),
    }));

    // Unsettled, though its quantities are the same; then settled, at others.
    assert_eq!(
        books.record("r1", json!({ "tokens": 5 }), json!({})).await,
        conflict
    );
    books.settle("r1", json!({ "tokens": 5 })).await.unwrap();
    assert_eq!(
        books.record("r1", json!({ "tokens": 6 }), json!({})).await,
        conflict
    );
    assert_eq!(
        books.record("s1", json!({ "nope": 5 }), json!({})).await,
        Err(RecordError::UnknownMeter(UnknownMeter {
            meter: decode(json!("nope")),
        }))
    );

    books.price("calls", october(), 20, 1).await.unwrap();
    books
        .budget(json!({ "id": "dollars", "meters": ["calls"], "limit": 100 }))
        .await
        .unwrap();
    books.set_now(october() - HOUR);
    assert_eq!(
        books.record("s1", json!({ "calls": 5 }), json!({})).await,
        Err(RecordError::UnpricedMeter(UnpricedMeter {
            meter: decode(json!("calls")),
            budget: decode(json!("dollars")),
        }))
    );
    books.set_now(october() + 9 * HOUR);

    let request = json!({ "id": "s1", "quantities": { "tokens": 5 }, "labels": {} });
    create_key(&books.org.tenant(), "spender", KeyRole::Spender, None, None).await;
    allowed(books.record_as("spender", &request).await).unwrap();
    books.revoke("spender").await.unwrap();
    let again = json!({ "id": "s2", "quantities": { "tokens": 5 }, "labels": {} });
    assert_eq!(
        refusal(books.record_as("spender", &again).await),
        Err(Refused::Unauthenticated)
    );

    assert_eq!(
        books.spend("tokens-daily").await,
        json!([{ "split": {}, "quantity": 10 }])
    );
}

// settle

#[tokio::test]
async fn corrects_the_charge_in_the_window_the_reservation_was_made_in() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 800, "calls": 1 }), json!({}))
        .await
        .unwrap();
    books.set_now(october() + 30 * HOUR);
    books
        .reserve("r2", json!({ "tokens": 50 }), json!({}))
        .await
        .unwrap();

    assert_eq!(
        books
            .settle("r1", json!({ "tokens": 300, "calls": 1 }))
            .await,
        Ok(Settlement {
            id: decode(json!("r1")),
            settled_at: decode(json!(october() + 30 * HOUR)),
        })
    );

    assert_eq!(
        books.spend("tokens-daily").await,
        json!([{ "split": {}, "quantity": 50 }])
    );
    books.set_now(october() + 9 * HOUR);
    assert_eq!(
        books.spend("tokens-daily").await,
        json!([{ "split": {}, "quantity": 300 }])
    );
}

#[tokio::test]
async fn can_push_spend_past_the_limit_and_then_denies_later_reservations() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 500 }), json!({}))
        .await
        .unwrap();

    books.settle("r1", json!({ "tokens": 1200 })).await.unwrap();

    assert_eq!(
        books.spend("tokens-daily").await,
        json!([{ "split": {}, "quantity": 1200 }])
    );
    assert_matches(
        &books.reserve("r2", json!({ "tokens": 0 }), json!({})).await,
        &denied(json!({ "spent": 1200 })),
    );
}

#[tokio::test]
async fn keeps_spend_exact_at_the_largest_quantities() {
    let books = books().await;
    books
        .reserve("r1", json!({ "tokens": 0 }), json!({}))
        .await
        .unwrap();
    books
        .reserve("r2", json!({ "tokens": 2 }), json!({}))
        .await
        .unwrap();
    books
        .settle("r1", json!({ "tokens": MAX_SAFE }))
        .await
        .unwrap();

    // Counting both lines takes the total past 2^53 − 1, so it reports 2^53 − 1.
    assert_matches(
        &books
            .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": MAX_SAFE }))
            .await,
        &json!({ "Ok": { "spend": [{ "split": {}, "quantity": MAX_SAFE }] } }),
    );
    assert_matches(
        &books.reserve("r3", json!({ "tokens": 0 }), json!({})).await,
        &denied(json!({})),
    );
    books.settle("r2", json!({ "tokens": 0 })).await.unwrap();

    assert_eq!(
        books.spend("tokens-daily").await,
        json!([{ "split": {}, "quantity": MAX_SAFE }])
    );
    assert_matches(
        &books.reserve("r4", json!({ "tokens": 1 }), json!({})).await,
        &denied(json!({})),
    );
    assert_matches(
        &books.reserve("r5", json!({ "tokens": 0 }), json!({})).await,
        &granted(),
    );
}

#[tokio::test]
async fn settles_at_most_once_and_repeats_the_first_settlement_for_the_same_quantities() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 500, "calls": 1 }), json!({}))
        .await
        .unwrap();
    let first = books
        .settle("r1", json!({ "tokens": 200, "calls": 1 }))
        .await;
    books.org.clock.advance(HOUR);

    assert_eq!(
        books
            .settle("r1", json!({ "tokens": 200, "calls": 1 }))
            .await,
        first
    );
    assert_eq!(
        books
            .settle("r1", json!({ "tokens": 300, "calls": 1 }))
            .await,
        Err(SettleError::AlreadySettled(AlreadySettled {
            id: decode(json!("r1")),
        }))
    );
    assert_eq!(
        books.spend("tokens-daily").await,
        json!([{ "split": {}, "quantity": 200 }])
    );
}

#[tokio::test]
async fn refuses_quantities_for_other_meters_than_the_reservation_charged() {
    let books = books().await;
    books
        .reserve("r1", json!({ "tokens": 500, "calls": 1 }), json!({}))
        .await
        .unwrap();
    let mismatch = Err(SettleError::MetersMismatch(MetersMismatch {
        id: decode(json!("r1")),
    }));

    assert_eq!(books.settle("r1", json!({ "tokens": 500 })).await, mismatch);
    assert_eq!(
        books
            .settle("r1", json!({ "tokens": 500, "calls": 1, "minutes": 2 }))
            .await,
        mismatch
    );
    assert_eq!(
        books.settle("r2", json!({ "tokens": 500 })).await,
        Err(SettleError::ReservationNotFound(ReservationNotFound {
            id: decode(json!("r2")),
        }))
    );
}

// budgets

#[tokio::test]
async fn counts_the_matching_spend_already_in_a_new_budgets_current_window_not_earlier_ones() {
    let books = books().await;
    books
        .reserve(
            "yesterday",
            json!({ "tokens": 1000 }),
            json!({ "member": "ada" }),
        )
        .await
        .unwrap();
    books.set_now(october() + 30 * HOUR);
    books
        .reserve(
            "today-ada",
            json!({ "tokens": 300 }),
            json!({ "member": "ada" }),
        )
        .await
        .unwrap();
    books
        .reserve(
            "today-grace",
            json!({ "tokens": 200 }),
            json!({ "member": "grace" }),
        )
        .await
        .unwrap();
    books
        .reserve("today-batch", json!({ "tokens": 5000 }), json!({}))
        .await
        .unwrap();

    assert_matches(
        &books
            .budget(json!({ "id": "per-member", "meter": "tokens", "limit": 500, "splitBy": ["member"] }))
            .await,
        &json!({ "Ok": {
            "window": { "start": october() + 24 * HOUR, "end": october() + 48 * HOUR },
            "spend": [
                { "split": { "member": "ada" }, "quantity": 300 },
                { "split": { "member": "grace" }, "quantity": 200 },
            ],
        } }),
    );
    assert_matches(
        &books
            .reserve(
                "more-ada",
                json!({ "tokens": 201 }),
                json!({ "member": "ada" }),
            )
            .await,
        &denied(json!({})),
    );

    books
        .settle("today-ada", json!({ "tokens": 100 }))
        .await
        .unwrap();
    assert_eq!(
        books.spend("per-member").await,
        json!([
            { "split": { "member": "ada" }, "quantity": 100 },
            { "split": { "member": "grace" }, "quantity": 200 },
        ])
    );
}

#[tokio::test]
async fn counts_no_earlier_spend_for_a_budget_that_anchors_at_its_first_reservation() {
    let books = books().await;
    books
        .reserve("r1", json!({ "tokens": 900 }), json!({}))
        .await
        .unwrap();

    assert_matches(
        &books
            .budget(json!({
                "id": "monthly",
                "meter": "tokens",
                "limit": 1000,
                "window": { "length": { "_tag": "Months", "count": 1 }, "anchor": null },
            }))
            .await,
        &json!({ "Ok": { "window": null, "spend": [] } }),
    );
    assert_matches(
        &books
            .reserve("r2", json!({ "tokens": 1000 }), json!({}))
            .await,
        &granted(),
    );
}

#[tokio::test]
async fn returns_the_existing_budget_for_the_same_definition_and_refuses_a_different_one() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 400 }), json!({}))
        .await
        .unwrap();

    assert_matches(
        &books
            .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 1000 }))
            .await,
        &json!({ "Ok": { "spend": [{ "split": {}, "quantity": 400 }] } }),
    );
    assert_eq!(
        books
            .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 2000 }))
            .await,
        Err(DefineBudgetError::BudgetConflict(BudgetConflict {
            id: decode(json!("tokens-daily")),
        }))
    );
    assert_eq!(
        books
            .budget(json!({ "id": "minutes-daily", "meter": "minutes", "limit": 10 }))
            .await,
        Err(DefineBudgetError::UnknownMeter(UnknownMeter {
            meter: decode(json!("minutes")),
        }))
    );
}

// names

#[tokio::test]
async fn names_a_budget_defined_by_its_id_by_its_id_and_chooses_the_id_of_one_defined_by_its_name()
{
    let books = books().await;
    let by_id = books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap();
    assert_eq!(by_id.definition.name.as_str(), "tokens-daily");

    let named = books
        .budget(json!({ "name": "Tokens – weekly", "meter": "tokens", "limit": 5000 }))
        .await
        .unwrap();
    let id = named.definition.id.clone();
    let random = id
        .as_str()
        .strip_prefix("bgt_")
        .expect("an id Tidegate chose");
    assert!(
        random.len() == 10
            && random
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()),
        "{id:?}"
    );
    assert_eq!(named.definition.name.as_str(), "Tokens – weekly");
    // The same request again, in any case, finds the budget, and keeps its name as it is.
    let again = books
        .budget(json!({ "name": "TOKENS – WEEKLY", "meter": "tokens", "limit": 5000 }))
        .await
        .unwrap();
    assert_eq!(again.definition.id, id);
    assert_eq!(again.definition.name.as_str(), "Tokens – weekly");
    assert_eq!(books.budgets().await.len(), 2);
    // Another definition by its name is refused, naming the budget that has it, and the name as
    // it has it.
    assert_eq!(
        books
            .budget(json!({ "name": "tokens – weekly", "meter": "tokens", "limit": 6000 }))
            .await,
        Err(DefineBudgetError::BudgetNameTaken(BudgetNameTaken {
            name: decode(json!("Tokens – weekly")),
            budget: id.clone(),
        }))
    );
    // So is a new id with the name of a budget in effect, given or its own.
    assert_eq!(
        books
            .budget(
                json!({ "id": "weekly", "name": "Tokens – Weekly", "meter": "calls", "limit": 1 })
            )
            .await,
        Err(DefineBudgetError::BudgetNameTaken(BudgetNameTaken {
            name: decode(json!("Tokens – weekly")),
            budget: id.clone(),
        }))
    );
    books.rename(id.as_str(), "Weekly").await.unwrap();
    assert_eq!(
        books
            .budget(json!({ "id": "WEEKLY", "meter": "calls", "limit": 1 }))
            .await,
        Err(DefineBudgetError::BudgetNameTaken(BudgetNameTaken {
            name: decode(json!("Weekly")),
            budget: id.clone(),
        }))
    );
    // A request by id with a name the budget doesn't have is another definition.
    assert_eq!(
        books
            .budget(
                json!({ "id": "tokens-daily", "name": "Other", "meter": "tokens", "limit": 1000 })
            )
            .await,
        Err(DefineBudgetError::BudgetConflict(BudgetConflict {
            id: decode(json!("tokens-daily")),
        }))
    );
    assert_eq!(books.budgets().await.len(), 2);
}

#[tokio::test]
async fn frees_an_archived_budgets_name_and_restores_it_only_while_no_other_has_it() {
    let books = books().await;
    let first = books
        .budget(json!({ "name": "Search", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap()
        .definition
        .id;
    books
        .set_status(first.as_str(), BudgetStatus::Archived)
        .await
        .unwrap();
    let second = books
        .budget(json!({ "name": "search", "meter": "tokens", "limit": 2000 }))
        .await
        .unwrap()
        .definition
        .id;
    assert_ne!(first, second);

    for status in [BudgetStatus::Active, BudgetStatus::Frozen] {
        assert_eq!(
            books.set_status(first.as_str(), status).await,
            // By the name as the other budget has it.
            Err(SetBudgetStatusError::BudgetNameTaken(BudgetNameTaken {
                name: decode(json!("search")),
                budget: second.clone(),
            }))
        );
    }
    assert_eq!(books.status(first.as_str()).await, BudgetStatus::Archived);
    // An archived budget may take a name another has; renamed apart, it comes back.
    books.rename(first.as_str(), "SEARCH").await.unwrap();
    books.rename(first.as_str(), "Search (old)").await.unwrap();
    books
        .set_status(first.as_str(), BudgetStatus::Active)
        .await
        .unwrap();
}

#[tokio::test]
async fn renames_a_budget_unless_another_in_effect_has_the_name_and_records_each_rename() {
    let books = books().await;
    for id in ["alpha", "beta"] {
        books
            .budget(json!({ "id": id, "meter": "tokens", "limit": 1 }))
            .await
            .unwrap();
    }
    let before = allowed(books.org.tenant().history(&admin(), None).await).entries;

    assert_eq!(
        books.rename("alpha", "Beta").await,
        Err(RenameBudgetError::BudgetNameTaken(BudgetNameTaken {
            name: decode(json!("beta")),
            budget: decode(json!("beta")),
        }))
    );
    assert_eq!(
        books.rename("gamma", "Gamma").await,
        Err(RenameBudgetError::BudgetNotFound(BudgetNotFound {
            id: decode(json!("gamma")),
        }))
    );
    assert_matches(
        &books.rename("alpha", "Alpha – daily").await,
        &json!({ "Ok": { "definition": { "id": "alpha", "name": "Alpha – daily" } } }),
    );
    // The name it has already changes and records nothing; the same in another case does.
    books.rename("alpha", "Alpha – daily").await.unwrap();
    books.rename("alpha", "ALPHA – DAILY").await.unwrap();
    // It is named so wherever it is read.
    assert_matches(
        &books.state("alpha").await,
        &json!({ "Ok": { "definition": { "name": "ALPHA – DAILY" } } }),
    );

    let page = allowed(books.org.tenant().history(&admin(), None).await);
    assert_matches(
        &page.entries.iter().take(2).collect::<Vec<_>>(),
        &json!([
            { "change": { "_tag": "BudgetRenamed", "budget": "alpha",
                          "before": "Alpha – daily", "after": "ALPHA – DAILY" } },
            { "change": { "_tag": "BudgetRenamed", "budget": "alpha",
                          "before": "alpha", "after": "Alpha – daily" } },
        ]),
    );
    assert_eq!(page.entries.len(), before.len() + 2);
}

#[tokio::test]
async fn a_refusal_names_the_budget_by_its_name() {
    let books = books().await;
    books
        .budget(
            json!({ "id": "tokens-daily", "name": "Tokens – daily", "meter": "tokens",
                        "limit": 10 }),
        )
        .await
        .unwrap();

    let refused = books
        .reserve("r1", json!({ "tokens": 11 }), json!({}))
        .await
        .unwrap_err();

    assert_matches(
        &refused,
        &json!({ "_tag": "Denied", "budget": "tokens-daily", "budgetName": "Tokens – daily" }),
    );
    assert!(
        refused
            .message()
            .starts_with(r#"budget "Tokens – daily" has 0 of its 10 tokens spent"#),
        "{}",
        refused.message()
    );
}

#[tokio::test]
async fn applies_a_new_limit_from_the_next_reservation() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 800 }), json!({}))
        .await
        .unwrap();

    assert_matches(
        &books.set_limit("tokens-daily", 500).await,
        &json!({ "Ok": {
            "definition": { "limit": 500 },
            "spend": [{ "split": {}, "quantity": 800 }],
        } }),
    );

    assert_matches(
        &books.reserve("r2", json!({ "tokens": 0 }), json!({})).await,
        &denied(json!({ "limit": 500, "spent": 800 })),
    );
}

#[tokio::test]
async fn stops_limiting_once_archived_and_settles_the_reservations_it_counted() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 1000 }), json!({}))
        .await
        .unwrap();

    books
        .set_status("tokens-daily", BudgetStatus::Archived)
        .await
        .unwrap();

    assert_matches(
        &books
            .reserve("r2", json!({ "tokens": 1000 }), json!({}))
            .await,
        &granted(),
    );
    assert_matches(
        &books.settle("r1", json!({ "tokens": 10 })).await,
        &json!({ "Ok": {} }),
    );
}

// apps

#[tokio::test]
async fn counts_an_apps_budget_only_for_its_keys_reservations_and_the_organizations_for_all() {
    let books = books().await;
    books.app("nudge").await;
    books.app("tuna").await;
    let nudge = books.key_of("nudge").await;
    let tuna = books.key_of("tuna").await;
    books
        .budget(json!({ "id": "everyone", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap();
    books
        .budget(json!({ "id": "nudge-only", "meter": "tokens", "limit": 300, "app": "nudge" }))
        .await
        .unwrap();

    books
        .reserve_as(&nudge, "r1", json!({ "tokens": 200 }), json!({}))
        .await
        .unwrap();
    books
        .reserve_as(&tuna, "r2", json!({ "tokens": 500 }), json!({}))
        .await
        .unwrap();
    // A key without an app spends as none, whatever its labels say.
    books
        .reserve("r3", json!({ "tokens": 100 }), json!({ "app": "nudge" }))
        .await
        .unwrap();

    assert_eq!(
        books.spend("nudge-only").await,
        json!([{ "split": {}, "quantity": 200 }])
    );
    assert_eq!(
        books.spend("everyone").await,
        json!([{ "split": {}, "quantity": 800 }])
    );
    // A reservation must fit both: the app's own budget refuses one, the organization's another.
    assert_matches(
        &books
            .reserve_as(&nudge, "r4", json!({ "tokens": 101 }), json!({}))
            .await,
        &denied(json!({ "budget": "nudge-only", "spent": 200 })),
    );
    assert_matches(
        &books
            .reserve_as(&tuna, "r5", json!({ "tokens": 201 }), json!({}))
            .await,
        &denied(json!({ "budget": "everyone", "spent": 800 })),
    );
    assert_matches(
        &books
            .reserve_as(&tuna, "r6", json!({ "tokens": 200 }), json!({}))
            .await,
        &granted(),
    );
}

#[tokio::test]
async fn refuses_a_reservation_id_that_another_apps_key_has_used() {
    let books = books().await;
    books.app("nudge").await;
    books.app("tuna").await;
    let nudge = books.key_of("nudge").await;
    let tuna = books.key_of("tuna").await;
    let first = books
        .reserve_as(&nudge, "r1", json!({ "tokens": 5 }), json!({}))
        .await;
    let conflict = Err(ReserveError::ReservationConflict(ReservationConflict {
        id: decode(json!("r1")),
    }));

    assert_eq!(
        books
            .reserve_as(&tuna, "r1", json!({ "tokens": 5 }), json!({}))
            .await,
        conflict
    );
    assert_eq!(
        books.reserve("r1", json!({ "tokens": 5 }), json!({})).await,
        conflict
    );
    assert_eq!(
        books
            .reserve_as(&nudge, "r1", json!({ "tokens": 5 }), json!({}))
            .await,
        first
    );
}

#[tokio::test]
async fn counts_only_its_apps_spend_already_in_a_new_budgets_current_window() {
    let books = books().await;
    books.app("nudge").await;
    books.app("tuna").await;
    let nudge = books.key_of("nudge").await;
    let tuna = books.key_of("tuna").await;
    books
        .reserve_as(
            &nudge,
            "r1",
            json!({ "tokens": 200 }),
            json!({ "member": "ada" }),
        )
        .await
        .unwrap();
    books
        .reserve_as(
            &tuna,
            "r2",
            json!({ "tokens": 500 }),
            json!({ "member": "ada" }),
        )
        .await
        .unwrap();
    books
        .reserve("r3", json!({ "tokens": 100 }), json!({ "member": "ada" }))
        .await
        .unwrap();

    assert_matches(
        &books
            .budget(json!({
                "id": "nudge-members",
                "meter": "tokens",
                "limit": 300,
                "app": "nudge",
                "splitBy": ["member"],
            }))
            .await,
        &json!({ "Ok": {
            "definition": { "app": "nudge" },
            "spend": [{ "split": { "member": "ada" }, "quantity": 200 }],
        } }),
    );
}

#[tokio::test]
async fn refuses_a_budget_or_a_key_for_an_app_the_tenant_has_not_defined() {
    let books = books().await;

    assert_eq!(
        books
            .budget(json!({ "id": "nudge-only", "meter": "tokens", "limit": 300, "app": "nudge" }))
            .await,
        Err(DefineBudgetError::UnknownApp(UnknownApp {
            app: decode(json!("nudge")),
        }))
    );
    let created = allowed(
        books
            .org
            .tenant()
            .create_key(
                &admin(),
                &decode(json!("nudge-key")),
                &crate::store_ledger_fixture::hash_of("nudge-key"),
                &decode(json!({ "name": "nudge-key", "role": "spender", "app": "nudge" })),
            )
            .await,
    );
    assert_matches(
        &created,
        &json!({ "Err": { "_tag": "UnknownApp", "app": "nudge" } }),
    );
}

#[tokio::test]
async fn removes_an_app_with_its_budgets_once_no_key_belongs_to_it_and_frees_its_id() {
    let books = books().await;
    books.app("nudge").await;
    books.app("tuna").await;
    books.key_of("nudge").await;
    books
        .budget(json!({ "id": "everyone", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap();
    books
        .budget(json!({ "id": "nudge-only", "meter": "tokens", "limit": 300, "app": "nudge" }))
        .await
        .unwrap();
    books
        .budget(json!({ "id": "tuna-only", "meter": "tokens", "limit": 300, "app": "tuna" }))
        .await
        .unwrap();

    assert_eq!(
        books.remove_app("nudge").await,
        Err(RemoveAppError::AppHasKeys(AppHasKeys {
            id: decode(json!("nudge")),
        }))
    );
    books.revoke("nudge-key").await.unwrap();
    assert_eq!(books.remove_app("nudge").await, Ok(()));

    assert_eq!(json_of(&books.apps().await), json!([{ "id": "tuna" }]));
    assert_eq!(books.budgets().await, ["everyone", "tuna-only"]);
    assert_eq!(json_of(&books.app("nudge").await), json!({ "id": "nudge" }));
    assert_eq!(
        books.remove_app("sorted").await,
        Err(RemoveAppError::AppNotFound(AppNotFound {
            id: decode(json!("sorted")),
        }))
    );
}

#[tokio::test]
async fn refuses_to_remove_an_app_that_has_spent_even_once_its_keys_are_revoked() {
    let books = books().await;
    books.app("nudge").await;
    books
        .budget(json!({ "id": "nudge-only", "meter": "tokens", "limit": 300, "app": "nudge" }))
        .await
        .unwrap();
    let nudge = books.key_of("nudge").await;
    books
        .reserve_as(&nudge, "r1", json!({ "tokens": 1 }), json!({}))
        .await
        .unwrap();
    books.revoke("nudge-key").await.unwrap();

    assert_eq!(
        books.remove_app("nudge").await,
        Err(RemoveAppError::AppHasSpend(AppHasSpend {
            id: decode(json!("nudge")),
        }))
    );
    assert_eq!(books.budgets().await, ["nudge-only"]);
}

// environments

#[tokio::test]
async fn counts_an_environments_budget_only_for_its_keys_reservations_beside_every_other() {
    let books = books().await;
    let staging = books.key_in("staging", None).await;
    let development = books.key_in("development", None).await;
    // A cap on all of it, one on production alone, and one on each member in staging.
    books
        .budget(json!({ "id": "everywhere", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap();
    books
        .budget(json!({
            "id": "production", "meter": "tokens", "limit": 600, "environment": "production",
        }))
        .await
        .unwrap();
    books
        .budget(json!({
            "id": "staging-members",
            "meter": "tokens",
            "limit": 100,
            "environment": "staging",
            "splitBy": ["member"],
        }))
        .await
        .unwrap();

    // The manager key was created without an environment, so it spends in production.
    books
        .reserve("p1", json!({ "tokens": 500 }), json!({ "member": "ada" }))
        .await
        .unwrap();
    books
        .reserve_as(
            &staging,
            "s1",
            json!({ "tokens": 100 }),
            json!({ "member": "ada" }),
        )
        .await
        .unwrap();
    books
        .reserve_as(
            &staging,
            "s2",
            json!({ "tokens": 50 }),
            json!({ "member": "grace" }),
        )
        .await
        .unwrap();
    // A label named `environment` is only a label.
    books
        .reserve_as(
            &development,
            "d1",
            json!({ "tokens": 10 }),
            json!({ "environment": "staging", "member": "ada" }),
        )
        .await
        .unwrap();

    assert_eq!(
        books.spend("everywhere").await,
        json!([{ "split": {}, "quantity": 660 }])
    );
    assert_eq!(
        books.spend("production").await,
        json!([{ "split": {}, "quantity": 500 }])
    );
    assert_eq!(
        books.spend("staging-members").await,
        json!([
            { "split": { "member": "ada" }, "quantity": 100 },
            { "split": { "member": "grace" }, "quantity": 50 },
        ])
    );
    // A reservation must fit every budget that counts it.
    assert_matches(
        &books
            .reserve_as(
                &staging,
                "s3",
                json!({ "tokens": 1 }),
                json!({ "member": "ada" }),
            )
            .await,
        &denied(json!({ "budget": "staging-members", "split": { "member": "ada" } })),
    );
    assert_matches(
        &books
            .reserve("p2", json!({ "tokens": 101 }), json!({}))
            .await,
        &denied(json!({ "budget": "production" })),
    );
    assert_matches(
        &books
            .reserve_as(&development, "d2", json!({ "tokens": 341 }), json!({}))
            .await,
        &denied(json!({ "budget": "everywhere" })),
    );
    assert_matches(
        &books
            .reserve_as(&development, "d3", json!({ "tokens": 340 }), json!({}))
            .await,
        &granted(),
    );
}

#[tokio::test]
async fn counts_one_apps_spend_in_one_environment_for_a_budget_on_both() {
    let books = books().await;
    books.app("nudge").await;
    books
        .budget(json!({
            "id": "nudge-staging",
            "meter": "tokens",
            "limit": 100,
            "app": "nudge",
            "environment": "staging",
        }))
        .await
        .unwrap();
    let nudge_staging = books.key_in("staging", Some("nudge")).await;
    let staging = books.key_in("staging", None).await;
    let nudge = books.key_of("nudge").await;
    books
        .reserve_as(&nudge_staging, "r1", json!({ "tokens": 10 }), json!({}))
        .await
        .unwrap();
    books
        .reserve_as(&staging, "r2", json!({ "tokens": 20 }), json!({}))
        .await
        .unwrap();
    books
        .reserve_as(&nudge, "r3", json!({ "tokens": 40 }), json!({}))
        .await
        .unwrap();

    assert_eq!(
        books.spend("nudge-staging").await,
        json!([{ "split": {}, "quantity": 10 }])
    );
}

#[tokio::test]
async fn refuses_a_reservation_id_that_a_key_in_another_environment_has_used() {
    let books = books().await;
    let staging = books.key_in("staging", None).await;
    let first = books
        .reserve_as(&staging, "r1", json!({ "tokens": 5 }), json!({}))
        .await;

    assert_eq!(
        books.reserve("r1", json!({ "tokens": 5 }), json!({})).await,
        Err(ReserveError::ReservationConflict(ReservationConflict {
            id: decode(json!("r1")),
        }))
    );
    assert_eq!(
        books
            .reserve_as(&staging, "r1", json!({ "tokens": 5 }), json!({}))
            .await,
        first
    );
}

#[tokio::test]
async fn counts_only_its_environments_spend_already_in_a_new_budgets_current_window() {
    let books = books().await;
    let staging = books.key_in("staging", None).await;
    books
        .reserve_as(&staging, "r1", json!({ "tokens": 200 }), json!({}))
        .await
        .unwrap();
    books
        .reserve("r2", json!({ "tokens": 500 }), json!({}))
        .await
        .unwrap();

    assert_matches(
        &books
            .budget(json!({
                "id": "staging", "meter": "tokens", "limit": 300, "environment": "staging",
            }))
            .await,
        &json!({ "Ok": {
            "definition": { "environment": "staging" },
            "spend": [{ "split": {}, "quantity": 200 }],
        } }),
    );
}

#[tokio::test]
async fn lists_production_and_every_environment_a_key_budget_or_reservation_names() {
    let books = books().await;
    assert_eq!(books.environments().await, json!(["production"]));

    books.key_in("staging", None).await;
    let development = books.key_in("development", None).await;
    books
        .reserve_as(&development, "r1", json!({ "tokens": 1 }), json!({}))
        .await
        .unwrap();
    books
        .budget(json!({ "id": "preview", "meter": "tokens", "limit": 1, "environment": "preview" }))
        .await
        .unwrap();
    // Spend keeps an environment listed once no key spends in it.
    books.revoke("development-key").await.unwrap();

    assert_eq!(
        books.environments().await,
        json!(["development", "preview", "production", "staging"])
    );
}

#[tokio::test]
async fn lists_an_environment_only_a_reservation_names_among_many_and_none_only_a_revoked_key_did()
{
    let books = books().await;
    let preview = books.key_in("preview", None).await;
    books
        .reserve_as(&preview, "p1", json!({ "tokens": 1 }), json!({}))
        .await
        .unwrap();
    books.revoke("preview-key").await.unwrap();
    books.key_in("staging", None).await;
    books.revoke("staging-key").await.unwrap();
    // Nearly ten thousand more, in production and development, on either side of preview's one.
    books
        .tamper(
            "INSERT INTO reservations (tenant_id, id, environment, labels, reserved_at)
             SELECT $1, 'bulk-' || n, CASE WHEN n % 2 = 0 THEN 'production' ELSE 'development' END,
                    '{}', 1790000000000 + n
             FROM generate_series(1, 9999) AS n",
        )
        .await;

    assert_eq!(
        books.environments().await,
        json!(["development", "preview", "production"])
    );
}

// prices

#[tokio::test]
async fn prices_each_reservation_at_its_meters_price_when_it_was_made_even_settled_later() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 1_000_000 }))
        .await
        .unwrap();
    books
        .budget(json!({
            "id": "per-member", "meter": "tokens", "limit": 1_000_000, "splitBy": ["member"],
        }))
        .await
        .unwrap();
    // $2 per million tokens from 10:00, then $3 from 12:00.
    books
        .price("tokens", october() + 10 * HOUR, 2_000_000, 1_000_000)
        .await
        .unwrap();
    books
        .price("tokens", october() + 12 * HOUR, 3_000_000, 1_000_000)
        .await
        .unwrap();

    books
        .reserve("before", json!({ "tokens": 1000 }), json!({}))
        .await
        .unwrap();
    books.set_now(october() + 11 * HOUR);
    books
        .reserve(
            "first",
            json!({ "tokens": 400_000 }),
            json!({ "member": "ada" }),
        )
        .await
        .unwrap();
    // At the moment the second price starts, so it is the second price's.
    books.set_now(october() + 12 * HOUR);
    books
        .reserve(
            "second",
            json!({ "tokens": 100_000 }),
            json!({ "member": "grace" }),
        )
        .await
        .unwrap();
    books.set_now(october() + 13 * HOUR);
    books
        .settle("first", json!({ "tokens": 500_000 }))
        .await
        .unwrap();

    assert_matches(
        &books.state("tokens-daily").await,
        &json!({ "Ok": {
            "limitMicrodollars": 3_000_000,
            "spend": [
                { "split": {}, "quantity": 601_000, "microdollars": 1_300_000, "unpriced": 1000 },
            ],
        } }),
    );
    assert_matches(
        &books.state("per-member").await,
        &json!({ "Ok": { "spend": [
            { "split": { "member": "ada" }, "quantity": 500_000, "microdollars": 1_000_000, "unpriced": 0 },
            { "split": { "member": "grace" }, "quantity": 100_000, "microdollars": 300_000, "unpriced": 0 },
        ] } }),
    );
}

#[tokio::test]
async fn prices_spend_reserved_before_the_price_was_set_and_again_once_a_price_is_removed() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 1000 }), json!({}))
        .await
        .unwrap();
    assert_matches(
        &books.state("tokens-daily").await,
        &json!({ "Ok": {
            "limitMicrodollars": null,
            "spend": [{ "microdollars": 0, "unpriced": 1000 }],
        } }),
    );

    books.price("tokens", october(), 5, 1).await.unwrap();
    books
        .price("tokens", october() + 9 * HOUR, 7, 1)
        .await
        .unwrap();
    assert_matches(
        &books.state("tokens-daily").await,
        &json!({ "Ok": {
            "limitMicrodollars": 7000,
            "spend": [{ "microdollars": 7000, "unpriced": 0 }],
        } }),
    );

    // The earlier price lasts again until the next one starts.
    assert_matches(
        &books.unprice("tokens", october() + 9 * HOUR).await,
        &json!({ "Ok": {} }),
    );
    assert_matches(
        &books.state("tokens-daily").await,
        &json!({ "Ok": {
            "limitMicrodollars": 5000,
            "spend": [{ "microdollars": 5000, "unpriced": 0 }],
        } }),
    );
}

#[tokio::test]
async fn costs_exact_totals_rounding_half_up_once_for_each_prices_part_of_a_window() {
    let books = books().await;
    // Half a micro-dollar a unit.
    books.price("tokens", october(), 1, 2).await.unwrap();
    books.price("calls", october(), 1, 2).await.unwrap();
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": MAX_SAFE }))
        .await
        .unwrap();
    books
        .budget(json!({ "id": "calls-daily", "meter": "calls", "limit": 10 }))
        .await
        .unwrap();

    books
        .reserve("r1", json!({ "tokens": 0, "calls": 1 }), json!({}))
        .await
        .unwrap();
    books
        .reserve("r2", json!({ "tokens": 2, "calls": 1 }), json!({}))
        .await
        .unwrap();
    // 2^53 + 1 tokens in all: half of them is 2^52 + 0.5.
    books
        .settle("r1", json!({ "tokens": MAX_SAFE, "calls": 1 }))
        .await
        .unwrap();

    assert_matches(
        &books.state("tokens-daily").await,
        &json!({ "Ok": { "spend": [{ "quantity": MAX_SAFE, "microdollars": (1_u64 << 52) + 1 }] } }),
    );
    // Two calls cost a micro-dollar between them, where rounding each would make it two.
    assert_matches(
        &books.state("calls-daily").await,
        &json!({ "Ok": { "spend": [{ "microdollars": 1 }] } }),
    );
}

#[tokio::test]
async fn returns_the_existing_price_for_the_same_start_and_refuses_another() {
    let books = books().await;
    let first = books.price("tokens", october(), 5, 1).await;

    assert_eq!(books.price("tokens", october(), 5, 1).await, first);
    assert_eq!(
        books.price("tokens", october(), 6, 1).await,
        Err(SetPriceError::PriceConflict(PriceConflict {
            meter: decode(json!("tokens")),
            starts_at: decode(json!(october())),
        }))
    );
    assert_eq!(
        books.price("minutes", october(), 1, 1).await,
        Err(SetPriceError::UnknownMeter(UnknownMeter {
            meter: decode(json!("minutes")),
        }))
    );
    assert_eq!(
        books.unprice("tokens", october() + 1).await,
        Err(RemovePriceError::PriceNotFound(PriceNotFound {
            meter: decode(json!("tokens")),
            starts_at: decode(json!(october() + 1)),
        }))
    );
    books.price("calls", october() + HOUR, 10, 1).await.unwrap();
    books.price("calls", october(), 20, 1).await.unwrap();
    assert_eq!(
        books.prices().await,
        json!([
            { "meter": "calls", "startsAt": october(), "microdollars": 20, "units": 1, "tiers": null, "listPrice": false },
            { "meter": "calls", "startsAt": october() + HOUR, "microdollars": 10, "units": 1, "tiers": null, "listPrice": false },
            { "meter": "tokens", "startsAt": october(), "microdollars": 5, "units": 1, "tiers": null, "listPrice": false },
        ])
    );
}

// budgets in micro-dollars

/// A tenant whose tokens cost 1.5 micro-dollars each, and calls 20, from October 1.
async fn priced() -> Books {
    let books = books().await;
    books.price("tokens", october(), 3, 2).await.unwrap();
    books.price("calls", october(), 20, 1).await.unwrap();
    books
}

#[tokio::test]
async fn a_microdollar_budget_counts_every_meters_lines_together_and_refuses_the_whole_request_past_its_limit()
 {
    let books = priced().await;
    books
        .budget(json!({ "id": "acme", "meters": ["tokens", "calls"], "limit": 1000 }))
        .await
        .unwrap();
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 10_000 }))
        .await
        .unwrap();

    // 3 tokens cost 4.5 micro-dollars, counted as 5, and a call 20.
    books
        .reserve("r1", json!({ "tokens": 3, "calls": 1 }), json!({}))
        .await
        .unwrap();
    assert_eq!(
        books.spend("acme").await,
        json!([{ "split": {}, "quantity": 25 }])
    );
    books
        .reserve("r2", json!({ "tokens": 600, "calls": 1 }), json!({}))
        .await
        .unwrap();
    assert_eq!(
        books.spend("acme").await,
        json!([{ "split": {}, "quantity": 945 }])
    );

    // 60 for the tokens and 20 for the call: neither alone is past the limit, but together they are.
    assert_matches(
        &books
            .reserve("r3", json!({ "tokens": 40, "calls": 1 }), json!({}))
            .await,
        &denied(json!({
            "budget": "acme",
            "split": {},
            "window": { "start": october(), "end": october() + 24 * HOUR },
            "unit": "microdollars",
            "limit": 1000,
            "spent": 945,
            "requested": 80,
            "frozen": false,
        })),
    );
    assert_eq!(
        books.spend("tokens-daily").await,
        json!([{ "split": {}, "quantity": 603 }])
    );
    assert_matches(
        &books.state("acme").await,
        &json!({ "Ok": {
            "definition": { "meters": ["calls", "tokens"], "unit": "microdollars" },
            "limitMicrodollars": 1000,
            "spend": [{ "split": {}, "quantity": 945, "microdollars": 945, "unpriced": 0 }],
        } }),
    );
}

#[tokio::test]
async fn a_microdollar_budget_counts_only_the_lines_on_its_own_meters() {
    let books = priced().await;
    books.meter("minutes", "other", "minutes").await.unwrap();
    books.price("minutes", october(), 1000, 1).await.unwrap();
    books
        .budget(json!({ "id": "acme", "meters": ["tokens", "calls"], "limit": 1000 }))
        .await
        .unwrap();

    books
        .reserve("r1", json!({ "tokens": 2, "minutes": 5 }), json!({}))
        .await
        .unwrap();
    assert_eq!(
        books.spend("acme").await,
        json!([{ "split": {}, "quantity": 3 }])
    );
}

#[tokio::test]
async fn a_microdollar_budget_moves_by_what_a_settlement_changes_the_cost_by_at_the_prices_when_reserved()
 {
    let books = priced().await;
    books
        .budget(json!({ "id": "acme", "meters": ["tokens", "calls"], "limit": 1000 }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 10, "calls": 2 }), json!({}))
        .await
        .unwrap();
    assert_eq!(
        books.spend("acme").await,
        json!([{ "split": {}, "quantity": 55 }])
    );

    // A price from after the reservation doesn't change what it cost.
    books
        .price("tokens", october() + 10 * HOUR, 100, 1)
        .await
        .unwrap();
    books.set_now(october() + 11 * HOUR);
    books
        .settle("r1", json!({ "tokens": 3, "calls": 1 }))
        .await
        .unwrap();
    assert_eq!(
        books.spend("acme").await,
        json!([{ "split": {}, "quantity": 25 }])
    );
}

#[tokio::test]
async fn a_microdollar_budget_recounts_its_spend_when_a_price_changes_for_the_time_it_was_reserved_in()
 {
    let books = priced().await;
    books
        .budget(json!({ "id": "acme", "meters": ["tokens", "calls"], "limit": 1000 }))
        .await
        .unwrap();
    books
        .budget(json!({
            "id": "per-member", "meters": ["tokens"], "limit": 1000, "splitBy": ["member"],
        }))
        .await
        .unwrap();
    books
        .reserve(
            "r1",
            json!({ "tokens": 10, "calls": 1 }),
            json!({ "member": "ada" }),
        )
        .await
        .unwrap();
    books
        .reserve("r2", json!({ "tokens": 3 }), json!({ "member": "grace" }))
        .await
        .unwrap();
    books.settle("r2", json!({ "tokens": 5 })).await.unwrap();
    // 15 + 20, and 7.5 counted as 8.
    assert_eq!(
        books.spend("acme").await,
        json!([{ "split": {}, "quantity": 43 }])
    );

    // A token costs 1 micro-dollar from before both reservations.
    books.price("tokens", october() + HOUR, 1, 1).await.unwrap();
    assert_eq!(
        books.spend("acme").await,
        json!([{ "split": {}, "quantity": 35 }])
    );
    assert_eq!(
        books.spend("per-member").await,
        json!([
            { "split": { "member": "ada" }, "quantity": 10 },
            { "split": { "member": "grace" }, "quantity": 5 },
        ])
    );
    // Removed, the first price lasts again.
    books.unprice("tokens", october() + HOUR).await.unwrap();
    assert_eq!(
        books.spend("acme").await,
        json!([{ "split": {}, "quantity": 43 }])
    );
    // And the reservations it counts from now on are at the price then.
    books
        .reserve("r3", json!({ "tokens": 1 }), json!({ "member": "ada" }))
        .await
        .unwrap();
    assert_eq!(
        books.spend("acme").await,
        json!([{ "split": {}, "quantity": 45 }])
    );
}

#[tokio::test]
async fn a_microdollar_budget_refuses_a_meter_without_a_price_now_and_skips_spend_from_before_its_first()
 {
    let books = priced().await;
    books.meter("minutes", "acme", "minutes").await.unwrap();
    let unpriced =
        json!({ "Err": { "_tag": "UnpricedMeter", "meter": "minutes", "budget": "acme" } });

    assert_matches(
        &books
            .budget(json!({ "id": "acme", "meters": ["tokens", "minutes"], "limit": 1000 }))
            .await,
        &unpriced,
    );
    assert_matches(
        &books
            .budget(json!({ "id": "acme", "meters": ["tokens", "hours"], "limit": 1000 }))
            .await,
        &json!({ "Err": { "_tag": "UnknownMeter", "meter": "hours" } }),
    );

    // Minutes reserved before their first price, in the window a new budget counts, which it
    // can't price, so it skips them (and the reconciling job logs that it did), counting the
    // tokens beside them: 10 at 3 micro-dollars for 2.
    books
        .reserve("r1", json!({ "minutes": 5, "tokens": 10 }), json!({}))
        .await
        .unwrap();
    books
        .price("minutes", october() + 10 * HOUR, 1, 1)
        .await
        .unwrap();
    books.set_now(october() + 11 * HOUR);
    assert_matches(
        &books
            .budget(json!({ "id": "acme", "meters": ["tokens", "minutes"], "limit": 1000 }))
            .await,
        &json!({ "Ok": { "spend": [{ "split": {}, "quantity": 15 }] } }),
    );

    // A reservation made, on a clock behind, before the minutes' price starts.
    books.set_now(october() + 9 * HOUR);
    assert_matches(
        &books
            .reserve("r2", json!({ "minutes": 1 }), json!({}))
            .await,
        &unpriced,
    );
}

#[tokio::test]
async fn a_new_microdollar_budget_counts_the_spend_already_in_its_window_at_the_prices_when_reserved()
 {
    let books = priced().await;
    books
        .reserve("before", json!({ "tokens": 100 }), json!({}))
        .await
        .unwrap();
    books.set_now(october() + 24 * HOUR);
    books
        .price("tokens", october() + 24 * HOUR, 2, 1)
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 10, "calls": 1 }), json!({}))
        .await
        .unwrap();
    books.set_now(october() + 25 * HOUR);
    books
        .price("tokens", october() + 25 * HOUR, 5, 1)
        .await
        .unwrap();
    books
        .reserve("r2", json!({ "tokens": 1 }), json!({}))
        .await
        .unwrap();

    books
        .budget(json!({ "id": "acme", "meters": ["tokens", "calls"], "limit": 1000 }))
        .await
        .unwrap();
    assert_eq!(
        books.spend("acme").await,
        json!([{ "split": {}, "quantity": 45 }])
    );
}

#[tokio::test]
async fn keeps_a_meters_first_price_while_a_microdollar_budget_counts_the_meter() {
    let books = priced().await;
    books.price("tokens", october() + HOUR, 1, 1).await.unwrap();
    books
        .budget(json!({ "id": "acme", "meters": ["tokens", "calls"], "limit": 1000 }))
        .await
        .unwrap();

    assert_matches(
        &books.unprice("tokens", october()).await,
        &json!({ "Err": {
            "_tag": "PriceInUse", "meter": "tokens", "startsAt": october(), "budget": "acme",
        } }),
    );
    books.unprice("tokens", october() + HOUR).await.unwrap();
    assert_matches(
        &books.prices().await,
        &json!([{ "meter": "calls" }, { "meter": "tokens", "startsAt": october() }]),
    );
    // Archived, it still counts the meter, since it can be restored.
    books
        .set_status("acme", BudgetStatus::Archived)
        .await
        .unwrap();
    assert_matches(
        &books.unprice("tokens", october()).await,
        &json!({ "Err": { "_tag": "PriceInUse", "meter": "tokens", "budget": "acme" } }),
    );
}

#[tokio::test]
async fn a_microdollar_budget_refuses_past_its_limit_exactly_whatever_the_reservation_would_cost() {
    let books = priced().await;
    books
        .price("tokens", october() + HOUR, MAX_SAFE, 1)
        .await
        .unwrap();
    books
        .budget(json!({ "id": "acme", "meters": ["tokens"], "limit": MAX_SAFE }))
        .await
        .unwrap();

    // (2^53 − 1)^2 micro-dollars, far past what Postgres's 64-bit integers hold.
    assert_matches(
        &books
            .reserve("r1", json!({ "tokens": MAX_SAFE }), json!({}))
            .await,
        &denied(json!({ "requested": MAX_SAFE, "frozen": false })),
    );
    assert_matches(
        &books.reserve("r2", json!({ "tokens": 1 }), json!({})).await,
        &granted(),
    );
}

#[tokio::test]
async fn settles_at_the_top_of_what_spend_holds_moving_each_spend_row_once_by_its_net_change() {
    let books = priced().await;
    // A unit of either costs 2^53 − 1 micro-dollars, so 1,024 of them come within 1,024 of 2^63.
    books
        .price("tokens", october() + HOUR, MAX_SAFE, 1)
        .await
        .unwrap();
    books
        .price("calls", october() + HOUR, MAX_SAFE, 1)
        .await
        .unwrap();
    books
        .budget(json!({ "id": "acme", "meters": ["tokens", "calls"], "limit": MAX_SAFE }))
        .await
        .unwrap();
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": MAX_SAFE }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 0, "calls": 0 }), json!({}))
        .await
        .unwrap();
    books
        .reserve("r2", json!({ "tokens": 1, "calls": 0 }), json!({}))
        .await
        .unwrap();
    books
        .settle("r1", json!({ "tokens": 1023, "calls": 0 }))
        .await
        .unwrap();

    // A unit moved from one meter to the other: one past 2^63 if the rise came first.
    books
        .settle("r2", json!({ "tokens": 0, "calls": 1 }))
        .await
        .unwrap();
    assert_eq!(
        books.spend("acme").await,
        json!([{ "split": {}, "quantity": MAX_SAFE }])
    );
    assert_eq!(
        books.spend("tokens-daily").await,
        json!([{ "split": {}, "quantity": 1023 }])
    );
}

/// A settlement writes no spend row it leaves where it was: not with actual quantities that equal
/// the estimates, which leave every charge as it was too, nor with ones that move a budget's
/// charges by changes that cancel. A spend row is the row a busy organization's calls queue on,
/// so a settlement that only rewrote it would lock it, and write it to the WAL, for nothing.
#[tokio::test]
async fn settles_without_writing_a_spend_row_or_a_charge_it_leaves_where_it_was() {
    let books = priced().await;
    books
        .budget(json!({ "id": "acme", "meters": ["tokens", "calls"], "limit": 1_000_000 }))
        .await
        .unwrap();
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 1_000_000 }))
        .await
        .unwrap();
    books
        .reserve("same", json!({ "tokens": 10 }), json!({}))
        .await
        .unwrap();
    // 30 micro-dollars of tokens and 60 of calls.
    books
        .reserve("traded", json!({ "tokens": 20, "calls": 3 }), json!({}))
        .await
        .unwrap();
    // Each row's version: a row rewritten, even to the same values, is a new version.
    let versions = async |table: &'static str| -> Vec<(String, String)> {
        let key = if table == "spend" {
            "budget_id"
        } else {
            "reservation_id || ' ' || meter_id || ' ' || budget_id"
        };
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {key}, xmin::text FROM {table} WHERE tenant_id = $1 ORDER BY 1"
        )))
        .bind(books.org.id.as_str())
        .fetch_all(&books.org.database.pool)
        .await
        .unwrap()
    };
    let (spend, charges) = (versions("spend").await, versions("charges").await);

    books.settle("same", json!({ "tokens": 10 })).await.unwrap();

    assert_eq!(versions("spend").await, spend);
    assert_eq!(versions("charges").await, charges);
    assert!(matches!(
        books.settle("same", json!({ "tokens": 11 })).await,
        Err(SettleError::AlreadySettled(_))
    ));

    // 90 micro-dollars of tokens and none of calls: `acme` moves by nothing, `tokens-daily` by 40.
    books
        .settle("traded", json!({ "tokens": 60, "calls": 0 }))
        .await
        .unwrap();

    let (spend_after, charges_after) = (versions("spend").await, versions("charges").await);
    assert_eq!(spend_after[0], spend[0], "acme's spend row was rewritten");
    assert_ne!(spend_after[1], spend[1], "tokens-daily's spend row moved");
    let moved = charges_after
        .iter()
        .filter(|row| !charges.contains(row))
        .map(|(key, _)| key.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        moved,
        [
            "traded calls acme",
            "traded tokens acme",
            "traded tokens tokens-daily"
        ]
    );
    assert_eq!(
        books.spend("acme").await,
        json!([{ "split": {}, "quantity": 15 + 90 }])
    );
    assert_eq!(
        books.spend("tokens-daily").await,
        json!([{ "split": {}, "quantity": 10 + 60 }])
    );
}

#[tokio::test]
async fn settles_a_meter_only_budgets_in_units_count_whatever_its_cost_would_be() {
    let books = priced().await;
    books
        .price("tokens", october() + HOUR, MAX_SAFE, 1)
        .await
        .unwrap();
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 10_000 }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 0 }), json!({}))
        .await
        .unwrap();

    // 1,025 units would cost more than 2^63 micro-dollars, but nothing counts them in dollars.
    books.settle("r1", json!({ "tokens": 1025 })).await.unwrap();
    assert_eq!(
        books.spend("tokens-daily").await,
        json!([{ "split": {}, "quantity": 1025 }])
    );
}

#[tokio::test]
async fn a_microdollar_budget_keeps_its_meters_as_a_set_and_goes_with_any_of_them_when_it_is_removed()
 {
    let books = priced().await;
    books.meter("minutes", "acme", "minutes").await.unwrap();
    books.price("minutes", october(), 1, 1).await.unwrap();
    let defined = books
        .budget(json!({ "id": "acme", "meters": ["tokens", "minutes"], "limit": 1000 }))
        .await;

    assert_matches(
        &defined,
        &json!({ "Ok": { "definition": { "meters": ["minutes", "tokens"] } } }),
    );
    assert_eq!(
        books
            .budget(json!({ "id": "acme", "meters": ["minutes", "tokens"], "limit": 1000 }))
            .await,
        defined
    );
    assert_matches(
        &books
            .budget(json!({ "id": "acme", "meters": ["minutes"], "limit": 1000 }))
            .await,
        &json!({ "Err": { "_tag": "BudgetConflict", "id": "acme" } }),
    );
    books
        .budget(json!({ "id": "calls-daily", "meter": "calls", "limit": 10 }))
        .await
        .unwrap();

    books.remove_meter("minutes").await.unwrap();
    assert_eq!(books.budgets().await, ["calls-daily"]);
    // Its id is free again, for any definition.
    books
        .budget(json!({ "id": "acme", "meters": ["tokens"], "limit": 1 }))
        .await
        .unwrap();
}

// list prices

/// [`books`], with `acme.tokens` among the deployment's default meters, listed at `prices`, and
/// defined in the organization as `acme` counting `vendor_meter`.
async fn listed(prices: &[(i64, u64, u64)], vendor_meter: &str) -> Books {
    let books = books().await;
    list_prices(&books.org.database.pool, prices, books.org.clock.get())
        .await
        .unwrap();
    books
        .meter("acme.tokens", "acme", vendor_meter)
        .await
        .unwrap();
    books
}

#[tokio::test]
async fn a_default_meter_is_priced_at_its_list_prices_until_the_organizations_own_first_starts() {
    let books = listed(&[(october(), 2, 1), (october() + 2 * HOUR, 3, 1)], "tokens").await;
    let list = |starts_at: i64, microdollars: u64| {
        json!({ "meter": "acme.tokens", "startsAt": starts_at, "microdollars": microdollars,
                "units": 1, "tiers": null, "listPrice": true })
    };
    assert_eq!(
        books.prices().await,
        json!([list(october(), 2), list(october() + 2 * HOUR, 3)])
    );

    // Its own price takes over from when it starts: the list price before it still prices the
    // time before, and the one after is ignored.
    books
        .price("acme.tokens", october() + HOUR, 5, 1)
        .await
        .unwrap();
    assert_eq!(
        books.prices().await,
        json!([
            list(october(), 2),
            { "meter": "acme.tokens", "startsAt": october() + HOUR, "microdollars": 5,
              "units": 1, "tiers": null, "listPrice": false },
        ])
    );
    // A list price isn't the organization's to remove.
    assert!(matches!(
        books.unprice("acme.tokens", october()).await,
        Err(RemovePriceError::PriceNotFound(_))
    ));

    // Removing its own price brings the list prices back.
    books
        .unprice("acme.tokens", october() + HOUR)
        .await
        .unwrap();
    assert_eq!(
        books.prices().await,
        json!([list(october(), 2), list(october() + 2 * HOUR, 3)])
    );
}

#[tokio::test]
async fn a_meter_defined_otherwise_than_the_defaults_has_no_list_prices() {
    let books = listed(&[(october(), 2, 1)], "other-tokens").await;

    assert_eq!(books.prices().await, json!([]));
}

#[tokio::test]
async fn a_budget_in_microdollars_counts_spend_at_list_prices_holding_none_of_the_organizations() {
    // 3 tokens cost 4.5 micro-dollars, counted as 5.
    let books = listed(&[(october(), 3, 2)], "tokens").await;
    books
        .budget(json!({ "id": "acme", "meters": ["acme.tokens"], "limit": 1000 }))
        .await
        .unwrap();

    books
        .reserve("r1", json!({ "acme.tokens": 3 }), json!({}))
        .await
        .unwrap();

    assert_eq!(
        books.spend("acme").await,
        json!([{ "split": {}, "quantity": 5 }])
    );
    // It holds the meter's list prices, which are never removed, rather than a price of the
    // organization's own.
    let held: Option<i64> = sqlx::query_scalar(
        "SELECT price_from FROM budget_meters WHERE tenant_id = $1 AND budget_id = 'acme'",
    )
    .bind(books.org.id.as_str())
    .fetch_one(&books.org.database.pool)
    .await
    .unwrap();
    assert_eq!(held, None);
}

// meters

#[tokio::test]
async fn returns_the_existing_meter_for_the_same_definition_and_refuses_a_different_one() {
    let books = books().await;

    assert_matches(
        &books.meter("tokens", "acme", "tokens").await,
        &json!({ "Ok": { "id": "tokens" } }),
    );
    assert_eq!(
        books.meter("tokens", "acme", "input_tokens").await,
        Err(DefineMeterError::MeterConflict(MeterConflict {
            id: decode(json!("tokens")),
        }))
    );
}

#[tokio::test]
async fn removes_a_meter_with_its_budgets_and_prices_and_frees_its_id_and_theirs() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap();
    books
        .budget(json!({ "id": "tokens-hourly", "meter": "tokens", "limit": 100 }))
        .await
        .unwrap();
    books
        .budget(json!({ "id": "calls-daily", "meter": "calls", "limit": 10 }))
        .await
        .unwrap();
    books.price("tokens", october(), 5, 1).await.unwrap();
    books.price("calls", october(), 7, 1).await.unwrap();

    assert_eq!(books.remove_meter("tokens").await, Ok(()));

    assert_matches(&books.meters().await, &json!([{ "id": "calls" }]));
    assert_eq!(books.budgets().await, ["calls-daily"]);
    assert_matches(&books.prices().await, &json!([{ "meter": "calls" }]));
    // Free to define again, differently, and the old budgets don't limit the new meter.
    assert_matches(
        &books.meter("tokens", "other", "input_tokens").await,
        &json!({ "Ok": {} }),
    );
    assert_matches(
        &books
            .reserve("r1", json!({ "tokens": 5000 }), json!({}))
            .await,
        &granted(),
    );
    assert_matches(
        &books
            .budget(json!({ "id": "tokens-hourly", "meter": "tokens", "limit": 1 }))
            .await,
        &json!({ "Ok": {} }),
    );
    assert_eq!(
        books.spend("tokens-hourly").await,
        json!([{ "split": {}, "quantity": 5000 }])
    );
}

#[tokio::test]
async fn refuses_to_remove_a_meter_any_reservation_has_charged_settled_or_not() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap();
    books.price("tokens", october(), 5, 1).await.unwrap();
    books
        .reserve("r1", json!({ "tokens": 100 }), json!({}))
        .await
        .unwrap();
    // No budget counts calls, so only the reservation line records the spend.
    books
        .reserve("r2", json!({ "calls": 1 }), json!({}))
        .await
        .unwrap();
    books.settle("r2", json!({ "calls": 0 })).await.unwrap();

    assert_eq!(
        books.remove_meter("tokens").await,
        Err(RemoveMeterError::MeterHasSpend(MeterHasSpend {
            id: decode(json!("tokens")),
        }))
    );
    assert_eq!(
        books.remove_meter("calls").await,
        Err(RemoveMeterError::MeterHasSpend(MeterHasSpend {
            id: decode(json!("calls")),
        }))
    );
    assert_eq!(
        books.remove_meter("minutes").await,
        Err(RemoveMeterError::MeterNotFound(MeterNotFound {
            id: decode(json!("minutes")),
        }))
    );

    assert_eq!(books.budgets().await, ["tokens-daily"]);
    assert_matches(&books.prices().await, &json!([{ "meter": "tokens" }]));
}

// spend

/// Where the first three periods of 12 hours each, from October 1, start and end.
fn halves() -> [i64; 4] {
    let october = october();
    [
        october,
        october + 12 * HOUR,
        october + 24 * HOUR,
        october + 36 * HOUR,
    ]
}

/// The first of `halves`, as a report's boundaries.
fn first_half() -> Value {
    json!(&halves()[..2])
}

/// Each row's group, then its meter, then its quantity.
fn groups_meters_quantities(report: &SpendReport) -> Value {
    report
        .rows
        .iter()
        .map(|row| {
            let mut entry = json_of(&row.group);
            if let Value::Array(entry) = &mut entry {
                entry.push(json!(row.meter));
                entry.push(json!(row.quantity));
            }
            entry
        })
        .collect()
}

/// Each row's group and quantity.
fn groups_quantities(report: &SpendReport) -> Value {
    report
        .rows
        .iter()
        .map(|row| json!([row.group, row.quantity]))
        .collect()
}

#[tokio::test]
async fn adds_up_each_periods_spend_by_meter_settled_or_estimated_where_it_was_reserved() {
    let books = books().await;
    books.set_now(october() + HOUR);
    books
        .reserve("a", json!({ "tokens": 100, "calls": 1 }), json!({}))
        .await
        .unwrap();
    books.set_now(october() + 2 * HOUR);
    books
        .reserve("b", json!({ "tokens": 50 }), json!({}))
        .await
        .unwrap();
    books.set_now(october() + 13 * HOUR);
    books
        .reserve("c", json!({ "tokens": 7 }), json!({}))
        .await
        .unwrap();
    // Settled in the third period, it still counts in the first, at its actual quantity.
    books.set_now(october() + 30 * HOUR);
    books
        .settle("a", json!({ "tokens": 40, "calls": 1 }))
        .await
        .unwrap();

    assert_eq!(
        json_of(&books.report(json!({ "boundaries": halves() })).await),
        json!({
            "keptSince": null,
            "rows": [
                { "group": [], "period": 0, "meter": "calls", "quantity": 1, "microdollars": 0, "unpriced": 1 },
                { "group": [], "period": 0, "meter": "tokens", "quantity": 90, "microdollars": 0, "unpriced": 90 },
                { "group": [], "period": 1, "meter": "tokens", "quantity": 7, "microdollars": 0, "unpriced": 7 },
            ],
            "labelKeys": [],
        })
    );
    // Nothing from before the first boundary or after the last.
    assert_matches(
        &books
            .report(json!({ "boundaries": [october() + 3 * HOUR, october() + 12 * HOUR] }))
            .await,
        &json!({ "rows": [] }),
    );
}

#[tokio::test]
async fn prices_each_reservation_at_its_meters_price_then_once_for_each_prices_part() {
    let books = books().await;
    // No price until 2:00, then 1 micro-dollar a token, then 3 for 2 from 6:00.
    books
        .price("tokens", october() + 2 * HOUR, 1, 1)
        .await
        .unwrap();
    books
        .price("tokens", october() + 6 * HOUR, 3, 2)
        .await
        .unwrap();
    books.set_now(october() + HOUR);
    books
        .reserve("before", json!({ "tokens": 10 }), json!({}))
        .await
        .unwrap();
    books.set_now(october() + 3 * HOUR);
    books
        .reserve("first", json!({ "tokens": 5 }), json!({}))
        .await
        .unwrap();
    books.set_now(october() + 7 * HOUR);
    books
        .reserve("second-a", json!({ "tokens": 1 }), json!({}))
        .await
        .unwrap();
    books
        .reserve("second-b", json!({ "tokens": 2 }), json!({}))
        .await
        .unwrap();

    // 5 at the first price, and 3 at the second, 4.5 rounded half up.
    assert_matches(
        &books
            .report(json!({ "boundaries": [october(), october() + 12 * HOUR] }))
            .await,
        &json!({ "rows": [
            { "period": 0, "meter": "tokens", "quantity": 18, "microdollars": 10, "unpriced": 10 },
        ] }),
    );
}

#[tokio::test]
async fn counts_only_the_reservations_and_label_keys_inside_the_range_whatever_the_filter() {
    let books = books().await;
    books.meter("maps", "google", "maps").await.unwrap();
    for (hour, id, quantities, labels) in [
        (
            1,
            "older",
            json!({ "tokens": 100, "maps": 9 }),
            json!({ "old": "x" }),
        ),
        (
            4,
            "a",
            json!({ "tokens": 10, "calls": 1 }),
            json!({ "member": "ada" }),
        ),
        (
            10,
            "b",
            json!({ "tokens": 20, "maps": 2 }),
            json!({ "member": "grace", "team": "t" }),
        ),
        (
            15,
            "newer",
            json!({ "tokens": 1000, "maps": 5 }),
            json!({ "late": "y" }),
        ),
    ] {
        books.set_now(october() + hour * HOUR);
        books.reserve(id, quantities, labels).await.unwrap();
    }
    let boundaries = json!([
        october() + 3 * HOUR,
        october() + 9 * HOUR,
        october() + 15 * HOUR
    ]);
    let report = async |query: Value| {
        let mut query = query;
        query["boundaries"] = boundaries.clone();
        let report = books.report(query).await;
        let rows = report
            .rows
            .iter()
            .map(|row| json!([row.period, row.group, row.meter, row.quantity]))
            .collect::<Vec<_>>();
        json!({ "rows": rows, "labelKeys": report.label_keys })
    };

    assert_eq!(
        report(json!({ "groupBy": [{ "_tag": "Label", "key": "member" }] })).await,
        json!({
            "rows": [
                [0, ["ada"], "calls", 1],
                [0, ["ada"], "tokens", 10],
                [1, ["grace"], "maps", 2],
                [1, ["grace"], "tokens", 20],
            ],
            "labelKeys": ["member", "team"],
        })
    );
    assert_eq!(
        report(json!({ "groupBy": [{ "_tag": "Vendor" }], "filter": { "meters": ["maps"] } }))
            .await,
        json!({ "rows": [[1, ["google"], "maps", 2]], "labelKeys": ["member", "team"] })
    );
    assert_eq!(
        report(json!({ "filter": { "vendors": ["google"] } })).await,
        json!({ "rows": [[1, [], "maps", 2]], "labelKeys": ["member", "team"] })
    );
    assert_eq!(
        report(json!({ "filter": { "vendors": ["acme"], "labels": { "member": ["ada"] } } })).await,
        json!({
            "rows": [[0, [], "calls", 1], [0, [], "tokens", 10]],
            "labelKeys": ["member"],
        })
    );
}

#[tokio::test]
async fn puts_each_reservation_in_its_part_of_ninety_periods_with_a_price_change_inside_one() {
    let books = books().await;
    // A micro-dollar a token, then three from noon on the 46th day.
    books.price("tokens", october(), 1, 1).await.unwrap();
    books
        .price("tokens", october() + 45 * DAY + 12 * HOUR, 3, 1)
        .await
        .unwrap();
    for (at, id, tokens) in [
        (october() - HOUR, "before", 9),
        (october() + HOUR, "first-day", 1),
        (october() + 44 * DAY + 23 * HOUR, "day-45", 10),
        (october() + 45 * DAY + 6 * HOUR, "day-46-morning", 100),
        (october() + 45 * DAY + 18 * HOUR, "day-46-evening", 1000),
        (october() + 90 * DAY - 1, "last-moment", 7),
        (october() + 90 * DAY, "after", 5000),
    ] {
        books.set_now(at);
        books
            .reserve(id, json!({ "tokens": tokens }), json!({}))
            .await
            .unwrap();
    }
    let boundaries = (0..=90)
        .map(|day| october() + day * DAY)
        .collect::<Vec<_>>();

    let report = books.report(json!({ "boundaries": boundaries })).await;

    assert_eq!(
        json_of(&report),
        json!({
            "keptSince": null,
            "rows": [
                { "group": [], "period": 0, "meter": "tokens", "quantity": 1, "microdollars": 1, "unpriced": 0 },
                { "group": [], "period": 44, "meter": "tokens", "quantity": 10, "microdollars": 10, "unpriced": 0 },
                { "group": [], "period": 45, "meter": "tokens", "quantity": 1100, "microdollars": 3100, "unpriced": 0 },
                { "group": [], "period": 89, "meter": "tokens", "quantity": 7, "microdollars": 21, "unpriced": 0 },
            ],
            "labelKeys": [],
        })
    );
}

#[tokio::test]
async fn groups_by_app_vendor_meter_or_a_label_with_null_where_a_reservation_has_none() {
    let books = books().await;
    books.app("summarizer").await;
    books.meter("maps", "google", "maps").await.unwrap();
    let summarizer = books.key_of("summarizer").await;
    books
        .reserve_as(
            &summarizer,
            "s1",
            json!({ "tokens": 10, "maps": 1 }),
            json!({ "member": "ada" }),
        )
        .await
        .unwrap();
    books
        .reserve_as(
            &summarizer,
            "s2",
            json!({ "tokens": 20 }),
            json!({ "member": "grace" }),
        )
        .await
        .unwrap();
    books
        .reserve("o1", json!({ "tokens": 5 }), json!({ "job": "nightly" }))
        .await
        .unwrap();
    let groups = async |group_by: Value| {
        groups_meters_quantities(
            &books
                .report(json!({ "boundaries": first_half(), "groupBy": group_by }))
                .await,
        )
    };

    assert_eq!(
        groups(json!([{ "_tag": "App" }])).await,
        json!([
            [null, "tokens", 5],
            ["summarizer", "maps", 1],
            ["summarizer", "tokens", 30],
        ])
    );
    assert_eq!(
        groups(json!([{ "_tag": "Vendor" }])).await,
        json!([["acme", "tokens", 35], ["google", "maps", 1]])
    );
    assert_eq!(
        groups(json!([{ "_tag": "Meter" }])).await,
        json!([["maps", "maps", 1], ["tokens", "tokens", 35]])
    );
    assert_eq!(
        groups(json!([{ "_tag": "Label", "key": "member" }])).await,
        json!([
            [null, "tokens", 5],
            ["ada", "maps", 1],
            ["ada", "tokens", 10],
            ["grace", "tokens", 20],
        ])
    );
}

#[tokio::test]
async fn groups_and_filters_by_environment() {
    let books = books().await;
    books.app("nudge").await;
    let nudge_staging = books.key_in("staging", Some("nudge")).await;
    let development = books.key_in("development", None).await;
    books
        .reserve_as(&nudge_staging, "s1", json!({ "tokens": 10 }), json!({}))
        .await
        .unwrap();
    books
        .reserve_as(&development, "d1", json!({ "tokens": 3 }), json!({}))
        .await
        .unwrap();
    books
        .reserve("p1", json!({ "tokens": 5 }), json!({}))
        .await
        .unwrap();
    let rows = async |query: Value| {
        let mut query = query;
        query["boundaries"] = first_half();
        groups_quantities(&books.report(query).await)
    };

    assert_eq!(
        rows(json!({ "groupBy": [{ "_tag": "Environment" }] })).await,
        json!([[["development"], 3], [["production"], 5], [["staging"], 10]])
    );
    assert_eq!(
        rows(json!({ "groupBy": [{ "_tag": "Environment" }, { "_tag": "App" }] })).await,
        json!([
            [["development", null], 3],
            [["production", null], 5],
            [["staging", "nudge"], 10],
        ])
    );
    assert_eq!(
        rows(json!({ "filter": { "environments": ["staging", "production"] } })).await,
        json!([[[], 15]])
    );
    // One the tenant has never spent in matches nothing.
    assert_eq!(
        rows(json!({ "filter": { "environments": ["preview"] } })).await,
        json!([])
    );
}

#[tokio::test]
async fn groups_by_two_facets_at_once_by_each_combination_of_their_values() {
    let books = books().await;
    books.app("summarizer").await;
    books.app("support").await;
    let summarizer = books.key_of("summarizer").await;
    let support = books.key_of("support").await;
    books
        .reserve_as(
            &summarizer,
            "s1",
            json!({ "tokens": 10 }),
            json!({ "member": "ada" }),
        )
        .await
        .unwrap();
    books
        .reserve_as(
            &summarizer,
            "s2",
            json!({ "tokens": 20 }),
            json!({ "member": "grace" }),
        )
        .await
        .unwrap();
    books
        .reserve_as(
            &support,
            "t1",
            json!({ "tokens": 3 }),
            json!({ "member": "ada" }),
        )
        .await
        .unwrap();
    books
        .reserve("o1", json!({ "tokens": 5 }), json!({}))
        .await
        .unwrap();
    let groups = async |group_by: Value| {
        groups_quantities(
            &books
                .report(json!({ "boundaries": first_half(), "groupBy": group_by }))
                .await,
        )
    };

    assert_eq!(
        groups(json!([{ "_tag": "App" }, { "_tag": "Label", "key": "member" }])).await,
        json!([
            [[null, null], 5],
            [["summarizer", "ada"], 10],
            [["summarizer", "grace"], 20],
            [["support", "ada"], 3],
        ])
    );
    // In the order asked for.
    assert_eq!(
        groups(json!([{ "_tag": "Label", "key": "member" }, { "_tag": "App" }])).await,
        json!([
            [[null, null], 5],
            [["ada", "summarizer"], 10],
            [["ada", "support"], 3],
            [["grace", "summarizer"], 20],
        ])
    );
}

#[tokio::test]
async fn groups_by_every_facet_at_once_with_a_row_only_for_each_combination_that_spent() {
    let books = books().await;
    books.app("summarizer").await;
    books.meter("maps", "google", "maps").await.unwrap();
    let summarizer = books.key_of("summarizer").await;
    books
        .reserve_as(
            &summarizer,
            "s1",
            json!({ "tokens": 10, "maps": 1 }),
            json!({ "member": "ada", "job": "digest" }),
        )
        .await
        .unwrap();
    books
        .reserve_as(
            &summarizer,
            "s2",
            json!({ "tokens": 20 }),
            json!({ "member": "grace", "job": "digest" }),
        )
        .await
        .unwrap();
    books
        .reserve_as(
            &summarizer,
            "s3",
            json!({ "tokens": 4 }),
            json!({ "member": "ada" }),
        )
        .await
        .unwrap();

    let report = books
        .report(json!({
            "boundaries": first_half(),
            "groupBy": [
                { "_tag": "App" },
                { "_tag": "Label", "key": "member" },
                { "_tag": "Label", "key": "job" },
                { "_tag": "Vendor" },
                { "_tag": "Meter" },
            ],
        }))
        .await;

    assert_eq!(
        groups_quantities(&report),
        json!([
            [["summarizer", "ada", null, "acme", "tokens"], 4],
            [["summarizer", "ada", "digest", "acme", "tokens"], 10],
            [["summarizer", "ada", "digest", "google", "maps"], 1],
            [["summarizer", "grace", "digest", "acme", "tokens"], 20],
        ])
    );
}

#[tokio::test]
async fn counts_only_what_every_facet_of_its_filter_allows_and_lists_those_reservations_labels() {
    let books = books().await;
    books.app("summarizer").await;
    books.app("support").await;
    books.meter("maps", "google", "maps").await.unwrap();
    let summarizer = books.key_of("summarizer").await;
    let support = books.key_of("support").await;
    books
        .reserve_as(
            &summarizer,
            "s1",
            json!({ "tokens": 10, "maps": 1 }),
            json!({ "member": "ada", "job": "digest" }),
        )
        .await
        .unwrap();
    books
        .reserve_as(
            &support,
            "t1",
            json!({ "tokens": 20 }),
            json!({ "member": "grace" }),
        )
        .await
        .unwrap();
    books
        .reserve(
            "o1",
            json!({ "tokens": 5 }),
            json!({ "member": "ada", "kind": "bulk" }),
        )
        .await
        .unwrap();
    let total = async |filter: Value| {
        let report = books
            .report(json!({ "boundaries": first_half(), "filter": filter }))
            .await;
        let quantity: u64 = report.rows.iter().map(|row| row.quantity).sum();
        json!({ "quantity": quantity, "labelKeys": report.label_keys })
    };

    assert_eq!(
        total(json!({})).await,
        json!({ "quantity": 36, "labelKeys": ["job", "kind", "member"] })
    );
    assert_eq!(
        total(json!({ "apps": ["summarizer"] })).await,
        json!({ "quantity": 11, "labelKeys": ["job", "member"] })
    );
    // Null is keys without an app.
    assert_eq!(
        total(json!({ "apps": [null] })).await,
        json!({ "quantity": 5, "labelKeys": ["kind", "member"] })
    );
    assert_matches(
        &total(json!({ "apps": ["support", null] })).await,
        &json!({ "quantity": 25 }),
    );
    assert_matches(
        &total(json!({ "vendors": ["google"] })).await,
        &json!({ "quantity": 1 }),
    );
    assert_matches(
        &total(json!({ "meters": ["tokens"] })).await,
        &json!({ "quantity": 35 }),
    );
    assert_matches(
        &total(json!({ "labels": { "member": ["ada"] } })).await,
        &json!({ "quantity": 16 }),
    );
    assert_matches(
        &total(json!({ "labels": { "member": ["ada", "grace"], "job": ["digest"] } })).await,
        &json!({ "quantity": 11 }),
    );
    assert_eq!(
        total(json!({ "apps": [null], "meters": ["tokens"], "labels": { "member": ["ada"] } }))
            .await,
        json!({ "quantity": 5, "labelKeys": ["kind", "member"] })
    );
    // An app or meter the tenant hasn't defined matches nothing.
    assert_eq!(
        total(json!({ "apps": ["nobody"] })).await,
        json!({ "quantity": 0, "labelKeys": [] })
    );
}

// a budget's status

impl Books {
    /// The tags of the tenant's changes, newest first.
    async fn change_tags(&self) -> Vec<String> {
        let page = allowed(self.org.tenant().history(&admin(), None).await);
        json_of(&page.entries)
            .as_array()
            .expect("an array of entries")
            .iter()
            .map(|entry| entry["change"]["_tag"].as_str().unwrap_or("").to_owned())
            .collect()
    }
}

#[tokio::test]
async fn refuses_every_reservation_a_frozen_budget_counts_whatever_its_spend_until_it_is_active() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 1000 }))
        .await
        .unwrap();
    books
        .budget(json!({ "id": "calls-daily", "meter": "calls", "limit": 10 }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 100 }), json!({}))
        .await
        .unwrap();

    assert_matches(
        &books.set_status("tokens-daily", BudgetStatus::Frozen).await,
        &json!({ "Ok": { "status": "frozen" } }),
    );
    assert_eq!(
        books
            .reserve("r2", json!({ "tokens": 1, "calls": 1 }), json!({}))
            .await,
        Err(ReserveError::Denied(Denied {
            budget: decode(json!("tokens-daily")),
            budget_name: decode(json!("tokens-daily")),
            split: Split::empty(),
            window: Window {
                start: october(),
                end: october() + 24 * HOUR,
            },
            unit: BudgetUnit::Units,
            limit: 1000,
            spent: 100,
            requested: 1,
            frozen: true,
            meter: Some(decode(json!("tokens"))),
            scheduled: true,
        }))
    );
    // Charging nothing, to it or to any other budget the request touches.
    assert_eq!(
        books.spend("tokens-daily").await,
        json!([{ "split": {}, "quantity": 100 }])
    );
    assert_eq!(books.spend("calls-daily").await, json!([]));
    // A reservation it doesn't count still goes through.
    assert_matches(
        &books.reserve("r3", json!({ "calls": 1 }), json!({})).await,
        &granted(),
    );

    books
        .set_status("tokens-daily", BudgetStatus::Active)
        .await
        .unwrap();
    assert_eq!(books.status("tokens-daily").await, BudgetStatus::Active);
    assert_matches(
        &books
            .reserve("r2", json!({ "tokens": 1, "calls": 1 }), json!({}))
            .await,
        &granted(),
    );
    assert_eq!(
        books.spend("tokens-daily").await,
        json!([{ "split": {}, "quantity": 101 }])
    );
}

#[tokio::test]
async fn counts_nothing_and_refuses_nothing_while_archived_and_counts_again_once_restored() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 100 }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 60 }), json!({}))
        .await
        .unwrap();

    books
        .set_status("tokens-daily", BudgetStatus::Archived)
        .await
        .unwrap();
    // Past its limit, which it no longer holds anything to.
    assert_matches(
        &books
            .reserve("r2", json!({ "tokens": 80 }), json!({}))
            .await,
        &granted(),
    );
    assert_eq!(
        books.spend("tokens-daily").await,
        json!([{ "split": {}, "quantity": 60 }])
    );
    // Still listed, for its record, and archived.
    assert_eq!(books.budgets().await, ["tokens-daily"]);
    assert_eq!(books.status("tokens-daily").await, BudgetStatus::Archived);

    // Restored, it counts from its next reservation; what it missed stays uncounted.
    books
        .set_status("tokens-daily", BudgetStatus::Active)
        .await
        .unwrap();
    assert_matches(
        &books
            .reserve("r3", json!({ "tokens": 30 }), json!({}))
            .await,
        &granted(),
    );
    assert_matches(
        &books
            .reserve("r4", json!({ "tokens": 11 }), json!({}))
            .await,
        &denied(json!({ "frozen": false })),
    );
    assert_eq!(
        books.spend("tokens-daily").await,
        json!([{ "split": {}, "quantity": 90 }])
    );
}

#[tokio::test]
async fn leaves_a_budget_as_it_is_and_records_nothing_when_set_to_the_status_it_has() {
    let books = books().await;
    books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 100 }))
        .await
        .unwrap();
    let before = books.change_tags().await;

    assert_matches(
        &books.set_status("tokens-daily", BudgetStatus::Active).await,
        &json!({ "Ok": { "status": "active" } }),
    );
    assert_eq!(books.change_tags().await, before);
    assert_eq!(
        books.set_status("missing", BudgetStatus::Frozen).await,
        Err(SetBudgetStatusError::BudgetNotFound(BudgetNotFound {
            id: decode(json!("missing")),
        }))
    );

    // Each change is recorded once, and setting it again records nothing more.
    for status in [
        BudgetStatus::Frozen,
        BudgetStatus::Frozen,
        BudgetStatus::Archived,
        BudgetStatus::Active,
    ] {
        books.set_status("tokens-daily", status).await.unwrap();
    }
    let page = allowed(books.org.tenant().history(&admin(), None).await);
    assert_matches(
        &page.entries.iter().take(3).collect::<Vec<_>>(),
        &json!([
            { "change": { "_tag": "BudgetStatusChanged", "budget": "tokens-daily",
                          "before": "archived", "after": "active" } },
            { "change": { "_tag": "BudgetStatusChanged", "budget": "tokens-daily",
                          "before": "frozen", "after": "archived" } },
            { "change": { "_tag": "BudgetStatusChanged", "budget": "tokens-daily",
                          "before": "active", "after": "frozen" } },
        ]),
    );
    assert_eq!(page.entries.len(), before.len() + 3);
}

#[tokio::test]
async fn keeps_a_budgets_definition_limit_and_spend_whatever_its_status() {
    let books = books().await;
    let defined = books
        .budget(json!({ "id": "tokens-daily", "meter": "tokens", "limit": 100 }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 60 }), json!({}))
        .await
        .unwrap();

    for status in [BudgetStatus::Frozen, BudgetStatus::Archived] {
        let state = books.set_status("tokens-daily", status).await.unwrap();
        assert_eq!(state.definition, defined.definition);
        assert_eq!(state.status, status);
        assert_matches(
            &state,
            &json!({ "spend": [{ "split": {}, "quantity": 60 }] }),
        );
    }
    // Its limit still changes, archived, and holds once it is restored.
    books.set_limit("tokens-daily", 70).await.unwrap();
    books
        .set_status("tokens-daily", BudgetStatus::Active)
        .await
        .unwrap();
    assert_matches(
        &books
            .reserve("r2", json!({ "tokens": 11 }), json!({}))
            .await,
        &denied(json!({ "limit": 70, "spent": 60, "frozen": false })),
    );
    // And defining it again, as it stands, finds it with its status.
    let mut again = json_of(&defined.definition);
    again["limit"] = json!(70);
    let again = decode(again);
    books
        .set_status("tokens-daily", BudgetStatus::Frozen)
        .await
        .unwrap();
    assert_matches(
        &allowed(
            books
                .org
                .tenant()
                .define_budget(&books.manager, &again)
                .await,
        ),
        &json!({ "Ok": { "status": "frozen" } }),
    );
}

#[tokio::test]
async fn names_the_first_budget_by_id_that_refuses_full_or_frozen() {
    let books = books().await;
    for id in ["a-daily", "b-daily"] {
        books
            .budget(json!({ "id": id, "meter": "tokens", "limit": 100 }))
            .await
            .unwrap();
    }
    books
        .set_status("b-daily", BudgetStatus::Frozen)
        .await
        .unwrap();
    assert_matches(
        &books
            .reserve("r1", json!({ "tokens": 10 }), json!({}))
            .await,
        &denied(json!({ "budget": "b-daily", "frozen": true, "spent": 0 })),
    );
    // Past a-daily's limit, which refuses first, as full.
    assert_matches(
        &books
            .reserve("r2", json!({ "tokens": 101 }), json!({}))
            .await,
        &denied(json!({ "budget": "a-daily", "frozen": false })),
    );
    // Archived, a-daily is passed over, and b-daily refuses as frozen.
    books
        .set_status("a-daily", BudgetStatus::Archived)
        .await
        .unwrap();
    assert_matches(
        &books
            .reserve("r3", json!({ "tokens": 101 }), json!({}))
            .await,
        &denied(json!({ "budget": "b-daily", "frozen": true, "requested": 101 })),
    );
}

#[tokio::test]
async fn freezes_every_split_of_a_budget_and_skips_reservations_without_its_split_label() {
    let books = books().await;
    books
        .budget(
            json!({ "id": "per-member", "meter": "tokens", "limit": 500, "splitBy": ["member"] }),
        )
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 400 }), json!({ "member": "ada" }))
        .await
        .unwrap();
    books
        .set_status("per-member", BudgetStatus::Frozen)
        .await
        .unwrap();

    assert_matches(
        &books
            .reserve("r2", json!({ "tokens": 1 }), json!({ "member": "ada" }))
            .await,
        &denied(json!({ "split": { "member": "ada" }, "spent": 400, "frozen": true })),
    );
    // A value it has never counted is frozen too.
    assert_matches(
        &books
            .reserve("r3", json!({ "tokens": 1 }), json!({ "member": "grace" }))
            .await,
        &denied(json!({ "split": { "member": "grace" }, "spent": 0, "frozen": true })),
    );
    // A reservation without the split label is not the budget's, frozen or not.
    assert_matches(
        &books
            .reserve("r4", json!({ "tokens": 9000 }), json!({ "job": "nightly" }))
            .await,
        &granted(),
    );
    assert_eq!(
        books.spend("per-member").await,
        json!([{ "split": { "member": "ada" }, "quantity": 400 }])
    );
}

#[tokio::test]
async fn refuses_in_every_window_while_frozen_and_counts_a_restored_budget_in_its_own_windows() {
    let books = books().await;
    // Without an anchor, so its windows repeat from its first reservation, at 09:00.
    books
        .budget(json!({
            "id": "tokens-daily", "meter": "tokens", "limit": 100,
            "window": { "length": day(), "anchor": null },
        }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 100 }), json!({}))
        .await
        .unwrap();
    books
        .set_status("tokens-daily", BudgetStatus::Frozen)
        .await
        .unwrap();

    // The next day's window has nothing spent, and still refuses.
    books.set_now(october() + 34 * HOUR);
    let next = october() + 33 * HOUR;
    assert_matches(
        &books.reserve("r2", json!({ "tokens": 1 }), json!({})).await,
        &denied(json!({
            "window": { "start": next, "end": next + 24 * HOUR },
            "spent": 0,
            "frozen": true,
        })),
    );

    // Archived through the window after, and restored in the one after that: it counts there,
    // in windows still anchored at its first reservation, and nothing from the window it missed.
    books
        .set_status("tokens-daily", BudgetStatus::Archived)
        .await
        .unwrap();
    books.set_now(october() + 58 * HOUR);
    books
        .reserve("r3", json!({ "tokens": 500 }), json!({}))
        .await
        .unwrap();
    books.set_now(october() + 82 * HOUR);
    books
        .set_status("tokens-daily", BudgetStatus::Active)
        .await
        .unwrap();
    books
        .reserve("r4", json!({ "tokens": 40 }), json!({}))
        .await
        .unwrap();
    let restored = october() + 81 * HOUR;
    assert_matches(
        &books.state("tokens-daily").await,
        &json!({ "Ok": {
            "status": "active",
            "anchor": october() + 9 * HOUR,
            "window": { "start": restored, "end": restored + 24 * HOUR },
            "spend": [{ "split": {}, "quantity": 40 }],
        } }),
    );
}

#[tokio::test]
async fn starts_a_budget_archived_before_its_first_reservation_at_its_first_one_once_restored() {
    let books = books().await;
    books
        .budget(json!({
            "id": "tokens-daily", "meter": "tokens", "limit": 100,
            "window": { "length": day(), "anchor": null },
        }))
        .await
        .unwrap();
    books
        .set_status("tokens-daily", BudgetStatus::Archived)
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 500 }), json!({}))
        .await
        .unwrap();
    assert_matches(
        &books.state("tokens-daily").await,
        &json!({ "Ok": { "anchor": null, "window": null, "spend": [] } }),
    );

    books.set_now(october() + 12 * HOUR);
    books
        .set_status("tokens-daily", BudgetStatus::Active)
        .await
        .unwrap();
    books
        .reserve("r2", json!({ "tokens": 10 }), json!({}))
        .await
        .unwrap();
    assert_matches(
        &books.state("tokens-daily").await,
        &json!({ "Ok": {
            "anchor": october() + 12 * HOUR,
            "window": { "start": october() + 12 * HOUR, "end": october() + 36 * HOUR },
            "spend": [{ "split": {}, "quantity": 10 }],
        } }),
    );
}

#[tokio::test]
async fn backfills_a_new_budget_with_what_others_granted_archived_and_nothing_a_frozen_one_refused()
{
    let books = books().await;
    books
        .budget(json!({ "id": "archived", "meter": "tokens", "limit": 10 }))
        .await
        .unwrap();
    books
        .budget(json!({ "id": "frozen", "meter": "calls", "limit": 10 }))
        .await
        .unwrap();
    books
        .set_status("archived", BudgetStatus::Archived)
        .await
        .unwrap();
    books
        .set_status("frozen", BudgetStatus::Frozen)
        .await
        .unwrap();
    books
        .reserve("granted", json!({ "tokens": 300 }), json!({}))
        .await
        .unwrap();
    assert_matches(
        &books
            .reserve("refused", json!({ "tokens": 50, "calls": 1 }), json!({}))
            .await,
        &denied(json!({ "budget": "frozen", "frozen": true })),
    );

    // Anchored at October 1, so it counts the spend already in today's window: the reservation
    // the archived budget let past its limit, and not the one the frozen budget refused.
    assert_matches(
        &books
            .budget(json!({ "id": "tokens-total", "meter": "tokens", "limit": 1000 }))
            .await,
        &json!({ "Ok": { "status": "active", "spend": [{ "split": {}, "quantity": 300 }] } }),
    );
    assert_eq!(books.spend("archived").await, json!([]));
}

#[tokio::test]
async fn freezes_and_archives_a_microdollar_budget_over_several_meters() {
    let books = priced().await;
    books
        .budget(json!({ "id": "acme", "meters": ["tokens", "calls"], "limit": 1000 }))
        .await
        .unwrap();
    books
        .reserve("r1", json!({ "tokens": 10, "calls": 1 }), json!({}))
        .await
        .unwrap();
    books
        .set_status("acme", BudgetStatus::Frozen)
        .await
        .unwrap();

    // Either of its meters, priced, and refused whatever the cost.
    assert_matches(
        &books.reserve("r2", json!({ "calls": 1 }), json!({})).await,
        &denied(json!({
            "budget": "acme", "unit": "microdollars", "limit": 1000, "spent": 35,
            "requested": 20, "frozen": true,
        })),
    );
    books
        .set_status("acme", BudgetStatus::Archived)
        .await
        .unwrap();
    assert_matches(
        &books
            .reserve("r3", json!({ "tokens": 10000 }), json!({}))
            .await,
        &granted(),
    );
    assert_eq!(
        books.spend("acme").await,
        json!([{ "split": {}, "quantity": 35 }])
    );
}

#[tokio::test]
async fn removes_a_meters_budgets_whatever_their_status() {
    let books = books().await;
    books.meter("minutes", "acme", "minutes").await.unwrap();
    for (id, status) in [
        ("frozen", BudgetStatus::Frozen),
        ("archived", BudgetStatus::Archived),
    ] {
        books
            .budget(json!({ "id": id, "meter": "minutes", "limit": 10 }))
            .await
            .unwrap();
        books.set_status(id, status).await.unwrap();
    }

    books.remove_meter("minutes").await.unwrap();
    assert_eq!(books.budgets().await, Vec::<String>::new());
    assert_eq!(
        books.change_tags().await[..3],
        ["MeterRemoved", "BudgetRemoved", "BudgetRemoved"]
    );
}

#[tokio::test]
async fn a_report_too_large_to_answer_is_refused_and_a_narrower_one_answered() {
    const JOBS: usize = 500;
    let books = books().await;
    // Each reservation is made a millisecond after the one before, with a label `job` of its own.
    make_reservations(
        &books.org.database.pool,
        &books.org.id,
        "tokens",
        october(),
        JOBS,
        "jsonb_build_object('job', to_char(n, 'FM000'))",
    )
    .await;
    let end = october() + i64::try_from(JOBS).unwrap();
    let report = async |to: i64, group_by: Value, most: usize| {
        let query = decode(json!({ "boundaries": [october(), to], "groupBy": group_by }));
        let tenant = books.org.tenant();
        allowed(tenant.spend(&books.manager, &query, most).await)
    };
    let by_job = || json!([{ "_tag": "Label", "key": "job" }]);
    let whole = report(end, by_job(), MAX_REPORT_BYTES).await.unwrap();
    assert_eq!(whole.rows.len(), JOBS);
    // What it takes: its JSON, 64 bytes for each job, 256 for the label key, and at most 20 more.
    let takes = serde_json::to_vec(&whole).unwrap().len() + 64 * JOBS + 256;
    assert_eq!(report(end, by_job(), takes + 20).await, Ok(whole));

    // The rows come first, then the label key: too large by either.
    for most in [takes / 2, takes - 1] {
        assert_eq!(
            report(end, by_job(), most).await,
            Err(SpendError::SpendReportTooLarge(SpendReportTooLarge {
                max_bytes: most
            }))
        );
    }
    let narrower = report(end - 1, by_job(), takes - 1).await.unwrap();
    assert_eq!(narrower.rows.len(), JOBS - 1);
    assert_eq!(narrower.label_keys.len(), 1);
}

#[tokio::test]
async fn a_refused_report_closes_its_connection_instead_of_reading_the_rest_of_its_rows() {
    let books = books().await;
    let most = 64 * 1024;
    make_reservations(
        &books.org.database.pool,
        &books.org.id,
        "tokens",
        october(),
        most / LABEL_KEYS_BYTES + 1,
        LABEL_KEYS_OF_ITS_OWN,
    )
    .await;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&books.org.database.url())
        .await
        .unwrap();
    let backend = async || {
        sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let before = backend().await;
    let tenants = Tenants::new(pool.clone(), Clock::new(books.org.clock.clone()));
    let query = json!({ "boundaries": [october(), october() + DAY] });

    let refused = tenants
        .get(books.org.id.clone())
        .spend(&books.manager, &decode(query), most)
        .await;

    assert_eq!(
        allowed(refused),
        Err(SpendError::SpendReportTooLarge(SpendReportTooLarge {
            max_bytes: most
        }))
    );
    assert_ne!(backend().await, before);
}
