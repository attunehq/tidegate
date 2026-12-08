//! A tenant's calls: a change in flight holds none of the organization's reads, reservations, or
//! settlements, and a call that identifies no one leaves nothing.

use std::time::Duration;

use serde_json::json;
use tidegate_domain::access::{Caller, Refused};
use tidegate_domain::ids::TenantId;
use tidegate_domain::model::KeyRole;

use crate::store_ledger_fixture::{
    Org, admin, allowed, create_key, decode, hash_of, october, refusal,
};

/// `call`'s result, or a failure naming `what` if it takes long enough to have been held.
async fn promptly<T>(what: &str, call: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), call)
        .await
        .unwrap_or_else(|_| panic!("{what} waited on the change"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_in_flight_holds_none_of_the_organizations_reads_reservations_or_settlements() {
    let org = Org::new(october()).await;
    let tenant = org.tenant();
    let meter = decode(json!({ "id": "tokens", "vendor": "acme", "vendorMeter": "tokens" }));
    allowed(tenant.define_meter(&admin(), &meter).await).unwrap();
    let budget = decode(json!({
        "id": "daily", "meters": ["tokens"], "unit": "units", "limit": 1000,
        "app": null, "environment": null, "labels": {}, "splitBy": [],
        "window": { "anchor": october(), "length": { "_tag": "Duration", "milliseconds": 86_400_000 } },
    }));
    allowed(tenant.define_budget(&admin(), &budget).await).unwrap();
    let service = create_key(&tenant, "service", KeyRole::Spender, None, None).await;

    // A change to the budget's limit, held open just before it commits: its budget row locked,
    // and its history written, which locks the organization's row.
    let mut change = org.database.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM budgets WHERE tenant_id = $1 AND id = 'daily' FOR NO KEY UPDATE")
        .bind(org.id.as_str())
        .execute(&mut *change)
        .await
        .unwrap();
    sqlx::query("UPDATE tenants SET last_change = last_change + 1 WHERE id = $1")
        .bind(org.id.as_str())
        .execute(&mut *change)
        .await
        .unwrap();

    let reserve = decode(json!({ "id": "r1", "quantities": { "tokens": 10 }, "labels": {} }));
    allowed(promptly("reserving", tenant.reserve(&service, &reserve)).await).unwrap();
    let settle = decode(json!({ "id": "r1", "quantities": { "tokens": 4 } }));
    allowed(promptly("settling", tenant.settle(&service, &settle)).await).unwrap();
    assert_eq!(
        refusal(promptly("listing apps", tenant.apps(&admin())).await),
        Ok(())
    );
    let budgets = allowed(promptly("listing budgets", tenant.budgets(&admin())).await);
    assert_eq!(budgets.len(), 1);

    change.rollback().await.unwrap();
}

#[tokio::test]
async fn refuses_a_call_to_an_organization_that_doesnt_exist() {
    let org = Org::new(october()).await;
    let id: TenantId = decode(json!("org_nosuchorganization"));
    let tenant = org.tenants.get(id);
    let stranger = Caller::Key(hash_of("stranger"));

    assert_eq!(
        refusal(tenant.apps(&stranger).await),
        Err(Refused::Unauthenticated)
    );
    assert_eq!(
        refusal(tenant.apps(&admin()).await),
        Err(Refused::Forbidden)
    );
}
