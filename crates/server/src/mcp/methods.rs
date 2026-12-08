//! The methods Tidegate answers, and their results. Every result starts with the server's
//! identity in `_meta`, with the icons a client shows it by, and `resultType: "complete"`; the list and discover results also
//! say how long a client may cache them (`ttlMs: 0`, `cacheScope: "private"`: each answer is
//! one person's, and may change with their next call).

use axum::http::StatusCode;
use axum::response::Response;
use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value};

use crate::AppState;
use crate::mcp::rpc::{self, INVALID_PARAMS, PROTOCOL_VERSION, RequestId, RpcError};
use crate::mcp::tools::{self, Internal, Outcome, Tool};
use crate::mcp::transport::{Method, Request};
use crate::mcp::{Delegate, INSTRUCTIONS};

/// Answers an admitted request.
pub(crate) async fn dispatch(state: &AppState, delegate: &Delegate, request: Request) -> Response {
    let Request { id, method, params } = request;
    match method {
        Method::Discover => complete(
            state,
            &id,
            Cacheable::new(Discovery {
                supported_versions: [PROTOCOL_VERSION],
                capabilities: Capabilities {
                    tools: ToolsCapability {
                        list_changed: false,
                    },
                },
                instructions: INSTRUCTIONS,
            }),
        ),
        // There is no `nextCursor`: every tool fits in one page, so any cursor is ignored.
        Method::ToolsList => complete(
            state,
            &id,
            Cacheable::new(ToolList {
                tools: tools::definitions(),
            }),
        ),
        Method::ToolsCall => call_tool(state, delegate, &id, &params).await,
    }
}

/// `tools/call`.
async fn call_tool(
    state: &AppState,
    delegate: &Delegate,
    id: &RequestId,
    params: &Map<String, Value>,
) -> Response {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return invalid_params(id, "params.name must name the tool, as a string", None);
    };
    let empty = Value::Object(Map::new());
    let arguments = match params.get("arguments") {
        None => &empty,
        Some(arguments) if arguments.is_object() => arguments,
        Some(_) => {
            return invalid_params(id, "params.arguments must be an object", None);
        }
    };
    let Some(tool) = Tool::parse(name) else {
        return invalid_params(id, format!("Unknown tool: {name}"), None);
    };
    match tools::call(state, delegate, tool, arguments).await {
        Ok(Outcome::Success(result)) => complete(
            state,
            id,
            ToolResult {
                content: [TextContent::new(result.get().to_owned())],
                structured_content: Some(result),
                is_error: false,
            },
        ),
        Ok(Outcome::Failure(text)) => complete(
            state,
            id,
            ToolResult {
                content: [TextContent::new(text)],
                structured_content: None,
                is_error: true,
            },
        ),
        Err(Internal::Server(cause)) => rpc::internal(
            Some(id),
            format!("the MCP tool {} failed: {cause}", tool.name()),
        ),
        Err(Internal::Database(cause)) => rpc::database_unavailable(
            Some(id),
            format!("the MCP tool {} lost the database: {cause}", tool.name()),
        ),
    }
}

/// A method's own invalid-params error, 200.
fn invalid_params(id: &RequestId, message: impl Into<String>, data: Option<Value>) -> Response {
    rpc::error(
        StatusCode::OK,
        Some(id),
        &RpcError {
            code: INVALID_PARAMS,
            message: message.into(),
            data,
        },
    )
}

/// A complete result.
fn complete(state: &AppState, id: &RequestId, body: impl Serialize) -> Response {
    let origin = state.origin.as_str();
    rpc::result(
        id,
        Complete {
            meta: ResultMeta {
                server_info: ServerInfo {
                    name: "tidegate",
                    title: "Tidegate",
                    version: env!("CARGO_PKG_VERSION"),
                    description: "Spend budgets for the paid APIs your services call.",
                    // Attune's mark, from the web app's build (`web/public`), at Tidegate's own
                    // origin, so no client need trust another host for it. The PNG is the format
                    // every client can show; the SVG follows the client's color scheme.
                    icons: [
                        Icon {
                            src: format!("{origin}/icon.png"),
                            mime_type: "image/png",
                            sizes: ["512x512"],
                        },
                        Icon {
                            src: format!("{origin}/favicon.svg"),
                            mime_type: "image/svg+xml",
                            sizes: ["any"],
                        },
                    ],
                },
            },
            result_type: "complete",
            body,
        },
    )
}

#[derive(Serialize)]
struct Complete<T> {
    #[serde(rename = "_meta")]
    meta: ResultMeta,
    #[serde(rename = "resultType")]
    result_type: &'static str,
    #[serde(flatten)]
    body: T,
}

#[derive(Serialize)]
struct ResultMeta {
    #[serde(rename = "io.modelcontextprotocol/serverInfo")]
    server_info: ServerInfo,
}

#[derive(Serialize)]
struct ServerInfo {
    name: &'static str,
    title: &'static str,
    version: &'static str,
    description: &'static str,
    icons: [Icon; 2],
}

/// An image a client may show the server by.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Icon {
    src: String,
    mime_type: &'static str,
    sizes: [&'static str; 1],
}

/// A result a client may cache: never for long, and only for the one who asked.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Cacheable<T> {
    ttl_ms: u64,
    cache_scope: &'static str,
    #[serde(flatten)]
    body: T,
}

impl<T> Cacheable<T> {
    fn new(body: T) -> Self {
        Self {
            ttl_ms: 0,
            cache_scope: "private",
            body,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Discovery {
    supported_versions: [&'static str; 1],
    capabilities: Capabilities,
    instructions: &'static str,
}

/// What Tidegate offers: tools, which don't change while it runs.
#[derive(Serialize)]
struct Capabilities {
    tools: ToolsCapability,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolsCapability {
    list_changed: bool,
}

#[derive(Serialize)]
struct ToolList {
    tools: &'static [tools::Definition],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolResult {
    content: [TextContent; 1],
    #[serde(skip_serializing_if = "Option::is_none")]
    structured_content: Option<Box<RawValue>>,
    is_error: bool,
}

#[derive(Serialize)]
struct TextContent {
    #[serde(rename = "type")]
    kind: &'static str,
    text: String,
}

impl TextContent {
    fn new(text: String) -> Self {
        Self { kind: "text", text }
    }
}
