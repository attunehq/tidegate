//! Bounded integers. Every integer Tidegate takes is a JSON integer (`1.0` and `1e3` are refused)
//! within its bounds, and every bound is within 2^53 − 1, because the web app reads these numbers
//! as JavaScript numbers and the tables hold them as `bigint`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use utoipa::openapi::RefOr;
use utoipa::openapi::schema::{ObjectBuilder, Schema, Type};
use utoipa::{PartialSchema, ToSchema};

use crate::value::{InvalidValue, deserialize_integer, out_of_range};

/// The largest integer JavaScript holds exactly: 2^53 − 1.
pub const MAX_SAFE: u64 = 9_007_199_254_740_991;

/// The latest moment a timestamp may name, in epoch milliseconds: the last millisecond of the
/// year 9999, so every window boundary stays an exact integer within the dates JavaScript
/// represents.
pub const LATEST: i64 = 253_402_300_799_999;

/// A century, in milliseconds (100 years of 366 days): the longest a window may last.
pub const CENTURY: i64 = 3_162_240_000_000;

/// `MAX_SAFE` as an `i64`, for the bounds below.
const MAX_SAFE_I64: i64 = MAX_SAFE.cast_signed();

/// Defines a bounded integer: a newtype over `$repr` whose value is within `$min..=$max`, decoded
/// from a JSON integer and from a decimal string (for path and query parameters).
macro_rules! bounded_integer {
    (
        $(#[$meta:meta])*
        $name:ident($repr:ty), $min:expr, $max:expr, as_i64: |$value:ident| $as_i64:expr
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name($repr);

        impl $name {
            /// The smallest value.
            pub const MIN: Self = Self($min);
            /// The largest value.
            pub const MAX: Self = Self($max);

            /// The value, if it is within the bounds.
            pub fn new(value: $repr) -> Result<Self, InvalidValue> {
                if (Self::MIN.0..=Self::MAX.0).contains(&value) {
                    Ok(Self(value))
                } else {
                    Err(out_of_range(value, Self::MIN.as_i64(), Self::MAX.as_i64()))
                }
            }

            /// The value.
            pub const fn get(self) -> $repr {
                self.0
            }

            /// The value as an `i64`, as the tables hold it. Every bound is within 2^53 − 1, so
            /// this never loses anything.
            pub fn as_i64(self) -> i64 {
                let $value = self.0;
                $as_i64
            }
        }

        impl TryFrom<i64> for $name {
            type Error = InvalidValue;

            fn try_from(value: i64) -> Result<Self, InvalidValue> {
                match <$repr>::try_from(value) {
                    Ok(repr) => Self::new(repr),
                    Err(_) => Err(out_of_range(value, Self::MIN.as_i64(), Self::MAX.as_i64())),
                }
            }
        }

        impl From<$name> for i64 {
            fn from(value: $name) -> i64 {
                value.as_i64()
            }
        }

        impl FromStr for $name {
            type Err = InvalidValue;

            /// A decimal integer, as a path or query parameter carries it: digits, with an
            /// optional minus sign. Anything else (a plus sign, a fraction, an exponent, spaces)
            /// is refused.
            fn from_str(text: &str) -> Result<Self, InvalidValue> {
                match parse_decimal(text) {
                    Some(value) => Self::try_from(value),
                    None => Err(InvalidValue::new(format!(
                        "{} is not a whole number from {} to {}",
                        crate::value::quote(text),
                        Self::MIN.as_i64(),
                        Self::MAX.as_i64()
                    ))),
                }
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Debug::fmt(&self.0, f)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0, f)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                self.0.serialize(serializer)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value =
                    deserialize_integer(deserializer, Self::MIN.as_i64(), Self::MAX.as_i64())?;
                Self::try_from(value).map_err(serde::de::Error::custom)
            }
        }

        impl PartialSchema for $name {
            fn schema() -> RefOr<Schema> {
                ObjectBuilder::new()
                    .schema_type(Type::Integer)
                    .minimum(Some(Self::MIN.as_i64()))
                    .maximum(Some(Self::MAX.as_i64()))
                    .into()
            }
        }

        impl ToSchema for $name {}
    };
}

/// A decimal integer: digits, with an optional minus sign, within `i64`. `str::parse` alone
/// would also take a leading `+`.
fn parse_decimal(text: &str) -> Option<i64> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Decodes a path or query parameter through its type's [`FromStr`], for
/// `#[serde(deserialize_with = "num::from_param")]`. Path and query decoders would otherwise
/// parse the integer themselves, and their errors name neither the value nor its bounds.
pub fn from_param<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: FromStr<Err = InvalidValue>,
{
    let text = String::deserialize(deserializer)?;
    text.parse().map_err(serde::de::Error::custom)
}

/// [`from_param`] for an optional parameter; pair it with `#[serde(default)]`, so an absent one
/// is `None`.
pub fn option_from_param<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: FromStr<Err = InvalidValue>,
{
    from_param(deserializer).map(Some)
}

bounded_integer! {
    /// A moment, in epoch milliseconds, from 1970 to the end of the year 9999 ([`LATEST`]).
    Timestamp(i64), 0, LATEST, as_i64: |value| value
}

bounded_integer! {
    /// A count of a meter's own units: tokens, credits, calls, or micro-dollars. 0 to 2^53 − 1.
    Quantity(u64), 0, MAX_SAFE, as_i64: |value| value.cast_signed()
}

bounded_integer! {
    /// An amount of money in micro-dollars (millionths of a dollar), as a price quotes it.
    /// 0 to 2^53 − 1.
    Microdollars(u64), 0, MAX_SAFE, as_i64: |value| value.cast_signed()
}

bounded_integer! {
    /// How many of a meter's units a price's micro-dollars buy, so a unit may cost less than a
    /// micro-dollar. 1 to 2^53 − 1.
    Units(u64), 1, MAX_SAFE, as_i64: |value| value.cast_signed()
}

bounded_integer! {
    /// How many calendar months a budget's window lasts: 1 to 1200 (a century).
    MonthCount(u16), 1, 1200, as_i64: |value| i64::from(value)
}

bounded_integer! {
    /// How many milliseconds a budget's window lasts: 1 to a [`CENTURY`].
    DurationMs(i64), 1, CENTURY, as_i64: |value| value
}

bounded_integer! {
    /// The percent of a budget's limit an alert fires at: 1 to 1000, so an alert can mark spend
    /// well past the limit, which a settlement above its estimate can reach.
    AlertPercent(u16), 1, 1000, as_i64: |value| i64::from(value)
}

bounded_integer! {
    /// How many days of an organization's spend to keep: 1 to 36,525 (a century).
    KeepDays(u16), 1, 36_525, as_i64: |value| i64::from(value)
}

bounded_integer! {
    /// An id GitHub gave something, such as an App's installation or an account: 1 to 2^53 − 1,
    /// which every id GitHub has issued is within.
    GitHubId(i64), 1, MAX_SAFE_I64, as_i64: |value| value
}

bounded_integer! {
    /// How many minutes a GitHub Actions job is estimated to take, when Tidegate hasn't seen it
    /// finish: 1 to 4,320 (three days, the most a self-hosted runner's job may run).
    EstimateMinutes(u16), 1, 4_320, as_i64: |value| i64::from(value)
}

bounded_integer! {
    /// Any integer JavaScript holds exactly: −(2^53 − 1) to 2^53 − 1. The history's page cursor
    /// is one.
    SafeInt(i64), -MAX_SAFE_I64, MAX_SAFE_I64, as_i64: |value| value
}

impl Timestamp {
    /// The latest moment a timestamp may name: [`LATEST`].
    pub const LATEST: Self = Self::MAX;
}

impl Quantity {
    /// No units.
    pub const ZERO: Self = Self::MIN;
}

impl EstimateMinutes {
    /// A connection's estimate until its admins set another: 10 minutes.
    pub const DEFAULT: Self = Self(10);
}

impl AlertPercent {
    /// The limit itself: 100%.
    pub const HUNDRED: Self = Self(100);
}
