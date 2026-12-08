//! Who may make each call, members, keys, and the history, through the
//! tenant, in an organization with an admin, a member, and `manager` and `spender` keys.

use serde_json::{Value, json};
use sqlx::types::Json;
use tidegate_domain::access::{Caller, Refused};
use tidegate_domain::model::{
    Access as Capabilities, AppDefinition, BudgetStatus, KeyRole, MeterDefinition, NewBudget,
    NewMember, PersonRole, Price, RecordedBudget,
};
use tidegate_domain::policy::Closed;
use tidegate_store::tenants::{Called, Tenant};

use crate::store_ledger_fixture::{
    Org, admin, admin_id, allowed, assert_matches, create_key, decode, hash_of, json_of, member,
    member_id, new_member, new_organization, october, refusal,
};

fn meter() -> MeterDefinition {
    decode(json!({ "id": "tokens", "vendor": "acme", "vendorMeter": "tokens" }))
}

fn definition_json() -> Value {
    json!({
        "id": "daily",
        "meters": ["tokens"],
        "unit": "units",
        "limit": 1000,
        "labels": {},
        "splitBy": [],
        "window": {
            "length": { "_tag": "Duration", "milliseconds": 24 * 60 * 60 * 1000 },
            "anchor": october(),
        },
    })
}

fn definition() -> NewBudget {
    decode(definition_json())
}

fn price_json() -> Value {
    json!({ "meter": "tokens", "startsAt": october(), "microdollars": 2_500_000, "units": 1_000_000, "tiers": null })
}

fn price() -> Price {
    decode(price_json())
}

fn nudge() -> AppDefinition {
    decode(json!({ "id": "nudge" }))
}

fn member_request(email: &str, role: &str) -> NewMember {
    new_member(json!({ "email": email, "role": role }))
}

/// An organization at October 1, with `manager` and `spender` keys.
struct Access {
    org: Org,
    manager: Caller,
    spender: Caller,
}

async fn access() -> Access {
    let org = Org::new(october()).await;
    let (manager, spender) = keys(&org.tenant()).await;
    Access {
        org,
        manager,
        spender,
    }
}

async fn keys(tenant: &Tenant<'_>) -> (Caller, Caller) {
    (
        create_key(tenant, "manager", KeyRole::Manager, None, None).await,
        create_key(tenant, "spender", KeyRole::Spender, None, None).await,
    )
}

/// The history's latest entries, newest first, as the admin reads them.
async fn changes(tenant: &Tenant<'_>) -> Value {
    json_of(&allowed(tenant.history(&admin(), None).await).entries)
}

// roles

/// Each call, and which of the four kinds of caller may make it. Written out rather than read
/// from the rules, so a change to the rules has to change this table too.
const CALLS: [(&str, &[&str]); 28] = [
    ("list apps", &["admin", "member", "manager", "spender"]),
    ("define an app", &["admin", "manager"]),
    ("remove an app", &["admin", "manager"]),
    (
        "list environments",
        &["admin", "member", "manager", "spender"],
    ),
    ("list meters", &["admin", "member", "manager", "spender"]),
    ("list budgets", &["admin", "member", "manager", "spender"]),
    ("read a budget", &["admin", "member", "manager", "spender"]),
    ("read spend", &["admin", "member", "manager", "spender"]),
    ("define a meter", &["admin", "manager"]),
    ("remove a meter", &["admin", "manager"]),
    ("list prices", &["admin", "member", "manager", "spender"]),
    ("set a price", &["admin", "manager"]),
    ("remove a price", &["admin", "manager"]),
    ("define a budget", &["admin", "manager"]),
    ("change a limit", &["admin", "manager"]),
    ("freeze or archive a budget", &["admin", "manager"]),
    ("reserve", &["manager", "spender"]),
    ("settle", &["manager", "spender"]),
    ("list keys", &["admin", "member"]),
    ("create a key", &["admin"]),
    ("revoke a key", &["admin"]),
    ("read the history", &["admin", "member"]),
    ("list the members", &["admin", "member"]),
    ("add a member", &["admin"]),
    ("change a member's role", &["admin"]),
    ("remove a member", &["admin"]),
    ("leave", &["admin", "member"]),
    (
        "read what it may do",
        &["admin", "member", "manager", "spender"],
    ),
];

/// Makes the call named `name` as `caller`, the `n`th caller to make it, and whether it was let
/// through.
async fn call(tenant: &Tenant<'_>, name: &str, caller: &Caller, n: usize) -> Result<(), Refused> {
    match name {
        "list apps" => refusal(tenant.apps(caller).await),
        "define an app" => refusal(tenant.define_app(caller, &nudge()).await),
        "remove an app" => refusal(tenant.remove_app(caller, &nudge().id).await),
        "list environments" => refusal(tenant.environments(caller).await),
        "list meters" => refusal(tenant.meters(caller).await),
        "list budgets" => refusal(tenant.budgets(caller).await),
        "read a budget" => refusal(tenant.budget(caller, &decode(json!("daily"))).await),
        "read spend" => refusal(
            tenant
                .spend(caller, &decode(json!({ "boundaries": [0, october()] })))
                .await,
        ),
        "define a meter" => refusal(tenant.define_meter(caller, &meter()).await),
        "remove a meter" => refusal(tenant.remove_meter(caller, &decode(json!("tokens"))).await),
        "list prices" => refusal(tenant.prices(caller).await),
        "set a price" => refusal(tenant.set_price(caller, &price()).await),
        "remove a price" => refusal(
            tenant
                .remove_price(caller, &decode(json!("tokens")), decode(json!(october())))
                .await,
        ),
        "define a budget" => refusal(tenant.define_budget(caller, &definition()).await),
        "change a limit" => refusal(
            tenant
                .set_budget_limit(caller, &decode(json!("daily")), decode(json!(n)))
                .await,
        ),
        "freeze or archive a budget" => {
            let status = if n.is_multiple_of(2) {
                BudgetStatus::Frozen
            } else {
                BudgetStatus::Active
            };
            refusal(
                tenant
                    .set_budget_status(caller, &decode(json!("daily")), status)
                    .await,
            )
        }
        "reserve" => refusal(
            tenant
                .reserve(
                    caller,
                    &decode(json!({ "id": format!("r{n}"), "quantities": { "tokens": 1 }, "labels": {} })),
                )
                .await,
        ),
        "settle" => refusal(
            tenant
                .settle(
                    caller,
                    &decode(json!({ "id": format!("r{n}"), "quantities": { "tokens": 1 } })),
                )
                .await,
        ),
        "list keys" => refusal(tenant.keys(caller).await),
        "create a key" => {
            let name = format!("k{n}");
            refusal(
                tenant
                    .create_key(
                        caller,
                        &decode(json!(name)),
                        &hash_of(&name),
                        &decode(json!({ "name": name, "role": "spender" })),
                    )
                    .await,
            )
        }
        "revoke a key" => refusal(tenant.revoke_key(caller, &decode(json!("none"))).await),
        "read the history" => refusal(tenant.history(caller, None).await),
        "list the members" => refusal(tenant.members(caller).await),
        "add a member" => refusal(
            tenant
                .add_member(
                    caller,
                    &member_request(&format!("new{n}@example.test"), "member"),
                    &Closed,
                    None,
                )
                .await,
        ),
        "change a member's role" => refusal(
            tenant
                .set_member_role(caller, &member_id(), PersonRole::Member)
                .await,
        ),
        "remove a member" => refusal(
            tenant
                .remove_member(caller, &decode(json!("user_nobody")))
                .await,
        ),
        // Removing oneself. A key has no membership, so it can only name someone else's. The
        // admin, the last, is let through and answered `LastAdmin`.
        "leave" => {
            let me = match caller {
                Caller::Person { person: me, .. } => me.clone(),
                Caller::Key(_) => member_id(),
            };
            refusal(tenant.remove_member(caller, &me).await)
        }
        "read what it may do" => refusal(tenant.access(caller).await),
        other => panic!("no call is named {other}"),
    }
}

#[tokio::test]
async fn lets_only_its_roles_make_each_call() {
    let org = Org::new(october()).await;
    let mut failures = Vec::new();
    for (name, roles) in CALLS {
        // Each call in an organization of its own, so no call's effects reach another's.
        let tenant = org.tenants.get(new_organization(&org.database.pool).await);
        let (manager, spender) = keys(&tenant).await;
        let callers = [
            ("admin", admin()),
            ("member", member()),
            ("manager", manager),
            ("spender", spender),
        ];
        for (n, (role, caller)) in callers.iter().enumerate() {
            let expected = if roles.contains(role) {
                Ok(())
            } else {
                Err(Refused::Forbidden)
            };
            let actual = call(&tenant, name, caller, n).await;
            if actual != expected {
                failures.push(format!("{name} as {role}: {actual:?}, not {expected:?}"));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[tokio::test]
async fn refuses_a_key_that_is_not_one_of_the_tenants() {
    let access = access().await;
    let stranger = Caller::Key(hash_of("stranger"));

    assert_eq!(
        refusal(access.org.tenant().meters(&stranger).await),
        Err(Refused::Unauthenticated)
    );
}

#[tokio::test]
async fn forbids_a_person_who_is_not_one_of_its_members_whatever_they_are_elsewhere() {
    let access = access().await;
    let outsider = crate::support::session_caller(decode(json!("user_outsider")));

    assert_eq!(
        refusal(access.org.tenant().meters(&outsider).await),
        Err(Refused::Forbidden)
    );
}

#[tokio::test]
async fn acts_with_a_persons_role_as_it_is_at_each_call() {
    let access = access().await;
    let tenant = access.org.tenant();

    assert_eq!(
        refusal(tenant.define_app(&member(), &nudge()).await),
        Err(Refused::Forbidden)
    );
    allowed(
        tenant
            .set_member_role(&admin(), &member_id(), PersonRole::Admin)
            .await,
    )
    .unwrap();
    assert_eq!(
        allowed(tenant.define_app(&member(), &nudge()).await),
        nudge()
    );
    allowed(tenant.remove_member(&admin(), &member_id()).await).unwrap();
    assert_eq!(
        refusal(tenant.apps(&member()).await),
        Err(Refused::Forbidden)
    );
}

// members

#[tokio::test]
async fn lists_each_member_with_their_email_name_and_role() {
    let access = access().await;

    assert_eq!(
        json_of(&allowed(access.org.tenant().members(&member()).await)),
        json!([
            { "person": "user_admin", "email": "admin@example.test", "name": "Ada Admin", "role": "admin" },
            { "person": "user_member", "email": "member@example.test", "name": "Max Member", "role": "member" },
        ])
    );
}

#[tokio::test]
async fn adds_someone_who_has_never_signed_in_by_their_email_once() {
    let access = access().await;
    let tenant = access.org.tenant();
    let email = "new@example.test";

    let added = allowed(
        tenant
            .add_member(&admin(), &member_request(email, "member"), &Closed, None)
            .await,
    )
    .unwrap();
    assert_matches(
        &added,
        &json!({ "email": email, "name": null, "role": "member" }),
    );
    let person = added.member.person.as_str();
    assert!(
        person
            .strip_prefix("user_")
            .is_some_and(|hex| hex.len() == 24
                && hex
                    .chars()
                    .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))),
        "{person} is not a new person's id"
    );
    // The same again is the same membership, and another role for them is a conflict.
    assert_eq!(
        allowed(
            tenant
                .add_member(&admin(), &member_request(email, "member"), &Closed, None)
                .await
        ),
        Ok(added)
    );
    assert_matches(
        &allowed(
            tenant
                .add_member(&admin(), &member_request(email, "admin"), &Closed, None)
                .await,
        ),
        &json!({ "Err": { "_tag": "MemberConflict", "email": email } }),
    );
}

#[tokio::test]
async fn adds_a_person_another_organization_has_as_the_same_person() {
    let access = access().await;
    let other = access
        .org
        .tenants
        .get(new_organization(&access.org.database.pool).await);
    let email = "shared@example.test";

    let here = allowed(
        access
            .org
            .tenant()
            .add_member(&admin(), &member_request(email, "member"), &Closed, None)
            .await,
    )
    .unwrap();
    let there = allowed(
        other
            .add_member(&admin(), &member_request(email, "admin"), &Closed, None)
            .await,
    )
    .unwrap();

    assert_eq!(there.member.person, here.member.person);
    assert_eq!(there.member.role, PersonRole::Admin);
}

#[tokio::test]
async fn keeps_an_admin_refusing_to_demote_or_remove_the_last() {
    let access = access().await;
    let tenant = access.org.tenant();
    let last_admin = json!({ "Err": { "_tag": "LastAdmin", "person": "user_admin" } });

    assert_matches(
        &allowed(
            tenant
                .set_member_role(&admin(), &admin_id(), PersonRole::Member)
                .await,
        ),
        &last_admin,
    );
    assert_matches(
        &allowed(tenant.remove_member(&admin(), &admin_id()).await),
        &last_admin,
    );
    // With another admin, either may go.
    allowed(
        tenant
            .set_member_role(&admin(), &member_id(), PersonRole::Admin)
            .await,
    )
    .unwrap();
    assert_eq!(
        allowed(tenant.remove_member(&admin(), &admin_id()).await),
        Ok(())
    );
    assert_eq!(
        refusal(tenant.apps(&admin()).await),
        Err(Refused::Forbidden)
    );
}

#[tokio::test]
async fn reports_each_capability_a_callers_role_allows_as_it_is_at_each_call() {
    let access = access().await;
    let tenant = access.org.tenant();
    let capabilities = |called: Called<Capabilities>| json_of(&allowed(called).capabilities);

    assert_eq!(
        capabilities(tenant.access(&admin()).await),
        json!(["read", "define", "audit", "keys", "members", "leave"])
    );
    assert_eq!(
        capabilities(tenant.access(&member()).await),
        json!(["read", "audit", "leave"])
    );
    assert_eq!(
        capabilities(tenant.access(&access.manager).await),
        json!(["read", "spend", "define"])
    );
    assert_eq!(
        capabilities(tenant.access(&access.spender).await),
        json!(["read", "spend"])
    );
    allowed(
        tenant
            .set_member_role(&admin(), &member_id(), PersonRole::Admin)
            .await,
    )
    .unwrap();
    assert_eq!(
        capabilities(tenant.access(&member()).await),
        json!(["read", "define", "audit", "keys", "members", "leave"])
    );
    assert_eq!(
        refusal(
            tenant
                .access(&crate::support::session_caller(decode(json!(
                    "user_outsider"
                ))))
                .await
        ),
        Err(Refused::Forbidden)
    );
    assert_eq!(
        refusal(tenant.access(&Caller::Key(hash_of("stranger"))).await),
        Err(Refused::Unauthenticated)
    );
}

#[tokio::test]
async fn lets_any_member_leave_but_the_last_admin_recording_it_as_their_removal() {
    let access = access().await;
    let tenant = access.org.tenant();
    let last_admin = json!({ "Err": { "_tag": "LastAdmin", "person": "user_admin" } });

    assert_matches(
        &allowed(tenant.remove_member(&admin(), &admin_id()).await),
        &last_admin,
    );
    assert_eq!(
        allowed(tenant.remove_member(&member(), &member_id()).await),
        Ok(())
    );
    // Gone, they are refused as anyone not a member is, leaving again included.
    assert_eq!(
        refusal(tenant.apps(&member()).await),
        Err(Refused::Forbidden)
    );
    assert_eq!(
        refusal(tenant.remove_member(&member(), &member_id()).await),
        Err(Refused::Forbidden)
    );
    // An admin who isn't the last may leave, and then the other is the last.
    let other = allowed(
        tenant
            .add_member(
                &admin(),
                &member_request("other@example.test", "admin"),
                &Closed,
                None,
            )
            .await,
    )
    .unwrap()
    .member
    .person;
    let as_other = crate::support::session_caller(other.clone());
    assert_eq!(
        allowed(tenant.remove_member(&admin(), &admin_id()).await),
        Ok(())
    );
    assert_matches(
        &allowed(tenant.remove_member(&as_other, &other).await),
        &json!({ "Err": { "_tag": "LastAdmin", "person": other.as_str() } }),
    );

    let history = allowed(tenant.history(&as_other, None).await);
    let latest: Vec<Value> = history.entries[..3]
        .iter()
        .map(|entry| json!({ "actor": entry.actor, "change": entry.change }))
        .collect();
    assert_eq!(
        json!(latest),
        json!([
            {
                "actor": { "_tag": "Person", "user": "user_admin" },
                "change": { "_tag": "MemberRemoved", "member": { "person": "user_admin", "email": "admin@example.test", "role": "admin" } },
            },
            {
                "actor": { "_tag": "Person", "user": "user_admin" },
                "change": { "_tag": "MemberAdded", "member": { "person": other.as_str(), "email": "other@example.test", "role": "admin" } },
            },
            {
                "actor": { "_tag": "Person", "user": "user_member" },
                "change": { "_tag": "MemberRemoved", "member": { "person": "user_member", "email": "member@example.test", "role": "member" } },
            },
        ])
    );
}

#[tokio::test]
async fn finds_no_member_to_change_or_remove_who_isnt_one() {
    let access = access().await;
    let tenant = access.org.tenant();
    let nobody = decode(json!("user_nobody"));
    let not_found = json!({ "Err": { "_tag": "MemberNotFound", "person": "user_nobody" } });

    assert_matches(
        &allowed(
            tenant
                .set_member_role(&admin(), &nobody, PersonRole::Admin)
                .await,
        ),
        &not_found,
    );
    assert_matches(
        &allowed(tenant.remove_member(&admin(), &nobody).await),
        &not_found,
    );
}

#[tokio::test]
async fn records_each_change_to_its_members_in_the_history_and_nothing_that_changed_nothing() {
    let access = access().await;
    let tenant = access.org.tenant();
    let email = "new@example.test";
    let added = allowed(
        tenant
            .add_member(&admin(), &member_request(email, "member"), &Closed, None)
            .await,
    )
    .unwrap();
    let person = added.member.person;
    allowed(
        tenant
            .add_member(&admin(), &member_request(email, "member"), &Closed, None)
            .await,
    )
    .unwrap();
    for _ in 0..2 {
        allowed(
            tenant
                .set_member_role(&admin(), &person, PersonRole::Admin)
                .await,
        )
        .unwrap();
    }
    allowed(tenant.remove_member(&admin(), &person).await).unwrap();

    let history = allowed(tenant.history(&admin(), None).await);
    let latest: Vec<Value> = history.entries[..3]
        .iter()
        .map(|entry| json!({ "actor": entry.actor, "change": entry.change }))
        .collect();
    let by_admin = json!({ "_tag": "Person", "user": "user_admin" });
    let person = person.as_str();
    assert_eq!(
        json!(latest),
        json!([
            {
                "actor": by_admin,
                "change": { "_tag": "MemberRemoved", "member": { "person": person, "email": email, "role": "admin" } },
            },
            {
                "actor": by_admin,
                "change": {
                    "_tag": "MemberRoleChanged",
                    "person": person,
                    "email": email,
                    "before": "member",
                    "after": "admin",
                },
            },
            {
                "actor": by_admin,
                "change": { "_tag": "MemberAdded", "member": { "person": person, "email": email, "role": "member" } },
            },
        ])
    );
}

// keys

#[tokio::test]
async fn lists_keys_without_their_hashes_with_each_ones_app_and_last_use() {
    let access = access().await;
    let tenant = access.org.tenant();
    allowed(tenant.define_app(&admin(), &nudge()).await);
    create_key(&tenant, "nudger", KeyRole::Spender, Some("nudge"), None).await;
    access.org.clock.set(october() + 5_000);
    allowed(tenant.meters(&access.spender).await);
    let last_use = async || {
        allowed(tenant.keys(&member()).await)
            .into_iter()
            .map(|key| (key.id.as_str().to_owned(), json_of(&key.last_used_at)))
            .collect::<Vec<_>>()
    };

    assert_eq!(
        json_of(&allowed(tenant.keys(&member()).await)),
        json!([
            {
                "id": "manager",
                "name": "manager",
                "role": "manager",
                "app": null,
                "environment": "production",
                "createdAt": october(),
                "lastUsedAt": null,
            },
            {
                "id": "nudger",
                "name": "nudger",
                "role": "spender",
                "app": "nudge",
                "environment": "production",
                "createdAt": october(),
                "lastUsedAt": null,
            },
            {
                "id": "spender",
                "name": "spender",
                "role": "spender",
                "app": null,
                "environment": "production",
                "createdAt": october(),
                "lastUsedAt": october() + 5_000,
            },
        ])
    );

    // A use is recorded to the minute: one within a minute of the last recorded leaves it.
    access.org.clock.set(october() + 64_999);
    allowed(tenant.meters(&access.spender).await);
    assert_eq!(
        last_use().await[2],
        ("spender".to_owned(), json!(october() + 5_000))
    );
    // A refused call still counts as a use: the key authenticated it.
    access.org.clock.set(october() + 65_001);
    assert_eq!(
        refusal(tenant.keys(&access.spender).await),
        Err(Refused::Forbidden)
    );
    assert_eq!(
        last_use().await[2],
        ("spender".to_owned(), json!(october() + 65_001))
    );
}

#[tokio::test]
async fn stops_authenticating_a_key_once_it_is_revoked() {
    let access = access().await;
    let tenant = access.org.tenant();
    let spender = decode(json!("spender"));

    assert_eq!(allowed(tenant.revoke_key(&admin(), &spender).await), Ok(()));

    assert_eq!(
        refusal(tenant.meters(&access.spender).await),
        Err(Refused::Unauthenticated)
    );
    assert_matches(
        &allowed(tenant.revoke_key(&admin(), &spender).await),
        &json!({ "Err": { "_tag": "KeyNotFound", "id": "spender" } }),
    );
}

// history

fn key_description(id: &str, role: &str, app: Option<&str>) -> Value {
    json!({ "id": id, "name": id, "role": role, "app": app, "environment": "production" })
}

fn entry(sequence: i64, at: i64, actor: &Value, change: Value) -> Value {
    let mut entry = json!({ "sequence": sequence, "at": at, "actor": actor });
    entry["change"] = change;
    entry
}

#[tokio::test]
async fn records_each_change_newest_first_with_who_made_it() {
    let access = access().await;
    let tenant = access.org.tenant();
    let manager = &access.manager;
    let clock = &access.org.clock;
    clock.set(october() + 1_000);
    allowed(tenant.define_meter(manager, &meter()).await).unwrap();
    allowed(tenant.set_price(manager, &price()).await).unwrap();
    allowed(tenant.define_budget(&admin(), &definition()).await).unwrap();
    clock.set(october() + 2_000);
    let daily = decode(json!("daily"));
    allowed(
        tenant
            .set_budget_limit(manager, &daily, decode(json!(500)))
            .await,
    )
    .unwrap();
    allowed(
        tenant
            .set_budget_status(&admin(), &daily, BudgetStatus::Archived)
            .await,
    )
    .unwrap();
    allowed(
        tenant
            .remove_price(&admin(), &decode(json!("tokens")), decode(json!(october())))
            .await,
    )
    .unwrap();
    allowed(tenant.revoke_key(&admin(), &decode(json!("spender"))).await).unwrap();

    let by_manager = json!({ "_tag": "Key", "key": "manager" });
    let by_admin = json!({ "_tag": "Person", "user": "user_admin" });
    let spender_key = key_description("spender", "spender", None);
    let definition = json_of(&decode::<RecordedBudget>(definition_json()).0);
    let later = october() + 2_000;
    let earlier = october() + 1_000;
    assert_eq!(
        changes(&tenant).await,
        json!([
            entry(
                9,
                later,
                &by_admin,
                json!({ "_tag": "KeyRevoked", "key": spender_key })
            ),
            entry(
                8,
                later,
                &by_admin,
                json!({ "_tag": "PriceRemoved", "price": price_json() })
            ),
            entry(
                7,
                later,
                &by_admin,
                json!({
                    "_tag": "BudgetStatusChanged", "budget": "daily", "before": "active",
                    "after": "archived",
                }),
            ),
            entry(
                6,
                later,
                &by_manager,
                json!({
                    "_tag": "LimitChanged", "budget": "daily", "before": 1000, "after": 500,
                    "unit": "units",
                }),
            ),
            entry(
                5,
                earlier,
                &by_admin,
                json!({ "_tag": "BudgetDefined", "budget": definition })
            ),
            entry(
                4,
                earlier,
                &by_manager,
                json!({ "_tag": "PriceSet", "price": price_json() })
            ),
            entry(
                3,
                earlier,
                &by_manager,
                json!({ "_tag": "MeterDefined", "meter": json_of(&meter()) })
            ),
            entry(
                2,
                october(),
                &by_admin,
                json!({ "_tag": "KeyCreated", "key": spender_key })
            ),
            entry(
                1,
                october(),
                &by_admin,
                json!({ "_tag": "KeyCreated", "key": key_description("manager", "manager", None) }),
            ),
        ])
    );
}

#[tokio::test]
async fn records_an_apps_removal_as_each_of_its_budgets_removals_then_its_own() {
    let access = access().await;
    let tenant = access.org.tenant();
    let manager = &access.manager;
    let mut budget = definition_json();
    budget["app"] = json!("nudge");
    allowed(tenant.define_meter(manager, &meter()).await).unwrap();
    access.org.clock.set(october() + 1_000);
    allowed(tenant.define_app(manager, &nudge()).await);
    allowed(tenant.define_budget(manager, &decode(budget.clone())).await).unwrap();
    create_key(&tenant, "nudger", KeyRole::Spender, Some("nudge"), None).await;
    allowed(tenant.revoke_key(&admin(), &decode(json!("nudger"))).await).unwrap();
    access.org.clock.set(october() + 5_000);

    assert_eq!(
        allowed(tenant.remove_app(&admin(), &nudge().id).await),
        Ok(())
    );

    let by_admin = json!({ "_tag": "Person", "user": "user_admin" });
    let by_manager = json!({ "_tag": "Key", "key": "manager" });
    let nudger = key_description("nudger", "spender", Some("nudge"));
    let budget = json_of(&decode::<RecordedBudget>(budget).0);
    let latest = changes(&tenant).await;
    assert_eq!(
        json!(latest.as_array().unwrap()[..6]),
        json!([
            entry(
                9,
                october() + 5_000,
                &by_admin,
                json!({ "_tag": "AppRemoved", "app": { "id": "nudge" } })
            ),
            entry(
                8,
                october() + 5_000,
                &by_admin,
                json!({ "_tag": "BudgetRemoved", "budget": budget })
            ),
            entry(
                7,
                october() + 1_000,
                &by_admin,
                json!({ "_tag": "KeyRevoked", "key": nudger })
            ),
            entry(
                6,
                october() + 1_000,
                &by_admin,
                json!({ "_tag": "KeyCreated", "key": nudger })
            ),
            entry(
                5,
                october() + 1_000,
                &by_manager,
                json!({ "_tag": "BudgetDefined", "budget": budget })
            ),
            entry(
                4,
                october() + 1_000,
                &by_manager,
                json!({ "_tag": "AppDefined", "app": { "id": "nudge" } })
            ),
        ])
    );
}

#[tokio::test]
async fn records_a_meters_removal_as_each_of_its_budgets_removals_then_its_prices_then_its_own() {
    let access = access().await;
    let tenant = access.org.tenant();
    let manager = &access.manager;
    let budget = |id: &str| {
        let mut budget = definition_json();
        budget["id"] = json!(id);
        budget
    };
    let mut later = price_json();
    later["startsAt"] = json!(october() + 1_000);
    later["microdollars"] = json!(1);
    allowed(tenant.define_meter(manager, &meter()).await).unwrap();
    for id in ["weekly", "daily"] {
        allowed(tenant.define_budget(manager, &decode(budget(id))).await).unwrap();
    }
    allowed(tenant.set_price(manager, &decode(later.clone())).await).unwrap();
    allowed(tenant.set_price(manager, &price()).await).unwrap();
    access.org.clock.set(october() + 5_000);

    assert_eq!(
        allowed(
            tenant
                .remove_meter(&admin(), &decode(json!("tokens")))
                .await
        ),
        Ok(())
    );

    let by_admin = json!({ "_tag": "Person", "user": "user_admin" });
    let at = october() + 5_000;
    let latest = changes(&tenant).await;
    let removed = |id: &str| json_of(&decode::<RecordedBudget>(budget(id)).0);
    assert_eq!(
        json!(latest.as_array().unwrap()[..5]),
        json!([
            entry(
                12,
                at,
                &by_admin,
                json!({ "_tag": "MeterRemoved", "meter": json_of(&meter()) })
            ),
            entry(
                11,
                at,
                &by_admin,
                json!({ "_tag": "PriceRemoved", "price": later })
            ),
            entry(
                10,
                at,
                &by_admin,
                json!({ "_tag": "PriceRemoved", "price": price_json() })
            ),
            entry(
                9,
                at,
                &by_admin,
                json!({ "_tag": "BudgetRemoved", "budget": removed("weekly") })
            ),
            entry(
                8,
                at,
                &by_admin,
                json!({ "_tag": "BudgetRemoved", "budget": removed("daily") })
            ),
        ])
    );
}

#[tokio::test]
async fn records_nothing_for_a_call_that_changes_nothing_or_that_is_refused() {
    let access = access().await;
    let tenant = access.org.tenant();
    let (manager, spender) = (&access.manager, &access.spender);
    let tokens = decode(json!("tokens"));
    let daily = decode(json!("daily"));
    allowed(tenant.define_meter(manager, &meter()).await).unwrap();
    allowed(tenant.set_price(manager, &price()).await).unwrap();
    allowed(tenant.define_budget(manager, &definition()).await).unwrap();
    allowed(tenant.define_app(manager, &nudge()).await);
    let before = changes(&tenant).await;

    allowed(tenant.define_app(manager, &nudge()).await);
    refusal(tenant.remove_app(spender, &nudge().id).await).unwrap_err();
    allowed(tenant.remove_app(manager, &decode(json!("tuna"))).await).unwrap_err();
    allowed(tenant.define_meter(manager, &meter()).await).unwrap();
    allowed(tenant.set_price(manager, &price()).await).unwrap();
    let mut cheaper = price_json();
    cheaper["microdollars"] = json!(1);
    allowed(tenant.set_price(manager, &decode(cheaper)).await).unwrap_err();
    allowed(
        tenant
            .remove_price(manager, &tokens, decode(json!(october() + 1)))
            .await,
    )
    .unwrap_err();
    allowed(tenant.define_budget(manager, &definition()).await).unwrap();
    allowed(
        tenant
            .set_budget_limit(manager, &daily, decode(json!(1000)))
            .await,
    )
    .unwrap();
    refusal(
        tenant
            .set_budget_status(spender, &daily, BudgetStatus::Frozen)
            .await,
    )
    .unwrap_err();
    allowed(
        tenant
            .set_budget_status(manager, &daily, BudgetStatus::Active)
            .await,
    )
    .unwrap();
    allowed(
        tenant
            .set_budget_limit(manager, &decode(json!("weekly")), decode(json!(5)))
            .await,
    )
    .unwrap_err();
    refusal(tenant.remove_meter(spender, &tokens).await).unwrap_err();
    allowed(tenant.remove_meter(manager, &decode(json!("calls"))).await).unwrap_err();
    allowed(
        tenant
            .reserve(
                spender,
                &decode(json!({ "id": "r1", "quantities": { "tokens": 1 }, "labels": {} })),
            )
            .await,
    )
    .unwrap();
    allowed(tenant.remove_meter(manager, &tokens).await).unwrap_err();

    assert_eq!(changes(&tenant).await, before);
}

#[tokio::test]
async fn pages_back_through_older_changes() {
    let access = access().await;
    let tenant = access.org.tenant();
    for n in 0..150 {
        let name = format!("k{n}");
        allowed(
            tenant
                .create_key(
                    &admin(),
                    &decode(json!(name)),
                    &hash_of(&name),
                    &decode(json!({ "name": name, "role": "spender" })),
                )
                .await,
        )
        .unwrap();
    }

    let first = allowed(tenant.history(&member(), None).await);
    assert_eq!(first.entries.len(), 100);
    assert_eq!(first.entries[0].sequence, 152);
    assert_eq!(first.next, Some(53));

    let second = allowed(
        tenant
            .history(&member(), first.next.map(|next| decode(json!(next))))
            .await,
    );
    assert_eq!(
        second
            .entries
            .iter()
            .map(|entry| entry.sequence)
            .collect::<Vec<_>>(),
        (1..=52).rev().collect::<Vec<_>>()
    );
    assert_eq!(second.next, None);
}

// Postgres

/// History moved from Cloudflare as it was written, before apps and environments, so it reads so.
#[tokio::test]
async fn reads_keys_budgets_and_limits_recorded_in_older_shapes_as_they_read_today() {
    let org = Org::new(october()).await;
    let tenant = org.tenant();
    let actor = json!({ "_tag": "Person", "user": "user_admin" });
    // Each with no `app`, and no `environment`.
    let changes_before_apps = [
        json!({ "_tag": "KeyCreated", "key": { "id": "old", "name": "old", "role": "spender" } }),
        json!({
            "_tag": "BudgetDefined",
            "budget": {
                "id": "daily",
                "meter": "tokens",
                "limit": 1000,
                "labels": {},
                "splitBy": [],
                "window": { "length": { "_tag": "Months", "count": 1 }, "anchor": null },
            },
        }),
        // And before budgets could be in micro-dollars: one `meter`, and a limit with no unit.
        json!({ "_tag": "LimitChanged", "budget": "daily", "before": 1000, "after": 500 }),
    ];
    for (sequence, change) in (1_i64..).zip(changes_before_apps) {
        sqlx::query(
            "INSERT INTO changes (tenant_id, sequence, at, actor, change) VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(org.id.as_str())
        .bind(sequence)
        .bind(october())
        .bind(Json(&actor))
        .bind(Json(change))
        .execute(&org.database.pool)
        .await
        .unwrap();
    }

    assert_matches(
        &changes(&tenant).await,
        &json!([
            { "change": { "_tag": "LimitChanged", "budget": "daily", "unit": "units" } },
            { "change": { "_tag": "BudgetDefined", "budget": {
                "id": "daily", "meters": ["tokens"], "unit": "units", "app": null, "environment": null,
            } } },
            { "change": { "_tag": "KeyCreated", "key": { "id": "old", "app": null, "environment": "production" } } },
        ]),
    );
}
