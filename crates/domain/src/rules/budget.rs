//! Pricing a budget's state. A budget in units: its limit at the meter's price now, and each
//! split's spend in its current window, each reservation at its meter's price when it was made. A
//! budget in micro-dollars: its spend as kept, already priced.
//!
//! The ledger finds the window ([`crate::rules::windows::window_at`]), cuts it where the meter's
//! price changes ([`crate::rules::prices::Schedule::periods`]), reads each split's spend in the
//! window and, for a window its price cuts, in each part, then hands them to [`priced_spend`].

use std::collections::BTreeMap;

use crate::maps::Split;
use crate::model::{BudgetSpend, Price};
use crate::num::Quantity;
use crate::rules::prices::cost;
use crate::rules::totals::Total;

/// What a budget's `limit` costs at its meter's price now, as its state reports it (capped at
/// 2^53 − 1), or `None` if the meter has no price now. A price with tiers prices it at its
/// ordinary rate, since the limit is no one request's.
pub fn limit_microdollars(limit: Quantity, price: Option<&Price>) -> Option<u64> {
    price.map(|price| cost(Total::from(limit), price.ordinary()).report())
}

/// Each split's spend in the window of a budget in micro-dollars: its spend is micro-dollars
/// already, each line priced when it was charged, so `microdollars` is `quantity` and nothing is
/// unpriced. Every number is reported capped at 2^53 − 1, in split order.
pub fn microdollar_spend(totals: &BTreeMap<Split, Total>) -> Vec<BudgetSpend> {
    totals
        .iter()
        .map(|(split, &quantity)| BudgetSpend {
            split: split.clone(),
            quantity: quantity.report(),
            microdollars: quantity.report(),
            unpriced: 0,
        })
        .collect()
}

/// One part of a budget's window, with its price and the spend reserved in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PricedPart<'a> {
    /// The meter's price over the part, or `None` if it had none.
    pub price: Option<&'a Price>,
    /// The spend reserved in the part.
    pub spent: PartSpend,
}

/// The spend reserved in one part of a budget's window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PartSpend {
    /// The part is the whole window (the price did not change inside it), so its spend is the
    /// window's spend by split, as the ledger keeps it. Only for a price without tiers, whose
    /// spend is all at its ordinary rate.
    WholeWindow,
    /// Each split's spend reserved from the part's start up to its end, by the step of the
    /// price's tiers each request reached ([`Price::step_for`]; 0 for the ordinary rate). A split
    /// or step missing here spent nothing in the part.
    Between(BTreeMap<Split, BTreeMap<usize, Total>>),
}

/// Each split's spend in a budget's window, priced: `totals` is the window's spend by split, and
/// `parts` the window cut where its meter's price changes. Each part's exact total at each step
/// is priced once and rounded half up; spend in a part without a price, or at a step its price
/// doesn't have, is `unpriced`. Every number is reported capped at 2^53 − 1.
///
/// One entry for each split in `totals`, even one whose spend settled to 0, in split order: by
/// the splits' keys and values, compared as Rust strings.
pub fn priced_spend(totals: &BTreeMap<Split, Total>, parts: &[PricedPart<'_>]) -> Vec<BudgetSpend> {
    totals
        .iter()
        .map(|(split, &quantity)| {
            let mut microdollars = Total::ZERO;
            let mut unpriced = Total::ZERO;
            for part in parts {
                let by_step = match &part.spent {
                    PartSpend::WholeWindow => BTreeMap::from([(0, quantity)]),
                    PartSpend::Between(spent) => spent.get(split).cloned().unwrap_or_default(),
                };
                for (step, spent) in by_step {
                    match part.price.and_then(|price| price.rate(step)) {
                        Some(rate) => microdollars += cost(spent, rate),
                        None => unpriced += spent,
                    }
                }
            }
            BudgetSpend {
                split: split.clone(),
                quantity: quantity.report(),
                microdollars: microdollars.report(),
                unpriced: unpriced.report(),
            }
        })
        .collect()
}
