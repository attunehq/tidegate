//! A spend report's arithmetic: its cuts, its parts' periods, and its running totals. Each
//! scenario gives the sums the ledger's SQL would read for each part.

use std::sync::Arc;

use tidegate_domain::errors::SpendReportTooLarge;
use tidegate_domain::ids::{LabelKey, MeterId};
use tidegate_domain::model::groups::Group;
use tidegate_domain::model::{Boundaries, SpendReport, SpendRow};
use tidegate_domain::num::{LATEST, MAX_SAFE, Timestamp};
use tidegate_domain::rules::prices::Schedules;
use tidegate_domain::rules::spend::{
    MAX_REPORT_BYTES, SpendPart, SpendTotals, spend_cuts, spend_parts,
};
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
        group: group.into(),
        period,
        meter: meter(meter_id).into(),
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
    let mut totals = SpendTotals::new(&schedules, MAX_REPORT_BYTES);
    totals
        .add(&parts[0], &group(&[]), meter("tokens"), 0, Total::from(90))
        .unwrap();
    totals
        .add(&parts[0], &group(&[]), meter("calls"), 0, Total::from(1))
        .unwrap();
    totals
        .add(&parts[1], &group(&[]), meter("tokens"), 0, Total::from(7))
        .unwrap();
    assert_eq!(
        totals.report(None).unwrap().rows,
        [
            row(group(&[]), 0, "calls", 1, 0, 1),
            row(group(&[]), 0, "tokens", 90, 0, 90),
            row(group(&[]), 1, "tokens", 7, 0, 7),
        ]
    );
    assert_eq!(
        SpendTotals::new(&schedules, MAX_REPORT_BYTES)
            .report(None)
            .unwrap()
            .rows,
        []
    );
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
    let mut totals = SpendTotals::new(&schedules, MAX_REPORT_BYTES);
    for (part, quantity) in parts.iter().zip([10, 5, 3]) {
        totals
            .add(part, &group(&[]), meter("tokens"), 0, Total::from(quantity))
            .unwrap();
    }
    assert_eq!(
        totals.report(None).unwrap().rows,
        [row(group(&[]), 0, "tokens", 18, 10, 10)]
    );
}

#[test]
fn another_meters_price_change_cuts_and_so_rounds_this_meters_spend_apart() {
    // Calls cost half a micro-dollar each all along; a tokens price starting mid-period cuts
    // the period, so a call in each part costs a rounded micro-dollar: 2, where one part would
    // cost 1. The TypeScript ledger counted this way, and the port keeps it.
    let schedules = Schedules::new(vec![price("calls", 0, 1, 2), price("tokens", 50, 1, 1)]);
    let parts = spend_parts(&boundaries(&[0, 100]), &schedules);
    assert_eq!(parts.len(), 2);
    let mut totals = SpendTotals::new(&schedules, MAX_REPORT_BYTES);
    for part in &parts {
        totals
            .add(part, &group(&[]), meter("calls"), 0, Total::from(1))
            .unwrap();
    }
    assert_eq!(
        totals.report(None).unwrap().rows,
        [row(group(&[]), 0, "calls", 2, 2, 0)]
    );
}

#[test]
fn rows_are_ordered_by_period_then_group_with_missing_values_first_then_meter() {
    let schedules = Schedules::default();
    let parts = spend_parts(&boundaries(&[0, 10, 20]), &schedules);
    let mut totals = SpendTotals::new(&schedules, MAX_REPORT_BYTES);
    let add = |totals: &mut SpendTotals<'_>,
               period: usize,
               values: &[Option<&str>],
               id: &str,
               quantity: u64| {
        totals
            .add(
                &parts[period],
                &group(values),
                meter(id),
                0,
                Total::from(quantity),
            )
            .unwrap();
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
        totals.report(None).unwrap().rows,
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
fn reported_spend_is_capped() {
    let schedules = Schedules::new(vec![price("tokens", 0, 1, 1)]);
    let parts = spend_parts(&boundaries(&[0, 10]), &schedules);
    let mut totals = SpendTotals::new(&schedules, MAX_REPORT_BYTES);
    totals
        .add(
            &parts[0],
            &group(&[]),
            meter("tokens"),
            0,
            Total::from(MAX_SAFE),
        )
        .unwrap();
    totals
        .add(&parts[0], &group(&[]), meter("tokens"), 0, Total::from(2))
        .unwrap();
    assert_eq!(
        totals.report(None).unwrap().rows,
        [row(group(&[]), 0, "tokens", MAX_SAFE, MAX_SAFE, 0)]
    );
}

#[test]
fn a_report_takes_its_json_and_a_little_for_each_group_value_and_label_key() {
    // Two periods and two meters of two groups, one with every kind of character JSON escapes, with
    // numbers of any length.
    let schedules = Schedules::new(vec![price("tokens", 0, 7, 1)]);
    let parts = spend_parts(&boundaries(&[0, 10, 20]), &schedules);
    let groups = [
        group(&[
            Some("é\u{1f980}\"\\/\n\r\t\u{8}\u{c}\u{1}\u{1f}\u{7f}"),
            None,
        ]),
        group(&[Some(""), Some("plain")]),
    ];
    let report = |most: usize| -> Result<SpendReport, SpendReportTooLarge> {
        let mut totals = SpendTotals::new(&schedules, most);
        for part in &parts {
            for group in &groups {
                for (id, quantity) in [("tokens", MAX_SAFE), ("calls", 12_345), ("calls", 0)] {
                    totals.add(part, group, meter(id), 0, Total::from(quantity))?;
                }
            }
        }
        for key in ["customer", "job"] {
            totals.add_label_key(LabelKey::parse(key).unwrap())?;
        }
        totals.report(Some(at(LATEST)))
    };
    let whole = report(MAX_REPORT_BYTES).unwrap();
    assert_eq!(whole.rows.len(), 8);

    // Its groups' four values count for 64 bytes each besides its JSON, and its two label keys for
    // 256; and a comma is counted after every row and key, though neither list's last has one.
    let takes = serde_json::to_vec(&whole).unwrap().len() + 64 * 4 + 256 * 2 + 2;

    assert_eq!(report(takes), Ok(whole));
    assert_eq!(
        report(takes - 1),
        Err(SpendReportTooLarge {
            max_bytes: takes - 1
        })
    );
}

#[test]
fn a_reports_rows_share_their_meters() {
    let schedules = Schedules::default();
    let parts = spend_parts(&boundaries(&[0, 10, 20]), &schedules);
    let mut totals = SpendTotals::new(&schedules, MAX_REPORT_BYTES);
    for part in &parts {
        totals
            .add(part, &group(&[Some("a")]), meter("m"), 0, Total::from(1))
            .unwrap();
    }
    let rows = totals.report(None).unwrap().rows;
    let [first, second] = &*rows else {
        panic!("a row for each period, but there are {rows:?}")
    };
    assert!(Arc::ptr_eq(&first.meter, &second.meter));
}

/// Their texts, one after another, are the same.
#[test]
fn groups_whose_values_run_together_alike_stay_apart() {
    let schedules = Schedules::default();
    let parts = spend_parts(&boundaries(&[0, 10]), &schedules);
    let mut totals = SpendTotals::new(&schedules, MAX_REPORT_BYTES);
    let groups = [
        [None, Some("abc")],
        [Some(""), Some("abc")],
        [Some("a"), Some("bc")],
        [Some("ab"), Some("c")],
        [Some("abc"), None],
        [Some("abc"), Some("")],
    ];
    for (values, quantity) in groups.iter().rev().zip([6, 5, 4, 3, 2, 1]) {
        totals
            .add(
                &parts[0],
                &group(values),
                meter("m"),
                0,
                Total::from(quantity),
            )
            .unwrap();
    }
    let rows = totals.report(None).unwrap().rows;
    let expected = groups.iter().zip([1, 2, 3, 4, 5, 6]);
    assert_eq!(
        rows,
        expected
            .map(|(values, quantity)| row(group(values), 0, "m", quantity, 0, quantity))
            .collect::<Vec<_>>()
    );
}

/// The largest report the Spend page asks an organization of 600 customers for, by default: three
/// months by day, on three meters.
#[test]
fn a_report_holds_three_months_by_day_of_hundreds_of_customers() {
    const DAYS: i64 = 92;
    let schedules = Schedules::default();
    let days: Vec<_> = (0..=DAYS).map(|day| october() + day * 24 * HOUR).collect();
    let parts = spend_parts(&boundaries(&days), &schedules);
    let mut totals = SpendTotals::new(&schedules, MAX_REPORT_BYTES);
    for part in &parts {
        for customer in 0..600 {
            // As long as a UUID.
            let customer = group(&[Some(&format!("customer-{customer:027}"))]);
            for id in ["claude.input", "claude.cached", "claude.output"] {
                let quantity = Total::from(1_234_567);
                totals.add(part, &customer, meter(id), 0, quantity).unwrap();
            }
        }
    }
    assert_eq!(totals.report(None).unwrap().rows.len(), 92 * 600 * 3);
}
