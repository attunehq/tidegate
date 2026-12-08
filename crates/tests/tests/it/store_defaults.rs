//! Writing the deployment's default meters and list prices, as `tidegate migrate` does on every
//! deploy: only ever added or corrected, and every budget in micro-dollars that counts a meter
//! whose list prices changed marked due a recount.

use serde_json::json;
use tidegate_domain::defaults::{default_meters, default_prices};
use tidegate_domain::model::{KeyRole, MeterDefinition};
use tidegate_domain::num::Timestamp;
use tidegate_store::defaults::{DefaultsError, DefaultsWritten, write_defaults};

use crate::store_ledger_fixture::{HOUR, Org, allowed, create_key, decode, list_prices, october};

/// The deployment's list prices: meter, start, micro-dollars, units.
async fn listed(org: &Org) -> Vec<(String, i64, i64, i64)> {
    sqlx::query_as(
        "SELECT meter_id, starts_at, microdollars, units FROM default_prices
         ORDER BY meter_id COLLATE \"C\", starts_at",
    )
    .fetch_all(&org.database.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn adds_what_the_build_has_and_the_database_lacks_once() {
    let org = Org::new(october()).await;
    let before = listed(&org).await;

    let first = list_prices(&org.database.pool, &[(october(), 2, 1)], october()).await;
    let second = list_prices(&org.database.pool, &[(october(), 2, 1)], october()).await;

    assert_eq!(
        first.unwrap(),
        DefaultsWritten {
            meters: 1,
            prices: 1,
            budgets: 0
        }
    );
    assert_eq!(second.unwrap(), DefaultsWritten::default());
    let mut expected = before;
    expected.push(("acme.tokens".to_owned(), october(), 2, 1));
    expected.sort();
    assert_eq!(listed(&org).await, expected);
}

#[tokio::test]
async fn corrects_a_price_in_place_and_marks_due_each_budget_in_microdollars_that_counts_it() {
    let org = Org::new(october() + 9 * HOUR).await;
    list_prices(&org.database.pool, &[(october(), 2, 1)], october())
        .await
        .unwrap();
    let manager = create_key(&org.tenant(), "manager", KeyRole::Manager, None, None).await;
    let tenant = org.tenant();
    for (id, vendor_meter) in [("acme.tokens", "tokens"), ("calls", "calls")] {
        let meter: MeterDefinition =
            decode(json!({ "id": id, "vendor": "acme", "vendorMeter": vendor_meter }));
        allowed(tenant.define_meter(&manager, &meter).await).unwrap();
    }
    for (id, meters, unit) in [
        ("dollars", json!(["acme.tokens"]), "microdollars"),
        ("units", json!(["acme.tokens"]), "units"),
        ("other", json!(["calls"]), "units"),
    ] {
        let definition = decode(json!({
            "id": id,
            "meters": meters,
            "unit": unit,
            "limit": 1000,
            "labels": {},
            "splitBy": [],
            "window": { "length": { "_tag": "Duration", "milliseconds": 24 * HOUR },
                        "anchor": october() },
        }));
        allowed(tenant.define_budget(&manager, &definition).await).unwrap();
    }
    sqlx::query("UPDATE budgets SET reconcile_due = false")
        .execute(&org.database.pool)
        .await
        .unwrap();

    // A corrected price, and the next one, from noon.
    let written = list_prices(
        &org.database.pool,
        &[(october(), 3, 1), (october() + 12 * HOUR, 4, 1)],
        october() + 10 * HOUR,
    )
    .await
    .unwrap();

    assert_eq!(
        written,
        DefaultsWritten {
            meters: 0,
            prices: 2,
            budgets: 1
        }
    );
    let ours: Vec<(i64, i64)> = listed(&org)
        .await
        .into_iter()
        .filter(|(meter, ..)| meter == "acme.tokens")
        .map(|(_, starts_at, microdollars, _)| (starts_at, microdollars))
        .collect();
    assert_eq!(ours, [(october(), 3), (october() + 12 * HOUR, 4)]);
    // Only the budget in micro-dollars counts the meter at its price.
    let due: Vec<String> =
        sqlx::query_scalar("SELECT id FROM budgets WHERE reconcile_due ORDER BY id")
            .fetch_all(&org.database.pool)
            .await
            .unwrap();
    assert_eq!(due, ["dollars"]);
}

#[tokio::test]
async fn refuses_a_build_that_removes_a_list_price_or_changes_a_default_meter() {
    let org = Org::new(october()).await;
    let before = listed(&org).await;
    let meters = default_meters().unwrap();
    let prices = default_prices().unwrap();
    let now = Timestamp::new(october()).unwrap();

    let without_price = write_defaults(&org.database.pool, &meters, &prices[1..], now).await;
    let mut changed = meters.clone();
    changed[0] = decode(json!({
        "id": changed[0].id.as_str(),
        "vendor": changed[0].vendor.as_str(),
        "vendorMeter": "something-else",
    }));
    let changed_meter = write_defaults(&org.database.pool, &changed, &prices, now).await;
    let without_meter = write_defaults(&org.database.pool, &meters[1..], &prices, now).await;

    assert!(
        matches!(&without_price, Err(DefaultsError::PriceRemoved { meter, .. })
            if *meter == prices[0].meter.as_str()),
        "{without_price:?}"
    );
    for refused in [changed_meter, without_meter] {
        assert!(
            matches!(&refused, Err(DefaultsError::MeterChanged { meter })
                if *meter == meters[0].id.as_str()),
            "{refused:?}"
        );
    }
    assert_eq!(listed(&org).await, before);
}

#[tokio::test]
async fn writes_a_list_prices_tiers_and_corrects_them_in_place_as_any_change_to_its_cost() {
    let org = Org::new(october()).await;
    let mut meters = default_meters().unwrap();
    meters.push(decode(
        json!({ "id": "acme.tokens", "vendor": "acme", "vendorMeter": "tokens" }),
    ));
    let tiered = |high: u64| {
        let mut prices = default_prices().unwrap();
        prices.push(decode(json!({
            "meter": "acme.tokens", "startsAt": october(), "microdollars": 2, "units": 1,
            "tiers": { "over": ["acme.tokens"],
                       "steps": [{ "from": 100, "microdollars": high, "units": 1 }] },
        })));
        prices
    };
    let now = Timestamp::new(october()).unwrap();
    write_defaults(&org.database.pool, &meters, &tiered(5), now)
        .await
        .unwrap();
    let manager = create_key(&org.tenant(), "manager", KeyRole::Manager, None, None).await;
    let meter: MeterDefinition =
        decode(json!({ "id": "acme.tokens", "vendor": "acme", "vendorMeter": "tokens" }));
    allowed(org.tenant().define_meter(&manager, &meter).await).unwrap();
    let ours = || async {
        allowed(org.tenant().prices(&manager).await)
            .into_iter()
            .find(|price| price.meter.as_str() == "acme.tokens")
            .map(|price| serde_json::to_value(price).unwrap())
    };
    let expected = |high: u64| {
        Some(json!({
            "meter": "acme.tokens", "startsAt": october(), "microdollars": 2, "units": 1,
            "tiers": { "over": ["acme.tokens"],
                       "steps": [{ "from": 100, "microdollars": high, "units": 1 }] },
            "listPrice": true,
        }))
    };
    assert_eq!(ours().await, expected(5));

    let same = write_defaults(&org.database.pool, &meters, &tiered(5), now).await;
    let corrected = write_defaults(&org.database.pool, &meters, &tiered(7), now).await;

    // Unchanged, nothing is written; a step's rate changed, the price is corrected in place.
    assert_eq!(same.unwrap(), DefaultsWritten::default());
    assert_eq!(
        corrected.unwrap(),
        DefaultsWritten {
            meters: 0,
            prices: 1,
            budgets: 0
        }
    );
    assert_eq!(ours().await, expected(7));
}
