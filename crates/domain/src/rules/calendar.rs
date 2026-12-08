//! Calendar periods for spend reports, in UTC. A report takes the boundaries of its periods, so
//! the calendar is the caller's: the web app cuts periods in its reader's time zone, and the MCP
//! server cuts them here, in UTC.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::num::Timestamp;
use crate::rules::civil::{DAY_MS, Date, Moment, weekday_of_day};

/// How long each period lasts: the whole range at once, or calendar days, weeks (from Monday),
/// or months, in UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Granularity {
    /// One period: the whole range.
    Total,
    /// Calendar days.
    Day,
    /// Calendar weeks, each starting on a Monday.
    Week,
    /// Calendar months.
    Month,
}

/// A range would hold more periods than allowed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TooManyPeriods;

/// The boundaries of the periods that cover `from` up to `to`: `from`, then the start of each
/// UTC day, week, or month after the one holding `from` and before `to`, then `to`. The first
/// and last periods may be part of one.
///
/// Refused if there would be more than `most` periods. Counting stops there, so a long range at
/// a short granularity costs no more than `most`. It does not check that `to` comes after
/// `from`: the caller does, and words its own refusal.
pub fn boundaries(
    from: Timestamp,
    to: Timestamp,
    granularity: Granularity,
    most: usize,
) -> Result<Vec<Timestamp>, TooManyPeriods> {
    let next_start: fn(i64) -> i64 = match granularity {
        Granularity::Total => return Ok(vec![from, to]),
        Granularity::Day => next_day,
        Granularity::Week => next_week,
        Granularity::Month => next_month,
    };
    let mut result = vec![from];
    let mut at = next_start(from.get());
    // A start past the latest timestamp is past `to` too, so it ends the range.
    while let Ok(start) = Timestamp::try_from(at)
        && start < to
    {
        if result.len() >= most {
            return Err(TooManyPeriods);
        }
        result.push(start);
        at = next_start(at);
    }
    result.push(to);
    Ok(result)
}

/// The next UTC midnight after `at`, even if `at` is one.
fn next_day(at: i64) -> i64 {
    (at.div_euclid(DAY_MS) + 1) * DAY_MS
}

/// The first UTC Monday midnight after `at`, even if `at` is one.
fn next_week(at: i64) -> i64 {
    let day = at.div_euclid(DAY_MS);
    // From Sunday (0), the next Monday is 1 day on; from Monday, 7.
    let days = match (8 - weekday_of_day(day)) % 7 {
        0 => 7,
        days => days,
    };
    (day + days) * DAY_MS
}

/// The UTC calendar month that holds `at`: its first moment, and the next month's, which ends
/// it. In the last month a timestamp holds (December 9999), it ends at [`Timestamp::LATEST`].
pub fn month_holding(at: Timestamp) -> (Timestamp, Timestamp) {
    let month = Moment::of(at.get()).date.month_index();
    let start = Moment {
        date: Date::first_of_month(month),
        time: 0,
    }
    .epoch_ms();
    // The first of a month a timestamp is in is a timestamp too, since 1970 starts with one.
    let start = Timestamp::try_from(start).unwrap_or(at);
    let end = Timestamp::try_from(next_month(at.get())).unwrap_or(Timestamp::LATEST);
    (start, end)
}

/// The first of the next UTC month after `at`, at midnight.
fn next_month(at: i64) -> i64 {
    let month = Moment::of(at).date.month_index();
    Moment {
        date: Date::first_of_month(month + 1),
        time: 0,
    }
    .epoch_ms()
}
