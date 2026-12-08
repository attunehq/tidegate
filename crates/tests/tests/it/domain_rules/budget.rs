//! Pricing a budget's state: its limit now, and each split's spend in its window, each part of
//! the window at its own price. Each scenario gives the spend the ledger's SQL would read for
//! it.

use std::collections::BTreeMap;

use tidegate_domain::ids::{LabelKey, LabelValue};
use tidegate_domain::maps::Split;
use tidegate_domain::model::{BudgetSpend, Window};
use tidegate_domain::num::{MAX_SAFE, Quantity};
use tidegate_domain::rules::budget::{PartSpend, PricedPart, limit_microdollars, priced_spend};
use tidegate_domain::rules::prices::Schedule;
use tidegate_domain::rules::totals::Total;

use super::{HOUR, price, utc};

fn split(pairs: &[(&str, &str)]) -> Split {
    Split::new(
        pairs
            .iter()
            .map(|(key, value)| {
                (
                    LabelKey::parse(key).unwrap(),
                    LabelValue::parse(value).unwrap(),
                )
            })
            .collect(),
    )
    .unwrap()
}

fn spends(entries: &[(Split, u64)]) -> BTreeMap<Split, Total> {
    entries
        .iter()
        .map(|(split, quantity)| (split.clone(), Total::from(*quantity)))
        .collect()
}

fn spend(split: Split, quantity: u64, microdollars: u64, unpriced: u64) -> BudgetSpend {
    BudgetSpend {
        split,
        quantity,
        microdollars,
        unpriced,
    }
}

fn quantity(value: u64) -> Quantity {
    Quantity::new(value).unwrap()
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
    // $2 per million tokens from 10:00, then $3 from 12:00. `before` reserved 1000 at 09:00,
    // `first` 400 000 for ada at 11:00 (settled at 500 000), `second` 100 000 for grace at 12:00.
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
    let priced = |spent: [BTreeMap<Split, Total>; 3]| -> Vec<PricedPart<'_>> {
        periods
            .iter()
            .zip(spent)
            .map(|(period, spent)| PricedPart {
                price: period.price,
                spent: PartSpend::Between(at_ordinary(spent)),
            })
            .collect()
    };

    let unsplit = split(&[]);
    assert_eq!(
        priced_spend(
            &spends(&[(unsplit.clone(), 601_000)]),
            &priced([
                spends(&[(unsplit.clone(), 1000)]),
                spends(&[(unsplit.clone(), 500_000)]),
                spends(&[(unsplit.clone(), 100_000)]),
            ]),
        ),
        [spend(unsplit, 601_000, 1_300_000, 1000)]
    );

    let (ada, grace) = (split(&[("member", "ada")]), split(&[("member", "grace")]));
    assert_eq!(
        priced_spend(
            // In the order SQL might return them; the state lists splits in split order.
            &spends(&[(grace.clone(), 100_000), (ada.clone(), 500_000)]),
            &priced([
                BTreeMap::new(),
                spends(&[(ada.clone(), 500_000)]),
                spends(&[(grace.clone(), 100_000)]),
            ]),
        ),
        [
            spend(ada, 500_000, 1_000_000, 0),
            spend(grace, 100_000, 300_000, 0),
        ]
    );
}

#[test]
fn spend_before_any_price_is_unpriced_and_repriced_once_a_price_is_removed() {
    let window = october_day();
    let reserved = window.start + 9 * HOUR;
    let totals = spends(&[(split(&[]), 1000)]);

    // No price: the limit has no cost, and the spend is unpriced.
    let none = Schedule::default();
    assert_eq!(
        limit_microdollars(quantity(1000), none.price_at(reserved)),
        None
    );
    let whole = |schedule: &Schedule| -> Vec<BudgetSpend> {
        let periods = schedule.periods(window);
        let parts: Vec<PricedPart<'_>> = periods
            .iter()
            .map(|period| PricedPart {
                price: period.price,
                spent: if period.spans(window) {
                    PartSpend::WholeWindow
                } else if period.start <= reserved && reserved < period.end {
                    PartSpend::Between(at_ordinary(totals.clone()))
                } else {
                    PartSpend::Between(BTreeMap::new())
                },
            })
            .collect();
        priced_spend(&totals, &parts)
    };
    assert_eq!(whole(&none), [spend(split(&[]), 1000, 0, 1000)]);

    // 5 from midnight, then 7 from 09:00, when the reservation was made.
    let both = Schedule::new(vec![
        price("tokens", window.start, 5, 1),
        price("tokens", reserved, 7, 1),
    ]);
    assert_eq!(
        limit_microdollars(quantity(1000), both.price_at(reserved)),
        Some(7000)
    );
    assert_eq!(whole(&both), [spend(split(&[]), 1000, 7000, 0)]);

    // With the 09:00 price removed, the midnight price lasts all day.
    let first = Schedule::new(vec![price("tokens", window.start, 5, 1)]);
    assert_eq!(
        limit_microdollars(quantity(1000), first.price_at(reserved)),
        Some(5000)
    );
    assert_eq!(whole(&first), [spend(split(&[]), 1000, 5000, 0)]);
}

#[test]
fn a_parts_exact_total_is_rounded_once_not_each_reservation() {
    // Half a micro-dollar a unit. Two calls cost one micro-dollar between them, where rounding
    // each would make two; 2^53 + 1 tokens cost 2^52 + 1, reported exactly.
    let half = price("calls", 0, 1, 2);
    let whole = [PricedPart {
        price: Some(&half),
        spent: PartSpend::WholeWindow,
    }];
    assert_eq!(
        priced_spend(&spends(&[(split(&[]), 2)]), &whole),
        [spend(split(&[]), 2, 1, 0)]
    );

    let tokens = Total::parse("9007199254740993").unwrap();
    let totals = BTreeMap::from([(split(&[]), tokens)]);
    assert_eq!(
        priced_spend(&totals, &whole),
        [spend(split(&[]), MAX_SAFE, (1 << 52) + 1, 0)]
    );
}

#[test]
fn a_split_whose_spend_settled_to_nothing_is_still_listed() {
    let ada = split(&[("member", "ada")]);
    let parts = [PricedPart {
        price: None,
        spent: PartSpend::WholeWindow,
    }];
    assert_eq!(
        priced_spend(&spends(&[(ada.clone(), 0)]), &parts),
        [spend(ada, 0, 0, 0)]
    );
    assert_eq!(priced_spend(&BTreeMap::new(), &parts), []);
}

#[test]
fn every_reported_number_is_capped() {
    let huge = Total::parse(&"9".repeat(30)).unwrap();
    let totals = BTreeMap::from([(split(&[]), huge)]);
    let costly = price("tokens", 0, MAX_SAFE, 1);
    let parts = [
        PricedPart {
            price: Some(&costly),
            spent: PartSpend::WholeWindow,
        },
        PricedPart {
            price: None,
            spent: PartSpend::WholeWindow,
        },
    ];
    assert_eq!(
        priced_spend(&totals, &parts),
        [spend(split(&[]), MAX_SAFE, MAX_SAFE, MAX_SAFE)]
    );
    assert_eq!(
        limit_microdollars(Quantity::MAX, Some(&costly)),
        Some(MAX_SAFE)
    );
}

/// Each split's spend, all at the ordinary rate (step 0), as a part's spend by step holds it.
fn at_ordinary(spent: BTreeMap<Split, Total>) -> BTreeMap<Split, BTreeMap<usize, Total>> {
    spent
        .into_iter()
        .map(|(split, total)| (split, BTreeMap::from([(0, total)])))
        .collect()
}
