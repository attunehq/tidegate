//! The signed-in person's endpoints: their account, signing out, linking another provider's
//! account, the agents they connected and disconnecting one, and the consent page's check and
//! decision. Each needs a person's session; an API key is 403.

use axum::Json;
use axum::extract::State;
use axum::http::HeaderValue;
use axum::http::header::{CACHE_CONTROL, SET_COOKIE};
use axum::response::{IntoResponse, NoContent, Response};
use serde::Deserialize;
use tidegate_domain::errors::{
    AgentNotFound, DisconnectAgentError, LinkError, Never, ProviderOff, SignInAgain,
};
use tidegate_domain::ids::GrantId;
use tidegate_domain::model::{
    Account, AuthorizationCheck, AuthorizationDecision, AuthorizationOutcome, AuthorizationRequest,
    ConnectedAgent, SignInProvider,
};

use crate::AppState;
use crate::http::error::ApiError;
use crate::http::extract::{Params, Payload, SignedInPerson};

/// `GET /account`: the person and the organizations they are in.
pub async fn account(
    State(state): State<AppState>,
    person: SignedInPerson,
) -> Result<Json<Account>, ApiError<Never>> {
    // A session whose person is gone is a fault (`PersonMissing`), a 500: deleting a person
    // deletes their sessions with them, so only a bug or a hand-edited database gets here.
    match state.accounts.account(&person.person).await {
        Ok(account) => Ok(Json(account)),
        Err(error) => Err(ApiError::failed(&error)),
    }
}

/// `POST /account/sign-out`: ends the session the request carried. 204.
pub async fn sign_out(
    State(state): State<AppState>,
    person: SignedInPerson,
) -> Result<NoContent, ApiError<Never>> {
    // The session the credential step found, not the header read a second time, so whatever
    // form of the header signed the request in is the session that ends.
    match state.accounts.sign_out(person.session.expose()).await {
        Ok(()) => Ok(NoContent),
        Err(error) => Err(ApiError::failed(&error)),
    }
}

/// The link endpoint's path: the provider whose account to link.
#[derive(Deserialize)]
pub struct LinkPath {
    provider: SignInProvider,
}

/// `POST /account/links/{provider}`: starts linking an account of the provider's to the person,
/// answering the provider's URL for the page to send them to, and setting the sign-in cookie that
/// lets this browser, and no other, finish it at the provider's callback. 404 `ProviderOff` when
/// the provider isn't configured; 409 `SignInAgain` when the person signed in more than ten
/// minutes ago, since a linked account signs in as them long after the session that linked it
/// ends: whoever holds a session someone else made can't keep the person that way.
pub async fn link(
    State(state): State<AppState>,
    person: SignedInPerson,
    Params(LinkPath { provider }): Params<LinkPath>,
) -> Result<Response, ApiError<LinkError>> {
    if !person.signed_in.is_recent(state.clock.now()) {
        return Err(ApiError::Domain(LinkError::SignInAgain(SignInAgain {})));
    }
    match crate::sign_in::start_link(&state, &person.person, provider).await {
        Ok(Some((start, cookie))) => {
            let cookie = HeaderValue::from_str(&cookie).map_err(|error| ApiError::Internal {
                cause: format!("a sign-in header could not be written: {error}"),
            })?;
            let mut response = Json(start).into_response();
            let headers = response.headers_mut();
            headers.insert(SET_COOKIE, cookie);
            headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            Ok(response)
        }
        Ok(None) => Err(ApiError::Domain(LinkError::ProviderOff(ProviderOff {
            provider,
        }))),
        Err(error) => Err(ApiError::failed(&error)),
    }
}

/// `GET /account/agents`: the agents the person connected, in every organization, that still
/// last, the most recently connected first.
pub async fn agents(
    State(state): State<AppState>,
    person: SignedInPerson,
) -> Result<Json<Vec<ConnectedAgent>>, ApiError<Never>> {
    match state.accounts.connected_agents(&person.person).await {
        Ok(agents) => Ok(Json(agents)),
        Err(error) => Err(ApiError::failed(&error)),
    }
}

/// The disconnect endpoint's path: the agent's grant.
#[derive(Deserialize)]
pub struct AgentPath {
    id: GrantId,
}

/// `DELETE /account/agents/{id}`: disconnects one of the person's agents, whose tokens stop
/// working at once. 204. 404 `AgentNotFound` for an agent that isn't theirs, or is gone.
pub async fn disconnect_agent(
    State(state): State<AppState>,
    person: SignedInPerson,
    Params(AgentPath { id }): Params<AgentPath>,
) -> Result<NoContent, ApiError<DisconnectAgentError>> {
    match state.accounts.disconnect_agent(&person.person, &id).await {
        Ok(true) => Ok(NoContent),
        Ok(false) => Err(ApiError::Domain(DisconnectAgentError::AgentNotFound(
            AgentNotFound { id },
        ))),
        Err(error) => Err(ApiError::failed(&error)),
    }
}

/// `POST /account/authorizations/check`: whether the consent page's authorization request is
/// valid, and for which agent.
pub async fn check_authorization(
    State(state): State<AppState>,
    // Any signed-in person may check a request; which person matters only when they decide.
    _person: SignedInPerson,
    Payload(request): Payload<AuthorizationRequest>,
) -> Result<Json<AuthorizationCheck>, ApiError<Never>> {
    crate::oauth::check_consent(&state, &request)
        .await
        .map(Json)
}

/// `POST /account/authorizations`: the person's decision, as where to send the agent. An
/// organization that isn't the person's is 403.
pub async fn decide_authorization(
    State(state): State<AppState>,
    person: SignedInPerson,
    Payload(decision): Payload<AuthorizationDecision>,
) -> Result<Json<AuthorizationOutcome>, ApiError<Never>> {
    crate::oauth::decide_consent(&state, &person.person, decision)
        .await
        .map(Json)
}
