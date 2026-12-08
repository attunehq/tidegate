//! Maps and lists whose entries and sizes are checked: labels, quantities, label filters, splits,
//! split keys. Each is an ordered map (`BTreeMap`) or a list behind a private field, decoded
//! through its rules: an invalid key, value, or count fails decoding with a message naming it.
//! (Invalid keys are refused, not dropped as the TypeScript server did.)

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::marker::PhantomData;

use serde::de::{self, DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::openapi::RefOr;
use utoipa::openapi::schema::{AdditionalProperties, ArrayBuilder, ObjectBuilder, Schema, Type};
use utoipa::{PartialSchema, ToSchema};

use crate::ids::{LabelKey, LabelValue, MeterId};
use crate::num::Quantity;
use crate::value::{InvalidValue, quote};

/// The most labels one reservation carries, and so the most label keys a filter or a grouping
/// names.
pub const MAX_LABELS: usize = 16;

/// The most meters one reservation charges.
pub const MAX_QUANTITIES: usize = 16;

/// The most label keys a budget counts apart.
pub const MAX_SPLIT_KEYS: usize = 4;

/// The most values one facet of a spend filter lists.
pub const MAX_FILTER_VALUES: usize = 100;

/// Decodes a map whose keys are parsed with `parse_key`, refusing an invalid key (naming it), a
/// key given twice, and a count outside `min..=max`. `noun` names the map's keys in messages.
fn deserialize_map<'de, D, K, V>(
    deserializer: D,
    parse_key: fn(&str) -> Result<K, InvalidValue>,
    noun: &'static str,
    min: usize,
    max: usize,
) -> Result<BTreeMap<K, V>, D::Error>
where
    D: Deserializer<'de>,
    K: Ord,
    V: DeserializeOwned,
{
    struct Entries<K, V> {
        parse_key: fn(&str) -> Result<K, InvalidValue>,
        noun: &'static str,
        min: usize,
        max: usize,
        _marker: PhantomData<fn() -> V>,
    }

    impl<'de, K: Ord, V: DeserializeOwned> Visitor<'de> for Entries<K, V> {
        type Value = BTreeMap<K, V>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "an object of {} to {} entries", self.min, self.max)
        }

        fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
            let mut entries = BTreeMap::new();
            while let Some(raw) = access.next_key::<String>()? {
                // Refuse as soon as one entry too many arrives, rather than reading the rest.
                if entries.len() == self.max {
                    return Err(de::Error::custom(format_args!(
                        "more than {} {} given; at most {} are allowed",
                        self.max, self.noun, self.max
                    )));
                }
                let key = (self.parse_key)(&raw).map_err(|invalid| {
                    de::Error::custom(format_args!("key {}: {invalid}", quote(&raw)))
                })?;
                if entries.contains_key(&key) {
                    return Err(de::Error::custom(format_args!(
                        "key {} appears more than once",
                        quote(&raw)
                    )));
                }
                let value = access.next_value::<V>()?;
                entries.insert(key, value);
            }
            // Only the lower bound is left to check: the loop refused too many.
            check_count(entries.len(), self.min, self.max, self.noun).map_err(de::Error::custom)?;
            Ok(entries)
        }
    }

    deserializer.deserialize_map(Entries {
        parse_key,
        noun,
        min,
        max,
        _marker: PhantomData,
    })
}

/// Refuses a count outside `min..=max`, naming what is counted.
fn check_count(count: usize, min: usize, max: usize, noun: &str) -> Result<(), InvalidValue> {
    if (min..=max).contains(&count) {
        Ok(())
    } else if min == 0 {
        Err(InvalidValue::new(format!(
            "{count} {noun} given; at most {max} are allowed"
        )))
    } else {
        Err(InvalidValue::new(format!(
            "{count} {noun} given; {min} to {max} are allowed"
        )))
    }
}

fn map_schema(values: impl Into<RefOr<Schema>>, min: usize, max: usize) -> RefOr<Schema> {
    ObjectBuilder::new()
        .schema_type(Type::Object)
        .additional_properties(Some(AdditionalProperties::RefOr(values.into())))
        .min_properties((min > 0).then_some(min))
        .max_properties(Some(max))
        .into()
}

/// Labels on a reservation, such as `member` or `job`, that budgets can match: at most 16, each
/// a label key and a value of 1 to 256 characters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Labels(BTreeMap<LabelKey, LabelValue>);

impl Labels {
    /// The labels, if there are at most [`MAX_LABELS`].
    pub fn new(labels: BTreeMap<LabelKey, LabelValue>) -> Result<Self, InvalidValue> {
        check_count(labels.len(), 0, MAX_LABELS, "labels")?;
        Ok(Self(labels))
    }

    /// The value of the label with this key, if there is one.
    pub fn get(&self, key: &str) -> Option<&LabelValue> {
        self.0.get(key)
    }

    /// The labels, by key.
    pub fn as_map(&self) -> &BTreeMap<LabelKey, LabelValue> {
        &self.0
    }

    /// The labels, in key order.
    pub fn iter(&self) -> impl Iterator<Item = (&LabelKey, &LabelValue)> {
        self.0.iter()
    }

    /// How many labels there are.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<'de> Deserialize<'de> for Labels {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_map(deserializer, LabelKey::parse, "labels", 0, MAX_LABELS).map(Self)
    }
}

impl PartialSchema for Labels {
    fn schema() -> RefOr<Schema> {
        map_schema(LabelValue::schema(), 0, MAX_LABELS)
    }
}

impl ToSchema for Labels {}

/// Quantities by meter: what one reservation charges each meter, 1 to 16 of them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Quantities(BTreeMap<MeterId, Quantity>);

impl Quantities {
    /// The quantities, if there are 1 to [`MAX_QUANTITIES`].
    pub fn new(quantities: BTreeMap<MeterId, Quantity>) -> Result<Self, InvalidValue> {
        check_count(quantities.len(), 1, MAX_QUANTITIES, "quantities")?;
        Ok(Self(quantities))
    }

    /// The quantity for this meter, if it is charged.
    pub fn get(&self, meter: &str) -> Option<Quantity> {
        self.0.get(meter).copied()
    }

    /// The quantities, by meter.
    pub fn as_map(&self) -> &BTreeMap<MeterId, Quantity> {
        &self.0
    }

    /// The quantities, in meter order.
    pub fn iter(&self) -> impl Iterator<Item = (&MeterId, Quantity)> {
        self.0.iter().map(|(meter, quantity)| (meter, *quantity))
    }

    /// How many meters are charged: at least one.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Always false: there is at least one quantity. (Clippy asks for it beside `len`.)
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<'de> Deserialize<'de> for Quantities {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_map(
            deserializer,
            MeterId::parse,
            "quantities",
            1,
            MAX_QUANTITIES,
        )
        .map(Self)
    }
}

impl PartialSchema for Quantities {
    fn schema() -> RefOr<Schema> {
        map_schema(Quantity::schema(), 1, MAX_QUANTITIES)
    }
}

impl ToSchema for Quantities {}

/// The values of a budget's split labels, by key: which part of the budget a reservation counts
/// in. Empty for a budget that does not split. Serialized as a JSON object; stored as `jsonb`.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct Split(BTreeMap<LabelKey, LabelValue>);

impl Split {
    /// The split with these values, if there are at most [`MAX_SPLIT_KEYS`].
    pub fn new(values: BTreeMap<LabelKey, LabelValue>) -> Result<Self, InvalidValue> {
        check_count(values.len(), 0, MAX_SPLIT_KEYS, "split values")?;
        Ok(Self(values))
    }

    /// The split of a budget that does not split.
    pub fn empty() -> Self {
        Self::default()
    }

    /// The split of `keys` whose values `value_of` gives, or `None` if it gives none for one of
    /// them. `keys` holds at most [`MAX_SPLIT_KEYS`], each once, so the split is within its
    /// bound without a check.
    pub(crate) fn of_keys<'a>(
        keys: &SplitKeys,
        value_of: impl Fn(&LabelKey) -> Option<&'a LabelValue>,
    ) -> Option<Self> {
        keys.as_slice()
            .iter()
            .map(|key| value_of(key).map(|value| (key.clone(), value.clone())))
            .collect::<Option<BTreeMap<_, _>>>()
            .map(Self)
    }

    /// The values, by key.
    pub fn as_map(&self) -> &BTreeMap<LabelKey, LabelValue> {
        &self.0
    }

    /// The values, in key order.
    pub fn iter(&self) -> impl Iterator<Item = (&LabelKey, &LabelValue)> {
        self.0.iter()
    }
}

impl<'de> Deserialize<'de> for Split {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_map(
            deserializer,
            LabelKey::parse,
            "split values",
            0,
            MAX_SPLIT_KEYS,
        )
        .map(Self)
    }
}

impl PartialSchema for Split {
    fn schema() -> RefOr<Schema> {
        map_schema(LabelValue::schema(), 0, MAX_SPLIT_KEYS)
    }
}

impl ToSchema for Split {}

/// Label keys whose values a budget counts apart, such as `member` for a cap per member: at
/// most 4, each once. Their order is part of the budget's definition.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct SplitKeys(Vec<LabelKey>);

impl SplitKeys {
    /// The keys, if there are at most [`MAX_SPLIT_KEYS`] and none repeats.
    pub fn new(keys: Vec<LabelKey>) -> Result<Self, InvalidValue> {
        check_count(keys.len(), 0, MAX_SPLIT_KEYS, "split keys")?;
        let mut seen = BTreeSet::new();
        for key in &keys {
            if !seen.insert(key) {
                return Err(InvalidValue::new(format!(
                    "split key {} appears more than once",
                    quote(key.as_str())
                )));
            }
        }
        Ok(Self(keys))
    }

    /// The keys, in the budget's order.
    pub fn as_slice(&self) -> &[LabelKey] {
        &self.0
    }
}

impl<'de> Deserialize<'de> for SplitKeys {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let keys = bounded_seq::<D, LabelKey>(deserializer, MAX_SPLIT_KEYS)?;
        Self::new(keys).map_err(de::Error::custom)
    }
}

impl PartialSchema for SplitKeys {
    fn schema() -> RefOr<Schema> {
        ArrayBuilder::new()
            .items(LabelKey::schema())
            .max_items(Some(MAX_SPLIT_KEYS))
            .unique_items(true)
            .into()
    }
}

impl ToSchema for SplitKeys {}

/// The values one facet of a spend filter lists: 1 to 100 of them. Each value narrows the report
/// to reservations with one of them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct FilterValues<T>(Vec<T>);

impl<T> FilterValues<T> {
    /// The values, if there are 1 to [`MAX_FILTER_VALUES`].
    pub fn new(values: Vec<T>) -> Result<Self, InvalidValue> {
        check_count(values.len(), 1, MAX_FILTER_VALUES, "values")?;
        Ok(Self(values))
    }

    /// The values, as given.
    pub fn as_slice(&self) -> &[T] {
        &self.0
    }
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for FilterValues<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let values = bounded_seq::<D, T>(deserializer, MAX_FILTER_VALUES)?;
        Self::new(values).map_err(de::Error::custom)
    }
}

impl<T: ToSchema> PartialSchema for FilterValues<T> {
    fn schema() -> RefOr<Schema> {
        ArrayBuilder::new()
            .items(T::schema())
            .min_items(Some(1))
            .max_items(Some(MAX_FILTER_VALUES))
            .into()
    }
}

impl<T: ToSchema> ToSchema for FilterValues<T> {}

/// A spend filter's labels: for each of at most 16 label keys, the values a reservation's label
/// may have to be counted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct LabelFilter(BTreeMap<LabelKey, FilterValues<LabelValue>>);

impl LabelFilter {
    /// The filter, if it names at most [`MAX_LABELS`] keys.
    pub fn new(labels: BTreeMap<LabelKey, FilterValues<LabelValue>>) -> Result<Self, InvalidValue> {
        check_count(labels.len(), 0, MAX_LABELS, "label keys")?;
        Ok(Self(labels))
    }

    /// The values each key may have, by key.
    pub fn as_map(&self) -> &BTreeMap<LabelKey, FilterValues<LabelValue>> {
        &self.0
    }

    /// The keys and their values, in key order.
    pub fn iter(&self) -> impl Iterator<Item = (&LabelKey, &[LabelValue])> {
        self.0.iter().map(|(key, values)| (key, values.as_slice()))
    }
}

impl<'de> Deserialize<'de> for LabelFilter {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_map(deserializer, LabelKey::parse, "label keys", 0, MAX_LABELS).map(Self)
    }
}

impl PartialSchema for LabelFilter {
    fn schema() -> RefOr<Schema> {
        map_schema(FilterValues::<LabelValue>::schema(), 0, MAX_LABELS)
    }
}

impl ToSchema for LabelFilter {}

/// Decodes a list of at most `max` items, refusing a longer one as soon as it passes `max`, so a
/// huge list costs no more than `max` items to refuse.
pub(crate) fn bounded_seq<'de, D, T>(deserializer: D, max: usize) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    struct Items<T> {
        max: usize,
        _marker: PhantomData<fn() -> T>,
    }

    impl<'de, T: DeserializeOwned> Visitor<'de> for Items<T> {
        type Value = Vec<T>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "a list of at most {} items", self.max)
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut access: A) -> Result<Vec<T>, A::Error> {
            let mut items = Vec::new();
            while let Some(item) = access.next_element::<T>()? {
                if items.len() == self.max {
                    return Err(de::Error::custom(format_args!(
                        "more than {} items given",
                        self.max
                    )));
                }
                items.push(item);
            }
            Ok(items)
        }
    }

    deserializer.deserialize_seq(Items {
        max,
        _marker: PhantomData,
    })
}
