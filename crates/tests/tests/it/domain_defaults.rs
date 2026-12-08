//! The meters every organization has, revision by revision, and the deployment's list prices.

use std::collections::BTreeSet;

use tidegate_domain::defaults::{default_meters, default_prices, revisions};

#[test]
fn every_default_keeps_its_values_rules() {
    assert!(revisions().is_ok(), "{:?}", revisions().err());
    assert!(default_prices().is_ok(), "{:?}", default_prices().err());
}

#[test]
fn no_two_default_meters_share_an_id_across_revisions() {
    let meters = default_meters().unwrap();
    let ids: BTreeSet<&str> = meters.iter().map(|meter| meter.id.as_str()).collect();
    assert_eq!(ids.len(), meters.len());
}

#[test]
fn each_default_meters_id_starts_with_its_vendor() {
    for meter in default_meters().unwrap() {
        let prefix = format!("{}.", meter.vendor.as_str());
        assert!(
            meter.id.as_str().starts_with(&prefix),
            "{} is not under {prefix}",
            meter.id.as_str()
        );
    }
}

#[test]
fn the_user_guide_lists_every_default_meter_and_no_other() {
    let guide = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/user-guide/meters.md"
    ))
    .unwrap();
    let ids: BTreeSet<String> = default_meters()
        .unwrap()
        .iter()
        .map(|meter| meter.id.as_str().to_owned())
        .collect();
    // The guide's table rows of default meters: `| `id` | ...`.
    let listed: BTreeSet<String> = guide
        .lines()
        .filter_map(|line| line.strip_prefix("| `"))
        .filter_map(|rest| rest.split_once('`'))
        .map(|(id, _)| id.to_owned())
        .collect();
    assert_eq!(listed, ids);
}

#[test]
fn list_prices_price_only_default_meters_each_start_once() {
    let meters: BTreeSet<String> = default_meters()
        .unwrap()
        .iter()
        .map(|meter| meter.id.as_str().to_owned())
        .collect();
    let mut starts: BTreeSet<(String, i64)> = BTreeSet::new();
    for price in default_prices().unwrap() {
        let meter = price.meter.as_str();
        assert!(meters.contains(meter), "{meter} is not a default meter");
        // `default_prices`' key: a meter's next price is a new start, never a second one at the
        // same moment.
        assert!(
            starts.insert((meter.to_owned(), price.starts_at.get())),
            "{meter} has two list prices at one start"
        );
    }
}
