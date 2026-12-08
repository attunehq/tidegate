//! The MCP endpoint: authentication, admission, the methods, and every tool, over the real
//! store on a database of the test's own, as an agent the real accounts let into an
//! organization. `server_mcp_store` covers what the tools do to a tenant in more depth: access
//! rules, history, token lifetimes, and spend.

use std::time::Duration;

use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use tidegate_domain::credentials::sha256_hex;
use tidegate_domain::ids::{PersonId, TenantId};
use tidegate_domain::site::Origin;
use tidegate_server::AppState;
use tidegate_server::mcp::respond;
use tidegate_store::accounts::GrantRequest;
use tidegate_store::pool::{self, DatabaseConfig};

use crate::server_support::state_with;
use crate::store_ledger_fixture::{admin_id, member_id, new_organization};
use crate::support::{TestDatabase, own_price};

/// A well-formed access token no agent holds.
const UNKNOWN_TOKEN: &str = "tga_BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";

const ORIGIN: &str = "https://tidegate.example";

/// The server's state on a database of its own, with one organization whose admin is
/// `user_admin` and whose member is `user_member`, and an agent's access token for one of them.
struct Mcp {
    database: TestDatabase,
    state: AppState,
    tenant: TenantId,
    token: String,
}

impl Mcp {
    /// The admin's agent.
    async fn new() -> Self {
        Self::with_timeout(admin_id(), Duration::from_secs(30)).await
    }

    /// The member's agent, who only reads.
    async fn member() -> Self {
        Self::with_timeout(member_id(), Duration::from_secs(30)).await
    }

    /// `person`'s agent, on a server whose database timeout is `timeout`.
    async fn with_timeout(person: PersonId, timeout: Duration) -> Self {
        let database = TestDatabase::new().await;
        let pool = pool::connect(&DatabaseConfig {
            url: database.url(),
            pool_size: 4,
            timeout,
        })
        .unwrap();
        let (state, _) = state_with(pool, timeout, None);
        let tenant = new_organization(&database.pool).await;
        let client = state
            .accounts
            .register_client("Test agent", &["https://agent.example.com/cb".to_owned()])
            .await
            .unwrap();
        let tokens = state
            .accounts
            .grant(&GrantRequest {
                client: client.id,
                tenant: tenant.clone(),
                person,
            })
            .await
            .unwrap()
            .expect("the person is in the organization");
        let token = tokens.access_token.expose().to_owned();
        Self {
            database,
            state,
            tenant,
            token,
        }
    }

    /// A connection to the database of its own, outside the server's pool.
    async fn connection(&self) -> PgConnection {
        PgConnection::connect(&self.database.url()).await.unwrap()
    }
}

/// What the endpoint answered.
#[derive(Debug)]
struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    /// The body as JSON, or `None` if it was empty.
    body: Option<Value>,
}

impl Answer {
    /// The JSON-RPC result, failing the test if there is none.
    fn result(&self) -> &Value {
        assert_eq!(self.status, StatusCode::OK, "{self:?}");
        self.body
            .as_ref()
            .and_then(|body| body.get("result"))
            .unwrap_or_else(|| panic!("expected a result: {self:?}"))
    }

    /// The JSON-RPC error's code and the HTTP status.
    fn error_code(&self) -> (StatusCode, i64) {
        let code = self
            .body
            .as_ref()
            .and_then(|body| body["error"]["code"].as_i64())
            .unwrap_or_else(|| panic!("expected a JSON-RPC error: {self:?}"));
        (self.status, code)
    }
}

/// Posts `body` with exactly `headers`.
async fn post_raw(mcp: &Mcp, headers: &[(&str, &str)], body: &str) -> Answer {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        map.append(
            HeaderName::from_bytes(name.as_bytes()).expect("a header name"),
            HeaderValue::from_str(value).expect("a header value"),
        );
    }
    let origin = Origin::parse(ORIGIN).expect("an origin");
    let response = respond(&mcp.state, &origin, &map, body.as_bytes()).await;
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("the body reads");
    let body =
        (!bytes.is_empty()).then(|| serde_json::from_slice(&bytes).expect("the body is JSON"));
    Answer {
        status,
        headers,
        body,
    }
}

/// The metadata every 2026-07-28 request carries.
fn meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": { "name": "tests", "version": "1.0.0" },
    })
}

/// The headers a conforming client sends for `method`, naming `name` if it has one.
fn headers_for<'a>(token: &str, method: &'a str, name: Option<&'a str>) -> Vec<(&'a str, String)> {
    let mut headers = vec![
        ("authorization", format!("Bearer {token}")),
        ("content-type", "application/json".to_owned()),
        ("accept", "application/json, text/event-stream".to_owned()),
        ("mcp-protocol-version", "2026-07-28".to_owned()),
        ("mcp-method", method.to_owned()),
    ];
    if let Some(name) = name {
        headers.push(("mcp-name", name.to_owned()));
    }
    headers
}

/// Sends `method` with `params` (and `_meta`) as a conforming client would.
async fn request(mcp: &Mcp, method: &str, mut params: Value) -> Answer {
    params["_meta"] = meta();
    let name = params
        .get("name")
        .or_else(|| params.get("uri"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let headers = headers_for(&mcp.token, method, name.as_deref());
    let headers: Vec<(&str, &str)> = headers.iter().map(|(n, v)| (*n, v.as_str())).collect();
    let body = json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params });
    post_raw(mcp, &headers, &body.to_string()).await
}

/// Calls a tool, returning its result.
async fn call(mcp: &Mcp, tool: &str, arguments: Value) -> Value {
    request(
        mcp,
        "tools/call",
        json!({ "name": tool, "arguments": arguments }),
    )
    .await
    .result()
    .clone()
}

/// Calls a tool that should succeed, returning its structured content, which must be what its
/// text says.
async fn succeeds(mcp: &Mcp, tool: &str, arguments: Value) -> Value {
    let result = call(mcp, tool, arguments).await;
    assert_eq!(result["isError"], json!(false), "{result}");
    let text = result["content"][0]["text"].as_str().expect("text content");
    let structured = result["structuredContent"].clone();
    assert_eq!(
        serde_json::from_str::<Value>(text).expect("the text is JSON"),
        structured
    );
    structured
}

/// Calls a tool that should fail as a tool error, returning the error's envelope.
async fn fails(mcp: &Mcp, tool: &str, arguments: Value) -> Value {
    let result = call(mcp, tool, arguments).await;
    assert_eq!(result["isError"], json!(true), "{result}");
    assert!(result.get("structuredContent").is_none(), "{result}");
    let text = result["content"][0]["text"].as_str().expect("text content");
    serde_json::from_str(text).expect("the error is JSON")
}

// Authentication.

#[tokio::test]
async fn without_a_token_points_the_agent_at_the_metadata() {
    let mcp = Mcp::new().await;
    let answer = post_raw(&mcp, &[], "{}").await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    assert_eq!(answer.body, None);
    assert_eq!(
        answer.headers["www-authenticate"],
        "Bearer resource_metadata=\"https://tidegate.example/.well-known/oauth-protected-resource/mcp\""
    );
}

#[tokio::test]
async fn refuses_any_token_but_an_agents_it_knows() {
    let mcp = Mcp::new().await;
    let session = "Bearer tgs_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_owned();
    let key = "Bearer tg_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_owned();
    let unknown = format!("Bearer {UNKNOWN_TOKEN}");
    let basic = "Basic dXNlcjpwYXNz".to_owned();
    for authorization in [session, key, unknown, basic, String::new()] {
        let answer = post_raw(&mcp, &[("authorization", &authorization)], "{}").await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{authorization}");
        assert_eq!(
            answer.headers["www-authenticate"],
            "Bearer resource_metadata=\"https://tidegate.example/.well-known/oauth-protected-resource/mcp\", error=\"invalid_token\", error_description=\"The access token is not valid for Tidegate's MCP endpoint.\"",
            "{authorization}"
        );
    }
}

#[tokio::test]
async fn reads_the_bearer_scheme_in_any_case() {
    let mcp = Mcp::new().await;
    let answer = tools_list_with(&mcp, |h, _| {
        set(h, "authorization", &format!("bEaReR {}", mcp.token));
    })
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{answer:?}");
}

#[tokio::test]
async fn a_token_lookup_that_cant_reach_the_database_is_503_to_retry_after_a_second() {
    let mcp = Mcp::new().await;
    // As a database that went away: the lookup can't get a connection.
    mcp.state.pool.close().await;
    let answer = request(&mcp, "server/discover", json!({})).await;
    assert_eq!(
        answer.error_code(),
        (StatusCode::SERVICE_UNAVAILABLE, -32603)
    );
    assert_eq!(answer.headers.get("retry-after").unwrap(), "1");
    let body = answer.body.expect("a body").to_string();
    assert!(!body.contains("pool"), "{body}");
}

// Admission.

/// A conforming `tools/list`, with `change` applied to its headers and body.
async fn tools_list_with(
    mcp: &Mcp,
    change: impl FnOnce(&mut Vec<(&'static str, String)>, &mut Value),
) -> Answer {
    let mut headers = headers_for(&mcp.token, "tools/list", None);
    let mut body = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": { "_meta": meta() },
    });
    change(&mut headers, &mut body);
    let headers: Vec<(&str, &str)> = headers.iter().map(|(n, v)| (*n, v.as_str())).collect();
    let text = if body.is_string() {
        body.as_str().expect("text").to_owned()
    } else {
        body.to_string()
    };
    post_raw(mcp, &headers, &text).await
}

fn set(headers: &mut Vec<(&'static str, String)>, name: &'static str, value: &str) {
    headers.retain(|(n, _)| *n != name);
    headers.push((name, value.to_owned()));
}

fn remove(headers: &mut Vec<(&'static str, String)>, name: &str) {
    headers.retain(|(n, _)| *n != name);
}

#[tokio::test]
async fn admits_a_conforming_request() {
    let mcp = Mcp::new().await;
    let answer = tools_list_with(&mcp, |_, _| {}).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.headers["content-type"], "application/json");
    let body = answer.body.expect("a body");
    assert_eq!(body["jsonrpc"], "2.0");
    assert_eq!(body["id"], 1);
}

#[tokio::test]
async fn refuses_pages_in_a_browser() {
    let mcp = Mcp::new().await;
    let answer = tools_list_with(&mcp, |h, _| set(h, "origin", "https://evil.example")).await;
    assert_eq!(answer.error_code(), (StatusCode::FORBIDDEN, -32600));
}

#[tokio::test]
async fn takes_only_json_bodies() {
    let mcp = Mcp::new().await;
    let answer = tools_list_with(&mcp, |h, _| set(h, "content-type", "text/plain")).await;
    assert_eq!(answer.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let missing = tools_list_with(&mcp, |h, _| remove(h, "content-type")).await;
    assert_eq!(missing.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let with_charset = tools_list_with(&mcp, |h, _| {
        set(h, "content-type", "Application/JSON; charset=utf-8");
    })
    .await;
    assert_eq!(with_charset.status, StatusCode::OK);
}

#[tokio::test]
async fn answers_whoever_accepts_json() {
    let mcp = Mcp::new().await;
    for accept in [
        "application/json",
        "*/*",
        "application/*;q=0.5",
        "text/event-stream, application/json;q=1",
    ] {
        let answer = tools_list_with(&mcp, |h, _| set(h, "accept", accept)).await;
        assert_eq!(answer.status, StatusCode::OK, "{accept}");
    }
    let absent = tools_list_with(&mcp, |h, _| remove(h, "accept")).await;
    assert_eq!(absent.status, StatusCode::OK);
    for accept in [
        "text/event-stream",
        "application/json;q=0",
        "text/html, application/json; q=0.0",
    ] {
        let answer = tools_list_with(&mcp, |h, _| set(h, "accept", accept)).await;
        assert_eq!(answer.status, StatusCode::NOT_ACCEPTABLE, "{accept}");
    }
}

#[tokio::test]
async fn refuses_what_isnt_one_json_rpc_request() {
    let mcp = Mcp::new().await;
    let cases: [(&str, Value, i64); 7] = [
        ("not JSON", json!("{"), -32700),
        (
            "a batch",
            json!([{ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }]),
            -32600,
        ),
        ("an empty batch", json!([]), -32600),
        ("not an object", json!(42), -32600),
        (
            "JSON-RPC 1.0",
            json!({ "jsonrpc": "1.0", "id": 1, "method": "tools/list" }),
            -32600,
        ),
        (
            "a response",
            json!({ "jsonrpc": "2.0", "id": 1, "result": {} }),
            -32600,
        ),
        (
            "a null id",
            json!({ "jsonrpc": "2.0", "id": null, "method": "tools/list" }),
            -32600,
        ),
    ];
    for (case, body, code) in cases {
        let answer = tools_list_with(&mcp, |_, b| *b = body).await;
        assert_eq!(
            answer.error_code(),
            (StatusCode::BAD_REQUEST, code),
            "{case}"
        );
    }
    let fractional = tools_list_with(&mcp, |_, b| b["id"] = json!(1.5)).await;
    assert_eq!(fractional.error_code(), (StatusCode::BAD_REQUEST, -32600));
    let array_params = tools_list_with(&mcp, |_, b| b["params"] = json!([1])).await;
    assert_eq!(array_params.error_code(), (StatusCode::BAD_REQUEST, -32600));
}

#[tokio::test]
async fn echoes_a_string_id() {
    let mcp = Mcp::new().await;
    let answer = tools_list_with(&mcp, |_, b| b["id"] = json!("list-1")).await;
    assert_eq!(answer.body.expect("a body")["id"], "list-1");
}

#[tokio::test]
async fn names_the_request_it_refuses_where_it_can() {
    let mcp = Mcp::new().await;
    let answer = tools_list_with(&mcp, |_, b| b["jsonrpc"] = json!("1.0")).await;
    assert_eq!(answer.body.expect("a body")["id"], 1);
    let unreadable = tools_list_with(&mcp, |_, b| *b = json!("{")).await;
    assert!(unreadable.body.expect("a body").get("id").is_none());
}

#[tokio::test]
async fn accepts_a_notification_and_does_nothing() {
    let mcp = Mcp::new().await;
    let answer = tools_list_with(&mcp, |_, b| {
        *b = json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 1 } });
    })
    .await;
    assert_eq!(answer.status, StatusCode::ACCEPTED);
    assert_eq!(answer.body, None);
}

#[tokio::test]
async fn refuses_initialize_naming_the_revision_it_speaks() {
    let mcp = Mcp::new().await;
    // As a client of 2025-11-25 opens: no version header, no `_meta`.
    let answer = tools_list_with(&mcp, |h, b| {
        remove(h, "mcp-protocol-version");
        set(h, "mcp-method", "initialize");
        *b = json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "old", "version": "1" } },
        });
    })
    .await;
    assert_eq!(answer.error_code(), (StatusCode::BAD_REQUEST, -32022));
    let error = &answer.body.expect("a body")["error"];
    assert_eq!(
        error["data"],
        json!({ "supported": ["2026-07-28"], "requested": "2025-11-25" })
    );
    assert!(
        error["message"]
            .as_str()
            .expect("a message")
            .contains("2026-07-28")
    );
}

#[tokio::test]
async fn refuses_other_protocol_versions() {
    let mcp = Mcp::new().await;
    let answer = tools_list_with(&mcp, |h, b| {
        set(h, "mcp-protocol-version", "2025-11-25");
        b["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("2025-11-25");
    })
    .await;
    assert_eq!(answer.error_code(), (StatusCode::BAD_REQUEST, -32022));
    assert_eq!(
        answer.body.expect("a body")["error"]["data"],
        json!({ "supported": ["2026-07-28"], "requested": "2025-11-25" })
    );
}

#[tokio::test]
async fn requires_the_headers_to_mirror_the_body() {
    let mcp = Mcp::new().await;
    let no_version = tools_list_with(&mcp, |h, _| remove(h, "mcp-protocol-version")).await;
    assert_eq!(no_version.error_code(), (StatusCode::BAD_REQUEST, -32020));
    let no_method = tools_list_with(&mcp, |h, _| remove(h, "mcp-method")).await;
    assert_eq!(no_method.error_code(), (StatusCode::BAD_REQUEST, -32020));
    let other_method = tools_list_with(&mcp, |h, _| set(h, "mcp-method", "resources/list")).await;
    assert_eq!(other_method.error_code(), (StatusCode::BAD_REQUEST, -32020));
    let other_meta = tools_list_with(&mcp, |_, b| {
        b["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("2025-11-25");
    })
    .await;
    assert_eq!(other_meta.error_code(), (StatusCode::BAD_REQUEST, -32020));
}

#[tokio::test]
async fn requires_the_version_and_capabilities_in_the_metadata() {
    let mcp = Mcp::new().await;
    let no_meta = tools_list_with(&mcp, |_, b| b["params"] = json!({})).await;
    assert_eq!(no_meta.error_code(), (StatusCode::BAD_REQUEST, -32602));
    let no_params = tools_list_with(&mcp, |_, b| {
        b.as_object_mut().expect("an object").remove("params");
    })
    .await;
    assert_eq!(no_params.error_code(), (StatusCode::BAD_REQUEST, -32602));
    for capabilities in [Value::Null, json!([]), json!("all")] {
        let answer = tools_list_with(&mcp, |_, b| {
            b["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"] = capabilities;
        })
        .await;
        assert_eq!(answer.error_code(), (StatusCode::BAD_REQUEST, -32602));
    }
}

#[tokio::test]
async fn requires_the_name_header_to_mirror_the_tool() {
    let mcp = Mcp::new().await;
    let call_with = |name: Option<&'static str>| {
        let mcp = &mcp;
        async move {
            let headers = headers_for(&mcp.token, "tools/call", name);
            let headers: Vec<(&str, &str)> =
                headers.iter().map(|(n, v)| (*n, v.as_str())).collect();
            let body = json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "_meta": meta(), "name": "list_apps" },
            });
            post_raw(mcp, &headers, &body.to_string()).await
        }
    };
    assert_eq!(call_with(Some("list_apps")).await.status, StatusCode::OK);
    // The base64 form, which carries names a header can't.
    assert_eq!(
        call_with(Some("=?base64?bGlzdF9hcHBz?=")).await.status,
        StatusCode::OK
    );
    for name in [
        None,
        Some("list_keys"),
        Some("=?base64?bm9wZQ==?="),
        Some("=?base64?!!?="),
    ] {
        let answer = call_with(name).await;
        assert_eq!(
            answer.error_code(),
            (StatusCode::BAD_REQUEST, -32020),
            "{name:?}"
        );
    }
}

#[tokio::test]
async fn answers_methods_it_doesnt_implement_with_not_found() {
    let mcp = Mcp::new().await;
    for method in [
        "ping",
        "logging/setLevel",
        "prompts/list",
        "completion/complete",
        "subscriptions/listen",
        "resources/list",
        "resources/read",
        "nothing",
    ] {
        let answer = request(&mcp, method, json!({})).await;
        assert_eq!(
            answer.error_code(),
            (StatusCode::NOT_FOUND, -32601),
            "{method}"
        );
    }
}

// The methods.

#[tokio::test]
async fn discovers_the_revision_capabilities_and_instructions() {
    let mcp = Mcp::new().await;
    let answer = request(&mcp, "server/discover", json!({})).await;
    let result = answer.result();
    assert_eq!(result["resultType"], "complete");
    let server = &result["_meta"]["io.modelcontextprotocol/serverInfo"];
    assert_eq!(server["name"], "tidegate");
    assert_eq!(server["title"], "Tidegate");
    // Attune's mark, at Tidegate's own origin (not the one a request names), from the web app's
    // build.
    let origin = mcp.state.origin.as_str();
    assert_eq!(
        server["icons"],
        json!([
            { "src": format!("{origin}/icon.png"), "mimeType": "image/png", "sizes": ["512x512"] },
            { "src": format!("{origin}/favicon.svg"), "mimeType": "image/svg+xml", "sizes": ["any"] },
        ])
    );
    for file in ["icon.png", "favicon.svg"] {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../web/public/").to_owned() + file;
        assert!(std::path::Path::new(&path).is_file(), "{path}");
    }
    assert_eq!(result["supportedVersions"], json!(["2026-07-28"]));
    assert_eq!(
        result["capabilities"],
        json!({ "tools": { "listChanged": false } })
    );
    assert_eq!(result["cacheScope"], "private");
    assert_eq!(result["ttlMs"], 0);
    let instructions = result["instructions"].as_str().expect("instructions");
    assert!(instructions.contains("micro-dollars"));
    assert!(instructions.contains("https://attune.inc/tidegate/docs/budgets.md"));
    assert!(instructions.contains("get_api_endpoint"));
    // Where to get help: Tidegate's community, and the address `src/guide.ts` names for paid plans.
    assert!(instructions.contains("https://tidegate.attune.inc/community"));
    assert!(instructions.contains("support@tidegate.attune.inc"));
}

#[tokio::test]
async fn lists_every_tool_with_hints_for_what_each_changes() {
    let mcp = Mcp::new().await;
    let answer = request(&mcp, "tools/list", json!({ "cursor": "ignored" })).await;
    let result = answer.result();
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["cacheScope"], "private");
    assert!(result.get("nextCursor").is_none());
    let tools = result["tools"].as_array().expect("tools");
    let names: Vec<&str> = tools
        .iter()
        .map(|t| t["name"].as_str().expect("a name"))
        .collect();
    assert_eq!(
        names,
        [
            "list_apps",
            "define_app",
            "remove_app",
            "list_environments",
            "list_meters",
            "define_meter",
            "remove_meter",
            "list_prices",
            "set_price",
            "remove_price",
            "list_budgets",
            "get_budget",
            "define_budget",
            "set_budget_limit",
            "set_budget_status",
            "rename_budget",
            "set_budget_alerts",
            "list_keys",
            "create_key",
            "revoke_key",
            "spend_report",
            "history",
            "list_members",
            "get_api_endpoint",
        ]
    );
    let hints = |name: &str| {
        let tool = tools.iter().find(|t| t["name"] == name).expect("the tool");
        let a = &tool["annotations"];
        (
            a["readOnlyHint"].as_bool().expect("readOnlyHint"),
            a["destructiveHint"].as_bool().expect("destructiveHint"),
            a["idempotentHint"].as_bool().expect("idempotentHint"),
            a["openWorldHint"].as_bool().expect("openWorldHint"),
        )
    };
    for read in [
        "list_apps",
        "list_budgets",
        "get_budget",
        "spend_report",
        "history",
        "get_api_endpoint",
    ] {
        assert_eq!(hints(read), (true, false, true, false), "{read}");
    }
    assert_eq!(hints("define_meter"), (false, false, true, false));
    assert_eq!(hints("set_budget_limit"), (false, true, true, false));
    assert_eq!(hints("set_budget_status"), (false, true, true, false));
    assert_eq!(hints("rename_budget"), (false, true, true, false));
    assert_eq!(hints("set_budget_alerts"), (false, true, true, false));
    assert_eq!(hints("create_key"), (false, false, false, false));
    for removal in ["remove_app", "remove_meter", "remove_price", "revoke_key"] {
        assert_eq!(hints(removal), (false, true, false, false), "{removal}");
    }
    let spend = tools
        .iter()
        .find(|t| t["name"] == "spend_report")
        .expect("spend_report");
    let description = spend["description"].as_str().expect("a description");
    assert!(description.contains("at most 400"), "{description}");
    assert!(description.contains("up to 16 label keys"), "{description}");
}

/// Every `$ref` under `value`.
fn refs(value: &Value, found: &mut Vec<String>) {
    if let Some(object) = value.as_object() {
        for (key, inner) in object {
            match inner.as_str() {
                Some(target) if key == "$ref" => found.push(target.to_owned()),
                Some(_) | None => refs(inner, found),
            }
        }
    } else if let Some(array) = value.as_array() {
        for inner in array {
            refs(inner, found);
        }
    }
}

#[tokio::test]
async fn gives_every_tool_standalone_object_schemas() {
    let mcp = Mcp::new().await;
    let answer = request(&mcp, "tools/list", json!({})).await;
    for tool in answer.result()["tools"].as_array().expect("tools") {
        let name = tool["name"].as_str().expect("a name");
        let input = &tool["inputSchema"];
        assert_eq!(input["type"], "object", "{name}");
        for schema in [input, &tool["outputSchema"]] {
            assert!(schema.is_object(), "{name}");
            // Every reference resolves inside the schema itself, as JSON Schema 2020-12 reads
            // it: nothing points into an OpenAPI document the client doesn't have.
            let mut found = Vec::new();
            refs(schema, &mut found);
            for target in found {
                let defined = target
                    .strip_prefix("#/$defs/")
                    .is_some_and(|def| schema["$defs"].get(def).is_some());
                assert!(defined, "{name}: {target} is not in its $defs");
            }
            // OpenAPI's number formats (`int64`) aren't JSON Schema's, and a strict validator
            // refuses a schema with a format it doesn't know.
            let text = schema.to_string();
            assert!(!text.contains("\"format\":\"int"), "{name}: {text}");
        }
    }
}

#[tokio::test]
async fn describes_each_tools_arguments() {
    let mcp = Mcp::new().await;
    let answer = request(&mcp, "tools/list", json!({})).await;
    let tools = answer.result()["tools"].as_array().expect("tools").clone();
    let input = |name: &str| {
        tools.iter().find(|t| t["name"] == name).expect("the tool")["inputSchema"].clone()
    };
    assert_eq!(
        input("list_apps"),
        json!({ "type": "object", "additionalProperties": false })
    );
    let required = |name: &str| {
        let mut required: Vec<String> =
            input(name)["required"]
                .as_array()
                .map_or_else(Vec::new, |names| {
                    names
                        .iter()
                        .map(|v| v.as_str().expect("a name").to_owned())
                        .collect()
                });
        required.sort();
        required
    };
    assert_eq!(required("set_budget_limit"), ["id", "limit"]);
    assert_eq!(required("rename_budget"), ["id", "name"]);
    // A budget is defined by its name, its id, or both.
    assert!(!required("define_budget").contains(&"name".to_owned()));
    assert!(!required("define_budget").contains(&"id".to_owned()));
    assert_eq!(required("set_budget_alerts"), ["alerts", "id"]);
    assert_eq!(required("remove_price"), ["meter", "startsAt"]);
    assert_eq!(required("spend_report"), ["from", "granularity", "to"]);
    assert_eq!(required("create_key"), ["name", "role"]);
    assert_eq!(required("history"), Vec::<String>::new());
    let spend = input("spend_report");
    assert_eq!(spend["additionalProperties"], json!(false));
    assert!(spend["properties"]["filter"].is_object());
    assert!(spend["properties"]["groupBy"].is_object());
}

// Calling tools.

#[tokio::test]
async fn refuses_a_tool_it_doesnt_have_or_arguments_that_arent_an_object() {
    let mcp = Mcp::new().await;
    let unknown = request(&mcp, "tools/call", json!({ "name": "reserve" })).await;
    assert_eq!(unknown.error_code(), (StatusCode::OK, -32602));
    let array = request(
        &mcp,
        "tools/call",
        json!({ "name": "list_apps", "arguments": [1] }),
    )
    .await;
    assert_eq!(array.error_code(), (StatusCode::OK, -32602));
}

#[tokio::test]
async fn takes_absent_arguments_as_none() {
    let mcp = Mcp::new().await;
    let answer = request(&mcp, "tools/call", json!({ "name": "list_environments" })).await;
    assert_eq!(
        answer.result()["structuredContent"],
        json!({ "environments": ["production"] })
    );
}

/// Asserts `tool` with `arguments` succeeds with `result`.
async fn check(mcp: &Mcp, tool: &str, arguments: Value, result: Value) {
    assert_eq!(succeeds(mcp, tool, arguments).await, result, "{tool}");
}

#[tokio::test]
async fn does_what_each_tools_arguments_ask_of_the_organization() {
    let mcp = Mcp::new().await;
    let mcp = &mcp;
    check(mcp, "list_apps", json!({}), json!({ "apps": [] })).await;
    check(
        mcp,
        "define_app",
        json!({ "id": "nudge" }),
        json!({ "app": { "id": "nudge" } }),
    )
    .await;
    check(
        mcp,
        "list_apps",
        json!({}),
        json!({ "apps": [{ "id": "nudge" }] }),
    )
    .await;

    check(mcp, "list_meters", json!({}), json!({ "meters": [] })).await;
    let meter = json!({ "id": "tokens", "vendor": "openai", "vendorMeter": "gpt-5" });
    check(
        mcp,
        "define_meter",
        meter.clone(),
        json!({ "meter": meter.clone() }),
    )
    .await;
    check(mcp, "list_meters", json!({}), json!({ "meters": [meter] })).await;

    let price = json!({ "meter": "tokens", "startsAt": 0, "microdollars": 2_500_000, "units": 1_000_000, "tiers": null });
    let later = json!({ "meter": "tokens", "startsAt": 5, "microdollars": 3_000_000, "units": 1_000_000, "tiers": null });
    check(
        mcp,
        "set_price",
        price.clone(),
        json!({ "price": price.clone() }),
    )
    .await;
    check(
        mcp,
        "set_price",
        later.clone(),
        json!({ "price": later.clone() }),
    )
    .await;
    check(
        mcp,
        "list_prices",
        json!({}),
        json!({ "prices": [own_price(&price), own_price(&later)] }),
    )
    .await;
    check(
        mcp,
        "remove_price",
        json!({ "meter": "tokens", "startsAt": 5 }),
        json!({ "removed": { "meter": "tokens", "startsAt": 5 } }),
    )
    .await;
    check(
        mcp,
        "list_prices",
        json!({}),
        json!({ "prices": [own_price(&price)] }),
    )
    .await;

    check(mcp, "list_budgets", json!({}), json!({ "budgets": [] })).await;
    // Its limit in micro-dollars is its units at the price now: 2.5 micro-dollars each.
    // A new budget has the default alerts: spend reaching its limit, and on pace to.
    let defaults = json!([{ "kind": "spent", "percent": 100 }, { "kind": "pace", "percent": 100 }]);
    let early = json!([{ "kind": "spent", "percent": 50 }, { "kind": "spent", "percent": 90 }]);
    let budget_with = |name: &str, limit: u64, microdollars: u64, status: &str, alerts: &Value| {
        json!({ "budget": {
            "definition": {
                "id": "monthly", "name": name, "meters": ["tokens"], "unit": "units",
                "limit": limit, "app": "nudge", "environment": null,
                "labels": { "team": "growth" }, "splitBy": [],
                "window": { "length": { "_tag": "Months", "count": 1 }, "anchor": null },
            },
            "status": status, "alerts": alerts,
            "window": null, "anchor": null, "limitMicrodollars": microdollars, "spend": [],
        } })
    };
    let renamed = "Growth – monthly";
    let budget_in = |limit: u64, microdollars: u64, status: &str| {
        budget_with(renamed, limit, microdollars, status, &early)
    };
    let budget = |limit: u64, microdollars: u64| {
        budget_with("Growth tokens", limit, microdollars, "active", &defaults)
    };
    check(
        mcp,
        "define_budget",
        json!({
            "id": "monthly", "name": "Growth tokens", "meters": ["tokens"], "unit": "units",
            "limit": 4, "app": "nudge", "labels": { "team": "growth" }, "splitBy": [],
            "window": { "length": { "_tag": "Months", "count": 1 }, "anchor": null },
        }),
        budget(4, 10),
    )
    .await;
    check(mcp, "get_budget", json!({ "id": "monthly" }), budget(4, 10)).await;
    check(
        mcp,
        "set_budget_limit",
        json!({ "id": "monthly", "limit": 8 }),
        budget(8, 20),
    )
    .await;
    let listed = succeeds(mcp, "list_budgets", json!({})).await;
    assert_eq!(listed["budgets"], json!([budget(8, 20)["budget"]]));
    // Renamed, it keeps its id.
    check(
        mcp,
        "rename_budget",
        json!({ "id": "monthly", "name": renamed }),
        budget_with(renamed, 8, 20, "active", &defaults),
    )
    .await;
    // Alerts come back sorted, whatever order they were sent in.
    check(
        mcp,
        "set_budget_alerts",
        json!({ "id": "monthly", "alerts": [early[1], early[0]] }),
        budget_in(8, 20, "active"),
    )
    .await;
    check(
        mcp,
        "set_budget_status",
        json!({ "id": "monthly", "status": "frozen" }),
        budget_in(8, 20, "frozen"),
    )
    .await;
    check(
        mcp,
        "set_budget_status",
        json!({ "id": "monthly", "status": "archived" }),
        budget_in(8, 20, "archived"),
    )
    .await;
    let listed = succeeds(mcp, "list_budgets", json!({})).await;
    assert_eq!(
        listed["budgets"],
        json!([budget_in(8, 20, "archived")["budget"]])
    );

    check(mcp, "list_keys", json!({}), json!({ "keys": [] })).await;
    let created = succeeds(
        mcp,
        "create_key",
        json!({ "name": "ops", "role": "manager" }),
    )
    .await;
    let key = created["key"]["id"].clone();
    let keys = succeeds(mcp, "list_keys", json!({})).await;
    assert_eq!(keys["keys"].as_array().map(Vec::len), Some(1), "{keys}");
    assert_eq!(keys["keys"][0]["id"], key);
    check(
        mcp,
        "revoke_key",
        json!({ "id": key.clone() }),
        json!({ "revoked": key }),
    )
    .await;

    check(
        mcp,
        "remove_meter",
        json!({ "id": "tokens" }),
        json!({ "removed": "tokens" }),
    )
    .await;
    check(
        mcp,
        "remove_app",
        json!({ "id": "nudge" }),
        json!({ "removed": "nudge" }),
    )
    .await;

    // Every change is in the history, newest first, as the agent's person, through the agent,
    // by the name it registered with, and `before` pages back from a change.
    let history = succeeds(mcp, "history", json!({})).await;
    let entries = history["entries"].as_array().expect("entries");
    assert!(entries.len() > 2, "{history}");
    assert_eq!(entries[0]["change"]["_tag"], "AppRemoved", "{history}");
    let through_the_agent = json!({
        "_tag": "Person",
        "user": "user_admin",
        "through": { "_tag": "Agent", "client": "Test agent" },
    });
    assert!(
        entries
            .iter()
            .all(|entry| entry["actor"] == through_the_agent),
        "{history}"
    );
    let before = entries[1]["sequence"].clone();
    let older = succeeds(mcp, "history", json!({ "before": before })).await;
    assert_eq!(older["entries"][0], entries[2], "{older}");

    let members = succeeds(mcp, "list_members", json!({})).await;
    let people: Vec<&Value> = members["members"]
        .as_array()
        .expect("members")
        .iter()
        .map(|member| &member["person"])
        .collect();
    assert_eq!(people.len(), 2, "{members}");
}

#[tokio::test]
async fn creates_a_key_whose_secret_only_the_agent_holds() {
    let mcp = Mcp::new().await;
    succeeds(&mcp, "define_app", json!({ "id": "nudge" })).await;
    let created = succeeds(
        &mcp,
        "create_key",
        json!({ "name": "nudge-prod", "role": "spender", "app": "nudge" }),
    )
    .await;
    let secret = created["secret"].as_str().expect("a secret");
    assert!(secret.starts_with("tg_") && secret.len() == 46, "{secret}");
    let id = created["key"]["id"].as_str().expect("an id");
    assert_eq!(created["key"]["name"], "nudge-prod");
    assert_eq!(created["key"]["role"], "spender");
    assert_eq!(created["key"]["app"], "nudge");
    assert_eq!(created["key"]["environment"], "production");
    // The tenant holds only the secret's hash.
    let mut connection = mcp.connection().await;
    let stored: String =
        sqlx::query_scalar("SELECT hash FROM api_keys WHERE tenant_id = $1 AND id = $2")
            .bind(mcp.tenant.as_str())
            .bind(id)
            .fetch_one(&mut connection)
            .await
            .unwrap();
    assert_eq!(stored, sha256_hex(secret));
}

#[tokio::test]
async fn answers_a_declared_error_with_the_apis_envelope() {
    let mcp = Mcp::new().await;
    succeeds(
        &mcp,
        "define_meter",
        json!({ "id": "taken", "vendor": "openai", "vendorMeter": "x" }),
    )
    .await;
    let conflict = fails(
        &mcp,
        "define_meter",
        json!({ "id": "taken", "vendor": "openai", "vendorMeter": "y" }),
    )
    .await;
    assert_eq!(conflict["_tag"], "MeterConflict");
    assert_eq!(conflict["id"], "taken");
    assert!(conflict["message"].is_string());

    succeeds(&mcp, "define_app", json!({ "id": "keyed" })).await;
    succeeds(
        &mcp,
        "create_key",
        json!({ "name": "keyed", "role": "spender", "app": "keyed" }),
    )
    .await;
    let keyed = fails(&mcp, "remove_app", json!({ "id": "keyed" })).await;
    assert_eq!(keyed["_tag"], "AppHasKeys");

    let unknown = fails(
        &mcp,
        "define_budget",
        json!({
            "id": "b", "meters": ["taken"], "unit": "units", "limit": 1, "app": "ghost", "labels": {}, "splitBy": [],
            "window": { "length": { "_tag": "Months", "count": 1 }, "anchor": null },
        }),
    )
    .await;
    assert_eq!(
        (unknown["_tag"].as_str(), unknown["app"].as_str()),
        (Some("UnknownApp"), Some("ghost"))
    );
    let missing = fails(&mcp, "get_budget", json!({ "id": "missing" })).await;
    assert_eq!(missing["_tag"], "BudgetNotFound");
}

#[tokio::test]
async fn tells_a_member_their_role_forbids_a_change() {
    let mcp = Mcp::member().await;
    let refused = fails(&mcp, "define_app", json!({ "id": "nudge" })).await;
    assert_eq!(refused["_tag"], "Forbidden");
    assert!(refused["message"].is_string());
    // Reading is theirs to do.
    succeeds(&mcp, "list_apps", json!({})).await;
}

#[tokio::test]
async fn refuses_arguments_that_break_the_tools_schema_saying_where() {
    let mcp = Mcp::new().await;
    let negative = fails(
        &mcp,
        "set_budget_limit",
        json!({ "id": "monthly", "limit": -1 }),
    )
    .await;
    assert_eq!(negative["_tag"], "BadRequest");
    let message = negative["message"].as_str().expect("a message");
    assert!(message.starts_with("arguments.limit: "), "{message}");
    let extra = fails(&mcp, "list_apps", json!({ "x": 1 })).await;
    assert!(
        extra["message"].as_str().expect("a message").contains('x'),
        "{extra}"
    );
    let unknown_field = fails(&mcp, "define_app", json!({ "id": "nudge", "zzz": 1 })).await;
    assert_eq!(unknown_field["_tag"], "BadRequest");
    let bad_label = fails(
        &mcp,
        "define_budget",
        json!({
            "id": "b", "meters": ["tokens"], "unit": "units", "limit": 1, "labels": { "bad key!": "v" }, "splitBy": [],
            "window": { "length": { "_tag": "Months", "count": 1 }, "anchor": null },
        }),
    )
    .await;
    assert!(
        bad_label["message"]
            .as_str()
            .expect("a message")
            .starts_with("arguments.labels"),
        "{bad_label}"
    );
    let null_cursor = fails(&mcp, "history", json!({ "before": null })).await;
    assert!(
        null_cursor["message"]
            .as_str()
            .expect("a message")
            .starts_with("arguments.before"),
        "{null_cursor}"
    );
    let float = fails(
        &mcp,
        "remove_price",
        json!({ "meter": "tokens", "startsAt": 1.0 }),
    )
    .await;
    assert_eq!(float["_tag"], "BadRequest");
    // None of them reached the organization.
    let apps = succeeds(&mcp, "list_apps", json!({})).await;
    assert_eq!(apps, json!({ "apps": [] }));
}

#[tokio::test]
async fn a_failing_store_is_the_servers_failure_not_the_tools() {
    // Another session holds the apps table, so the call waits on it past the database timeout.
    let mcp = Mcp::with_timeout(admin_id(), Duration::from_millis(300)).await;
    let mut connection = mcp.connection().await;
    let mut held = connection.begin().await.unwrap();
    sqlx::query("LOCK TABLE apps IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *held)
        .await
        .unwrap();

    let answer = request(&mcp, "tools/call", json!({ "name": "list_apps" })).await;
    held.rollback().await.unwrap();

    assert_eq!(
        answer.error_code(),
        (StatusCode::INTERNAL_SERVER_ERROR, -32603)
    );
    let body = answer.body.expect("a body").to_string();
    assert!(!body.contains("lock"), "{body}");
}

#[tokio::test]
async fn refuses_a_person_removed_from_the_organization_while_their_call_waited() {
    let mcp = Mcp::new().await;
    let mut connection = mcp.connection().await;
    // The person is removed in a transaction not yet committed; the agent's token, which goes
    // with the membership, is still good until it commits, and the change waits on the
    // membership it would hold.
    let mut held = connection.begin().await.unwrap();
    sqlx::query("DELETE FROM memberships WHERE tenant_id = $1 AND person_id = 'user_admin'")
        .bind(mcp.tenant.as_str())
        .execute(&mut *held)
        .await
        .unwrap();

    let waiting = request(
        &mcp,
        "tools/call",
        json!({ "name": "define_app", "arguments": { "id": "late" } }),
    );
    let release = async {
        wait_for_a_lock_wait(&mcp).await;
        held.commit().await.unwrap();
    };
    let (answer, ()) = tokio::join!(waiting, release);

    let refused = answer.result();
    assert_eq!(refused["isError"], true, "{refused}");
    let error: Value =
        serde_json::from_str(refused["content"][0]["text"].as_str().expect("text")).unwrap();
    assert_eq!(error["_tag"], "Forbidden");
}

/// Waits until a call to the organization waits on a row another session holds.
async fn wait_for_a_lock_wait(mcp: &Mcp) {
    let mut connection = mcp.connection().await;
    for _ in 0..500 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(&mut connection)
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no call waited on a lock within five seconds");
}

// spend_report.

#[tokio::test]
async fn reports_spend_over_utc_calendar_periods() {
    let mcp = Mcp::new().await;
    let report = succeeds(
        &mcp,
        "spend_report",
        json!({
            "from": 3_600_000, "to": 259_200_005, "granularity": "day",
            "groupBy": [{ "_tag": "App" }],
        }),
    )
    .await;
    assert_eq!(
        report,
        json!({
            "keptSince": null,
            "periods": [
                { "start": 3_600_000, "end": 86_400_000 },
                { "start": 86_400_000, "end": 172_800_000 },
                { "start": 172_800_000, "end": 259_200_000 },
                { "start": 259_200_000, "end": 259_200_005 },
            ],
            "rows": [],
            "labelKeys": [],
        })
    );
}

#[tokio::test]
async fn reports_a_whole_range_as_one_period() {
    let mcp = Mcp::new().await;
    let report = succeeds(
        &mcp,
        "spend_report",
        json!({ "from": 10, "to": 20, "granularity": "total", "filter": { "meters": ["tokens"] } }),
    )
    .await;
    assert_eq!(report["periods"], json!([{ "start": 10, "end": 20 }]));
}

#[tokio::test]
async fn refuses_a_range_that_ends_before_it_starts_or_holds_too_many_periods() {
    let mcp = Mcp::new().await;
    let backwards = fails(
        &mcp,
        "spend_report",
        json!({ "from": 10, "to": 10, "granularity": "total" }),
    )
    .await;
    assert_eq!(backwards["_tag"], "BadRequest");
    assert!(
        backwards["message"]
            .as_str()
            .expect("a message")
            .contains("must come after `from`")
    );
    // 401 days from midnight is one period too many; 400 is the most.
    let day = 86_400_000_i64;
    let too_long = fails(
        &mcp,
        "spend_report",
        json!({ "from": 0, "to": 401 * day, "granularity": "day" }),
    )
    .await;
    let message = too_long["message"].as_str().expect("a message");
    assert!(
        message.contains("more than 400 periods of a day"),
        "{message}"
    );
    succeeds(
        &mcp,
        "spend_report",
        json!({ "from": 0, "to": 400 * day, "granularity": "day" }),
    )
    .await;
}

#[tokio::test]
async fn refuses_grouping_by_a_facet_twice() {
    let mcp = Mcp::new().await;
    let twice = fails(&mcp, "spend_report", json!({
        "from": 0, "to": 10, "granularity": "total", "groupBy": [{ "_tag": "App" }, { "_tag": "App" }],
    }))
    .await;
    let message = twice["message"].as_str().expect("a message");
    assert!(message.starts_with("arguments.groupBy: "), "{message}");
}

// Where services call the API.

#[tokio::test]
async fn tells_an_agent_where_its_organizations_services_call_the_api() {
    let mcp = Mcp::new().await;
    let endpoint = succeeds(&mcp, "get_api_endpoint", json!({})).await;
    assert_eq!(
        endpoint,
        json!({
            "organization": mcp.tenant.to_string(),
            "endpoint": format!("https://tidegate.example/tenants/{}", mcp.tenant),
            "openapi": "https://tidegate.example/openapi.json",
        })
    );
}
