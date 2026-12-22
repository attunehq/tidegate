//! The tenant and account endpoints over HTTP, through the real router, over a database of the
//! test's own. The ledger's semantics and the access table are the store's
//! tests' (`store_ledger`, `store_access`); these prove the endpoints reach them and answer as
//! the contract says: each success's status and body, each declared error's envelope and status,
//! and the refusals.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use serde_json::{Value, json};
use tidegate_domain::credentials::sha256_hex;
use tidegate_domain::google::IdentityProvider;
use tidegate_domain::ids::TenantId;
use tidegate_domain::model::SignInProvider;
use tidegate_domain::policy::{Joining, ProviderAccount, SignInPolicy, Unmatched};
use tidegate_domain::rules::spend::MAX_REPORT_BYTES;
use tidegate_domain::site::Origin;
use tidegate_server::deployment::BoxFuture;
use tidegate_server::log::Log;
use tidegate_server::mail::{MailError, Mailer, Outgoing, RawMailer, send_due_mail};
use tidegate_server::outside::Outside;
use tidegate_server::{AppState, router};
use tidegate_store::accounts::{GrantRequest, SignIn};
use tidegate_store::admission::Admission;
use tidegate_store::clock::Clock;
use tidegate_store::outbox::Retry;
use tidegate_store::pool::{self, DatabaseConfig};

use crate::server_support::{Answer, Lines, send, state_with};
use crate::store_admission::{SAM, TestPolicy};
use crate::store_ledger_fixture::{
    DAY, HOUR, LABEL_KEYS_BYTES, LABEL_KEYS_OF_ITS_OWN, TestClock, admin_id, assert_matches, at,
    decode, make_reservations, member_id, new_organization, october,
};
use crate::support::{TestDatabase, largest_spend_filter, own_price};

/// A day-long window, repeating from the epoch.
fn daily() -> Value {
    json!({ "length": { "_tag": "Duration", "milliseconds": DAY }, "anchor": 0 })
}

/// The server over a database of the test's own, holding an organization with the admin and the
/// member, each signed in, on a clock the test sets.
struct Api {
    database: TestDatabase,
    state: AppState,
    app: Router,
    tenant: String,
    clock: TestClock,
    /// The admin's session token.
    admin: String,
    /// The member's session token.
    member: String,
}

impl Api {
    async fn new() -> Self {
        Self::with_admission(None).await
    }

    /// The server, under `admission` if given, and the community's policy if not.
    async fn with_admission(admission: Option<Arc<dyn Admission>>) -> Self {
        Self::build(admission, None).await
    }

    /// The server, sending mail with `mailer`, logging to the [`Lines`] it answers too.
    async fn with_mail(mailer: Option<Mailer>) -> (Self, Lines) {
        let lines = Lines::default();
        let api = Self::build(None, Some((mailer, lines.clone()))).await;
        (api, lines)
    }

    async fn build(
        admission: Option<Arc<dyn Admission>>,
        mail: Option<(Option<Mailer>, Lines)>,
    ) -> Self {
        let database = TestDatabase::new().await;
        let clock = TestClock::default();
        clock.set(october());
        let state = AppState::new(
            database.pool.clone(),
            Duration::from_secs(30),
            Clock::new(clock.clone()),
            Origin::parse("http://127.0.0.1:8080").unwrap(),
            IdentityProvider::google("test.apps.googleusercontent.com".to_owned(), "x".to_owned()),
            Outside::new(reqwest::Client::builder().build().unwrap()),
            None,
        );
        let state = match admission {
            Some(admission) => state.with_admission(admission),
            None => state,
        };
        let state = match mail {
            Some((mailer, lines)) => state
                .with_mail(mailer)
                .with_log(Log::new(lines, Clock::new(clock.clone()))),
            None => state,
        };
        let tenant = new_organization(&database.pool).await.as_str().to_owned();
        let mut api = Self {
            app: router(state.clone()),
            database,
            state,
            tenant,
            clock,
            admin: String::new(),
            member: String::new(),
        };
        api.admin = api.sign_in("admin@example.test").await;
        api.member = api.sign_in("member@example.test").await;
        api
    }

    /// A session for the person with `email`, as signing in with Google starts one.
    async fn sign_in(&self, email: &str) -> String {
        let account = ProviderAccount {
            provider: SignInProvider::Google,
            subject: format!("google-{email}"),
            email: email.to_owned(),
            name: None,
            hosted_domain: Some("example.test".to_owned()),
        };
        match self
            .state
            .accounts
            .sign_in(&account, self.state.sign_in_policy.as_ref())
            .await
            .unwrap()
        {
            SignIn::SignedIn { token, .. } => token.expose().to_owned(),
            refused @ (SignIn::NotInvited { .. }
            | SignIn::EmailHeld { .. }
            | SignIn::EmailNotProven { .. }
            | SignIn::NotAdmitted { .. }) => panic!("not let in: {refused:?}"),
        }
    }

    /// A request to `uri`, bearing `token` if given, with `body` as JSON if given.
    async fn request(
        &self,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> Answer {
        let bearer = token.map(|token| format!("Bearer {token}"));
        let mut headers = Vec::new();
        if let Some(bearer) = &bearer {
            headers.push(("authorization", bearer.as_str()));
        }
        let body = match body {
            Some(body) => {
                headers.push(("content-type", "application/json"));
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        send(&self.app, method, uri, &headers, body).await
    }

    /// A request to the organization's `path`, such as `/meters`, bearing `token`.
    async fn call(&self, method: &str, path: &str, token: &str, body: Option<Value>) -> Answer {
        let uri = format!("/tenants/{}{path}", self.tenant);
        self.request(method, &uri, Some(token), body).await
    }

    async fn get(&self, path: &str, token: &str) -> Answer {
        self.call("GET", path, token, None).await
    }

    async fn post(&self, path: &str, token: &str, body: Value) -> Answer {
        self.call("POST", path, token, Some(body)).await
    }

    async fn put(&self, path: &str, token: &str, body: Value) -> Answer {
        self.call("PUT", path, token, Some(body)).await
    }

    async fn delete(&self, path: &str, token: &str) -> Answer {
        self.call("DELETE", path, token, None).await
    }

    /// Creates a key as the admin; returns its secret and id.
    async fn key(&self, name: &str, role: &str, app: Option<&str>, environment: &str) -> Key {
        let created = created(
            &self
                .post(
                    "/keys",
                    &self.admin,
                    json!({ "name": name, "role": role, "app": app, "environment": environment }),
                )
                .await,
        );
        Key {
            secret: created["secret"].as_str().unwrap().to_owned(),
            id: created["key"]["id"].as_str().unwrap().to_owned(),
        }
    }

    /// Defines the `tokens` meter, as the admin.
    async fn define_tokens(&self) {
        ok(&self
            .post(
                "/meters",
                &self.admin,
                json!({ "id": "tokens", "vendor": "openai", "vendorMeter": "tokens" }),
            )
            .await);
    }

    /// Reserves `tokens` of the `tokens` meter as `id`, bearing `secret`.
    async fn reserve(&self, secret: &str, id: &str, tokens: u64) -> Answer {
        self.post(
            "/reservations",
            secret,
            json!({ "id": id, "quantities": { "tokens": tokens }, "labels": {} }),
        )
        .await
    }

    /// The history's changes and who made them, newest first, as the member reads them.
    async fn history(&self) -> Vec<(String, Value)> {
        ok(&self.get("/history", &self.member).await)["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                (
                    entry["change"]["_tag"].as_str().unwrap().to_owned(),
                    entry["actor"].clone(),
                )
            })
            .collect()
    }
}

/// A key the admin created.
struct Key {
    secret: String,
    id: String,
}

/// The body of a 200, as JSON.
#[track_caller]
fn ok(answer: &Answer) -> Value {
    assert_eq!(answer.status.as_u16(), 200, "the status of {answer:?}");
    assert_eq!(answer.header("content-type"), "application/json");
    answer.json()
}

/// The body of a 201, as JSON.
#[track_caller]
fn created(answer: &Answer) -> Value {
    assert_eq!(answer.status.as_u16(), 201, "the status of {answer:?}");
    answer.json()
}

/// Asserts the answer is 204, with no body.
#[track_caller]
fn no_content(answer: &Answer) {
    assert_eq!(answer.status.as_u16(), 204, "the status of {answer:?}");
    assert_eq!(answer.body, "", "a 204 has no body");
}

/// Asserts the answer is the domain error `tag` with `status` and these fields.
#[track_caller]
fn refused(answer: &Answer, status: u16, tag: &str, fields: &Value) {
    answer.envelope(status, tag);
    assert_matches(&answer.json(), fields);
}

/// The person who made a change, as the history records them.
fn person(user: &str) -> Value {
    json!({ "_tag": "Person", "user": user })
}

/// The key that made a change, as the history records it.
fn key_actor(id: &str) -> Value {
    json!({ "_tag": "Key", "key": id })
}

#[tokio::test]
async fn runs_a_tenant_s_keys_meters_prices_budgets_and_spend() {
    let api = Api::new().await;

    // An admin creates a key for each service; each secret is shown once, and only its hash is
    // kept.
    let manager = api.key("deploy", "manager", None, "production").await;
    // A moment later, so the keys list oldest first in a known order (keys made at the same
    // moment list by their random ids); the rest happens back at October 1.
    api.clock.set(october() + 1);
    let spender = api.key("summarizer", "spender", None, "production").await;
    api.clock.set(october());
    let secret = spender.secret.strip_prefix("tg_").unwrap();
    assert_eq!(secret.len(), 43, "{}", spender.secret);
    assert!(
        secret
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
        "{}",
        spender.secret
    );
    let stored: Vec<String> =
        sqlx::query_scalar("SELECT hash FROM api_keys WHERE tenant_id = $1 ORDER BY name")
            .bind(&api.tenant)
            .fetch_all(&api.database.pool)
            .await
            .unwrap();
    assert_eq!(
        stored,
        [sha256_hex(&manager.secret), sha256_hex(&spender.secret)]
    );

    // A manager key defines what to limit.
    let meter = json!({ "id": "tokens", "vendor": "openai", "vendorMeter": "tokens" });
    assert_eq!(
        ok(&api.post("/meters", &manager.secret, meter.clone()).await),
        meter
    );
    // $2.50 per million tokens, from the start; a price set by mistake is removed.
    let price = json!({ "meter": "tokens", "startsAt": 0, "microdollars": 2_500_000, "units": 1_000_000, "tiers": null });
    assert_eq!(
        ok(&api.post("/prices", &manager.secret, price.clone()).await),
        price
    );
    let mistake = at("2100-01-01T00:00:00Z");
    ok(&api
        .post(
            "/prices",
            &api.admin,
            json!({ "meter": "tokens", "startsAt": mistake, "microdollars": 1, "units": 1 }),
        )
        .await);
    no_content(
        &api.delete(&format!("/prices/tokens/{mistake}"), &api.admin)
            .await,
    );
    assert_eq!(
        ok(&api.get("/prices", &api.member).await),
        json!([own_price(&price)])
    );
    let definition = json!({
        "id": "daily",
        "name": "daily",
        "meters": ["tokens"],
        "unit": "units",
        "limit": 1000,
        "app": null,
        "environment": null,
        "labels": {},
        "splitBy": [],
        "window": daily(),
    });
    let defined = ok(&api
        .post("/budgets", &manager.secret, definition.clone())
        .await);
    assert_eq!(defined["definition"], definition);
    assert_eq!(defined["spend"], json!([]));

    // A spender key reserves and settles; a denial names the budget.
    assert_matches(
        &ok(&api.reserve(&spender.secret, "r1", 600).await),
        &json!({ "id": "r1", "reservedAt": october() }),
    );
    refused(
        &api.reserve(&spender.secret, "r2", 500).await,
        429,
        "Denied",
        &json!({ "budget": "daily", "split": {}, "limit": 1000, "spent": 600, "requested": 500 }),
    );
    assert_matches(
        &ok(&api
            .post(
                "/settlements",
                &spender.secret,
                json!({ "id": "r1", "quantities": { "tokens": 300 } }),
            )
            .await),
        &json!({ "id": "r1", "settledAt": october() }),
    );
    ok(&api.reserve(&spender.secret, "r2", 500).await);

    // A spender key can't define, and a member only reads.
    api.put(
        "/budgets/daily/status",
        &spender.secret,
        json!({ "status": "frozen" }),
    )
    .await
    .envelope(403, "Forbidden");
    let budgets = ok(&api.get("/budgets", &api.member).await);
    assert_eq!(budgets[0]["limitMicrodollars"], 2500);
    assert_eq!(
        budgets[0]["spend"],
        json!([{ "split": {}, "quantity": 800, "microdollars": 2000, "unpriced": 0 }])
    );
    // The same spend, added up by app over any range: here, one period to an hour from now.
    assert_eq!(
        ok(&api
            .post(
                "/spend",
                &api.member,
                json!({
                    "boundaries": [0, october() + HOUR],
                    "filter": {},
                    "groupBy": [{ "_tag": "App" }],
                }),
            )
            .await),
        json!({
            "keptSince": null,
            "rows": [{
                "group": [null],
                "period": 0,
                "meter": "tokens",
                "quantity": 800,
                "microdollars": 2000,
                "unpriced": 0,
            }],
            "labelKeys": [],
        })
    );
    api.post(
        "/keys",
        &api.member,
        json!({ "name": "mine", "role": "manager", "app": null, "environment": "production" }),
    )
    .await
    .envelope(403, "Forbidden");
    let keys = api.get("/keys", &api.member).await;
    let listed: Vec<(String, String)> = ok(&keys)
        .as_array()
        .unwrap()
        .iter()
        .map(|key| {
            (
                key["name"].as_str().unwrap().to_owned(),
                key["role"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            ("deploy".to_owned(), "manager".to_owned()),
            ("summarizer".to_owned(), "spender".to_owned())
        ]
    );
    assert!(!keys.body.contains(&spender.secret));
    assert!(!keys.body.contains(&sha256_hex(&spender.secret)));

    // A revoked key authenticates nothing.
    no_content(
        &api.delete(&format!("/keys/{}", spender.id), &api.admin)
            .await,
    );
    let revoked = api.reserve(&spender.secret, "r3", 1).await;
    revoked.envelope(401, "Unauthorized");
    assert_eq!(revoked.header("www-authenticate"), "Bearer");

    // Every change is in the history, newest first, with who made it.
    let admin = person("user_admin");
    let by_manager = key_actor(&manager.id);
    assert_eq!(
        api.history().await,
        [
            ("KeyRevoked".to_owned(), admin.clone()),
            ("BudgetDefined".to_owned(), by_manager.clone()),
            ("PriceRemoved".to_owned(), admin.clone()),
            ("PriceSet".to_owned(), admin.clone()),
            ("PriceSet".to_owned(), by_manager.clone()),
            ("MeterDefined".to_owned(), by_manager),
            ("KeyCreated".to_owned(), admin.clone()),
            ("KeyCreated".to_owned(), admin),
        ]
    );
    assert_eq!(
        ok(&api.get("/history", &api.member).await)["next"],
        json!(null)
    );
}

#[tokio::test]
async fn reports_spend_for_the_largest_filter_a_query_may_carry() {
    let api = Api::new().await;
    let query = json!({
        "boundaries": [0, HOUR],
        "filter": largest_spend_filter(),
        "groupBy": [],
    });
    let report = ok(&api.post("/spend", &api.member, query).await);
    assert_eq!(report["rows"], json!([]));
}

#[tokio::test]
async fn removes_a_meter_with_its_budgets_and_prices_but_not_one_a_reservation_charged() {
    let api = Api::new().await;
    let manager = api.key("deploy", "manager", None, "production").await;
    for id in ["tokens", "calls"] {
        ok(&api
            .post(
                "/meters",
                &manager.secret,
                json!({ "id": id, "vendor": "openai", "vendorMeter": id }),
            )
            .await);
    }
    ok(&api
        .post(
            "/prices",
            &manager.secret,
            json!({ "meter": "tokens", "startsAt": 0, "microdollars": 1, "units": 1 }),
        )
        .await);
    ok(&api
        .post(
            "/budgets",
            &manager.secret,
            json!({
                "id": "daily", "meters": ["tokens"], "unit": "units", "limit": 1000, "labels": {}, "splitBy": [],
                "window": daily(),
            }),
        )
        .await);
    ok(&api
        .post(
            "/reservations",
            &manager.secret,
            json!({ "id": "r1", "quantities": { "calls": 1 }, "labels": {} }),
        )
        .await);

    // A member only reads; a meter a reservation charged stays, and says why.
    api.delete("/meters/tokens", &api.member)
        .await
        .envelope(403, "Forbidden");
    refused(
        &api.delete("/meters/calls", &api.admin).await,
        409,
        "MeterHasSpend",
        &json!({ "id": "calls" }),
    );

    no_content(&api.delete("/meters/tokens", &api.admin).await);
    refused(
        &api.delete("/meters/tokens", &api.admin).await,
        404,
        "MeterNotFound",
        &json!({ "id": "tokens" }),
    );
    assert_eq!(
        ok(&api.get("/meters", &api.member).await),
        json!([{ "id": "calls", "vendor": "openai", "vendorMeter": "calls" }])
    );
    assert_eq!(ok(&api.get("/budgets", &api.member).await), json!([]));
    assert_eq!(ok(&api.get("/prices", &api.member).await), json!([]));
    let changes: Vec<String> = api
        .history()
        .await
        .into_iter()
        .take(3)
        .map(|(change, _)| change)
        .collect();
    assert_eq!(changes, ["MeterRemoved", "PriceRemoved", "BudgetRemoved"]);
}

#[tokio::test]
async fn attributes_each_reservation_to_its_key_s_app_for_that_app_s_budgets() {
    let api = Api::new().await;
    api.define_tokens().await;

    // A key or a budget can't be for an app until the app is defined.
    let for_nudge = json!({ "name": "nudge-api", "role": "spender", "app": "nudge", "environment": "production" });
    refused(
        &api.post("/keys", &api.admin, for_nudge.clone()).await,
        422,
        "UnknownApp",
        &json!({ "app": "nudge" }),
    );
    assert_eq!(
        ok(&api
            .post("/apps", &api.admin, json!({ "id": "nudge" }))
            .await),
        json!({ "id": "nudge" })
    );
    let nudge = created(&api.post("/keys", &api.admin, for_nudge).await);
    assert_eq!(nudge["key"]["app"], "nudge");
    let nudge = nudge["secret"].as_str().unwrap().to_owned();
    ok(&api
        .post(
            "/budgets",
            &api.admin,
            json!({
                "id": "nudge-daily", "meters": ["tokens"], "unit": "units", "limit": 100, "app": "nudge",
                "environment": null, "labels": {}, "splitBy": [], "window": daily(),
            }),
        )
        .await);
    // A request that names no app, as every request did before apps, is the organization's,
    // and one that names no environment is for every environment, or a key in production. And
    // one with a single `meter`, as clients defined budgets before they could be in
    // micro-dollars, is that meter's, in its units.
    assert_matches(
        &ok(&api
            .post(
                "/budgets",
                &api.admin,
                json!({
                    "id": "daily", "meter": "tokens", "limit": 1000, "labels": {}, "splitBy": [],
                    "window": daily(),
                }),
            )
            .await),
        &json!({ "definition": {
            "id": "daily", "meters": ["tokens"], "unit": "units", "app": null, "environment": null,
        } }),
    );
    let organization = created(
        &api.post(
            "/keys",
            &api.admin,
            json!({ "name": "batch", "role": "spender" }),
        )
        .await,
    );
    assert_matches(
        &organization,
        &json!({ "key": { "name": "batch", "app": null, "environment": "production" } }),
    );
    let organization = organization["secret"].as_str().unwrap().to_owned();

    ok(&api.reserve(&nudge, "r1", 80).await);
    ok(&api.reserve(&organization, "r2", 500).await);
    refused(
        &api.reserve(&nudge, "r3", 21).await,
        429,
        "Denied",
        &json!({ "budget": "nudge-daily", "spent": 80 }),
    );
    let spent: Vec<(String, Value)> = ok(&api.get("/budgets", &api.admin).await)
        .as_array()
        .unwrap()
        .iter()
        .map(|budget| {
            (
                budget["definition"]["id"].as_str().unwrap().to_owned(),
                budget["spend"][0]["quantity"].clone(),
            )
        })
        .collect();
    assert_eq!(
        spent,
        [
            ("daily".to_owned(), json!(580)),
            ("nudge-daily".to_owned(), json!(80))
        ]
    );

    // An app with a key, or with spend, stays, and says why.
    assert_eq!(
        ok(&api.get("/apps", &api.member).await),
        json!([{ "id": "nudge" }])
    );
    refused(
        &api.delete("/apps/nudge", &api.admin).await,
        409,
        "AppHasSpend",
        &json!({ "id": "nudge" }),
    );
}

#[tokio::test]
async fn keeps_each_environment_s_spend_apart_for_its_budgets_and_in_reports() {
    let api = Api::new().await;
    api.define_tokens().await;
    let production = api.key("api", "spender", None, "production").await;
    let staging = created(
        &api.post(
            "/keys",
            &api.admin,
            json!({ "name": "api-staging", "role": "spender", "app": null, "environment": "staging" }),
        )
        .await,
    );
    assert_eq!(staging["key"]["environment"], "staging");
    let staging = staging["secret"].as_str().unwrap().to_owned();
    ok(&api
        .post(
            "/budgets",
            &api.admin,
            json!({
                "id": "staging-daily", "meters": ["tokens"], "unit": "units", "limit": 100, "app": null,
                "environment": "staging", "labels": {}, "splitBy": [], "window": daily(),
            }),
        )
        .await);

    ok(&api.reserve(&staging, "s1", 90).await);
    // Production spends past what staging's budget allows; staging's own call is refused.
    ok(&api.reserve(&production.secret, "p1", 500).await);
    refused(
        &api.reserve(&staging, "s2", 11).await,
        429,
        "Denied",
        &json!({ "budget": "staging-daily", "spent": 90 }),
    );

    assert_eq!(
        ok(&api.get("/environments", &api.admin).await),
        json!(["production", "staging"])
    );
    let now = october();
    let report = ok(&api
        .post(
            "/spend",
            &api.admin,
            json!({
                "boundaries": [now - 60_000, now + 60_000],
                "filter": { "environments": ["staging"] },
                "groupBy": [{ "_tag": "Environment" }],
            }),
        )
        .await);
    assert_matches(
        &report["rows"],
        &json!([{ "group": ["staging"], "quantity": 90 }]),
    );
}

#[tokio::test]
async fn refuses_a_caller_with_no_credential_for_the_tenant() {
    let api = Api::new().await;
    let pool = &api.database.pool;
    sqlx::query("INSERT INTO people (id, email, created_at) VALUES ('user_outsider', $1, 0)")
        .bind("outsider@example.test")
        .execute(pool)
        .await
        .unwrap();
    let outsider = api.sign_in("outsider@example.test").await;
    let signed_out = api.sign_in("member@example.test").await;
    api.state.accounts.sign_out(&signed_out).await.unwrap();
    let client = api
        .state
        .accounts
        .register_client("Test agent", &["http://localhost/callback".to_owned()])
        .await
        .unwrap();
    let agent = api
        .state
        .accounts
        .grant(&GrantRequest {
            client: client.id,
            tenant: decode(Value::from(api.tenant.clone())),
            person: admin_id(),
        })
        .await
        .unwrap()
        .unwrap();
    // A key of another organization is not one of this one's.
    let elsewhere = {
        let other = new_organization(pool).await;
        let created = created(
            &api.request(
                "POST",
                &format!("/tenants/{}/keys", other.as_str()),
                Some(&api.admin),
                Some(json!({ "name": "theirs", "role": "manager" })),
            )
            .await,
        );
        created["secret"].as_str().unwrap().to_owned()
    };

    let unauthenticated = [
        ("no credential", None),
        ("not a token", Some("not-a-token".to_owned())),
        ("a key no one holds", Some(format!("tg_{}", "A".repeat(43)))),
        (
            "a session no one has",
            Some(format!("tgs_{}", "A".repeat(43))),
        ),
        ("a session that ended", Some(signed_out)),
        // An agent's token is for the MCP endpoint only.
        (
            "an agent's token",
            Some(agent.access_token.expose().to_owned()),
        ),
        ("another organization's key", Some(elsewhere.clone())),
    ];
    for (who, token) in unauthenticated {
        let uri = format!("/tenants/{}/meters", api.tenant);
        let answer = api.request("GET", &uri, token.as_deref(), None).await;
        assert_eq!(answer.status.as_u16(), 401, "{who}: {answer:?}");
        answer.envelope(401, "Unauthorized");
        assert_eq!(answer.header("www-authenticate"), "Bearer", "{who}");
    }
    // Someone signed in, but not in this organization.
    api.get("/meters", &outsider)
        .await
        .envelope(403, "Forbidden");

    // No organization has this id: a key is a stranger to it, and so is a person.
    let unknown = "/tenants/org_nosuchorganization/meters";
    api.request("GET", unknown, Some(&elsewhere), None)
        .await
        .envelope(401, "Unauthorized");
    api.request("GET", unknown, Some(&api.admin), None)
        .await
        .envelope(403, "Forbidden");
}

#[tokio::test]
async fn refuses_each_role_the_calls_it_may_not_make() {
    let api = Api::new().await;
    api.define_tokens().await;
    let manager = api.key("deploy", "manager", None, "production").await;
    let spender = api.key("summarizer", "spender", None, "production").await;
    let member_request = json!({ "email": "new@example.test", "role": "member" });

    // A member doing an admin's call, a person reserving, a manager key managing keys or
    // reading the history, and a spender key defining are each forbidden.
    let forbidden = [
        (
            "POST",
            "/members",
            &api.member,
            Some(member_request.clone()),
        ),
        ("DELETE", "/members/user_admin", &api.member, None),
        ("POST", "/apps", &api.member, Some(json!({ "id": "nudge" }))),
        (
            "POST",
            "/reservations",
            &api.admin,
            Some(json!({ "id": "r1", "quantities": { "tokens": 1 }, "labels": {} })),
        ),
        (
            "POST",
            "/keys",
            &manager.secret,
            Some(json!({ "name": "k", "role": "spender" })),
        ),
        ("GET", "/history", &manager.secret, None),
        ("GET", "/members", &spender.secret, None),
        (
            "PUT",
            "/budgets/daily/limit",
            &spender.secret,
            Some(json!({ "limit": 5 })),
        ),
    ];
    for (method, path, token, body) in forbidden {
        let answer = api.call(method, path, token, body).await;
        assert_eq!(answer.status.as_u16(), 403, "{method} {path}: {answer:?}");
        answer.envelope(403, "Forbidden");
    }
    // A role refusal still records the key's use, as the tenant committed it.
    let used: Option<i64> =
        sqlx::query_scalar("SELECT last_used_at FROM api_keys WHERE tenant_id = $1 AND id = $2")
            .bind(&api.tenant)
            .bind(&spender.id)
            .fetch_one(&api.database.pool)
            .await
            .unwrap();
    assert_eq!(used, Some(october()));
}

#[tokio::test]
async fn manages_an_organization_s_members_keeping_an_admin_and_records_each_change() {
    let api = Api::new().await;
    let email = "new@example.test";

    let added = ok(&api
        .post(
            "/members",
            &api.admin,
            json!({ "email": email, "role": "member" }),
        )
        .await);
    assert_matches(
        &added,
        &json!({ "email": email, "name": null, "role": "member" }),
    );
    let person_id = added["person"].as_str().unwrap().to_owned();
    let emails: Vec<Value> = ok(&api.get("/members", &api.member).await)
        .as_array()
        .unwrap()
        .iter()
        .map(|member| member["email"].clone())
        .collect();
    assert_eq!(
        emails,
        [
            json!("admin@example.test"),
            json!("member@example.test"),
            json!(email)
        ]
    );
    refused(
        &api.post(
            "/members",
            &api.admin,
            json!({ "email": email, "role": "admin" }),
        )
        .await,
        409,
        "MemberConflict",
        &json!({ "email": email }),
    );
    api.post(
        "/members",
        &api.member,
        json!({ "email": email, "role": "member" }),
    )
    .await
    .envelope(403, "Forbidden");
    refused(
        &api.delete("/members/user_admin", &api.admin).await,
        409,
        "LastAdmin",
        &json!({ "person": "user_admin" }),
    );
    refused(
        &api.put(
            "/members/user_admin/role",
            &api.admin,
            json!({ "role": "member" }),
        )
        .await,
        409,
        "LastAdmin",
        &json!({ "person": "user_admin" }),
    );

    assert_matches(
        &ok(&api
            .put(
                &format!("/members/{person_id}/role"),
                &api.admin,
                json!({ "role": "admin" }),
            )
            .await),
        &json!({ "person": person_id, "role": "admin" }),
    );
    no_content(
        &api.delete(&format!("/members/{person_id}"), &api.admin)
            .await,
    );
    refused(
        &api.delete(&format!("/members/{person_id}"), &api.admin)
            .await,
        404,
        "MemberNotFound",
        &json!({ "person": person_id }),
    );
    refused(
        &api.put(
            &format!("/members/{person_id}/role"),
            &api.admin,
            json!({ "role": "member" }),
        )
        .await,
        404,
        "MemberNotFound",
        &json!({ "person": person_id }),
    );
    let changes: Vec<String> = api
        .history()
        .await
        .into_iter()
        .map(|(change, _)| change)
        .collect();
    assert_eq!(
        changes,
        ["MemberRemoved", "MemberRoleChanged", "MemberAdded"]
    );
}

#[tokio::test]
async fn reports_what_each_caller_may_do_in_the_organization() {
    let api = Api::new().await;
    let manager = api.key("deploy", "manager", None, "production").await;
    let spender = api.key("summarizer", "spender", None, "production").await;

    for (token, capabilities) in [
        (
            &api.admin,
            json!(["read", "define", "audit", "keys", "members", "leave"]),
        ),
        (&api.member, json!(["read", "audit", "leave"])),
        (&manager.secret, json!(["read", "spend", "define"])),
        (&spender.secret, json!(["read", "spend"])),
    ] {
        assert_eq!(
            ok(&api.get("/access", token).await),
            json!({ "capabilities": capabilities })
        );
    }
    api.get("/access", "tg_unknown")
        .await
        .envelope(401, "Unauthorized");
}

/// A deployment's policy under which an added person joins only once they accept, in its own
/// words.
#[derive(Debug)]
struct NeedsAcceptance;

impl SignInPolicy for NeedsAcceptance {
    fn unmatched(&self, _account: &ProviderAccount) -> Unmatched {
        Unmatched::NotInvited
    }

    fn joining(&self) -> Joining {
        Joining::WhenAccepted
    }

    fn add_member_refusal(&self) -> String {
        "Ask them to accept first.".to_owned()
    }
}

#[tokio::test]
async fn refuses_adding_a_member_when_the_deployments_policy_waits_for_them_to_accept() {
    let mut api = Api::new().await;
    api.state = api
        .state
        .clone()
        .with_sign_in_policy(Arc::new(NeedsAcceptance));
    api.app = router(api.state.clone());
    let people = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM people")
            .fetch_one(&api.database.pool)
            .await
            .unwrap()
    };
    let before = (ok(&api.get("/members", &api.admin).await), people().await);
    let request = json!({ "email": "new@example.test", "role": "member" });

    // An admin is told the policy's own words, and nothing is made: no person, no membership.
    let message = api
        .post("/members", &api.admin, request.clone())
        .await
        .envelope(409, "MembershipNeedsAcceptance");
    assert_eq!(message, "Ask them to accept first.");
    assert_eq!(
        (ok(&api.get("/members", &api.admin).await), people().await),
        before
    );
    // Someone who may not add members is refused for that, before the policy is asked.
    api.post("/members", &api.member, request)
        .await
        .envelope(403, "Forbidden");
    // Nor is the history told of a change.
    let history = ok(&api.get("/history", &api.admin).await);
    assert!(
        !history.to_string().contains("new@example.test"),
        "{history}"
    );
}

#[tokio::test]
async fn lets_a_member_leave_and_records_it_as_their_own_removal() {
    let api = Api::new().await;
    let member = member_id().as_str().to_owned();

    // Removing someone else still needs an admin; removing oneself doesn't.
    api.delete(&format!("/members/{}", admin_id().as_str()), &api.member)
        .await
        .envelope(403, "Forbidden");
    no_content(&api.delete(&format!("/members/{member}"), &api.member).await);
    api.get("/access", &api.member)
        .await
        .envelope(403, "Forbidden");
    let entries = ok(&api.get("/history", &api.admin).await)["entries"].clone();
    assert_matches(
        &entries[0],
        &json!({
            "actor": person(&member),
            "change": {
                "_tag": "MemberRemoved",
                "member": { "person": member, "email": "member@example.test", "role": "member" },
            },
        }),
    );
    // The last admin can't leave.
    refused(
        &api.delete(&format!("/members/{}", admin_id().as_str()), &api.admin)
            .await,
        409,
        "LastAdmin",
        &json!({ "person": admin_id().as_str() }),
    );
}

#[tokio::test]
async fn answers_each_declared_error_with_its_envelope_and_status() {
    let api = Api::new().await;
    let admin = &api.admin;
    api.define_tokens().await;
    ok(&api.post("/apps", admin, json!({ "id": "nudge" })).await);
    created(
        &api.post(
            "/keys",
            admin,
            json!({ "name": "nudge-api", "role": "spender", "app": "nudge" }),
        )
        .await,
    );
    ok(&api
        .post(
            "/prices",
            admin,
            json!({ "meter": "tokens", "startsAt": 0, "microdollars": 1, "units": 1 }),
        )
        .await);
    let budget = json!({
        "id": "daily", "meters": ["tokens"], "unit": "units", "limit": 1000, "labels": {}, "splitBy": [],
        "window": daily(),
    });
    ok(&api.post("/budgets", admin, budget.clone()).await);
    let spender = api.key("summarizer", "spender", None, "production").await;
    ok(&api.reserve(&spender.secret, "r1", 10).await);
    ok(&api
        .post(
            "/settlements",
            &spender.secret,
            json!({ "id": "r1", "quantities": { "tokens": 5 } }),
        )
        .await);

    let mut other_budget = budget.clone();
    other_budget["limit"] = json!(5);
    let mut unknown_meter_budget = budget.clone();
    unknown_meter_budget["id"] = json!("other");
    unknown_meter_budget["meters"] = json!(["calls"]);
    let mut unknown_app_budget = budget.clone();
    unknown_app_budget["id"] = json!("other");
    unknown_app_budget["app"] = json!("absent");
    let cases = [
        (
            "POST",
            "/reservations",
            json!({ "id": "r1", "quantities": { "tokens": 11 }, "labels": {} }),
            409,
            "ReservationConflict",
            json!({ "id": "r1" }),
        ),
        (
            "POST",
            "/reservations",
            json!({ "id": "r2", "quantities": { "calls": 1 }, "labels": {} }),
            422,
            "UnknownMeter",
            json!({ "meter": "calls" }),
        ),
        (
            "POST",
            "/settlements",
            json!({ "id": "nope", "quantities": { "tokens": 1 } }),
            404,
            "ReservationNotFound",
            json!({ "id": "nope" }),
        ),
        (
            "POST",
            "/settlements",
            json!({ "id": "r1", "quantities": { "calls": 1 } }),
            422,
            "MetersMismatch",
            json!({ "id": "r1" }),
        ),
        (
            "POST",
            "/settlements",
            json!({ "id": "r1", "quantities": { "tokens": 6 } }),
            409,
            "AlreadySettled",
            json!({ "id": "r1" }),
        ),
    ];
    for (method, path, body, status, tag, fields) in cases {
        let answer = api.call(method, path, &spender.secret, Some(body)).await;
        assert_eq!(answer.status.as_u16(), status, "{tag}: {answer:?}");
        refused(&answer, status, tag, &fields);
    }

    let cases = [
        (
            "DELETE",
            "/apps/absent",
            None,
            404,
            "AppNotFound",
            json!({ "id": "absent" }),
        ),
        (
            "DELETE",
            "/apps/nudge",
            None,
            409,
            "AppHasKeys",
            json!({ "id": "nudge" }),
        ),
        (
            "POST",
            "/meters",
            Some(json!({ "id": "tokens", "vendor": "acme", "vendorMeter": "tokens" })),
            409,
            "MeterConflict",
            json!({ "id": "tokens" }),
        ),
        (
            "DELETE",
            "/meters/absent",
            None,
            404,
            "MeterNotFound",
            json!({ "id": "absent" }),
        ),
        (
            "POST",
            "/prices",
            Some(json!({ "meter": "tokens", "startsAt": 0, "microdollars": 2, "units": 1 })),
            409,
            "PriceConflict",
            json!({ "meter": "tokens", "startsAt": 0 }),
        ),
        (
            "POST",
            "/prices",
            Some(json!({ "meter": "calls", "startsAt": 0, "microdollars": 2, "units": 1 })),
            422,
            "UnknownMeter",
            json!({ "meter": "calls" }),
        ),
        (
            "DELETE",
            "/prices/tokens/7",
            None,
            404,
            "PriceNotFound",
            json!({ "meter": "tokens", "startsAt": 7 }),
        ),
        (
            "GET",
            "/budgets/absent",
            None,
            404,
            "BudgetNotFound",
            json!({ "id": "absent" }),
        ),
        (
            "POST",
            "/budgets",
            Some(other_budget),
            409,
            "BudgetConflict",
            json!({ "id": "daily" }),
        ),
        (
            "POST",
            "/budgets",
            Some(unknown_meter_budget),
            422,
            "UnknownMeter",
            json!({ "meter": "calls" }),
        ),
        (
            "POST",
            "/budgets",
            Some(unknown_app_budget),
            422,
            "UnknownApp",
            json!({ "app": "absent" }),
        ),
        (
            "PUT",
            "/budgets/absent/limit",
            Some(json!({ "limit": 5 })),
            404,
            "BudgetNotFound",
            json!({ "id": "absent" }),
        ),
        (
            "PUT",
            "/budgets/absent/status",
            Some(json!({ "status": "frozen" })),
            404,
            "BudgetNotFound",
            json!({ "id": "absent" }),
        ),
        (
            "DELETE",
            "/keys/absent",
            None,
            404,
            "KeyNotFound",
            json!({ "id": "absent" }),
        ),
    ];
    for (method, path, body, status, tag, fields) in cases {
        let answer = api.call(method, path, admin, body).await;
        assert_eq!(answer.status.as_u16(), status, "{tag}: {answer:?}");
        refused(&answer, status, tag, &fields);
    }
}

#[tokio::test]
async fn reads_and_changes_one_budget_and_pages_back_through_the_history() {
    let api = Api::new().await;
    api.define_tokens().await;
    ok(&api
        .post(
            "/budgets",
            &api.admin,
            json!({
                "id": "daily", "meters": ["tokens"], "unit": "units", "limit": 1000, "labels": {}, "splitBy": [],
                "window": daily(),
            }),
        )
        .await);

    let changed = ok(&api
        .put("/budgets/daily/limit", &api.admin, json!({ "limit": 50 }))
        .await);
    assert_eq!(changed["definition"]["limit"], 50);
    let read = ok(&api.get("/budgets/daily", &api.member).await);
    assert_eq!(read, changed);
    // The limit stands from the next reservation on, even a day later.
    api.clock.advance(DAY);
    let spender = api.key("summarizer", "spender", None, "production").await;
    refused(
        &api.reserve(&spender.secret, "r1", 51).await,
        429,
        "Denied",
        &json!({ "budget": "daily", "limit": 50 }),
    );
    // Frozen, it refuses whatever its spend; archived, it refuses nothing; and it is still
    // listed, with its status, either way.
    let frozen = ok(&api
        .put(
            "/budgets/daily/status",
            &api.admin,
            json!({ "status": "frozen" }),
        )
        .await);
    assert_eq!(frozen["status"], "frozen");
    assert_eq!(frozen["definition"], changed["definition"]);
    refused(
        &api.reserve(&spender.secret, "r2", 1).await,
        429,
        "Denied",
        &json!({ "budget": "daily", "limit": 50, "spent": 0, "requested": 1, "frozen": true }),
    );
    let archived = ok(&api
        .put(
            "/budgets/daily/status",
            &api.admin,
            json!({ "status": "archived" }),
        )
        .await);
    assert_eq!(archived["status"], "archived");
    ok(&api.reserve(&spender.secret, "r3", 51).await);
    assert_eq!(
        ok(&api.get("/budgets", &api.member).await)[0]["status"],
        "archived"
    );
    let history = ok(&api.get("/history", &api.admin).await)["entries"].clone();
    assert_eq!(
        history[0]["change"],
        json!({
            "_tag": "BudgetStatusChanged", "budget": "daily", "before": "frozen",
            "after": "archived",
        })
    );

    // Paging back from the newest entry leaves it out.
    let newest = ok(&api.get("/history", &api.admin).await)["entries"].clone();
    let sequence = newest[0]["sequence"].as_i64().unwrap();
    let older = ok(&api
        .get(&format!("/history?before={sequence}"), &api.admin)
        .await);
    assert_eq!(
        older["entries"].as_array().unwrap()[..],
        newest.as_array().unwrap()[1..]
    );
}

#[tokio::test]
async fn shows_a_person_their_account_and_signs_them_out() {
    let api = Api::new().await;
    let other = new_organization(&api.database.pool).await;
    // Both organizations are named Test, so they come in the order of their ids.
    let mut ids = [api.tenant.clone(), other.as_str().to_owned()];
    ids.sort();

    assert_eq!(
        ok(&api.request("GET", "/account", Some(&api.admin), None).await),
        json!({
            "person": {
                "id": "user_admin",
                "email": "admin@example.test",
                "name": "Ada Admin",
                "providers": ["google"],
            },
            "organizations": [
                { "id": ids[0], "name": "Test", "role": "admin" },
                { "id": ids[1], "name": "Test", "role": "admin" },
            ],
        })
    );

    // A key is never an account.
    let key = api.key("k", "manager", None, "production").await;
    api.request("GET", "/account", Some(&key.secret), None)
        .await
        .envelope(403, "Forbidden");
    api.request("POST", "/account/sign-out", Some(&key.secret), None)
        .await
        .envelope(403, "Forbidden");

    // Signing out ends the session the request carried, and only that one.
    let second = api.sign_in("admin@example.test").await;
    no_content(
        &api.request("POST", "/account/sign-out", Some(&api.admin), None)
            .await,
    );
    api.request("GET", "/account", Some(&api.admin), None)
        .await
        .envelope(401, "Unauthorized");
    ok(&api.request("GET", "/account", Some(&second), None).await);
}

#[tokio::test]
async fn a_token_names_its_caller_to_the_load_gate_from_its_first_good_answer_to_its_first_401() {
    let api = Api::new().await;
    let knows = |token: &str| api.state.load.knows(&sha256_hex(token));

    // A session is looked up before its call runs, whatever then comes of it.
    assert!(!knows(&api.member));
    api.post("/keys", &api.member, json!({}))
        .await
        .envelope(400, "BadRequest");
    assert!(knows(&api.member));
    no_content(
        &api.request("POST", "/account/sign-out", Some(&api.member), None)
            .await,
    );
    api.request("GET", "/account", Some(&api.member), None)
        .await
        .envelope(401, "Unauthorized");
    assert!(!knows(&api.member));

    // A key is looked up as its call runs: one that may not make the call is still a key.
    api.define_tokens().await;
    let spender = api.key("spender", "spender", None, "production").await;
    let idle = api.key("idle", "spender", None, "production").await;
    assert!(!knows(&spender.secret));
    ok(&api.reserve(&spender.secret, "r1", 1).await);
    assert!(knows(&spender.secret));
    api.get("/members", &idle.secret)
        .await
        .envelope(403, "Forbidden");
    assert!(knows(&idle.secret));
    // One refused before it is looked up says nothing.
    let unknown = format!("tg_{}", "b".repeat(43));
    api.post("/reservations", &unknown, json!({}))
        .await
        .envelope(400, "BadRequest");
    assert!(!knows(&unknown));
    api.get("/meters", &unknown)
        .await
        .envelope(401, "Unauthorized");
    assert!(!knows(&unknown));

    no_content(
        &api.delete(&format!("/keys/{}", spender.id), &api.admin)
            .await,
    );
    api.reserve(&spender.secret, "r2", 1)
        .await
        .envelope(401, "Unauthorized");
    assert!(!knows(&spender.secret));

    // A route that takes no bearer token looks at none, and so proves none, though it succeeds.
    let registration = json!({
        "client_name": "Agent",
        "redirect_uris": ["http://127.0.0.1/callback"],
    });
    let registered = api
        .request(
            "POST",
            "/oauth/register",
            Some(&unknown),
            Some(registration),
        )
        .await;
    assert_eq!(registered.status.as_u16(), 201, "{registered:?}");
    assert!(!knows(&unknown));
}

#[tokio::test]
async fn a_tenant_call_that_cant_reach_the_database_is_503_to_retry_after_a_second() {
    // A database that never answers: the pool gives up after its timeout.
    let pool = pool::connect(&DatabaseConfig {
        url: "postgres://tidegate:tidegate@127.0.0.1:1/tidegate".to_owned(),
        pool_size: 1,
        timeout: Duration::from_millis(200),
    })
    .unwrap();
    let (state, lines): (AppState, Lines) = state_with(pool, Duration::from_millis(200), None);
    let app = router(state);
    let key = format!("Bearer tg_{}", "A".repeat(43));
    let answer = send(
        &app,
        "GET",
        "/tenants/org_test/meters",
        &[("authorization", key.as_str())],
        Body::empty(),
    )
    .await;

    // Another connection a second later may answer: the client retries.
    let message = answer.envelope(503, "Unavailable");
    assert!(message.contains("couldn't reach its database"), "{message}");
    assert_eq!(answer.header("retry-after"), "1");
    assert_eq!(answer.json()["code"], "database_unavailable");
    assert_eq!(answer.json()["retryAfter"], 1);
    let line = lines
        .all()
        .into_iter()
        .find(|line| line["message"] == "request")
        .unwrap();
    assert_eq!(line["status"], 503);
    let cause = line["cause"].as_str().unwrap();
    assert!(
        cause.contains("no database connection was free in time"),
        "{cause}"
    );
}

#[tokio::test]
async fn caps_a_vendors_meters_together_in_dollars_and_refuses_what_it_cant_price() {
    let api = Api::new().await;
    for id in ["input", "output", "extra"] {
        ok(&api
            .post(
                "/meters",
                &api.admin,
                json!({ "id": id, "vendor": "anthropic", "vendorMeter": id }),
            )
            .await);
    }
    // $3 per million input tokens and $15 per million output tokens.
    for (meter, microdollars) in [("input", 3_000_000), ("output", 15_000_000)] {
        ok(&api
            .post(
                "/prices",
                &api.admin,
                json!({ "meter": meter, "startsAt": 0, "microdollars": microdollars, "units": 1_000_000 }),
            )
            .await);
    }
    let budget = |meters: Value| {
        json!({
            "id": "anthropic-daily", "meters": meters, "unit": "microdollars",
            // $1.
            "limit": 1_000_000,
            "app": null, "environment": null, "labels": {}, "splitBy": [], "window": daily(),
        })
    };

    // A meter with no price can't be counted in dollars.
    refused(
        &api.post(
            "/budgets",
            &api.admin,
            budget(json!(["input", "output", "extra"])),
        )
        .await,
        422,
        "UnpricedMeter",
        &json!({ "meter": "extra", "budget": "anthropic-daily" }),
    );
    let defined = ok(&api
        .post("/budgets", &api.admin, budget(json!(["output", "input"])))
        .await);
    assert_matches(
        &defined["definition"],
        &json!({ "meters": ["input", "output"], "unit": "microdollars" }),
    );

    let spender = api.key("assistant", "spender", None, "production").await;
    let reserve = async |id: &str, input: u64, output: u64| {
        api.post(
            "/reservations",
            &spender.secret,
            json!({ "id": id, "quantities": { "input": input, "output": output }, "labels": {} }),
        )
        .await
    };
    // 30¢ of input and 60¢ of output.
    assert_matches(
        &ok(&reserve("r1", 100_000, 40_000).await),
        &json!({ "id": "r1" }),
    );
    // 3¢ and 15¢ more is past the dollar, though either alone is not.
    refused(
        &reserve("r2", 10_000, 10_000).await,
        429,
        "Denied",
        &json!({
            "budget": "anthropic-daily", "unit": "microdollars", "limit": 1_000_000,
            "spent": 900_000, "requested": 180_000,
        }),
    );
    assert_eq!(
        ok(&api.get("/budgets", &api.member).await)[0]["spend"],
        json!([{ "split": {}, "quantity": 900_000, "microdollars": 900_000, "unpriced": 0 }])
    );

    // Its meters' first prices stay while it counts them.
    refused(
        &api.delete("/prices/input/0", &api.admin).await,
        409,
        "PriceInUse",
        &json!({ "meter": "input", "startsAt": 0, "budget": "anthropic-daily" }),
    );

    // Its limit is in micro-dollars, and the history says so.
    ok(&api
        .put(
            "/budgets/anthropic-daily/limit",
            &api.admin,
            json!({ "limit": 2_000_000 }),
        )
        .await);
    assert_eq!(
        ok(&api.get("/history", &api.member).await)["entries"][0]["change"],
        json!({
            "_tag": "LimitChanged", "budget": "anthropic-daily", "before": 1_000_000,
            "after": 2_000_000, "unit": "microdollars",
        })
    );
}

#[tokio::test]
async fn reports_a_stand_ins_set_and_the_policys_refusals_with_their_codes() {
    let policy = Arc::new(TestPolicy::new());
    let api = Api::with_admission(Some(policy.clone())).await;
    TestPolicy::install(&api.database.pool, &api.tenant).await;
    let outsider = api.sign_in("outsider@example.test").await;

    // The person standing in sees the set the policy gives them, and their changes are recorded
    // under its label.
    assert_eq!(
        ok(&api.get("/access", &outsider).await),
        json!({ "capabilities": ["read", "define", "audit"] })
    );
    ok(&api.post("/apps", &outsider, json!({ "id": "fix" })).await);
    api.post(
        "/keys",
        &outsider,
        json!({ "name": "k", "role": "spender" }),
    )
    .await
    .envelope(403, "Forbidden");
    let (_, actor) = api.history().await.remove(0);
    assert_eq!(
        actor,
        json!({
            "_tag": "Person",
            "user": "user_outsider",
            "through": { "_tag": "Deployment", "kind": "staff" },
            "label": SAM,
        })
    );

    // Held read-only: changes are refused with the policy's reason and code; reads go on.
    policy.read_only.store(true, Ordering::SeqCst);
    let refused = api.post("/apps", &api.admin, json!({ "id": "web" })).await;
    assert_eq!(
        refused.envelope(403, "NotAdmitted"),
        "This organization is read-only during maintenance."
    );
    assert_eq!(refused.json()["code"], "maintenance");
    ok(&api.get("/apps", &api.member).await);

    // Over capacity: every call is refused with a 503 and when to retry, `/access` too.
    policy.busy.store(true, Ordering::SeqCst);
    for answer in [
        api.get("/apps", &api.member).await,
        api.get("/access", &outsider).await,
    ] {
        assert_eq!(
            answer.envelope(503, "Unavailable"),
            "Too many calls to this organization are in flight."
        );
        assert_eq!(answer.header("retry-after"), "7");
        assert_eq!(answer.json()["code"], "busy");
        assert_eq!(answer.json()["retryAfter"], 7);
    }
    assert_eq!(policy.permits.load(Ordering::SeqCst), 0);
}

// Budget alerts.

/// A mailer that records what it is asked to send, or refuses it while `refusing` is set.
#[derive(Clone, Default)]
struct Recorder {
    sent: Arc<Mutex<Vec<(String, String, String)>>>,
    refusing: Arc<AtomicBool>,
}

impl RawMailer for Recorder {
    fn send<'a>(&'a self, mail: Outgoing<'a>) -> BoxFuture<'a, Result<(), MailError>> {
        Box::pin(async move {
            if self.refusing.load(Ordering::SeqCst) {
                return Err(MailError {
                    summary: "the SMTP server answered with a temporary refusal (421)".to_owned(),
                    detail: format!("421 try {} later", mail.to),
                    retry: Retry::Later,
                });
            }
            self.sent.lock().unwrap().push((
                mail.to.to_owned(),
                mail.subject.to_owned(),
                mail.body.to_owned(),
            ));
            Ok(())
        })
    }
}

impl Recorder {
    fn sent(&self) -> Vec<(String, String, String)> {
        self.sent.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn sets_a_budgets_alerts_and_answers_them_in_its_state() {
    let api = Api::new().await;
    api.define_tokens().await;
    let budget = |id: &str, milliseconds: i64| {
        json!({
            "id": id, "meters": ["tokens"], "unit": "units", "limit": 100, "labels": {},
            "splitBy": [],
            "window": { "length": { "_tag": "Duration", "milliseconds": milliseconds }, "anchor": 0 },
        })
    };
    let daily = ok(&api.post("/budgets", &api.admin, budget("daily", DAY)).await);
    let hourly = ok(&api
        .post("/budgets", &api.admin, budget("hourly", HOUR))
        .await);
    assert_eq!(hourly["alerts"], json!([]));
    assert_eq!(
        daily["alerts"],
        json!([{ "kind": "spent", "percent": 100 }, { "kind": "pace", "percent": 100 }])
    );

    let set = ok(&api
        .put(
            "/budgets/daily/alerts",
            &api.admin,
            json!({ "alerts": [{ "kind": "pace", "percent": 80 }, { "kind": "spent", "percent": 50 }] }),
        )
        .await);

    assert_eq!(
        set["alerts"],
        json!([{ "kind": "spent", "percent": 50 }, { "kind": "pace", "percent": 80 }])
    );
    assert_eq!(set["definition"]["id"], "daily");
    assert_eq!(api.history().await[0].0, "BudgetAlertsChanged");
    let one = json!({ "alerts": [{ "kind": "spent", "percent": 100 }] });
    api.put("/budgets/daily/alerts", &api.member, one.clone())
        .await
        .envelope(403, "Forbidden");
    api.put("/budgets/nope/alerts", &api.admin, one.clone())
        .await
        .envelope(404, "BudgetNotFound");
    api.put("/budgets/hourly/alerts", &api.admin, one)
        .await
        .envelope(422, "AlertsNeedDailyWindows");
    api.put(
        "/budgets/daily/alerts",
        &api.admin,
        json!({ "alerts": [{ "kind": "spent", "percent": 0 }] }),
    )
    .await
    .envelope(400, "BadRequest");
}

#[tokio::test]
async fn a_member_reads_and_sets_only_their_own_alert_setting() {
    let (api, _) = Api::with_mail(Some(Mailer::new(Recorder::default()))).await;
    let before = api.history().await.len();

    let default = ok(&api.get("/alert-preference", &api.member).await);
    let on = ok(&api
        .put("/alert-preference", &api.member, json!({ "setting": true }))
        .await);
    let admin = ok(&api.get("/alert-preference", &api.admin).await);

    assert_eq!(default, json!({ "setting": null, "emailed": false }));
    assert_eq!(on, json!({ "setting": true, "emailed": true }));
    assert_eq!(admin, json!({ "setting": null, "emailed": true }));
    assert_eq!(api.history().await.len(), before);
    api.put("/alert-preference", &api.member, json!({}))
        .await
        .envelope(400, "BadRequest");
    let key = api.key("ci", "manager", None, "production").await;
    api.get("/alert-preference", &key.secret)
        .await
        .envelope(403, "Forbidden");
    // Without mail, no one is mailed, whatever their setting.
    let off = Api::new().await;
    let without = ok(&off
        .put("/alert-preference", &off.member, json!({ "setting": true }))
        .await);
    assert_eq!(without, json!({ "setting": true, "emailed": false }));
}

#[tokio::test]
async fn a_deployment_without_mail_says_so_and_refuses_an_alert_address() {
    let api = Api::new().await;

    let features = ok(&api.request("GET", "/features", None, None).await);

    assert_eq!(
        features,
        json!({ "mail": false, "slack": false, "githubApp": null })
    );
    api.put(
        "/alert-address",
        &api.admin,
        json!({ "address": "alerts@example.test" }),
    )
    .await
    .envelope(409, "MailOff");
}

#[tokio::test]
async fn an_alert_address_is_confirmed_by_the_link_mailed_to_it_and_logs_never_name_it() {
    let recorder = Recorder::default();
    let mailer = Mailer::new(recorder.clone());
    let (api, lines) = Api::with_mail(Some(mailer.clone())).await;
    let address = json!({ "address": "alerts@example.test" });
    assert_eq!(
        ok(&api.request("GET", "/features", None, None).await),
        json!({ "mail": true, "slack": false, "githubApp": null })
    );
    api.put("/alert-address", &api.member, address.clone())
        .await
        .envelope(403, "Forbidden");

    let set = ok(&api.put("/alert-address", &api.admin, address).await);
    // The first try is refused; the sender tries again a minute later.
    recorder.refusing.store(true, Ordering::SeqCst);
    send_due_mail(&api.state, &mailer).await;
    recorder.refusing.store(false, Ordering::SeqCst);
    api.clock.set(october() + 60_000);
    send_due_mail(&api.state, &mailer).await;

    assert_eq!(
        set,
        json!({ "address": "alerts@example.test", "confirmed": false })
    );
    let sent = recorder.sent();
    assert_eq!(sent.len(), 1);
    let (to, subject, body) = &sent[0];
    assert_eq!(to, "alerts@example.test");
    assert_eq!(
        subject,
        "[Tidegate] Confirm alerts@example.test for Test's budget alerts"
    );
    let link = "http://127.0.0.1:8080/confirm-alert-address?token=";
    let start = body.find(link).expect("the link") + link.len();
    let token = body[start..].split_whitespace().next().unwrap();
    let confirm = |token: &str| {
        api.request(
            "POST",
            "/alert-address-confirmations",
            None,
            Some(json!({ "token": token })),
        )
    };
    assert_eq!(
        ok(&confirm(token).await),
        json!({ "organization": "Test", "address": "alerts@example.test" })
    );
    confirm(token).await.envelope(404, "ConfirmationNotFound");
    assert_eq!(
        ok(&api.get("/alert-address", &api.member).await),
        json!({ "address": "alerts@example.test", "confirmed": true })
    );
    let removed = api.delete("/alert-address", &api.admin).await;
    assert_eq!(removed.status.as_u16(), 204);
    assert_eq!(
        ok(&api.get("/alert-address", &api.member).await),
        json!({ "address": null, "confirmed": false })
    );
    let changes: Vec<String> = api
        .history()
        .await
        .into_iter()
        .map(|(tag, _)| tag)
        .collect();
    assert_eq!(changes[..2], ["AlertAddressRemoved", "AlertAddressSet"]);
    // The logs name each mail by its id, kind, and organization, never its address or body.
    let logged: Vec<Value> = lines
        .all()
        .into_iter()
        .filter(|line| line["kind"] == "alert_address_confirmation")
        .collect();
    let messages: Vec<&str> = logged
        .iter()
        .map(|line| line["message"].as_str().unwrap())
        .collect();
    assert_eq!(
        messages,
        ["Sending mail failed; it will be tried again", "Mail sent"]
    );
    assert_eq!(logged[0]["tenant"], api.tenant.as_str());
    assert_eq!(
        logged[0]["error"],
        "the SMTP server answered with a temporary refusal (421)"
    );
    let everything = lines.all().iter().map(Value::to_string).collect::<String>();
    assert!(!everything.contains("alerts@example.test"), "{everything}");
    assert!(!everything.contains(token), "{everything}");
}

// Invitation mail.

#[tokio::test]
async fn adding_a_person_mails_them_and_says_so_and_logs_never_name_them() {
    let recorder = Recorder::default();
    let mailer = Mailer::new(recorder.clone());
    let (api, lines) = Api::with_mail(Some(mailer.clone())).await;
    let unmailed = Api::new().await;
    let request = json!({ "email": "sam@example.test", "role": "admin" });

    let added = ok(&api.post("/members", &api.admin, request.clone()).await);
    let again = ok(&api.post("/members", &api.admin, request.clone()).await);
    let without_mail = ok(&unmailed.post("/members", &unmailed.admin, request).await);
    let declined = ok(&api
        .post(
            "/members",
            &api.admin,
            json!({ "email": "lee@example.test", "role": "member", "mail": false }),
        )
        .await);
    send_due_mail(&api.state, &mailer).await;

    assert_matches(
        &added,
        &json!({ "email": "sam@example.test", "name": null, "role": "admin", "mailed": true }),
    );
    assert_eq!(again["mailed"], false);
    assert_eq!(without_mail["mailed"], false);
    assert_eq!(declined["mailed"], false);
    let sent = recorder.sent();
    assert_eq!(sent.len(), 1);
    let (to, subject, body) = &sent[0];
    assert_eq!(to, "sam@example.test");
    assert_eq!(subject, "[Tidegate] Ada Admin added you to Test");
    assert!(body.contains("\nhttp://127.0.0.1:8080/\n"), "{body}");
    let logged: Vec<Value> = lines
        .all()
        .into_iter()
        .filter(|line| line["kind"] == "invitation")
        .collect();
    assert_eq!(logged.len(), 1);
    assert_eq!(logged[0]["message"], "Mail sent");
    let everything = lines.all().iter().map(Value::to_string).collect::<String>();
    assert!(!everything.contains("sam@example.test"), "{everything}");
}

#[tokio::test]
async fn a_spend_report_too_large_to_answer_is_refused_as_one_to_narrow() {
    let api = Api::new().await;
    let tenant = TenantId::parse(&api.tenant).unwrap();
    ok(&api
        .post(
            "/meters",
            &api.admin,
            json!({ "id": "tokens", "vendor": "acme", "vendorMeter": "tokens" }),
        )
        .await);
    make_reservations(
        &api.database.pool,
        &tenant,
        "tokens",
        october(),
        MAX_REPORT_BYTES / LABEL_KEYS_BYTES + 1,
        LABEL_KEYS_OF_ITS_OWN,
    )
    .await;

    let refused = api
        .post(
            "/spend",
            &api.member,
            json!({ "boundaries": [october(), october() + HOUR] }),
        )
        .await;

    assert_eq!(
        refused.envelope(422, "SpendReportTooLarge"),
        "this report would take more than 32 MiB; shorten its range, use longer periods, filter it, or group it by fewer labels"
    );
    assert_eq!(refused.json()["maxBytes"], MAX_REPORT_BYTES);
}
