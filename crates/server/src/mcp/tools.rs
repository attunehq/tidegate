//! The tools: what each is called, says, and hints, its input and output schemas (generated from
//! the Rust types that decode its arguments and encode its result), and what calling it does.
//!
//! Every role sees every tool. A tenant tool runs one call on the agent's tenant as the person
//! who signed it in, so the same access rules and history attribution apply as in the API; a
//! call the person's role forbids is a tool error saying so. `get_api_endpoint` needs no tenant.
//!
//! A call answers in one of three ways:
//! - success: the result, both as `structuredContent` and as its JSON text;
//! - a tool error (`isError: true`) the agent can act on: arguments that break the tool's
//!   schema, a refusal, or one of the operation's declared errors, each as the same envelope the
//!   API answers with, `{"_tag", "message", ...fields}`;
//! - a failure of the server (a JSON-RPC internal error, 500), which tells the agent nothing.

use std::borrow::Cow;
use std::sync::LazyLock;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;
use snafu::Report;
use tidegate_domain::access::{Caller, Refusal, Refused};
use tidegate_domain::credentials::{NewKey, new_key};
use tidegate_domain::errors::{BadRequest, ErrorEnvelope, NotAdmitted, Unavailable};
use tidegate_domain::ids::{
    AppId, BudgetId, BudgetName, EnvironmentId, KeyId, LabelKey, MeterId, TenantId,
};
use tidegate_domain::maps::MAX_LABELS;
use tidegate_domain::model::{
    AlertSet, ApiKey, AppDefinition, Boundaries, BudgetState, BudgetStatus, CreatedKey,
    EffectivePrice, GroupBy, HistoryPage, KeyRequest, MAX_PERIODS, Member, MeterDefinition,
    NewBudget, NewBudgetFields, Price, SpendFilter, SpendQuery, SpendRow, Window,
};
use tidegate_domain::num::{Quantity, SafeInt, Timestamp};
use tidegate_domain::rules::budget::MAX_SPLITS;
use tidegate_domain::rules::calendar::{Granularity, boundaries};
use tidegate_domain::rules::spend::MCP_REPORT_BYTES;
use tidegate_store::pool::lost_connection;
use tidegate_store::tenants::{Called, StoreError, Tenant};
use utoipa::ToSchema;

use crate::AppState;
use crate::mcp::Delegate;
use crate::mcp::schema::json_schema;

/// Decodes a tool's arguments, or returns the tool error that says what and where.
macro_rules! try_decode {
    ($arguments:expr) => {
        match decode($arguments) {
            Ok(decoded) => decoded,
            Err(refused) => return failure(&refused),
        }
    };
}

/// Every tool, in the order `tools/list` gives them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tool {
    ListApps,
    DefineApp,
    RemoveApp,
    ListEnvironments,
    ListMeters,
    DefineMeter,
    RemoveMeter,
    ListPrices,
    SetPrice,
    RemovePrice,
    ListBudgets,
    GetBudget,
    DefineBudget,
    SetBudgetLimit,
    SetBudgetStatus,
    RenameBudget,
    SetBudgetAlerts,
    ListKeys,
    CreateKey,
    RevokeKey,
    SpendReport,
    History,
    ListMembers,
    GetApiEndpoint,
}

impl Tool {
    /// Every tool, in order.
    const ALL: [Self; 24] = [
        Self::ListApps,
        Self::DefineApp,
        Self::RemoveApp,
        Self::ListEnvironments,
        Self::ListMeters,
        Self::DefineMeter,
        Self::RemoveMeter,
        Self::ListPrices,
        Self::SetPrice,
        Self::RemovePrice,
        Self::ListBudgets,
        Self::GetBudget,
        Self::DefineBudget,
        Self::SetBudgetLimit,
        Self::SetBudgetStatus,
        Self::RenameBudget,
        Self::SetBudgetAlerts,
        Self::ListKeys,
        Self::CreateKey,
        Self::RevokeKey,
        Self::SpendReport,
        Self::History,
        Self::ListMembers,
        Self::GetApiEndpoint,
    ];

    /// The tool named `name`, if there is one.
    pub(crate) fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.name() == name)
    }

    /// The tool's name.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::ListApps => "list_apps",
            Self::DefineApp => "define_app",
            Self::RemoveApp => "remove_app",
            Self::ListEnvironments => "list_environments",
            Self::ListMeters => "list_meters",
            Self::DefineMeter => "define_meter",
            Self::RemoveMeter => "remove_meter",
            Self::ListPrices => "list_prices",
            Self::SetPrice => "set_price",
            Self::RemovePrice => "remove_price",
            Self::ListBudgets => "list_budgets",
            Self::GetBudget => "get_budget",
            Self::DefineBudget => "define_budget",
            Self::SetBudgetLimit => "set_budget_limit",
            Self::SetBudgetStatus => "set_budget_status",
            Self::RenameBudget => "rename_budget",
            Self::SetBudgetAlerts => "set_budget_alerts",
            Self::ListKeys => "list_keys",
            Self::CreateKey => "create_key",
            Self::RevokeKey => "revoke_key",
            Self::SpendReport => "spend_report",
            Self::History => "history",
            Self::ListMembers => "list_members",
            Self::GetApiEndpoint => "get_api_endpoint",
        }
    }

    /// The tool as `tools/list` describes it.
    fn definition(self) -> Definition {
        let (description, hints, input, output): (Cow<'static, str>, Hints, Value, Value) =
            match self {
                Self::ListApps => (
                    "Lists the organization's apps: the services and products whose spend is counted apart. A key belongs to one app or to none, and every reservation a key makes is its app's.".into(),
                    Hints::Read,
                    no_arguments_schema(),
                    json_schema::<AppsResult>(),
                ),
                Self::DefineApp => (
                    "Defines an app, which is only its id, for keys and budgets to name. Defining the same one again returns it. Admins only.".into(),
                    Hints::write(false, true),
                    json_schema::<AppDefinition>(),
                    json_schema::<AppResult>(),
                ),
                Self::RemoveApp => (
                    "Removes an app with its budgets. Refused while any key belongs to the app, or once any reservation is the app's, so no spend loses its app. Admins only.".into(),
                    Hints::write(true, false),
                    json_schema::<AppIdArguments>(),
                    json_schema::<RemovedApp>(),
                ),
                Self::ListEnvironments => (
                    "Lists the organization's environments, such as production, staging, and development: production, and every one a key spends in, a budget counts, or a reservation was made in. An API key spends in one environment, production unless it was created for another, and every reservation it makes is in it. An environment is only its name: a key or a budget names a new one, with nothing to define first.".into(),
                    Hints::Read,
                    no_arguments_schema(),
                    json_schema::<EnvironmentsResult>(),
                ),
                Self::ListMeters => (
                    "Lists the organization's meters: each thing a vendor charges for, counted in whole units of its own (tokens, credits, calls, or micro-dollars).".into(),
                    Hints::Read,
                    no_arguments_schema(),
                    json_schema::<MetersResult>(),
                ),
                Self::DefineMeter => (
                    "Defines a meter. Its id, vendor, and vendor's name are fixed once defined; what a unit costs is its price, set with `set_price`, which can change at any time. Defining the same one again returns it, and another definition for an existing id is refused. Admins only.".into(),
                    Hints::write(false, true),
                    json_schema::<MeterDefinition>(),
                    json_schema::<MeterResult>(),
                ),
                Self::RemoveMeter => (
                    "Removes a meter with its budgets and prices. Refused once any reservation has charged the meter, so no spend is lost. Admins only.".into(),
                    Hints::write(true, false),
                    json_schema::<MeterIdArguments>(),
                    json_schema::<RemovedMeter>(),
                ),
                Self::ListPrices => (
                    "Lists all active and scheduled prices across meters (`microdollars` per `units`, effective from `startsAt` in epoch milliseconds until the next price). Prices convert spend into dollars for reports and micro-dollar budgets; unit budgets ignore prices. `listPrice: true` indicates a deployment-managed list price on a default meter, which can't be deleted directly and is overridden from the start date of any custom price you set.".into(),
                    Hints::Read,
                    no_arguments_schema(),
                    json_schema::<PricesResult>(),
                ),
                Self::SetPrice => (
                    "Sets a meter's price from a moment on, as vendors quote it: $2.50 per million tokens is 2500000 microdollars for 1000000 units. Spend made after `startsAt` (epoch milliseconds) is repriced. A price at a start the meter already has, with another cost, is refused. Admins only.".into(),
                    Hints::write(false, true),
                    json_schema::<Price>(),
                    json_schema::<PriceResult>(),
                ),
                Self::RemovePrice => (
                    "Removes the meter's price that starts at `startsAt` (epoch milliseconds); the price before it then lasts until the next, and budgets in micro-dollars count the spend in its time at that one. A meter's first price can't be removed while a budget in micro-dollars counts the meter. Admins only.".into(),
                    Hints::write(true, false),
                    json_schema::<PriceStart>(),
                    json_schema::<RemovedPrice>(),
                ),
                Self::ListBudgets => (
                    format!("Lists the organization's budgets, each with its definition, its current window, and the spend in that window, in the budget's unit, and in micro-dollars for a budget in units whose meter has a price. For a budget that splits, `spend` holds the splits that spent the most, `splits` counts every split that has any, and `total` adds them all up. The list leaves splits out only when all its budgets together have more than {MAX_SPLITS}, and then still has each budget's highest; when `splits` is more than `spend` has, use `get_budget` for up to {MAX_SPLITS} of one budget's.").into(),
                    Hints::Read,
                    no_arguments_schema(),
                    json_schema::<BudgetsResult>(),
                ),
                Self::GetBudget => (
                    format!("Reads one budget: its definition, current window, and spend in that window. For a budget that splits, `spend` holds the splits that spent the most, at most {MAX_SPLITS}, `splits` counts every split that has any, and `total` adds them all up. For the spend of one it leaves out, use `spend_report` over the window, filtered to its label's value.").into(),
                    Hints::Read,
                    json_schema::<BudgetIdArguments>(),
                    json_schema::<BudgetResult>(),
                ),
                Self::DefineBudget => (
                    "Defines a budget: a limit on spend in each window. Give it a `name`, as people will see it, such as `OpenAI – monthly`; Tidegate then chooses its `id`, which every other tool names it by. An `id` of your own may be given instead of a name, or with one; a budget defined by its id alone is named by its id. No two budgets in effect (not archived) share a name, ignoring case. With `unit` `units`, it counts the one meter in `meters`, in that meter's units. With `unit` `microdollars`, it counts every meter in `meters`, each reservation at its meters' prices when it was made, and its limit is in micro-dollars (2500000 is $2.50): one such budget over all of a vendor's meters caps what that vendor charges, whatever model a call uses. Each of its meters needs a price now; spend in its window from before a meter's first price is not counted. `app` narrows it to reservations made with one app's keys, and null counts every key's, with or without an app; `environment` narrows it to reservations made in one environment, and null counts every environment's; `labels` narrows it to reservations carrying those labels; `splitBy` caps each value of those label keys apart (split by `member`, one budget caps every member). Windows repeat back to back from `anchor` (epoch milliseconds), or from the budget's first reservation if it is null; a `Months` window counts calendar months in UTC. Only the limit and the name can change later. Defining the same budget again returns it: by its id, if given, else the budget in effect with its name; a different definition for either is refused. Admins only.".into(),
                    Hints::write(false, true),
                    json_schema::<NewBudgetFields>(),
                    json_schema::<BudgetResult>(),
                ),
                Self::SetBudgetLimit => (
                    "Changes a budget's limit, in its unit: its meter's units, or micro-dollars. It applies from the next reservation. Admins only.".into(),
                    Hints::write(true, true),
                    json_schema::<BudgetLimit>(),
                    json_schema::<BudgetResult>(),
                ),
                Self::SetBudgetStatus => (
                    "Sets a budget's status. `frozen` refuses every reservation the budget counts, whatever its spend, until it is made `active` again. `archived` takes it out of effect: it counts nothing and is hidden by default, and its name is free for another budget. A budget's definition never changes; to change what one counts, archive it and define a new one, which may have the same name. An archived budget can't be made active or frozen while another budget in effect has its name. Admins only.".into(),
                    Hints::write(true, true),
                    json_schema::<BudgetStatusArguments>(),
                    json_schema::<BudgetResult>(),
                ),
                Self::RenameBudget => (
                    "Renames a budget: its name is what people see it by. Its id, which every tool names it by, stays. A budget in effect (not archived) can't take the name of another in effect, ignoring case. Admins only.".into(),
                    Hints::write(true, true),
                    json_schema::<BudgetNameArguments>(),
                    json_schema::<BudgetResult>(),
                ),
                Self::SetBudgetAlerts => (
                    "Replaces a budget's alerts, which mail the organization's admins (or its alert address, and each member who turned alerts on) when spend in a window reaches a percent of the limit (`spent`), or is on pace, at the window's rate so far, to reach it before the window resets (`pace`), each at most once a window. `alerts` is every alert the budget has from now on: at most 10, each `kind` and `percent` (1 to 1000) once, and [] for none. A new budget starts with spent at 100% and pace to 100%. Only a budget whose windows are a day or longer (a `Months` window, or a `Duration` of at least 86400000 ms) may have alerts. Admins only.".into(),
                    Hints::write(true, true),
                    json_schema::<BudgetAlertsArguments>(),
                    json_schema::<BudgetResult>(),
                ),
                Self::ListKeys => (
                    "Lists the API keys services use to reserve spend: each key's name, app, environment, role, and when it was created and last used. Never their secrets.".into(),
                    Hints::Read,
                    no_arguments_schema(),
                    json_schema::<KeysResult>(),
                ),
                Self::CreateKey => (
                    "Creates an API key for a service. Every reservation the key makes is its `app`'s, counted by that app's budgets and the organization's; with a null `app`, only by the organization's. Every reservation it makes is also in its `environment`, production if left out, such as `staging` or `development` for a key that a service outside production uses. A key's app and environment can't change. A spender key reserves, settles, and reads; a manager key also defines apps, meters, prices, and budgets. The secret is returned only this once and Tidegate keeps only its hash: hand it straight to the service's secret store. Admins only.".into(),
                    Hints::write(false, false),
                    json_schema::<KeyRequest>(),
                    json_schema::<CreatedKey>(),
                ),
                Self::RevokeKey => (
                    "Revokes an API key, by id: services using it are refused from then on. To rotate a key, create a new one, deploy it, then revoke the old. Admins only.".into(),
                    Hints::write(true, false),
                    json_schema::<KeyIdArguments>(),
                    json_schema::<RevokedKey>(),
                ),
                Self::SpendReport => (
                    spend_report_description().into(),
                    Hints::Read,
                    json_schema::<SpendReportArguments>(),
                    json_schema::<SpendReportResult>(),
                ),
                Self::History => (
                    "Reads the organization's change history, newest first, a page at a time: every change to its apps, meters, prices, budgets, keys, and members, with who made it (a person by id, which list_members names; a key; or the deployment itself, such as a scheduled job, by its label) and when. Pass the last page's `next` as `before` for the page after it.".into(),
                    Hints::Read,
                    json_schema::<HistoryArguments>(),
                    json_schema::<HistoryPage>(),
                ),
                Self::ListMembers => (
                    "Lists the organization's members: each person's id, email, name, and role (admins manage the organization; members only read). Admins add and remove people, and change roles, on Tidegate's People page, in Settings, not through an agent.".into(),
                    Hints::Read,
                    no_arguments_schema(),
                    json_schema::<MembersResult>(),
                ),
                Self::GetApiEndpoint => (
                    "Returns where the organization's services call Tidegate's HTTP API: the organization's id, the `endpoint` its reservations and settlements go to, and the OpenAPI document that describes the API. The guide's examples leave these as placeholders.".into(),
                    Hints::Read,
                    no_arguments_schema(),
                    json_schema::<ApiEndpointResult>(),
                ),
            };
        Definition {
            name: self.name(),
            description,
            input_schema: input,
            output_schema: output,
            annotations: hints.annotations(),
        }
    }
}

/// `spend_report`'s description, which names the most periods and label keys a report takes, and how
/// large it may be.
fn spend_report_description() -> String {
    format!(
        "Adds up the organization's spend from `from` up to `to` (epoch milliseconds), in periods of a UTC calendar `granularity`: the whole range at once (`total`), or each day, week (from Monday), or month, at most {MAX_PERIODS}. The first and last periods may be part of one. `filter` counts only reservations with one of the values given for each facet it names: `apps` (null for keys without an app), `environments`, `vendors`, `meters`, and `labels` (values by key). `groupBy` keeps spend apart by any of the facets, each at most once: the app, environment, vendor, meter, and up to {MAX_LABELS} label keys. [{{\"_tag\":\"App\"}},{{\"_tag\":\"Label\",\"key\":\"member\"}}] gives each member's spend in each app, adding {{\"_tag\":\"Meter\"}} splits that by meter, and [] adds it all up together. Rows hold only the combinations that spent. Each row is one period's spend on one meter for one group, whose `group` holds its value of each facet grouped by, in order (null for reservations with no app or no such label), in the meter's units and in micro-dollars for the part reserved while the meter had a price; `unpriced` is the part reserved without one. Reservations count at their settled quantity, or their estimate until they settle, in the period they were made in. Units of different meters don't add up; micro-dollars do. `labelKeys` lists the label keys on the reservations counted, to group or filter by. The organization keeps reservations only for its retention window: `keptSince` is where its kept spend starts, and the report counts nothing before it, so a period before `keptSince` is unknown, not zero. A report of more than {} MiB, about 14,000 rows, is refused whole: shorten the range, use longer periods, filter it, or group it by fewer labels.",
        MCP_REPORT_BYTES / (1024 * 1024),
    )
}

/// What a tool tells clients about its effects, which they may ask before a destructive call.
/// Every tool reaches only the organization's own ledger, a closed world.
#[derive(Clone, Copy, Debug)]
enum Hints {
    /// Changes nothing.
    Read,
    /// Changes the ledger.
    Write {
        /// Whether it may undo or overwrite what was there.
        destructive: bool,
        /// Whether calling it again with the same arguments changes nothing more.
        idempotent: bool,
    },
}

impl Hints {
    fn write(destructive: bool, idempotent: bool) -> Self {
        Self::Write {
            destructive,
            idempotent,
        }
    }

    fn annotations(self) -> Annotations {
        let (read_only, destructive, idempotent) = match self {
            // A read destroys nothing, and reading again changes nothing.
            Self::Read => (true, false, true),
            Self::Write {
                destructive,
                idempotent,
            } => (false, destructive, idempotent),
        };
        Annotations {
            read_only_hint: read_only,
            destructive_hint: destructive,
            idempotent_hint: idempotent,
            open_world_hint: false,
        }
    }
}

/// A tool, as `tools/list` gives it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Definition {
    name: &'static str,
    description: Cow<'static, str>,
    input_schema: Value,
    output_schema: Value,
    annotations: Annotations,
}

/// A tool's hints.
#[expect(
    clippy::struct_excessive_bools,
    reason = "MCP's tool annotations are four independent hints, each a boolean on the wire"
)]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Annotations {
    read_only_hint: bool,
    destructive_hint: bool,
    idempotent_hint: bool,
    open_world_hint: bool,
}

/// Every tool's definition, built once: the schemas never change while the server runs.
pub(crate) fn definitions() -> &'static [Definition] {
    static DEFINITIONS: LazyLock<Vec<Definition>> =
        LazyLock::new(|| Tool::ALL.into_iter().map(Tool::definition).collect());
    &DEFINITIONS
}

/// The input schema of a tool with no parameters: an object with no properties.
fn no_arguments_schema() -> Value {
    serde_json::json!({ "type": "object", "additionalProperties": false })
}

// Arguments. Each refuses unknown fields, and anything but an object, as the API's request
// bodies do.

/// No arguments: any field is refused.
#[derive(Debug, Deserialize)]
#[serde(remote = "Self", deny_unknown_fields)]
struct NoArguments {}

/// An app, by id.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
struct AppIdArguments {
    /// The app's id.
    id: AppId,
}

/// A meter, by id.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
struct MeterIdArguments {
    /// The meter's id.
    id: MeterId,
}

/// A budget, by id.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
struct BudgetIdArguments {
    /// The budget's id.
    id: BudgetId,
}

/// A key, by id.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
struct KeyIdArguments {
    /// The key's id.
    id: KeyId,
}

/// A price, by its meter and when it starts.
#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(remote = "Self", rename_all = "camelCase", deny_unknown_fields)]
struct PriceStart {
    /// The meter.
    meter: MeterId,
    /// When the price starts, in epoch milliseconds.
    starts_at: Timestamp,
}

/// A budget's new limit.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
struct BudgetLimit {
    /// The budget's id.
    id: BudgetId,
    /// The new limit, in the budget's unit, from the next reservation on.
    limit: Quantity,
}

/// A budget's new status.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
struct BudgetStatusArguments {
    /// The budget's id.
    id: BudgetId,
    /// The status it takes now.
    status: BudgetStatus,
}

/// A budget's new name.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
struct BudgetNameArguments {
    /// The budget's id.
    id: BudgetId,
    /// The name it takes now.
    name: BudgetName,
}

/// A budget's new alerts.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
struct BudgetAlertsArguments {
    /// The budget's id.
    id: BudgetId,
    /// Every alert it has from now on.
    alerts: AlertSet,
}

/// A spend report's range, periods, filter, and grouping.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(remote = "Self", rename_all = "camelCase", deny_unknown_fields)]
struct SpendReportArguments {
    /// Where the report starts, in epoch milliseconds.
    from: Timestamp,
    /// Where it ends, in epoch milliseconds: after `from`.
    to: Timestamp,
    /// How long each period lasts, in the UTC calendar.
    granularity: Granularity,
    /// Which reservations to count. Absent counts every one.
    #[serde(default)]
    filter: SpendFilter,
    /// The facets to keep spend apart by. Absent adds everything up together.
    #[serde(default)]
    group_by: GroupBy,
}

/// Which page of the history.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
struct HistoryArguments {
    /// The last page's `next`, for the page after it. Absent is the newest page.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = SafeInt, required = false)]
    before: Option<SafeInt>,
}

tidegate_domain::object_only!(NoArguments, deserialize);
tidegate_domain::object_only!(AppIdArguments, deserialize);
tidegate_domain::object_only!(MeterIdArguments, deserialize);
tidegate_domain::object_only!(BudgetIdArguments, deserialize);
tidegate_domain::object_only!(KeyIdArguments, deserialize);
tidegate_domain::object_only!(BudgetLimit, deserialize);
tidegate_domain::object_only!(BudgetStatusArguments, deserialize);
tidegate_domain::object_only!(BudgetNameArguments, deserialize);
tidegate_domain::object_only!(BudgetAlertsArguments, deserialize);
tidegate_domain::object_only!(SpendReportArguments, deserialize);
tidegate_domain::object_only!(HistoryArguments, deserialize);
tidegate_domain::object_only!(PriceStart);

/// Decodes a field that may be left out but may not be `null`.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

// Results.

/// The organization's apps.
#[derive(Debug, Serialize, ToSchema)]
struct AppsResult {
    apps: Vec<AppDefinition>,
}

/// The app, as defined.
#[derive(Debug, Serialize, ToSchema)]
struct AppResult {
    app: AppDefinition,
}

/// The app removed.
#[derive(Debug, Serialize, ToSchema)]
struct RemovedApp {
    removed: AppId,
}

/// The organization's environments.
#[derive(Debug, Serialize, ToSchema)]
struct EnvironmentsResult {
    environments: Vec<EnvironmentId>,
}

/// The organization's meters.
#[derive(Debug, Serialize, ToSchema)]
struct MetersResult {
    meters: Vec<MeterDefinition>,
}

/// The meter, as defined.
#[derive(Debug, Serialize, ToSchema)]
struct MeterResult {
    meter: MeterDefinition,
}

/// The meter removed.
#[derive(Debug, Serialize, ToSchema)]
struct RemovedMeter {
    removed: MeterId,
}

/// Every meter's prices.
#[derive(Debug, Serialize, ToSchema)]
struct PricesResult {
    prices: Vec<EffectivePrice>,
}

/// The price, as the organization now has it.
#[derive(Debug, Serialize, ToSchema)]
struct PriceResult {
    price: Price,
}

/// The price removed, by its meter and start.
#[derive(Debug, Serialize, ToSchema)]
struct RemovedPrice {
    removed: PriceStart,
}

/// The organization's budgets, as they stand.
#[derive(Debug, Serialize, ToSchema)]
struct BudgetsResult {
    budgets: Vec<BudgetState>,
}

/// The budget, as it now stands.
#[derive(Debug, Serialize, ToSchema)]
struct BudgetResult {
    budget: BudgetState,
}

/// The organization's API keys, without their secrets.
#[derive(Debug, Serialize, ToSchema)]
struct KeysResult {
    keys: Vec<ApiKey>,
}

/// The key revoked.
#[derive(Debug, Serialize, ToSchema)]
struct RevokedKey {
    revoked: KeyId,
}

/// The spend in each period, group, and meter.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
struct SpendReportResult {
    /// Each period, by its place: a row's `period` is an index into these.
    periods: Vec<Window>,
    /// Every period, group, and meter with spend.
    rows: Vec<SpendRow>,
    /// The label keys on the reservations counted, to group or filter by.
    label_keys: Vec<LabelKey>,
    /// Where the organization's kept spend starts, in epoch milliseconds: the report counts only
    /// reservations from then on. Spend before it is no longer kept, so a period before it is
    /// unknown, not zero. Null until a purge first runs under a retention window.
    kept_since: Option<Timestamp>,
}

/// The organization's members.
#[derive(Debug, Serialize, ToSchema)]
struct MembersResult {
    members: Vec<Member>,
}

/// Where the organization's services call the API.
#[derive(Debug, Serialize, ToSchema)]
struct ApiEndpointResult {
    /// The organization's id.
    organization: TenantId,
    /// The address its endpoints are under, `{origin}/tenants/{organization}`.
    endpoint: String,
    /// The API's OpenAPI document.
    openapi: String,
}

/// What a tool call answered.
#[derive(Debug)]
pub(crate) enum Outcome {
    /// The result, as JSON.
    Success(Box<RawValue>),
    /// A tool error, as the text the agent reads.
    Failure(String),
}

/// The server failed during a call; the cause is for the log alone.
#[derive(Debug)]
pub(crate) enum Internal {
    /// The call couldn't reach the database, or lost its connection to it, so it changed nothing
    /// it hadn't committed, and may succeed if tried again a second later.
    Database(String),
    /// Anything else.
    Server(String),
}

/// Calls `tool` with `arguments` (absent is no arguments) for `delegate`.
pub(crate) async fn call(
    state: &AppState,
    delegate: &Delegate,
    tool: Tool,
    arguments: &Value,
) -> Result<Outcome, Internal> {
    let tenant = state.tenants.get(delegate.tenant.clone());
    let caller = &delegate.caller;
    match tool {
        Tool::ListApps => {
            let NoArguments {} = try_decode!(arguments);
            answer(tenant.apps(caller).await, |apps| AppsResult { apps })
        }
        Tool::DefineApp => {
            let app: AppDefinition = try_decode!(arguments);
            answer(tenant.define_app(caller, &app).await, |app| AppResult {
                app,
            })
        }
        Tool::RemoveApp => {
            let AppIdArguments { id } = try_decode!(arguments);
            answer_or_fail(tenant.remove_app(caller, &id).await, |()| RemovedApp {
                removed: id,
            })
        }
        Tool::ListEnvironments => {
            let NoArguments {} = try_decode!(arguments);
            answer(tenant.environments(caller).await, |environments| {
                EnvironmentsResult { environments }
            })
        }
        Tool::ListMeters => {
            let NoArguments {} = try_decode!(arguments);
            answer(tenant.meters(caller).await, |meters| MetersResult {
                meters,
            })
        }
        Tool::DefineMeter => {
            let meter: MeterDefinition = try_decode!(arguments);
            answer_or_fail(tenant.define_meter(caller, &meter).await, |meter| {
                MeterResult { meter }
            })
        }
        Tool::RemoveMeter => {
            let MeterIdArguments { id } = try_decode!(arguments);
            answer_or_fail(tenant.remove_meter(caller, &id).await, |()| RemovedMeter {
                removed: id,
            })
        }
        Tool::ListPrices => {
            let NoArguments {} = try_decode!(arguments);
            answer(tenant.prices(caller).await, |prices| PricesResult {
                prices,
            })
        }
        Tool::SetPrice => {
            let price: Price = try_decode!(arguments);
            answer_or_fail(tenant.set_price(caller, &price).await, |price| {
                PriceResult { price }
            })
        }
        Tool::RemovePrice => {
            let start: PriceStart = try_decode!(arguments);
            let called = tenant
                .remove_price(caller, &start.meter, start.starts_at)
                .await;
            answer_or_fail(called, |_removed| RemovedPrice { removed: start })
        }
        Tool::ListBudgets => {
            let NoArguments {} = try_decode!(arguments);
            answer(tenant.budgets(caller).await, |budgets| BudgetsResult {
                budgets,
            })
        }
        Tool::GetBudget => {
            let BudgetIdArguments { id } = try_decode!(arguments);
            answer_or_fail(tenant.budget(caller, &id).await, |budget| BudgetResult {
                budget,
            })
        }
        Tool::DefineBudget => {
            let new: NewBudget = try_decode!(arguments);
            let called = tenant.define_budget(caller, &new).await;
            answer_or_fail(called, |budget| BudgetResult { budget })
        }
        Tool::SetBudgetLimit => {
            let BudgetLimit { id, limit } = try_decode!(arguments);
            let called = tenant.set_budget_limit(caller, &id, limit).await;
            answer_or_fail(called, |budget| BudgetResult { budget })
        }
        Tool::SetBudgetStatus => {
            let BudgetStatusArguments { id, status } = try_decode!(arguments);
            let called = tenant.set_budget_status(caller, &id, status).await;
            answer_or_fail(called, |budget| BudgetResult { budget })
        }
        Tool::RenameBudget => {
            let BudgetNameArguments { id, name } = try_decode!(arguments);
            let called = tenant.rename_budget(caller, &id, &name).await;
            answer_or_fail(called, |budget| BudgetResult { budget })
        }
        Tool::SetBudgetAlerts => {
            let BudgetAlertsArguments { id, alerts } = try_decode!(arguments);
            let called = tenant.set_budget_alerts(caller, &id, &alerts).await;
            answer_or_fail(called, |budget| BudgetResult { budget })
        }
        Tool::ListKeys => {
            let NoArguments {} = try_decode!(arguments);
            answer(tenant.keys(caller).await, |keys| KeysResult { keys })
        }
        Tool::CreateKey => {
            let request: KeyRequest = try_decode!(arguments);
            // Only the hash reaches the tenant, so the secret is in the agent's hands alone.
            let NewKey { id, secret, hash } = new_key(&mut rand::rng());
            let called = tenant.create_key(caller, &id, &hash, &request).await;
            answer_or_fail(called, |key| CreatedKey { key, secret })
        }
        Tool::RevokeKey => {
            let KeyIdArguments { id } = try_decode!(arguments);
            answer_or_fail(tenant.revoke_key(caller, &id).await, |()| RevokedKey {
                revoked: id,
            })
        }
        Tool::SpendReport => {
            let arguments: SpendReportArguments = try_decode!(arguments);
            spend_report(&tenant, caller, arguments).await
        }
        Tool::History => {
            let HistoryArguments { before } = try_decode!(arguments);
            answer(tenant.history(caller, before).await, |page| page)
        }
        Tool::ListMembers => {
            let NoArguments {} = try_decode!(arguments);
            answer(tenant.members(caller).await, |members| MembersResult {
                members,
            })
        }
        Tool::GetApiEndpoint => {
            let NoArguments {} = try_decode!(arguments);
            let Delegate { tenant, origin, .. } = delegate;
            success(&ApiEndpointResult {
                organization: tenant.clone(),
                endpoint: format!("{origin}/tenants/{tenant}"),
                openapi: format!("{origin}/openapi.json"),
            })
        }
    }
}

/// `spend_report`: cuts the range into UTC calendar periods, then asks the tenant for the
/// report over them.
async fn spend_report(
    tenant: &Tenant<'_>,
    caller: &Caller,
    arguments: SpendReportArguments,
) -> Result<Outcome, Internal> {
    let SpendReportArguments {
        from,
        to,
        granularity,
        filter,
        group_by,
    } = arguments;
    if to <= from {
        return failure(&BadRequest::new("arguments.to: must come after `from`"));
    }
    let Ok(cut) = boundaries(from, to, granularity, MAX_PERIODS) else {
        let unit = match granularity {
            Granularity::Total => "total",
            Granularity::Day => "day",
            Granularity::Week => "week",
            Granularity::Month => "month",
        };
        return failure(&BadRequest::new(format!(
            "that range holds more than {MAX_PERIODS} periods of a {unit}, the most a report adds up: choose a longer granularity or a shorter range"
        )));
    };
    let boundaries = Boundaries::new(cut).map_err(|invalid| {
        Internal::Server(format!(
            "the calendar cut a spend report's range into boundaries the report refuses: {invalid}"
        ))
    })?;
    let cut = boundaries.as_slice();
    let periods = cut
        .iter()
        .zip(cut.iter().skip(1))
        .map(|(start, end)| Window {
            start: start.as_i64(),
            end: end.as_i64(),
        })
        .collect();
    let query = SpendQuery {
        boundaries,
        filter,
        group_by,
    };
    let called = tenant.spend(caller, &query, MCP_REPORT_BYTES).await;
    answer_or_fail(called, |report| SpendReportResult {
        periods,
        rows: report.rows,
        label_keys: report.label_keys,
        kept_since: report.kept_since,
    })
}

/// Decodes arguments by their type's rules, as the API decodes a body: the error names the path
/// to the bad value, such as `arguments.limit: …`.
fn decode<T: DeserializeOwned>(arguments: &Value) -> Result<T, BadRequest> {
    serde_path_to_error::deserialize(arguments).map_err(|error| {
        let path = error.path().to_string();
        let location = if path == "." {
            "arguments".to_owned()
        } else {
            format!("arguments.{path}")
        };
        BadRequest::new(format!("{location}: {}", error.into_inner()))
    })
}

/// The answer to a call of an operation that declares no errors.
fn answer<T, R: Serialize>(
    called: Called<T>,
    result: impl FnOnce(T) -> R,
) -> Result<Outcome, Internal> {
    match refusal_or_answer(called)? {
        Err(refused) => failure(&refused),
        Ok(answer) => success(&result(answer)),
    }
}

/// The answer to a call of an operation with declared errors, any of which is a tool error.
fn answer_or_fail<T, E: ErrorEnvelope, R: Serialize>(
    called: Called<Result<T, E>>,
    result: impl FnOnce(T) -> R,
) -> Result<Outcome, Internal> {
    match refusal_or_answer(called)? {
        Err(refused) => failure(&refused),
        Ok(Err(declared)) => failure(&declared),
        Ok(Ok(answer)) => success(&result(answer)),
    }
}

/// The tool error for a call the person's role forbids: the API's `Forbidden`, worded for an
/// agent, which can only pass the reason on to the person it acts for. Authentication already
/// found the person's grant, which removing them from the organization deletes, so it is their
/// role that refuses.
#[derive(Debug, Serialize)]
struct RoleForbids {
    #[serde(rename = "_tag")]
    tag: &'static str,
    message: &'static str,
}

impl RoleForbids {
    const ERROR: Self = Self {
        tag: "Forbidden",
        message: "only an admin of the organization may do this; a member only reads",
    };
}

/// A refusal of the call, as the tool error the agent reads: the person's role, as
/// [`RoleForbids`], or the deployment's admission, as the API's own envelope.
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum ToolRefusal {
    /// The person's role doesn't allow the call.
    Role(RoleForbids),
    /// The deployment's admission policy refused it for now.
    NotAdmitted(NotAdmitted),
    /// The deployment's admission policy couldn't take it now.
    Unavailable(Unavailable),
}

/// The tenant's answer, or its refusal of the call as a tool error ([`ToolRefusal`]). A store
/// failure, or a refusal to recognize a person the server authenticated, is the server's.
fn refusal_or_answer<T>(called: Called<T>) -> Result<Result<T, ToolRefusal>, Internal> {
    match called {
        Err(failed) => Err(store_failure(&failed)),
        Ok(Err(Refused::Forbidden)) => Ok(Err(ToolRefusal::Role(RoleForbids::ERROR))),
        Ok(Err(Refused::NotAdmitted(Refusal::NotAdmitted(refusal)))) => {
            Ok(Err(ToolRefusal::NotAdmitted(refusal)))
        }
        Ok(Err(Refused::NotAdmitted(Refusal::Unavailable(refusal)))) => {
            Ok(Err(ToolRefusal::Unavailable(refusal)))
        }
        Ok(Err(Refused::Unauthenticated)) => Err(Internal::Server(
            "a tenant refused to recognize a person the MCP server authenticated".to_owned(),
        )),
        Ok(Ok(answer)) => Ok(Ok(answer)),
    }
}

/// A store failure, for the log: the database's, if it lost its connection ([`lost_connection`]).
fn store_failure(failed: &StoreError) -> Internal {
    let cause = Report::from_error(failed).to_string();
    if lost_connection(failed) {
        Internal::Database(cause)
    } else {
        Internal::Server(cause)
    }
}

/// A successful result.
fn success(result: &impl Serialize) -> Result<Outcome, Internal> {
    let text = encode(result)?;
    RawValue::from_string(text)
        .map(Outcome::Success)
        .map_err(|failure| Internal::Server(format!("a tool's result failed to encode: {failure}")))
}

/// A tool error, as its envelope's JSON.
fn failure(error: &impl Serialize) -> Result<Outcome, Internal> {
    encode(error).map(Outcome::Failure)
}

/// JSON text, compact.
fn encode(value: &impl Serialize) -> Result<String, Internal> {
    serde_json::to_string(value)
        .map_err(|failure| Internal::Server(format!("a tool's answer failed to encode: {failure}")))
}
