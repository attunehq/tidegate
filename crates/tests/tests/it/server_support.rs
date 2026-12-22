//! What the server's tests share: its state over a pool, a log the test can read, and one
//! request sent through the router as a client would send it.

use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt as _;
use sqlx::PgPool;
use tidegate_domain::google::IdentityProvider;
use tidegate_domain::site::Origin;
use tidegate_server::log::{Log, RawLog};
use tidegate_server::outside::Outside;
use tidegate_server::web::WebApp;
use tidegate_server::{AppState, router};
use tidegate_store::clock::Clock;
use tidegate_store::pool::{self, DatabaseConfig};
use tower::ServiceExt;

use crate::support::database_url;

/// A well-formed API key no tenant holds: the server takes it as a key's credential without
/// looking it up, so a request carrying it reaches its parameters and body.
pub const SOME_KEY: &str = "tg_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

/// A pool that never connects unless asked to, on the shared server, for tests that never reach
/// the database.
pub fn idle_pool() -> PgPool {
    pool::connect(&DatabaseConfig {
        url: database_url(),
        pool_size: 1,
        timeout: Duration::from_secs(5),
    })
    .expect("DATABASE_URL is a Postgres URL")
}

/// The server's state over `pool`, bounded by `timeout`, serving `web` if given, logging to a
/// [`Lines`] the test reads.
pub fn state_with(pool: PgPool, timeout: Duration, web: Option<WebApp>) -> (AppState, Lines) {
    let origin = Origin::parse("http://127.0.0.1:8080").expect("an origin");
    let identity =
        IdentityProvider::google("test.apps.googleusercontent.com".to_owned(), "x".to_owned());
    let http = Outside::new(
        reqwest::Client::builder()
            .build()
            .expect("an HTTP client builds"),
    );
    let lines = Lines::default();
    let state = AppState::new(pool, timeout, Clock::system(), origin, identity, http, web)
        .with_log(Log::new(lines.clone(), Clock::system()));
    (state, lines)
}

/// The server's state over a pool that never connects, with no web app.
pub fn state() -> (AppState, Lines) {
    state_with(idle_pool(), Duration::from_secs(5), None)
}

/// The log lines a server wrote, as JSON.
#[derive(Clone, Default)]
pub struct Lines(Arc<Mutex<Vec<String>>>);

impl RawLog for Lines {
    fn write(&self, line: &str) {
        self.0
            .lock()
            .expect("the log isn't poisoned")
            .push(line.to_owned());
    }
}

impl Lines {
    /// Every line so far, parsed.
    pub fn all(&self) -> Vec<serde_json::Value> {
        self.0
            .lock()
            .expect("the log isn't poisoned")
            .iter()
            .map(|line| serde_json::from_str(line).expect("each log line is JSON"))
            .collect()
    }

    /// The request lines so far, as `METHOD path status`.
    pub fn requests(&self) -> Vec<String> {
        self.all()
            .iter()
            .filter(|line| line["message"] == "request")
            .map(|line| {
                format!(
                    "{} {} {}",
                    line["method"].as_str().unwrap(),
                    line["path"].as_str().unwrap(),
                    line["status"]
                )
            })
            .collect()
    }

    /// The messages of the lines that aren't requests' so far, in order.
    pub fn lifecycle(&self) -> Vec<String> {
        self.all()
            .iter()
            .filter(|line| line["message"] != "request")
            .map(|line| line["message"].as_str().unwrap().to_owned())
            .collect()
    }
}

/// A response, read whole.
#[derive(Debug)]
pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
}

impl Answer {
    /// A header's value, failing the test if it is missing.
    pub fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .unwrap_or_else(|| {
                panic!(
                    "expected a {name} header, but the response had {:?}",
                    self.headers
                )
            })
            .to_str()
            .unwrap()
    }

    /// The body, as JSON.
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap_or_else(|error| {
            panic!("expected a JSON body, but got {:?}: {error}", self.body)
        })
    }

    /// Asserts the answer is the error envelope with `status` and `tag`, sent as JSON, and returns
    /// its message.
    #[track_caller]
    pub fn envelope(&self, status: u16, tag: &str) -> String {
        assert_eq!(self.status.as_u16(), status, "the status of {self:?}");
        assert_eq!(self.header("content-type"), "application/json");
        let body = self.json();
        assert_eq!(body["_tag"], tag, "the tag of {body}");
        body["message"]
            .as_str()
            .unwrap_or_else(|| panic!("expected a message in {body}"))
            .to_owned()
    }
}

/// Sends a request through the router, as written: `uri` is not normalized.
pub async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: impl Into<Body>,
) -> Answer {
    let mut request = Request::builder()
        .method(Method::from_str(method).unwrap())
        .uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(body.into()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    Answer {
        status,
        headers,
        body: String::from_utf8(read(response.into_body()).await).unwrap(),
    }
}

/// A body read whole, letting go of each part before it asks for the next, as a connection does: a
/// large answer's next part comes only once the one before it is sent.
async fn read(mut body: Body) -> Vec<u8> {
    let mut whole = Vec::new();
    while let Some(part) = body.frame().await {
        whole.extend_from_slice(part.unwrap().data_ref().unwrap());
    }
    whole
}

/// `GET uri`, with no headers.
pub async fn get(app: &Router, uri: &str) -> Answer {
    send(app, "GET", uri, &[], Body::empty()).await
}

/// The router over a fresh [`state`], and its log.
pub fn app() -> (Router, Lines) {
    let (state, lines) = state();
    (router(state), lines)
}
