//! JSON-RPC 2.0 as MCP 2026-07-28 uses it: request ids, error objects and their codes, and the
//! responses that carry them over HTTP.

use axum::body::Body;
use axum::http::header::{CONTENT_TYPE, RETRY_AFTER};
use axum::http::{HeaderValue, StatusCode};
use axum::response::Response;
use serde::Serialize;
use serde_json::Value;

use crate::log::ErrorCause;

/// The protocol revision Tidegate speaks, and the only one.
pub(crate) const PROTOCOL_VERSION: &str = "2026-07-28";

/// Invalid JSON.
pub(crate) const PARSE_ERROR: i32 = -32700;
/// JSON that isn't a JSON-RPC request or notification Tidegate takes.
pub(crate) const INVALID_REQUEST: i32 = -32600;
/// A method Tidegate doesn't implement.
pub(crate) const METHOD_NOT_FOUND: i32 = -32601;
/// A method's parameters, or the request's metadata, are wrong.
pub(crate) const INVALID_PARAMS: i32 = -32602;
/// The server failed.
pub(crate) const INTERNAL_ERROR: i32 = -32603;
/// MCP's `HeaderMismatch`: a required header is missing, malformed, or disagrees with the body.
pub(crate) const HEADER_MISMATCH: i32 = -32020;
/// MCP's `UnsupportedProtocolVersion`.
pub(crate) const UNSUPPORTED_PROTOCOL_VERSION: i32 = -32022;

/// A request's id, echoed in its response: a string or an integer (MCP forbids `null`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub(crate) enum RequestId {
    /// A string id.
    String(String),
    /// An integer id, kept as the JSON number it was.
    Integer(serde_json::Number),
}

impl RequestId {
    /// The id, if `value` is one: a string, or a number that is an integer.
    pub(crate) fn of(value: &Value) -> Option<Self> {
        if let Some(text) = value.as_str() {
            return Some(Self::String(text.to_owned()));
        }
        value
            .as_number()
            .filter(|number| number.is_i64() || number.is_u64())
            .map(|number| Self::Integer(number.clone()))
    }
}

/// A JSON-RPC error object.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct RpcError {
    /// One of the codes above.
    pub code: i32,
    /// One plain sentence saying what is wrong.
    pub message: String,
    /// Anything more the code defines, such as the supported versions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    /// An error with no data.
    pub(crate) fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// `UnsupportedProtocolVersion`, listing the version Tidegate supports and the one asked
    /// for, if the request named one.
    pub(crate) fn unsupported_version(message: impl Into<String>, requested: Option<&str>) -> Self {
        let mut data = serde_json::Map::new();
        data.insert(
            "supported".to_owned(),
            serde_json::json!([PROTOCOL_VERSION]),
        );
        if let Some(requested) = requested {
            data.insert("requested".to_owned(), Value::String(requested.to_owned()));
        }
        Self {
            code: UNSUPPORTED_PROTOCOL_VERSION,
            message: message.into(),
            data: Some(Value::Object(data)),
        }
    }
}

/// A JSON-RPC response: a result or an error. An error whose request's id couldn't be read has
/// no `id`, as MCP's schema has it.
#[derive(Serialize)]
struct Envelope<'a, T: Serialize> {
    jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a RequestId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a RpcError>,
}

/// A JSON-RPC result, 200.
pub(crate) fn result(id: &RequestId, result: impl Serialize) -> Response {
    json(
        StatusCode::OK,
        &Envelope {
            jsonrpc: "2.0",
            id: Some(id),
            result: Some(result),
            error: None,
        },
    )
}

/// A JSON-RPC error, with the HTTP status MCP gives it.
pub(crate) fn error(status: StatusCode, id: Option<&RequestId>, error: &RpcError) -> Response {
    json(
        status,
        &Envelope::<()> {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(error),
        },
    )
}

/// 500 with JSON-RPC's internal error, which says nothing of `cause`; the request log has it.
pub(crate) fn internal(id: Option<&RequestId>, cause: String) -> Response {
    let mut response = error(
        StatusCode::INTERNAL_SERVER_ERROR,
        id,
        &RpcError::new(
            INTERNAL_ERROR,
            "Tidegate failed while answering this request",
        ),
    );
    response.extensions_mut().insert(ErrorCause(cause));
    response
}

/// 503 with JSON-RPC's internal error and `Retry-After: 1`, for a request that couldn't reach
/// the database or lost its connection to it, which changed nothing it hadn't committed; the
/// request log has `cause`.
pub(crate) fn database_unavailable(id: Option<&RequestId>, cause: String) -> Response {
    let mut response = error(
        StatusCode::SERVICE_UNAVAILABLE,
        id,
        &RpcError::new(
            INTERNAL_ERROR,
            "Tidegate couldn't reach its database to answer this request; try again in a second",
        ),
    );
    response
        .headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from_static("1"));
    response.extensions_mut().insert(ErrorCause(cause));
    response
}

/// A JSON body with this status.
fn json(status: StatusCode, body: &impl Serialize) -> Response {
    match serde_json::to_vec(body) {
        Ok(bytes) => {
            let mut response = Response::new(Body::from(bytes));
            *response.status_mut() = status;
            response
                .headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            response
        }
        Err(failure) => {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            response.extensions_mut().insert(ErrorCause(format!(
                "an MCP response failed to encode: {failure}"
            )));
            response
        }
    }
}

/// An empty response with this status.
pub(crate) fn empty(status: StatusCode) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    response
}
