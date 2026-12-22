//! Budgets: caps on what reservations may spend of one meter, in its units, or of several, in
//! micro-dollars, in each of a run of windows.

use std::borrow::Cow;

use serde::de;
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::openapi::schema::{ArrayBuilder, OneOfBuilder, Schema};
use utoipa::openapi::{Ref, RefOr};
use utoipa::{PartialSchema, ToSchema};

use crate::ids::{AppId, BudgetId, BudgetName, EnvironmentId, MeterId};
use crate::maps::{Labels, Split, SplitKeys, bounded_seq};
use crate::model::alert::AlertSet;
use crate::model::present;
use crate::num::{DurationMs, MonthCount, Quantity, Timestamp};
use crate::value::{InvalidValue, quote};

/// How long each of a budget's windows lasts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", tag = "_tag", deny_unknown_fields)]
pub enum WindowLength {
    /// A number of calendar months (UTC).
    Months {
        /// How many: 1 to 1200.
        count: MonthCount,
    },
    /// A fixed number of milliseconds.
    Duration {
        /// How many: 1 to a century.
        milliseconds: DurationMs,
    },
}

crate::object_only!(WindowLength);

/// A budget's windows: how long each lasts, and where they repeat from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct BudgetWindow {
    /// How long each window lasts.
    pub length: WindowLength,
    /// The start of one window; the rest repeat back to back from it in both directions. Null
    /// starts the first window at the budget's first reservation. Required, though it may be
    /// null.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true)]
    pub anchor: Option<Timestamp>,
}

crate::object_only!(BudgetWindow);

/// What a budget's limit and spend are counted in: its one meter's own units, or micro-dollars,
/// each reservation at its meters' prices when it was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum BudgetUnit {
    /// The budget's one meter's units.
    Units,
    /// Micro-dollars (2500000 is $2.50).
    Microdollars,
}

/// The most meters one budget counts.
pub const MAX_BUDGET_METERS: usize = 100;

/// The meters a budget counts: 1 to 100 of them, each once. They are a set, kept in id order,
/// whatever order a request listed them in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct MeterSet(Vec<MeterId>);

impl MeterSet {
    /// The set of these meters, if there are 1 to [`MAX_BUDGET_METERS`] and none repeats.
    pub fn new(mut meters: Vec<MeterId>) -> Result<Self, InvalidValue> {
        if meters.is_empty() || meters.len() > MAX_BUDGET_METERS {
            return Err(InvalidValue::new(format!(
                "a budget counts 1 to {MAX_BUDGET_METERS} meters, not {}",
                meters.len()
            )));
        }
        meters.sort();
        if let Some(pair) = meters.windows(2).find(|pair| pair[0] == pair[1]) {
            return Err(InvalidValue::new(format!(
                "meter {} appears more than once",
                quote(pair[0].as_str())
            )));
        }
        Ok(Self(meters))
    }

    /// The meters, by id.
    pub fn as_slice(&self) -> &[MeterId] {
        &self.0
    }
}

impl<'de> Deserialize<'de> for MeterSet {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let meters = bounded_seq::<D, MeterId>(deserializer, MAX_BUDGET_METERS)?;
        Self::new(meters).map_err(de::Error::custom)
    }
}

impl PartialSchema for MeterSet {
    fn schema() -> RefOr<Schema> {
        ArrayBuilder::new()
            .items(MeterId::schema())
            .min_items(Some(1))
            .max_items(Some(MAX_BUDGET_METERS))
            .unique_items(true)
            .into()
    }
}

impl ToSchema for MeterSet {}

/// What a budget counts, and so what its limit and spend are in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BudgetMeters {
    /// One meter, in its own units: units of different meters don't add up.
    Units(MeterId),
    /// Any number of meters, in micro-dollars, each reservation at its meters' prices when it was
    /// made.
    Microdollars(MeterSet),
}

impl BudgetMeters {
    /// What the budget's limit and spend are counted in.
    pub fn unit(&self) -> BudgetUnit {
        match self {
            Self::Units(_) => BudgetUnit::Units,
            Self::Microdollars(_) => BudgetUnit::Microdollars,
        }
    }

    /// The meter whose units a budget in units counts; `None` for one in micro-dollars.
    pub fn unit_meter(&self) -> Option<&MeterId> {
        match self {
            Self::Units(meter) => Some(meter),
            Self::Microdollars(_) => None,
        }
    }

    /// The meters the budget counts, by id.
    pub fn ids(&self) -> &[MeterId] {
        match self {
            Self::Units(meter) => std::slice::from_ref(meter),
            Self::Microdollars(meters) => meters.as_slice(),
        }
    }
}

/// A budget's definition: what its state and the history show.
///
/// Two definitions count the same spend the same way when [`BudgetDefinition::same_settings`]:
/// every field but the id and the name is equal, meters compared as a set (they are kept in id
/// order), labels as a set of pairs, and split keys in order, which the derived equality gives.
///
/// On the wire it is [`BudgetFields`]: its meters as `meters` and `unit`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "BudgetFields", try_from = "BudgetFields")]
pub struct BudgetDefinition {
    /// The budget's id, fixed for its life.
    pub id: BudgetId,
    /// Its name, as people see it. Like the limit, it can change.
    pub name: BudgetName,
    /// The meters whose spend it counts, and so its unit.
    pub meters: BudgetMeters,
    /// The most spend each window may hold, in the budget's unit.
    pub limit: Quantity,
    /// The budget counts only the reservations this app's keys make, or every reservation if
    /// none.
    pub app: Option<AppId>,
    /// The budget counts only the reservations made in this environment, or every
    /// environment's if none.
    pub environment: Option<EnvironmentId>,
    /// The budget counts only reservations that carry every one of these labels.
    pub labels: Labels,
    /// Counted apart for each value of these labels.
    pub split_by: SplitKeys,
    /// Its windows.
    pub window: BudgetWindow,
}

impl BudgetDefinition {
    /// Whether a request to define a budget asks for this one, apart from its id and name: the
    /// same meters, limit, app, environment, labels, split, and windows.
    pub fn same_settings(&self, new: &NewBudget) -> bool {
        self.meters == new.meters
            && self.limit == new.limit
            && self.app == new.app
            && self.environment == new.environment
            && self.labels == new.labels
            && self.split_by == new.split_by
            && self.window == new.window
    }
}

// A budget's definition as the wire carries it, which `BudgetDefinition` decodes from and encodes
// to. Its doc comment is the OpenAPI document's description of a budget definition.
/// A budget's definition: what its state and the history show.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", rename_all = "camelCase", deny_unknown_fields)]
#[schema(as = BudgetDefinition)]
pub struct BudgetFields {
    /// The budget's id: what paths, refusals, alerts, and the history name it by, fixed for its
    /// life.
    pub id: BudgetId,
    /// Its name, as people see it. No two budgets in effect (not archived) share one, ignoring
    /// case. It can change.
    pub name: BudgetName,
    /// The meters whose spend it counts, by id: 1 to 100, each once. A budget in units counts
    /// exactly one, since units of different meters don't add up; one in micro-dollars counts
    /// any number, at their prices.
    pub meters: MeterSet,
    /// What its limit and spend are counted in: its one meter's `units`, or `microdollars`.
    pub unit: BudgetUnit,
    /// The most spend each window may hold, in the budget's unit.
    pub limit: Quantity,
    /// The budget counts only the reservations this app's keys make. Null counts every
    /// reservation, whichever app's key made it, or a key without one. Absent is null.
    #[serde(default)]
    pub app: Option<AppId>,
    /// The budget counts only the reservations made in this environment. Null counts every
    /// environment's. Absent is null.
    #[serde(default)]
    pub environment: Option<EnvironmentId>,
    /// The budget counts only reservations that carry every one of these labels.
    pub labels: Labels,
    /// Counted apart for each value of these labels; a reservation without one of them is not
    /// counted.
    pub split_by: SplitKeys,
    /// Its windows.
    pub window: BudgetWindow,
}

crate::object_only!(BudgetFields);

/// The refusal of a budget in units over more than one meter.
fn several_in_units() -> InvalidValue {
    InvalidValue::new("a budget in units counts exactly one meter; count several in micro-dollars")
}

impl TryFrom<BudgetFields> for BudgetDefinition {
    type Error = InvalidValue;

    fn try_from(fields: BudgetFields) -> Result<Self, InvalidValue> {
        let meters = match fields.unit {
            BudgetUnit::Microdollars => BudgetMeters::Microdollars(fields.meters),
            BudgetUnit::Units => match fields.meters.as_slice() {
                [meter] => BudgetMeters::Units(meter.clone()),
                _ => return Err(several_in_units()),
            },
        };
        Ok(Self {
            id: fields.id,
            name: fields.name,
            meters,
            limit: fields.limit,
            app: fields.app,
            environment: fields.environment,
            labels: fields.labels,
            split_by: fields.split_by,
            window: fields.window,
        })
    }
}

impl From<BudgetDefinition> for BudgetFields {
    fn from(definition: BudgetDefinition) -> Self {
        let unit = definition.meters.unit();
        let meters = match definition.meters {
            BudgetMeters::Units(meter) => MeterSet(vec![meter]),
            BudgetMeters::Microdollars(meters) => meters,
        };
        Self {
            id: definition.id,
            name: definition.name,
            meters,
            unit,
            limit: definition.limit,
            app: definition.app,
            environment: definition.environment,
            labels: definition.labels,
            split_by: definition.split_by,
            window: definition.window,
        }
    }
}

impl PartialSchema for BudgetDefinition {
    fn schema() -> RefOr<Schema> {
        <BudgetFields as PartialSchema>::schema()
    }
}

impl ToSchema for BudgetDefinition {
    fn name() -> Cow<'static, str> {
        <BudgetFields as ToSchema>::name()
    }

    fn schemas(schemas: &mut Vec<(String, RefOr<Schema>)>) {
        <BudgetFields as ToSchema>::schemas(schemas);
    }
}

/// A request to define a budget (`POST …/budgets`): what it counts, with a name, an id, or
/// both. A budget defined by its name alone gets an id Tidegate chooses; one defined by its id
/// alone is named by its id, as every budget was before budgets had names.
///
/// On the wire it is [`NewBudgetFields`], or, as clients sent before budgets could be in
/// micro-dollars, one `meter` in its units with an `id` ([`SingleMeterBudget`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewBudget {
    /// The id it asks for, if any.
    pub id: Option<BudgetId>,
    /// The name it asks for, if any. Absent, a new budget is named by its id.
    pub name: Option<BudgetName>,
    /// The meters whose spend it counts, and so its unit.
    pub meters: BudgetMeters,
    /// The most spend each window may hold, in the budget's unit.
    pub limit: Quantity,
    /// The app whose keys' reservations it counts, or every one's.
    pub app: Option<AppId>,
    /// The environment whose reservations it counts, or every one's.
    pub environment: Option<EnvironmentId>,
    /// The labels a reservation must carry for it to count.
    pub labels: Labels,
    /// Counted apart for each value of these labels.
    pub split_by: SplitKeys,
    /// Its windows.
    pub window: BudgetWindow,
}

impl NewBudget {
    /// The definition of the budget this request defines, with the id it gets and the name it
    /// asked for, else its id.
    pub fn definition(&self, id: BudgetId) -> BudgetDefinition {
        let name = self.name.clone().unwrap_or_else(|| BudgetName::of_id(&id));
        BudgetDefinition {
            id,
            name,
            meters: self.meters.clone(),
            limit: self.limit,
            app: self.app.clone(),
            environment: self.environment.clone(),
            labels: self.labels.clone(),
            split_by: self.split_by.clone(),
            window: self.window.clone(),
        }
    }
}

impl From<BudgetDefinition> for NewBudget {
    /// The request that asks for exactly this budget, by its id and name.
    fn from(definition: BudgetDefinition) -> Self {
        Self {
            id: Some(definition.id),
            name: Some(definition.name),
            meters: definition.meters,
            limit: definition.limit,
            app: definition.app,
            environment: definition.environment,
            labels: definition.labels,
            split_by: definition.split_by,
            window: definition.window,
        }
    }
}

// Only its schema is used, in `NewBudget`'s and as the MCP tool's arguments; `RecordedFields`
// decodes this shape.
/// A request to define a budget: what it counts, with a `name`, an `id`, or both. A budget
/// defined by its name alone gets an id Tidegate chooses; one defined by its id alone is named
/// by its id. Defining the same budget again returns it: by its id, if the request has one,
/// else the budget in effect with its name, ignoring case.
#[derive(ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "only its schema is used: NewBudget decodes this shape"
)]
pub struct NewBudgetFields {
    /// The id it asks for: letters, digits, `.`, `_`, `:` or `-`. Absent, Tidegate chooses one.
    #[serde(default)]
    id: Option<BudgetId>,
    /// Its name, as people see it. Absent, it is named by its id. No two budgets in effect
    /// (not archived) share one, ignoring case.
    #[serde(default)]
    name: Option<BudgetName>,
    /// The meters whose spend it counts, by id: 1 to 100, each once. A budget in units counts
    /// exactly one, since units of different meters don't add up; one in micro-dollars counts
    /// any number, at their prices.
    meters: MeterSet,
    /// What its limit and spend are counted in: its one meter's `units`, or `microdollars`.
    unit: BudgetUnit,
    /// The most spend each window may hold, in the budget's unit.
    limit: Quantity,
    /// The budget counts only the reservations this app's keys make. Null counts every
    /// reservation, whichever app's key made it, or a key without one. Absent is null.
    #[serde(default)]
    app: Option<AppId>,
    /// The budget counts only the reservations made in this environment. Null counts every
    /// environment's. Absent is null.
    #[serde(default)]
    environment: Option<EnvironmentId>,
    /// The budget counts only reservations that carry every one of these labels.
    labels: Labels,
    /// Counted apart for each value of these labels; a reservation without one of them is not
    /// counted.
    split_by: SplitKeys,
    /// Its windows.
    window: BudgetWindow,
}

// Only its schema is used, in `RecordedBudget`'s; `RecordedFields` decodes this shape.
/// A budget as the history recorded one before budgets had names: named by its id.
#[derive(ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "only its schema is used: RecordedBudget decodes this shape"
)]
struct UnnamedBudget {
    /// The budget's id, which was its name too.
    id: BudgetId,
    /// The meters whose spend it counts, by id.
    meters: MeterSet,
    /// What its limit and spend are counted in: its one meter's `units`, or `microdollars`.
    unit: BudgetUnit,
    /// The most spend each window may hold, in the budget's unit.
    limit: Quantity,
    /// The budget counts only the reservations this app's keys make. Null counts every
    /// reservation. Absent is null.
    #[serde(default)]
    app: Option<AppId>,
    /// The budget counts only the reservations made in this environment. Null counts every
    /// environment's. Absent is null.
    #[serde(default)]
    environment: Option<EnvironmentId>,
    /// The budget counts only reservations that carry every one of these labels.
    labels: Labels,
    /// Counted apart for each value of these labels.
    split_by: SplitKeys,
    /// Its windows.
    window: BudgetWindow,
}

// Only its schema is used, in `RecordedBudget`'s and `NewBudget`'s; `RecordedFields` decodes
// this shape.
/// A budget as clients defined one before budgets could count several meters or be in
/// micro-dollars: one meter, in its units, named by its id.
#[derive(ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "only its schema is used: RecordedBudget and NewBudget decode this shape"
)]
struct SingleMeterBudget {
    /// The budget's id, which is its name too.
    id: BudgetId,
    /// The one meter it counts, in its units.
    meter: MeterId,
    /// The most spend each window may hold, in the meter's units.
    limit: Quantity,
    /// The budget counts only the reservations this app's keys make. Null counts every
    /// reservation, whichever app's key made it, or a key without one. Absent is null.
    #[serde(default)]
    app: Option<AppId>,
    /// The budget counts only the reservations made in this environment. Null counts every
    /// environment's. Absent is null.
    #[serde(default)]
    environment: Option<EnvironmentId>,
    /// The budget counts only reservations that carry every one of these labels.
    labels: Labels,
    /// Counted apart for each value of these labels; a reservation without one of them is not
    /// counted.
    split_by: SplitKeys,
    /// Its windows.
    window: BudgetWindow,
}

/// A budget as the history records it: as defined today, or as the history recorded one before
/// budgets had names (named by its id), or with one `meter`, as clients sent and the history
/// recorded before budgets could be in micro-dollars, which is that meter's, in its units. It
/// always encodes as today's definition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct RecordedBudget(pub BudgetDefinition);

/// Every shape of a recorded budget or a request to define one, before it is told apart.
#[derive(Deserialize)]
#[serde(remote = "Self", rename_all = "camelCase", deny_unknown_fields)]
struct RecordedFields {
    #[serde(default, deserialize_with = "present")]
    id: Option<BudgetId>,
    #[serde(default, deserialize_with = "present")]
    name: Option<BudgetName>,
    #[serde(default, deserialize_with = "present")]
    meters: Option<MeterSet>,
    #[serde(default, deserialize_with = "present")]
    unit: Option<BudgetUnit>,
    #[serde(default, deserialize_with = "present")]
    meter: Option<MeterId>,
    limit: Quantity,
    #[serde(default)]
    app: Option<AppId>,
    #[serde(default)]
    environment: Option<EnvironmentId>,
    labels: Labels,
    split_by: SplitKeys,
    window: BudgetWindow,
}

crate::object_only!(RecordedFields, deserialize);

impl RecordedFields {
    /// The fields as a request, its meters told apart: `meters` and `unit`, or one `meter` in its
    /// units, which only a request with an id and no name may send, as clients did before.
    fn into_request<E: de::Error>(self) -> Result<NewBudget, E> {
        let meters = match (self.meters, self.unit, self.meter) {
            (None, None, Some(meter)) => {
                if self.id.is_none() || self.name.is_some() {
                    return Err(E::custom(
                        "a budget with one `meter` has an id and no name, as before budgets had \
                         names; name a budget's meters with `meters` and `unit`",
                    ));
                }
                BudgetMeters::Units(meter)
            }
            (Some(meters), Some(BudgetUnit::Microdollars), None) => {
                BudgetMeters::Microdollars(meters)
            }
            (Some(meters), Some(BudgetUnit::Units), None) => match meters.as_slice() {
                [meter] => BudgetMeters::Units(meter.clone()),
                _ => return Err(E::custom(several_in_units())),
            },
            (_, _, Some(_)) => {
                return Err(E::custom(
                    "a budget names its meters with `meters` and `unit`, or one `meter` in its \
                     units as before, not both",
                ));
            }
            (None, _, None) => return Err(E::missing_field("meters")),
            (Some(_), None, None) => return Err(E::missing_field("unit")),
        };
        Ok(NewBudget {
            id: self.id,
            name: self.name,
            meters,
            limit: self.limit,
            app: self.app,
            environment: self.environment,
            labels: self.labels,
            split_by: self.split_by,
            window: self.window,
        })
    }
}

impl<'de> Deserialize<'de> for RecordedBudget {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The trait's decoding, which reads only an object, not the derived inherent one.
        let fields = <RecordedFields as Deserialize>::deserialize(deserializer)?;
        let new = fields.into_request::<D::Error>()?;
        let Some(id) = new.id.clone() else {
            return Err(de::Error::missing_field("id"));
        };
        Ok(Self(new.definition(id)))
    }
}

impl PartialSchema for RecordedBudget {
    fn schema() -> RefOr<Schema> {
        OneOfBuilder::new()
            .item(RefOr::Ref(Ref::from_schema_name(BudgetDefinition::name())))
            .item(<UnnamedBudget as PartialSchema>::schema())
            .item(<SingleMeterBudget as PartialSchema>::schema())
            .into()
    }
}

impl ToSchema for RecordedBudget {
    fn schemas(schemas: &mut Vec<(String, RefOr<Schema>)>) {
        schemas.push((
            BudgetDefinition::name().into_owned(),
            <BudgetDefinition as PartialSchema>::schema(),
        ));
        <BudgetDefinition as ToSchema>::schemas(schemas);
        <UnnamedBudget as ToSchema>::schemas(schemas);
        <SingleMeterBudget as ToSchema>::schemas(schemas);
    }
}

impl<'de> Deserialize<'de> for NewBudget {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The trait's decoding, which reads only an object, not the derived inherent one.
        let fields = <RecordedFields as Deserialize>::deserialize(deserializer)?;
        let new = fields.into_request::<D::Error>()?;
        if new.id.is_none() && new.name.is_none() {
            return Err(de::Error::custom(
                "a budget needs a `name`, an `id`, or both",
            ));
        }
        Ok(new)
    }
}

impl PartialSchema for NewBudget {
    fn schema() -> RefOr<Schema> {
        OneOfBuilder::new()
            .item(<NewBudgetFields as PartialSchema>::schema())
            .item(<SingleMeterBudget as PartialSchema>::schema())
            .into()
    }
}

impl ToSchema for NewBudget {
    fn schemas(schemas: &mut Vec<(String, RefOr<Schema>)>) {
        <NewBudgetFields as ToSchema>::schemas(schemas);
        <SingleMeterBudget as ToSchema>::schemas(schemas);
    }
}

/// Decodes a budget the history recorded, in any shape ([`RecordedBudget`]).
pub(crate) fn recorded<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BudgetDefinition, D::Error> {
    RecordedBudget::deserialize(deserializer).map(|recorded| recorded.0)
}

/// One of a budget's windows: from `start` up to, not including, `end`, in epoch milliseconds.
/// A window that holds an early moment may start before 1970, so these are plain integers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct Window {
    /// Where it starts.
    pub start: i64,
    /// Where the next one starts.
    pub end: i64,
}

/// Spend in a budget's current window, for one split.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct BudgetSpend {
    /// The values of the budget's split labels. Empty for a budget that does not split.
    pub split: Split,
    /// What was spent, in the budget's unit, capped at 2^53 − 1.
    pub quantity: u64,
    /// What the priced part of `quantity` cost, each reservation at its meter's price then. A
    /// budget in micro-dollars has no other part, so this is `quantity`.
    pub microdollars: u64,
    /// The part of `quantity` reserved while its meter had no price: none, in micro-dollars.
    pub unpriced: u64,
}

/// Spend in a budget's current window, over all of its splits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct BudgetTotal {
    /// What was spent, in the budget's unit, capped at 2^53 − 1.
    pub quantity: u64,
    /// What the priced part of `quantity` cost, each reservation at its meter's price then. A
    /// budget in micro-dollars has no other part, so this is `quantity`. It is priced from the
    /// total, so it can be a few micro-dollars from the sum of the splits', each rounded alone.
    pub microdollars: u64,
    /// The part of `quantity` reserved while its meter had no price: none, in micro-dollars.
    pub unpriced: u64,
}

/// Whether a budget is in effect: active; frozen, refusing every reservation it counts, whatever
/// its spend; or archived, out of effect, counting nothing, kept for its record. A budget's
/// definition never changes; its status can, back and forth.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum BudgetStatus {
    /// In effect: it counts the reservations it covers and refuses those past its limit.
    Active,
    /// It counts the reservations it covers, and refuses every one, whatever its spend.
    Frozen,
    /// Out of effect: it counts and refuses nothing. Made active again, it counts from its next
    /// reservation.
    Archived,
}

impl BudgetStatus {
    /// The status as the `budgets.status` column stores it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Frozen => "frozen",
            Self::Archived => "archived",
        }
    }

    /// The status the `budgets.status` column stores as `value`, or `None` for any other text,
    /// which the column's check refuses.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "frozen" => Some(Self::Frozen),
            "archived" => Some(Self::Archived),
            _ => None,
        }
    }
}

/// A budget as it stands now: its definition, its status, and the spend in its current window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BudgetState {
    /// The definition, with the budget's current limit.
    pub definition: BudgetDefinition,
    /// Whether it is in effect: active, frozen, or archived.
    pub status: BudgetStatus,
    /// Its alerts, by kind, then percent: whom spend reaching, or on pace to reach, a percent of
    /// the limit is mailed to. A budget whose windows are shorter than a day has none.
    pub alerts: AlertSet,
    /// The window that holds the present, or null before the budget's first reservation.
    pub window: Option<Window>,
    /// Where its windows repeat from: the definition's anchor, else its first reservation, or
    /// null before that. Budgets with the same anchor and window length have the same windows.
    pub anchor: Option<Timestamp>,
    /// The limit in micro-dollars, capped at 2^53 − 1: a budget in micro-dollars' own, or a
    /// budget in units' cost at its meter's price now, or null if the meter has no price now.
    pub limit_microdollars: Option<u64>,
    /// Spend in that window, for the splits that spent the most: every split that has any, up to
    /// 1,000 in one answer. A list takes each budget's highest, then each one's second, and so on,
    /// so it leaves none out while they all fit, and always has each budget's highest. Compare
    /// `splits` to see whether any are left out.
    pub spend: Vec<BudgetSpend>,
    /// How many splits have spend in that window, with any `spend` leaves out. A budget that
    /// does not split has at most one.
    pub splits: u64,
    /// The spend of all of those splits together. The limit applies to each split, not to this.
    pub total: BudgetTotal,
}

/// A request to change a budget's limit (`PUT …/budgets/{id}/limit`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct SetLimit {
    /// The new limit, in the budget's unit, from the next reservation on.
    pub limit: Quantity,
}

crate::object_only!(SetLimit);

/// A request to rename a budget (`PUT …/budgets/{id}/name`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct SetName {
    /// The name it takes now. No other budget in effect (not archived) may have it, ignoring
    /// case.
    pub name: BudgetName,
}

crate::object_only!(SetName);

/// A request to change a budget's status (`PUT …/budgets/{id}/status`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct SetStatus {
    /// The status the budget takes now: `frozen` refuses every reservation it counts, `archived`
    /// takes it out of effect, and `active` puts it back in effect.
    pub status: BudgetStatus,
}

crate::object_only!(SetStatus);
