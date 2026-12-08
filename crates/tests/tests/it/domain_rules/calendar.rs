//! UTC calendar boundaries for spend reports.

use serde::Deserialize;
use tidegate_domain::model::MAX_PERIODS;
use tidegate_domain::num::Timestamp;
use tidegate_domain::rules::calendar::{Granularity, TooManyPeriods, boundaries, month_holding};

use super::{at, iso, utc};
use crate::support::{accept, encode};

/// The boundaries from `from` to `to` (ISO times) at `granularity`, at most 400 periods, as ISO
/// times.
fn cut(from: &str, to: &str, granularity: Granularity) -> Result<Vec<String>, TooManyPeriods> {
    boundaries(at(utc(from)), at(utc(to)), granularity, MAX_PERIODS)
        .map(|cut| cut.into_iter().map(|moment| iso(moment.get())).collect())
}

#[track_caller]
fn check(from: &str, to: &str, granularity: Granularity, expected: &[&str]) {
    assert_eq!(
        cut(from, to, granularity),
        Ok(expected.iter().map(|time| iso(utc(time))).collect()),
        "{granularity:?} from {from} to {to}"
    );
}

#[test]
fn days_are_cut_at_each_utc_midnight_keeping_the_partial_first_and_last() {
    check(
        "2026-11-01T12:00Z",
        "2026-11-04T06:00Z",
        Granularity::Day,
        &[
            "2026-11-01T12:00Z",
            "2026-11-02T00:00Z",
            "2026-11-03T00:00Z",
            "2026-11-04T00:00Z",
            "2026-11-04T06:00Z",
        ],
    );
}

#[test]
fn weeks_start_on_monday() {
    // November 2, 2026 is a Monday: a range from its midnight starts on it.
    check(
        "2026-11-02T00:00Z",
        "2026-11-20T00:00Z",
        Granularity::Week,
        &[
            "2026-11-02T00:00Z",
            "2026-11-09T00:00Z",
            "2026-11-16T00:00Z",
            "2026-11-20T00:00Z",
        ],
    );
    // From a Sunday, the next day starts a week.
    check(
        "2026-11-01T00:00Z",
        "2026-11-03T00:00Z",
        Granularity::Week,
        &[
            "2026-11-01T00:00Z",
            "2026-11-02T00:00Z",
            "2026-11-03T00:00Z",
        ],
    );
    // From a Wednesday afternoon, and from the last moment of a Sunday.
    check(
        "2026-11-04T15:00Z",
        "2026-11-20T00:00Z",
        Granularity::Week,
        &[
            "2026-11-04T15:00Z",
            "2026-11-09T00:00Z",
            "2026-11-16T00:00Z",
            "2026-11-20T00:00Z",
        ],
    );
    check(
        "2026-11-08T23:59:59.999Z",
        "2026-11-10T00:00Z",
        Granularity::Week,
        &[
            "2026-11-08T23:59:59.999Z",
            "2026-11-09T00:00Z",
            "2026-11-10T00:00Z",
        ],
    );
}

#[test]
fn months_are_cut_at_each_first_across_a_years_end() {
    check(
        "2026-11-15T00:00Z",
        "2027-02-01T00:00Z",
        Granularity::Month,
        &[
            "2026-11-15T00:00Z",
            "2026-12-01T00:00Z",
            "2027-01-01T00:00Z",
            "2027-02-01T00:00Z",
        ],
    );
    check(
        "2026-01-31T05:00Z",
        "2026-04-01T00:00Z",
        Granularity::Month,
        &[
            "2026-01-31T05:00Z",
            "2026-02-01T00:00Z",
            "2026-03-01T00:00Z",
            "2026-04-01T00:00Z",
        ],
    );
}

#[test]
fn days_cross_a_leap_day_and_a_years_end() {
    let cut = cut("2027-12-31T23:00Z", "2028-03-02T00:00Z", Granularity::Day).unwrap();
    assert_eq!(cut.len(), 63);
    assert_eq!(cut[0], iso(utc("2027-12-31T23:00Z")));
    assert_eq!(cut[1], iso(utc("2028-01-01T00:00Z")));
    assert!(cut.contains(&iso(utc("2028-02-29T00:00Z"))));
    assert_eq!(cut[61], iso(utc("2028-03-01T00:00Z")));
    assert_eq!(cut[62], iso(utc("2028-03-02T00:00Z")));
}

#[test]
fn the_whole_range_is_one_period_in_total() {
    check(
        "2026-01-01T00:00Z",
        "2026-11-20T00:00Z",
        Granularity::Total,
        &["2026-01-01T00:00Z", "2026-11-20T00:00Z"],
    );
}

#[test]
fn an_empty_range_gives_its_two_equal_ends_for_the_caller_to_refuse() {
    for granularity in [Granularity::Day, Granularity::Total] {
        check(
            "2026-11-01T00:00Z",
            "2026-11-01T00:00Z",
            granularity,
            &["2026-11-01T00:00Z", "2026-11-01T00:00Z"],
        );
    }
}

#[test]
fn counting_stops_past_the_most_periods_allowed() {
    let from = at(utc("2026-01-01T00:00Z"));
    assert_eq!(
        boundaries(from, at(utc("2026-01-04T00:00Z")), Granularity::Day, 3).map(|cut| cut.len()),
        Ok(4)
    );
    assert_eq!(
        boundaries(from, at(utc("2026-01-05T00:00Z")), Granularity::Day, 3),
        Err(TooManyPeriods)
    );
    assert_eq!(
        cut("2026-01-01T00:00Z", "9999-01-01T00:00Z", Granularity::Day),
        Err(TooManyPeriods)
    );
}

#[test]
fn the_month_holding_a_moment_runs_from_its_first_to_the_next_months_in_utc() {
    let month = |time: &str| {
        let (start, end) = month_holding(at(utc(time)));
        (iso(start.get()), iso(end.get()))
    };
    let expected = |start: &str, end: &str| (iso(utc(start)), iso(utc(end)));
    assert_eq!(
        month("2026-12-03T21:00Z"),
        expected("2026-12-01T00:00Z", "2027-01-01T00:00Z")
    );
    // Its first moment is in it, and its last; the next month's first is not.
    assert_eq!(
        month("2028-02-01T00:00Z"),
        expected("2028-02-01T00:00Z", "2028-03-01T00:00Z")
    );
    assert_eq!(
        month("2028-02-29T23:59:59.999Z"),
        expected("2028-02-01T00:00Z", "2028-03-01T00:00Z")
    );
    assert_eq!(
        month("1970-01-01T00:00Z"),
        expected("1970-01-01T00:00Z", "1970-02-01T00:00Z")
    );
    // The last month a timestamp holds ends at the latest one.
    assert_eq!(
        month_holding(Timestamp::LATEST),
        (at(utc("9999-12-01T00:00Z")), Timestamp::LATEST)
    );
}

#[test]
fn a_granularity_is_named_in_lower_case() {
    assert_eq!(accept::<Granularity>(r#""week""#), Granularity::Week);
    assert_eq!(encode(&Granularity::Total), r#""total""#);
    crate::support::refuse::<Granularity>(r#""Week""#);
}

#[derive(Deserialize)]
struct Vector {
    from: i64,
    to: i64,
    granularity: Granularity,
    most: usize,
    boundaries: Option<Vec<i64>>,
}

#[test]
fn every_cut_matches_the_typescript_boundaries() {
    let vectors: Vec<Vector> =
        serde_json::from_str(include_str!("../../data/rules/calendar.json")).unwrap();
    assert_eq!(vectors.len(), 300);
    for vector in vectors {
        let cut = boundaries(
            at(vector.from),
            at(vector.to),
            vector.granularity,
            vector.most,
        )
        .ok()
        .map(|cut| cut.into_iter().map(Timestamp::get).collect::<Vec<_>>());
        assert_eq!(
            cut, vector.boundaries,
            "{:?} from {} to {}, at most {}",
            vector.granularity, vector.from, vector.to, vector.most
        );
    }
}
