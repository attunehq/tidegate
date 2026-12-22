//! Liveness, readiness, what the deployment offers, confirming an alert address, and the OpenAPI
//! document.

use std::collections::BTreeMap;
use std::time::Duration;

use axum::extract::State;
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, delete, get, post, put};
use tidegate_domain::errors::{
    AddMemberError, BadRequest, BudgetError, ConfirmAlertAddressError, ConfirmationNotFound,
    ConnectGitHubError, CreateKeyError, DeclaredErrors, DefineBudgetError, DefineMeterError,
    DisconnectAgentError, DisconnectGitHubError, Forbidden, Internal, LinkError, Never,
    NotAdmitted, PayloadTooLarge, RemoveAppError, RemoveMemberError, RemoveMeterError,
    RemovePriceError, RemoveSlackChannelError, RenameBudgetError, RequestTimeout, ReserveError,
    RevokeKeyError, SetAlertAddressError, SetBudgetAlertsError, SetBudgetLimitError,
    SetBudgetStatusError, SetChannelAlertsError, SetGitHubSettingsError, SetMemberRoleError,
    SetPriceError, SettleError, SpendError, StartSlackInstallError, TooManyRequests, Unauthorized,
    Unavailable, UnsupportedMediaType,
};
use tidegate_domain::ids::{
    AppId, BudgetId, EnvironmentId, GrantId, KeyId, MeterId, PersonId, SlackChannelId,
    SlackWorkspaceId, TenantId,
};
use tidegate_domain::model::{
    Access, Account, AddedMember, AlertAddress, AlertAddressConfirmation, AlertPreference, ApiKey,
    AppDefinition, AuthorizationCheck, AuthorizationDecision, AuthorizationOutcome,
    AuthorizationRequest, BudgetState, ChannelPosts, ConfirmedAlertAddress, ConnectGitHub,
    ConnectedAgent, CreatedKey, EffectivePrice, Features, GitHubConnection, GitHubConnections,
    GitHubSettings, HistoryPage, KeyRequest, LinkStart, Member, MemberRequest, MeterDefinition,
    NewBudget, Price, Reservation, ReserveRequest, Retention, SetAlertAddress, SetAlertPreference,
    SetAlerts, SetLimit, SetName, SetRole, SetStatus, SettleRequest, Settlement, SignInProvider,
    SignInProviders, SlackChannel, SlackInstallStart, SpendQuery, SpendReport,
};
use tidegate_domain::num::{GitHubId, SafeInt, Timestamp};
use tidegate_domain::paths::GUIDE;
use tidegate_store::ledger;
use tidegate_store::migrations::{MigrationError, TIDEGATE};
use tokio::sync::Mutex;
use tokio::time::{Instant, timeout_at};
use utoipa::ToSchema;
use utoipa::openapi::external_docs::ExternalDocsBuilder;
use utoipa::openapi::path::{
    HttpMethod, OperationBuilder, Parameter, ParameterBuilder, ParameterIn, PathItem, PathsBuilder,
};
use utoipa::openapi::request_body::RequestBodyBuilder;
use utoipa::openapi::response::{ResponseBuilder, ResponsesBuilder};
use utoipa::openapi::schema::{ArrayBuilder, OneOfBuilder};
use utoipa::openapi::security::{Http, HttpAuthScheme, SecurityRequirement, SecurityScheme};
use utoipa::openapi::tag::TagBuilder;
use utoipa::openapi::{
    ComponentsBuilder, ContentBuilder, InfoBuilder, OpenApi, OpenApiBuilder, Ref, RefOr, Required,
    Schema,
};

use crate::AppState;
use crate::api::{account, tenant};
use crate::deployment::Routes;
use crate::http::error::ApiError;
use crate::http::extract::Payload;
use crate::load::now;
use crate::log::ErrorCause;

/// `GET /health`: the process is up. 204, without touching the database.
pub async fn health() -> StatusCode {
    StatusCode::NO_CONTENT
}

/// `GET /auth/providers`: the providers this Tidegate signs people in with, for the sign-in page
/// to offer: Google, and GitHub when it is configured.
pub async fn sign_in_providers(State(state): State<AppState>) -> axum::Json<SignInProviders> {
    let github = state.github.is_some().then_some(SignInProvider::GitHub);
    axum::Json(SignInProviders {
        providers: std::iter::once(SignInProvider::Google)
            .chain(github)
            .collect(),
    })
}

/// `GET /features`: what this Tidegate offers that a deployment may leave off, for the pages to
/// show only what works: mail, when an SMTP server is configured, and Slack, when a Slack app is.
pub async fn features(State(state): State<AppState>) -> axum::Json<Features> {
    axum::Json(Features {
        mail: state.mail.is_some(),
        slack: state.slack.is_some(),
        github_app: state.github_app.as_ref().map(|app| app.slug.clone()),
    })
}

/// `POST /alert-address-confirmations`: confirms an organization's alert address, from the token
/// the link mailed to it carries, and answers the organization's name and the address. Anyone
/// holding the link may confirm it, signed in or not: the token is the proof that its holder
/// reads the address's mail. 404 `ConfirmationNotFound` for a token that is no link's, one
/// already used, or one past its week.
pub async fn confirm_alert_address(
    State(state): State<AppState>,
    Payload(request): Payload<AlertAddressConfirmation>,
) -> Result<axum::Json<ConfirmedAlertAddress>, ApiError<ConfirmAlertAddressError>> {
    match ledger::confirm_alert_address(&state.pool, &state.clock, &request.token).await {
        Ok(Some(confirmed)) => Ok(axum::Json(confirmed)),
        Ok(None) => Err(ApiError::Domain(
            ConfirmAlertAddressError::ConfirmationNotFound(ConfirmationNotFound {}),
        )),
        Err(error) => Err(ApiError::failed(&error)),
    }
}

/// How long a readiness check's result answers `/ready` for. Every probe within it shares one
/// check, so however often `/ready` is asked it takes one connection from the calls that need
/// them; a probe asks every few seconds, so it always gets a new one.
const CHECKED_FOR: Duration = Duration::from_secs(1);

/// The replica's readiness checks: one at a time, each answering every probe that waited for it.
#[derive(Debug, Default)]
pub struct Readiness {
    /// The last check's result and when it was in. Held while a check runs, so that others wait
    /// for its result; if the probe running it goes away, the next runs its own.
    last: Mutex<Option<(Instant, Result<(), NotReady>)>>,
}

/// Why the database isn't ready for the server.
#[derive(Clone, Debug)]
struct NotReady {
    /// What `/ready` answers.
    body: String,
    /// What the request log says.
    cause: String,
}

impl Readiness {
    /// Whether the database is ready, by a check that ended within [`CHECKED_FOR`], or by one of
    /// its own, all within `DATABASE_TIMEOUT_MS`.
    async fn check(&self, state: &AppState) -> Result<(), NotReady> {
        let deadline = now() + state.database_timeout;
        let too_late = || NotReady {
            body: "no database".to_owned(),
            cause: format!(
                "readiness: Postgres did not answer within {} ms",
                state.database_timeout.as_millis()
            ),
        };
        let mut last = timeout_at(deadline, self.last.lock())
            .await
            .map_err(|_elapsed| too_late())?;
        if let Some((at, result)) = &*last
            && now().saturating_duration_since(*at) < CHECKED_FOR
        {
            return result.clone();
        }
        let result = match timeout_at(deadline, schemas_ready(state)).await {
            // A newer schema is ready too: migrations leave the schema usable by the build before
            // them, save the two docs/deploy.md names.
            Ok(Ok(None)) => Ok(()),
            Ok(Ok(Some(old))) => Err(NotReady {
                body: old.clone(),
                cause: old,
            }),
            Ok(Err(error)) => Err(NotReady {
                body: "no database".to_owned(),
                cause: format!(
                    "readiness: Postgres did not answer: {}",
                    ErrorCause::of(&error).0
                ),
            }),
            Err(_elapsed) => Err(too_late()),
        };
        *last = Some((now(), result.clone()));
        result
    }
}

/// `GET /ready`: the database answers within `DATABASE_TIMEOUT_MS`, each of its schemas (Tidegate's,
/// then the deployment's) is new enough, and the server isn't draining. 200 or 503, in plain
/// text saying which. A 503 for the database carries its cause to the request log; one for
/// draining is the server working as it should.
pub async fn ready(State(state): State<AppState>) -> Response {
    let stopping = || text(StatusCode::SERVICE_UNAVAILABLE, "stopping".to_owned());
    if state.draining.is_draining() {
        return stopping();
    }
    let checked = state.readiness.check(&state).await;
    // Draining may have started while the check ran.
    if state.draining.is_draining() {
        return stopping();
    }
    match checked {
        Ok(()) => text(StatusCode::OK, "ready".to_owned()),
        Err(NotReady { body, cause }) => {
            let mut response = text(StatusCode::SERVICE_UNAVAILABLE, body);
            response.extensions_mut().insert(ErrorCause(cause));
            response
        }
    }
}

/// `None` when every schema `/ready` checks is at least the version this server needs, else
/// why the first that isn't refuses, all on one connection.
async fn schemas_ready(state: &AppState) -> Result<Option<String>, MigrationError> {
    let mut conn = TIDEGATE.acquire(&state.pool).await?;
    for migrations in state.migrations.iter() {
        let version = migrations.version_on(&mut conn).await?;
        if version < migrations.required {
            return Ok(Some(format!(
                "the database's {} is version {version}; this server needs {}",
                migrations.label(),
                migrations.required
            )));
        }
    }
    Ok(None)
}

/// A plain-text response.
fn text(status: StatusCode, body: String) -> Response {
    (
        status,
        [(
            CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        )],
        body,
    )
        .into_response()
}

/// The committed OpenAPI document, which a test keeps equal to [`openapi_document`].
pub const OPENAPI_JSON: &str = include_str!("../assets/openapi.json");

/// `GET /openapi.json`: the OpenAPI document, as committed in `assets/openapi.json`.
pub async fn openapi() -> Response {
    (
        [(CONTENT_TYPE, HeaderValue::from_static("application/json"))],
        OPENAPI_JSON,
    )
        .into_response()
}

/// The routes of every operation the OpenAPI document describes, each to its handler.
pub(crate) fn documented_routes() -> Routes {
    ENDPOINTS.iter().fold(Routes::new(), |routes, endpoint| {
        routes.route(endpoint.path, (endpoint.route)())
    })
}

/// What the OpenAPI document's `externalDocs` calls the guide; `src/api.ts` says the same.
const GUIDE_TITLE: &str = "Tidegate's user guide";

/// The OpenAPI document, generated from the API's Rust types. A test fails when
/// `assets/openapi.json` differs from it.
///
/// It covers the REST API the web app's client calls: liveness,
/// the signed-in person's account, and the tenant endpoints. Readiness, the web app, sign-in, OAuth, and MCP are other protocols, documented where they are defined. Its
/// `externalDocs` is the user guide, which explains the model the API is built on.
pub fn openapi_document() -> OpenApi {
    let mut document = Document::default();
    for endpoint in ENDPOINTS {
        document.add(endpoint);
    }
    document.finish()
}

/// A schema the document refers to: a reference to a component it registers.
type SchemaOf = fn(&mut Document) -> RefOr<Schema>;

/// A declared domain error: its status, tag, and envelope schema.
type DeclaredError = (StatusCode, &'static str, RefOr<Schema>);

/// How an operation succeeds.
enum Success {
    /// 200, with this JSON body.
    Ok(SchemaOf),
    /// 201, with this JSON body.
    Created(SchemaOf),
    /// 204, with no body.
    NoContent,
}

/// Who may call an operation.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    /// Anyone (`system`).
    System,
    /// A signed-in person (`account`); an API key is 403.
    Account,
    /// A tenant's key or member (`tenant`), under `/tenants/{tenant}`.
    Tenant,
}

impl Group {
    fn name(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Account => "account",
            Self::Tenant => "tenant",
        }
    }
}

/// One operation, as the document lists it.
struct Endpoint {
    method: HttpMethod,
    path: &'static str,
    /// Its handler, routed for `method` (the router is built from this list, so every route it
    /// serves here is documented).
    route: fn() -> MethodRouter<AppState>,
    group: Group,
    /// Its name within its group, as `TidegateApi` in `src/api.ts` names the endpoint: the
    /// operation id is `<group>.<name>`, such as `tenant.reserve`.
    name: &'static str,
    /// What it does, in a few words.
    summary: &'static str,
    /// Its path parameters after `{tenant}`, in order.
    path_parameters: &'static [(&'static str, SchemaOf)],
    /// Its optional query parameters.
    query_parameters: &'static [(&'static str, &'static str, SchemaOf)],
    /// Its JSON body, if it takes one.
    body: Option<SchemaOf>,
    /// Its success.
    success: Success,
    /// Its declared domain errors: its error enum's [`DeclaredErrors::declared`].
    errors: fn() -> Vec<DeclaredError>,
}

/// Every operation of the REST API. Each names the request and response types
/// its handler takes and answers, and its handler's error enum.
const ENDPOINTS: &[Endpoint] = &[
    Endpoint {
        method: HttpMethod::Get,
        path: "/health",
        route: || get(health),
        group: Group::System,
        name: "health",
        summary: "Whether the process is up",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::NoContent,
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/auth/providers",
        route: || get(sign_in_providers),
        group: Group::System,
        name: "signInProviders",
        summary: "The providers this Tidegate signs people in with",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::schema::<SignInProviders>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/features",
        route: || get(features),
        group: Group::System,
        name: "features",
        summary: "What this Tidegate offers that a deployment may leave off",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::schema::<Features>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Post,
        path: "/alert-address-confirmations",
        route: || post(confirm_alert_address),
        group: Group::System,
        name: "confirmAlertAddress",
        summary: "Confirm an organization's alert address, from the link mailed to it",
        path_parameters: &[],
        query_parameters: &[],
        body: Some(Document::schema::<AlertAddressConfirmation>),
        success: Success::Ok(Document::schema::<ConfirmedAlertAddress>),
        errors: ConfirmAlertAddressError::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/account",
        route: || get(account::account),
        group: Group::Account,
        name: "account",
        summary: "The signed-in person and the organizations they are in",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::schema::<Account>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Post,
        path: "/account/sign-out",
        route: || post(account::sign_out),
        group: Group::Account,
        name: "signOut",
        summary: "End the session the request carries",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::NoContent,
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Post,
        path: "/account/links/{provider}",
        route: || post(account::link),
        group: Group::Account,
        name: "link",
        summary: "Start linking a provider's account to the signed-in person, as where to send them",
        path_parameters: &[("provider", Document::schema::<SignInProvider>)],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::schema::<LinkStart>),
        errors: LinkError::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/account/agents",
        route: || get(account::agents),
        group: Group::Account,
        name: "agents",
        summary: "The agents the signed-in person connected, in every organization",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::list::<ConnectedAgent>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Delete,
        path: "/account/agents/{id}",
        route: || delete(account::disconnect_agent),
        group: Group::Account,
        name: "disconnectAgent",
        summary: "Disconnect one of the signed-in person's agents, whose tokens stop working at once",
        path_parameters: &[("id", Document::schema::<GrantId>)],
        query_parameters: &[],
        body: None,
        success: Success::NoContent,
        errors: DisconnectAgentError::declared,
    },
    Endpoint {
        method: HttpMethod::Post,
        path: "/account/authorizations/check",
        route: || post(account::check_authorization),
        group: Group::Account,
        name: "checkAuthorization",
        summary: "Whether an agent's authorization request is valid, and for which agent",
        path_parameters: &[],
        query_parameters: &[],
        body: Some(Document::schema::<AuthorizationRequest>),
        success: Success::Ok(Document::schema::<AuthorizationCheck>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Post,
        path: "/account/authorizations",
        route: || post(account::decide_authorization),
        group: Group::Account,
        name: "decideAuthorization",
        summary: "The person's decision on an agent's authorization request, as where to send the agent",
        path_parameters: &[],
        query_parameters: &[],
        body: Some(Document::schema::<AuthorizationDecision>),
        success: Success::Ok(Document::schema::<AuthorizationOutcome>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Post,
        path: "/tenants/{tenant}/reservations",
        route: || post(tenant::reserve),
        group: Group::Tenant,
        name: "reserve",
        summary: "Reserve a call's cost against the budgets it falls under",
        path_parameters: &[],
        query_parameters: &[],
        body: Some(Document::schema::<ReserveRequest>),
        success: Success::Ok(Document::schema::<Reservation>),
        errors: ReserveError::declared,
    },
    Endpoint {
        method: HttpMethod::Post,
        path: "/tenants/{tenant}/settlements",
        route: || post(tenant::settle),
        group: Group::Tenant,
        name: "settle",
        summary: "Settle a reservation with what the call used",
        path_parameters: &[],
        query_parameters: &[],
        body: Some(Document::schema::<SettleRequest>),
        success: Success::Ok(Document::schema::<Settlement>),
        errors: SettleError::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/tenants/{tenant}/apps",
        route: || get(tenant::apps),
        group: Group::Tenant,
        name: "apps",
        summary: "The organization's apps",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::list::<AppDefinition>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Post,
        path: "/tenants/{tenant}/apps",
        route: || post(tenant::define_app),
        group: Group::Tenant,
        name: "defineApp",
        summary: "Define an app",
        path_parameters: &[],
        query_parameters: &[],
        body: Some(Document::schema::<AppDefinition>),
        success: Success::Ok(Document::schema::<AppDefinition>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Delete,
        path: "/tenants/{tenant}/apps/{id}",
        route: || delete(tenant::remove_app),
        group: Group::Tenant,
        name: "removeApp",
        summary: "Remove an app",
        path_parameters: &[("id", Document::schema::<AppId>)],
        query_parameters: &[],
        body: None,
        success: Success::NoContent,
        errors: RemoveAppError::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/tenants/{tenant}/environments",
        route: || get(tenant::environments),
        group: Group::Tenant,
        name: "environments",
        summary: "The environments the organization's keys and spend name",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::list::<EnvironmentId>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/tenants/{tenant}/retention",
        route: || get(tenant::retention),
        group: Group::Tenant,
        name: "retention",
        summary: "Where the organization's kept spend starts",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::schema::<Retention>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/tenants/{tenant}/meters",
        route: || get(tenant::meters),
        group: Group::Tenant,
        name: "meters",
        summary: "The organization's meters",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::list::<MeterDefinition>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Post,
        path: "/tenants/{tenant}/meters",
        route: || post(tenant::define_meter),
        group: Group::Tenant,
        name: "defineMeter",
        summary: "Define a meter",
        path_parameters: &[],
        query_parameters: &[],
        body: Some(Document::schema::<MeterDefinition>),
        success: Success::Ok(Document::schema::<MeterDefinition>),
        errors: DefineMeterError::declared,
    },
    Endpoint {
        method: HttpMethod::Delete,
        path: "/tenants/{tenant}/meters/{id}",
        route: || delete(tenant::remove_meter),
        group: Group::Tenant,
        name: "removeMeter",
        summary: "Remove a meter, with its prices and budgets",
        path_parameters: &[("id", Document::schema::<MeterId>)],
        query_parameters: &[],
        body: None,
        success: Success::NoContent,
        errors: RemoveMeterError::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/tenants/{tenant}/prices",
        route: || get(tenant::prices),
        group: Group::Tenant,
        name: "prices",
        summary: "Every meter's prices in effect, its own and list prices",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::list::<EffectivePrice>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Post,
        path: "/tenants/{tenant}/prices",
        route: || post(tenant::set_price),
        group: Group::Tenant,
        name: "setPrice",
        summary: "Set a meter's price from a moment on",
        path_parameters: &[],
        query_parameters: &[],
        body: Some(Document::schema::<Price>),
        success: Success::Ok(Document::schema::<Price>),
        errors: SetPriceError::declared,
    },
    Endpoint {
        method: HttpMethod::Delete,
        path: "/tenants/{tenant}/prices/{meter}/{startsAt}",
        route: || delete(tenant::remove_price),
        group: Group::Tenant,
        name: "removePrice",
        summary: "Remove a price",
        path_parameters: &[
            ("meter", Document::schema::<MeterId>),
            ("startsAt", Document::schema::<Timestamp>),
        ],
        query_parameters: &[],
        body: None,
        success: Success::NoContent,
        errors: RemovePriceError::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/tenants/{tenant}/budgets",
        route: || get(tenant::budgets),
        group: Group::Tenant,
        name: "budgets",
        summary: "The organization's budgets, with what each has spent",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::list::<BudgetState>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Post,
        path: "/tenants/{tenant}/budgets",
        route: || post(tenant::define_budget),
        group: Group::Tenant,
        name: "defineBudget",
        summary: "Define a budget",
        path_parameters: &[],
        query_parameters: &[],
        body: Some(Document::schema::<NewBudget>),
        success: Success::Ok(Document::schema::<BudgetState>),
        errors: DefineBudgetError::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/tenants/{tenant}/budgets/{id}",
        route: || get(tenant::budget),
        group: Group::Tenant,
        name: "budget",
        summary: "A budget, with what it has spent",
        path_parameters: &[("id", Document::schema::<BudgetId>)],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::schema::<BudgetState>),
        errors: BudgetError::declared,
    },
    Endpoint {
        method: HttpMethod::Put,
        path: "/tenants/{tenant}/budgets/{id}/limit",
        route: || put(tenant::set_budget_limit),
        group: Group::Tenant,
        name: "setBudgetLimit",
        summary: "Change a budget's limit",
        path_parameters: &[("id", Document::schema::<BudgetId>)],
        query_parameters: &[],
        body: Some(Document::schema::<SetLimit>),
        success: Success::Ok(Document::schema::<BudgetState>),
        errors: SetBudgetLimitError::declared,
    },
    Endpoint {
        method: HttpMethod::Put,
        path: "/tenants/{tenant}/budgets/{id}/status",
        route: || put(tenant::set_budget_status),
        group: Group::Tenant,
        name: "setBudgetStatus",
        summary: "Freeze, archive, or reactivate a budget",
        path_parameters: &[("id", Document::schema::<BudgetId>)],
        query_parameters: &[],
        body: Some(Document::schema::<SetStatus>),
        success: Success::Ok(Document::schema::<BudgetState>),
        errors: SetBudgetStatusError::declared,
    },
    Endpoint {
        method: HttpMethod::Put,
        path: "/tenants/{tenant}/budgets/{id}/name",
        route: || put(tenant::rename_budget),
        group: Group::Tenant,
        name: "renameBudget",
        summary: "Rename a budget",
        path_parameters: &[("id", Document::schema::<BudgetId>)],
        query_parameters: &[],
        body: Some(Document::schema::<SetName>),
        success: Success::Ok(Document::schema::<BudgetState>),
        errors: RenameBudgetError::declared,
    },
    Endpoint {
        method: HttpMethod::Put,
        path: "/tenants/{tenant}/budgets/{id}/alerts",
        route: || put(tenant::set_budget_alerts),
        group: Group::Tenant,
        name: "setBudgetAlerts",
        summary: "Replace a budget's alerts",
        path_parameters: &[("id", Document::schema::<BudgetId>)],
        query_parameters: &[],
        body: Some(Document::schema::<SetAlerts>),
        success: Success::Ok(Document::schema::<BudgetState>),
        errors: SetBudgetAlertsError::declared,
    },
    Endpoint {
        method: HttpMethod::Post,
        path: "/tenants/{tenant}/spend",
        route: || post(tenant::spend),
        group: Group::Tenant,
        name: "spend",
        summary: "A report of the organization's spend, by period and group",
        path_parameters: &[],
        query_parameters: &[],
        body: Some(Document::schema::<SpendQuery>),
        success: Success::Ok(Document::schema::<SpendReport>),
        errors: SpendError::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/tenants/{tenant}/keys",
        route: || get(tenant::keys),
        group: Group::Tenant,
        name: "keys",
        summary: "The organization's API keys",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::list::<ApiKey>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Post,
        path: "/tenants/{tenant}/keys",
        route: || post(tenant::create_key),
        group: Group::Tenant,
        name: "createKey",
        summary: "Create an API key, whose secret is shown only in this answer",
        path_parameters: &[],
        query_parameters: &[],
        body: Some(Document::schema::<KeyRequest>),
        success: Success::Created(Document::schema::<CreatedKey>),
        errors: CreateKeyError::declared,
    },
    Endpoint {
        method: HttpMethod::Delete,
        path: "/tenants/{tenant}/keys/{id}",
        route: || delete(tenant::revoke_key),
        group: Group::Tenant,
        name: "revokeKey",
        summary: "Revoke an API key",
        path_parameters: &[("id", Document::schema::<KeyId>)],
        query_parameters: &[],
        body: None,
        success: Success::NoContent,
        errors: RevokeKeyError::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/tenants/{tenant}/history",
        route: || get(tenant::history),
        group: Group::Tenant,
        name: "history",
        summary: "The organization's changes, newest first, a page at a time",
        path_parameters: &[],
        query_parameters: &[(
            "before",
            "Entries before this sequence number; the newest when absent",
            Document::schema::<SafeInt>,
        )],
        body: None,
        success: Success::Ok(Document::schema::<HistoryPage>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/tenants/{tenant}/access",
        route: || get(tenant::access),
        group: Group::Tenant,
        name: "access",
        summary: "What the caller may do in the organization",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::schema::<Access>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/tenants/{tenant}/members",
        route: || get(tenant::members),
        group: Group::Tenant,
        name: "members",
        summary: "The organization's members",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::list::<Member>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Post,
        path: "/tenants/{tenant}/members",
        route: || post(tenant::add_member),
        group: Group::Tenant,
        name: "addMember",
        summary: "Add a member, by email",
        path_parameters: &[],
        query_parameters: &[],
        body: Some(Document::schema::<MemberRequest>),
        success: Success::Ok(Document::schema::<AddedMember>),
        errors: AddMemberError::declared,
    },
    Endpoint {
        method: HttpMethod::Put,
        path: "/tenants/{tenant}/members/{person}/role",
        route: || put(tenant::set_member_role),
        group: Group::Tenant,
        name: "setMemberRole",
        summary: "Change a member's role",
        path_parameters: &[("person", Document::schema::<PersonId>)],
        query_parameters: &[],
        body: Some(Document::schema::<SetRole>),
        success: Success::Ok(Document::schema::<Member>),
        errors: SetMemberRoleError::declared,
    },
    Endpoint {
        method: HttpMethod::Delete,
        path: "/tenants/{tenant}/members/{person}",
        route: || delete(tenant::remove_member),
        group: Group::Tenant,
        name: "removeMember",
        summary: "Remove a member",
        path_parameters: &[("person", Document::schema::<PersonId>)],
        query_parameters: &[],
        body: None,
        success: Success::NoContent,
        errors: RemoveMemberError::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/tenants/{tenant}/alert-preference",
        route: || get(tenant::alert_preference),
        group: Group::Tenant,
        name: "alertPreference",
        summary: "Whether budget alerts are mailed to you",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::schema::<AlertPreference>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Put,
        path: "/tenants/{tenant}/alert-preference",
        route: || put(tenant::set_alert_preference),
        group: Group::Tenant,
        name: "setAlertPreference",
        summary: "Set whether budget alerts are mailed to you",
        path_parameters: &[],
        query_parameters: &[],
        body: Some(Document::schema::<SetAlertPreference>),
        success: Success::Ok(Document::schema::<AlertPreference>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/tenants/{tenant}/alert-address",
        route: || get(tenant::alert_address),
        group: Group::Tenant,
        name: "alertAddress",
        summary: "The organization's alert address",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::schema::<AlertAddress>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Put,
        path: "/tenants/{tenant}/alert-address",
        route: || put(tenant::set_alert_address),
        group: Group::Tenant,
        name: "setAlertAddress",
        summary: "Set the organization's alert address, and mail it a link to confirm it",
        path_parameters: &[],
        query_parameters: &[],
        body: Some(Document::schema::<SetAlertAddress>),
        success: Success::Ok(Document::schema::<AlertAddress>),
        errors: SetAlertAddressError::declared,
    },
    Endpoint {
        method: HttpMethod::Delete,
        path: "/tenants/{tenant}/alert-address",
        route: || delete(tenant::remove_alert_address),
        group: Group::Tenant,
        name: "removeAlertAddress",
        summary: "Remove the organization's alert address",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::NoContent,
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/tenants/{tenant}/slack-channels",
        route: || get(tenant::slack_channels),
        group: Group::Tenant,
        name: "slackChannels",
        summary: "The Slack channels the organization's budget alerts and access changes are posted to",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::list::<SlackChannel>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Get,
        path: "/tenants/{tenant}/github",
        route: || get(tenant::github_connections),
        group: Group::Tenant,
        name: "githubConnections",
        summary: "The GitHub installations connected to the organization, and what came of their jobs",
        path_parameters: &[],
        query_parameters: &[],
        body: None,
        success: Success::Ok(Document::schema::<GitHubConnections>),
        errors: Never::declared,
    },
    Endpoint {
        method: HttpMethod::Post,
        path: "/tenants/{tenant}/slack-installs",
        route: || post(tenant::start_slack_install),
        group: Group::Tenant,
        name: "startSlackInstall",
        summary: "Start adding a Slack channel: where to send the admin to choose it at Slack",
        path_parameters: &[],
        query_parameters: &[],
        body: Some(Document::schema::<ChannelPosts>),
        success: Success::Ok(Document::schema::<SlackInstallStart>),
        errors: StartSlackInstallError::declared,
    },
    Endpoint {
        method: HttpMethod::Put,
        path: "/tenants/{tenant}/slack-channels/{workspace}/{channel}",
        route: || put(tenant::set_slack_channel_alerts),
        group: Group::Tenant,
        name: "setSlackChannelAlerts",
        summary: "Change what a Slack channel gets: which budgets' alerts, and whether access changes",
        path_parameters: &[
            ("workspace", Document::schema::<SlackWorkspaceId>),
            ("channel", Document::schema::<SlackChannelId>),
        ],
        query_parameters: &[],
        body: Some(Document::schema::<ChannelPosts>),
        success: Success::Ok(Document::schema::<SlackChannel>),
        errors: SetChannelAlertsError::declared,
    },
    Endpoint {
        method: HttpMethod::Delete,
        path: "/tenants/{tenant}/slack-channels/{workspace}/{channel}",
        route: || delete(tenant::remove_slack_channel),
        group: Group::Tenant,
        name: "removeSlackChannel",
        summary: "Stop posting the organization's budget alerts to a Slack channel",
        path_parameters: &[
            ("workspace", Document::schema::<SlackWorkspaceId>),
            ("channel", Document::schema::<SlackChannelId>),
        ],
        query_parameters: &[],
        body: None,
        success: Success::NoContent,
        errors: RemoveSlackChannelError::declared,
    },
    Endpoint {
        method: HttpMethod::Post,
        path: "/tenants/{tenant}/github/installations",
        route: || post(tenant::connect_github),
        group: Group::Tenant,
        name: "connectGitHub",
        summary: "Connect a GitHub installation of the App, which the caller's linked GitHub account owns",
        path_parameters: &[],
        query_parameters: &[],
        body: Some(Document::schema::<ConnectGitHub>),
        success: Success::Created(Document::schema::<GitHubConnection>),
        errors: ConnectGitHubError::declared,
    },
    Endpoint {
        method: HttpMethod::Put,
        path: "/tenants/{tenant}/github/installations/{installation}",
        route: || put(tenant::set_github_settings),
        group: Group::Tenant,
        name: "setGitHubSettings",
        summary: "Replace a GitHub connection's settings",
        path_parameters: &[("installation", Document::schema::<GitHubId>)],
        query_parameters: &[],
        body: Some(Document::schema::<GitHubSettings>),
        success: Success::Ok(Document::schema::<GitHubSettings>),
        errors: SetGitHubSettingsError::declared,
    },
    Endpoint {
        method: HttpMethod::Delete,
        path: "/tenants/{tenant}/github/installations/{installation}",
        route: || delete(tenant::disconnect_github),
        group: Group::Tenant,
        name: "disconnectGitHub",
        summary: "Disconnect a GitHub installation, revoking its key",
        path_parameters: &[("installation", Document::schema::<GitHubId>)],
        query_parameters: &[],
        body: None,
        success: Success::NoContent,
        errors: DisconnectGitHubError::declared,
    },
];

/// The document being built: its paths and the component schemas they refer to.
#[derive(Default)]
struct Document {
    paths: PathsBuilder,
    schemas: BTreeMap<String, RefOr<Schema>>,
}

impl Document {
    /// A reference to `T`'s schema, registering it and every schema it refers to.
    fn schema<T: ToSchema>(&mut self) -> RefOr<Schema> {
        let name = T::name().into_owned();
        let mut referred = Vec::new();
        T::schemas(&mut referred);
        for (referred_name, schema) in referred {
            self.schemas.entry(referred_name).or_insert(schema);
        }
        self.schemas.entry(name.clone()).or_insert_with(T::schema);
        Ref::from_schema_name(name).into()
    }

    /// An array of `T`.
    fn list<T: ToSchema>(&mut self) -> RefOr<Schema> {
        ArrayBuilder::new().items(self.schema::<T>()).into()
    }

    /// A reference to an error envelope, registered under its tag.
    fn error(&mut self, tag: &str, schema: RefOr<Schema>) -> RefOr<Schema> {
        self.schemas.entry(tag.to_owned()).or_insert(schema);
        Ref::from_schema_name(tag).into()
    }

    /// Adds an operation.
    fn add(&mut self, endpoint: &Endpoint) {
        let mut parameters = Vec::new();
        if endpoint.group == Group::Tenant {
            parameters.push(self.path_parameter("tenant", Document::schema::<TenantId>));
        }
        for &(name, schema) in endpoint.path_parameters {
            parameters.push(self.path_parameter(name, schema));
        }
        for &(name, description, schema) in endpoint.query_parameters {
            parameters.push(
                ParameterBuilder::new()
                    .name(name)
                    .parameter_in(ParameterIn::Query)
                    .required(Required::False)
                    .description(Some(description))
                    .schema(Some(schema(self)))
                    .build(),
            );
        }

        let mut responses = ResponsesBuilder::new();
        responses = match endpoint.success {
            Success::Ok(schema) => responses.response("200", json_response("OK", schema(self))),
            Success::Created(schema) => {
                responses.response("201", json_response("Created", schema(self)))
            }
            Success::NoContent => {
                responses.response("204", ResponseBuilder::new().description("No Content"))
            }
        };

        // The transport errors this operation can answer with, then its own, by status.
        let mut errors: BTreeMap<u16, Vec<(&'static str, RefOr<Schema>)>> = BTreeMap::new();
        let mut transport = Vec::new();
        if !parameters.is_empty() || endpoint.body.is_some() {
            transport.push((
                BadRequest::STATUS,
                BadRequest::TAG,
                self.schema::<BadRequest>(),
            ));
        }
        if endpoint.group != Group::System {
            transport.push((
                Unauthorized::STATUS,
                Unauthorized::TAG,
                self.schema::<Unauthorized>(),
            ));
            transport.push((
                Forbidden::STATUS,
                Forbidden::TAG,
                self.schema::<Forbidden>(),
            ));
        }
        // Every call to a tenant asks the deployment's admission policy, which may refuse it.
        if endpoint.group == Group::Tenant {
            transport.push((
                NotAdmitted::STATUS,
                NotAdmitted::TAG,
                self.schema::<NotAdmitted>(),
            ));
        }
        // Every call that uses the database waits in the load gate, which may refuse it, and
        // may lose its connection to the database; so may a tenant's admission policy.
        if endpoint.group != Group::System {
            transport.push((
                TooManyRequests::STATUS,
                TooManyRequests::TAG,
                self.schema::<TooManyRequests>(),
            ));
            transport.push((
                Unavailable::STATUS,
                Unavailable::TAG,
                self.schema::<Unavailable>(),
            ));
        }
        if endpoint.body.is_some() {
            transport.push((
                RequestTimeout::STATUS,
                RequestTimeout::TAG,
                self.schema::<RequestTimeout>(),
            ));
            transport.push((
                PayloadTooLarge::STATUS,
                PayloadTooLarge::TAG,
                self.schema::<PayloadTooLarge>(),
            ));
            transport.push((
                UnsupportedMediaType::STATUS,
                UnsupportedMediaType::TAG,
                self.schema::<UnsupportedMediaType>(),
            ));
        }
        transport.push((Internal::STATUS, Internal::TAG, self.schema::<Internal>()));
        for (status, tag, schema) in transport {
            errors
                .entry(status.as_u16())
                .or_default()
                .push((tag, schema));
        }
        for (status, tag, schema) in (endpoint.errors)() {
            let schema = self.error(tag, schema);
            errors
                .entry(status.as_u16())
                .or_default()
                .push((tag, schema));
        }
        for (status, tags) in errors {
            let description = tags
                .iter()
                .map(|(tag, _)| *tag)
                .collect::<Vec<_>>()
                .join(" or ");
            let schema: RefOr<Schema> = match <[_; 1]>::try_from(tags) {
                Ok([(_, schema)]) => schema,
                Err(tags) => tags
                    .into_iter()
                    .fold(OneOfBuilder::new(), |one_of, (_, schema)| {
                        one_of.item(schema)
                    })
                    .into(),
            };
            responses = responses.response(status.to_string(), json_response(&description, schema));
        }

        let group = endpoint.group.name();
        let mut operation = OperationBuilder::new()
            .operation_id(Some(format!("{group}.{}", endpoint.name)))
            .summary(Some(endpoint.summary))
            .tag(group)
            .parameters(Some(parameters))
            .responses(responses.build());
        if let Some(body) = endpoint.body {
            operation = operation.request_body(Some(
                RequestBodyBuilder::new()
                    .required(Some(Required::True))
                    .content(
                        "application/json",
                        ContentBuilder::new().schema(Some(body(self))).build(),
                    )
                    .build(),
            ));
        }
        if endpoint.group != Group::System {
            operation =
                operation.security(SecurityRequirement::new("bearer", Vec::<String>::new()));
        }
        let paths = std::mem::take(&mut self.paths);
        self.paths = paths.path(
            endpoint.path,
            PathItem::new(endpoint.method.clone(), operation),
        );
    }

    /// A required path parameter.
    fn path_parameter(&mut self, name: &str, schema: SchemaOf) -> Parameter {
        ParameterBuilder::new()
            .name(name)
            .parameter_in(ParameterIn::Path)
            .required(Required::True)
            .schema(Some(schema(self)))
            .build()
    }

    /// The finished document.
    fn finish(self) -> OpenApi {
        let mut components = ComponentsBuilder::new().security_scheme(
            "bearer",
            SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)),
        );
        for (name, schema) in self.schemas {
            components = components.schema(name, schema);
        }
        OpenApiBuilder::new()
            .info(
                InfoBuilder::new()
                    .title("Tidegate")
                    .version(env!("CARGO_PKG_VERSION")),
            )
            .external_docs(Some(
                ExternalDocsBuilder::new()
                    .url(GUIDE)
                    .description(Some(GUIDE_TITLE))
                    .build(),
            ))
            .paths(self.paths.build())
            .components(Some(components.build()))
            .tags(Some(
                [Group::System, Group::Account, Group::Tenant]
                    .map(|group| TagBuilder::new().name(group.name()).build()),
            ))
            .build()
    }
}

/// A response with a JSON body.
fn json_response(description: &str, schema: RefOr<Schema>) -> ResponseBuilder {
    ResponseBuilder::new().description(description).content(
        "application/json",
        ContentBuilder::new().schema(Some(schema)).build(),
    )
}
