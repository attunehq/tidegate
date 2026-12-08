//! `window_at`: windows tile back to back in both directions from their anchor.

use serde::Deserialize;
use tidegate_domain::model::{Window, WindowLength};
use tidegate_domain::num::{CENTURY, DurationMs, LATEST, MonthCount};
use tidegate_domain::rules::windows::window_at;

use super::{HOUR, at, iso, utc};

fn duration(milliseconds: i64) -> WindowLength {
    WindowLength::Duration {
        milliseconds: DurationMs::new(milliseconds).unwrap(),
    }
}

fn months(count: u16) -> WindowLength {
    WindowLength::Months {
        count: MonthCount::new(count).unwrap(),
    }
}

/// The window of `length` from `anchor` that holds `moment`, as ISO times.
#[track_caller]
fn check(length: WindowLength, anchor: &str, moment: &str, expected: [&str; 2]) {
    let window = window_at(length, at(utc(anchor)), at(utc(moment)));
    assert_eq!(
        [iso(window.start), iso(window.end)],
        expected.map(|time| iso(utc(time))),
        "the {length:?} window from {anchor} holding {moment}"
    );
}

#[test]
fn duration_windows_tile_from_the_anchor_in_both_directions() {
    let six_hours = duration(6 * HOUR);
    check(
        six_hours,
        "2026-10-01T03:00Z",
        "2026-10-01T03:00Z",
        ["2026-10-01T03:00Z", "2026-10-01T09:00Z"],
    );
    check(
        six_hours,
        "2026-10-01T03:00Z",
        "2026-10-02T08:59:59.999Z",
        ["2026-10-02T03:00Z", "2026-10-02T09:00Z"],
    );
    check(
        six_hours,
        "2026-10-01T03:00Z",
        "2026-10-01T02:00Z",
        ["2026-09-30T21:00Z", "2026-10-01T03:00Z"],
    );
}

#[test]
fn duration_windows_floor_toward_the_past_before_the_anchor() {
    // Windows of 7 ms from 10: [3, 10) and [-4, 3), so the window holding 0 starts before 1970.
    let seven = duration(7);
    assert_eq!(
        window_at(seven, at(10), at(0)),
        Window { start: -4, end: 3 }
    );
    assert_eq!(
        window_at(seven, at(10), at(2)),
        Window { start: -4, end: 3 }
    );
    assert_eq!(
        window_at(seven, at(10), at(3)),
        Window { start: 3, end: 10 }
    );
}

#[test]
fn month_windows_start_on_the_anchors_day_and_time_clamped_to_the_months_last_day() {
    let month = months(1);
    check(
        month,
        "2028-01-31T12:00Z",
        "2028-02-15T00:00Z",
        ["2028-01-31T12:00Z", "2028-02-29T12:00Z"],
    );
    check(
        month,
        "2028-01-31T12:00Z",
        "2028-03-01T00:00Z",
        ["2028-02-29T12:00Z", "2028-03-31T12:00Z"],
    );
    check(
        month,
        "2027-01-31T12:00Z",
        "2027-03-31T11:59Z",
        ["2027-02-28T12:00Z", "2027-03-31T12:00Z"],
    );
    check(
        month,
        "2027-01-31T12:00Z",
        "2027-03-31T12:00Z",
        ["2027-03-31T12:00Z", "2027-04-30T12:00Z"],
    );
}

#[test]
fn each_month_window_is_counted_from_the_anchor_not_from_the_window_before() {
    let month = months(1);
    // The window January 31 starts on February 28 ends on March 31, not March 28.
    check(
        month,
        "2026-01-31T00:00Z",
        "2026-02-28T00:00Z",
        ["2026-02-28T00:00Z", "2026-03-31T00:00Z"],
    );
    check(
        month,
        "2026-01-31T00:00Z",
        "2026-03-30T23:59:59.999Z",
        ["2026-02-28T00:00Z", "2026-03-31T00:00Z"],
    );
    // Backward from a March 31 anchor too.
    check(
        month,
        "2026-03-31T00:00Z",
        "2026-02-15T00:00Z",
        ["2026-01-31T00:00Z", "2026-02-28T00:00Z"],
    );
    check(
        month,
        "2026-03-31T00:00Z",
        "2026-04-30T00:00Z",
        ["2026-04-30T00:00Z", "2026-05-31T00:00Z"],
    );
    check(
        month,
        "2026-03-31T00:00Z",
        "2026-04-29T23:00Z",
        ["2026-03-31T00:00Z", "2026-04-30T00:00Z"],
    );
    // A leap day anchor gives February 28 in common years.
    let year = months(12);
    check(
        year,
        "2024-02-29T00:00Z",
        "2025-03-01T00:00Z",
        ["2025-02-28T00:00Z", "2026-02-28T00:00Z"],
    );
    check(
        year,
        "2024-02-29T00:00Z",
        "2025-02-28T00:00Z",
        ["2025-02-28T00:00Z", "2026-02-28T00:00Z"],
    );
}

#[test]
fn month_windows_step_back_when_the_anchors_day_falls_later_in_the_month() {
    let month = months(1);
    check(
        month,
        "2026-01-20T00:00Z",
        "2026-10-05T00:00Z",
        ["2026-09-20T00:00Z", "2026-10-20T00:00Z"],
    );
    check(
        month,
        "2026-01-20T00:00Z",
        "2025-12-25T00:00Z",
        ["2025-12-20T00:00Z", "2026-01-20T00:00Z"],
    );
}

#[test]
fn several_months_per_window_count_across_years() {
    let quarter = months(3);
    check(
        quarter,
        "2026-02-01T00:00Z",
        "2027-01-31T23:59Z",
        ["2026-11-01T00:00Z", "2027-02-01T00:00Z"],
    );
    check(
        quarter,
        "2026-02-01T00:00Z",
        "2026-01-31T00:00Z",
        ["2025-11-01T00:00Z", "2026-02-01T00:00Z"],
    );
}

#[test]
fn windows_stay_exact_and_back_to_back_at_the_largest_anchor_and_lengths() {
    let century = duration(CENTURY);
    let window = window_at(century, at(LATEST), at(0));
    assert_eq!(
        window,
        Window {
            start: -2_739_139_200_001,
            end: 423_100_799_999
        }
    );
    assert_eq!(window.end - window.start, CENTURY);
    assert_eq!(window_at(century, at(LATEST), at(window.end - 1)), window);
    assert_eq!(
        window_at(century, at(LATEST), at(window.end)).start,
        window.end
    );

    // 1899-12-31T23:59:59.999Z to 1999-12-31T23:59:59.999Z.
    assert_eq!(
        window_at(months(1200), at(LATEST), at(0)),
        Window {
            start: -2_208_988_800_001,
            end: 946_684_799_999
        }
    );
    // The window holding the latest moment ends in the year 10000 (+010000-01-31T23:59:59.999Z).
    assert_eq!(
        window_at(months(1), at(LATEST), at(LATEST)),
        Window {
            start: LATEST,
            end: 253_404_979_199_999
        }
    );
}

#[test]
fn a_budget_anchored_at_its_first_reservation_starts_a_window_a_month_later() {
    // The first reservation, at 2026-10-15T08:00Z, anchors monthly windows.
    let month = months(1);
    let anchor = "2026-10-15T08:00Z";
    check(
        month,
        anchor,
        anchor,
        ["2026-10-15T08:00Z", "2026-11-15T08:00Z"],
    );
    check(
        month,
        anchor,
        "2026-11-15T07:59Z",
        ["2026-10-15T08:00Z", "2026-11-15T08:00Z"],
    );
    check(
        month,
        anchor,
        "2026-11-15T08:00Z",
        ["2026-11-15T08:00Z", "2026-12-15T08:00Z"],
    );
}

#[derive(Deserialize)]
struct Vector {
    length: WindowLength,
    anchor: i64,
    at: i64,
    start: i64,
    end: i64,
}

#[test]
fn every_window_matches_the_typescript_window_at() {
    let vectors: Vec<Vector> =
        serde_json::from_str(include_str!("../../data/rules/windows.json")).unwrap();
    assert_eq!(vectors.len(), 600);
    for vector in vectors {
        assert_eq!(
            window_at(vector.length, at(vector.anchor), at(vector.at)),
            Window {
                start: vector.start,
                end: vector.end
            },
            "the {:?} window from {} holding {}",
            vector.length,
            vector.anchor,
            vector.at
        );
    }
}
