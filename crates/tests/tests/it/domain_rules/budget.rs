//! Pricing a budget's state: its limit now, what the spend in its window cost, each part of the
//! window at its own price, and how many splits an answer shows. Each scenario gives the spend
//! the ledger's SQL would read for it.

use tidegate_domain::model::{Price, Window};
use tidegate_domain::num::{MAX_SAFE, Quantity};
use tidegate_domain::rules::budget::{Priced, limit_microdollars};
use tidegate_domain::rules::prices::Schedule;
use tidegate_domain::rules::totals::Total;

use super::{HOUR, price, utc};

fn quantity(value: u64) -> Quantity {
    Quantity::new(value).unwrap()
}

/// What `spent` costs, each part's at its price, all at the ordinary rate, as reported.
fn cost_of<'a>(spent: impl IntoIterator<Item = (Option<&'a Price>, u64)>) -> (u64, u64) {
    let mut priced = Priced::default();
    for (price, spent) in spent {
        priced.add(Total::from(spent), price, 0);
    }
    reported(priced)
}

/// The micro-dollars and the unpriced units, as reported.
fn reported(priced: Priced) -> (u64, u64) {
    (priced.microdollars.report(), priced.unpriced.report())
}

/// The ledger's default test window: a day from October 1.
fn october_day() -> Window {
    let october = utc("2026-10-01T00:00Z");
    Window {
        start: october,
        end: october + 24 * HOUR,
    }
}

#[test]
fn each_reservation_is_priced_at_its_meters_price_when_it_was_made() {
    // $2 per million tokens from 10:00, then $3 from 12:00. 1000 were reserved at 09:00, 500,000
    // at 11:00, and 100,000 at 12:00.
    let window = october_day();
    let schedule = Schedule::new(vec![
        price("tokens", window.start + 10 * HOUR, 2_000_000, 1_000_000),
        price("tokens", window.start + 12 * HOUR, 3_000_000, 1_000_000),
    ]);
    let now = window.start + 13 * HOUR;
    assert_eq!(
        limit_microdollars(quantity(1_000_000), schedule.price_at(now)),
        Some(3_000_000)
    );

    let periods = schedule.periods(window);
    assert_eq!(periods.len(), 3);
    assert!(!periods.iter().any(|period| period.spans(window)));
    let prices = periods.iter().map(|period| period.price);
    assert_eq!(
        cost_of(prices.zip([1000, 500_000, 100_000])),
        (1_300_000, 1000)
    );
}

#[test]
fn spend_before_any_price_is_unpriced_and_repriced_once_a_price_is_removed() {
    let window = october_day();
    let reserved = window.start + 9 * HOUR;

    // No price: the limit has no cost, and the spend is unpriced.
    let none = Schedule::default();
    assert_eq!(
        limit_microdollars(quantity(1000), none.price_at(reserved)),
        None
    );
    let cost = |schedule: &Schedule| cost_of([(schedule.price_at(reserved), 1000)]);
    assert_eq!(cost(&none), (0, 1000));

    // 5 from midnight, then 7 from 09:00, when the reservation was made.
    let both = Schedule::new(vec![
        price("tokens", window.start, 5, 1),
        price("tokens", reserved, 7, 1),
    ]);
    assert_eq!(
        limit_microdollars(quantity(1000), both.price_at(reserved)),
        Some(7000)
    );
    assert_eq!(cost(&both), (7000, 0));

    // With the 09:00 price removed, the midnight price lasts all day.
    let first = Schedule::new(vec![price("tokens", window.start, 5, 1)]);
    assert_eq!(
        limit_microdollars(quantity(1000), first.price_at(reserved)),
        Some(5000)
    );
    assert_eq!(cost(&first), (5000, 0));
}

#[test]
fn a_parts_exact_total_is_rounded_once_not_each_reservation() {
    // Half a micro-dollar a unit. Two calls cost one micro-dollar between them, where rounding
    // each would make two; 2^53 + 1 tokens cost 2^52 + 1, reported exactly.
    let half = price("calls", 0, 1, 2);
    let whole = |spent| reported(Priced::whole_window(spent, Some(&half)));
    assert_eq!(whole(Total::from(2_u64)), (1, 0));
    let tokens = Total::parse("9007199254740993").unwrap();
    assert_eq!(whole(tokens), ((1 << 52) + 1, 0));
}

#[test]
fn spend_in_microdollars_is_its_own_cost() {
    assert_eq!(reported(Priced::microdollars(Total::from(7_u64))), (7, 0));
}

#[test]
fn every_reported_number_is_capped() {
    let huge = Total::parse(&"9".repeat(30)).unwrap();
    let costly = price("tokens", 0, MAX_SAFE, 1);
    let mut priced = Priced::whole_window(huge, Some(&costly));
    priced.add(huge, None, 0);
    assert_eq!(reported(priced), (MAX_SAFE, MAX_SAFE));
    assert_eq!(
        limit_microdollars(Quantity::MAX, Some(&costly)),
        Some(MAX_SAFE)
    );
}
