//! The MCP server, at `POST /mcp`: the 2026-07-28 revision of the Model Context
//! Protocol, stateless, one JSON-RPC 2.0 message per POST. An agent acts with an OAuth access
//! token as a person in one organization; the tenant tools call the same tenant operations the
//! API does, their schemas generated from the same Rust types. The instructions point the agent
//! at the user guide, on Attune's site, and say where the person can get help (`src/guide.ts`'s
//! `SUPPORT_EMAIL` and `SUPPORT_URL`).
//!
//! A request goes through, in order:
//! 1. authentication ([`respond`]): a bearer access token, or 401 pointing at the protected
//!    resource's metadata, where an agent learns how to sign in;
//! 2. admission (`transport`): the HTTP and JSON-RPC rules of the revision;
//! 3. the method (`methods`), and for `tools/call`, the tool (`tools`), which calls the
//!    tenant's operation in the store, as the API does.
//!
//! The router sends only POST here; GET and DELETE, which earlier revisions used, are 405.

mod methods;
mod rpc;
mod schema;
mod tools;
mod transport;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::header::{AUTHORIZATION, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use snafu::Report;
use tidegate_domain::access::{Caller, SignedIn};
use tidegate_domain::credentials::mcp_access_token;
use tidegate_domain::ids::TenantId;
use tidegate_domain::site::Origin;
use tidegate_store::pool::lost_connection;

use crate::AppState;
use crate::load::{token_proven, token_refused};
use crate::mcp::transport::Admitted;

/// `POST /mcp`: one JSON-RPC message. Without a valid access token it is 401 with
/// `WWW-Authenticate` naming the protected resource's metadata.
pub async fn handle(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    respond(&state, &state.origin, &headers, &body).await
}

/// Answers a POST to `/mcp`, served at `origin`.
pub async fn respond(
    state: &AppState,
    origin: &Origin,
    headers: &HeaderMap,
    body: &[u8],
) -> Response {
    let delegate = match authenticate(state, origin, headers).await {
        Ok(delegate) => delegate,
        Err(refusal) => return refusal,
    };
    match transport::admit(headers, body) {
        Err(refusal) => refusal,
        Ok(Admitted::Notification) => rpc::empty(StatusCode::ACCEPTED),
        Ok(Admitted::Request(request)) => methods::dispatch(state, &delegate, request).await,
    }
}

/// Who a request acts for: a person, in the organization their agent was let into.
#[derive(Clone, Debug)]
pub(crate) struct Delegate {
    /// The organization, as the access token names it.
    pub tenant: TenantId,
    /// The person, through their agent, as each tenant call names its caller.
    pub caller: Caller,
    /// Where Tidegate is served, where the organization's services call it.
    pub origin: Origin,
}

/// The request's delegate, from its access token, or the 401 that tells the agent how to sign
/// in. The token names the person and the organization; each tool's tenant call checks the
/// person is still a member, and their role.
async fn authenticate(
    state: &AppState,
    origin: &Origin,
    headers: &HeaderMap,
) -> Result<Delegate, Response> {
    let Some(header) = headers.get(AUTHORIZATION) else {
        return Err(unauthorized(origin, false));
    };
    let Some(token) = header.to_str().ok().and_then(mcp_access_token) else {
        return Err(unauthorized(origin, true));
    };
    match state.accounts.agent(token).await {
        Ok(Some(agent)) => {
            token_proven();
            Ok(Delegate {
                tenant: agent.tenant,
                caller: Caller::Person {
                    person: agent.person,
                    signed_in: SignedIn::Agent {
                        client: agent.client,
                        name: agent.name,
                    },
                },
                origin: origin.clone(),
            })
        }
        Ok(None) => {
            token_refused();
            Err(unauthorized(origin, true))
        }
        Err(failed) => {
            let cause = format!(
                "the MCP endpoint failed to look up an access token: {}",
                Report::from_error(&failed)
            );
            Err(if lost_connection(&failed) {
                rpc::database_unavailable(None, cause)
            } else {
                rpc::internal(None, cause)
            })
        }
    }
}

/// 401, empty, with the `WWW-Authenticate` challenge that names the protected resource's
/// metadata (RFC 9728), and, for a token that was presented but isn't good, says so.
fn unauthorized(origin: &Origin, invalid_token: bool) -> Response {
    let metadata =
        format!("resource_metadata=\"{origin}/.well-known/oauth-protected-resource/mcp\"");
    let challenge = if invalid_token {
        format!(
            "Bearer {metadata}, error=\"invalid_token\", error_description=\"The access token is not valid for Tidegate's MCP endpoint.\""
        )
    } else {
        format!("Bearer {metadata}")
    };
    let mut response = rpc::empty(StatusCode::UNAUTHORIZED);
    // An origin is a URL's scheme, host, and port, all visible ASCII, so the header is valid;
    // were it not, the 401 would still refuse, only without the challenge.
    if let Ok(value) = HeaderValue::from_str(&challenge) {
        response.headers_mut().insert(WWW_AUTHENTICATE, value);
    }
    response
}

/// What an agent is told about Tidegate when it discovers the server.
const INSTRUCTIONS: &str = "Tidegate tracks and limits what an organization's services spend on usage-priced APIs. You act as the person who signed you in, in the organization they chose, with their role there: members read; admins also define apps, meters, prices, and budgets, and manage API keys.

- An app is one of the organization's services or products, whose spend is counted apart. An API key belongs to one app, or to none, and every reservation it makes is its app's. No request names an app.
- An environment is where a service runs: production, staging, development. An API key spends in one environment, production unless it was created for another, and every reservation it makes is in it. No request names an environment.
- A meter counts what a vendor charges for, in whole units of its own: tokens, credits, calls, or micro-dollars (millionths of a dollar) for vendors that bill in currency.
- A budget limits spend in each window: one meter's, in that meter's units, or one or more meters', in micro-dollars, each reservation at its meters' prices when it was made. It can be narrowed to one app's reservations, to one environment's, and to reservations carrying given labels, and split by label keys to cap each of their values apart. Its alerts mail people as a window's spend nears its limit; set_budget_alerts changes them.
- A price turns a meter's units into dollars, for reports and for budgets in micro-dollars. Costs are in micro-dollars: 2500000 is $2.50.
- Services reserve a call's estimated cost before making it, with their own API keys, and may settle it with the actual cost later. Agents read that spend through budgets, and add it up by app, environment, vendor, meter, or label, or two of them together, over any range with spend_report; they never reserve.
- Times are epoch milliseconds.

Tidegate's user guide, at https://attune.inc/tidegate/docs, explains each of these in more depth, along with how services call Tidegate. Each page is also markdown at its address with .md added, such as https://attune.inc/tidegate/docs/budgets.md, and the first, which lists the others, is at https://attune.inc/tidegate/docs/_index.md. Read the pages a request touches before changing anything, such as the budgets page before defining a budget. Its examples leave the organization's API endpoint as a placeholder; get_api_endpoint gives it.

For help with Tidegate itself, point the person to Tidegate's community at https://tidegate.attune.inc/community, where they can ask questions and report bugs. It is public: leave API keys and customers' data out of anything posted there, and send security problems to support@tidegate.attune.inc instead. Organizations on a paid plan can also write to support@tidegate.attune.inc about anything else.";
