//! Pricing a budget's state. A budget in units: its limit at the meter's price now, and each
//! split's spend in its current window, each reservation at its meter's price when it was made. A
//! budget in micro-dollars: its spend as kept, already priced.
//!
//! The ledger finds the window ([`crate::rules::windows::window_at`]), cuts it where the meter's
//! price changes ([`crate::rules::prices::Schedule::periods`]), and reads the spend of the splits
//! an answer shows ([`MAX_SPLITS`]) and of all of them together, in the window and, for a window
//! its price cuts, in each part. It prices each with [`Priced`].

use crate::model::Price;
use crate::num::Quantity;
use crate::rules::prices::cost;
use crate::rules::totals::Total;

/// The most splits one answer shows, over all the budgets in it, unless it has more budgets than
/// that. A budget may split by a label with many values, so an answer lists only those that spent
/// the most. A thousand is more than a person reads, and enough for most organizations to see
/// every split they have; each is at most about 4 KB (4 labels of 256 characters), so they stay
/// under about 4 MB.
///
/// An answer takes each budget's highest-spending split, then each one's second, and so on, until
/// it has this many. So it leaves none out while they all fit, and shares the room equally among
/// the budgets that have more. It always has every budget's first, however many budgets there are,
/// since that split is how near the budget is to refusing something.
pub const MAX_SPLITS: usize = 1_000;

/// What a budget's `limit` costs at its meter's price now, as its state reports it (capped at
/// 2^53 − 1), or `None` if the meter has no price now. A price with tiers prices it at its
/// ordinary rate, since the limit is no one request's.
pub fn limit_microdollars(limit: Quantity, price: Option<&Price>) -> Option<u64> {
    price.map(|price| cost(Total::from(limit), price.ordinary()).report())
}

/// What some spend in a budget's window cost: one split's, or every split's together. It adds up
/// over the parts the window is cut into where its meter's price changes, and in each part over
/// the steps of that price's tiers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Priced {
    /// What the part with a price cost, each part's exact total at each step priced once and
    /// rounded half up.
    pub microdollars: Total,
    /// The units spent where the meter had no price, or at a step its price doesn't have.
    pub unpriced: Total,
}

impl Priced {
    /// Spend of a budget in micro-dollars, which is micro-dollars already: each line was priced
    /// when it was charged, so nothing is unpriced.
    pub fn microdollars(spent: Total) -> Self {
        Self {
            microdollars: spent,
            unpriced: Total::ZERO,
        }
    }

    /// Spend at one price for the whole window, one without tiers: all at its ordinary rate.
    pub fn whole_window(spent: Total, price: Option<&Price>) -> Self {
        let mut priced = Self::default();
        priced.add(spent, price, 0);
        priced
    }

    /// Adds what was spent in one part of the window at one step of its price's tiers
    /// ([`Price::step_for`]; 0 for the ordinary rate).
    pub fn add(&mut self, spent: Total, price: Option<&Price>, step: usize) {
        match price.and_then(|price| price.rate(step)) {
            Some(rate) => self.microdollars += cost(spent, rate),
            None => self.unpriced += spent,
        }
    }
}
