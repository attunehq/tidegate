//! When an organization's spend may be deleted: the cutoff a retention window gives at a moment,
//! the floor every cutoff is held to, and the moment a purge finds each budget's current window
//! at.
//!
//! Whatever cutoff a deployment's policy answers, the purge uses the earlier of it and the start
//! of the previous calendar month in every time zone, so the current and previous month always
//! stay whole wherever they are read: each UTC month's count of calls, which a deployment may bill
//! by, and "This month" and "Last month" on the Spend page, which are the viewer's own.

use crate::model::retention::Keep;
use crate::num::Timestamp;
use crate::rules::calendar::month_holding;
use crate::rules::civil::DAY_MS;

/// How long before the purge's moment it finds each budget's current window: an hour, so a window
/// that ended just now, or that a replica whose clock is behind may still charge, still keeps
/// what it counts.
pub const PIN_MARGIN_MS: i64 = 60 * 60 * 1000;

/// The moment before which `keep` lets an organization's reservations go, at `now`: its window
/// back from now, or `None` for [`Keep::Forever`]. The purge still holds it to [`floored`].
pub fn cutoff(keep: Keep, now: Timestamp) -> Option<Timestamp> {
    let Keep::Days(days) = keep else {
        return None;
    };
    let window = now.get().saturating_sub(days.as_i64() * DAY_MS).max(0);
    Some(Timestamp::try_from(window).unwrap_or(now))
}

/// How far behind UTC the furthest time zone is (UTC-12).
const FURTHEST_BEHIND_MS: i64 = 12 * 60 * 60 * 1000;

/// How far ahead of UTC the furthest time zone is (UTC+14).
const FURTHEST_AHEAD_MS: i64 = 14 * 60 * 60 * 1000;

/// `cutoff`, held to the earliest moment any time zone's previous calendar month starts at
/// `now`: the earlier of the two. That is the start of the previous month where it is earliest
/// (UTC-12), as a date, at midnight where midnight comes first (UTC+14): fourteen hours before
/// the start of the previous UTC month, or, in the twelve hours after a UTC month starts, while
/// UTC-12 is still in the month before, fourteen hours before the start of the month before that.
pub fn floored(cutoff: Timestamp, now: Timestamp) -> Timestamp {
    let behind =
        Timestamp::try_from(now.get().saturating_sub(FURTHEST_BEHIND_MS).max(0)).unwrap_or(now);
    let (this_month, _) = month_holding(behind);
    let previous = this_month.get().saturating_sub(1).max(0);
    let (previous_month, _) = month_holding(Timestamp::try_from(previous).unwrap_or(this_month));
    let earliest = previous_month
        .get()
        .saturating_sub(FURTHEST_AHEAD_MS)
        .max(0);
    cutoff.min(Timestamp::try_from(earliest).unwrap_or(previous_month))
}

/// The moment a purge at `now` finds each budget's current window at: [`PIN_MARGIN_MS`] before.
pub fn pinned_at(now: Timestamp) -> Timestamp {
    Timestamp::try_from(now.get().saturating_sub(PIN_MARGIN_MS).max(0)).unwrap_or(now)
}
