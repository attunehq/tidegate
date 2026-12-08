//! How long an organization keeps its spend, and from when what it keeps is whole.

use serde::Serialize;
use utoipa::ToSchema;

use crate::num::{KeepDays, Timestamp};

/// How long an organization keeps its reservations: forever, or a number of days. The
/// deployment's retention policy answers it for each organization; the community edition's reads
/// the organization's own setting, which is forever unless the operator set it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    /// Every reservation, for as long as the organization exists.
    Forever,
    /// Each reservation for this many days, and longer while a rule below keeps it
    /// ([`crate::rules::retention`]).
    Days(KeepDays),
}

/// The organization's retention, as the API reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Retention {
    /// Where the organization's spend starts being whole: every reservation made from it on is
    /// kept, and spend reports count only those. Null until a purge first runs under a retention
    /// window; from then on nothing before it is kept, whether or not there was anything to
    /// delete. It only moves forward.
    pub kept_since: Option<Timestamp>,
}

/// What a retention purge did, or in a dry run would do, for one organization.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Purged {
    /// Reservations deleted.
    pub reservations: u64,
    /// Their lines deleted.
    pub lines: u64,
    /// Their charges deleted.
    pub charges: u64,
    /// Spend rows of ended windows deleted once they had no charges left.
    pub spend_rows: u64,
    /// Denied reservations' records deleted.
    pub denials: u64,
}

impl Purged {
    /// Both counts together.
    #[must_use]
    pub fn plus(self, other: Self) -> Self {
        Self {
            reservations: self.reservations + other.reservations,
            lines: self.lines + other.lines,
            charges: self.charges + other.charges,
            spend_rows: self.spend_rows + other.spend_rows,
            denials: self.denials + other.denials,
        }
    }
}
