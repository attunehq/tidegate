//! The OAuth authorization server agents sign in through: client registration
//! (RFC 7591), the token endpoint (authorization code with PKCE S256, and refresh), and the
//! metadata documents (RFC 8414, RFC 9728). The consent page itself is the web app's, through
//! the account API, whose check and decision are answered here too (`check_consent`,
//! `decide_consent`). Cross-origin headers are set per route, for agents in browsers.
//!
//! The rules (what a registration, an authorization request, or a token request must be, and
//! what each error says) are `tidegate_domain::oauth`'s; the state (clients, codes, grants) is
//! the store's accounts. This module joins the two over HTTP.

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::extract::rejection::BytesRejection;
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, PRAGMA, RETRY_AFTER};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use tidegate_domain::errors::{BadRequest, Never};
use tidegate_domain::ids::PersonId;
use tidegate_domain::model::{
    AuthorizationCheck, AuthorizationDecision, AuthorizationOutcome, AuthorizationRequest,
    ConsentClient, Decision,
};
use tidegate_domain::oauth::{
    AuthorizationServerMetadata, CORS_HEADERS, Checked, ClientInformation, IssuedCode,
    OAuthErrorBody, ProtectedResourceMetadata, RegistrationError, TokenError, TokenRequest,
    TokenResponse, check_authorization, check_registration, redirect_with,
};
use tidegate_store::accounts::{AccountsError, AgentTokens, CodeRequest, GrantRequest};

use crate::AppState;
use crate::http::error::ApiError;
use crate::load;

/// `GET /.well-known/oauth-authorization-server`: the authorization server's metadata.
pub async fn authorization_server_metadata(State(state): State<AppState>) -> Response {
    with_cors(Json(AuthorizationServerMetadata::new(&state.origin)).into_response())
}

/// `GET /.well-known/oauth-protected-resource/mcp`: the MCP endpoint's resource metadata. Only
/// `access-control-allow-origin` is set: there is no preflight for a plain `GET`.
pub async fn protected_resource_metadata(State(state): State<AppState>) -> Response {
    let mut response = Json(ProtectedResourceMetadata::new(&state.origin)).into_response();
    response.headers_mut().insert(
        HeaderName::from_static("access-control-allow-origin"),
        HeaderValue::from_static("*"),
    );
    response
}

/// `OPTIONS` on the metadata, registration, and token endpoints: a CORS preflight. 204.
pub async fn preflight() -> Response {
    with_cors(StatusCode::NO_CONTENT.into_response())
}

/// `POST /oauth/register`: registers a public client. 201 with its metadata, 400 with an RFC 7591
/// error, or 429 with `Retry-After` when too many are registering ([`load::register`]).
///
/// The body is read as JSON whatever its content type says, as RFC 7591 clients don't all send
/// one.
pub async fn register(
    State(state): State<AppState>,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let body = match body {
        Ok(body) => body,
        Err(rejection) => return unreadable(&rejection),
    };
    let registration = match check_registration(&body) {
        Ok(registration) => registration,
        Err(error) => return registration_error(&error),
    };
    if let Err(retry_after) = load::register() {
        let mut response = registration_error(&RegistrationError::TooMany { retry_after });
        response
            .headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from(retry_after));
        return response;
    }
    let client = match state
        .accounts
        .register_client(&registration.name, &registration.redirect_uris)
        .await
    {
        Ok(client) => client,
        Err(error) => return oauth_failed(&error),
    };
    // Whole seconds since the epoch; a timestamp is never negative, so dividing floors.
    let issued_at = state.clock.now().get() / 1000;
    no_store(
        StatusCode::CREATED,
        &ClientInformation::new(client, issued_at),
    )
}

/// `POST /oauth/token`: exchanges a code or a refresh token for tokens, from a form body. 200,
/// or 400 or 401 with an RFC 6749 error.
///
/// The body is read as a form whatever its content type says; anything that isn't one names
/// nothing, so it is refused for naming no client.
pub async fn token(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let body = match body {
        Ok(body) => body,
        Err(rejection) => return unreadable(&rejection),
    };
    // A header that isn't visible ASCII names no client, as an absent one doesn't.
    let authorization = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let request = match TokenRequest::parse(&body, authorization, &state.origin) {
        Ok(request) => request,
        Err(error) => return token_error(&error),
    };
    match exchange(&state, request).await {
        Ok(Ok(tokens)) => {
            let mut response = no_store(
                StatusCode::OK,
                &TokenResponse::new(
                    &tokens.access_token,
                    tokens.expires_in,
                    &tokens.refresh_token,
                ),
            );
            response
                .headers_mut()
                .insert(PRAGMA, HeaderValue::from_static("no-cache"));
            response
        }
        Ok(Err(error)) => token_error(&error),
        Err(error) => oauth_failed(&error),
    }
}

/// Carries out a token request: redeems its code (using it up, whatever follows) and grants
/// tokens, or refreshes its grant.
async fn exchange(
    state: &AppState,
    request: TokenRequest,
) -> Result<Result<AgentTokens, TokenError>, AccountsError> {
    match request {
        TokenRequest::AuthorizationCode(exchange) => {
            let Some(redeemed) = state.accounts.redeem_code(&exchange.code).await? else {
                return Ok(Err(TokenError::InvalidCode));
            };
            let issued = IssuedCode {
                client: &redeemed.client,
                redirect_uri: &redeemed.redirect_uri,
                code_challenge: &redeemed.code_challenge,
            };
            if !exchange.redeems(issued) {
                return Ok(Err(TokenError::InvalidCode));
            }
            let grant = GrantRequest {
                client: redeemed.client,
                tenant: redeemed.tenant,
                person: redeemed.person,
            };
            Ok(state
                .accounts
                .grant(&grant)
                .await?
                .ok_or(TokenError::NoLongerMember))
        }
        TokenRequest::RefreshToken {
            client,
            refresh_token,
        } => Ok(state
            .accounts
            .refresh(&refresh_token, &client)
            .await?
            .ok_or(TokenError::InvalidRefreshToken)),
    }
}

/// `POST /account/authorizations/check`, past its extractors: what the consent page should do
/// with an agent's authorization request.
pub(crate) async fn check_consent(
    state: &AppState,
    request: &AuthorizationRequest,
) -> Result<AuthorizationCheck, ApiError<Never>> {
    Ok(match checked(state, request).await? {
        Checked::Valid {
            client,
            redirect_uri,
            ..
        } => AuthorizationCheck::Valid {
            client: ConsentClient { name: client.name },
            redirect_uri,
        },
        Checked::Invalid { message } => AuthorizationCheck::Invalid {
            message: message.to_owned(),
        },
        Checked::Redirect { to } => AuthorizationCheck::Redirect { to },
    })
}

/// `POST /account/authorizations`, past its extractors: `person`'s decision on an authorization
/// request, as where to send them. Letting the agent into an organization `person` isn't in is
/// 403.
pub(crate) async fn decide_consent(
    state: &AppState,
    person: &PersonId,
    decision: AuthorizationDecision,
) -> Result<AuthorizationOutcome, ApiError<Never>> {
    let (client, redirect_uri, code_challenge, agent_state) =
        match checked(state, &decision.request).await? {
            Checked::Valid {
                client,
                redirect_uri,
                code_challenge,
                state,
            } => (client, redirect_uri, code_challenge, state),
            Checked::Invalid { message } => {
                return Ok(AuthorizationOutcome::Invalid {
                    message: message.to_owned(),
                });
            }
            Checked::Redirect { to } => return Ok(AuthorizationOutcome::Redirect { to }),
        };
    let iss = state.origin.as_str();
    let agent_state = agent_state.as_deref();
    let to = match decision.decision {
        Decision::Deny {} => redirect_with(
            &redirect_uri,
            &[
                ("error", Some("access_denied")),
                ("error_description", Some("The person declined.")),
                ("state", agent_state),
                ("iss", Some(iss)),
            ],
        ),
        Decision::Allow { organization } => {
            let request = CodeRequest {
                client: client.id,
                tenant: organization,
                person: person.clone(),
                redirect_uri: redirect_uri.clone(),
                code_challenge,
            };
            // The statement that issues the code checks the membership: no code means the person
            // isn't in the organization.
            let code = state
                .accounts
                .issue_code(&request)
                .await
                .map_err(|error| ApiError::failed(&error))?
                .ok_or(ApiError::Forbidden)?;
            redirect_with(
                &redirect_uri,
                &[
                    ("code", Some(code.expose())),
                    ("state", agent_state),
                    ("iss", Some(iss)),
                ],
            )
        }
    };
    // The address matched a registered one, so it parses; were it not to, that is the server's
    // fault, not the person's.
    let to = to.map_err(|error| ApiError::failed(&error))?;
    Ok(AuthorizationOutcome::Redirect { to })
}

/// An authorization request checked against the client it names.
async fn checked(
    state: &AppState,
    request: &AuthorizationRequest,
) -> Result<Checked, ApiError<Never>> {
    let client = state
        .accounts
        .client(request.client_id.as_str())
        .await
        .map_err(|error| ApiError::failed(&error))?;
    Ok(check_authorization(request, client.as_ref(), &state.origin))
}

/// `body` as JSON with `status`, the cross-origin headers, and `cache-control: no-store`: what
/// registration and the token endpoint answer, success or error.
fn no_store(status: StatusCode, body: &impl Serialize) -> Response {
    let mut response = with_cors((status, Json(body)).into_response());
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// A registration's refusal (RFC 7591 §3.2.2).
fn registration_error(error: &RegistrationError) -> Response {
    oauth_error(error.status(), &error.body())
}

/// A token request's refusal (RFC 6749 §5.2).
fn token_error(error: &TokenError) -> Response {
    oauth_error(error.status(), &error.body())
}

fn oauth_error(status: StatusCode, body: &OAuthErrorBody) -> Response {
    no_store(status, body)
}

/// 500 `Internal` for a registration or token request the server failed (503 `Unavailable` if
/// it lost the database's connection), with the cross-origin headers, so an agent in a browser can
/// read that it failed rather than seeing a network error.
fn oauth_failed(error: &(dyn std::error::Error + 'static)) -> Response {
    let mut response = with_cors(ApiError::<Never>::failed(error).into_response());
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// A body that couldn't be read: 413 `PayloadTooLarge` past the server's limit, else 400
/// `BadRequest`. Either way the envelope, with the cross-origin headers.
fn unreadable(rejection: &BytesRejection) -> Response {
    let response = if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
        ApiError::<Never>::PayloadTooLarge.into_response()
    } else {
        ApiError::<Never>::BadRequest(BadRequest::new(format!(
            "body: it could not be read: {}",
            rejection.body_text()
        )))
        .into_response()
    };
    with_cors(response)
}

/// `response` with the cross-origin headers ([`CORS_HEADERS`]).
fn with_cors(mut response: Response) -> Response {
    let headers = response.headers_mut();
    for (name, value) in CORS_HEADERS {
        headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    response
}
