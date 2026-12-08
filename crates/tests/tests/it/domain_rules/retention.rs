//! The floor every retention cutoff is held to: the earliest moment any time zone's previous
//! calendar month starts, checked against `jiff`'s own calendar in every offset from UTC-12 to
//! UTC+14.

use jiff::ToSpan;
use jiff::civil::Time;
use jiff::tz::Offset;
use tidegate_domain::rules::retention::floored;

use super::{HOUR, at, iso, utc};

/// Far enough ahead that the floor, not the cutoff, decides.
const LATE: i64 = 4_000_000_000_000;

fn floor(now: &str) -> String {
    iso(floored(at(LATE), at(utc(now))).get())
}

/// Where the previous calendar month starts at `now`, in the zone `quarters` quarter-hours from
/// UTC.
fn previous_month_in(now: i64, quarters: i32) -> i64 {
    let offset = Offset::from_seconds(quarters * 15 * 60).unwrap();
    let local = offset.to_datetime(jiff::Timestamp::from_millisecond(now).unwrap());
    let start = local
        .date()
        .first_of_month()
        .checked_sub(1.month())
        .unwrap()
        .to_datetime(Time::midnight());
    offset.to_timestamp(start).unwrap().as_millisecond()
}

#[test]
fn mid_month_it_is_fourteen_hours_before_the_previous_utc_month() {
    assert_eq!(floor("2026-12-15T12:00Z"), iso(utc("2026-10-31T10:00Z")));
    assert_eq!(floor("2027-01-15T12:00Z"), iso(utc("2026-11-30T10:00Z")));
}

#[test]
fn while_utc_minus_twelve_is_still_in_the_month_before_it_reaches_back_a_month_more() {
    assert_eq!(floor("2026-12-01T05:00Z"), iso(utc("2026-09-30T10:00Z")));
    assert_eq!(floor("2026-12-01T12:00Z"), iso(utc("2026-10-31T10:00Z")));
}

#[test]
fn an_earlier_cutoff_is_kept() {
    let cutoff = at(utc("2026-06-01T00:00Z"));
    assert_eq!(floored(cutoff, at(utc("2026-12-15T12:00Z"))), cutoff);
}

#[test]
fn every_zones_last_month_starts_at_or_after_it_and_the_utc_one_is_never_earlier() {
    // Every six hours and a quarter for two years, so each hour of the day and each month's
    // turn comes up, against every quarter-hour offset.
    let start = utc("2026-01-01T00:00Z");
    for step in 0..(2 * 366 * 4) {
        let now = start + step * (6 * HOUR + HOUR / 4);
        let floor = floored(at(LATE), at(now)).get();
        for quarters in (-12 * 4)..=(14 * 4) {
            let zone = previous_month_in(now, quarters);
            assert!(
                floor <= zone,
                "at {}, UTC{:+}m's last month starts at {} before the floor {}",
                iso(now),
                quarters * 15,
                iso(zone),
                iso(floor)
            );
        }
        assert!(floor <= previous_month_in(now, 0));
        assert!(previous_month_in(now, 0) - floor <= 31 * 24 * HOUR + 14 * HOUR);
    }
}
