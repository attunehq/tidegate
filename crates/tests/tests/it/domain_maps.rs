//! Maps and bounded lists: every key and value is checked, an invalid key is refused (not
//! dropped) with a message naming it, and counts are bounded.

use std::fmt::Write as _;

use tidegate_domain::ids::LabelValue;
use tidegate_domain::maps::{Labels, Quantities, SplitKeys};
use tidegate_domain::model::{ReserveRequest, SpendFilter};
use tidegate_domain::num::Quantity;

use crate::support::{accept, encode, refuse_with};

/// A JSON object of `count` labels, `k0` to `k{count-1}`.
fn labels(count: usize) -> String {
    let mut json = String::from("{");
    for index in 0..count {
        if index > 0 {
            json.push(',');
        }
        write!(json, "\"k{index}\":\"v\"").unwrap();
    }
    json.push('}');
    json
}

#[test]
fn an_invalid_label_key_is_refused_by_name_where_it_is() {
    refuse_with::<ReserveRequest>(
        r#"{"id":"r1","quantities":{"tokens":1},"labels":{"team":"a","bad key":"x"}}"#,
        &["labels", "\"bad key\"", "label key"],
    );
}

#[test]
fn a_label_value_must_have_1_to_256_chars() {
    refuse_with::<Labels>(r#"{"team":""}"#, &["team: ", "label value"]);
    accept::<Labels>(&format!(r#"{{"team":"{}"}}"#, "v".repeat(256)));
    refuse_with::<Labels>(&format!(r#"{{"team":"{}"}}"#, "v".repeat(257)), &["team: "]);
    refuse_with::<Labels>(r#"{"team":5}"#, &["team: "]);
}

#[test]
fn at_most_16_labels() {
    assert_eq!(accept::<Labels>(&labels(16)).len(), 16);
    assert!(accept::<Labels>("{}").is_empty());
    refuse_with::<Labels>(&labels(17), &["more than 16 labels"]);
    // The count is refused when the 17th entry arrives, before its value is read: a 17th
    // label whose value is not even a string is refused for the count.
    let seventeenth = labels(16).replace('}', r#","k16":5}"#);
    refuse_with::<Labels>(&seventeenth, &["more than 16 labels"]);
}

#[test]
fn a_key_given_twice_is_refused() {
    refuse_with::<Labels>(
        r#"{"team":"a","team":"b"}"#,
        &["\"team\"", "more than once"],
    );
}

#[test]
fn proto_is_an_ordinary_key() {
    let labels = accept::<Labels>(r#"{"__proto__":"x"}"#);
    assert_eq!(labels.get("__proto__").map(LabelValue::as_str), Some("x"));
}

#[test]
fn quantities_name_1_to_16_meters() {
    let quantities = accept::<Quantities>(r#"{"tokens":1,"calls":0}"#);
    assert_eq!(quantities.get("tokens").map(Quantity::get), Some(1));
    refuse_with::<Quantities>("{}", &["0"]);
    refuse_with::<Quantities>(r#"{"bad key":1}"#, &["\"bad key\""]);
    refuse_with::<Quantities>(r#"{"tokens":1.5}"#, &["tokens: ", "1.5"]);
    let seventeen: Vec<String> = (0..17).map(|index| format!("\"m{index}\":1")).collect();
    refuse_with::<Quantities>(&format!("{{{}}}", seventeen.join(",")), &["more than 16"]);
}

#[test]
fn split_keys_are_at_most_4_distinct_label_keys() {
    let keys = accept::<SplitKeys>(r#"["team","user"]"#);
    assert_eq!(keys.as_slice().len(), 2);
    refuse_with::<SplitKeys>(r#"["team","team"]"#, &["\"team\""]);
    refuse_with::<SplitKeys>(r#"["a","b","c","d","e"]"#, &["4"]);
    refuse_with::<SplitKeys>(r#"["bad key"]"#, &["\"bad key\""]);
}

#[test]
fn a_label_filter_names_1_to_100_values_per_key() {
    accept::<SpendFilter>(r#"{"labels":{"team":["a","b"]}}"#);
    refuse_with::<SpendFilter>(r#"{"labels":{"team":[]}}"#, &["labels"]);
    let values: Vec<String> = (0..101).map(|index| format!("\"v{index}\"")).collect();
    refuse_with::<SpendFilter>(
        &format!(r#"{{"labels":{{"team":[{}]}}}}"#, values.join(",")),
        &["100"],
    );
    refuse_with::<SpendFilter>(r#"{"labels":{"bad key":["a"]}}"#, &["\"bad key\""]);
}

#[test]
fn maps_encode_as_json_objects_in_key_order() {
    let labels = accept::<Labels>(r#"{"z":"1","a":"2"}"#);
    assert_eq!(encode(&labels), r#"{"a":"2","z":"1"}"#);
}
