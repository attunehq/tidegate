//! `split_of`: whether a budget counts a reservation, and in which split.

use tidegate_domain::ids::{AppId, EnvironmentId};
use tidegate_domain::maps::Labels;
use tidegate_domain::model::BudgetDefinition;
use tidegate_domain::rules::splits::split_of;

use crate::support::{accept, encode};

/// A budget with these `app`, `environment`, `labels`, and `splitBy` fields (JSON).
fn budget(fields: &str) -> BudgetDefinition {
    accept(&format!(
        r#"{{"id":"b","name":"b","meters":["tokens"],"unit":"units","limit":10,{fields},"window":{{"length":{{"_tag":"Months","count":1}},"anchor":null}}}}"#
    ))
}

/// The split, as JSON, that `definition` puts a reservation in, made in `environment` with a key
/// of `app`, carrying `labels`, or `None` if the budget does not count it.
fn split(
    definition: &BudgetDefinition,
    app: Option<&str>,
    environment: &str,
    labels: &str,
) -> Option<String> {
    let app = app.map(|app| AppId::parse(app).unwrap());
    let environment = EnvironmentId::parse(environment).unwrap();
    let labels: Labels = accept(labels);
    split_of(definition, app.as_ref(), &environment, &labels).map(|split| encode(&split))
}

#[test]
fn a_budget_without_split_keys_counts_everything_in_one_split() {
    let all = budget(r#""labels":{},"splitBy":[]"#);
    assert_eq!(split(&all, None, "production", "{}").as_deref(), Some("{}"));
    assert_eq!(
        split(&all, Some("web"), "staging", r#"{"member":"ada"}"#).as_deref(),
        Some("{}")
    );
}

#[test]
fn a_split_holds_the_reservations_value_of_each_split_key() {
    let per_member = budget(r#""labels":{},"splitBy":["member"]"#);
    assert_eq!(
        split(
            &per_member,
            None,
            "production",
            r#"{"member":"ada","job":"x"}"#
        )
        .as_deref(),
        Some(r#"{"member":"ada"}"#)
    );
    // A reservation without the split label is not counted.
    assert_eq!(
        split(&per_member, None, "production", r#"{"job":"x"}"#),
        None
    );
}

#[test]
fn a_budget_counts_only_reservations_with_every_one_of_its_labels() {
    let nightly = budget(r#""labels":{"job":"nightly","team":"core"},"splitBy":[]"#);
    assert_eq!(
        split(
            &nightly,
            None,
            "production",
            r#"{"job":"nightly","team":"core","member":"ada"}"#
        )
        .as_deref(),
        Some("{}")
    );
    assert_eq!(
        split(&nightly, None, "production", r#"{"job":"nightly"}"#),
        None
    );
    assert_eq!(
        split(
            &nightly,
            None,
            "production",
            r#"{"job":"hourly","team":"core"}"#
        ),
        None
    );
}

#[test]
fn an_apps_budget_counts_only_its_keys_reservations() {
    let web = budget(r#""app":"web","labels":{},"splitBy":[]"#);
    assert_eq!(
        split(&web, Some("web"), "production", "{}").as_deref(),
        Some("{}")
    );
    assert_eq!(split(&web, Some("batch"), "production", "{}"), None);
    // The organization's keys belong to no app, and an app's budget never counts them.
    assert_eq!(split(&web, None, "production", "{}"), None);
}

#[test]
fn an_environments_budget_counts_only_reservations_made_in_it() {
    let staging = budget(r#""environment":"staging","labels":{},"splitBy":[]"#);
    assert_eq!(
        split(&staging, None, "staging", "{}").as_deref(),
        Some("{}")
    );
    assert_eq!(split(&staging, None, "production", "{}"), None);

    let both = budget(r#""app":"web","environment":"staging","labels":{},"splitBy":["member"]"#);
    assert_eq!(
        split(&both, Some("web"), "staging", r#"{"member":"ada"}"#).as_deref(),
        Some(r#"{"member":"ada"}"#)
    );
    assert_eq!(
        split(&both, Some("web"), "production", r#"{"member":"ada"}"#),
        None
    );
}
