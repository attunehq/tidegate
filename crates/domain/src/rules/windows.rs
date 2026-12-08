//! Budget windows: they repeat back to back in both directions from an anchor, each lasting the
//! budget's window length.

use crate::model::{Window, WindowLength};
use crate::num::Timestamp;
use crate::rules::civil::{Date, Moment, days_in_month};

/// The window that holds `at`, of the windows of `length` that repeat back to back in both
/// directions from `anchor`.
///
/// A duration window is a fixed number of milliseconds. Month windows count whole calendar
/// months from the anchor in UTC, each starting on the anchor's day and time of day clamped to
/// the month's last day: a January 31 anchor starts windows on February 28 (or 29), then March
/// 31, then April 30. Each start is counted from the anchor, never from the window before.
///
/// A window may start before 1970 or end after 9999, so its bounds are plain integers.
pub fn window_at(length: WindowLength, anchor: Timestamp, at: Timestamp) -> Window {
    let (anchor, at) = (anchor.get(), at.get());
    match length {
        WindowLength::Duration { milliseconds } => {
            let milliseconds = milliseconds.get();
            let start = anchor + (at - anchor).div_euclid(milliseconds) * milliseconds;
            Window {
                start,
                end: start + milliseconds,
            }
        }
        WindowLength::Months { count } => {
            let count = i64::from(count.get());
            let months = Moment::of(at).date.month_index() - Moment::of(anchor).date.month_index();
            // The window that starts in `at`'s month, or the last one before it. It may start
            // later in that month than `at`, and then the one before holds `at`: one step back
            // always suffices, since that one starts at least a month earlier.
            let mut index = months.div_euclid(count);
            if months_after(anchor, index * count) > at {
                index -= 1;
            }
            Window {
                start: months_after(anchor, index * count),
                end: months_after(anchor, (index + 1) * count),
            }
        }
    }
}

/// `months` calendar months after `anchor` (before it, if negative) in UTC, on the anchor's day
/// clamped to the last day of that month, at the anchor's time of day.
fn months_after(anchor: i64, months: i64) -> i64 {
    let from = Moment::of(anchor);
    let month = Date::first_of_month(from.date.month_index() + months);
    Moment {
        date: Date {
            day: from.date.day.min(days_in_month(month.year, month.month)),
            ..month
        },
        time: from.time,
    }
    .epoch_ms()
}
