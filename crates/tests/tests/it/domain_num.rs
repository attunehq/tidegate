//! Bounded integers: JSON integers only, within their bounds, every bound within 2^53 − 1.

use tidegate_domain::num::{
    CENTURY, DurationMs, LATEST, MAX_SAFE, MonthCount, Quantity, SafeInt, Timestamp, Units,
};

use tidegate_server::api::tenant::PricePath;

use crate::support::{accept, encode, refuse, refuse_with};

#[test]
fn a_quantity_is_a_safe_natural() {
    assert_eq!(accept::<Quantity>("0"), Quantity::ZERO);
    assert_eq!(accept::<Quantity>("9007199254740991").get(), MAX_SAFE);
    refuse_with::<Quantity>(
        "9007199254740992",
        &["9007199254740992", "0 to 9007199254740991"],
    );
    refuse_with::<Quantity>("-1", &["-1"]);
    refuse_with::<Quantity>("18446744073709551616", &["0 to 9007199254740991"]);
}

#[test]
fn integers_are_json_integers_not_floats_or_strings() {
    for json in ["1.0", "1e3", "1.5", "-0.0", "\"5\"", "null", "true"] {
        let message = refuse::<Quantity>(json);
        assert!(
            message.contains("integer") || message.contains("whole number"),
            "the refusal of {json} should say an integer is expected: {message}"
        );
    }
}

#[test]
fn a_timestamp_runs_from_1970_to_the_end_of_9999() {
    assert_eq!(accept::<Timestamp>("253402300799999").get(), LATEST);
    assert_eq!(Timestamp::LATEST.get(), LATEST);
    refuse::<Timestamp>("253402300800000");
    refuse::<Timestamp>("-1");
}

#[test]
fn bounds_hold_for_every_bounded_integer() {
    refuse::<Units>("0");
    accept::<Units>("1");
    accept::<MonthCount>("1200");
    refuse::<MonthCount>("1201");
    refuse::<MonthCount>("0");
    assert_eq!(accept::<DurationMs>(&CENTURY.to_string()).get(), CENTURY);
    refuse::<DurationMs>(&(CENTURY + 1).to_string());
    accept::<SafeInt>("-9007199254740991");
    refuse::<SafeInt>("-9007199254740992");
}

#[test]
fn a_path_or_query_parameter_is_a_decimal_integer() {
    assert_eq!(
        "253402300799999".parse::<Timestamp>().unwrap().get(),
        LATEST
    );
    assert_eq!("-3".parse::<SafeInt>().unwrap().get(), -3);
    for text in [
        "3.0",
        "1e3",
        " 5",
        "5 ",
        "0x10",
        "",
        "253402300800000",
        "-1",
        "+5",
        "-",
        "99999999999999999999",
    ] {
        assert!(
            text.parse::<Timestamp>().is_err(),
            "expected {text:?} to be refused"
        );
    }
    let message = "x".parse::<Timestamp>().unwrap_err().to_string();
    assert!(message.contains("\"x\""), "{message}");
}

#[test]
fn a_non_integer_number_is_refused_naming_it_and_the_bounds() {
    refuse_with::<Quantity>("1.5", &["1.5", "0 to 9007199254740991"]);
    // Past u64, serde_json reads an integer as a float; it is still refused by its bounds.
    refuse_with::<Quantity>("100000000000000000000", &["1e20", "0 to 9007199254740991"]);
}

#[test]
fn integer_path_parameters_are_refused_naming_the_value_and_bounds() {
    // A price's path, whose parameters arrive as strings, named as the contract names them.
    let path = |starts_at: &str| {
        serde_json::from_value::<PricePath>(serde_json::json!({
            "tenant": "org_acme",
            "meter": "tokens",
            "startsAt": starts_at,
        }))
    };
    assert_eq!(path("7").unwrap().starts_at, Timestamp::new(7).unwrap());
    let message = path("soon").unwrap_err().to_string();
    assert!(
        message.contains(r#""soon" is not a whole number from 0 to"#),
        "{message}"
    );
}

#[test]
fn bounded_integers_encode_as_json_integers() {
    assert_eq!(
        encode(&Quantity::new(MAX_SAFE).unwrap()),
        "9007199254740991"
    );
    assert_eq!(encode(&SafeInt::new(-3).unwrap()), "-3");
}
