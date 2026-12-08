//! A spend report's arithmetic: its cuts, its parts' periods, and its running totals. Each
//! scenario gives the sums the ledger's SQL would read for each part.

use tidegate_domain::ids::MeterId;
use tidegate_domain::model::{Boundaries, SpendRow};
use tidegate_domain::num::{MAX_SAFE, Timestamp};
use tidegate_domain::rules::prices::Schedules;
use tidegate_domain::rules::spend::{Group, SpendPart, SpendTotals, spend_cuts, spend_parts};
use tidegate_domain::rules::totals::Total;

use super::{HOUR, at, price, utc};

fn boundaries(moments: &[i64]) -> Boundaries {
    Boundaries::new(moments.iter().map(|&moment| at(moment)).collect()).unwrap()
}

fn meter(id: &str) -> MeterId {
    MeterId::parse(id).unwrap()
}

fn group(values: &[Option<&str>]) -> Group {
    values
        .iter()
        .map(|value| value.map(str::to_owned))
        .collect()
}

fn row(
    group: Group,
    period: u32,
    meter_id: &str,
    quantity: u64,
    microdollars: u64,
    unpriced: u64,
) -> SpendRow {
    SpendRow {
        group,
        period,
        meter: meter(meter_id),
        quantity,
        microdollars,
        unpriced,
    }
}

fn october() -> i64 {
    utc("2026-10-01T00:00Z")
}

#[test]
fn a_report_is_cut_at_its_boundaries_and_at_every_meters_price_changes_between_them() {
    let schedules = Schedules::new(vec![
        price("tokens", 0, 1, 1),
        price("tokens", 5, 1, 1),
        price("calls", 15, 1, 1),
        // At a boundary: one cut, not two.
        price("calls", 20, 1, 1),
        // Past the last boundary: no cut.
        price("calls", 25, 1, 1),
    ]);
    let cuts: Vec<i64> = spend_cuts(&boundaries(&[1, 10, 20]), &schedules)
        .into_iter()
        .map(Timestamp::get)
        .collect();
    assert_eq!(cuts, [1, 5, 10, 15, 20]);
}

#[test]
fn each_part_is_in_the_period_that_holds_it() {
    let schedules = Schedules::new(vec![price("tokens", 5, 1, 1), price("calls", 15, 1, 1)]);
    let part = |period, start, end| SpendPart {
        period,
        start: at(start),
        end: at(end),
    };
    assert_eq!(
        spend_parts(&boundaries(&[1, 10, 20, 30]), &schedules),
        [
            part(0, 1, 5),
            part(0, 5, 10),
            part(1, 10, 15),
            part(1, 15, 20),
            part(2, 20, 30)
        ]
    );
    assert_eq!(
        spend_parts(&boundaries(&[1, 2]), &Schedules::default()),
        [part(0, 1, 2)]
    );
}

#[test]
fn each_periods_spend_adds_up_by_meter() {
    // a {tokens 100, calls 1} at 01:00 (settled at 40 tokens), b {tokens 50} at 02:00, and
    // c {tokens 7} at 13:00, in three periods of 12 hours.
    let october = october();
    let halves = boundaries(&[
        october,
        october + 12 * HOUR,
        october + 24 * HOUR,
        october + 36 * HOUR,
    ]);
    let schedules = Schedules::default();
    let parts = spend_parts(&halves, &schedules);
    assert_eq!(parts.len(), 3);
    let mut totals = SpendTotals::new(&schedules);
    totals.add(&parts[0], group(&[]), meter("tokens"), 0, Total::from(90));
    totals.add(&parts[0], group(&[]), meter("calls"), 0, Total::from(1));
    totals.add(&parts[1], group(&[]), meter("tokens"), 0, Total::from(7));
    assert_eq!(
        totals.rows(),
        [
            row(group(&[]), 0, "calls", 1, 0, 1),
            row(group(&[]), 0, "tokens", 90, 0, 90),
            row(group(&[]), 1, "tokens", 7, 0, 7),
        ]
    );
    assert_eq!(SpendTotals::new(&schedules).rows(), []);
}

#[test]
fn each_part_is_priced_once_at_its_meters_price_when_it_starts() {
    // No price until 02:00, then 1 a token, then 3 for 2 from 06:00. 10 tokens at 01:00, 5 at
    // 03:00, and 1 and 2 at 07:00: 5 at the first price, and 3 at the second, 4.5 rounded up.
    let october = october();
    let schedules = Schedules::new(vec![
        price("tokens", october + 2 * HOUR, 1, 1),
        price("tokens", october + 6 * HOUR, 3, 2),
    ]);
    let parts = spend_parts(&boundaries(&[october, october + 12 * HOUR]), &schedules);
    assert_eq!(parts.len(), 3);
    let mut totals = SpendTotals::new(&schedules);
    for (part, quantity) in parts.iter().zip([10, 5, 3]) {
        totals.add(part, group(&[]), meter("tokens"), 0, Total::from(quantity));
    }
    assert_eq!(totals.rows(), [row(group(&[]), 0, "tokens", 18, 10, 10)]);
}

#[test]
fn another_meters_price_change_cuts_and_so_rounds_this_meters_spend_apart() {
    // Calls cost half a micro-dollar each all along; a tokens price starting mid-period cuts
    // the period, so a call in each part costs a rounded micro-dollar: 2, where one part would
    // cost 1. The TypeScript ledger counted this way, and the port keeps it.
    let schedules = Schedules::new(vec![price("calls", 0, 1, 2), price("tokens", 50, 1, 1)]);
    let parts = spend_parts(&boundaries(&[0, 100]), &schedules);
    assert_eq!(parts.len(), 2);
    let mut totals = SpendTotals::new(&schedules);
    for part in &parts {
        totals.add(part, group(&[]), meter("calls"), 0, Total::from(1));
    }
    assert_eq!(totals.rows(), [row(group(&[]), 0, "calls", 2, 2, 0)]);
}

#[test]
fn rows_are_ordered_by_period_then_group_with_missing_values_first_then_meter() {
    let schedules = Schedules::default();
    let parts = spend_parts(&boundaries(&[0, 10, 20]), &schedules);
    let mut totals = SpendTotals::new(&schedules);
    let add = |totals: &mut SpendTotals<'_>,
               period: usize,
               values: &[Option<&str>],
               id: &str,
               quantity: u64| {
        totals.add(
            &parts[period],
            group(values),
            meter(id),
            0,
            Total::from(quantity),
        );
    };
    add(&mut totals, 1, &[Some("a"), None], "tokens", 1);
    add(&mut totals, 0, &[Some("b"), Some("x")], "tokens", 2);
    add(&mut totals, 0, &[Some("a"), Some("x")], "tokens", 3);
    add(&mut totals, 0, &[Some("a"), None], "tokens", 4);
    add(&mut totals, 0, &[None, Some("x")], "tokens", 5);
    add(&mut totals, 0, &[Some("a"), Some("x")], "calls", 6);
    // More spend for the same period, group, and meter adds to its row.
    add(&mut totals, 0, &[Some("b"), Some("x")], "tokens", 10);
    assert_eq!(
        totals.rows(),
        [
            row(group(&[None, Some("x")]), 0, "tokens", 5, 0, 5),
            row(group(&[Some("a"), None]), 0, "tokens", 4, 0, 4),
            row(group(&[Some("a"), Some("x")]), 0, "calls", 6, 0, 6),
            row(group(&[Some("a"), Some("x")]), 0, "tokens", 3, 0, 3),
            row(group(&[Some("b"), Some("x")]), 0, "tokens", 12, 0, 12),
            row(group(&[Some("a"), None]), 1, "tokens", 1, 0, 1),
        ]
    );
}

#[test]
fn a_missing_label_value_groups_apart_from_the_string_null() {
    let schedules = Schedules::default();
    let parts = spend_parts(&boundaries(&[0, 10]), &schedules);
    let mut totals = SpendTotals::new(&schedules);
    totals.add(
        &parts[0],
        group(&[Some("null")]),
        meter("calls"),
        0,
        Total::from(1),
    );
    totals.add(&parts[0], group(&[None]), meter("calls"), 0, Total::from(2));
    assert_eq!(
        totals.rows(),
        [
            row(group(&[None]), 0, "calls", 2, 0, 2),
            row(group(&[Some("null")]), 0, "calls", 1, 0, 1),
        ]
    );
}

#[test]
fn group_values_order_as_rust_strings() {
    // Standardized: by code point. JavaScript compared UTF-16 code units, which put "😀"
    // (U+1F600, a surrogate pair from 0xD83D) before "｡" (U+FF61).
    let schedules = Schedules::default();
    let parts = spend_parts(&boundaries(&[0, 10]), &schedules);
    let mut totals = SpendTotals::new(&schedules);
    totals.add(
        &parts[0],
        group(&[Some("😀")]),
        meter("calls"),
        0,
        Total::from(1),
    );
    totals.add(
        &parts[0],
        group(&[Some("｡")]),
        meter("calls"),
        0,
        Total::from(2),
    );
    let order: Vec<Group> = totals.rows().into_iter().map(|row| row.group).collect();
    assert_eq!(order, [group(&[Some("｡")]), group(&[Some("😀")])]);
}

#[test]
fn reported_spend_is_capped() {
    let schedules = Schedules::new(vec![price("tokens", 0, 1, 1)]);
    let parts = spend_parts(&boundaries(&[0, 10]), &schedules);
    let mut totals = SpendTotals::new(&schedules);
    totals.add(
        &parts[0],
        group(&[]),
        meter("tokens"),
        0,
        Total::from(MAX_SAFE),
    );
    totals.add(&parts[0], group(&[]), meter("tokens"), 0, Total::from(2));
    assert_eq!(
        totals.rows(),
        [row(group(&[]), 0, "tokens", MAX_SAFE, MAX_SAFE, 0)]
    );
}
