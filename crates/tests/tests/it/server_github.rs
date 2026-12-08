//! GitHub's code exchange over HTTP, against a stand-in for GitHub on a free local port that
//! answers what each test sets and records what it was sent. What the answers come to is
//! `domain_github`'s; this is the transport: the two requests Tidegate sends, and how a
//! refusing, redirecting, or unreachable GitHub fails.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::json;
use tidegate_domain::github::{GitHubAccount, GitHubFailure, GitHubProvider};
use tidegate_domain::site::Origin;
use tidegate_server::github::{GitHubExchangeError, exchange};
use tidegate_server::google::http_client;
use tokio::net::TcpListener;

const CLIENT: &str = "Ov23liClient";
const TOKEN: &str = "gho_the-access-token";

/// What the stand-in answers at each endpoint, and every request it was sent, in order.
#[derive(Default)]
struct Stub {
    token: Mutex<Option<Response>>,
    user: Mutex<Option<Response>>,
    asked: Mutex<Vec<Asked>>,
}

/// A request the stand-in received.
struct Asked {
    path: String,
    headers: HeaderMap,
    body: Bytes,
}

impl Asked {
    fn header(&self, name: header::HeaderName) -> Option<&str> {
        self.headers.get(name).map(|value| value.to_str().unwrap())
    }
}

async fn answer(
    State(stub): State<Arc<Stub>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path().to_owned();
    let slot = match path.as_str() {
        "/login/oauth/access_token" => &stub.token,
        _ => &stub.user,
    };
    let response = slot.lock().unwrap().take();
    stub.asked.lock().unwrap().push(Asked {
        path,
        headers,
        body,
    });
    response.unwrap_or_else(|| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// GitHub's answers for Ada: a token, and her account.
fn ada(stub: &Stub) {
    *stub.token.lock().unwrap() = Some(
        axum::Json(json!({ "access_token": TOKEN, "token_type": "bearer", "scope": "user:email" }))
            .into_response(),
    );
    *stub.user.lock().unwrap() = Some(
        axum::Json(json!({ "id": 583_231, "login": "Ada", "name": "Ada Lovelace" }))
            .into_response(),
    );
}

/// A stand-in for GitHub, and a provider pointed at it.
async fn stand_in() -> (Arc<Stub>, GitHubProvider) {
    let stub = Arc::new(Stub::default());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/login/oauth/access_token", post(answer))
        .route("/user", get(answer))
        .with_state(stub.clone());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let provider = GitHubProvider::stand_in(
        &Origin::parse(&origin).unwrap(),
        CLIENT.to_owned(),
        "the-secret".to_owned(),
    )
    .unwrap();
    (stub, provider)
}

async fn run(provider: &GitHubProvider) -> Result<GitHubAccount, GitHubExchangeError> {
    exchange(
        &http_client().unwrap(),
        provider,
        &Origin::parse("https://tidegate.example.com").unwrap(),
        "the-code",
        "the-verifier",
    )
    .await
}

#[tokio::test]
async fn trades_the_code_then_reads_the_account_with_the_token() {
    let (stub, provider) = stand_in().await;
    ada(&stub);

    let account = run(&provider).await.unwrap();

    assert_eq!(
        account,
        GitHubAccount {
            subject: "583231".to_owned(),
            login: "ada".to_owned(),
            name: Some("Ada Lovelace".to_owned()),
        }
    );
    let asked = stub.asked.lock().unwrap();
    let paths: Vec<&str> = asked.iter().map(|asked| asked.path.as_str()).collect();
    assert_eq!(paths, ["/login/oauth/access_token", "/user"]);

    let token = &asked[0];
    assert_eq!(
        token.header(header::CONTENT_TYPE),
        Some("application/x-www-form-urlencoded")
    );
    // Without it, GitHub answers in a form encoding instead of JSON.
    assert_eq!(token.header(header::ACCEPT), Some("application/json"));
    let form: Vec<(String, String)> = url::form_urlencoded::parse(&token.body)
        .into_owned()
        .collect();
    let form: Vec<(&str, &str)> = form
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    assert_eq!(
        form,
        [
            ("client_id", CLIENT),
            ("client_secret", "the-secret"),
            ("code", "the-code"),
            (
                "redirect_uri",
                "https://tidegate.example.com/auth/github/callback"
            ),
            ("code_verifier", "the-verifier"),
        ]
    );
    for read in &asked[1..] {
        assert_eq!(
            read.header(header::AUTHORIZATION),
            Some(format!("Bearer {TOKEN}").as_str())
        );
        assert_eq!(
            read.header(header::ACCEPT),
            Some("application/vnd.github+json")
        );
        // GitHub's API refuses a request without one.
        assert_eq!(read.header(header::USER_AGENT), Some("Tidegate"));
        assert_eq!(
            read.headers
                .get("x-github-api-version")
                .map(|value| value.to_str().unwrap()),
            Some("2022-11-28")
        );
    }
}

#[tokio::test]
async fn a_200_naming_an_error_is_refused_and_reads_nothing_more() {
    let (stub, provider) = stand_in().await;
    ada(&stub);
    *stub.token.lock().unwrap() = Some(
        axum::Json(json!({
            "error": "bad_verification_code",
            "error_description": "The code passed is incorrect or expired.",
        }))
        .into_response(),
    );

    let failure = run(&provider).await;

    assert!(
        matches!(
            &failure,
            Err(GitHubExchangeError::Refused {
                failure: GitHubFailure::TokenRefused(error)
            }) if error == "bad_verification_code"
        ),
        "{failure:?}"
    );
    assert_eq!(stub.asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_refused_token_or_read_fails_with_its_status() {
    let (stub, provider) = stand_in().await;
    *stub.token.lock().unwrap() = Some(StatusCode::BAD_REQUEST.into_response());
    let failure = run(&provider).await;
    assert!(
        matches!(
            failure,
            Err(GitHubExchangeError::Refused {
                failure: GitHubFailure::TokenStatus(400)
            })
        ),
        "{failure:?}"
    );

    ada(&stub);
    *stub.user.lock().unwrap() = Some(StatusCode::UNAUTHORIZED.into_response());
    let failure = run(&provider).await;
    assert!(
        matches!(
            failure,
            Err(GitHubExchangeError::Refused {
                failure: GitHubFailure::UserStatus(401)
            })
        ),
        "{failure:?}"
    );
}

#[tokio::test]
async fn a_redirect_is_not_followed_so_neither_secret_goes_anywhere_else() {
    let (elsewhere, elsewhere_provider) = stand_in().await;
    ada(&elsewhere);
    let (stub, provider) = stand_in().await;
    ada(&stub);
    *stub.token.lock().unwrap() = Some(
        (
            StatusCode::TEMPORARY_REDIRECT,
            [(
                header::LOCATION,
                elsewhere_provider.token_endpoint.to_string(),
            )],
        )
            .into_response(),
    );
    let failure = run(&provider).await;
    assert!(
        matches!(
            failure,
            Err(GitHubExchangeError::Refused {
                failure: GitHubFailure::TokenStatus(307)
            })
        ),
        "{failure:?}"
    );

    // Nor is the access token sent on by a redirecting API.
    ada(&stub);
    *stub.user.lock().unwrap() = Some(
        (
            StatusCode::TEMPORARY_REDIRECT,
            [(
                header::LOCATION,
                elsewhere_provider.user_endpoint.to_string(),
            )],
        )
            .into_response(),
    );
    let failure = run(&provider).await;
    assert!(
        matches!(
            failure,
            Err(GitHubExchangeError::Refused {
                failure: GitHubFailure::UserStatus(307)
            })
        ),
        "{failure:?}"
    );
    assert!(elsewhere.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_unreachable_github_is_unreachable_not_a_refusal() {
    // A port that was free a moment ago, and is closed now.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let provider = GitHubProvider::stand_in(
        &Origin::parse(&origin).unwrap(),
        CLIENT.to_owned(),
        "the-secret".to_owned(),
    )
    .unwrap();

    let failure = run(&provider).await;

    let Err(error @ GitHubExchangeError::Unreachable { .. }) = failure else {
        panic!("{failure:?}");
    };
    assert_eq!(
        error.to_string(),
        "GitHub's token endpoint could not be reached"
    );
}
