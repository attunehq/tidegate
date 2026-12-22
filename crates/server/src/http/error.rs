//! Errors to responses. Every non-2xx JSON response is one envelope,
//! `{"_tag", "message", ...fields}` ([`tidegate_domain::errors`]), answered by one exhaustive
//! match here. A 500 says nothing about its cause; the request log records it, once. A failure
//! of the database's connection is a 503 instead, which a client retries.

use std::any::Any;

use axum::http::header::{CONTENT_TYPE, RETRY_AFTER, WWW_AUTHENTICATE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use tidegate_domain::access::Refusal;
use tidegate_domain::errors::{
    BadRequest, ErrorEnvelope, Forbidden, Internal, MethodNotAllowed, Never, NotFound,
    PayloadTooLarge, RequestTimeout, TooManyRequests, Unauthorized, Unavailable,
    UnsupportedMediaType,
};
use tidegate_store::pool::lost_connection;

use crate::log::ErrorCause;

/// What an API handler answers instead of its success: a transport error, or one of the
/// operation's declared domain errors `E` ([`Never`] for an operation that declares none).
#[derive(Debug)]
pub enum ApiError<E: ErrorEnvelope> {
    /// 401 `Unauthorized`, with `WWW-Authenticate: Bearer`.
    Unauthorized,
    /// 403 `Forbidden`.
    Forbidden,
    /// 403 `NotAdmitted`, or 503 `Unavailable` with `Retry-After` if it says when: the
    /// deployment's admission policy refused the call.
    NotAdmitted(Refusal),
    /// 400 `BadRequest`.
    BadRequest(BadRequest),
    /// 415 `UnsupportedMediaType`.
    UnsupportedMediaType(UnsupportedMediaType),
    /// 413 `PayloadTooLarge`, when the body passes the size its route reads.
    PayloadTooLarge,
    /// 408 `RequestTimeout`, when the body didn't all arrive in time.
    RequestTimeout,
    /// 429 `TooManyRequests`, with `Retry-After`: the load gate refused the call, since too many
    /// of its caller's own were in flight to serve it in time.
    TooManyRequests(TooManyRequests),
    /// The operation's own error, with its status.
    Domain(E),
    /// 503 `Unavailable`, with `Retry-After: 1`: the call couldn't reach the database, or lost
    /// its connection to it, so it changed nothing it hadn't committed, and may succeed if tried
    /// again on another connection. The cause goes to the request log.
    DatabaseUnavailable {
        /// What failed, for the log.
        cause: String,
    },
    /// 500 `Internal`. The cause goes to the request log, never to the client.
    Internal {
        /// What failed, for the log.
        cause: String,
    },
}

impl<E: ErrorEnvelope> ApiError<E> {
    /// The server's failure, `error`, whose whole chain of causes the request log records: 503
    /// `Unavailable` if it is the database's connection failing ([`lost_connection`]), which the
    /// client may retry after a second, and else 500 `Internal`.
    pub fn failed(error: &(dyn std::error::Error + 'static)) -> Self {
        let cause = ErrorCause::of(error).0;
        if lost_connection(error) {
            Self::DatabaseUnavailable { cause }
        } else {
            Self::Internal { cause }
        }
    }
}

/// What an extractor refuses a request with: an [`ApiError`] that can't be a domain error.
pub type Rejection = ApiError<Never>;

impl<E: ErrorEnvelope> IntoResponse for ApiError<E> {
    fn into_response(self) -> Response {
        match self {
            Self::Unauthorized => {
                let mut response = envelope(&Unauthorized {});
                response
                    .headers_mut()
                    .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
                response
            }
            Self::Forbidden => envelope(&Forbidden {}),
            Self::NotAdmitted(Refusal::NotAdmitted(error)) => envelope(&error),
            Self::NotAdmitted(Refusal::Unavailable(error)) => {
                let mut response = envelope(&error);
                if let Some(seconds) = error.retry_after() {
                    response
                        .headers_mut()
                        .insert(RETRY_AFTER, HeaderValue::from(seconds));
                }
                response
            }
            Self::BadRequest(error) => envelope(&error),
            Self::UnsupportedMediaType(error) => envelope(&error),
            Self::PayloadTooLarge => envelope(&PayloadTooLarge {}),
            Self::RequestTimeout => envelope(&RequestTimeout {}),
            Self::TooManyRequests(error) => {
                let mut response = envelope(&error);
                response
                    .headers_mut()
                    .insert(RETRY_AFTER, HeaderValue::from(error.retry_after));
                response
            }
            Self::Domain(error) => envelope(&error),
            Self::DatabaseUnavailable { cause } => database_unavailable(cause),
            Self::Internal { cause } => internal(cause),
        }
    }
}

/// `error`'s envelope, with its status, as `application/json`.
pub fn envelope(error: &impl ErrorEnvelope) -> Response {
    match serde_json::to_vec(error) {
        Ok(body) => json(error.status(), body),
        Err(encoding) => internal(format!(
            "encoding a {} error failed: {encoding}",
            error.tag()
        )),
    }
}

/// 500 `Internal`, with `cause` for the request log.
pub fn internal(cause: impl Into<String>) -> Response {
    // `Internal` has no fields, so it always encodes; the literal is only its shape, should it
    // ever not.
    let body = serde_json::to_vec(&Internal {})
        .unwrap_or_else(|_encoding_error| br#"{"_tag":"Internal"}"#.to_vec());
    let mut response = json(Internal::STATUS, body);
    response.extensions_mut().insert(ErrorCause(cause.into()));
    response
}

/// 503 `Unavailable`, `Retry-After: 1`, for a call that couldn't reach the database or lost its
/// connection to it, with `cause` for the request log.
pub fn database_unavailable(cause: impl Into<String>) -> Response {
    let mut response = envelope(&database_unavailable_error());
    response
        .headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from(DATABASE_RETRY_AFTER));
    response.extensions_mut().insert(ErrorCause(cause.into()));
    response
}

/// How many seconds a call that lost its database connection waits before it tries again: by
/// then the pool has replaced the connection, or Postgres has failed over.
const DATABASE_RETRY_AFTER: u32 = 1;

/// What a call that lost its database connection is told: `Unavailable`, `database_unavailable`,
/// to retry after a second. The MCP endpoint's tools say the same, as a tool error.
pub fn database_unavailable_error() -> Unavailable {
    Unavailable::new(
        "Tidegate couldn't reach its database to answer this call.",
        Some("database_unavailable".to_owned()),
        Some(DATABASE_RETRY_AFTER),
    )
}

/// A JSON response.
fn json(status: StatusCode, body: Vec<u8>) -> Response {
    (
        status,
        [(CONTENT_TYPE, HeaderValue::from_static("application/json"))],
        body,
    )
        .into_response()
}

/// 405 `MethodNotAllowed`, for a known path asked with a method it doesn't answer. The router
/// keeps its `Allow` header.
pub async fn method_not_allowed() -> Response {
    envelope(&MethodNotAllowed {})
}

/// 404 `NotFound`, for a path no route answers.
pub fn not_found() -> Response {
    envelope(&NotFound {})
}

/// 500 `Internal`, for a handler that panicked, with the panic's message as the cause. The lints
/// keep panics out of the server's own code; this keeps one in a dependency from dropping the
/// connection without an answer or a log line.
#[expect(
    clippy::needless_pass_by_value,
    reason = "tower-http's panic handler hands the payload over by value"
)]
pub fn panicked(payload: Box<dyn Any + Send + 'static>) -> Response {
    let message = payload
        .downcast_ref::<&str>()
        .map(|message| (*message).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic without a message".to_owned());
    internal(format!("the handler panicked: {message}"))
}
