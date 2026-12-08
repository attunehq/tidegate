//! Prices over time: each meter's schedule of prices, the price in effect at a moment, a window
//! cut where its meter's price changes, and what a quantity costs.

use std::collections::BTreeMap;

use crate::ids::MeterId;
use crate::model::{Price, Rate, Window};
use crate::num::Quantity;
use crate::rules::totals::Total;

/// One meter's prices, by start. Each lasts until the next starts, so prices never overlap.
///
/// The prices table's key, `(tenant, meter, starts_at)`, makes starts unique; the constructor
/// sorts, so the order the rows arrive in cannot misprice anything.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Schedule(Vec<Price>);

impl Schedule {
    /// One meter's prices, sorted by start.
    pub fn new(mut prices: Vec<Price>) -> Self {
        prices.sort_by_key(|price| price.starts_at);
        Self(prices)
    }

    /// The prices, by start.
    pub fn as_slice(&self) -> &[Price] {
        &self.0
    }

    /// The price in effect at `at`: the latest that started by then (a price starting exactly
    /// at `at` is in effect), or `None` before the first.
    pub fn price_at(&self, at: i64) -> Option<&Price> {
        self.0
            .iter()
            .rev()
            .find(|price| price.starts_at.get() <= at)
    }

    /// `window` cut wherever a price starts inside it, in order, each part with the price in
    /// effect over it. Never empty; the parts are back to back and cover the window exactly. A
    /// price starting at the window's end does not cut it.
    pub fn periods(&self, window: Window) -> Vec<Period<'_>> {
        let mut result = Vec::new();
        let mut start = window.start;
        let mut price = self.price_at(window.start);
        for next in &self.0 {
            let starts_at = next.starts_at.get();
            if starts_at <= window.start {
                continue;
            }
            if starts_at >= window.end {
                break;
            }
            result.push(Period {
                start,
                end: starts_at,
                price,
            });
            start = starts_at;
            price = Some(next);
        }
        result.push(Period {
            start,
            end: window.end,
            price,
        });
        result
    }
}

/// Part of a window, with the price in effect over it, or `None` if its meter had no price
/// then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Period<'a> {
    /// Where the part starts.
    pub start: i64,
    /// Where the next part starts.
    pub end: i64,
    /// The price over it.
    pub price: Option<&'a Price>,
}

impl Period<'_> {
    /// Whether this part is the whole of `window`: its meter's price did not change inside it.
    pub fn spans(&self, window: Window) -> bool {
        self.start == window.start && self.end == window.end
    }
}

/// Every meter's [`Schedule`], by meter: a tenant's whole price list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Schedules(BTreeMap<MeterId, Schedule>);

impl Schedules {
    /// The schedules of these prices, grouped by meter.
    pub fn new(prices: Vec<Price>) -> Self {
        let mut grouped: BTreeMap<MeterId, Vec<Price>> = BTreeMap::new();
        for price in prices {
            grouped.entry(price.meter.clone()).or_default().push(price);
        }
        Self(
            grouped
                .into_iter()
                .map(|(meter, prices)| (meter, Schedule::new(prices)))
                .collect(),
        )
    }

    /// The meter's schedule, or `None` if it has no prices.
    pub fn get(&self, meter: &str) -> Option<&Schedule> {
        self.0.get(meter)
    }

    /// The price in effect for `meter` at `at`, or `None`.
    pub fn price_at(&self, meter: &str, at: i64) -> Option<&Price> {
        self.get(meter).and_then(|schedule| schedule.price_at(at))
    }

    /// Every price of every meter.
    pub fn prices(&self) -> impl Iterator<Item = &Price> {
        self.0.values().flat_map(Schedule::as_slice)
    }
}

/// What `quantity` units cost at `rate`, in micro-dollars, rounded half up, exactly:
/// `(quantity × microdollars × 2 + units) / (2 × units)` in integers, which is
/// `⌊quantity × microdollars / units + ½⌋` with no floating point.
///
/// The ledger prices each part of a window once, from that part's exact total quantity, so
/// rounding happens once per part, never per reservation.
///
/// With `microdollars` and `units` below 2^53, the numerator overflows `u128` only when
/// `quantity` is past 2^74; it then saturates, and the cost it gives is still past 2^74, so
/// the reported cost (capped at 2^53 − 1) is exactly what exact arithmetic would report.
pub fn cost(quantity: Total, rate: Rate) -> Total {
    let units = u128::from(rate.units.get());
    let microdollars = u128::from(rate.microdollars.get());
    let numerator = quantity
        .as_u128()
        .saturating_mul(microdollars)
        .saturating_mul(2)
        .saturating_add(units);
    // `units` is at least 1, so the divisor is never zero.
    Total::new(numerator / (2 * units))
}

/// What `quantity` units add to a budget in micro-dollars at `rate`: their cost rounded up to
/// the micro-dollar, `⌈quantity × microdollars / units⌉`, so the budget never counts less than
/// was spent. Each reservation line is rounded on its own, so a budget's running total can be
/// kept, and recomputed, line by line.
///
/// Exact: `quantity` and `microdollars` are below 2^53, so the product is below 2^106.
pub fn charged(quantity: Quantity, rate: Rate) -> Total {
    let units = u128::from(rate.units.get());
    let microdollars = u128::from(rate.microdollars.get());
    // `units` is at least 1, so the divisor is never zero.
    Total::new((u128::from(quantity.get()) * microdollars).div_ceil(units))
}
