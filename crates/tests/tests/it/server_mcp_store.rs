//! The MCP endpoint over the real store, through the router: what `server_mcp`, which covers the
//! protocol and each tool, leaves out. Each tool reaches the tenant as the agent's person, so the
//! same access rules decide it and history records the person; access tokens are looked up,
//! expire, and end with the person's membership; and `spend_report` adds up real spend.

use std::time::Duration;

use axum::Router;
use axum::body::Body;
use serde_json::{Value, json};
use tidegate_domain::access::Caller;
use tidegate_domain::credentials::{ACCESS_LIFETIME_MS, hash_key};
use tidegate_domain::google::IdentityProvider;
use tidegate_domain::ids::{PersonId, TenantId};
use tidegate_domain::model::SignInProvider;
use tidegate_domain::policy::ProviderAccount;
use tidegate_domain::site::Origin;
use tidegate_server::log::Log;
use tidegate_server::{AppState, router};
use tidegate_store::accounts::{GrantRequest, SignIn};
use tidegate_store::clock::Clock;

use crate::server_support::{Answer, Lines, send};
use crate::store_ledger_fixture::{
    HOUR, TestClock, admin, admin_id, allowed, assert_matches, at, decode, member_id,
    new_organization, october,
};
use crate::support::{TestDatabase, own_price};

/// Where the test server is served, which `get_api_endpoint` and the 401's challenge name.
const ORIGIN: &str = "http://127.0.0.1:8080";

/// The revision Tidegate speaks.
const VERSION: &str = "2026-07-28";

/// A server on a database of its own, on a clock the test sets, with one organization in it
/// whose admin is `user_admin` and whose member is `user_member`.
struct Server {
    database: TestDatabase,
    state: AppState,
    app: Router,
    clock: TestClock,
    tenant: TenantId,
}

impl Server {
    /// A new server, its clock at the start of October 2026.
    async fn new() -> Self {
        let database = TestDatabase::new().await;
        let clock = TestClock::default();
        clock.set(october());
        let identity =
            IdentityProvider::google("test.apps.googleusercontent.com".to_owned(), "x".to_owned());
        let state = AppState::new(
            database.pool.clone(),
            Duration::from_secs(30),
            Clock::new(clock.clone()),
            Origin::parse(ORIGIN).unwrap(),
            identity,
            reqwest::Client::builder().build().unwrap(),
            None,
        )
        .with_log(Log::new(Lines::default(), Clock::system()));
        let tenant = new_organization(&database.pool).await;
        Self {
            app: router(state.clone()),
            database,
            state,
            clock,
            tenant,
        }
    }

    /// An access token for an agent `person` let into the organization, as the token endpoint
    /// grants one.
    async fn token(&self, person: &PersonId) -> String {
        let client = self
            .state
            .accounts
            .register_client("Test agent", &["https://agent.example.com/cb".to_owned()])
            .await
            .unwrap();
        let tokens = self
            .state
            .accounts
            .grant(&GrantRequest {
                client: client.id,
                tenant: self.tenant.clone(),
                person: person.clone(),
            })
            .await
            .unwrap()
            .expect("the person is in the organization");
        tokens.access_token.expose().to_owned()
    }

    /// Posts one MCP request, as a 2026-07-28 client sends it, with `token` as its bearer token.
    async fn post(&self, token: Option<&str>, method: &str, params: Value) -> Answer {
        self.post_with(token, method, params, &[]).await
    }

    /// Posts one MCP request with `extra` headers set over a conforming client's.
    async fn post_with(
        &self,
        token: Option<&str>,
        method: &str,
        mut params: Value,
        extra: &[(&str, &str)],
    ) -> Answer {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_owned);
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": VERSION,
            "io.modelcontextprotocol/clientCapabilities": {},
            "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "0" },
        });
        let authorization = token.map(|token| format!("Bearer {token}"));
        let mut headers = vec![
            ("content-type", "application/json"),
            ("accept", "application/json, text/event-stream"),
            ("mcp-protocol-version", VERSION),
            ("mcp-method", method),
        ];
        if let Some(name) = &name {
            headers.push(("mcp-name", name));
        }
        if let Some(authorization) = &authorization {
            headers.push(("authorization", authorization));
        }
        for (header, value) in extra {
            headers.retain(|(name, _)| name != header);
            headers.push((header, value));
        }
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        send(&self.app, "POST", "/mcp", &headers, body.to_string()).await
    }

    /// The JSON-RPC result of a request the server accepted.
    async fn result(&self, token: &str, method: &str, params: Value) -> Value {
        let answer = self.post(Some(token), method, params).await;
        assert_eq!(answer.status, 200, "{answer:?}");
        let body = answer.json();
        assert_eq!(
            (&body["jsonrpc"], &body["id"]),
            (&json!("2.0"), &json!(1)),
            "{body}"
        );
        body.get("result")
            .unwrap_or_else(|| panic!("expected a result: {body}"))
            .clone()
    }

    /// Calls a tool as the agent `token` signs in, returning the tool's result.
    async fn call(&self, token: &str, tool: &str, arguments: Value) -> Value {
        self.result(
            token,
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        )
        .await
    }

    /// Calls a tool that should succeed, returning its structured content, which the text
    /// clients show models must carry too.
    async fn succeeds(&self, token: &str, tool: &str, arguments: Value) -> Value {
        let result = self.call(token, tool, arguments).await;
        assert_eq!(result["isError"], false, "{tool}: {result}");
        let text = result["content"][0]["text"].as_str().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            result["structuredContent"]
        );
        result["structuredContent"].clone()
    }

    /// Calls a tool that should fail as a tool error, returning the error the agent reads.
    async fn fails(&self, token: &str, tool: &str, arguments: Value) -> Value {
        let result = self.call(token, tool, arguments).await;
        assert_eq!(result["isError"], true, "{tool}: {result}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    /// Reserves through the store with the key whose secret is `secret`, at `when`.
    async fn reserve(&self, secret: &str, when: &str, request: Value) {
        self.clock.set(at(when));
        let reserved = allowed(
            self.state
                .tenants
                .get(self.tenant.clone())
                .reserve(&Caller::Key(hash_key(secret)), &decode(request))
                .await,
        );
        assert!(reserved.is_ok(), "{reserved:?}");
    }

    /// Changes `person`'s role, as an admin might on the People page.
    async fn set_role(&self, person: &PersonId, role: &str) {
        sqlx::query("UPDATE memberships SET role = $1 WHERE tenant_id = $2 AND person_id = $3")
            .bind(role)
            .bind(self.tenant.as_str())
            .bind(person.as_str())
            .execute(&self.database.pool)
            .await
            .unwrap();
    }
}

/// The challenge a 401 carries, failing the test if the answer isn't an empty 401.
#[track_caller]
fn challenge(answer: &Answer) -> String {
    assert_eq!(answer.status, 401, "{answer:?}");
    assert_eq!(answer.body, "");
    answer.header("www-authenticate").to_owned()
}

const METADATA: &str =
    "resource_metadata=\"http://127.0.0.1:8080/.well-known/oauth-protected-resource/mcp\"";

/// The challenge for a token that was presented but isn't good.
fn invalid_token() -> String {
    format!(
        "Bearer {METADATA}, error=\"invalid_token\", error_description=\"The access token is not valid for Tidegate's MCP endpoint.\""
    )
}

/// The `tokens` meter every test that spends defines.
fn tokens() -> Value {
    json!({ "id": "tokens", "vendor": "openai", "vendorMeter": "tokens" })
}

/// A monthly budget on `tokens` from the epoch.
fn monthly(id: &str, limit: u64) -> Value {
    json!({
        "id": id, "meters": ["tokens"], "unit": "units", "limit": limit, "labels": {}, "splitBy": ["member"],
        "window": { "length": { "_tag": "Months", "count": 1 }, "anchor": 0 },
    })
}

// Authentication.

#[tokio::test]
async fn without_a_token_tells_the_agent_where_to_sign_in() {
    let server = Server::new().await;
    let answer = server.post(None, "server/discover", json!({})).await;
    assert_eq!(challenge(&answer), format!("Bearer {METADATA}"));
}

#[tokio::test]
async fn refuses_any_token_but_an_agents_and_an_agent_whose_person_left_the_organization() {
    let server = Server::new().await;
    let SignIn::SignedIn { token: session, .. } = server
        .state
        .accounts
        .sign_in(
            &ProviderAccount {
                provider: SignInProvider::Google,
                subject: "google-admin".to_owned(),
                email: "admin@example.test".to_owned(),
                name: None,
                hosted_domain: None,
            },
            server.state.sign_in_policy.as_ref(),
        )
        .await
        .unwrap()
    else {
        panic!("the admin signs in");
    };
    let admin_token = server.token(&admin_id()).await;
    let key = server
        .succeeds(
            &admin_token,
            "create_key",
            json!({ "name": "svc", "role": "manager" }),
        )
        .await;
    let key = key["secret"].as_str().unwrap().to_owned();
    let unknown = format!("tga_{}", "A".repeat(43));

    // A person's session, an API key, and a token Tidegate never issued prove nothing here.
    for token in [session.expose(), key.as_str(), unknown.as_str()] {
        let answer = server.post(Some(token), "tools/list", json!({})).await;
        assert_eq!(challenge(&answer), invalid_token(), "{token}");
    }

    let member = server.token(&member_id()).await;
    assert_eq!(
        server
            .post(Some(&member), "tools/list", json!({}))
            .await
            .status,
        200
    );
    // Removed from the organization, the person's agents are signed out of it.
    let removed = allowed(
        server
            .state
            .tenants
            .get(server.tenant.clone())
            .remove_member(&admin(), &member_id())
            .await,
    );
    assert!(removed.is_ok(), "{removed:?}");
    let answer = server.post(Some(&member), "tools/list", json!({})).await;
    assert_eq!(challenge(&answer), invalid_token());
}

#[tokio::test]
async fn an_access_token_stops_working_when_it_expires() {
    let server = Server::new().await;
    let token = server.token(&member_id()).await;
    server.clock.advance(ACCESS_LIFETIME_MS - 1);
    assert_eq!(
        server
            .post(Some(&token), "tools/list", json!({}))
            .await
            .status,
        200
    );
    server.clock.advance(1);
    let answer = server.post(Some(&token), "tools/list", json!({})).await;
    assert_eq!(challenge(&answer), invalid_token());
}

// The protocol, through the router.

#[tokio::test]
async fn speaks_mcp_2026_07_28_only() {
    let server = Server::new().await;
    let token = server.token(&member_id()).await;

    let discovery = server.result(&token, "server/discover", json!({})).await;
    assert_eq!(discovery["supportedVersions"], json!([VERSION]));
    assert!(
        discovery["capabilities"]["tools"].is_object(),
        "{discovery}"
    );
    assert_eq!(
        discovery["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "tidegate"
    );
    assert!(
        discovery["instructions"]
            .as_str()
            .unwrap()
            .contains("micro-dollars")
    );

    // Its headers must match its body; it has no sessions, and no handshake for older clients.
    let mismatched = server
        .post_with(
            Some(&token),
            "tools/list",
            json!({}),
            &[("mcp-method", "tools/call")],
        )
        .await;
    assert_eq!(mismatched.status, 400, "{mismatched:?}");
    let older = server
        .post_with(
            Some(&token),
            "tools/list",
            json!({}),
            &[("mcp-protocol-version", "2025-11-25")],
        )
        .await;
    assert_eq!(older.status, 400, "{older:?}");
    let authorization = format!("Bearer {token}");
    let initialize = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": { "name": "old", "version": "0" },
        },
    });
    let legacy = send(
        &server.app,
        "POST",
        "/mcp",
        &[
            ("content-type", "application/json"),
            ("accept", "application/json, text/event-stream"),
            ("authorization", &authorization),
        ],
        initialize.to_string(),
    )
    .await;
    assert_eq!(legacy.status, 400, "{legacy:?}");
    for method in ["GET", "DELETE"] {
        let answer = send(
            &server.app,
            method,
            "/mcp",
            &[("authorization", &authorization)],
            Body::empty(),
        )
        .await;
        assert_eq!(answer.status, 405, "{method}: {answer:?}");
    }
}

#[tokio::test]
async fn lists_every_tool_to_every_role_with_hints_for_what_each_changes() {
    let server = Server::new().await;
    let listed = server
        .result(&server.token(&member_id()).await, "tools/list", json!({}))
        .await;
    let tools = listed["tools"].as_array().unwrap();
    let mut names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "create_key",
            "define_app",
            "define_budget",
            "define_meter",
            "get_api_endpoint",
            "get_budget",
            "history",
            "list_apps",
            "list_budgets",
            "list_environments",
            "list_keys",
            "list_members",
            "list_meters",
            "list_prices",
            "remove_app",
            "remove_meter",
            "remove_price",
            "rename_budget",
            "revoke_key",
            "set_budget_alerts",
            "set_budget_limit",
            "set_budget_status",
            "set_price",
            "spend_report",
        ]
    );
    let hints = |name: &str| {
        tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap()
            .get("annotations")
            .unwrap()
            .clone()
    };
    assert_matches(
        &hints("list_budgets"),
        &json!({ "readOnlyHint": true, "destructiveHint": false, "openWorldHint": false }),
    );
    assert_matches(
        &hints("define_meter"),
        &json!({ "readOnlyHint": false, "destructiveHint": false }),
    );
    assert_matches(
        &hints("revoke_key"),
        &json!({ "readOnlyHint": false, "destructiveHint": true }),
    );
    assert_eq!(listed["cacheScope"], "private");
}

// Where services call the API.

#[tokio::test]
async fn tells_an_agent_where_its_organizations_services_call_the_api() {
    let server = Server::new().await;
    let token = server.token(&member_id()).await;
    let tenant = server.tenant.as_str();
    let endpoint = server.succeeds(&token, "get_api_endpoint", json!({})).await;
    assert_eq!(
        endpoint,
        json!({
            "organization": tenant,
            "endpoint": format!("{ORIGIN}/tenants/{tenant}"),
            "openapi": format!("{ORIGIN}/openapi.json"),
        })
    );
}

// The tools, as the person.

#[tokio::test]
async fn acts_as_the_person_who_signed_the_agent_in_with_their_role_in_the_organization_now() {
    let server = Server::new().await;
    let admin = server.token(&admin_id()).await;
    let member = server.token(&member_id()).await;

    // An admin's agent sets up a meter, its price, and a budget, and a key for a service.
    let meter = server.succeeds(&admin, "define_meter", tokens()).await;
    assert_eq!(meter, json!({ "meter": tokens() }));
    server
        .succeeds(
            &admin,
            "set_price",
            json!({ "meter": "tokens", "startsAt": 0, "microdollars": 2_500_000, "units": 1_000_000 }),
        )
        .await;
    let budget = monthly("monthly", 4_000_000);
    let defined = server
        .succeeds(&admin, "define_budget", budget.clone())
        .await;
    assert_matches(
        &defined,
        &json!({ "budget": { "definition": budget, "limitMicrodollars": 10_000_000 } }),
    );
    let created = server
        .call(
            &admin,
            "create_key",
            json!({ "name": "summarizer", "role": "spender" }),
        )
        .await;
    assert_eq!(created["isError"], false, "{created}");
    let secret = created["structuredContent"]["secret"]
        .as_str()
        .unwrap()
        .to_owned();
    let key_id = created["structuredContent"]["key"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(secret.starts_with("tg_") && secret.len() == 46, "{secret}");
    // The text clients show models carries the same result.
    assert!(
        created["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(&secret)
    );

    // The service's key spends, and the member's agent reads it.
    server
        .reserve(
            &secret,
            "2026-10-01T00:30:00Z",
            json!({ "id": "r1", "quantities": { "tokens": 1_000 }, "labels": { "member": "ada" } }),
        )
        .await;
    let read = server
        .succeeds(&member, "get_budget", json!({ "id": "monthly" }))
        .await;
    assert_matches(
        &read["budget"]["spend"],
        &json!([{ "split": { "member": "ada" }, "quantity": 1_000, "microdollars": 2_500 }]),
    );

    // A member's agent only reads, and a refusal says why.
    let refused = server
        .fails(
            &member,
            "set_budget_limit",
            json!({ "id": "monthly", "limit": 1 }),
        )
        .await;
    assert_eq!(
        refused,
        json!({
            "_tag": "Forbidden",
            "message": "only an admin of the organization may do this; a member only reads",
        })
    );
    // Conflicts are named, and arguments are checked against the API's own types.
    let conflict = server
        .fails(
            &admin,
            "define_meter",
            json!({ "id": "tokens", "vendor": "anthropic", "vendorMeter": "tokens" }),
        )
        .await;
    assert_eq!(
        (&conflict["_tag"], &conflict["id"]),
        (&json!("MeterConflict"), &json!("tokens"))
    );
    let invalid = server
        .fails(
            &admin,
            "set_budget_limit",
            json!({ "id": "monthly", "limit": -1 }),
        )
        .await;
    assert_eq!(invalid["_tag"], "BadRequest");
    assert!(
        invalid["message"]
            .as_str()
            .unwrap()
            .starts_with("arguments.limit: "),
        "{invalid}"
    );

    // The role is the one the person holds when the agent calls: demoted, the admin only reads.
    server.set_role(&admin_id(), "member").await;
    let demoted = server
        .fails(&admin, "revoke_key", json!({ "id": key_id }))
        .await;
    assert_eq!(demoted["_tag"], "Forbidden");
    server.set_role(&admin_id(), "admin").await;
    let revoked = server
        .succeeds(&admin, "revoke_key", json!({ "id": key_id }))
        .await;
    assert_eq!(revoked, json!({ "revoked": key_id }));

    // The history records the person, as it does for their changes through the pages.
    let history = server.succeeds(&member, "history", json!({})).await;
    let by_admin = |change: &str| json!({ "change": { "_tag": change }, "actor": { "_tag": "Person", "user": "user_admin" } });
    assert_matches(
        &history,
        &json!({
            "entries": [
                by_admin("KeyRevoked"),
                by_admin("KeyCreated"),
                by_admin("BudgetDefined"),
                by_admin("PriceSet"),
                by_admin("MeterDefined"),
            ],
            "next": null,
        }),
    );
}

#[tokio::test]
async fn defines_apps_for_an_agents_keys_and_budgets_to_name_and_refuses_ones_it_hasnt() {
    let server = Server::new().await;
    let admin = server.token(&admin_id()).await;

    let key = json!({ "name": "nudge-api", "role": "spender", "app": "nudge" });
    let unknown = server.fails(&admin, "create_key", key.clone()).await;
    assert_eq!(
        (&unknown["_tag"], &unknown["app"]),
        (&json!("UnknownApp"), &json!("nudge"))
    );
    server.succeeds(&admin, "define_meter", tokens()).await;
    let mut budget = monthly("nudge-monthly", 1_000);
    budget["app"] = json!("nudge");
    let unknown = server.fails(&admin, "define_budget", budget.clone()).await;
    assert_eq!(
        (&unknown["_tag"], &unknown["app"]),
        (&json!("UnknownApp"), &json!("nudge"))
    );

    let app = server
        .succeeds(&admin, "define_app", json!({ "id": "nudge" }))
        .await;
    assert_eq!(app, json!({ "app": { "id": "nudge" } }));
    let defined = server
        .succeeds(&admin, "define_budget", budget.clone())
        .await;
    assert_matches(&defined, &json!({ "budget": { "definition": budget } }));
    let created = server.succeeds(&admin, "create_key", key.clone()).await;
    assert_matches(&created, &json!({ "key": key }));
    let apps = server.succeeds(&admin, "list_apps", json!({})).await;
    assert_eq!(apps, json!({ "apps": [{ "id": "nudge" }] }));

    // Nothing has spent yet, and a range must end after it starts.
    let to = october() + HOUR;
    let report = server
        .succeeds(
            &admin,
            "spend_report",
            json!({ "from": 0, "to": to, "granularity": "total", "groupBy": [{ "_tag": "App" }] }),
        )
        .await;
    assert_eq!(
        report,
        json!({ "keptSince": null, "periods": [{ "start": 0, "end": to }], "rows": [], "labelKeys": [] })
    );
    let backwards = server
        .fails(
            &admin,
            "spend_report",
            json!({ "from": to, "to": 0, "granularity": "total" }),
        )
        .await;
    assert_eq!(backwards["_tag"], "BadRequest");
    assert!(
        backwards["message"]
            .as_str()
            .unwrap()
            .contains("must come after `from`"),
        "{backwards}"
    );
    let daily = server
        .fails(
            &admin,
            "spend_report",
            json!({ "from": 0, "to": to, "granularity": "day" }),
        )
        .await;
    assert!(
        daily["message"]
            .as_str()
            .unwrap()
            .starts_with("that range holds more than 400 periods of a day"),
        "{daily}"
    );
    // An app a key belongs to stays, and the refusal says which rule kept it.
    let kept = server
        .fails(&admin, "remove_app", json!({ "id": "nudge" }))
        .await;
    assert_eq!(
        (&kept["_tag"], &kept["id"]),
        (&json!("AppHasKeys"), &json!("nudge"))
    );
}

#[tokio::test]
async fn refuses_an_agent_a_budget_in_microdollars_on_an_unpriced_meter_and_the_price_one_counts() {
    let server = Server::new().await;
    let admin = server.token(&admin_id()).await;
    server.succeeds(&admin, "define_meter", tokens()).await;
    server
        .succeeds(
            &admin,
            "define_meter",
            json!({ "id": "credits", "vendor": "acme", "vendorMeter": "credits" }),
        )
        .await;
    let price = json!({ "meter": "tokens", "startsAt": 0, "microdollars": 3, "units": 1_000, "tiers": null });
    server.succeeds(&admin, "set_price", price.clone()).await;
    let budget = |meters: Value| {
        let mut budget = monthly("spend", 1_000_000);
        budget["meters"] = meters;
        budget["unit"] = json!("microdollars");
        budget
    };

    let unpriced = server
        .fails(
            &admin,
            "define_budget",
            budget(json!(["credits", "tokens"])),
        )
        .await;
    assert_matches(
        &unpriced,
        &json!({ "_tag": "UnpricedMeter", "meter": "credits", "budget": "spend" }),
    );
    server
        .succeeds(&admin, "define_budget", budget(json!(["tokens"])))
        .await;

    let in_use = server
        .fails(
            &admin,
            "remove_price",
            json!({ "meter": "tokens", "startsAt": 0 }),
        )
        .await;
    assert_matches(
        &in_use,
        &json!({ "_tag": "PriceInUse", "meter": "tokens", "startsAt": 0, "budget": "spend" }),
    );
    // Neither refusal changed anything: the price stays, and the one budget is the second try.
    assert_eq!(
        server.succeeds(&admin, "list_prices", json!({})).await,
        json!({ "prices": [own_price(&price)] })
    );
    assert_matches(
        &server.succeeds(&admin, "list_budgets", json!({})).await,
        &json!({ "budgets": [{ "definition": budget(json!(["tokens"])) }] }),
    );
}

#[tokio::test]
async fn every_other_tool_reads_and_changes_the_organization_through_the_store() {
    let server = Server::new().await;
    let admin = server.token(&admin_id()).await;

    server.succeeds(&admin, "define_meter", tokens()).await;
    let price = json!({ "meter": "tokens", "startsAt": 1_000, "microdollars": 3, "units": 1_000, "tiers": null });
    server.succeeds(&admin, "set_price", price.clone()).await;
    server
        .succeeds(&admin, "define_budget", monthly("monthly", 500))
        .await;
    server
        .succeeds(&admin, "define_app", json!({ "id": "spare" }))
        .await;
    let created = server
        .succeeds(
            &admin,
            "create_key",
            json!({ "name": "ops", "role": "manager", "environment": "staging" }),
        )
        .await;

    let meters = server.succeeds(&admin, "list_meters", json!({})).await;
    assert_eq!(meters, json!({ "meters": [tokens()] }));
    let prices = server.succeeds(&admin, "list_prices", json!({})).await;
    assert_eq!(prices, json!({ "prices": [own_price(&price)] }));
    let budgets = server.succeeds(&admin, "list_budgets", json!({})).await;
    assert_matches(
        &budgets,
        &json!({ "budgets": [{ "definition": monthly("monthly", 500) }] }),
    );
    let limited = server
        .succeeds(
            &admin,
            "set_budget_limit",
            json!({ "id": "monthly", "limit": 900 }),
        )
        .await;
    assert_matches(
        &limited,
        &json!({ "budget": { "definition": { "limit": 900 } } }),
    );
    let keys = server.succeeds(&admin, "list_keys", json!({})).await;
    assert_eq!(keys, json!({ "keys": [created["key"]] }));
    assert!(keys.to_string().find("tg_").is_none(), "{keys}");
    let environments = server
        .succeeds(&admin, "list_environments", json!({}))
        .await;
    assert_eq!(
        environments,
        json!({ "environments": ["production", "staging"] })
    );
    let members = server.succeeds(&admin, "list_members", json!({})).await;
    assert_matches(
        &members,
        &json!({ "members": [
            { "person": "user_admin", "role": "admin" },
            { "person": "user_member", "role": "member" },
        ] }),
    );

    let removed = server
        .succeeds(
            &admin,
            "remove_price",
            json!({ "meter": "tokens", "startsAt": 1_000 }),
        )
        .await;
    assert_eq!(
        removed,
        json!({ "removed": { "meter": "tokens", "startsAt": 1_000 } })
    );
    // A budget is archived, not removed; it goes with its meter.
    let archived = server
        .succeeds(
            &admin,
            "set_budget_status",
            json!({ "id": "monthly", "status": "archived" }),
        )
        .await;
    assert_eq!(archived["budget"]["status"], "archived");
    assert_eq!(archived["budget"]["definition"]["id"], "monthly");
    let removed = server
        .succeeds(&admin, "remove_meter", json!({ "id": "tokens" }))
        .await;
    assert_eq!(removed, json!({ "removed": "tokens" }));
    let removed = server
        .succeeds(&admin, "remove_app", json!({ "id": "spare" }))
        .await;
    assert_eq!(removed, json!({ "removed": "spare" }));

    // Each removal reached the ledger: there is nothing left to list but the key.
    assert_eq!(
        server.succeeds(&admin, "list_meters", json!({})).await,
        json!({ "meters": [] })
    );
    assert_eq!(
        server.succeeds(&admin, "list_prices", json!({})).await,
        json!({ "prices": [] })
    );
    assert_eq!(
        server.succeeds(&admin, "list_budgets", json!({})).await,
        json!({ "budgets": [] })
    );
    assert_eq!(
        server.succeeds(&admin, "list_apps", json!({})).await,
        json!({ "apps": [] })
    );
    let missing = server
        .fails(&admin, "get_budget", json!({ "id": "monthly" }))
        .await;
    assert_eq!(missing["_tag"], "BudgetNotFound");
    let missing = server
        .fails(
            &admin,
            "set_budget_status",
            json!({ "id": "monthly", "status": "active" }),
        )
        .await;
    assert_eq!(missing["_tag"], "BudgetNotFound");
}

#[tokio::test]
async fn refuses_a_member_every_tool_that_changes_anything_and_changes_nothing() {
    let server = Server::new().await;
    let admin = server.token(&admin_id()).await;
    let member = server.token(&member_id()).await;
    server.succeeds(&admin, "define_meter", tokens()).await;
    server
        .succeeds(
            &admin,
            "set_price",
            json!({ "meter": "tokens", "startsAt": 0, "microdollars": 1, "units": 1 }),
        )
        .await;
    server
        .succeeds(&admin, "define_budget", monthly("monthly", 10))
        .await;
    server
        .succeeds(&admin, "define_app", json!({ "id": "nudge" }))
        .await;
    let key = server
        .succeeds(
            &admin,
            "create_key",
            json!({ "name": "svc", "role": "spender" }),
        )
        .await;
    let before = server.succeeds(&member, "history", json!({})).await;

    for (tool, arguments) in [
        ("define_app", json!({ "id": "sorted" })),
        ("remove_app", json!({ "id": "nudge" })),
        (
            "define_meter",
            json!({ "id": "credits", "vendor": "acme", "vendorMeter": "credits" }),
        ),
        ("remove_meter", json!({ "id": "tokens" })),
        (
            "set_price",
            json!({ "meter": "tokens", "startsAt": 5, "microdollars": 2, "units": 1 }),
        ),
        ("remove_price", json!({ "meter": "tokens", "startsAt": 0 })),
        ("define_budget", monthly("weekly", 10)),
        ("set_budget_limit", json!({ "id": "monthly", "limit": 20 })),
        (
            "set_budget_status",
            json!({ "id": "monthly", "status": "frozen" }),
        ),
        ("create_key", json!({ "name": "other", "role": "spender" })),
        ("revoke_key", json!({ "id": key["key"]["id"] })),
    ] {
        let refused = server.fails(&member, tool, arguments).await;
        assert_eq!(refused["_tag"], "Forbidden", "{tool}: {refused}");
        assert!(
            refused["message"]
                .as_str()
                .unwrap()
                .contains("only an admin"),
            "{tool}: {refused}"
        );
    }

    // Every read is the member's to make.
    for tool in [
        "list_apps",
        "list_environments",
        "list_meters",
        "list_prices",
        "list_budgets",
        "list_keys",
        "list_members",
    ] {
        server.succeeds(&member, tool, json!({})).await;
    }
    server
        .succeeds(&member, "get_budget", json!({ "id": "monthly" }))
        .await;
    server
        .succeeds(
            &member,
            "spend_report",
            json!({ "from": 0, "to": october(), "granularity": "total" }),
        )
        .await;
    assert_eq!(server.succeeds(&member, "history", json!({})).await, before);
    assert_eq!(
        server.succeeds(&member, "list_keys", json!({})).await,
        json!({ "keys": [key["key"]] })
    );
}

#[tokio::test]
async fn refuses_invalid_arguments_and_unknown_tools_without_reaching_the_ledger() {
    let server = Server::new().await;
    let admin = server.token(&admin_id()).await;

    let missing = server
        .fails(&admin, "define_meter", json!({ "id": "tokens" }))
        .await;
    assert_eq!(missing["_tag"], "BadRequest");
    assert!(
        missing["message"].as_str().unwrap().contains("vendor"),
        "{missing}"
    );
    let bad_id = server
        .fails(&admin, "define_app", json!({ "id": "Not An Id" }))
        .await;
    assert!(
        bad_id["message"]
            .as_str()
            .unwrap()
            .starts_with("arguments.id: "),
        "{bad_id}"
    );
    let unknown_field = server
        .fails(&admin, "list_apps", json!({ "app": "nudge" }))
        .await;
    assert_eq!(unknown_field["_tag"], "BadRequest");

    let answer = server
        .post(
            Some(&admin),
            "tools/call",
            json!({ "name": "reserve", "arguments": {} }),
        )
        .await;
    assert_eq!(answer.status, 200, "{answer:?}");
    let body = answer.json();
    assert_eq!(body["error"]["code"], -32602, "{body}");
    assert_eq!(body["error"]["message"], "Unknown tool: reserve");

    let history = server.succeeds(&admin, "history", json!({})).await;
    assert_eq!(history, json!({ "entries": [], "next": null }));
}

// spend_report.

#[tokio::test]
async fn reports_real_spend_by_utc_day_app_and_label_at_settled_quantities() {
    let server = Server::new().await;
    let admin = server.token(&admin_id()).await;
    server.succeeds(&admin, "define_meter", tokens()).await;
    server
        .succeeds(
            &admin,
            "define_meter",
            json!({ "id": "credits", "vendor": "acme", "vendorMeter": "credits" }),
        )
        .await;
    // $2.50 per million tokens; credits have no price.
    server
        .succeeds(
            &admin,
            "set_price",
            json!({ "meter": "tokens", "startsAt": 0, "microdollars": 2_500_000, "units": 1_000_000 }),
        )
        .await;
    server
        .succeeds(&admin, "define_app", json!({ "id": "nudge" }))
        .await;
    let secret = |created: Value| created["secret"].as_str().unwrap().to_owned();
    let nudge = secret(
        server
            .succeeds(
                &admin,
                "create_key",
                json!({ "name": "nudge", "role": "spender", "app": "nudge" }),
            )
            .await,
    );
    let staging = secret(
        server
            .succeeds(
                &admin,
                "create_key",
                json!({ "name": "ops", "role": "spender", "environment": "staging" }),
            )
            .await,
    );

    server
        .reserve(
            &nudge,
            "2026-10-01T10:00:00Z",
            json!({ "id": "r1", "quantities": { "tokens": 1_000 }, "labels": { "member": "ada" } }),
        )
        .await;
    server
        .reserve(
            &nudge,
            "2026-10-02T23:59:59Z",
            json!({
                "id": "r2", "quantities": { "tokens": 2_000, "credits": 5 },
                "labels": { "member": "bob" },
            }),
        )
        .await;
    server
        .reserve(
            &staging,
            "2026-10-02T01:00:00Z",
            json!({ "id": "r3", "quantities": { "tokens": 4_000 }, "labels": { "job": "nightly" } }),
        )
        .await;
    // Settled the next day, r1 counts at its actual quantity, in the day it was made.
    server.clock.set(at("2026-10-03T12:00:00Z"));
    let settled = allowed(
        server
            .state
            .tenants
            .get(server.tenant.clone())
            .settle(
                &Caller::Key(hash_key(&nudge)),
                &decode(json!({ "id": "r1", "quantities": { "tokens": 600 } })),
            )
            .await,
    );
    assert!(settled.is_ok(), "{settled:?}");

    // An access token lasts an hour, and the spend took days, so the member signs in now.
    let member = server.token(&member_id()).await;
    let from = at("2026-10-01T00:00:00Z");
    let to = at("2026-10-03T00:00:00Z");
    let daily = server
        .succeeds(
            &member,
            "spend_report",
            json!({
                "from": from, "to": to, "granularity": "day",
                "groupBy": [{ "_tag": "App" }, { "_tag": "Label", "key": "member" }],
            }),
        )
        .await;
    let row = |period: u32,
               group: Value,
               meter: &str,
               quantity: u64,
               microdollars: u64,
               unpriced: u64| {
        json!({
            "group": group, "period": period, "meter": meter,
            "quantity": quantity, "microdollars": microdollars, "unpriced": unpriced,
        })
    };
    let middle = at("2026-10-02T00:00:00Z");
    assert_eq!(
        daily["periods"],
        json!([
            { "start": from, "end": middle },
            { "start": middle, "end": to },
        ])
    );
    let mut rows = daily["rows"].as_array().unwrap().clone();
    rows.sort_by_key(Value::to_string);
    let mut expected = vec![
        row(0, json!(["nudge", "ada"]), "tokens", 600, 1_500, 0),
        row(1, json!(["nudge", "bob"]), "credits", 5, 0, 5),
        row(1, json!(["nudge", "bob"]), "tokens", 2_000, 5_000, 0),
        row(1, json!([null, null]), "tokens", 4_000, 10_000, 0),
    ];
    expected.sort_by_key(Value::to_string);
    assert_eq!(rows, expected);
    assert_eq!(daily["labelKeys"], json!(["job", "member"]));

    // A filter counts only what it names; here, the staging key's spend, in one period.
    let staged = server
        .succeeds(
            &member,
            "spend_report",
            json!({
                "from": from, "to": to, "granularity": "total",
                "filter": { "environments": ["staging"] },
                "groupBy": [{ "_tag": "Environment" }],
            }),
        )
        .await;
    assert_eq!(
        staged,
        json!({
            "keptSince": null,
            "periods": [{ "start": from, "end": to }],
            "rows": [row(0, json!(["staging"]), "tokens", 4_000, 10_000, 0)],
            "labelKeys": ["job"],
        })
    );
}
