import { Context, Schema } from "effect";
import {
  HttpApi,
  HttpApiEndpoint,
  HttpApiError,
  HttpApiGroup,
  HttpApiMiddleware,
  HttpApiSchema,
  HttpApiSecurity,
  OpenApi,
} from "effect/http-api";
import { GUIDE } from "./guide.ts";
import {
  Access,
  Account,
  AddedMember,
  AlertAddress,
  AlertPreference,
  AlertSet,
  ApiKey,
  AppDefinition,
  AppId,
  BudgetId,
  BudgetName,
  BudgetState,
  BudgetStatus,
  BudgetUnit,
  ChannelPosts,
  ConfirmedAlertAddress,
  ConnectedAgent,
  ConnectGitHub,
  CreatedKey,
  Email,
  EnvironmentId,
  Features,
  GrantId,
  GitHubConnection,
  GitHubConnections,
  GitHubId,
  GitHubSettings,
  HistoryPage,
  KeyHash,
  KeyId,
  KeyRequest,
  LinkStart,
  Member,
  MemberRequest,
  MeterDefinition,
  MeterId,
  NewBudget,
  PersonId,
  PersonRole,
  EffectivePrice,
  Price,
  Quantity,
  Reservation,
  ReserveRequest,
  Settlement,
  SettleRequest,
  SignInProvider,
  SignInProviders,
  SlackChannel,
  SlackChannelId,
  SlackInstallStart,
  SlackWorkspaceId,
  SpendQuery,
  Retention,
  SpendReport,
  Split,
  TenantId,
  Timestamp,
  Window,
} from "./model.ts";

/**
 * No alert address waits for this confirmation: the link is wrong, was used already, was replaced
 * by a newer one, or is more than seven days old.
 */
export class ConfirmationNotFound extends Schema.TaggedError<ConfirmationNotFound>()(
  "ConfirmationNotFound",
  { message: Schema.String },
  { httpApiStatus: 404 },
) {}

/**
 * Liveness, the ways to sign in, what the deployment offers, and confirming an alert address from
 * the link mailed to it, which needs no sign-in: the link's token is the proof.
 */
export class SystemApi extends HttpApiGroup.make("system", { topLevel: true }).add(
  HttpApiEndpoint.get("health", "/health", { success: HttpApiSchema.NoContent }),
  HttpApiEndpoint.get("signInProviders", "/auth/providers", { success: SignInProviders }),
  HttpApiEndpoint.get("features", "/features", { success: Features }),
  HttpApiEndpoint.post("confirmAlertAddress", "/alert-address-confirmations", {
    payload: Schema.Struct({ token: Schema.String }),
    success: ConfirmedAlertAddress,
    error: ConfirmationNotFound,
  }),
) {}

/**
 * What a request's bearer token proved: an API key, by its secret's hash, or a person signed in to
 * the pages, by an unexpired session. The client never sees one; `Authentication` names it as
 * what the server's middleware provides.
 */
export type Credential =
  | { readonly _tag: "Key"; readonly hash: KeyHash }
  | { readonly _tag: "Person"; readonly person: PersonId };

/** What the request's bearer token proved, for the endpoint to check against its tenant. */
export class CurrentCredential extends Context.Service<CurrentCredential, Credential>()(
  "tidegate/CurrentCredential",
) {}

/**
 * Every tenant endpoint takes a bearer token: a tenant's API key, or a person's session token. A
 * token that proves nothing is refused with 401, and one that does not allow the call, in this
 * tenant, with 403. The account endpoints take only a session.
 */
export class Authentication extends HttpApiMiddleware.Service<
  Authentication,
  { provides: CurrentCredential }
>()("tidegate/Authentication", {
  requiredForClient: true,
  security: { bearer: HttpApiSecurity.bearer },
  error: [HttpApiError.Unauthorized, HttpApiError.Forbidden],
}) {}

/**
 * The deployment's admission policy refused the call, with its reason, and a short code of its
 * choosing, if it gave one: for example, holding every organization read-only during maintenance.
 * Nothing changed.
 */
export class NotAdmitted extends Schema.TaggedError<NotAdmitted>()(
  "NotAdmitted",
  { message: Schema.String, code: Schema.NullOr(Schema.String) },
  { httpApiStatus: 403 },
) {}

/**
 * Tidegate can't take the call now, with its reason and code, and the seconds to wait before
 * retrying, if known (as the `Retry-After` header says too): the replica has too many calls in
 * flight to serve it in time (`busy`), the call couldn't reach the database or lost its
 * connection to it (`database_unavailable`, after a second), or the deployment's admission policy
 * turned it away, with its own. Nothing changed, so it is safe to retry.
 */
export class Unavailable extends Schema.TaggedError<Unavailable>()(
  "Unavailable",
  {
    message: Schema.String,
    code: Schema.NullOr(Schema.String),
    retryAfter: Schema.NullOr(Schema.Int),
  },
  { httpApiStatus: 503 },
) {}

/**
 * Every tenant call is asked of the deployment's admission policy once its caller is found, which
 * may refuse it. Tidegate's own admits every call; the client sends nothing for it.
 */
export class Admission extends HttpApiMiddleware.Service<Admission>()("tidegate/Admission", {
  error: [NotAdmitted, Unavailable],
}) {}

/**
 * Too many of the caller's own calls were in flight on the replica to serve this one in time: its
 * own volume, where Tidegate's is a 503 `Unavailable`. A caller is its bearer token, once the
 * replica has seen it authenticate, or else its address. Nothing changed; retry after `retryAfter`
 * seconds, as `Retry-After` says too.
 */
export class TooManyRequests extends Schema.TaggedError<TooManyRequests>()(
  "TooManyRequests",
  { message: Schema.String, retryAfter: Schema.Int },
  { httpApiStatus: 429 },
) {}

/**
 * Every call that uses the database waits its turn in the replica's load gate, which turns it away
 * once it is clear it can't be served in time: `TooManyRequests` for the caller's own volume,
 * `Unavailable` for the replica's. A call that couldn't reach the database, or lost its connection
 * to it, is `Unavailable` too. The client sends nothing for it.
 */
export class Load extends HttpApiMiddleware.Service<Load>()("tidegate/Load", {
  error: [TooManyRequests, Unavailable],
}) {}

/** A budget refused the reservation; it names the budget and what it held. Nothing was charged. */
export class Denied extends Schema.TaggedError<Denied>()(
  "Denied",
  {
    /** The budget that refused, by id. */
    budget: Schema.String,
    /** The budget's name, which the message names it by. */
    budgetName: Schema.String,
    split: Split,
    window: Window,
    /** What `limit`, `spent`, and `requested` are counted in: the meter's units, or micro-dollars. */
    unit: BudgetUnit,
    limit: Schema.Number,
    spent: Schema.Number,
    requested: Schema.Number,
    /** Whether the budget refused because it is frozen, whatever its spend, rather than full. */
    frozen: Schema.Boolean,
  },
  { httpApiStatus: 429 },
) {}

export class BudgetNotFound extends Schema.TaggedError<BudgetNotFound>()(
  "BudgetNotFound",
  { id: Schema.String },
  { httpApiStatus: 404 },
) {}

export class ReservationNotFound extends Schema.TaggedError<ReservationNotFound>()(
  "ReservationNotFound",
  { id: Schema.String },
  { httpApiStatus: 404 },
) {}

export class MeterNotFound extends Schema.TaggedError<MeterNotFound>()(
  "MeterNotFound",
  { id: Schema.String },
  { httpApiStatus: 404 },
) {}

export class PriceNotFound extends Schema.TaggedError<PriceNotFound>()(
  "PriceNotFound",
  { meter: Schema.String, startsAt: Schema.Number },
  { httpApiStatus: 404 },
) {}

export class AppNotFound extends Schema.TaggedError<AppNotFound>()(
  "AppNotFound",
  { id: Schema.String },
  { httpApiStatus: 404 },
) {}

export class KeyNotFound extends Schema.TaggedError<KeyNotFound>()(
  "KeyNotFound",
  { id: Schema.String },
  { httpApiStatus: 404 },
) {}

/** The person has no connected agent with this id: it isn't theirs, or it is gone already. */
export class AgentNotFound extends Schema.TaggedError<AgentNotFound>()(
  "AgentNotFound",
  { id: Schema.String },
  { httpApiStatus: 404 },
) {}

/** A meter with this id exists with another definition. */
export class MeterConflict extends Schema.TaggedError<MeterConflict>()(
  "MeterConflict",
  { id: Schema.String },
  { httpApiStatus: 409 },
) {}

/** A reservation has charged the meter, so removing it would lose that spend. Nothing was removed. */
export class MeterHasSpend extends Schema.TaggedError<MeterHasSpend>()(
  "MeterHasSpend",
  { id: Schema.String },
  { httpApiStatus: 409 },
) {}

/** A reservation is the app's, so removing it would lose whose spend that was. Nothing was removed. */
export class AppHasSpend extends Schema.TaggedError<AppHasSpend>()(
  "AppHasSpend",
  { id: Schema.String },
  { httpApiStatus: 409 },
) {}

/** A key belongs to the app. Revoke its keys first. Nothing was removed. */
export class AppHasKeys extends Schema.TaggedError<AppHasKeys>()(
  "AppHasKeys",
  { id: Schema.String },
  { httpApiStatus: 409 },
) {}

/** The meter has a price starting at the same moment, with another cost. */
export class PriceConflict extends Schema.TaggedError<PriceConflict>()(
  "PriceConflict",
  { meter: Schema.String, startsAt: Schema.Number },
  { httpApiStatus: 409 },
) {}

/**
 * It is the meter's first price, and a budget in micro-dollars counts the meter, so the spend in
 * its time would have no price. Nothing was removed.
 */
export class PriceInUse extends Schema.TaggedError<PriceInUse>()(
  "PriceInUse",
  { meter: Schema.String, startsAt: Schema.Number, budget: Schema.String },
  { httpApiStatus: 409 },
) {}

/** A budget with this id exists with another definition. */
export class BudgetConflict extends Schema.TaggedError<BudgetConflict>()(
  "BudgetConflict",
  { id: Schema.String },
  { httpApiStatus: 409 },
) {}

/** Another budget in effect (not archived) has this name, ignoring case: `budget`, by id. */
export class BudgetNameTaken extends Schema.TaggedError<BudgetNameTaken>()(
  "BudgetNameTaken",
  { name: Schema.String, budget: Schema.String },
  { httpApiStatus: 409 },
) {}

/** A reservation with this id exists with other quantities or labels, or is another app's. */
export class ReservationConflict extends Schema.TaggedError<ReservationConflict>()(
  "ReservationConflict",
  { id: Schema.String },
  { httpApiStatus: 409 },
) {}

/** The reservation was settled before, with other quantities. */
export class AlreadySettled extends Schema.TaggedError<AlreadySettled>()(
  "AlreadySettled",
  { id: Schema.String },
  { httpApiStatus: 409 },
) {}

/** The request names a meter the tenant has not defined. */
export class UnknownMeter extends Schema.TaggedError<UnknownMeter>()(
  "UnknownMeter",
  { meter: Schema.String },
  { httpApiStatus: 422 },
) {}

/**
 * A budget in micro-dollars counts the meter, which has no price for the spend it would count:
 * none now, or none when the reservation was made. A budget being defined needs a price now on
 * each meter; spend in its window from before a meter's first price is not counted. Nothing was
 * reserved or defined.
 */
export class UnpricedMeter extends Schema.TaggedError<UnpricedMeter>()(
  "UnpricedMeter",
  { meter: Schema.String, budget: Schema.String },
  { httpApiStatus: 422 },
) {}

/** The request names an app the tenant has not defined. */
export class UnknownApp extends Schema.TaggedError<UnknownApp>()(
  "UnknownApp",
  { app: Schema.String },
  { httpApiStatus: 422 },
) {}

/** The quantities name other meters than the ones the reservation charged. */
export class MetersMismatch extends Schema.TaggedError<MetersMismatch>()(
  "MetersMismatch",
  { id: Schema.String },
  { httpApiStatus: 422 },
) {}

/** No member of the organization is this person. */
export class MemberNotFound extends Schema.TaggedError<MemberNotFound>()(
  "MemberNotFound",
  { person: Schema.String },
  { httpApiStatus: 404 },
) {}

/** The person with this email is a member already, with another role. */
export class MemberConflict extends Schema.TaggedError<MemberConflict>()(
  "MemberConflict",
  { email: Schema.String },
  { httpApiStatus: 409 },
) {}

/**
 * The deployment makes a person a member only once they accept, so adding one is refused. The
 * message is the deployment's own. Nothing changed.
 */
export class MembershipNeedsAcceptance extends Schema.TaggedError<MembershipNeedsAcceptance>()(
  "MembershipNeedsAcceptance",
  { message: Schema.String },
  { httpApiStatus: 409 },
) {}

/**
 * The budget's windows are shorter than a day, so it can't have alerts: it is a rate limit, whose
 * window resets before an alert could be read. Nothing changed.
 */
export class AlertsNeedDailyWindows extends Schema.TaggedError<AlertsNeedDailyWindows>()(
  "AlertsNeedDailyWindows",
  { budget: Schema.String },
  { httpApiStatus: 422 },
) {}

/** This Tidegate sends no mail, so it can't have an alert address. Nothing changed. */
export class MailOff extends Schema.TaggedError<MailOff>()(
  "MailOff",
  { message: Schema.String },
  { httpApiStatus: 409 },
) {}

/** This Tidegate posts nothing to Slack, so it can't add a Slack channel. Nothing changed. */
export class SlackOff extends Schema.TaggedError<SlackOff>()(
  "SlackOff",
  { message: Schema.String },
  { httpApiStatus: 409 },
) {}

/**
 * The spend report would take more than `maxBytes`, 32 MiB, the most Tidegate answers with at
 * once. One over a shorter range, in longer periods, with a filter, or grouped by fewer labels can
 * be answered.
 */
export class SpendReportTooLarge extends Schema.TaggedError<SpendReportTooLarge>()(
  "SpendReportTooLarge",
  { message: Schema.String, maxBytes: Schema.Int },
  { httpApiStatus: 422 },
) {}

/** The organization's alerts aren't posted to this Slack channel. */
export class SlackChannelNotFound extends Schema.TaggedError<SlackChannelNotFound>()(
  "SlackChannelNotFound",
  { workspace: Schema.String, channel: Schema.String },
  { httpApiStatus: 404 },
) {}

/** The request names a budget the tenant has not defined. Nothing changed. */
export class UnknownBudget extends Schema.TaggedError<UnknownBudget>()(
  "UnknownBudget",
  { budget: Schema.String },
  { httpApiStatus: 422 },
) {}

/**
 * Setting the alert address would mail a confirmation, but too many were mailed in the last day:
 * five to the mailbox (an address and its `+tag`s), from every organization together, or ten from
 * this organization. Nothing changed; the address before, if any, stands.
 */
export class TooManyConfirmations extends Schema.TaggedError<TooManyConfirmations>()(
  "TooManyConfirmations",
  { message: Schema.String },
  { httpApiStatus: 429 },
) {}

/** This Tidegate has no GitHub App, so it can't connect a GitHub installation. */
export class GitHubAppOff extends Schema.TaggedError<GitHubAppOff>()(
  "GitHubAppOff",
  { message: Schema.String },
  { httpApiStatus: 409 },
) {}

/**
 * The person connecting hasn't linked a GitHub account, which is how Tidegate learns they own the
 * installation's account. Nothing changed.
 */
export class GitHubNotLinked extends Schema.TaggedError<GitHubNotLinked>()(
  "GitHubNotLinked",
  { message: Schema.String },
  { httpApiStatus: 409 },
) {}

/**
 * The person's linked GitHub account is an active member of the GitHub organization the
 * installation is on, but not an owner of it. Someone outside that organization is answered
 * `InstallationNotFound`, which doesn't say whose installation it is. Nothing changed.
 */
export class NotGitHubOwner extends Schema.TaggedError<NotGitHubOwner>()(
  "NotGitHubOwner",
  { account: Schema.String },
  { httpApiStatus: 403 },
) {}

/**
 * The person's linked GitHub account owns no such installation of the GitHub App: it was never
 * installed, or was uninstalled, or is suspended, or is on an account they aren't in. This doesn't
 * say which. Nothing changed.
 */
export class InstallationNotFound extends Schema.TaggedError<InstallationNotFound>()(
  "InstallationNotFound",
  { installation: Schema.Number },
  { httpApiStatus: 404 },
) {}

/** The installation is already connected to an organization, this one or another. */
export class InstallationConnected extends Schema.TaggedError<InstallationConnected>()(
  "InstallationConnected",
  { installation: Schema.Number },
  { httpApiStatus: 409 },
) {}

/** The organization has no such GitHub installation connected. */
export class GitHubConnectionNotFound extends Schema.TaggedError<GitHubConnectionNotFound>()(
  "GitHubConnectionNotFound",
  { installation: Schema.Number },
  { httpApiStatus: 404 },
) {}

/** The change would leave the organization with no admin. Nothing changed. */
export class LastAdmin extends Schema.TaggedError<LastAdmin>()(
  "LastAdmin",
  { person: Schema.String },
  { httpApiStatus: 409 },
) {}

/**
 * GitHub has no person's account with this login: none at all, or an organization's, which no
 * one signs in as. Nothing changed.
 */
export class GitHubAccountNotFound extends Schema.TaggedError<GitHubAccountNotFound>()(
  "GitHubAccountNotFound",
  { login: Schema.String },
  { httpApiStatus: 422 },
) {}

/**
 * GitHub couldn't be asked whose account a login is, or who owns an installation of the GitHub
 * App. Nothing changed; trying again later may work.
 */
export class GitHubUnavailable extends Schema.TaggedError<GitHubUnavailable>()(
  "GitHubUnavailable",
  {},
  { httpApiStatus: 502 },
) {}

/** This Tidegate doesn't sign people in with the provider: it isn't configured. */
export class ProviderOff extends Schema.TaggedError<ProviderOff>()(
  "ProviderOff",
  { provider: SignInProvider },
  { httpApiStatus: 404 },
) {}

/**
 * The call needs a sign-in from the last ten minutes, and the session is older: the page sends the
 * person to sign in again, then back.
 */
export class SignInAgain extends Schema.TaggedError<SignInAgain>()(
  "SignInAgain",
  { message: Schema.String },
  { httpApiStatus: 409 },
) {}

const Param = Schema.String.check(Schema.isMaxLength(4096));

/**
 * An agent's authorization request, as it sent it to `/oauth/authorize`, which the consent page
 * hands on unchecked: the server checks it (`check_authorization` in `crates/domain/src/oauth.rs`).
 */
export const AuthorizationRequest = Schema.Struct({
  clientId: Param,
  redirectUri: Schema.optional(Param),
  responseType: Schema.optional(Param),
  codeChallenge: Schema.optional(Param),
  codeChallengeMethod: Schema.optional(Param),
  state: Schema.optional(Param),
  resource: Schema.optional(Param),
});
export type AuthorizationRequest = typeof AuthorizationRequest.Type;

/** The page sends the person to the agent's address, with a code or an error. */
const Redirect = Schema.TaggedStruct("Redirect", { to: Schema.String });
/** The request can't go back to the agent; the page says why. */
const Invalid = Schema.TaggedStruct("Invalid", { message: Schema.String });

export const AuthorizationCheck = Schema.Union([
  Schema.TaggedStruct("Valid", {
    client: Schema.Struct({ name: Schema.String }),
    redirectUri: Schema.String,
  }),
  Invalid,
  Redirect,
]);

/** The person's answer: let the agent in to one of their organizations, or not. */
export const AuthorizationDecision = Schema.Struct({
  request: AuthorizationRequest,
  decision: Schema.Union([
    Schema.TaggedStruct("Allow", { organization: TenantId }),
    Schema.TaggedStruct("Deny", {}),
  ]),
});

/**
 * The signed-in person's own: who they are and their organizations, signing out, linking another
 * provider's account, the agents they connected, and letting an agent in on the consent page. A
 * key is refused with 403.
 *
 * Disconnecting an agent deletes its grant, so its tokens stop working at once; one that isn't the
 * person's, or is gone already, is `AgentNotFound`.
 *
 * Linking answers the provider's address for the page to go to, and sets a cookie that lets only
 * this browser finish the link, at the provider's callback, which then sends the person back to
 * `/settings/account`. It needs a sign-in from the last ten minutes (`SignInAgain` otherwise).
 */
export class AccountApi extends HttpApiGroup.make("account")
  .add(
    HttpApiEndpoint.get("account", "/account", { success: Account }),
    HttpApiEndpoint.post("signOut", "/account/sign-out", { success: HttpApiSchema.NoContent }),
    HttpApiEndpoint.post("link", "/account/links/:provider", {
      params: { provider: SignInProvider },
      success: LinkStart,
      error: [ProviderOff, SignInAgain],
    }),
    HttpApiEndpoint.get("agents", "/account/agents", { success: Schema.Array(ConnectedAgent) }),
    HttpApiEndpoint.delete("disconnectAgent", "/account/agents/:id", {
      params: { id: GrantId },
      error: AgentNotFound,
    }),
    HttpApiEndpoint.post("checkAuthorization", "/account/authorizations/check", {
      payload: AuthorizationRequest,
      success: AuthorizationCheck,
    }),
    HttpApiEndpoint.post("decideAuthorization", "/account/authorizations", {
      payload: AuthorizationDecision,
      success: Schema.Union([Invalid, Redirect]),
    }),
  )
  .middleware(Authentication)
  .middleware(Load) {}

const inTenant = { tenant: TenantId };
const app = { tenant: TenantId, id: AppId };
const meter = { tenant: TenantId, id: MeterId };
const price = { tenant: TenantId, meter: MeterId, startsAt: Timestamp };
const budget = { tenant: TenantId, id: BudgetId };
const key = { tenant: TenantId, id: KeyId };
const member = { tenant: TenantId, person: PersonId };
const slackChannel = { tenant: TenantId, workspace: SlackWorkspaceId, channel: SlackChannelId };
const installation = { tenant: TenantId, installation: GitHubId };

/**
 * One tenant's ledger, under `/tenants/{tenant}`, where the tenant is an organization id.
 * Keys reserve, settle, and read; manager keys also define apps, meters, prices, and budgets.
 * The organization's members read everything but secrets, and its admins also define apps,
 * meters, prices, and budgets and their alerts, set the alert address, add and change the Slack
 * channels alerts are posted to, and manage keys and members; any member may leave, but the last
 * admin, and sets their own alerts. `access` says what the caller may do. A reservation is the
 * app's that its key belongs to, in the key's environment. The load gate and the deployment's admission policy may
 * refuse any call.
 */
export class TenantApi extends HttpApiGroup.make("tenant")
  .add(
    HttpApiEndpoint.post("reserve", "/reservations", {
      params: inTenant,
      payload: ReserveRequest,
      success: Reservation,
      error: [Denied, ReservationConflict, UnknownMeter, UnpricedMeter],
    }),
    HttpApiEndpoint.post("settle", "/settlements", {
      params: inTenant,
      payload: SettleRequest,
      success: Settlement,
      error: [ReservationNotFound, MetersMismatch, AlreadySettled],
    }),
    HttpApiEndpoint.get("apps", "/apps", {
      params: inTenant,
      success: Schema.Array(AppDefinition),
    }),
    HttpApiEndpoint.post("defineApp", "/apps", {
      params: inTenant,
      payload: AppDefinition,
      success: AppDefinition,
    }),
    HttpApiEndpoint.delete("removeApp", "/apps/:id", {
      params: app,
      error: [AppNotFound, AppHasSpend, AppHasKeys],
    }),
    HttpApiEndpoint.get("environments", "/environments", {
      params: inTenant,
      success: Schema.Array(EnvironmentId),
    }),
    HttpApiEndpoint.get("meters", "/meters", {
      params: inTenant,
      success: Schema.Array(MeterDefinition),
    }),
    HttpApiEndpoint.post("defineMeter", "/meters", {
      params: inTenant,
      payload: MeterDefinition,
      success: MeterDefinition,
      error: MeterConflict,
    }),
    HttpApiEndpoint.delete("removeMeter", "/meters/:id", {
      params: meter,
      error: [MeterNotFound, MeterHasSpend],
    }),
    HttpApiEndpoint.get("prices", "/prices", {
      params: inTenant,
      success: Schema.Array(EffectivePrice),
    }),
    HttpApiEndpoint.post("setPrice", "/prices", {
      params: inTenant,
      payload: Price,
      success: Price,
      error: [PriceConflict, UnknownMeter],
    }),
    HttpApiEndpoint.delete("removePrice", "/prices/:meter/:startsAt", {
      params: price,
      error: [PriceNotFound, PriceInUse],
    }),
    HttpApiEndpoint.get("budgets", "/budgets", {
      params: inTenant,
      success: Schema.Array(BudgetState),
    }),
    HttpApiEndpoint.get("budget", "/budgets/:id", {
      params: budget,
      success: BudgetState,
      error: BudgetNotFound,
    }),
    HttpApiEndpoint.post("defineBudget", "/budgets", {
      params: inTenant,
      // Today's definition, with a name, an id, or both, or one with a single `meter` and an id,
      // as clients sent before budgets could be in micro-dollars.
      payload: NewBudget,
      success: BudgetState,
      error: [BudgetConflict, BudgetNameTaken, UnknownMeter, UnknownApp, UnpricedMeter],
    }),
    HttpApiEndpoint.put("setBudgetLimit", "/budgets/:id/limit", {
      params: budget,
      payload: Schema.Struct({ limit: Quantity }),
      success: BudgetState,
      error: BudgetNotFound,
    }),
    // An archived budget can't be put back in effect while another in effect has its name.
    HttpApiEndpoint.put("setBudgetStatus", "/budgets/:id/status", {
      params: budget,
      payload: Schema.Struct({ status: BudgetStatus }),
      success: BudgetState,
      error: [BudgetNotFound, BudgetNameTaken],
    }),
    HttpApiEndpoint.put("renameBudget", "/budgets/:id/name", {
      params: budget,
      payload: Schema.Struct({ name: BudgetName }),
      success: BudgetState,
      error: [BudgetNotFound, BudgetNameTaken],
    }),
    // Admins set a budget's alerts; a budget shorter than a day can have none.
    HttpApiEndpoint.put("setBudgetAlerts", "/budgets/:id/alerts", {
      params: budget,
      payload: Schema.Struct({ alerts: AlertSet }),
      success: BudgetState,
      error: [BudgetNotFound, AlertsNeedDailyWindows],
    }),
    // A member's own alert setting: only a person in the organization, for themselves.
    HttpApiEndpoint.get("alertPreference", "/alert-preference", {
      params: inTenant,
      success: AlertPreference,
    }),
    HttpApiEndpoint.put("setAlertPreference", "/alert-preference", {
      params: inTenant,
      payload: Schema.Struct({ setting: Schema.NullOr(Schema.Boolean) }),
      success: AlertPreference,
    }),
    // The organization's alert address: admins set it, and someone there confirms it from the
    // link mailed to it.
    HttpApiEndpoint.get("alertAddress", "/alert-address", {
      params: inTenant,
      success: AlertAddress,
    }),
    HttpApiEndpoint.put("setAlertAddress", "/alert-address", {
      params: inTenant,
      payload: Schema.Struct({ address: Email }),
      success: AlertAddress,
      error: [MailOff, TooManyConfirmations],
    }),
    HttpApiEndpoint.delete("removeAlertAddress", "/alert-address", {
      params: inTenant,
    }),
    // The Slack channels its budget alerts and access changes are posted to: an admin adds one by
    // choosing it at Slack, from the URL a start answers (which also sets the cookie Slack's
    // callback checks), then changes what it gets, or removes it.
    HttpApiEndpoint.get("slackChannels", "/slack-channels", {
      params: inTenant,
      success: Schema.Array(SlackChannel),
    }),
    HttpApiEndpoint.post("startSlackInstall", "/slack-installs", {
      params: inTenant,
      payload: ChannelPosts,
      success: SlackInstallStart,
      error: [SlackOff, UnknownBudget, UnknownApp],
    }),
    HttpApiEndpoint.put("setSlackChannelAlerts", "/slack-channels/:workspace/:channel", {
      params: slackChannel,
      payload: ChannelPosts,
      success: SlackChannel,
      error: [SlackChannelNotFound, UnknownBudget, UnknownApp],
    }),
    HttpApiEndpoint.delete("removeSlackChannel", "/slack-channels/:workspace/:channel", {
      params: slackChannel,
      error: SlackChannelNotFound,
    }),
    // A read, though a POST: the query is a structure, with lists of boundaries and values.
    HttpApiEndpoint.post("spend", "/spend", {
      params: inTenant,
      payload: SpendQuery,
      success: SpendReport,
      error: SpendReportTooLarge,
    }),
    HttpApiEndpoint.get("retention", "/retention", {
      params: inTenant,
      success: Retention,
    }),
    HttpApiEndpoint.get("keys", "/keys", {
      params: inTenant,
      success: Schema.Array(ApiKey),
    }),
    HttpApiEndpoint.post("createKey", "/keys", {
      params: inTenant,
      payload: KeyRequest,
      success: CreatedKey.pipe(HttpApiSchema.status(201)),
      error: UnknownApp,
    }),
    HttpApiEndpoint.delete("revokeKey", "/keys/:id", {
      params: key,
      error: KeyNotFound,
    }),
    // The GitHub installations connected to the organization, which meter and enforce its
    // Actions minutes. Connecting asks GitHub whether the caller's linked GitHub account owns
    // the installation; disconnecting revokes its key.
    HttpApiEndpoint.get("githubConnections", "/github", {
      params: inTenant,
      success: GitHubConnections,
    }),
    HttpApiEndpoint.post("connectGitHub", "/github/installations", {
      params: inTenant,
      payload: ConnectGitHub,
      success: GitHubConnection.pipe(HttpApiSchema.status(201)),
      error: [
        GitHubAppOff,
        GitHubNotLinked,
        NotGitHubOwner,
        InstallationNotFound,
        InstallationConnected,
        GitHubUnavailable,
        UnknownApp,
      ],
    }),
    HttpApiEndpoint.put("setGitHubSettings", "/github/installations/:installation", {
      params: installation,
      payload: GitHubSettings,
      success: GitHubSettings,
      error: [GitHubConnectionNotFound, UnknownMeter],
    }),
    HttpApiEndpoint.delete("disconnectGitHub", "/github/installations/:installation", {
      params: installation,
      error: GitHubConnectionNotFound,
    }),
    HttpApiEndpoint.get("history", "/history", {
      params: inTenant,
      query: { before: Schema.optional(Schema.Int) },
      success: HistoryPage,
    }),
    // What the caller may do here, which the web app shows each control by.
    HttpApiEndpoint.get("access", "/access", {
      params: inTenant,
      success: Access,
    }),
    HttpApiEndpoint.get("members", "/members", {
      params: inTenant,
      success: Schema.Array(Member),
    }),
    HttpApiEndpoint.post("addMember", "/members", {
      params: inTenant,
      payload: MemberRequest,
      success: AddedMember,
      error: [
        MemberConflict,
        MembershipNeedsAcceptance,
        ProviderOff,
        GitHubAccountNotFound,
        GitHubUnavailable,
      ],
    }),
    HttpApiEndpoint.put("setMemberRole", "/members/:person/role", {
      params: member,
      payload: Schema.Struct({ role: PersonRole }),
      success: Member,
      error: [MemberNotFound, LastAdmin],
    }),
    // Removing oneself is leaving, which any member may do, but the last admin.
    HttpApiEndpoint.delete("removeMember", "/members/:person", {
      params: member,
      error: [MemberNotFound, LastAdmin],
    }),
  )
  .middleware(Authentication)
  .middleware(Load)
  .middleware(Admission)
  .prefix("/tenants/:tenant") {}

/**
 * Tidegate's HTTP API. Callers build a typed client from this definition with
 * `HttpApiClient.make`, so it must not import server code. Its OpenAPI document points to the user
 * guide as its `externalDocs`, as the server's does.
 */
export class TidegateApi extends HttpApi.make("tidegate")
  .add(SystemApi)
  .add(AccountApi)
  .add(TenantApi)
  .annotateMerge(
    OpenApi.annotations({
      title: "Tidegate",
      // Effect sets `externalDocs` on tags and operations only; the document's own goes in whole.
      override: { externalDocs: { url: GUIDE, description: "Tidegate's user guide" } },
    }),
  ) {}
