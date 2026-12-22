//! The OAuth authorization server agents sign in through, over HTTP, and the consent page's API
//! What a registration, an authorization
//! request, or a token request must be, and each error's words, are `domain_oauth`'s; the
//! clients, codes, and grants in Postgres are `store_accounts`'. This is the flow joining them:
//! register, consent, code, tokens, refresh, and the MCP endpoint taking the token.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::StatusCode;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use tidegate_domain::config::LoadConfig;
use tidegate_domain::credentials::{MAX_UNUSED_CLIENTS, pkce_challenge};
use tidegate_domain::ids::{PersonId, TenantId};
use tidegate_domain::load::{REGISTRATIONS_PER_ADDRESS, REGISTRATIONS_PER_REPLICA, Rate};
use tidegate_server::clearing::clear_once;
use tidegate_server::{AppState, router};
use tidegate_store::accounts::CodeRequest;
use url::Url;

use crate::server_sign_in::{Fixture, ORIGIN};
use crate::server_support::{Answer, send};

const CORS: [(&str, &str); 4] = [
    ("access-control-allow-origin", "*"),
    ("access-control-allow-methods", "GET, POST, OPTIONS"),
    (
        "access-control-allow-headers",
        "authorization, content-type, mcp-protocol-version",
    ),
    ("access-control-max-age", "86400"),
];

/// Asserts `answer` carries every cross-origin header.
#[track_caller]
fn assert_cors(answer: &Answer) {
    for (name, value) in CORS {
        assert_eq!(answer.header(name), value, "{name} on {answer:?}");
    }
}

/// A PKCE verifier and its S256 challenge.
fn pkce(seed: &str) -> (String, String) {
    let verifier = format!("{seed:-<43}");
    let challenge = pkce_challenge(&verifier);
    (verifier, challenge)
}

/// A form, encoded.
fn form(fields: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish()
}

/// A POST of a form to the token endpoint.
async fn token_request(fixture: &Fixture, fields: &[(&str, &str)]) -> Answer {
    send(
        &fixture.app,
        "POST",
        "/oauth/token",
        &[("content-type", "application/x-www-form-urlencoded")],
        form(fields),
    )
    .await
}

/// Asserts `answer` is the OAuth error `error` with `status`, and returns its description.
#[track_caller]
fn assert_oauth_error(answer: &Answer, status: u16, error: &str) -> String {
    assert_eq!(answer.status.as_u16(), status, "{answer:?}");
    assert_eq!(answer.header("cache-control"), "no-store");
    assert_cors(answer);
    let body = answer.json();
    assert_eq!(body["error"], error, "{body}");
    body["error_description"].as_str().unwrap().to_owned()
}

/// A POST of JSON to an account endpoint, as the person whose session is `token`.
async fn as_person(fixture: &Fixture, token: &str, path: &str, body: &Value) -> Answer {
    let authorization = format!("Bearer {token}");
    send(
        &fixture.app,
        "POST",
        path,
        &[
            ("authorization", &authorization),
            ("content-type", "application/json"),
        ],
        body.to_string(),
    )
    .await
}

/// A registered agent's client id.
async fn register(fixture: &Fixture, redirect_uri: &str) -> String {
    fixture
        .state
        .accounts
        .register_client("Agent", &[redirect_uri.to_owned()])
        .await
        .unwrap()
        .id
}

/// An MCP `tools/list`, as a 2026-07-28 client sends it, with `token` as its bearer token.
async fn tools_list(fixture: &Fixture, token: &str) -> StatusCode {
    let authorization = format!("Bearer {token}");
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": { "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
            "io.modelcontextprotocol/clientInfo": { "name": "tests", "version": "1.0.0" },
        } },
    });
    send(
        &fixture.app,
        "POST",
        "/mcp",
        &[
            ("authorization", &authorization),
            ("content-type", "application/json"),
            ("accept", "application/json, text/event-stream"),
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "tools/list"),
        ],
        body.to_string(),
    )
    .await
    .status
}

/// An organization with an admin and a member, the member's session, and both their ids.
struct People {
    tenant: TenantId,
    admin: PersonId,
    member: PersonId,
    session: String,
}

async fn people(fixture: &Fixture) -> People {
    let (tenant, admin) = fixture.organization("admin@example.test").await;
    let member = fixture
        .add_member(&tenant, &admin, "member@example.test")
        .await;
    let session = fixture
        .session("google-member", "member@example.test")
        .await;
    People {
        tenant,
        admin,
        member,
        session,
    }
}

/// The tokens a code was traded for.
struct Tokens {
    access: String,
    refresh: String,
}

impl Tokens {
    fn of(answer: &Answer) -> Self {
        assert_eq!(answer.status, StatusCode::OK, "{answer:?}");
        let body = answer.json();
        Self {
            access: body["access_token"].as_str().unwrap().to_owned(),
            refresh: body["refresh_token"].as_str().unwrap().to_owned(),
        }
    }
}

/// Tokens for an agent the member let into their organization, issued by the store directly.
async fn agent_tokens(fixture: &Fixture, people: &People) -> (String, Tokens) {
    let client = register(fixture, "http://localhost/cb").await;
    let (verifier, challenge) = pkce("agent");
    let code = fixture
        .state
        .accounts
        .issue_code(&CodeRequest {
            client: client.clone(),
            tenant: people.tenant.clone(),
            person: people.member.clone(),
            redirect_uri: "http://localhost/cb".to_owned(),
            code_challenge: challenge,
        })
        .await
        .unwrap()
        .unwrap();
    let answer = token_request(
        fixture,
        &[
            ("grant_type", "authorization_code"),
            ("code", code.expose()),
            ("client_id", &client),
            ("redirect_uri", "http://localhost/cb"),
            ("code_verifier", &verifier),
        ],
    )
    .await;
    (client, Tokens::of(&answer))
}

#[tokio::test]
async fn says_where_everything_is_as_rfc_8414_lays_it_out() {
    let fixture = Fixture::new().await;

    let answer = send(
        &fixture.app,
        "GET",
        "/.well-known/oauth-authorization-server",
        &[],
        Body::empty(),
    )
    .await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_cors(&answer);
    assert!(answer.headers.get("cache-control").is_none());
    assert_eq!(
        answer.json(),
        json!({
            "issuer": ORIGIN,
            "authorization_endpoint": format!("{ORIGIN}/oauth/authorize"),
            "token_endpoint": format!("{ORIGIN}/oauth/token"),
            "registration_endpoint": format!("{ORIGIN}/oauth/register"),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"],
            "authorization_response_iss_parameter_supported": true,
        })
    );
}

#[tokio::test]
async fn tells_an_agent_where_to_sign_in_for_the_mcp_endpoint() {
    let fixture = Fixture::new().await;

    let answer = send(
        &fixture.app,
        "GET",
        "/.well-known/oauth-protected-resource/mcp",
        &[],
        Body::empty(),
    )
    .await;

    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.header("access-control-allow-origin"), "*");
    assert!(answer.headers.get("access-control-allow-methods").is_none());
    assert_eq!(
        answer.json(),
        json!({
            "resource": format!("{ORIGIN}/mcp"),
            "resource_name": "Tidegate",
            "authorization_servers": [ORIGIN],
            "bearer_methods_supported": ["header"],
        })
    );
}

#[tokio::test]
async fn answers_preflights_for_agents_in_browsers() {
    let fixture = Fixture::new().await;
    for path in [
        "/.well-known/oauth-authorization-server",
        "/oauth/register",
        "/oauth/token",
    ] {
        let answer = send(&fixture.app, "OPTIONS", path, &[], Body::empty()).await;
        assert_eq!(answer.status, StatusCode::NO_CONTENT, "{path}");
        assert_cors(&answer);
        assert_eq!(answer.body, "", "{path}");
    }
}

#[tokio::test]
async fn registers_an_agent_lets_its_person_in_on_the_consent_page_and_gives_it_tokens() {
    let fixture = Fixture::new().await;
    let people = people(&fixture).await;

    let registered = send(
        &fixture.app,
        "POST",
        "/oauth/register",
        &[("content-type", "application/json")],
        json!({
            "client_name": "Claude Code",
            "redirect_uris": ["http://localhost:4567/callback"],
            "token_endpoint_auth_method": "client_secret_post",
        })
        .to_string(),
    )
    .await;
    assert_eq!(registered.status, StatusCode::CREATED, "{registered:?}");
    assert_eq!(registered.header("cache-control"), "no-store");
    assert_cors(&registered);
    let client = registered.json();
    assert_eq!(client["client_name"], "Claude Code");
    assert_eq!(
        client["redirect_uris"],
        json!(["http://localhost:4567/callback"])
    );
    assert_eq!(client["token_endpoint_auth_method"], "none");
    assert_eq!(
        client["grant_types"],
        json!(["authorization_code", "refresh_token"])
    );
    assert!(client["client_id_issued_at"].as_i64().unwrap() > 1_700_000_000);
    let client_id = client["client_id"].as_str().unwrap().to_owned();
    let evil = send(
        &fixture.app,
        "POST",
        "/oauth/register",
        &[("content-type", "application/json")],
        json!({ "redirect_uris": ["http://evil.example.com/"] }).to_string(),
    )
    .await;
    assert_oauth_error(&evil, 400, "invalid_redirect_uri");

    // The consent page checks the request as the person, then lets the agent in.
    let (verifier, challenge) = pkce("claude-code");
    let request = json!({
        "clientId": client_id,
        // Another port than it registered, as a native agent listens on whichever is free.
        "redirectUri": "http://localhost:9999/callback",
        "responseType": "code",
        "codeChallenge": challenge,
        "codeChallengeMethod": "S256",
        "state": "the-state",
        "resource": format!("{ORIGIN}/mcp"),
    });
    let checked = as_person(
        &fixture,
        &people.session,
        "/account/authorizations/check",
        &request,
    )
    .await;
    assert_eq!(checked.status, StatusCode::OK, "{checked:?}");
    assert_eq!(
        checked.json(),
        json!({
            "_tag": "Valid",
            "client": { "name": "Claude Code" },
            "redirectUri": "http://localhost:9999/callback",
        })
    );
    let (elsewhere, _) = fixture.organization("someone@example.test").await;
    let not_theirs = as_person(
        &fixture,
        &people.session,
        "/account/authorizations",
        &json!({ "request": request, "decision": { "_tag": "Allow", "organization": elsewhere } }),
    )
    .await;
    not_theirs.envelope(403, "Forbidden");
    let decided = as_person(
        &fixture,
        &people.session,
        "/account/authorizations",
        &json!({ "request": request, "decision": { "_tag": "Allow", "organization": people.tenant } }),
    )
    .await;
    assert_eq!(decided.status, StatusCode::OK, "{decided:?}");
    let decided = decided.json();
    assert_eq!(decided["_tag"], "Redirect");
    let back = Url::parse(decided["to"].as_str().unwrap()).unwrap();
    assert_eq!(
        &back[..url::Position::AfterPath],
        "http://localhost:9999/callback"
    );
    let query: HashMap<_, _> = back.query_pairs().into_owned().collect();
    assert_eq!(query["state"], "the-state");
    assert_eq!(query["iss"], ORIGIN);
    let code = query["code"].clone();
    assert!(code.starts_with("tgc_"), "{code}");

    // The code is good only with its verifier, and only once.
    let exchange = [
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("client_id", client_id.as_str()),
        ("redirect_uri", "http://localhost:9999/callback"),
        ("code_verifier", verifier.as_str()),
    ];
    let issued = token_request(&fixture, &exchange).await;
    assert_eq!(issued.header("cache-control"), "no-store");
    assert_eq!(issued.header("pragma"), "no-cache");
    assert_cors(&issued);
    let body = issued.json();
    assert_eq!(body["token_type"], "Bearer");
    assert_eq!(body["expires_in"], 3600);
    let first = Tokens::of(&issued);
    assert!(first.access.starts_with("tga_") && first.refresh.starts_with("tgr_"));
    let replayed = token_request(&fixture, &exchange).await;
    assert_eq!(
        assert_oauth_error(&replayed, 400, "invalid_grant"),
        "The code is not valid for this request."
    );

    // The agent acts as its person, in the organization they chose.
    assert_eq!(tools_list(&fixture, &first.access).await, StatusCode::OK);

    // A refresh replaces both tokens.
    let refresh = |token: String| {
        let client_id = client_id.clone();
        let fixture = &fixture;
        async move {
            token_request(
                fixture,
                &[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", &token),
                    ("client_id", &client_id),
                ],
            )
            .await
        }
    };
    let refreshed = refresh(first.refresh.clone()).await;
    assert_eq!(refreshed.header("cache-control"), "no-store");
    let second = Tokens::of(&refreshed);
    assert_ne!(second.access, first.access);
    assert_ne!(second.refresh, first.refresh);
    assert_eq!(
        tools_list(&fixture, &first.access).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(tools_list(&fixture, &second.access).await, StatusCode::OK);

    // The replaced refresh token, presented again, was stolen or the new one was: the grant ends.
    let reused = refresh(first.refresh.clone()).await;
    assert_eq!(
        assert_oauth_error(&reused, 400, "invalid_grant"),
        "The refresh token is not valid; sign in again."
    );
    assert_eq!(
        tools_list(&fixture, &second.access).await,
        StatusCode::UNAUTHORIZED
    );
    assert_oauth_error(&refresh(second.refresh.clone()).await, 400, "invalid_grant");
}

#[tokio::test]
async fn refuses_a_code_without_its_verifier_or_for_another_agent_or_address() {
    let fixture = Fixture::new().await;
    let people = people(&fixture).await;
    let client = register(&fixture, "http://localhost/cb").await;
    let (verifier, challenge) = pkce("verifier");
    let issue = async || {
        fixture
            .state
            .accounts
            .issue_code(&CodeRequest {
                client: client.clone(),
                tenant: people.tenant.clone(),
                person: people.member.clone(),
                redirect_uri: "http://localhost/cb".to_owned(),
                code_challenge: challenge.clone(),
            })
            .await
            .unwrap()
            .unwrap()
            .expose()
            .to_owned()
    };
    let exchange = async |code: &str, overrides: &[(&str, &str)]| {
        let mut fields: Vec<(&str, &str)> = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", &client),
            ("redirect_uri", "http://localhost/cb"),
            ("code_verifier", &verifier),
        ];
        for (name, value) in overrides {
            fields.retain(|(field, _)| field != name);
            fields.push((name, value));
        }
        token_request(&fixture, &fields).await
    };
    let (other_verifier, _) = pkce("another");

    for overrides in [
        [("code_verifier", other_verifier.as_str())],
        [("client_id", "client_other")],
        [("redirect_uri", "http://localhost:1/cb")],
    ] {
        let code = issue().await;
        let refused = exchange(&code, &overrides).await;
        assert_oauth_error(&refused, 400, "invalid_grant");
        // A mismatch uses the code up: the right request can't redeem it after.
        let after = exchange(&code, &[]).await;
        assert_oauth_error(&after, 400, "invalid_grant");
    }

    let code = issue().await;
    let other_resource = format!("{ORIGIN}/other");
    assert_eq!(
        assert_oauth_error(
            &exchange(&code, &[("resource", &other_resource)]).await,
            400,
            "invalid_target"
        ),
        format!("Tokens are only for {ORIGIN}/mcp.")
    );
    assert_oauth_error(
        &exchange(&code, &[("grant_type", "password")]).await,
        400,
        "unsupported_grant_type",
    );
    // A malformed verifier is refused before the code is looked up, so it isn't used up.
    assert_oauth_error(
        &exchange(&code, &[("code_verifier", "short")]).await,
        400,
        "invalid_request",
    );
    // So the code, refused three times without being redeemed, still trades for tokens, here
    // naming its client through HTTP Basic rather than the form.
    let basic = format!("Basic {}", STANDARD.encode(format!("{client}:")));
    let fields = form(&[
        ("grant_type", "authorization_code"),
        ("code", &code),
        ("redirect_uri", "http://localhost/cb"),
        ("code_verifier", &verifier),
    ]);
    let traded = send(
        &fixture.app,
        "POST",
        "/oauth/token",
        &[("authorization", &basic)],
        fields,
    )
    .await;
    Tokens::of(&traded);
}

#[tokio::test]
async fn refuses_a_token_request_that_names_no_client() {
    let fixture = Fixture::new().await;

    // A JSON body is no form, so it names nothing.
    let answer = send(
        &fixture.app,
        "POST",
        "/oauth/token",
        &[("content-type", "application/json")],
        json!({ "client_id": "client_x", "grant_type": "refresh_token" }).to_string(),
    )
    .await;

    assert_eq!(
        assert_oauth_error(&answer, 401, "invalid_client"),
        "Name the client_id."
    );
}

#[tokio::test]
async fn ends_an_agents_grant_when_its_person_leaves_the_organization() {
    let fixture = Fixture::new().await;
    let people = people(&fixture).await;
    let (client, tokens) = agent_tokens(&fixture, &people).await;
    assert_eq!(tools_list(&fixture, &tokens.access).await, StatusCode::OK);

    fixture
        .state
        .tenants
        .get(people.tenant.clone())
        .remove_member(
            &crate::support::session_caller(people.admin.clone()),
            &people.member,
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert_eq!(
        tools_list(&fixture, &tokens.access).await,
        StatusCode::UNAUTHORIZED
    );
    let refreshed = token_request(
        &fixture,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &tokens.refresh),
            ("client_id", &client),
        ],
    )
    .await;
    assert_oauth_error(&refreshed, 400, "invalid_grant");
}

/// A request without a body to an account endpoint, as the person whose session is `token`.
async fn as_person_to(fixture: &Fixture, token: &str, method: &str, path: &str) -> Answer {
    let authorization = format!("Bearer {token}");
    send(
        &fixture.app,
        method,
        path,
        &[("authorization", &authorization)],
        Body::empty(),
    )
    .await
}

#[tokio::test]
async fn lists_a_persons_agents_and_disconnects_one_whose_tokens_then_stop_at_once() {
    let fixture = Fixture::new().await;
    let people = people(&fixture).await;
    let (client, tokens) = agent_tokens(&fixture, &people).await;
    assert_eq!(tools_list(&fixture, &tokens.access).await, StatusCode::OK);

    let listed = as_person_to(&fixture, &people.session, "GET", "/account/agents").await;
    assert_eq!(listed.status, StatusCode::OK, "{listed:?}");
    let agents = listed.json();
    let id = agents[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        agents,
        json!([{
            "id": id,
            "name": "Agent",
            "organization": { "id": people.tenant.as_str(), "name": "Test" },
            "createdAt": agents[0]["createdAt"],
            "expiresAt": agents[0]["expiresAt"],
        }])
    );
    assert_eq!(
        agents[0]["expiresAt"].as_i64().unwrap() - agents[0]["createdAt"].as_i64().unwrap(),
        tidegate_domain::credentials::GRANT_LIFETIME_MS
    );

    // Another person's agent is not found, and keeps working.
    let admin = fixture.session("google-admin", "admin@example.test").await;
    let path = format!("/account/agents/{id}");
    as_person_to(&fixture, &admin, "DELETE", &path)
        .await
        .envelope(404, "AgentNotFound");
    assert_eq!(tools_list(&fixture, &tokens.access).await, StatusCode::OK);
    // A key is no person, and has no agents.
    as_person_to(
        &fixture,
        crate::server_support::SOME_KEY,
        "GET",
        "/account/agents",
    )
    .await
    .envelope(403, "Forbidden");

    let disconnected = as_person_to(&fixture, &people.session, "DELETE", &path).await;
    assert_eq!(
        disconnected.status,
        StatusCode::NO_CONTENT,
        "{disconnected:?}"
    );

    // Its next MCP call is refused as an unknown token's would be, and so is its refresh.
    assert_eq!(
        tools_list(&fixture, &tokens.access).await,
        StatusCode::UNAUTHORIZED
    );
    let refreshed = token_request(
        &fixture,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &tokens.refresh),
            ("client_id", &client),
        ],
    )
    .await;
    assert_oauth_error(&refreshed, 400, "invalid_grant");
    assert_eq!(
        as_person_to(&fixture, &people.session, "GET", "/account/agents")
            .await
            .json(),
        json!([])
    );
    as_person_to(&fixture, &people.session, "DELETE", &path)
        .await
        .envelope(404, "AgentNotFound");
    as_person_to(
        &fixture,
        &people.session,
        "DELETE",
        "/account/agents/not-a-grant",
    )
    .await
    .envelope(400, "BadRequest");
}

#[tokio::test]
async fn refuses_a_code_whose_person_left_before_it_was_traded() {
    let fixture = Fixture::new().await;
    let people = people(&fixture).await;
    let client = register(&fixture, "http://localhost/cb").await;
    let (verifier, challenge) = pkce("leaver");
    let code = fixture
        .state
        .accounts
        .issue_code(&CodeRequest {
            client: client.clone(),
            tenant: people.tenant.clone(),
            person: people.member.clone(),
            redirect_uri: "http://localhost/cb".to_owned(),
            code_challenge: challenge,
        })
        .await
        .unwrap()
        .unwrap();

    fixture
        .state
        .tenants
        .get(people.tenant.clone())
        .remove_member(
            &crate::support::session_caller(people.admin.clone()),
            &people.member,
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let answer = token_request(
        &fixture,
        &[
            ("grant_type", "authorization_code"),
            ("code", code.expose()),
            ("client_id", &client),
            ("redirect_uri", "http://localhost/cb"),
            ("code_verifier", &verifier),
        ],
    )
    .await;

    // Removing the membership removed the code with it.
    assert_oauth_error(&answer, 400, "invalid_grant");
}

#[tokio::test]
async fn sends_a_declining_person_back_to_the_agent_with_access_denied() {
    let fixture = Fixture::new().await;
    let people = people(&fixture).await;
    let client = register(&fixture, "https://agent.example.com/cb").await;
    let (_, challenge) = pkce("declined");
    let request = json!({
        "clientId": client,
        "redirectUri": "https://agent.example.com/cb",
        "responseType": "code",
        "codeChallenge": challenge,
        "codeChallengeMethod": "S256",
        "state": "s",
    });

    let decided = as_person(
        &fixture,
        &people.session,
        "/account/authorizations",
        &json!({ "request": request, "decision": { "_tag": "Deny" } }),
    )
    .await;

    assert_eq!(decided.status, StatusCode::OK, "{decided:?}");
    assert_eq!(
        decided.json(),
        json!({
            "_tag": "Redirect",
            "to": "https://agent.example.com/cb?error=access_denied&error_description=The+person+declined.&state=s&iss=http%3A%2F%2F127.0.0.1%3A8080",
        })
    );
    let codes: i64 = sqlx::query_scalar("SELECT count(*) FROM oauth_codes")
        .fetch_one(&fixture.database.pool)
        .await
        .unwrap();
    assert_eq!(codes, 0);
}

#[tokio::test]
async fn tells_the_consent_page_what_it_makes_of_each_request() {
    let fixture = Fixture::new().await;
    let people = people(&fixture).await;
    let client = register(&fixture, "https://agent.example.com/cb").await;
    let check = async |request: Value| {
        let answer = as_person(
            &fixture,
            &people.session,
            "/account/authorizations/check",
            &request,
        )
        .await;
        assert_eq!(answer.status, StatusCode::OK, "{answer:?}");
        answer.json()
    };

    // An address it never registered is never one to send anyone to.
    assert_eq!(
        check(json!({ "clientId": client, "redirectUri": "https://evil.example.com/cb" })).await,
        json!({
            "_tag": "Invalid",
            "message": "This agent asked to be sent back to an address it didn't register.",
        })
    );
    assert_eq!(
        check(
            json!({ "clientId": "client_unknown", "redirectUri": "https://agent.example.com/cb" })
        )
        .await["_tag"],
        "Invalid"
    );
    // A request that may go back to the agent goes back with the error.
    assert_eq!(
        check(json!({
            "clientId": client,
            "redirectUri": "https://agent.example.com/cb",
            "responseType": "token",
            "state": "s",
        }))
        .await,
        json!({
            "_tag": "Redirect",
            "to": "https://agent.example.com/cb?error=unsupported_response_type&error_description=Only+the+authorization+code+flow+is+supported.&state=s&iss=http%3A%2F%2F127.0.0.1%3A8080",
        })
    );
}

#[tokio::test]
async fn takes_the_consent_api_only_from_a_signed_in_person() {
    let fixture = Fixture::new().await;
    let request = json!({ "clientId": "client_x" });

    let anonymous = send(
        &fixture.app,
        "POST",
        "/account/authorizations/check",
        &[("content-type", "application/json")],
        request.to_string(),
    )
    .await;
    let key = as_person(
        &fixture,
        crate::server_support::SOME_KEY,
        "/account/authorizations/check",
        &request,
    )
    .await;
    let decided_with_key = as_person(
        &fixture,
        crate::server_support::SOME_KEY,
        "/account/authorizations",
        &json!({ "request": request, "decision": { "_tag": "Deny" } }),
    )
    .await;

    anonymous.envelope(401, "Unauthorized");
    key.envelope(403, "Forbidden");
    decided_with_key.envelope(403, "Forbidden");
}

/// The server behind one proxy, whose header it takes each caller's address from.
fn behind_a_proxy(fixture: &Fixture) -> AppState {
    let config = LoadConfig {
        proxy_hops: 1,
        ..LoadConfig::for_pool(10)
    };
    fixture.state.clone().with_load(&config)
}

/// Registers an agent with `app`, as a proxy forwards it from `address`.
async fn register_from(app: &Router, address: &str) -> Answer {
    send(
        app,
        "POST",
        "/oauth/register",
        &[
            ("content-type", "application/json"),
            ("x-forwarded-for", address),
        ],
        json!({ "redirect_uris": ["http://localhost/cb"] }).to_string(),
    )
    .await
}

/// How many agents are registered.
async fn clients(fixture: &Fixture) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM oauth_clients")
        .fetch_one(&fixture.database.pool)
        .await
        .unwrap()
}

fn now() -> Instant {
    #[expect(
        clippy::disallowed_methods,
        reason = "the tests bound how many turns came back while they ran"
    )]
    Instant::now()
}

/// Asserts that of `answers`, which took `elapsed` to come, `rate` allowed its burst and at most as
/// many more as came back meanwhile, and that each refusal says when to try again. Answers how many
/// it allowed.
#[track_caller]
fn assert_limited(answers: &[Answer], rate: Rate, elapsed: Duration) -> i64 {
    let (allowed, refused): (Vec<_>, Vec<_>) = answers
        .iter()
        .partition(|answer| answer.status == StatusCode::CREATED);
    let burst = usize::try_from(rate.burst).unwrap();
    let back = usize::try_from(elapsed.as_nanos() / rate.every.as_nanos()).unwrap();
    assert!(
        (burst..=burst + back).contains(&allowed.len()),
        "{} allowed, of a burst of {burst} and {back} more",
        allowed.len()
    );
    assert!(!refused.is_empty(), "none was refused in {elapsed:?}");
    for answer in refused {
        let why = assert_oauth_error(answer, 429, "temporarily_unavailable");
        assert_eq!(
            why,
            "Too many agents are registering. Try again in 1 second."
        );
        assert_eq!(answer.header("retry-after"), "1");
    }
    i64::try_from(allowed.len()).unwrap()
}

#[tokio::test]
async fn registers_so_many_agents_from_one_address_at_once_storing_nothing_for_the_rest() {
    let fixture = Fixture::new().await;
    let app = router(behind_a_proxy(&fixture));
    let started = now();
    let mut answers = Vec::new();
    // Addresses in one /64, which are one caller's.
    for n in 0..2 * REGISTRATIONS_PER_ADDRESS.burst {
        answers.push(register_from(&app, &format!("2001:db8::{n:x}")).await);
    }

    let allowed = assert_limited(&answers, REGISTRATIONS_PER_ADDRESS, started.elapsed());

    assert_eq!(clients(&fixture).await, allowed);
    // Another address still may.
    let other = register_from(&app, "2001:db8:0:1::1").await;
    assert_eq!(other.status, StatusCode::CREATED, "{other:?}");
    // One that isn't valid is told what is wrong with it, and counts for nothing.
    let invalid = send(
        &app,
        "POST",
        "/oauth/register",
        &[("x-forwarded-for", "2001:db8::1")],
        "{}",
    )
    .await;
    assert_oauth_error(&invalid, 400, "invalid_client_metadata");
}

#[tokio::test]
async fn registers_so_many_agents_from_every_address_together() {
    let fixture = Fixture::new().await;
    let app = router(behind_a_proxy(&fixture));
    let started = now();
    let mut answers = Vec::new();
    for n in 0..2 * REGISTRATIONS_PER_REPLICA.burst {
        answers.push(register_from(&app, &format!("192.0.2.{n}")).await);
    }

    let allowed = assert_limited(&answers, REGISTRATIONS_PER_REPLICA, started.elapsed());

    assert_eq!(clients(&fixture).await, allowed);
}

#[tokio::test]
async fn an_address_is_forgotten_once_it_may_register_as_many_at_once_as_any_other() {
    let fixture = Fixture::new().await;
    let state = behind_a_proxy(&fixture);
    let gate = state.load.clone();
    let app = router(state);
    for n in 0..10 {
        register_from(&app, &format!("192.0.2.{n}")).await;
    }
    register_from(&app, "192.0.2.9").await;
    assert!(gate.registering() > 1);

    // Every address's turns come back, though not one that registers now's.
    tokio::time::pause();
    tokio::time::advance(REGISTRATIONS_PER_ADDRESS.every * 2).await;
    tokio::time::resume();
    register_from(&app, "192.0.2.10").await;

    assert_eq!(gate.registering(), 1);
}

#[tokio::test]
async fn registering_leaves_the_clearing_to_its_task_which_logs_what_it_cleared() {
    let fixture = Fixture::new().await;
    // One more than are kept, before this one registers.
    sqlx::query(
        "INSERT INTO oauth_clients SELECT 'old-' || n, 'Agent', '[]', n
         FROM generate_series(1, $1) n",
    )
    .bind(MAX_UNUSED_CLIENTS + 1)
    .execute(&fixture.database.pool)
    .await
    .unwrap();
    let registered = register_from(&fixture.app, "192.0.2.1").await;
    assert_eq!(registered.status, StatusCode::CREATED, "{registered:?}");
    assert_eq!(clients(&fixture).await, MAX_UNUSED_CLIENTS + 2);

    clear_once(&fixture.state).await;
    // Again, with nothing to clear or say.
    clear_once(&fixture.state).await;

    assert_eq!(clients(&fixture).await, MAX_UNUSED_CLIENTS);
    let lines: Vec<Value> = fixture
        .lines
        .all()
        .into_iter()
        .filter(|line| line["message"] != "request")
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(
        lines[0]["message"],
        "Cleared expired sign-ins and unused agents"
    );
    assert_eq!(
        (&lines[0]["clients"], &lines[0]["sessions"]),
        (&json!(2), &json!(0))
    );
}
