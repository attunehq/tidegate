//! Amounts, splits, and moments as messages and mail write them.

use std::collections::BTreeMap;

use tidegate_domain::ids::{LabelKey, LabelValue};
use tidegate_domain::maps::Split;
use tidegate_domain::rules::prose::{date_time, dollars, grouped, split, split_quoted};

use super::utc;

#[test]
fn digits_group_in_threes() {
    for (value, text) in [
        (0, "0"),
        (999, "999"),
        (1_000, "1,000"),
        (12_345, "12,345"),
        (1_234_567, "1,234,567"),
        (9_007_199_254_740_991, "9,007,199,254,740,991"),
    ] {
        assert_eq!(grouped(value), text);
    }
}

#[test]
fn dollars_read_to_the_cent_or_as_finely_as_an_amount_needs() {
    for (microdollars, text) in [
        // Whole dollars and cents keep two places.
        (0, "$0.00"),
        (1_000_000, "$1.00"),
        (14_950_000, "$14.95"),
        (120_000, "$0.12"),
        (10_000, "$0.01"),
        // Under a cent, or between cents, as many places as it takes, up to the micro-dollar.
        (1, "$0.000001"),
        (1_500, "$0.0015"),
        (9_999, "$0.009999"),
        (14_999_999, "$14.999999"),
        (12_345, "$0.012345"),
        (100_100, "$0.1001"),
        // Thousands are grouped.
        (1_234_567_890_000, "$1,234,567.89"),
        (9_007_199_254_740_991, "$9,007,199,254.740991"),
    ] {
        assert_eq!(dollars(microdollars), text, "{microdollars} micro-dollars");
    }
}

#[test]
fn a_split_names_its_labels_in_key_order() {
    let labels = |pairs: &[(&str, &str)]| {
        Split::new(
            pairs
                .iter()
                .map(|(key, value)| {
                    (
                        LabelKey::parse(key).unwrap(),
                        LabelValue::parse(value).unwrap(),
                    )
                })
                .collect::<BTreeMap<_, _>>(),
        )
        .unwrap()
    };
    assert_eq!(split(&labels(&[("user", "ada")])), "user=ada");
    assert_eq!(
        split(&labels(&[("team", "search"), ("region", "us")])),
        "region=us, team=search"
    );
    // For a log, a value that could read as more than one, or break the line, is quoted.
    assert_eq!(
        split_quoted(&labels(&[
            ("member", "ada.l@example.com"),
            ("region", "us-west/2")
        ])),
        "member=ada.l@example.com, region=us-west/2"
    );
    let one = split_quoted(&labels(&[("member", "ada, region=west"), ("region", "us")]));
    let other = split_quoted(&labels(&[("member", "ada"), ("region", "west, region=us")]));
    assert_eq!(one, r#"member="ada, region=west", region=us"#);
    assert_eq!(other, r#"member=ada, region="west, region=us""#);
    assert_eq!(
        split_quoted(&labels(&[("note", "two\nlines \"here\"")])),
        r#"note="two\nlines \"here\"""#
    );
}

#[test]
fn a_moment_reads_to_the_minute_or_as_finely_as_it_falls() {
    for (iso, text) in [
        ("2026-12-05T00:00Z", "Dec 5, 2026, 00:00 UTC"),
        ("2026-01-01T00:00Z", "Jan 1, 2026, 00:00 UTC"),
        ("2027-02-28T23:59Z", "Feb 28, 2027, 23:59 UTC"),
        ("2028-02-29T09:30Z", "Feb 29, 2028, 09:30 UTC"),
        ("2026-12-05T09:30:15Z", "Dec 5, 2026, 09:30:15 UTC"),
        // Between seconds, to the millisecond, so it never reads as earlier than it is.
        ("2026-12-05T09:30:15.999Z", "Dec 5, 2026, 09:30:15.999 UTC"),
        ("2026-12-05T00:30:00.900Z", "Dec 5, 2026, 00:30:00.900 UTC"),
        ("1970-01-01T00:00Z", "Jan 1, 1970, 00:00 UTC"),
        ("1969-12-31T18:00Z", "Dec 31, 1969, 18:00 UTC"),
    ] {
        assert_eq!(date_time(utc(iso)), text, "{iso}");
    }
}
