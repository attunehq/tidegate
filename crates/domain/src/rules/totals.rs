//! Exact totals of quantities and costs, and how they are reported.
//!
//! A total is a sum from SQL (a `bigint` column, or a `numeric` `sum`), or a cost computed from
//! one, so it may pass 2^64. Every total the ledger reports is capped at 2^53 − 1
//! ([`Total::report`]), since the web app reads it as a JavaScript number. A [`Total`] holds a
//! `u128` and saturates rather than wrapping: a total that saturates is past 2^74 (see
//! [`crate::rules::prices::cost`]), far beyond the cap, so saturating never changes a reported
//! number, and the arithmetic needs no error path.

use std::fmt;
use std::ops::{Add, AddAssign};

use crate::num::{MAX_SAFE, Quantity};
use crate::value::{InvalidValue, quote};

/// An exact total of a meter's units or of micro-dollars, saturating at `u128::MAX`.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Total(u128);

impl Total {
    /// Nothing.
    pub const ZERO: Self = Self(0);

    /// A total as Postgres writes a `numeric` or `bigint` as text: decimal digits only (a sum of
    /// `bigint`s has no sign, fraction, or exponent). A total past `u128::MAX` saturates.
    pub fn parse(text: &str) -> Result<Self, InvalidValue> {
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(InvalidValue::new(format!(
                "{} is not a total: use decimal digits only",
                quote(text)
            )));
        }
        let total = text.bytes().fold(0_u128, |total, digit| {
            total
                .saturating_mul(10)
                .saturating_add(u128::from(digit - b'0'))
        });
        Ok(Self(total))
    }

    /// The total as the ledger reports it: capped at 2^53 − 1, the largest integer JavaScript
    /// holds exactly.
    pub fn report(self) -> u64 {
        u64::try_from(self.0).map_or(MAX_SAFE, |total| total.min(MAX_SAFE))
    }

    /// The total as a signed integer, to subtract one from another. A total past `i128::MAX`
    /// saturates; no total the ledger subtracts comes near it (a line's cost is below 2^106).
    pub fn signed(self) -> i128 {
        i128::try_from(self.0).unwrap_or(i128::MAX)
    }

    pub(crate) fn new(total: u128) -> Self {
        Self(total)
    }

    pub(crate) fn as_u128(self) -> u128 {
        self.0
    }
}

impl From<u64> for Total {
    fn from(total: u64) -> Self {
        Self(u128::from(total))
    }
}

impl From<Quantity> for Total {
    fn from(quantity: Quantity) -> Self {
        Self::from(quantity.get())
    }
}

impl Add for Total {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self(self.0.saturating_add(other.0))
    }
}

impl AddAssign for Total {
    fn add_assign(&mut self, other: Self) {
        *self = *self + other;
    }
}

impl fmt::Debug for Total {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl fmt::Display for Total {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}
