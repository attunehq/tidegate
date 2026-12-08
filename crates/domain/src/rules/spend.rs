//! A spend report's arithmetic: where its periods are cut, and its running totals by period,
//! group, and meter.
//!
//! The ledger cuts the report's range ([`spend_parts`]), adds up each part's spend by group and
//! meter in SQL, and adds each row to [`SpendTotals`], which prices it and gives the report's
//! rows.

use std::collections::BTreeMap;

use crate::ids::MeterId;
use crate::model::{Boundaries, SpendRow};
use crate::num::Timestamp;
use crate::rules::prices::{Schedules, cost};
use crate::rules::totals::Total;

/// Where a spend report's periods are cut: at each of its boundaries, and again wherever any
/// meter's price starts between the first boundary and the last, so each part has one price per
/// meter and its spend is priced once, as a budget's is. In order, each once.
///
/// Every meter's price changes cut every meter's spend, even meters the report's filter leaves
/// out: since each part is rounded on its own, a price change on one meter can move another
/// meter's rounded cost within a period by a micro-dollar. The TypeScript ledger counted this
/// way, and the port keeps it.
pub fn spend_cuts(boundaries: &Boundaries, schedules: &Schedules) -> Vec<Timestamp> {
    let (from, to) = (boundaries.first(), boundaries.last());
    let mut cuts: Vec<Timestamp> = boundaries
        .as_slice()
        .iter()
        .copied()
        .chain(
            schedules
                .prices()
                .map(|price| price.starts_at)
                .filter(|&at| from < at && at < to),
        )
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    cuts
}

/// One part of a spend report's range, between two cuts, in the period that holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpendPart {
    /// The period that holds the part, by its place among the report's: 0 is the first.
    pub period: u32,
    /// Where the part starts.
    pub start: Timestamp,
    /// Where the next part starts.
    pub end: Timestamp,
}

/// A spend report's range cut at [`spend_cuts`], each part with the period that holds it, in
/// order. The parts are back to back and cover the range exactly.
pub fn spend_parts(boundaries: &Boundaries, schedules: &Schedules) -> Vec<SpendPart> {
    let cuts = spend_cuts(boundaries, schedules);
    // The ends of the periods, the first one's first. A part never straddles a boundary, since
    // every boundary is a cut, so the part's period is the one whose end is the first past its
    // start.
    let mut ends = boundaries.as_slice().iter().skip(1).peekable();
    let mut period = 0;
    let mut parts = Vec::with_capacity(cuts.len().saturating_sub(1));
    for pair in cuts.windows(2) {
        let &[start, end] = pair else { continue };
        while ends.next_if(|&&period_end| period_end <= start).is_some() {
            period += 1;
        }
        parts.push(SpendPart { period, start, end });
    }
    parts
}

/// The group a spend row is for: its value of each facet the report groups by, in the query's
/// order, or `None` where a reservation has none.
pub type Group = Vec<Option<String>>;

/// A spend report's running totals, by period, group, and meter, each part's spend priced at
/// its meter's price when the part starts.
#[derive(Clone, Debug)]
pub struct SpendTotals<'a> {
    schedules: &'a Schedules,
    totals: BTreeMap<(u32, Group, MeterId), Accumulated>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Accumulated {
    quantity: Total,
    cost: Total,
    unpriced: Total,
}

impl<'a> SpendTotals<'a> {
    /// No spend yet, to be priced by `schedules`: every meter's prices.
    pub fn new(schedules: &'a Schedules) -> Self {
        Self {
            schedules,
            totals: BTreeMap::new(),
        }
    }

    /// Adds `quantity` of `meter`, reserved in `part` by requests that reached `step` of its
    /// price's tiers (0 for the ordinary rate), to `group`'s spend in the part's period. It is
    /// priced, and rounded, as one amount at that step's rate in the meter's price when the part
    /// starts. Spend at a step the price doesn't have, which a report read in one snapshot never
    /// holds, is unpriced, like spend before a meter's first price.
    pub fn add(
        &mut self,
        part: &SpendPart,
        group: Group,
        meter: MeterId,
        step: usize,
        quantity: Total,
    ) {
        let rate = self
            .schedules
            .price_at(meter.as_str(), part.start.get())
            .and_then(|price| price.rate(step));
        let total = self.totals.entry((part.period, group, meter)).or_default();
        total.quantity += quantity;
        match rate {
            Some(rate) => total.cost += cost(quantity, rate),
            None => total.unpriced += quantity,
        }
    }

    /// The report's rows, by period, then group, then meter, with every number capped at
    /// 2^53 − 1.
    ///
    /// Groups compare value by value, a missing value (`None`) before any other, and strings in
    /// Rust's order (by code point; the TypeScript ledger compared UTF-16 code units, which
    /// differs only past U+FFFF).
    pub fn rows(self) -> Vec<SpendRow> {
        self.totals
            .into_iter()
            .map(|((period, group, meter), total)| SpendRow {
                group,
                period,
                meter,
                quantity: total.quantity.report(),
                microdollars: total.cost.report(),
                unpriced: total.unpriced.report(),
            })
            .collect()
    }
}
