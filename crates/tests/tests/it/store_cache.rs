//! Cross-replica consistency and safety tests for the per-replica verified cache in
//! [`tidegate_store::tenants::Tenants`]. Every test uses two independent `Tenants` instances
//! sharing one database so replica A's cache remains warm while replica B mutates Postgres.

use serde_json::json;
use tidegate_domain::access::{Caller, Refused};
use tidegate_domain::defaults::{default_meters, default_prices};
use tidegate_domain::errors::ReserveError;
use tidegate_domain::ids::BudgetId;
use tidegate_domain::model::{
    BudgetStatus, KeyRole, MeterDefinition, NewBudget, Price, ReserveRequest, SettleRequest,
};
use tidegate_domain::num::{Quantity, Timestamp};
use tidegate_store::clock::Clock;
use tidegate_store::defaults::write_defaults;
use tidegate_store::tenants::Tenants;

use crate::store_ledger_fixture::{
    DAY, HOUR, Org, admin, allowed, create_key, decode, october, refusal,
};
use crate::store_support::statements;

/// Builds a second replica (`Tenants`) backed by the same database and clock as `org`, with its
/// own independent in-memory cache.
fn second_replica(org: &Org) -> Tenants {
    Tenants::new(org.database.pool.clone(), Clock::new(org.clock.clone()))
}

fn reserve_req(id: &str, meter: &str, qty: u64) -> ReserveRequest {
    decode(json!({
        "id": id,
        "quantities": { meter: qty },
        "labels": {},
    }))
}

fn daily_budget(id: &str, meter: &str, unit: &str, limit: u64) -> NewBudget {
    decode(json!({
        "id": id,
        "meters": [meter],
        "unit": unit,
        "limit": limit,
        "app": null,
        "environment": null,
        "labels": {},
        "splitBy": [],
        "window": { "length": { "_tag": "Duration", "milliseconds": DAY }, "anchor": october() },
    }))
}

#[tokio::test]
async fn cross_replica_limit_reduction_and_freeze_still_enforce_on_warm_cache() {
    let org = Org::new(october() + 9 * HOUR).await;
    let replica_a = org.tenants.clone();
    let replica_b = second_replica(&org);
    let tenant_a = replica_a.get(org.id.clone());
    let tenant_b = replica_b.get(org.id.clone());

    let key = create_key(&tenant_a, "svc", KeyRole::Manager, None, None).await;
    let meter: MeterDefinition = decode(json!({ "id": "m", "vendor": "acme", "vendorMeter": "m" }));
    allowed(tenant_a.define_meter(&key, &meter).await).unwrap();
    allowed(
        tenant_a
            .define_budget(&key, &daily_budget("cap", "m", "units", 100))
            .await,
    )
    .unwrap();

    // Warm replica A's key and tenant snapshot caches.
    allowed(tenant_a.reserve(&key, &reserve_req("r1", "m", 10)).await).unwrap();
    let (r2, warm_stmts) = statements(tenant_a.reserve(&key, &reserve_req("r2", "m", 10))).await;
    allowed(r2).unwrap();
    assert_eq!(warm_stmts, 1);

    // Replica B lowers the budget limit to 25 (20 already spent -> only 5 remaining).
    let cap: BudgetId = decode(json!("cap"));
    allowed(
        tenant_b
            .set_budget_limit(&admin(), &cap, Quantity::try_from(25_i64).unwrap())
            .await,
    )
    .unwrap();

    // Replica A has a stale warm cache (limit=100) yet MUST deny reserving 10.
    let denied = allowed(tenant_a.reserve(&key, &reserve_req("r3", "m", 10)).await);
    assert!(
        matches!(denied, Err(ReserveError::Denied(ref d)) if d.budget == cap),
        "expected denial after cross-replica limit reduction, got {denied:?}"
    );
    // Reserving 5 fits within the new limit and succeeds.
    allowed(tenant_a.reserve(&key, &reserve_req("r4", "m", 5)).await).unwrap();

    // Replica B freezes the budget; replica A MUST deny even a 0-or-1-unit reservation.
    allowed(
        tenant_b
            .set_budget_status(&admin(), &cap, BudgetStatus::Frozen)
            .await,
    )
    .unwrap();
    let frozen = allowed(tenant_a.reserve(&key, &reserve_req("r5", "m", 1)).await);
    assert!(
        matches!(frozen, Err(ReserveError::Denied(ref d)) if d.budget == cap),
        "expected denial after cross-replica freeze, got {frozen:?}"
    );
}

#[tokio::test]
async fn cross_replica_new_budget_fences_warm_cache_reservations() {
    let org = Org::new(october() + 9 * HOUR).await;
    let replica_a = org.tenants.clone();
    let replica_b = second_replica(&org);
    let tenant_a = replica_a.get(org.id.clone());
    let tenant_b = replica_b.get(org.id.clone());

    let key = create_key(&tenant_a, "svc", KeyRole::Manager, None, None).await;
    let meter: MeterDefinition = decode(json!({ "id": "m", "vendor": "acme", "vendorMeter": "m" }));
    allowed(tenant_a.define_meter(&key, &meter).await).unwrap();

    // Warm replica A's cache when no budgets exist yet.
    allowed(tenant_a.reserve(&key, &reserve_req("r1", "m", 50)).await).unwrap();
    let (r2, warm_stmts) = statements(tenant_a.reserve(&key, &reserve_req("r2", "m", 50))).await;
    allowed(r2).unwrap();
    assert_eq!(warm_stmts, 1);

    // Replica B adds a tight budget (limit 5).
    allowed(
        tenant_b
            .define_budget(&admin(), &daily_budget("tight", "m", "units", 5))
            .await,
    )
    .unwrap();

    // Replica A MUST catch the new budget via `tenants.last_change` and deny reserving 10.
    let denied = allowed(tenant_a.reserve(&key, &reserve_req("r3", "m", 10)).await);
    assert!(
        matches!(denied, Err(ReserveError::Denied(ref d)) if d.budget.as_str() == "tight"),
        "expected denial from newly defined budget, got {denied:?}"
    );
}

#[tokio::test]
async fn cross_replica_key_revocation_rejects_every_cached_endpoint() {
    let org = Org::new(october() + 9 * HOUR).await;
    let replica_a = org.tenants.clone();
    let replica_b = second_replica(&org);
    let tenant_a = replica_a.get(org.id.clone());
    let tenant_b = replica_b.get(org.id.clone());

    let key = create_key(&tenant_a, "svc", KeyRole::Manager, None, None).await;
    let meter: MeterDefinition = decode(json!({ "id": "m", "vendor": "acme", "vendorMeter": "m" }));
    allowed(tenant_a.define_meter(&key, &meter).await).unwrap();
    allowed(
        tenant_a
            .define_budget(&key, &daily_budget("cap", "m", "units", 1000))
            .await,
    )
    .unwrap();
    // Warm both key and tenant caches on replica A.
    allowed(tenant_a.reserve(&key, &reserve_req("r1", "m", 1)).await).unwrap();
    allowed(tenant_a.budgets(&key).await);
    allowed(tenant_a.meters(&key).await);

    let keys = allowed(tenant_b.keys(&admin()).await);
    let key_id = keys
        .iter()
        .find(|k| k.name.as_str() == "svc")
        .expect("created key exists")
        .id
        .clone();

    // Replica B revokes the key; replica A still has it in memory.
    allowed(tenant_b.revoke_key(&admin(), &key_id).await).unwrap();

    let cap: BudgetId = decode(json!("cap"));
    let settle: SettleRequest = decode(json!({ "id": "r1", "quantities": { "m": 1 } }));

    // Every cached fast path on replica A MUST reject with 401 Unauthenticated.
    assert_eq!(
        refusal(tenant_a.reserve(&key, &reserve_req("r2", "m", 1)).await),
        Err(Refused::Unauthenticated)
    );
    // Re-populate replica A's cache would not happen; test each read/settle directly with a fresh
    // second key revoked by replica B so eviction from the first call doesn't mask other paths.
    for op in [
        "settle",
        "budgets",
        "budget",
        "meters",
        "apps",
        "environments",
        "prices",
        "retention",
    ] {
        let k = create_key(&tenant_a, &format!("k-{op}"), KeyRole::Manager, None, None).await;
        // Warm key cache on replica A.
        allowed(tenant_a.meters(&k).await);
        let listed = allowed(tenant_b.keys(&admin()).await);
        let id = listed
            .iter()
            .find(|row| row.name.as_str() == format!("k-{op}"))
            .expect("key exists")
            .id
            .clone();
        allowed(tenant_b.revoke_key(&admin(), &id).await).unwrap();
        let refused = match op {
            "settle" => refusal(tenant_a.settle(&k, &settle).await),
            "budgets" => refusal(tenant_a.budgets(&k).await),
            "budget" => refusal(tenant_a.budget(&k, &cap).await),
            "meters" => refusal(tenant_a.meters(&k).await),
            "apps" => refusal(tenant_a.apps(&k).await),
            "environments" => refusal(tenant_a.environments(&k).await),
            "prices" => refusal(tenant_a.prices(&k).await),
            "retention" => refusal(tenant_a.retention(&k).await),
            _ => unreachable!(),
        };
        assert_eq!(
            refused,
            Err(Refused::Unauthenticated),
            "path {op} must reject revoked key"
        );
    }
}

#[tokio::test]
async fn cross_replica_list_price_update_invalidates_warm_dollar_budget() {
    let org = Org::new(october() + 9 * HOUR).await;
    let replica_a = org.tenants.clone();
    let tenant_a = replica_a.get(org.id.clone());

    let key = create_key(&tenant_a, "svc", KeyRole::Manager, None, None).await;
    // Use a default list-priced meter (`default_meters` / `default_prices`) so `write_defaults`
    // can update its list price without bumping `tenants.last_change` (only `budgets.due_marks`).
    let mut meters = default_meters().unwrap();
    let mut prices = default_prices().unwrap();
    let custom_meter: MeterDefinition =
        decode(json!({ "id": "list-m", "vendor": "acme", "vendorMeter": "list-m" }));
    let initial_price: Price = decode(json!({
        "meter": "list-m",
        "startsAt": 0,
        "microdollars": 1,
        "units": 1,
    }));
    meters.push(custom_meter.clone());
    prices.push(initial_price);
    write_defaults(
        &org.database.pool,
        &meters,
        &prices,
        Clock::new(org.clock.clone()).now(),
    )
    .await
    .unwrap();

    allowed(tenant_a.define_meter(&key, &custom_meter).await).unwrap();
    allowed(
        tenant_a
            .define_budget(
                &key,
                &daily_budget("dollars", "list-m", "microdollars", 100),
            )
            .await,
    )
    .unwrap();

    // Warm replica A's cache at 1 microdollar/unit (10 units = 10 microdollars <= 100).
    allowed(
        tenant_a
            .reserve(&key, &reserve_req("r1", "list-m", 10))
            .await,
    )
    .unwrap();
    let (r2, warm_stmts) =
        statements(tenant_a.reserve(&key, &reserve_req("r2", "list-m", 10))).await;
    allowed(r2).unwrap();
    assert_eq!(warm_stmts, 1);

    // Simulate another replica bumping `default_prices` directly in SQL + `due_marks` (without
    // incrementing this process's `DEFAULTS_GENERATION` or `tenants.last_change`), raising the
    // price to 50 microdollars/unit so 10 units = 500 > 100.
    sqlx::query("UPDATE default_prices SET microdollars = 50 WHERE meter_id = 'list-m'")
        .execute(&org.database.pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE budgets SET due_marks = due_marks + 1 WHERE tenant_id = $1 AND id = 'dollars'",
    )
    .bind(org.id.as_str())
    .execute(&org.database.pool)
    .await
    .unwrap();

    // Replica A MUST detect `due_marks` changed in Postgres and deny the 500-microdollar call.
    let denied = allowed(
        tenant_a
            .reserve(&key, &reserve_req("r3", "list-m", 10))
            .await,
    );
    assert!(
        matches!(denied, Err(ReserveError::Denied(ref d)) if d.budget.as_str() == "dollars"),
        "expected denial after cross-replica list price increase, got {denied:?}"
    );
}

#[tokio::test]
async fn cross_replica_first_charge_anchoring_is_visible_on_warm_budget_reads() {
    let org = Org::new(october() + 9 * HOUR).await;
    let replica_a = org.tenants.clone();
    let replica_b = second_replica(&org);
    let tenant_a = replica_a.get(org.id.clone());
    let tenant_b = replica_b.get(org.id.clone());

    let key = create_key(&tenant_a, "svc", KeyRole::Manager, None, None).await;
    let meter: MeterDefinition = decode(json!({ "id": "m", "vendor": "acme", "vendorMeter": "m" }));
    allowed(tenant_a.define_meter(&key, &meter).await).unwrap();
    let unanchored: NewBudget = decode(json!({
        "id": "rolling",
        "meters": ["m"],
        "unit": "units",
        "limit": 100,
        "app": null,
        "environment": null,
        "labels": {},
        "splitBy": [],
        "window": { "length": { "_tag": "Duration", "milliseconds": DAY }, "anchor": null },
    }));
    allowed(tenant_a.define_budget(&key, &unanchored).await).unwrap();

    // Replica A caches the unanchored budget (`window: None`).
    let before = allowed(tenant_a.budgets(&key).await);
    assert_eq!(before.len(), 1);
    assert!(before[0].window.is_none());

    // Replica B makes the first reservation, setting `first_charged_at`.
    allowed(tenant_b.reserve(&key, &reserve_req("r1", "m", 7)).await).unwrap();

    // Replica A's `GET /budgets` MUST see `anchored_ok = false`, invalidate, and return the window
    // and spend of 7 immediately.
    let after = allowed(tenant_a.budgets(&key).await);
    assert!(after[0].window.is_some());
    assert_eq!(after[0].spend.len(), 1);
    assert_eq!(after[0].spend[0].quantity, 7);
}

#[tokio::test]
async fn key_last_used_at_refreshes_once_per_minute_with_warm_cache() {
    let start = october() + 9 * HOUR;
    let org = Org::new(start).await;
    let tenant = org.tenant();

    let key: Caller = create_key(&tenant, "svc", KeyRole::Manager, None, None).await;
    let meter: MeterDefinition = decode(json!({ "id": "m", "vendor": "acme", "vendorMeter": "m" }));
    allowed(tenant.define_meter(&key, &meter).await).unwrap();
    allowed(
        tenant
            .define_budget(&key, &daily_budget("cap", "m", "units", 1000))
            .await,
    )
    .unwrap();

    // First reservation warms snapshot; second runs in 1 statement without touching `last_used_at`.
    allowed(tenant.reserve(&key, &reserve_req("r1", "m", 1)).await).unwrap();
    let (_, warm_stmts) = statements(tenant.reserve(&key, &reserve_req("r2", "m", 1))).await;
    assert_eq!(warm_stmts, 1);

    let used_at = || async {
        allowed(tenant.keys(&admin()).await)
            .into_iter()
            .find(|k| k.name.as_str() == "svc")
            .and_then(|k| k.last_used_at)
    };
    assert_eq!(used_at().await, Some(Timestamp::try_from(start).unwrap()));

    // Advance 61 seconds: `cached.needs_touch` triggers a `last_used_at` refresh in Postgres.
    let later = start + 61_000;
    org.clock.set(later);
    allowed(tenant.reserve(&key, &reserve_req("r3", "m", 1)).await).unwrap();
    assert_eq!(used_at().await, Some(Timestamp::try_from(later).unwrap()));
}

#[tokio::test]
async fn cross_replica_spend_detects_price_change_and_key_revocation() {
    let start = october() + 9 * HOUR;
    let org = Org::new(start).await;
    let replica_a = org.tenants.clone();
    let replica_b = second_replica(&org);
    let tenant_a = replica_a.get(org.id.clone());
    let tenant_b = replica_b.get(org.id.clone());

    let key = create_key(&tenant_a, "svc", KeyRole::Manager, None, None).await;
    let meter: MeterDefinition = decode(json!({ "id": "m", "vendor": "acme", "vendorMeter": "m" }));
    allowed(tenant_a.define_meter(&key, &meter).await).unwrap();
    let initial_price: Price = decode(json!({
        "meter": "m",
        "startsAt": october(),
        "microdollars": 2_000_000,
        "units": 1_000_000,
    }));
    allowed(tenant_a.set_price(&key, &initial_price).await).unwrap();
    allowed(tenant_a.reserve(&key, &reserve_req("r1", "m", 100)).await).unwrap();

    let query = decode(json!({
        "boundaries": [october(), october() + DAY],
        "groupBy": [{ "_tag": "Meter" }],
    }));

    // Warm replica A's cache, then assert a warm cached `spend` takes 3 statements
    // (key-verified metadata, single-pass spend, COMMIT).
    let first = allowed(tenant_a.spend(&key, &query).await);
    assert_eq!(first.rows.len(), 1);
    assert_eq!(first.rows[0].microdollars, 200);

    let (warm_report, warm_stmts) = statements(tenant_a.spend(&key, &query)).await;
    let warm_report = allowed(warm_report);
    assert_eq!(warm_report.rows[0].microdollars, 200);
    assert_eq!(
        warm_stmts, 3,
        "warm key spend should execute 3 statements, got {warm_stmts}"
    );

    // Replica B adds a newer price starting at +8h (before the +9h reservation), advancing `tenants.last_change`.
    let updated_price: Price = decode(json!({
        "meter": "m",
        "startsAt": october() + 8 * HOUR,
        "microdollars": 5_000_000,
        "units": 1_000_000,
    }));
    allowed(tenant_b.set_price(&admin(), &updated_price).await).unwrap();

    // Replica A MUST see the new cost (500 microdollars).
    let repriced = allowed(tenant_a.spend(&key, &query).await);
    assert_eq!(repriced.rows.len(), 1);
    assert_eq!(repriced.rows[0].microdollars, 500);

    // Replica B revokes the API key.
    let key_id = allowed(tenant_b.keys(&admin()).await)
        .into_iter()
        .find(|k| k.name.as_str() == "svc")
        .unwrap()
        .id;
    allowed(tenant_b.revoke_key(&admin(), &key_id).await).unwrap();

    // Replica A has a cached key yet MUST detect revocation inside Postgres and refuse.
    assert_eq!(
        refusal(tenant_a.spend(&key, &query).await),
        Err(Refused::Unauthenticated)
    );
}

#[tokio::test]
async fn cross_replica_spend_detects_list_price_correction() {
    let start = october() + 9 * HOUR;
    let org = Org::new(start).await;
    let tenant = org.tenant();

    let key = create_key(&tenant, "svc", KeyRole::Manager, None, None).await;
    let mut meters = default_meters().unwrap();
    let mut prices = default_prices().unwrap();
    let listed_meter: MeterDefinition =
        decode(json!({ "id": "list-m", "vendor": "acme", "vendorMeter": "list-m" }));
    let initial_price: Price = decode(json!({
        "meter": "list-m",
        "startsAt": 0,
        "microdollars": 2,
        "units": 1,
    }));
    meters.push(listed_meter.clone());
    prices.push(initial_price);
    write_defaults(
        &org.database.pool,
        &meters,
        &prices,
        Timestamp::try_from(start).unwrap(),
    )
    .await
    .unwrap();

    // No dollar budgets exist on this tenant: `due_marks` will not change when `default_prices`
    // is updated.
    allowed(tenant.define_meter(&key, &listed_meter).await).unwrap();
    allowed(
        tenant
            .reserve(&key, &reserve_req("r1", "list-m", 100))
            .await,
    )
    .unwrap();

    let query = decode(json!({
        "boundaries": [october(), october() + DAY],
        "groupBy": [{ "_tag": "Meter" }],
    }));

    // Warm key cache: reports 200 microdollars.
    let before = allowed(tenant.spend(&key, &query).await);
    assert_eq!(before.rows.len(), 1);
    assert_eq!(before.rows[0].microdollars, 200);

    // Simulate another replica's `tidegate migrate` correcting `default_prices` in place
    // without touching `tenants.last_change`, `budgets.due_marks`, or `DEFAULTS_GENERATION`.
    sqlx::query("UPDATE default_prices SET microdollars = 5 WHERE meter_id = 'list-m'")
        .execute(&org.database.pool)
        .await
        .unwrap();

    // Both the warm key call and a person call MUST immediately report 500 microdollars.
    let after_key = allowed(tenant.spend(&key, &query).await);
    let after_person = allowed(tenant.spend(&admin(), &query).await);
    assert_eq!(after_key.rows.len(), 1);
    assert_eq!(after_key.rows[0].microdollars, 500);
    assert_eq!(after_person.rows.len(), 1);
    assert_eq!(after_person.rows[0].microdollars, 500);
}
