//! A spend report's arithmetic: where its periods are cut, and its running totals by period,
//! group, and meter.
//!
//! The ledger cuts the report's range ([`spend_parts`]), adds up each part's spend by group and
//! meter in SQL, and adds each row to [`SpendTotals`], which prices it, bounds how large the
//! report grows, and gives it.

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use crate::errors::SpendReportTooLarge;
use crate::ids::{LabelKey, MeterId};
use crate::model::groups::{Groups, GroupsByValue, SpendGroup};
use crate::model::{Boundaries, SpendReport, SpendRow};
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

/// The most bytes a spend report takes (32 MiB): its JSON, and [`GROUP_VALUE`] and [`LABEL_KEY`].
/// The caller chooses what to group by, so a label with its own value on every reservation would
/// otherwise make as many rows as there are reservations. A day's spend of one customer on one meter
/// takes about 145, so this holds three months by day of 800 customers on three meters.
///
/// A replica makes two reports at once, each in less than twice this, and holds others until they are
/// read ([`crate::load::ANSWERS_PER_REPLICA`]): under 200 MiB in all, of the 512 MiB that
/// docs/deploy.md recommends.
pub const MAX_REPORT_BYTES: usize = 32 * 1024 * 1024;

/// The most bytes a spend report over MCP takes (2 MiB, counted as [`MAX_REPORT_BYTES`] is): three
/// months by day of 50 customers on three meters. An agent reads the whole of an answer, and this is
/// already more than a model takes in at once.
pub const MCP_REPORT_BYTES: usize = 2 * 1024 * 1024;

/// What each value of a group takes in memory besides its text, at most, once for each group: the
/// rows of a group share it.
const GROUP_VALUE: usize = 64;

/// What each label key counts for besides its text. That is several times what it takes in memory,
/// since each is a small allocation, whose memory an allocator keeps for a while after it is freed
/// ([`crate::model::groups`]). It still leaves room for tens of thousands.
const LABEL_KEY: usize = 256;

/// What JSON takes to write a report without rows or label keys, at most: its field names, and when
/// the kept spend starts.
const REPORT: usize = r#"{"rows":[],"labelKeys":[],"keptSince":253402300799999}"#.len();

/// What JSON takes to write a row but for its group's values, its meter, and its numbers' digits.
const ROW: usize =
    r#"{"group":[],"period":,"meter":,"quantity":,"microdollars":,"unpriced":},"#.len();

/// How many bytes a report takes, against the most it may.
#[derive(Clone, Copy, Debug)]
struct Size {
    bytes: usize,
    most: usize,
}

impl Size {
    fn add(&mut self, bytes: usize) -> Result<(), SpendReportTooLarge> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > self.most {
            return Err(SpendReportTooLarge {
                max_bytes: self.most,
            });
        }
        Ok(())
    }
}

/// The bytes JSON takes to write `text`: a label's value may hold any character.
fn json_bytes(text: &str) -> usize {
    let escaped = text.bytes().map(|byte| match byte {
        b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 0x08 | 0x0c => 2,
        ..b' ' => 6,
        _ => 1,
    });
    2 + escaped.sum::<usize>()
}

/// The bytes JSON takes to write a group's values, but for the brackets around them.
fn group_bytes(group: &[Option<String>]) -> usize {
    let values = group
        .iter()
        .map(|value| value.as_deref().map_or("null".len(), json_bytes));
    values.sum::<usize>() + group.len().saturating_sub(1)
}

/// How many digits JSON writes `number` with.
fn digits(number: u64) -> usize {
    number
        .checked_ilog10()
        .map_or(1, |power| usize::try_from(power).unwrap_or(usize::MAX) + 1)
}

/// A spend report's running totals, by period, group, and meter, each part's spend priced at
/// its meter's price when the part starts; and its label keys. It refuses what would make the
/// report larger than it may be.
#[derive(Clone, Debug)]
pub struct SpendTotals<'a> {
    schedules: &'a Schedules,
    totals: HashMap<Key, Accumulated>,
    groups: GroupsByValue,
    /// Each meter with a row, once, which its rows share.
    meters: BTreeSet<Arc<MeterId>>,
    label_keys: Vec<LabelKey>,
    size: Size,
}

/// What a row is of.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    period: u32,
    /// Its group's place among the report's.
    group: usize,
    meter: Arc<MeterId>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Accumulated {
    quantity: Total,
    cost: Total,
    unpriced: Total,
}

impl<'a> SpendTotals<'a> {
    /// No spend yet, to be priced by `schedules`, every meter's prices, for a report of up to
    /// `most` bytes ([`MAX_REPORT_BYTES`]).
    pub fn new(schedules: &'a Schedules, most: usize) -> Self {
        Self {
            schedules,
            totals: HashMap::new(),
            groups: GroupsByValue::default(),
            meters: BTreeSet::new(),
            label_keys: Vec::new(),
            size: Size {
                bytes: REPORT,
                most,
            },
        }
    }

    /// Adds `quantity` of `meter`, reserved in `part` by requests that reached `step` of its
    /// price's tiers (0 for the ordinary rate), to `group`'s spend in the part's period. It is
    /// priced, and rounded, as one amount at that step's rate in the meter's price when the part
    /// starts. Spend at a step the price doesn't have, which a report read in one snapshot never
    /// holds, is unpriced, like spend before a meter's first price.
    ///
    /// The report is refused as too large if this is a row more than it may hold.
    pub fn add(
        &mut self,
        part: &SpendPart,
        group: &[Option<String>],
        meter: MeterId,
        step: usize,
        quantity: Total,
    ) -> Result<(), SpendReportTooLarge> {
        let rate = self
            .schedules
            .price_at(meter.as_str(), part.start.get())
            .and_then(|price| price.rate(step));
        let (place, new) = self.groups.add(group);
        if new {
            self.size.add(group.len() * GROUP_VALUE)?;
        }
        let row = Key {
            period: part.period,
            group: place,
            meter: self.shared(meter),
        };
        let total = match self.totals.entry(row) {
            Entry::Occupied(row) => row.into_mut(),
            Entry::Vacant(row) => {
                let meter = json_bytes(row.key().meter.as_str());
                self.size.add(ROW + group_bytes(group) + meter)?;
                row.insert(Accumulated::default())
            }
        };
        total.quantity += quantity;
        match rate {
            Some(rate) => total.cost += cost(quantity, rate),
            None => total.unpriced += quantity,
        }
        Ok(())
    }

    /// `meter`, as its other rows have it.
    fn shared(&mut self, meter: MeterId) -> Arc<MeterId> {
        if let Some(same) = self.meters.get(&meter) {
            return Arc::clone(same);
        }
        let meter = Arc::new(meter);
        self.meters.insert(Arc::clone(&meter));
        meter
    }

    /// Adds a label key the reservations carry, after the ones before it. The report is refused
    /// as too large if this is one more than it may hold.
    pub fn add_label_key(&mut self, key: LabelKey) -> Result<(), SpendReportTooLarge> {
        self.size.add(json_bytes(key.as_str()) + 1 + LABEL_KEY)?;
        self.label_keys.push(key);
        Ok(())
    }

    /// The report, of spend kept from `kept_since`: its rows by period, then group, then meter,
    /// with every number capped at 2^53 − 1, and its label keys in the order they were added.
    ///
    /// Groups compare value by value, a missing value (`None`) before any other, and strings in
    /// Rust's order (by code point; the TypeScript ledger compared UTF-16 code units, which
    /// differs only past U+FFFF).
    ///
    /// The report is refused as too large if its numbers' digits, known only now, make it larger
    /// than it may be.
    pub fn report(
        mut self,
        kept_since: Option<Timestamp>,
    ) -> Result<SpendReport, SpendReportTooLarge> {
        let groups = Arc::new(self.groups.into_groups());
        let ranks = ranks(&groups);
        let mut rows = Vec::with_capacity(self.totals.len());
        for (key, total) in self.totals {
            let (quantity, microdollars, unpriced) = (
                total.quantity.report(),
                total.cost.report(),
                total.unpriced.report(),
            );
            let numbers = [u64::from(key.period), quantity, microdollars, unpriced];
            self.size.add(numbers.map(digits).iter().sum())?;
            let row = SpendRow {
                group: SpendGroup::new(&groups, key.group),
                period: key.period,
                meter: key.meter,
                quantity,
                microdollars,
                unpriced,
            };
            rows.push((ranks.get(key.group).copied(), row));
        }
        rows.sort_unstable_by(|(a_rank, a), (b_rank, b)| {
            (a.period, a_rank, &a.meter).cmp(&(b.period, b_rank, &b.meter))
        });
        Ok(SpendReport {
            rows: rows.into_iter().map(|(_, row)| row).collect(),
            label_keys: self.label_keys,
            kept_since,
        })
    }
}

/// Where each group comes among them all in order, by its place.
fn ranks(groups: &Groups) -> Vec<usize> {
    let mut in_order: Vec<usize> = (0..groups.len()).collect();
    in_order.sort_unstable_by(|&a, &b| groups.at(a).cmp(groups.at(b)));
    let mut ranks: Vec<(usize, usize)> = in_order.into_iter().zip(0..).collect();
    ranks.sort_unstable();
    ranks.into_iter().map(|(_, rank)| rank).collect()
}
