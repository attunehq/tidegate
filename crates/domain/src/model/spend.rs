//! Spend reports: what reservations spent, by period, group, and meter.

use std::fmt;
use std::sync::Arc;

use serde::de;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use utoipa::openapi::RefOr;
use utoipa::openapi::schema::{ArrayBuilder, Schema};
use utoipa::{PartialSchema, ToSchema};

use crate::ids::{AppId, EnvironmentId, LabelKey, MeterId, Vendor};
use crate::maps::{FilterValues, LabelFilter, MAX_LABELS, bounded_seq};
use crate::model::groups::SpendGroup;
use crate::model::present;
use crate::num::Timestamp;
use crate::value::InvalidValue;

/// The most periods one spend report adds up: a year by day, with room for a leap year.
pub const MAX_PERIODS: usize = 400;

/// The most facets one report groups by: the app, environment, vendor, and meter, and the label
/// keys.
const MAX_GROUP_BY: usize = 4 + MAX_LABELS;

/// Which reservations a spend report counts. Each facet given narrows it to reservations with
/// one of its values, and the facets apply together. A facet left out counts every value; a
/// facet may not be `null`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct SpendFilter {
    /// Reservations these apps' keys made; null is keys without an app.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Vec<Option<AppId>>, required = false, min_items = 1, max_items = 100)]
    pub apps: Option<FilterValues<Option<AppId>>>,
    /// Reservations made in these environments.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Vec<EnvironmentId>, required = false, min_items = 1, max_items = 100)]
    pub environments: Option<FilterValues<EnvironmentId>>,
    /// Charges to these vendors' meters.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Vec<Vendor>, required = false, min_items = 1, max_items = 100)]
    pub vendors: Option<FilterValues<Vendor>>,
    /// Charges to these meters.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Vec<MeterId>, required = false, min_items = 1, max_items = 100)]
    pub meters: Option<FilterValues<MeterId>>,
    /// Reservations carrying one of the given values of each of these label keys.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = LabelFilter, required = false)]
    pub labels: Option<LabelFilter>,
}

/// A facet a spend report groups by: each of its values is a group.
// The fieldless facets are empty struct variants (`App {}`), not unit variants: serde's
// `deny_unknown_fields` refuses extra keys only in a variant that has a field list, so
// `{"_tag":"App","x":1}` would otherwise decode. (A plain comment, so the OpenAPI description
// doesn't carry it.)
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", tag = "_tag", deny_unknown_fields)]
pub enum SpendGroupBy {
    /// The app whose key made the reservation (null for a key without one).
    App {},
    /// The environment it was made in.
    Environment {},
    /// The vendor of the meter charged.
    Vendor {},
    /// The meter charged.
    Meter {},
    /// A label's value (null for reservations without the label).
    Label {
        /// The label's key.
        key: LabelKey,
    },
}

/// Where each period of a report starts, then where the last one ends: 2 to 401 moments, each
/// after the one before. The caller chooses them, so periods can follow any calendar and time
/// zone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Boundaries {
    /// Every boundary, in order: at least two.
    all: Vec<Timestamp>,
    /// The first of `all`, kept apart so reading it needs no fallback for an empty list.
    first: Timestamp,
    /// The last of `all`, likewise.
    last: Timestamp,
}

impl Boundaries {
    /// The boundaries, if there are 2 to [`MAX_PERIODS`] + 1 and each comes after the one
    /// before.
    pub fn new(boundaries: Vec<Timestamp>) -> Result<Self, InvalidValue> {
        let wrong_count = || {
            InvalidValue::new(format!(
                "{} boundaries given; 2 to {} are allowed",
                boundaries.len(),
                MAX_PERIODS + 1
            ))
        };
        if boundaries.len() > MAX_PERIODS + 1 {
            return Err(wrong_count());
        }
        // `[first, .., last]` needs at least two elements, so this refuses too few.
        let &[first, .., last] = boundaries.as_slice() else {
            return Err(wrong_count());
        };
        for pair in boundaries.windows(2) {
            if let [before, after] = pair
                && before >= after
            {
                return Err(InvalidValue::new(format!(
                    "each boundary must come after the one before it, but {after} follows {before}"
                )));
            }
        }
        Ok(Self {
            all: boundaries,
            first,
            last,
        })
    }

    /// The boundaries, in order.
    pub fn as_slice(&self) -> &[Timestamp] {
        &self.all
    }

    /// Where the first period starts.
    pub fn first(&self) -> Timestamp {
        self.first
    }

    /// Where the last period ends.
    pub fn last(&self) -> Timestamp {
        self.last
    }

    /// How many periods they make: one fewer than the boundaries.
    pub fn periods(&self) -> usize {
        self.all.len() - 1
    }
}

impl Serialize for Boundaries {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.all.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Boundaries {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let boundaries = bounded_seq::<D, Timestamp>(deserializer, MAX_PERIODS + 1)?;
        Self::new(boundaries).map_err(de::Error::custom)
    }
}

impl PartialSchema for Boundaries {
    fn schema() -> RefOr<Schema> {
        ArrayBuilder::new()
            .items(Timestamp::schema())
            .min_items(Some(2))
            .max_items(Some(MAX_PERIODS + 1))
            .into()
    }
}

impl ToSchema for Boundaries {}

/// The facets a report keeps spend apart by, each at most once, and no more label keys than a
/// reservation carries. Empty adds everything up as one group.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct GroupBy(Vec<SpendGroupBy>);

impl GroupBy {
    /// The facets, if none repeats and at most [`MAX_LABELS`] are labels.
    pub fn new(facets: Vec<SpendGroupBy>) -> Result<Self, InvalidValue> {
        if facets.len() > MAX_GROUP_BY {
            return Err(InvalidValue::new(format!(
                "{} facets given; at most {MAX_GROUP_BY} are allowed",
                facets.len()
            )));
        }
        let labels = facets
            .iter()
            .filter(|facet| matches!(facet, SpendGroupBy::Label { .. }))
            .count();
        if labels > MAX_LABELS {
            return Err(InvalidValue::new(format!(
                "{labels} label keys given; at most {MAX_LABELS} are allowed"
            )));
        }
        for (index, facet) in facets.iter().enumerate() {
            if facets[..index].contains(facet) {
                return Err(InvalidValue::new(format!(
                    "each facet may be grouped by only once, but {} appears twice",
                    FacetName(facet)
                )));
            }
        }
        Ok(Self(facets))
    }

    /// The facets, in the query's order.
    pub fn as_slice(&self) -> &[SpendGroupBy] {
        &self.0
    }
}

/// A facet as an error message names it.
struct FacetName<'a>(&'a SpendGroupBy);

impl fmt::Display for FacetName<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            SpendGroupBy::App {} => f.write_str("App"),
            SpendGroupBy::Environment {} => f.write_str("Environment"),
            SpendGroupBy::Vendor {} => f.write_str("Vendor"),
            SpendGroupBy::Meter {} => f.write_str("Meter"),
            SpendGroupBy::Label { key } => write!(f, "Label {key:?}"),
        }
    }
}

impl<'de> Deserialize<'de> for GroupBy {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let facets = bounded_seq::<D, SpendGroupBy>(deserializer, MAX_GROUP_BY)?;
        Self::new(facets).map_err(de::Error::custom)
    }
}

impl PartialSchema for GroupBy {
    fn schema() -> RefOr<Schema> {
        ArrayBuilder::new()
            .items(SpendGroupBy::schema())
            .max_items(Some(MAX_GROUP_BY))
            .into()
    }
}

impl ToSchema for GroupBy {
    fn schemas(schemas: &mut Vec<(String, RefOr<Schema>)>) {
        schemas.push((SpendGroupBy::name().into(), SpendGroupBy::schema()));
        <SpendGroupBy as ToSchema>::schemas(schemas);
    }
}

/// A request for a spend report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", rename_all = "camelCase", deny_unknown_fields)]
pub struct SpendQuery {
    /// Where each period starts, then where the last one ends.
    pub boundaries: Boundaries,
    /// Which reservations to count. Absent counts every one; null is refused.
    #[serde(default)]
    pub filter: SpendFilter,
    /// The facets to keep spend apart by. Absent is none; null is refused.
    #[serde(default)]
    pub group_by: GroupBy,
}

/// Spend in one period, on one meter, by one group. Each reservation counts at its settled
/// quantity, or its estimate until it settles, in the period it was made in, priced at its
/// meter's price then.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct SpendRow {
    /// The group: its value of each facet the query groups by, in the query's order. Null for
    /// reservations without one: a key without an app, or no such label. Empty for a report
    /// that doesn't group.
    #[schema(value_type = Vec<Option<String>>)]
    pub group: SpendGroup,
    /// The period, by its place among the query's: 0 is the first.
    pub period: u32,
    /// The meter.
    #[schema(value_type = MeterId)]
    pub meter: Arc<MeterId>,
    /// The quantity, capped at 2^53 − 1.
    pub quantity: u64,
    /// What the priced part of `quantity` cost, capped at 2^53 − 1.
    pub microdollars: u64,
    /// The part of `quantity` reserved while its meter had no price, capped at 2^53 − 1.
    pub unpriced: u64,
}

/// A spend report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SpendReport {
    /// Every period, group, and meter with spend, by period, then group, then meter.
    pub rows: Vec<SpendRow>,
    /// The label keys on the reservations the filter counts, to group or filter by.
    pub label_keys: Vec<LabelKey>,
    /// Where the organization's kept spend starts, as the report read it: it counts only
    /// reservations made from then on, since older ones are no longer kept, and spend before it
    /// isn't zero but unknown. Null until a purge first runs under a retention window.
    pub kept_since: Option<Timestamp>,
}

crate::object_only!(SpendFilter);
crate::object_only!(SpendGroupBy);
crate::object_only!(SpendQuery);
