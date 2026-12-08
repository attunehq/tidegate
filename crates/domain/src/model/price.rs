//! Prices: what a meter's units cost, from a moment on, and the higher rates a large request pays.

use serde::de;
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::openapi::schema::{ArrayBuilder, Schema};
use utoipa::openapi::{Ref, RefOr};
use utoipa::{PartialSchema, ToSchema};

use crate::ids::MeterId;
use crate::maps::bounded_seq;
use crate::num::{Microdollars, Quantity, Timestamp, Units};
use crate::value::{InvalidValue, quote};

/// What a meter's units cost from `startsAt` on: `microdollars` for every `units` of them, as
/// vendors quote "$2.50 per million tokens". A price lasts until the meter's next one starts.
/// The request to set one, and the response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", rename_all = "camelCase", deny_unknown_fields)]
pub struct Price {
    /// The meter it prices.
    pub meter: MeterId,
    /// When it starts, in epoch milliseconds.
    pub starts_at: Timestamp,
    /// The cost of `units` of the meter's units, in micro-dollars (millionths of a dollar).
    pub microdollars: Microdollars,
    /// How many units cost `microdollars`, so a unit may cost less than a micro-dollar.
    pub units: Units,
    /// Optional higher rates for large requests, such as long prompts. Each step bills every unit
    /// of a reservation whose combined quantities across `over` reach `from`. When null or omitted,
    /// all requests pay the base rate (`microdollars` per `units`).
    #[serde(default)]
    pub tiers: Option<Tiers>,
}

crate::object_only!(Price);

impl Price {
    /// The ordinary rate: what a request that reaches no step pays.
    pub fn ordinary(&self) -> Rate {
        Rate {
            microdollars: self.microdollars,
            units: self.units,
        }
    }

    /// The step a request reaches, if the price has tiers: 0 for none, so the ordinary rate, or
    /// `n` for the `n`th step. `quantity_of` is the request's quantity of a meter, or `None` for
    /// one it doesn't charge, which adds nothing.
    pub fn step_for(&self, quantity_of: impl Fn(&MeterId) -> Option<Quantity>) -> usize {
        let Some(tiers) = &self.tiers else {
            return 0;
        };
        let measure = tiers
            .over
            .as_slice()
            .iter()
            .filter_map(&quantity_of)
            .fold(0_u64, |sum, quantity| sum.saturating_add(quantity.get()));
        tiers.steps.reached(measure)
    }

    /// The rate of step `step` ([`Self::step_for`]): the ordinary rate for 0, or `None` for a
    /// step the price doesn't have.
    pub fn rate(&self, step: usize) -> Option<Rate> {
        match step.checked_sub(1) {
            None => Some(self.ordinary()),
            Some(index) => self
                .tiers
                .as_ref()
                .and_then(|tiers| tiers.steps.as_slice().get(index))
                .map(Step::rate),
        }
    }

    /// The rate a request pays: its step's, from its quantities.
    pub fn rate_for(&self, quantity_of: impl Fn(&MeterId) -> Option<Quantity>) -> Rate {
        let step = self.step_for(quantity_of);
        self.rate(step).unwrap_or_else(|| self.ordinary())
    }
}

/// An effective price for one of an organization's meters: either a custom price set by the
/// organization or a deployment-managed list price for a default meter (DESIGN.md, "Model").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EffectivePrice {
    /// The meter this price applies to.
    pub meter: MeterId,
    /// When this price takes effect, in epoch milliseconds.
    pub starts_at: Timestamp,
    /// Cost of `units` units of the meter, in micro-dollars (millionths of a dollar).
    pub microdollars: Microdollars,
    /// Number of units priced at `microdollars`, allowing fractional micro-dollar unit rates.
    pub units: Units,
    /// Optional higher rates for large requests (see [`Price::tiers`]); null if untiered.
    pub tiers: Option<Tiers>,
    /// True if this is a deployment-managed list price rather than an organization's own price.
    /// List prices can't be deleted directly; setting a custom price overrides them from its start
    /// time forward.
    pub list_price: bool,
}

impl EffectivePrice {
    /// The price, without where it came from.
    pub fn price(&self) -> Price {
        Price {
            meter: self.meter.clone(),
            starts_at: self.starts_at,
            microdollars: self.microdollars,
            units: self.units,
            tiers: self.tiers.clone(),
        }
    }
}

/// A rate: `microdollars` for every `units` of a meter's units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rate {
    /// The cost of `units` units, in micro-dollars.
    pub microdollars: Microdollars,
    /// How many units cost `microdollars`.
    pub units: Units,
}

/// The most meters a price's tiers add up.
pub const MAX_TIER_METERS: usize = 16;

/// The most steps a price's tiers have.
pub const MAX_TIER_STEPS: usize = 8;

/// Price tiers defining higher rates for large requests, such as long prompts. A reservation pays
/// the rate of the highest step whose `from` threshold is reached by its combined quantities across
/// `over` for every unit of the priced meter (or the base rate if no step is reached).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct Tiers {
    /// Meters whose quantities in a single reservation are summed to determine the active step
    /// (for example, a model's input and cache token meters). Does not need to include the priced
    /// meter itself. Must contain 1 to 16 unique meters (stored sorted by ID).
    pub over: TierMeters,
    /// Tier steps in strictly increasing `from` order (1 to 8 steps).
    pub steps: Steps,
}

crate::object_only!(Tiers);

/// The meters a price's tiers add up: 1 to [`MAX_TIER_METERS`], each once, kept in id order,
/// whatever order a request listed them in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct TierMeters(Vec<MeterId>);

impl TierMeters {
    /// The set of these meters, if there are 1 to [`MAX_TIER_METERS`] and none repeats.
    pub fn new(mut meters: Vec<MeterId>) -> Result<Self, InvalidValue> {
        if meters.is_empty() || meters.len() > MAX_TIER_METERS {
            return Err(InvalidValue::new(format!(
                "a price's tiers add up 1 to {MAX_TIER_METERS} meters, not {}",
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

impl<'de> Deserialize<'de> for TierMeters {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let meters = bounded_seq::<D, MeterId>(deserializer, MAX_TIER_METERS)?;
        Self::new(meters).map_err(de::Error::custom)
    }
}

impl PartialSchema for TierMeters {
    fn schema() -> RefOr<Schema> {
        ArrayBuilder::new()
            .items(MeterId::schema())
            .min_items(Some(1))
            .max_items(Some(MAX_TIER_METERS))
            .unique_items(true)
            .into()
    }
}

impl ToSchema for TierMeters {}

/// One tier step: when a reservation's combined total across `over` reaches `from`, every unit of
/// the priced meter costs `microdollars` per `units`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct Step {
    /// Minimum combined total across `over` at which this step applies (at least 1, so zero-usage
    /// requests use the base rate).
    pub from: Quantity,
    /// Cost of `units` units of the meter, in micro-dollars.
    pub microdollars: Microdollars,
    /// Number of units priced at `microdollars`.
    pub units: Units,
}

crate::object_only!(Step);

impl Step {
    /// The step's rate.
    pub fn rate(&self) -> Rate {
        Rate {
            microdollars: self.microdollars,
            units: self.units,
        }
    }
}

/// A price's steps: 1 to [`MAX_TIER_STEPS`], each `from` at least 1 and larger than the last.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Steps(Vec<Step>);

impl Steps {
    /// These steps, if they keep the rules above. They are not sorted: a list out of order is
    /// refused, since its order is what a reader of it expects.
    pub fn new(steps: Vec<Step>) -> Result<Self, InvalidValue> {
        if steps.is_empty() || steps.len() > MAX_TIER_STEPS {
            return Err(InvalidValue::new(format!(
                "a price has 1 to {MAX_TIER_STEPS} steps, not {}",
                steps.len()
            )));
        }
        if steps.iter().any(|step| step.from.get() == 0) {
            return Err(InvalidValue::new(
                "a step's starting threshold must be at least 1 so zero-quantity requests use the base rate",
            ));
        }
        if let Some(pair) = steps.windows(2).find(|pair| pair[0].from >= pair[1].from) {
            return Err(InvalidValue::new(format!(
                "each step must start higher than the previous one: {} follows {}",
                pair[1].from.get(),
                pair[0].from.get()
            )));
        }
        Ok(Self(steps))
    }

    /// The steps, by `from`.
    pub fn as_slice(&self) -> &[Step] {
        &self.0
    }

    /// How many steps a total of `measure` reaches: the number of the last one it reaches, or 0
    /// for none. Since each `from` is larger than the last, the steps reached are the first ones.
    pub fn reached(&self, measure: u64) -> usize {
        self.0
            .iter()
            .filter(|step| step.from.get() <= measure)
            .count()
    }
}

impl<'de> Deserialize<'de> for Steps {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let steps = bounded_seq::<D, Step>(deserializer, MAX_TIER_STEPS)?;
        Self::new(steps).map_err(de::Error::custom)
    }
}

impl PartialSchema for Steps {
    fn schema() -> RefOr<Schema> {
        ArrayBuilder::new()
            .items(RefOr::Ref(Ref::from_schema_name(Step::name())))
            .min_items(Some(1))
            .max_items(Some(MAX_TIER_STEPS))
            .into()
    }
}

impl ToSchema for Steps {
    fn schemas(schemas: &mut Vec<(String, RefOr<Schema>)>) {
        schemas.push((Step::name().into_owned(), <Step as PartialSchema>::schema()));
        <Step as ToSchema>::schemas(schemas);
    }
}
