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

#[test]
fn the_third_revision_adds_no_meters() {
    // It once copied list prices into organizations; it stays so their counts line up.
    assert_eq!(revisions().unwrap()[2].meters, []);
}

#[test]
fn list_prices_price_revision_1s_meters_from_december_2026() {
    let revisions = revisions().unwrap();
    let first: BTreeSet<&str> = revisions[0]
        .meters
        .iter()
        .map(|meter| meter.id.as_str())
        .collect();
    let prices = default_prices().unwrap();
    let listed: Vec<_> = prices
        .iter()
        .filter(|price| first.contains(price.meter.as_str()))
        .collect();
    // 2026-12-01T00:00:00Z, and Gemini 3.8 Flash's rise on 2027-01-01T00:00:00Z.
    for price in &listed {
        assert!(
            [1_796_083_200_000, 1_798_761_600_000].contains(&price.starts_at.get()),
            "{} starts at {}",
            price.meter.as_str(),
            price.starts_at.get()
        );
    }
    // Claude Opus 5.5's input: $4 per million tokens.
    let opus = listed
        .iter()
        .find(|price| price.meter.as_str() == "anthropic.claude-opus-5-5.input-tokens")
        .unwrap();
    assert_eq!(
        (opus.microdollars.get(), opus.units.get()),
        (4_000_000, 1_000_000)
    );
    // A vendor whose price depends on the customer's plan gets none.
    assert!(
        !listed
            .iter()
            .any(|price| price.meter.as_str().starts_with("twilio."))
    );
}

#[test]
fn github_actions_runners_are_priced_per_minute_from_january_2026() {
    let revisions = revisions().unwrap();
    let github = &revisions[1];
    assert_eq!(github.meters.len(), 35);
    let prices = default_prices().unwrap();
    for meter in &github.meters {
        assert_eq!(meter.vendor.as_str(), "github");
        assert_eq!(
            meter.id.as_str(),
            format!(
                "github.{}.minutes",
                meter.vendor_meter.as_str().replace('_', "-")
            )
        );
        let priced: Vec<_> = prices
            .iter()
            .filter(|price| price.meter == meter.id)
            .collect();
        assert_eq!(priced.len(), 1, "{}", meter.id.as_str());
        // 2026-01-01T00:00:00Z.
        assert_eq!(priced[0].starts_at.get(), 1_767_225_600_000);
        assert_eq!(priced[0].units.get(), 1);
    }
    // The standard Linux runner: $0.006 a minute.
    let linux = prices
        .iter()
        .find(|price| price.meter.as_str() == "github.actions-linux.minutes")
        .unwrap();
    assert_eq!(linux.microdollars.get(), 6_000);
}
