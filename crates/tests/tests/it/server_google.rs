//! The code exchange over HTTP, against a stand-in token endpoint on a free local port that
//! answers what each test sets and records what it was sent. What the
//! answers come to is `domain_google`'s; this is the transport: the request Tidegate sends, and
//! how an unreachable or redirecting endpoint fails.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::json;
use tidegate_domain::google::{ExchangeFailure, GoogleAccount, IdentityProvider};
use tidegate_domain::num::Timestamp;
use tidegate_domain::site::Origin;
use tidegate_server::google::{ExchangeError, exchange, http_client};
use tidegate_server::outside::Outside;
use tokio::net::TcpListener;

/// 2026-12-01T00:00Z.
const NOW: i64 = 1_796_083_200_000;
const CLIENT: &str = "client.apps.googleusercontent.com";

/// What the stand-in answers, and what it was last sent.
#[derive(Default)]
struct Stub {
    answer: Mutex<Option<Response>>,
    asked: Mutex<Option<Asked>>,
}

/// A request the stand-in received.
struct Asked {
    content_type: Option<String>,
    accept: Option<String>,
    form: Vec<(String, String)>,
}

async fn token_endpoint(
    State(stub): State<Arc<Stub>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let text = |name| {
        headers
            .get(name)
            .map(|value: &header::HeaderValue| value.to_str().unwrap().to_owned())
    };
    *stub.asked.lock().unwrap() = Some(Asked {
        content_type: text(header::CONTENT_TYPE),
        accept: text(header::ACCEPT),
        form: url::form_urlencoded::parse(&body).into_owned().collect(),
    });
    stub.answer
        .lock()
        .unwrap()
        .take()
        .unwrap_or_else(|| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// A stand-in token endpoint that answers `answer` once, and a provider whose token endpoint it
/// is.
async fn stand_in(answer: Response) -> (Arc<Stub>, IdentityProvider) {
    let stub = Arc::new(Stub::default());
    *stub.answer.lock().unwrap() = Some(answer);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = Router::new()
        .route("/token", post(token_endpoint))
        .with_state(stub.clone());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let mut provider = IdentityProvider::google(CLIENT.to_owned(), "secret".to_owned());
    provider.token_endpoint = format!("http://127.0.0.1:{port}/token").parse().unwrap();
    (stub, provider)
}

fn origin() -> Origin {
    Origin::parse("https://tidegate.example.com").unwrap()
}

fn now() -> Timestamp {
    Timestamp::try_from(NOW).unwrap()
}

/// A token endpoint's answer with an ID token for Ada.
fn ada() -> Response {
    let segment = |value: serde_json::Value| URL_SAFE_NO_PAD.encode(value.to_string());
    let id_token = format!(
        "{}.{}.signature",
        segment(json!({ "alg": "RS256" })),
        segment(json!({
            "iss": "https://accounts.google.com",
            "aud": CLIENT,
            "exp": NOW / 1000 + 3600,
            "sub": "1234567890",
            "email": "Ada@Example.com",
            "email_verified": true,
            "name": "Ada Lovelace",
        }))
    );
    axum::Json(json!({ "id_token": id_token, "access_token": "ya29" })).into_response()
}

async fn run(provider: &IdentityProvider, http: &Outside) -> Result<GoogleAccount, ExchangeError> {
    exchange(http, provider, &origin(), "the-code", "the-verifier", now()).await
}

#[tokio::test]
async fn the_code_is_traded_with_the_secret_and_verifier_for_who_signed_in() {
    let (stub, provider) = stand_in(ada()).await;
    let http = http_client().unwrap();

    let account = run(&provider, &http).await.unwrap();

    assert_eq!(
        account,
        GoogleAccount {
            subject: "1234567890".to_owned(),
            email: "ada@example.com".to_owned(),
            name: Some("Ada Lovelace".to_owned()),
            hosted_domain: None,
        }
    );
    let asked = stub.asked.lock().unwrap().take().unwrap();
    assert_eq!(
        asked.content_type.as_deref(),
        Some("application/x-www-form-urlencoded")
    );
    assert_eq!(asked.accept.as_deref(), Some("application/json"));
    let form: Vec<(&str, &str)> = asked
        .form
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    assert_eq!(
        form,
        [
            ("grant_type", "authorization_code"),
            ("code", "the-code"),
            ("redirect_uri", "https://tidegate.example.com/auth/callback"),
            ("client_id", CLIENT),
            ("client_secret", "secret"),
            ("code_verifier", "the-verifier"),
        ]
    );
}

#[tokio::test]
async fn a_refused_code_fails_with_the_endpoints_status() {
    let refusal = (
        StatusCode::BAD_REQUEST,
        axum::Json(json!({ "error": "invalid_grant" })),
    )
        .into_response();
    let (_stub, provider) = stand_in(refusal).await;

    let failure = run(&provider, &http_client().unwrap()).await;

    assert!(
        matches!(
            failure,
            Err(ExchangeError::Refused {
                failure: ExchangeFailure::Status(400)
            })
        ),
        "{failure:?}"
    );
}

#[tokio::test]
async fn a_redirect_is_not_followed_so_the_secret_goes_nowhere_else() {
    let (elsewhere, elsewhere_provider) = stand_in(ada()).await;
    let redirect = (
        StatusCode::TEMPORARY_REDIRECT,
        [(
            header::LOCATION,
            elsewhere_provider.token_endpoint.to_string(),
        )],
    )
        .into_response();
    let (_stub, provider) = stand_in(redirect).await;

    let failure = run(&provider, &http_client().unwrap()).await;

    assert!(
        matches!(
            failure,
            Err(ExchangeError::Refused {
                failure: ExchangeFailure::Status(307)
            })
        ),
        "{failure:?}"
    );
    assert!(elsewhere.asked.lock().unwrap().is_none());
}

#[tokio::test]
async fn an_unreachable_endpoint_is_unreachable_not_a_refusal() {
    // A port that was free a moment ago, and is closed now.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let mut provider = IdentityProvider::google(CLIENT.to_owned(), "secret".to_owned());
    provider.token_endpoint = format!("http://127.0.0.1:{port}/token").parse().unwrap();

    let failure = run(&provider, &http_client().unwrap()).await;

    assert!(
        matches!(failure, Err(ExchangeError::Unreachable { .. })),
        "{failure:?}"
    );
}
