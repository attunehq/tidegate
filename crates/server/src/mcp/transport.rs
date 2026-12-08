//! Admission: what a POST to `/mcp` must be before any method runs (MCP 2026-07-28, Streamable
//! HTTP). Each check refuses with its own status and, where it has one, a JSON-RPC error that
//! says what to fix:
//!
//! 1. No `Origin` header (403): the endpoint serves agents, not pages in a browser.
//! 2. `Content-Type: application/json` (415), and an `Accept` that takes it (406).
//! 3. One JSON-RPC 2.0 request or notification (400): valid JSON (`-32700`), not a batch, not a
//!    response, an id that is a string or an integer.
//! 4. A notification is accepted as is (202): none means anything to Tidegate.
//! 5. A request names MCP 2026-07-28: `initialize`, from earlier revisions, is refused with the
//!    version Tidegate speaks (`-32022`), as is any other version; the `MCP-Protocol-Version`
//!    and `Mcp-Method` headers must be present and match the body (`-32020`); and `params._meta`
//!    must carry the protocol version and the client's capabilities (`-32602`).
//! 6. A method Tidegate implements (404, `-32601`), with `Mcp-Name` matching the tool's name for
//!    `tools/call` (`-32020`).

use axum::http::header::{ACCEPT, CONTENT_TYPE, ORIGIN};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value};

use crate::http::extract::is_json;
use crate::mcp::rpc::{
    self, HEADER_MISMATCH, INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, PARSE_ERROR,
    PROTOCOL_VERSION, RequestId, RpcError,
};

/// The metadata key for a request's protocol version.
const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";

/// The metadata key for the client's capabilities.
const META_CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";

/// The methods Tidegate implements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Method {
    /// `server/discover`: the versions, capabilities, and instructions.
    Discover,
    /// `tools/list`.
    ToolsList,
    /// `tools/call`.
    ToolsCall,
}

impl Method {
    /// The method named `name`, if Tidegate implements it. Methods the revision dropped
    /// (`ping`, `logging/setLevel`), and those for features Tidegate doesn't offer (resources,
    /// prompts, completions, subscriptions), are not.
    fn parse(name: &str) -> Option<Self> {
        match name {
            "server/discover" => Some(Self::Discover),
            "tools/list" => Some(Self::ToolsList),
            "tools/call" => Some(Self::ToolsCall),
            _ => None,
        }
    }

    /// The parameter the `Mcp-Name` header mirrors, for the methods that have one.
    fn named_by(self) -> Option<&'static str> {
        match self {
            Self::ToolsCall => Some("name"),
            Self::Discover | Self::ToolsList => None,
        }
    }
}

/// A request that passed admission.
#[derive(Debug)]
pub(crate) struct Request {
    /// Its id, for its response.
    pub id: RequestId,
    /// What it asks for.
    pub method: Method,
    /// Its parameters, `_meta` among them.
    pub params: Map<String, Value>,
}

/// What admission let through.
#[derive(Debug)]
pub(crate) enum Admitted {
    /// A notification, which is answered 202 and otherwise ignored.
    Notification,
    /// A request, for its method to answer.
    Request(Request),
}

/// Admits a POST to `/mcp`, or answers it with why not.
pub(crate) fn admit(headers: &HeaderMap, body: &[u8]) -> Result<Admitted, Response> {
    if headers.contains_key(ORIGIN) {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            None,
            INVALID_REQUEST,
            "Tidegate's MCP endpoint serves agents, not web pages, so it refuses requests that carry an Origin header",
        ));
    }
    if !content_type_is_json(headers) {
        return Err(refuse(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            None,
            INVALID_REQUEST,
            "the body must be JSON, sent with content-type: application/json",
        ));
    }
    if !accepts_json(headers) {
        return Err(refuse(
            StatusCode::NOT_ACCEPTABLE,
            None,
            INVALID_REQUEST,
            "responses are application/json, which the Accept header must allow",
        ));
    }
    let message: Value = serde_json::from_slice(body).map_err(|failure| {
        refuse(
            StatusCode::BAD_REQUEST,
            None,
            PARSE_ERROR,
            format!("the body is not JSON: {failure}"),
        )
    })?;
    let envelope = Envelope::parse(&message)?;
    let Some(id) = envelope.id else {
        return Ok(Admitted::Notification);
    };
    let request = check_request(headers, id, envelope.method, envelope.params)?;
    Ok(Admitted::Request(request))
}

/// The parts of a JSON-RPC message admission reads.
struct Envelope<'a> {
    /// The id, or none for a notification.
    id: Option<RequestId>,
    method: &'a str,
    params: Map<String, Value>,
}

impl<'a> Envelope<'a> {
    /// The message as a JSON-RPC 2.0 request or notification, or the 400 that refuses it.
    fn parse(message: &'a Value) -> Result<Self, Response> {
        let invalid = |id: Option<&RequestId>, why: &str| {
            refuse(StatusCode::BAD_REQUEST, id, INVALID_REQUEST, why)
        };
        if message.is_array() {
            return Err(invalid(
                None,
                "batches are not supported: send each JSON-RPC message in its own request",
            ));
        }
        let Some(object) = message.as_object() else {
            return Err(invalid(None, "the body must be a JSON-RPC request object"));
        };
        // The id, if it is one, so even a refusal of the rest can name the request.
        let id = object.get("id").and_then(RequestId::of);
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(invalid(
                id.as_ref(),
                "the request must say \"jsonrpc\": \"2.0\"",
            ));
        }
        if object.contains_key("result") || object.contains_key("error") {
            return Err(invalid(
                id.as_ref(),
                "Tidegate's MCP endpoint takes requests and notifications, not responses",
            ));
        }
        let Some(method) = object.get("method").and_then(Value::as_str) else {
            return Err(invalid(
                id.as_ref(),
                "the request must name its method as a string",
            ));
        };
        if object.contains_key("id") && id.is_none() {
            return Err(invalid(
                None,
                "a request's id must be a string or an integer",
            ));
        }
        let params = match object.get("params") {
            None => Map::new(),
            Some(params) => match params.as_object() {
                Some(params) => params.clone(),
                None => return Err(invalid(id.as_ref(), "params must be an object")),
            },
        };
        Ok(Self { id, method, params })
    }
}

/// Checks a request names this revision, consistently in its headers and body, and a method
/// Tidegate implements.
fn check_request(
    headers: &HeaderMap,
    id: RequestId,
    method: &str,
    params: Map<String, Value>,
) -> Result<Request, Response> {
    let refuse_id = |status, code, message: String| refuse(status, Some(&id), code, message);
    let mismatch = |message: String| refuse_id(StatusCode::BAD_REQUEST, HEADER_MISMATCH, message);

    if method == "initialize" {
        // A client of a revision before 2026-07-28 opens with `initialize`, and has no way
        // forward from here, so the error says which revision Tidegate speaks.
        let requested = params.get("protocolVersion").and_then(Value::as_str);
        return Err(rpc::error(
            StatusCode::BAD_REQUEST,
            Some(&id),
            &RpcError::unsupported_version(
                format!(
                    "Tidegate speaks only MCP {PROTOCOL_VERSION}, which has no initialize: send each request with its protocol version in the MCP-Protocol-Version header and params._meta"
                ),
                requested,
            ),
        ));
    }

    let Some(version) = header(headers, "mcp-protocol-version") else {
        return Err(mismatch(
            "the MCP-Protocol-Version header is required, as text".to_owned(),
        ));
    };
    if version != PROTOCOL_VERSION {
        return Err(rpc::error(
            StatusCode::BAD_REQUEST,
            Some(&id),
            &RpcError::unsupported_version(
                format!("Tidegate speaks only MCP {PROTOCOL_VERSION}, not {version}"),
                Some(version),
            ),
        ));
    }
    match header(headers, "mcp-method") {
        None => {
            return Err(mismatch(
                "the Mcp-Method header is required, as text".to_owned(),
            ));
        }
        Some(named) if named != method => {
            return Err(mismatch(format!(
                "the Mcp-Method header names {named:?}, but the request's method is {method:?}"
            )));
        }
        Some(_) => {}
    }

    let meta = params.get("_meta").and_then(Value::as_object);
    let Some(claimed) = meta
        .and_then(|meta| meta.get(META_PROTOCOL_VERSION))
        .and_then(Value::as_str)
    else {
        return Err(refuse_id(
            StatusCode::BAD_REQUEST,
            INVALID_PARAMS,
            format!("params._meta must carry {META_PROTOCOL_VERSION}, as a string"),
        ));
    };
    if claimed != version {
        return Err(mismatch(format!(
            "the MCP-Protocol-Version header says {version}, but params._meta says {claimed}"
        )));
    }
    if !meta
        .and_then(|meta| meta.get(META_CLIENT_CAPABILITIES))
        .is_some_and(Value::is_object)
    {
        return Err(refuse_id(
            StatusCode::BAD_REQUEST,
            INVALID_PARAMS,
            format!("params._meta must carry {META_CLIENT_CAPABILITIES}, as an object"),
        ));
    }

    let Some(known) = Method::parse(method) else {
        return Err(refuse_id(
            StatusCode::NOT_FOUND,
            METHOD_NOT_FOUND,
            format!("Method not found: {method}"),
        ));
    };
    if let Some(key) = known.named_by()
        && let Some(value) = params.get(key).and_then(Value::as_str)
    {
        // A request without the parameter fails as the method's own invalid params, later.
        let named = headers
            .get("mcp-name")
            .and_then(|raw| routing_header(raw.as_bytes()));
        if named.as_deref() != Some(value) {
            return Err(mismatch(format!(
                "the Mcp-Name header must carry params.{key}, {value:?}"
            )));
        }
    }

    Ok(Request {
        id,
        method: known,
        params,
    })
}

/// A header's value as text, if it is present and visible ASCII.
fn header<'h>(headers: &'h HeaderMap, name: &str) -> Option<&'h str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// The value a routing header (`Mcp-Name`) carries: its text, or, for a value written as
/// `=?base64?…?=`, the UTF-8 that the base64 between the markers decodes to. `None` for a value
/// that is neither.
fn routing_header(raw: &[u8]) -> Option<String> {
    if let Some(encoded) = raw
        .strip_prefix(b"=?base64?")
        .and_then(|rest| rest.strip_suffix(b"?="))
    {
        let bytes = STANDARD.decode(encoded).ok()?;
        return String::from_utf8(bytes).ok();
    }
    let text = std::str::from_utf8(raw).ok()?;
    text.bytes()
        .all(|b| b == b'\t' || (b' '..=b'~').contains(&b))
        .then(|| text.to_owned())
}

/// Whether the body is declared JSON ([`is_json`]).
fn content_type_is_json(headers: &HeaderMap) -> bool {
    header(headers, CONTENT_TYPE.as_str()).is_some_and(is_json)
}

/// Whether the `Accept` header allows `application/json`, the only type Tidegate answers in:
/// no header allows anything; otherwise one of its ranges must be `application/json`,
/// `application/*`, or `*/*`, without `q=0`.
fn accepts_json(headers: &HeaderMap) -> bool {
    let values: Vec<&str> = headers
        .get_all(ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    if values.is_empty() {
        return true;
    }
    values
        .iter()
        .flat_map(|value| value.split(','))
        .any(|range| {
            let media = media_type(range);
            let allowed = media.eq_ignore_ascii_case("application/json")
                || media.eq_ignore_ascii_case("application/*")
                || media == "*/*";
            allowed && !refuses(range)
        })
}

/// A media type or range without its parameters.
fn media_type(value: &str) -> &str {
    value.split(';').next().unwrap_or_default().trim()
}

/// Whether a media range says `q=0` (or `0.0`, `0.000`), which refuses it.
fn refuses(range: &str) -> bool {
    range.split(';').skip(1).any(|parameter| {
        parameter.split_once('=').is_some_and(|(name, weight)| {
            name.trim().eq_ignore_ascii_case("q")
                && weight.trim().parse::<f64>().is_ok_and(|q| q <= 0.0)
        })
    })
}

/// A refusal with a JSON-RPC error.
fn refuse(
    status: StatusCode,
    id: Option<&RequestId>,
    code: i32,
    message: impl Into<String>,
) -> Response {
    rpc::error(status, id, &RpcError::new(code, message))
}
