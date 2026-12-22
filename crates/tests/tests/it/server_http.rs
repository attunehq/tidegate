//! The transport: routing misses, the error envelope, and the extractors' refusals, through the
//! real router. Each request here stops before a handler's body: the credential, path, query, or
//! body is refused first, which is what is under test.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::response::IntoResponse;
use tidegate_domain::errors::{Denied, Never, ReserveError};
use tidegate_domain::ids::{BudgetId, BudgetName, LabelKey, LabelValue, MeterId};
use tidegate_domain::maps::Split;
use tidegate_domain::model::{BudgetUnit, Window};
use tidegate_server::http::error::{ApiError, panicked};
use tidegate_server::log::ErrorCause;
use tidegate_store::tenants::StoreError;

use crate::server_support::{Answer, SOME_KEY, app, get, send};

const RESERVATIONS: &str = "/tenants/org_a/reservations";

/// A `POST` of `body` to `uri`, with the key and the given content type.
async fn post(uri: &str, content_type: Option<&str>, body: impl Into<Body>) -> Answer {
    let (app, _) = app();
    let authorization = format!("Bearer {SOME_KEY}");
    let mut headers = vec![("authorization", authorization.as_str())];
    if let Some(content_type) = content_type {
        headers.push(("content-type", content_type));
    }
    send(&app, "POST", uri, &headers, body).await
}

/// A JSON `POST` of `body` to the reservations, refused with 400; its message.
async fn bad_reservation(body: &str) -> String {
    post(RESERVATIONS, Some("application/json"), body.to_owned())
        .await
        .envelope(400, "BadRequest")
}

#[tokio::test]
async fn an_unknown_address_is_404() {
    let (app, _) = app();
    for path in ["/nope", "/tenants/org_a/nope"] {
        get(&app, path).await.envelope(404, "NotFound");
    }
}

#[tokio::test]
async fn a_known_address_asked_with_another_method_is_405_with_allow() {
    let (app, _) = app();
    let answer = send(&app, "POST", "/health", &[], "").await;
    answer.envelope(405, "MethodNotAllowed");
    assert_eq!(answer.header("allow"), "GET,HEAD");
}

#[tokio::test]
async fn a_call_without_a_credential_is_401_with_a_bearer_challenge() {
    let (app, _) = app();
    for authorization in [
        None,
        Some("Basic dXNlcjpwYXNz"),
        Some("Bearer not-a-token"),
        Some("Bearer tga_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"),
        Some("Bearer"),
    ] {
        let headers: Vec<(&str, &str)> = authorization
            .map(|value| ("authorization", value))
            .into_iter()
            .collect();
        let answer = send(&app, "GET", "/tenants/org_a/budgets", &headers, "").await;
        answer.envelope(401, "Unauthorized");
        assert_eq!(
            answer.header("www-authenticate"),
            "Bearer",
            "{authorization:?}"
        );
    }
    // Authentication runs before anything is decoded: a bad tenant and body are still 401.
    let answer = send(&app, "POST", "/tenants/bad/reservations", &[], "{garbage").await;
    answer.envelope(401, "Unauthorized");
}

#[tokio::test]
async fn an_api_key_is_403_on_a_person_s_account() {
    let (app, _) = app();
    let authorization = format!("Bearer {SOME_KEY}");
    let headers = [("authorization", authorization.as_str())];
    send(&app, "GET", "/account", &headers, "")
        .await
        .envelope(403, "Forbidden");
    send(&app, "POST", "/account/sign-out", &headers, "")
        .await
        .envelope(403, "Forbidden");
}

#[tokio::test]
async fn a_bad_path_parameter_is_400_naming_it() {
    let message = post("/tenants/bad/reservations", Some("application/json"), "{}")
        .await
        .envelope(400, "BadRequest");
    assert!(
        message.starts_with("path.tenant: \"bad\" is not"),
        "{message}"
    );

    let (app, _) = app();
    let authorization = format!("Bearer {SOME_KEY}");
    let headers = [("authorization", authorization.as_str())];
    let message = send(
        &app,
        "DELETE",
        "/tenants/org_a/prices/calls/soon",
        &headers,
        "",
    )
    .await
    .envelope(400, "BadRequest");
    assert!(message.starts_with("path.startsAt: "), "{message}");
    // Parameters are percent-decoded before their rules apply.
    let message = send(&app, "GET", "/tenants/org_a/budgets/b%201", &headers, "")
        .await
        .envelope(400, "BadRequest");
    assert!(message.starts_with("path.id: \"b 1\""), "{message}");
}

#[tokio::test]
async fn a_bad_query_parameter_is_400_naming_it() {
    let (app, _) = app();
    let authorization = format!("Bearer {SOME_KEY}");
    let headers = [("authorization", authorization.as_str())];
    let refused = async |query: &str| {
        send(
            &app,
            "GET",
            &format!("/tenants/org_a/history{query}"),
            &headers,
            "",
        )
        .await
        .envelope(400, "BadRequest")
    };
    assert_eq!(
        refused("?before=1&before=2").await,
        "query.before: given more than once"
    );
    for bad in ["?before=x", "?before=", "?before=1.0", "?before=%2B5"] {
        let message = refused(bad).await;
        assert!(
            message.starts_with("query.before: ")
                && message.contains("is not a whole number from -9007199254740991"),
            "{bad}: {message}"
        );
    }
    assert_eq!(
        refused("?after=1").await,
        "query.after: unknown field `after`, expected `before`"
    );
}

/// How long the server takes to refuse a query string of `bytes` bytes, all of distinct names:
/// the least of several, so that another process taking the processor doesn't count.
async fn refusing_a_query_of(bytes: usize) -> Duration {
    let query: Vec<_> = (0..bytes / 5).map(|n| format!("{n:04x}")).collect();
    let uri = format!("/tenants/org_a/history?{}", query.join("&"));
    let (app, _) = app();
    let authorization = format!("Bearer {SOME_KEY}");
    let headers = [("authorization", authorization.as_str())];
    let mut least = Duration::MAX;
    for _ in 0..5 {
        #[expect(
            clippy::disallowed_methods,
            reason = "the test measures how long the answer took"
        )]
        let started = Instant::now();
        let answer = send(&app, "GET", &uri, &headers, "").await;
        least = least.min(started.elapsed());
        answer.envelope(400, "BadRequest");
    }
    least
}

#[tokio::test]
async fn a_query_of_many_names_takes_time_in_proportion_to_its_length() {
    let (short, long) = (
        refusing_a_query_of(6_000).await,
        refusing_a_query_of(60_000).await,
    );
    // Ten times as long. Comparing every name with every other would take a hundred times as long.
    assert!(long < 35 * short, "{short:?} to {long:?}");
}

#[tokio::test]
async fn a_body_not_declared_as_json_is_415() {
    let message = post(RESERVATIONS, Some("text/plain;charset=UTF-8"), "{}")
        .await
        .envelope(415, "UnsupportedMediaType");
    assert!(
        message.contains("not \"text/plain;charset=UTF-8\""),
        "{message}"
    );

    let message = post(RESERVATIONS, None, "{}")
        .await
        .envelope(415, "UnsupportedMediaType");
    assert!(
        message.contains("content-type: application/json"),
        "{message}"
    );

    let message = post(RESERVATIONS, Some("application/x-www-form-urlencoded"), "")
        .await
        .envelope(415, "UnsupportedMediaType");
    assert!(message.contains("x-www-form-urlencoded"), "{message}");
}

#[tokio::test]
async fn a_missing_body_is_400_whatever_its_content_type() {
    for content_type in [None, Some("application/json")] {
        let message = post(RESERVATIONS, content_type, "")
            .await
            .envelope(400, "BadRequest");
        assert_eq!(
            message,
            "body: the request has none; send a JSON value, with content-type: application/json"
        );
    }
}

#[tokio::test]
async fn json_s_parameters_are_allowed_in_the_content_type() {
    let message = post(
        RESERVATIONS,
        Some("Application/JSON; charset=utf-8"),
        r#""x""#,
    )
    .await
    .envelope(400, "BadRequest");
    // Past the content type, to the body's shape.
    assert_eq!(
        message,
        r#"body: invalid type: string "x", expected an object"#
    );
}

#[tokio::test]
async fn malformed_json_is_400_saying_where_it_breaks() {
    assert_eq!(
        bad_reservation("{x}").await,
        "body: key must be a string at line 1 column 2"
    );
    assert_eq!(
        bad_reservation(r#"{"id":"r1","quantities":{"calls":1},"labels":{}} trailing"#).await,
        "body: trailing characters at line 1 column 50"
    );
    assert_eq!(
        bad_reservation(r#"{"id":"r1""#).await,
        "body: EOF while parsing an object at line 1 column 10"
    );
}

#[tokio::test]
async fn a_body_breaking_a_rule_is_400_with_the_path_to_the_value() {
    let unknown =
        bad_reservation(r#"{"id":"r1","quantities":{"calls":1},"labels":{},"extra":1}"#).await;
    assert!(
        unknown.starts_with("body.extra: unknown field `extra`"),
        "{unknown}"
    );

    let missing = bad_reservation(r#"{"id":"r1","quantities":{"calls":1}}"#).await;
    assert_eq!(missing, "body: missing field `labels`");

    let label =
        bad_reservation(r#"{"id":"r1","quantities":{"calls":1},"labels":{"bad key":"x"}}"#).await;
    assert!(label.starts_with("body.labels: "), "{label}");
    assert!(label.contains("\"bad key\""), "{label}");
    assert!(!label.contains(" at line "), "{label}");

    let float = bad_reservation(r#"{"id":"r1","quantities":{"calls":1.5},"labels":{}}"#).await;
    assert!(float.starts_with("body.quantities"), "{float}");
}

#[tokio::test]
async fn a_body_past_the_limit_is_413() {
    let over = " ".repeat(64 * 1024 + 1);
    for uri in [RESERVATIONS, "/oauth/token", "/mcp"] {
        post(uri, Some("application/json"), over.clone())
            .await
            .envelope(413, "PayloadTooLarge");
    }
    // At the limit, it is read, and refused for what it says.
    bad_reservation(&over[1..]).await;

    // GitHub's webhook takes more: this server just isn't configured with an app to receive it.
    let hook = "/github/webhook";
    let within = post(hook, None, vec![b' '; 2 * 1024 * 1024]).await;
    assert_eq!(within.status.as_u16(), 404);
    post(hook, None, vec![b' '; 2 * 1024 * 1024 + 1])
        .await
        .envelope(413, "PayloadTooLarge");
}

/// The response for an [`ApiError`], read whole.
async fn respond(error: impl IntoResponse) -> (Answer, Option<ErrorCause>) {
    let mut response = error.into_response();
    let cause = response.extensions_mut().remove::<ErrorCause>();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = String::from_utf8(bytes.to_vec()).unwrap();
    (
        Answer {
            status,
            headers,
            body,
        },
        cause,
    )
}

#[tokio::test]
async fn a_domain_error_is_answered_with_its_status_and_envelope() {
    let denied = Denied {
        budget: BudgetId::parse("daily").unwrap(),
        budget_name: BudgetName::parse("daily").unwrap(),
        split: Split::new(BTreeMap::from([(
            LabelKey::parse("member").unwrap(),
            LabelValue::parse("ada").unwrap(),
        )]))
        .unwrap(),
        window: Window {
            start: 0,
            end: 86_400_000,
        },
        unit: BudgetUnit::Units,
        limit: 1000,
        spent: 600,
        requested: 500,
        frozen: false,
        meter: Some(MeterId::parse("tokens").unwrap()),
        scheduled: true,
    };
    let (answer, cause) = respond(ApiError::Domain(ReserveError::Denied(denied))).await;
    answer.envelope(429, "Denied");
    let body = answer.json();
    assert_eq!(body["budget"], "daily");
    assert_eq!(body["split"], serde_json::json!({ "member": "ada" }));
    assert_eq!(body["spent"], 600);
    assert_eq!(body["frozen"], false);
    assert_eq!(
        body["message"],
        "budget daily has 600 of its 1,000 tokens spent for member=ada in this window, so it \
         refused 500 more. It resets Jan 2, 1970, 00:00 UTC."
    );
    assert!(cause.is_none());
}

#[tokio::test]
async fn a_server_fault_is_500_telling_the_client_nothing_and_the_log_its_cause() {
    let failure = std::io::Error::other("the disk is on fire");
    let (answer, cause) = respond(ApiError::<Never>::failed(&failure)).await;
    let message = answer.envelope(500, "Internal");
    assert!(!message.contains("fire"), "{message}");
    assert_eq!(
        cause.map(|cause| cause.0).as_deref(),
        Some("the disk is on fire")
    );

    let (answer, cause) = respond(panicked(Box::new("index out of bounds"))).await;
    answer.envelope(500, "Internal");
    assert_eq!(
        cause.map(|cause| cause.0).as_deref(),
        Some("the handler panicked: index out of bounds")
    );
}

#[tokio::test]
async fn a_lost_database_connection_is_503_to_retry_after_a_second_and_the_log_has_its_cause() {
    // As the store reports it: a call that found no connection in time, by its cause.
    let starved = StoreError::Acquire {
        source: sqlx::Error::PoolTimedOut,
    };
    let (answer, cause) = respond(ApiError::<Never>::failed(&starved)).await;
    answer.envelope(503, "Unavailable");
    assert_eq!(answer.header("retry-after"), "1");
    assert_eq!(answer.json()["code"], "database_unavailable");
    assert_eq!(answer.json()["retryAfter"], 1);
    assert!(
        cause.is_some_and(|cause| cause.0.contains("pool timed out")),
        "the log has the cause"
    );

    // A connection that broke mid-call.
    let broken = sqlx::Error::Io(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
    let (answer, _) = respond(ApiError::<Never>::failed(&broken)).await;
    answer.envelope(503, "Unavailable");

    // A statement that failed on a live connection is the server's, not the connection's.
    let (answer, _) = respond(ApiError::<Never>::failed(&sqlx::Error::RowNotFound)).await;
    answer.envelope(500, "Internal");
}

/// An error with a message and perhaps a source, as a chain of them.
#[derive(Debug)]
struct Failure {
    message: &'static str,
    source: Option<Box<Failure>>,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for Failure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn std::error::Error + 'static))
    }
}

#[test]
fn a_cause_names_each_error_in_its_chain_once() {
    let chain = |messages: &[&'static str]| {
        messages.iter().rev().fold(None, |source, &message| {
            Some(Box::new(Failure { message, source }))
        })
    };
    let cause = |messages: &[&'static str]| {
        let failure = chain(messages).unwrap();
        ErrorCause::of(failure.as_ref()).0
    };
    assert_eq!(
        cause(&["the ledger failed", "deadlock detected"]),
        "the ledger failed: deadlock detected"
    );
    // A source whose message its error already ends with, as sqlx's errors do.
    assert_eq!(
        cause(&[
            "finding schema_migrations failed",
            "error returned from database: terminating connection",
            "terminating connection",
        ]),
        "finding schema_migrations failed: error returned from database: terminating connection"
    );
    // One that only appears elsewhere in the cause is still named.
    assert_eq!(
        cause(&["closed while reading", "closed"]),
        "closed while reading: closed"
    );
}
