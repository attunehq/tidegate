//! Prices over time, costs rounded half up, and reported totals.

use serde::Deserialize;
use tidegate_domain::model::{Price, Window};
use tidegate_domain::num::{MAX_SAFE, Quantity};
use tidegate_domain::rules::prices::{Period, Schedule, Schedules, cost};
use tidegate_domain::rules::totals::Total;

use super::{HOUR, price};
use crate::support::{accept, encode};

/// The second day after the epoch, so a price may start before it.
const DAY: Window = Window {
    start: 24 * HOUR,
    end: 48 * HOUR,
};

#[test]
fn a_window_is_unpriced_before_its_meters_first_price() {
    assert_eq!(
        Schedule::default().periods(DAY),
        [Period {
            start: DAY.start,
            end: DAY.end,
            price: None
        }]
    );

    let later = price("tokens", 30 * HOUR, 5, 1);
    let schedule = Schedule::new(vec![later.clone()]);
    assert_eq!(
        schedule.periods(DAY),
        [
            Period {
                start: DAY.start,
                end: 30 * HOUR,
                price: None
            },
            Period {
                start: 30 * HOUR,
                end: DAY.end,
                price: Some(&later)
            },
        ]
    );
}

#[test]
fn a_window_is_cut_where_each_price_starts_and_only_there() {
    let schedule = Schedule::new(vec![
        price("tokens", 0, 1, 1),
        price("tokens", DAY.start, 2, 1),
        price("tokens", 36 * HOUR, 3, 1),
        price("tokens", DAY.end, 4, 1),
    ]);
    assert_eq!(
        schedule.periods(DAY),
        [
            Period {
                start: DAY.start,
                end: 36 * HOUR,
                price: Some(&price("tokens", DAY.start, 2, 1))
            },
            Period {
                start: 36 * HOUR,
                end: DAY.end,
                price: Some(&price("tokens", 36 * HOUR, 3, 1))
            },
        ]
    );
}

#[test]
fn a_price_is_in_effect_from_the_moment_it_starts_until_the_next_one() {
    let schedule = Schedule::new(vec![
        price("tokens", 10 * HOUR, 2, 1),
        price("tokens", 12 * HOUR, 3, 1),
    ]);
    assert_eq!(schedule.price_at(10 * HOUR - 1), None);
    assert_eq!(
        schedule.price_at(10 * HOUR),
        Some(&price("tokens", 10 * HOUR, 2, 1))
    );
    assert_eq!(
        schedule.price_at(12 * HOUR - 1),
        Some(&price("tokens", 10 * HOUR, 2, 1))
    );
    assert_eq!(
        schedule.price_at(12 * HOUR),
        Some(&price("tokens", 12 * HOUR, 3, 1))
    );
}

#[test]
fn a_schedule_orders_its_prices_whatever_order_they_arrive_in() {
    let schedule = Schedule::new(vec![
        price("tokens", 12 * HOUR, 3, 1),
        price("tokens", 0, 1, 1),
        price("tokens", 10 * HOUR, 2, 1),
    ]);
    assert_eq!(
        schedule.price_at(11 * HOUR),
        Some(&price("tokens", 10 * HOUR, 2, 1))
    );
    assert_eq!(
        schedule
            .as_slice()
            .iter()
            .map(|price| price.starts_at.get())
            .collect::<Vec<_>>(),
        [0, 10 * HOUR, 12 * HOUR]
    );
}

#[test]
fn schedules_keep_each_meters_prices_apart() {
    let schedules = Schedules::new(vec![
        price("calls", 5, 9, 1),
        price("tokens", 0, 1, 1),
        price("tokens", 10, 2, 1),
    ]);
    assert_eq!(
        schedules.price_at("tokens", 7),
        Some(&price("tokens", 0, 1, 1))
    );
    assert_eq!(
        schedules.price_at("calls", 7),
        Some(&price("calls", 5, 9, 1))
    );
    assert_eq!(schedules.price_at("calls", 4), None);
    assert_eq!(schedules.price_at("maps", 7), None);
}

/// What `quantity` costs at `microdollars` for every `units`.
#[track_caller]
fn check_cost(quantity: u128, microdollars: u64, units: u64, expected: u128) {
    let total = cost(
        Total::parse(&quantity.to_string()).unwrap(),
        price("tokens", 0, microdollars, units).ordinary(),
    );
    assert_eq!(
        total,
        Total::parse(&expected.to_string()).unwrap(),
        "{quantity} units at {microdollars}/{units}"
    );
}

#[test]
fn a_cost_rounds_half_up_exactly() {
    check_cost(3, 3, 2, 5); // 4.5
    check_cost(1, 1, 2, 1); // 0.5
    check_cost(2, 1, 2, 1); // 1
    check_cost(1, 1, 3, 0); // 0.333…
    check_cost(2, 1, 3, 1); // 0.666…
    check_cost(1_000_000, 3_000_000, 1_000_000, 3_000_000);
    check_cost(7, 0, 3, 0);
    check_cost(0, 5, 1, 0);
    // 2^53 + 1 units at half a micro-dollar each: 2^52 + 0.5, rounded up.
    check_cost((1 << 53) + 1, 1, 2, (1 << 52) + 1);
}

#[test]
fn a_cost_past_u128_still_reports_the_cap() {
    // 2^120 units at 2^53 − 1 micro-dollars each overflows u128; the reported cost is the cap,
    // as exact arithmetic would report it.
    let quantity = Total::parse(&(1_u128 << 120).to_string()).unwrap();
    let huge = cost(quantity, price("tokens", 0, MAX_SAFE, 1).ordinary());
    assert_eq!(huge.report(), MAX_SAFE);
    // Even at the most units per price, a saturated cost stays past the cap.
    let saturated = Total::parse(&u128::MAX.to_string()).unwrap();
    assert_eq!(
        cost(saturated, price("tokens", 0, 1, MAX_SAFE).ordinary()).report(),
        MAX_SAFE
    );
}

#[derive(Deserialize)]
struct CostVector {
    quantity: String,
    microdollars: u64,
    units: u64,
    cost: String,
    reported: u64,
    /// Whether the exact numerator fits in a `u128`, so the cost is exact, not saturated.
    exact: bool,
}

#[test]
fn every_cost_matches_the_typescript_cost() {
    let vectors: Vec<CostVector> =
        serde_json::from_str(include_str!("../../data/rules/costs.json")).unwrap();
    assert_eq!(vectors.len(), 600);
    assert!(vectors.iter().any(|vector| !vector.exact));
    for vector in vectors {
        let quantity = Total::parse(&vector.quantity).unwrap();
        let total = cost(
            quantity,
            price("tokens", 0, vector.microdollars, vector.units).ordinary(),
        );
        let case = format!(
            "{} units at {}/{}",
            vector.quantity, vector.microdollars, vector.units
        );
        assert_eq!(total.report(), vector.reported, "{case}");
        if vector.exact {
            assert_eq!(total, Total::parse(&vector.cost).unwrap(), "{case}");
        }
    }
}

#[test]
fn a_total_is_reported_capped_at_the_largest_safe_integer() {
    let report = |text: &str| Total::parse(text).unwrap().report();
    assert_eq!(report("0"), 0);
    assert_eq!(report("9007199254740990"), MAX_SAFE - 1);
    assert_eq!(report("9007199254740991"), MAX_SAFE);
    assert_eq!(report("9007199254740993"), MAX_SAFE);
    assert_eq!(report("18446744073709551616"), MAX_SAFE);
    // Past u128, a sum saturates, and is still reported at the cap.
    assert_eq!(report(&"9".repeat(60)), MAX_SAFE);
}

#[test]
fn totals_add_without_wrapping() {
    let most = Total::parse(&u128::MAX.to_string()).unwrap();
    assert_eq!(most + Total::from(1), most);
    let mut sum = Total::ZERO;
    sum += Total::from(MAX_SAFE);
    sum += Total::from(2);
    assert_eq!(sum, Total::parse("9007199254740993").unwrap());
}

#[test]
fn a_total_is_read_from_decimal_digits_only() {
    for text in ["", "-1", "1.5", "1e3", " 1", "+1", "0x10"] {
        assert!(
            Total::parse(text).is_err(),
            "{text:?} should not read as a total"
        );
    }
    assert_eq!(Total::parse("007").unwrap(), Total::from(7));
}

/// A price of `tokens` from 0, a micro-dollar a unit, with tiers over `tiers` (a JSON object), or
/// none for `null`.
fn priced_with(tiers: &str) -> Price {
    accept(&format!(
        r#"{{"meter":"tokens","startsAt":0,"microdollars":1,"units":1,"tiers":{tiers}}}"#
    ))
}

/// Tiers over `input` and `cache`, 2 a unit from 100 and 3 from 500.
const TWO_STEPS: &str = r#"{"over":["input","cache"],"steps":[
    {"from":100,"microdollars":2,"units":1},{"from":500,"microdollars":3,"units":1}]}"#;

#[test]
fn a_price_reaches_the_last_step_its_requests_total_on_the_tiers_meters_reaches() {
    let price = priced_with(TWO_STEPS);
    let step = |input: u64, cache: Option<u64>, tokens: u64| {
        price.step_for(|meter| match meter.as_str() {
            "input" => Some(Quantity::new(input).unwrap()),
            "cache" => cache.map(|cache| Quantity::new(cache).unwrap()),
            // The priced meter's own quantity counts only if the tiers name it.
            "tokens" => Some(Quantity::new(tokens).unwrap()),
            _ => None,
        })
    };
    assert_eq!(step(0, None, 1_000), 0);
    assert_eq!(step(99, None, 0), 0);
    // A step's `from` is in it, and a meter the request doesn't charge adds nothing.
    assert_eq!(step(100, None, 0), 1);
    assert_eq!(step(60, Some(40), 0), 1);
    assert_eq!(step(499, Some(0), 0), 1);
    assert_eq!(step(250, Some(250), 0), 2);
    assert_eq!(step(MAX_SAFE, Some(MAX_SAFE), 0), 2);

    let rate = |step| price.rate(step).map(|rate| rate.microdollars.get());
    assert_eq!(rate(0), Some(1));
    assert_eq!(rate(1), Some(2));
    assert_eq!(rate(2), Some(3));
    assert_eq!(rate(3), None);

    // Without tiers, every request is at the ordinary rate.
    let plain = priced_with("null");
    assert_eq!(
        plain.step_for(|_| Some(Quantity::new(MAX_SAFE).unwrap())),
        0
    );
    assert_eq!(plain.rate(1), None);
}

#[test]
fn a_prices_tiers_are_absent_or_null_for_none_and_their_meters_a_set() {
    let absent: Price = accept(r#"{"meter":"tokens","startsAt":0,"microdollars":1,"units":1}"#);
    assert_eq!(absent, priced_with("null"));
    assert!(encode(&absent).ends_with(r#""tiers":null}"#));
    let price = priced_with(TWO_STEPS);
    assert!(encode(&price).contains(r#""over":["cache","input"]"#));
}

#[test]
fn a_prices_steps_rise_from_at_least_one_and_number_one_to_eight() {
    let with_steps = |steps: &str| format!(r#"{{"over":["input"],"steps":[{steps}]}}"#);
    let step = |from: u64| format!(r#"{{"from":{from},"microdollars":2,"units":1}}"#);
    let tiers = |json: &str| {
        crate::support::decode::<Price>(&format!(
            r#"{{"meter":"tokens","startsAt":0,"microdollars":1,"units":1,"tiers":{json}}}"#
        ))
    };
    assert!(tiers(&with_steps("")).is_err());
    assert!(
        tiers(&with_steps(&step(0)))
            .unwrap_err()
            .contains("at least 1")
    );
    assert!(
        tiers(&with_steps(&[step(5), step(5)].join(",")))
            .unwrap_err()
            .contains("each step must start higher than the previous one")
    );
    assert!(tiers(&with_steps(&[step(9), step(5)].join(","))).is_err());
    let eight = (1..=8).map(step).collect::<Vec<_>>().join(",");
    assert!(tiers(&with_steps(&eight)).is_ok());
    let nine = (1..=9).map(step).collect::<Vec<_>>().join(",");
    assert!(tiers(&with_steps(&nine)).is_err());

    // The meters: 1 to 16, each once.
    let over = |meters: &str| format!(r#"{{"over":[{meters}],"steps":[{}]}}"#, step(1));
    assert!(tiers(&over("")).is_err());
    assert!(
        tiers(&over(r#""input","input""#))
            .unwrap_err()
            .contains("more than once")
    );
    let sixteen = (0..16).map(|n| format!(r#""m{n}""#)).collect::<Vec<_>>();
    assert!(tiers(&over(&sixteen.join(","))).is_ok());
    let seventeen = (0..17).map(|n| format!(r#""m{n}""#)).collect::<Vec<_>>();
    assert!(tiers(&over(&seventeen.join(","))).is_err());
    // A step knows only its own three fields.
    assert!(
        tiers(r#"{"over":["input"],"steps":[{"from":1,"microdollars":2,"units":1,"over":[]}]}"#)
            .is_err()
    );
}
