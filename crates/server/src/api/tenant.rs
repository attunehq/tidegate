//! The tenant endpoints, `/tenants/{tenant}/…`. Each takes the
//! request's credential first, so authentication runs before input is decoded, then calls the
//! tenant's operation as the credential's caller and maps its answer: a refusal to 401 or 403,
//! admission's to 403 or 503, a declared domain error to its envelope, a store failure to 500.

use axum::Json;
use axum::extract::State;
use axum::http::header::SET_COOKIE;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, NoContent, Response};
use serde::Deserialize;
use tidegate_domain::access::{CapabilityKind, Refused};
use tidegate_domain::credentials::{NewKey, TokenKind, new_key, new_token};
use tidegate_domain::errors::{
    AddMemberError, BudgetError, ConnectGitHubError, CreateKeyError, DefineBudgetError,
    DefineMeterError, DisconnectGitHubError, ErrorEnvelope, GitHubAccountNotFound, GitHubAppOff,
    GitHubNotLinked, GitHubUnavailable, MembershipNeedsAcceptance, Never, ProviderOff,
    RemoveAppError, RemoveMemberError, RemoveMeterError, RemovePriceError, RemoveSlackChannelError,
    RenameBudgetError, ReserveError, RevokeKeyError, SetAlertAddressError, SetBudgetAlertsError,
    SetBudgetLimitError, SetBudgetStatusError, SetChannelAlertsError, SetGitHubSettingsError,
    SetMemberRoleError, SetPriceError, SettleError, SpendError, StartSlackInstallError,
};
use tidegate_domain::ids::{
    AppId, BudgetId, EnvironmentId, KeyId, MeterId, PersonId, SlackChannelId, SlackWorkspaceId,
    TenantId,
};
use tidegate_domain::model::{
    Access, AddedMember, Addressee, AlertAddress, AlertPreference, ApiKey, AppDefinition,
    BudgetState, ChannelPosts, ConnectGitHub, CreatedKey, EffectivePrice, GitHubConnection,
    GitHubConnections, GitHubSettings, HistoryPage, KeyRequest, Member, MemberRequest,
    MeterDefinition, NewBudget, NewMember, Newcomer, Price, Reservation, ReserveRequest, Retention,
    SetAlertAddress, SetAlertPreference, SetAlerts, SetLimit, SetName, SetRole, SetStatus,
    SettleRequest, Settlement, SignInProvider, SlackChannel, SlackInstallStart, SpendQuery,
    SpendReport,
};
use tidegate_domain::num::{self, GitHubId, SafeInt, Timestamp};
use tidegate_domain::policy::Joining;
use tidegate_domain::rules::spend::MAX_REPORT_BYTES;
use tidegate_domain::slack::install_cookie;
use tidegate_store::tenants::{Called, Tenant};

use crate::http::error::ApiError;
use crate::http::extract::{Credential, Params, Payload, QueryParams};
use crate::load::{token_proven, token_refused};
use crate::log::ErrorCause;
use crate::{AppState, github, github_app};

/// `/tenants/{tenant}`.
#[derive(Clone, Debug, Deserialize)]
pub struct TenantPath {
    /// The organization.
    pub tenant: TenantId,
}

/// `/tenants/{tenant}/apps/{id}`.
#[derive(Clone, Debug, Deserialize)]
pub struct AppPath {
    /// The organization.
    pub tenant: TenantId,
    /// The app.
    pub id: AppId,
}

/// `/tenants/{tenant}/meters/{id}`.
#[derive(Clone, Debug, Deserialize)]
pub struct MeterPath {
    /// The organization.
    pub tenant: TenantId,
    /// The meter.
    pub id: MeterId,
}

/// `/tenants/{tenant}/prices/{meter}/{startsAt}`.
#[derive(Clone, Debug, Deserialize)]
pub struct PricePath {
    /// The organization.
    pub tenant: TenantId,
    /// The price's meter.
    pub meter: MeterId,
    /// When the price starts, in epoch milliseconds.
    #[serde(rename = "startsAt", deserialize_with = "num::from_param")]
    pub starts_at: Timestamp,
}

/// `/tenants/{tenant}/budgets/{id}` and its `/limit`.
#[derive(Clone, Debug, Deserialize)]
pub struct BudgetPath {
    /// The organization.
    pub tenant: TenantId,
    /// The budget.
    pub id: BudgetId,
}

/// `/tenants/{tenant}/keys/{id}`.
#[derive(Clone, Debug, Deserialize)]
pub struct KeyPath {
    /// The organization.
    pub tenant: TenantId,
    /// The key.
    pub id: KeyId,
}

/// `/tenants/{tenant}/github/installations/{installation}`.
#[derive(Clone, Debug, Deserialize)]
pub struct InstallationPath {
    /// The organization.
    pub tenant: TenantId,
    /// The GitHub installation.
    #[serde(deserialize_with = "num::from_param")]
    pub installation: GitHubId,
}

/// `/tenants/{tenant}/members/{person}` and its `/role`.
#[derive(Clone, Debug, Deserialize)]
pub struct MemberPath {
    /// The organization.
    pub tenant: TenantId,
    /// The member.
    pub person: PersonId,
}

/// The history's query: `?before=<sequence>`, to page back from.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryQuery {
    /// Entries before this sequence number, or the newest when absent.
    #[serde(default, deserialize_with = "num::option_from_param")]
    pub before: Option<SafeInt>,
}

/// The tenant a request names.
fn tenant(state: &AppState, id: TenantId) -> Tenant<'_> {
    state.tenants.get(id)
}

/// The answer of an operation that declares no errors of its own: the tenant's refusal is 401 or
/// 403, admission's is 403 or 503, and a store failure is 500. The tenant looks up an API key, so
/// it is here that the load gate learns whether the caller's is good.
fn answered<T, E: ErrorEnvelope>(called: Called<T>) -> Result<T, ApiError<E>> {
    match &called {
        Ok(Err(Refused::Unauthenticated)) => token_refused(),
        Ok(Ok(_) | Err(Refused::Forbidden | Refused::NotAdmitted(_))) => token_proven(),
        Err(_) => {}
    }
    match called {
        Ok(Ok(answer)) => Ok(answer),
        Ok(Err(Refused::Unauthenticated)) => Err(ApiError::Unauthorized),
        Ok(Err(Refused::Forbidden)) => Err(ApiError::Forbidden),
        Ok(Err(Refused::NotAdmitted(refusal))) => Err(ApiError::NotAdmitted(refusal)),
        Err(error) => Err(ApiError::failed(&error)),
    }
}

/// The answer of an operation with declared errors: as [`answered`], and each declared error is
/// its own envelope and status.
fn decided<T, E: ErrorEnvelope>(called: Called<Result<T, E>>) -> Result<T, ApiError<E>> {
    answered(called)?.map_err(ApiError::Domain)
}

/// `POST …/reservations`.
pub async fn reserve(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
    Payload(request): Payload<ReserveRequest>,
) -> Result<Json<Reservation>, ApiError<ReserveError>> {
    let called = tenant(&state, path.tenant)
        .reserve(&credential.caller(), &request)
        .await;
    decided(called).map(Json)
}

/// `POST …/settlements`.
pub async fn settle(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
    Payload(request): Payload<SettleRequest>,
) -> Result<Json<Settlement>, ApiError<SettleError>> {
    let called = tenant(&state, path.tenant)
        .settle(&credential.caller(), &request)
        .await;
    decided(called).map(Json)
}

/// `GET …/apps`.
pub async fn apps(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
) -> Result<Json<Vec<AppDefinition>>, ApiError<Never>> {
    let called = tenant(&state, path.tenant).apps(&credential.caller()).await;
    answered(called).map(Json)
}

/// `POST …/apps`.
pub async fn define_app(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
    Payload(app): Payload<AppDefinition>,
) -> Result<Json<AppDefinition>, ApiError<Never>> {
    let called = tenant(&state, path.tenant)
        .define_app(&credential.caller(), &app)
        .await;
    answered(called).map(Json)
}

/// `DELETE …/apps/{id}`. 204.
pub async fn remove_app(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<AppPath>,
) -> Result<NoContent, ApiError<RemoveAppError>> {
    let called = tenant(&state, path.tenant)
        .remove_app(&credential.caller(), &path.id)
        .await;
    decided(called).map(|()| NoContent)
}

/// `GET …/environments`.
pub async fn environments(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
) -> Result<Json<Vec<EnvironmentId>>, ApiError<Never>> {
    let called = tenant(&state, path.tenant)
        .environments(&credential.caller())
        .await;
    answered(called).map(Json)
}

/// `GET …/retention`.
pub async fn retention(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
) -> Result<Json<Retention>, ApiError<Never>> {
    let called = tenant(&state, path.tenant)
        .retention(&credential.caller())
        .await;
    answered(called).map(Json)
}

/// `GET …/meters`.
pub async fn meters(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
) -> Result<Json<Vec<MeterDefinition>>, ApiError<Never>> {
    let called = tenant(&state, path.tenant)
        .meters(&credential.caller())
        .await;
    answered(called).map(Json)
}

/// `POST …/meters`.
pub async fn define_meter(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
    Payload(meter): Payload<MeterDefinition>,
) -> Result<Json<MeterDefinition>, ApiError<DefineMeterError>> {
    let called = tenant(&state, path.tenant)
        .define_meter(&credential.caller(), &meter)
        .await;
    decided(called).map(Json)
}

/// `DELETE …/meters/{id}`. 204.
pub async fn remove_meter(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<MeterPath>,
) -> Result<NoContent, ApiError<RemoveMeterError>> {
    let called = tenant(&state, path.tenant)
        .remove_meter(&credential.caller(), &path.id)
        .await;
    decided(called).map(|()| NoContent)
}

/// `GET …/prices`.
pub async fn prices(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
) -> Result<Json<Vec<EffectivePrice>>, ApiError<Never>> {
    let called = tenant(&state, path.tenant)
        .prices(&credential.caller())
        .await;
    answered(called).map(Json)
}

/// `POST …/prices`.
pub async fn set_price(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
    Payload(price): Payload<Price>,
) -> Result<Json<Price>, ApiError<SetPriceError>> {
    let called = tenant(&state, path.tenant)
        .set_price(&credential.caller(), &price)
        .await;
    decided(called).map(Json)
}

/// `DELETE …/prices/{meter}/{starts_at}`. 204.
pub async fn remove_price(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<PricePath>,
) -> Result<NoContent, ApiError<RemovePriceError>> {
    let called = tenant(&state, path.tenant)
        .remove_price(&credential.caller(), &path.meter, path.starts_at)
        .await;
    // The removed price is for the history, which records it; the endpoint answers with no body.
    decided(called).map(|_removed| NoContent)
}

/// `GET …/budgets`.
pub async fn budgets(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
) -> Result<Json<Vec<BudgetState>>, ApiError<Never>> {
    let called = tenant(&state, path.tenant)
        .budgets(&credential.caller())
        .await;
    answered(called).map(Json)
}

/// `GET …/budgets/{id}`.
pub async fn budget(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<BudgetPath>,
) -> Result<Json<BudgetState>, ApiError<BudgetError>> {
    let called = tenant(&state, path.tenant)
        .budget(&credential.caller(), &path.id)
        .await;
    decided(called).map(Json)
}

/// `POST …/budgets`: today's definition, with a name, an id, or both, or one with a single
/// `meter` and an id, as clients sent before budgets could be in micro-dollars.
pub async fn define_budget(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
    Payload(definition): Payload<NewBudget>,
) -> Result<Json<BudgetState>, ApiError<DefineBudgetError>> {
    let called = tenant(&state, path.tenant)
        .define_budget(&credential.caller(), &definition)
        .await;
    decided(called).map(Json)
}

/// `PUT …/budgets/{id}/limit`.
pub async fn set_budget_limit(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<BudgetPath>,
    Payload(limit): Payload<SetLimit>,
) -> Result<Json<BudgetState>, ApiError<SetBudgetLimitError>> {
    let called = tenant(&state, path.tenant)
        .set_budget_limit(&credential.caller(), &path.id, limit.limit)
        .await;
    decided(called).map(Json)
}

/// `PUT …/budgets/{id}/status`.
pub async fn set_budget_status(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<BudgetPath>,
    Payload(status): Payload<SetStatus>,
) -> Result<Json<BudgetState>, ApiError<SetBudgetStatusError>> {
    let called = tenant(&state, path.tenant)
        .set_budget_status(&credential.caller(), &path.id, status.status)
        .await;
    decided(called).map(Json)
}

/// `PUT …/budgets/{id}/name`.
pub async fn rename_budget(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<BudgetPath>,
    Payload(request): Payload<SetName>,
) -> Result<Json<BudgetState>, ApiError<RenameBudgetError>> {
    let called = tenant(&state, path.tenant)
        .rename_budget(&credential.caller(), &path.id, &request.name)
        .await;
    decided(called).map(Json)
}

/// `PUT …/budgets/{id}/alerts`.
pub async fn set_budget_alerts(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<BudgetPath>,
    Payload(request): Payload<SetAlerts>,
) -> Result<Json<BudgetState>, ApiError<SetBudgetAlertsError>> {
    let called = tenant(&state, path.tenant)
        .set_budget_alerts(&credential.caller(), &path.id, &request.alerts)
        .await;
    decided(called).map(Json)
}

/// `POST …/spend`.
pub async fn spend(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
    Payload(query): Payload<SpendQuery>,
) -> Result<Json<SpendReport>, ApiError<SpendError>> {
    let called = tenant(&state, path.tenant)
        .spend(&credential.caller(), &query, MAX_REPORT_BYTES)
        .await;
    decided(called).map(Json)
}

/// `GET …/keys`.
pub async fn keys(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
) -> Result<Json<Vec<ApiKey>>, ApiError<Never>> {
    let called = tenant(&state, path.tenant).keys(&credential.caller()).await;
    answered(called).map(Json)
}

/// `POST …/keys`. 201, with the secret, which is never shown again. The id and secret are made
/// before the tenant is called, even if it then refuses.
pub async fn create_key(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
    Payload(request): Payload<KeyRequest>,
) -> Result<(StatusCode, Json<CreatedKey>), ApiError<CreateKeyError>> {
    let NewKey { id, secret, hash } = new_key(&mut rand::rng());
    let called = tenant(&state, path.tenant)
        .create_key(&credential.caller(), &id, &hash, &request)
        .await;
    decided(called).map(|key| (StatusCode::CREATED, Json(CreatedKey { key, secret })))
}

/// `DELETE …/keys/{id}`. 204.
pub async fn revoke_key(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<KeyPath>,
) -> Result<NoContent, ApiError<RevokeKeyError>> {
    let called = tenant(&state, path.tenant)
        .revoke_key(&credential.caller(), &path.id)
        .await;
    decided(called).map(|()| NoContent)
}

/// `GET …/history`.
pub async fn history(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
    QueryParams(query): QueryParams<HistoryQuery>,
) -> Result<Json<HistoryPage>, ApiError<Never>> {
    let called = tenant(&state, path.tenant)
        .history(&credential.caller(), query.before)
        .await;
    answered(called).map(Json)
}

/// `GET …/access`: what the caller may do here, for a client to show its controls by.
pub async fn access(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
) -> Result<Json<Access>, ApiError<Never>> {
    let called = tenant(&state, path.tenant)
        .access(&credential.caller())
        .await;
    answered(called).map(Json)
}

/// `GET …/members`.
pub async fn members(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
) -> Result<Json<Vec<Member>>, ApiError<Never>> {
    let called = tenant(&state, path.tenant)
        .members(&credential.caller())
        .await;
    answered(called).map(Json)
}

/// `POST …/members`: adds the person, and mails them that it did, when this deployment sends
/// mail, the request asks for it, and they were named by email.
///
/// A person named by GitHub login is first found at GitHub, which says which account has the
/// login, once the caller is found allowed to add members and the policy makes a person a member
/// when added, so no call that would be refused anyway spends this deployment's GitHub reads. The
/// account is then added by its id, which no rename changes.
pub async fn add_member(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
    Payload(request): Payload<MemberRequest>,
) -> Result<Json<AddedMember>, Response> {
    let caller = credential.caller();
    let tenant = tenant(&state, path.tenant);
    let newcomer = match request.addressee {
        Addressee::Email(email) => Newcomer::Email(email),
        Addressee::GitHub(login) => {
            let Some(github) = state.github.as_deref() else {
                return Err(refuse(AddMemberError::ProviderOff(ProviderOff {
                    provider: SignInProvider::GitHub,
                })));
            };
            let access = answered::<_, AddMemberError>(tenant.access(&caller).await)
                .map_err(IntoResponse::into_response)?;
            if !access.capabilities.contains(&CapabilityKind::Members) {
                return Err(ApiError::<AddMemberError>::Forbidden.into_response());
            }
            if state.sign_in_policy.joining() == Joining::WhenAccepted {
                return Err(refuse(AddMemberError::MembershipNeedsAcceptance(
                    MembershipNeedsAcceptance::new(state.sign_in_policy.add_member_refusal()),
                )));
            }
            match github::find_account(&state.http, github, &login).await {
                Ok(Some(account)) => Newcomer::GitHub(account),
                Ok(None) => {
                    return Err(refuse(AddMemberError::GitHubAccountNotFound(
                        GitHubAccountNotFound { login },
                    )));
                }
                // 502, with why on the request's log line, as `docs/operating.md` searches for it.
                Err(error) => {
                    let mut response =
                        refuse(AddMemberError::GitHubUnavailable(GitHubUnavailable {}));
                    response.extensions_mut().insert(ErrorCause(format!(
                        "Finding a GitHub account failed: {}",
                        ErrorCause::of(&error).0
                    )));
                    return Err(response);
                }
            }
        }
    };
    let request = NewMember {
        newcomer,
        role: request.role,
        mail: request.mail,
    };
    let mail_origin = state.mail.as_ref().map(|_mailer| &state.origin);
    let called = tenant
        .add_member(
            &caller,
            &request,
            state.sign_in_policy.as_ref(),
            mail_origin,
        )
        .await;
    decided(called)
        .map(Json)
        .map_err(IntoResponse::into_response)
}

/// Adding a member's declared error, as its response.
fn refuse(error: AddMemberError) -> Response {
    ApiError::Domain(error).into_response()
}

/// `PUT …/members/{person}/role`.
pub async fn set_member_role(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<MemberPath>,
    Payload(role): Payload<SetRole>,
) -> Result<Json<Member>, ApiError<SetMemberRoleError>> {
    let called = tenant(&state, path.tenant)
        .set_member_role(&credential.caller(), &path.person, role.role)
        .await;
    decided(called).map(Json)
}

/// `DELETE …/members/{person}`. 204. Removing oneself is leaving, which any member may do.
pub async fn remove_member(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<MemberPath>,
) -> Result<NoContent, ApiError<RemoveMemberError>> {
    let called = tenant(&state, path.tenant)
        .remove_member(&credential.caller(), &path.person)
        .await;
    decided(called).map(|()| NoContent)
}

/// `GET …/alert-preference`.
pub async fn alert_preference(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
) -> Result<Json<AlertPreference>, ApiError<Never>> {
    let called = tenant(&state, path.tenant)
        .alert_preference(&credential.caller(), state.mail.is_some())
        .await;
    answered(called).map(Json)
}

/// `PUT …/alert-preference`.
pub async fn set_alert_preference(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
    Payload(request): Payload<SetAlertPreference>,
) -> Result<Json<AlertPreference>, ApiError<Never>> {
    let called = tenant(&state, path.tenant)
        .set_alert_preference(&credential.caller(), request.setting, state.mail.is_some())
        .await;
    answered(called).map(Json)
}

/// `GET …/alert-address`.
pub async fn alert_address(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
) -> Result<Json<AlertAddress>, ApiError<Never>> {
    let called = tenant(&state, path.tenant)
        .alert_address(&credential.caller())
        .await;
    answered(called).map(Json)
}

/// `PUT …/alert-address`.
pub async fn set_alert_address(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
    Payload(request): Payload<SetAlertAddress>,
) -> Result<Json<AlertAddress>, ApiError<SetAlertAddressError>> {
    let origin = state.mail.as_ref().map(|_| &state.origin);
    let called = tenant(&state, path.tenant)
        .set_alert_address(&credential.caller(), &request.address, origin)
        .await;
    decided(called).map(Json)
}

/// `DELETE …/alert-address`.
pub async fn remove_alert_address(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
) -> Result<NoContent, ApiError<Never>> {
    let called = tenant(&state, path.tenant)
        .remove_alert_address(&credential.caller())
        .await;
    answered(called).map(|()| NoContent)
}

/// `/tenants/{tenant}/slack-channels/{workspace}/{channel}`.
#[derive(Clone, Debug, Deserialize)]
pub struct SlackChannelPath {
    /// The organization.
    pub tenant: TenantId,
    /// The channel's workspace.
    pub workspace: SlackWorkspaceId,
    /// The channel.
    pub channel: SlackChannelId,
}

/// `GET …/slack-channels`.
pub async fn slack_channels(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
) -> Result<Json<Vec<SlackChannel>>, ApiError<Never>> {
    let called = tenant(&state, path.tenant)
        .slack_channels(&credential.caller())
        .await;
    answered(called).map(Json)
}

/// `POST …/slack-installs`: where to send the admin to choose a channel at Slack, setting the
/// cookie that ties the addition to this browser (`tidegate_domain::slack::install_cookie`).
pub async fn start_slack_install(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
    Payload(posts): Payload<ChannelPosts>,
) -> Result<
    ([(HeaderName, HeaderValue); 1], Json<SlackInstallStart>),
    ApiError<StartSlackInstallError>,
> {
    let token = new_token(TokenKind::SlackInstall, &mut rand::rng());
    let session = match &credential {
        Credential::Person(person) => Some(&person.session),
        Credential::Key(_) => None,
    };
    let called = tenant(&state, path.tenant)
        .start_slack_install(
            &credential.caller(),
            session,
            &posts,
            &token,
            state.slack.as_deref(),
            &state.origin,
        )
        .await;
    let started = decided(called)?;
    let cookie = HeaderValue::from_str(&install_cookie(&state.origin, token.expose()))
        .map_err(|error| ApiError::failed(&error))?;
    Ok(([(SET_COOKIE, cookie)], Json(started)))
}

/// `PUT …/slack-channels/{workspace}/{channel}`.
pub async fn set_slack_channel_alerts(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<SlackChannelPath>,
    Payload(posts): Payload<ChannelPosts>,
) -> Result<Json<SlackChannel>, ApiError<SetChannelAlertsError>> {
    let called = tenant(&state, path.tenant)
        .set_slack_channel_alerts(&credential.caller(), &path.workspace, &path.channel, &posts)
        .await;
    decided(called).map(Json)
}

/// `GET …/github`: the GitHub installations connected to the organization.
pub async fn github_connections(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
) -> Result<Json<GitHubConnections>, ApiError<Never>> {
    let called = tenant(&state, path.tenant)
        .github_connections(&credential.caller())
        .await;
    answered(called).map(|connections| Json(GitHubConnections { connections }))
}

/// `POST …/github/installations`: connects a GitHub installation of the deployment's App, which
/// the caller's linked GitHub account must own (DESIGN.md, "Connecting an installation"). Who
/// may connect is checked before GitHub is asked anything. 201.
pub async fn connect_github(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<TenantPath>,
    Payload(request): Payload<ConnectGitHub>,
) -> Result<(StatusCode, Json<GitHubConnection>), ApiError<ConnectGitHubError>> {
    let organization = tenant(&state, path.tenant);
    let caller = credential.caller();
    let access = answered(organization.access(&caller).await)?;
    if !access.capabilities.contains(&CapabilityKind::Keys) {
        return Err(ApiError::Forbidden);
    }
    let Some(app) = state.github_app.clone() else {
        return Err(ApiError::Domain(ConnectGitHubError::GitHubAppOff(
            GitHubAppOff {},
        )));
    };
    // A key has no GitHub account to own anything with.
    let Credential::Person(signed_in) = &credential else {
        return Err(ApiError::Forbidden);
    };
    let subject = state
        .accounts
        .github_subject(&signed_in.person)
        .await
        .map_err(|error| ApiError::failed(&error))?;
    let person = subject
        .and_then(|subject| subject.parse::<GitHubId>().ok())
        .ok_or(ApiError::Domain(ConnectGitHubError::GitHubNotLinked(
            GitHubNotLinked {},
        )))?;
    let account = github_app::check_owner(&state, &app, request.installation, person)
        .await
        .map_err(ApiError::Domain)?;
    // The connection's key, whose secret no one ever holds: only its hash is kept.
    let NewKey { id, hash, .. } = new_key(&mut rand::rng());
    let called = organization
        .connect_github(&caller, &request, &account, &id, &hash)
        .await;
    decided(called).map(|connection| (StatusCode::CREATED, Json(connection)))
}

/// `PUT …/github/installations/{installation}`: replaces a connection's settings.
pub async fn set_github_settings(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<InstallationPath>,
    Payload(settings): Payload<GitHubSettings>,
) -> Result<Json<GitHubSettings>, ApiError<SetGitHubSettingsError>> {
    let called = tenant(&state, path.tenant)
        .set_github_settings(&credential.caller(), path.installation, &settings)
        .await;
    decided(called).map(Json)
}

/// `DELETE …/slack-channels/{workspace}/{channel}`.
pub async fn remove_slack_channel(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<SlackChannelPath>,
) -> Result<NoContent, ApiError<RemoveSlackChannelError>> {
    let called = tenant(&state, path.tenant)
        .remove_slack_channel(&credential.caller(), &path.workspace, &path.channel)
        .await;
    decided(called).map(|()| NoContent)
}

/// `DELETE …/github/installations/{installation}`: disconnects an installation, revoking its
/// key. 204.
pub async fn disconnect_github(
    State(state): State<AppState>,
    credential: Credential,
    Params(path): Params<InstallationPath>,
) -> Result<NoContent, ApiError<DisconnectGitHubError>> {
    let called = tenant(&state, path.tenant)
        .disconnect_github(&credential.caller(), path.installation)
        .await;
    decided(called).map(|()| NoContent)
}
