//! The wire model: requests decode with their defaults and refuse what they don't declare;
//! responses encode their fields in contract order, with explicit nulls and `_tag` first.

use tidegate_domain::ids::{
    ActorLabel, AppId, BudgetId, BudgetName, Email, EnvironmentId, KeyId, KeyName, Kind, PersonId,
    Summary,
};
use tidegate_domain::maps::{MAX_LABELS, Split};
use tidegate_domain::model::{
    Account, AccountOrganization, AccountPerson, Actor, Alert, AlertSet, ApiKey,
    AuthorizationCheck, AuthorizationDecision, AuthorizationRequest, BudgetDefinition,
    BudgetMeters, BudgetSpend, BudgetState, BudgetStatus, BudgetUnit, Change, ConsentClient,
    Decision, DeploymentEntry, HistoryEntry, HistoryPage, KeyRequest, KeyRole, Member,
    MeterDefinition, NewBudget, PersonRole, Price, RecordedBudget, ReserveRequest,
    SetAlertPreference, SetAlerts, SetLimit, SetStatus, SettleRequest, SpendFilter, SpendQuery,
    Through, WindowLength,
};
use tidegate_domain::num::{Quantity, Timestamp};

use crate::support::{accept, encode, refuse, refuse_with};

const BUDGET: &str = r#"{"id":"daily","name":"Daily","meters":["tokens"],"unit":"units","limit":1000,"labels":{},"splitBy":[],"window":{"length":{"_tag":"Months","count":1},"anchor":null}}"#;

#[test]
fn a_budget_definition_defaults_its_app_and_environment_to_null() {
    let definition = accept::<BudgetDefinition>(BUDGET);
    assert_eq!(definition.app, None);
    assert_eq!(definition.environment, None);
    assert_eq!(definition.window.anchor, None);
    assert_eq!(
        encode(&definition),
        r#"{"id":"daily","name":"Daily","meters":["tokens"],"unit":"units","limit":1000,"app":null,"environment":null,"labels":{},"splitBy":[],"window":{"length":{"_tag":"Months","count":1},"anchor":null}}"#
    );

    let with_nulls = BUDGET.replace(r#""labels""#, r#""app":null,"environment":null,"labels""#);
    assert_eq!(accept::<BudgetDefinition>(&with_nulls), definition);
}

#[test]
fn a_budget_windows_anchor_is_required_though_it_may_be_null() {
    let without = BUDGET.replace(r#","anchor":null"#, "");
    refuse_with::<BudgetDefinition>(&without, &["window", "anchor"]);
    let anchored = BUDGET.replace(r#""anchor":null"#, r#""anchor":7"#);
    assert_eq!(
        accept::<BudgetDefinition>(&anchored).window.anchor,
        Some(Timestamp::new(7).unwrap())
    );
}

#[test]
fn a_window_length_is_tagged() {
    assert_eq!(
        accept::<WindowLength>(r#"{"_tag":"Duration","milliseconds":60000}"#),
        WindowLength::Duration {
            milliseconds: tidegate_domain::num::DurationMs::new(60_000).unwrap()
        }
    );
    refuse::<WindowLength>(r#"{"count":1}"#);
    refuse::<WindowLength>(r#"{"_tag":"Weeks","count":1}"#);
    refuse::<WindowLength>(r#"{"_tag":"Months","count":0}"#);
    refuse::<WindowLength>(r#"{"_tag":"Months","count":1,"extra":true}"#);
}

#[test]
fn a_request_with_an_unknown_field_is_refused_naming_it() {
    refuse_with::<BudgetDefinition>(
        &BUDGET.replace(r#""labels""#, r#""colour":"red","labels""#),
        &["colour"],
    );
    refuse_with::<KeyRequest>(
        r#"{"name":"ci","role":"spender","scope":"all"}"#,
        &["scope"],
    );
}

#[test]
fn a_key_request_defaults_to_no_app_in_production_and_refuses_a_null_environment() {
    let request = accept::<KeyRequest>(r#"{"name":"ci","role":"spender"}"#);
    assert_eq!(
        request,
        KeyRequest {
            name: KeyName::parse("ci").unwrap(),
            role: KeyRole::Spender,
            app: None,
            environment: EnvironmentId::production(),
        }
    );
    refuse_with::<KeyRequest>(
        r#"{"name":"ci","role":"spender","environment":null}"#,
        &["environment"],
    );
    refuse_with::<KeyRequest>(r#"{"name":"ci","role":"owner"}"#, &["role"]);
}

#[test]
fn a_reservation_needs_its_labels() {
    refuse_with::<ReserveRequest>(r#"{"id":"r1","quantities":{"tokens":1}}"#, &["labels"]);
    refuse::<ReserveRequest>(r#"{"id":"r1","quantities":{"tokens":1},"labels":null}"#);
    accept::<ReserveRequest>(r#"{"id":"r1","quantities":{"tokens":1},"labels":{}}"#);
}

#[test]
fn a_spend_query_defaults_its_filter_and_grouping_but_refuses_nulls() {
    let query = accept::<SpendQuery>(r#"{"boundaries":[0,10]}"#);
    assert_eq!(query.boundaries.periods(), 1);
    assert_eq!(query.filter, SpendFilter::default());
    assert_eq!(query.group_by.as_slice(), []);

    refuse_with::<SpendQuery>(r#"{"boundaries":[0,10],"filter":null}"#, &["filter"]);
    refuse_with::<SpendQuery>(r#"{"boundaries":[0,10],"groupBy":null}"#, &["groupBy"]);
    refuse_with::<SpendQuery>(
        r#"{"boundaries":[0,10],"filter":{"meters":null}}"#,
        &["meters"],
    );
    refuse_with::<SpendQuery>(
        r#"{"boundaries":[0,10],"filter":{"meters":[]}}"#,
        &["meters"],
    );
    accept::<SpendQuery>(r#"{"boundaries":[0,10],"filter":{"apps":[null,"web"]}}"#);
}

#[test]
fn spend_boundaries_are_2_to_401_strictly_increasing() {
    refuse_with::<SpendQuery>(r#"{"boundaries":[1,1]}"#, &["boundaries"]);
    refuse_with::<SpendQuery>(r#"{"boundaries":[2,1]}"#, &["boundaries"]);
    refuse_with::<SpendQuery>(r#"{"boundaries":[1]}"#, &["boundaries"]);
    let most: Vec<String> = (0..401).map(|moment| moment.to_string()).collect();
    let query = accept::<SpendQuery>(&format!(r#"{{"boundaries":[{}]}}"#, most.join(",")));
    assert_eq!(query.boundaries.periods(), 400);
    let too_many: Vec<String> = (0..402).map(|moment| moment.to_string()).collect();
    refuse_with::<SpendQuery>(
        &format!(r#"{{"boundaries":[{}]}}"#, too_many.join(",")),
        &["boundaries"],
    );
}

#[test]
fn a_spend_grouping_names_each_facet_once() {
    accept::<SpendQuery>(
        r#"{"boundaries":[0,1],"groupBy":[{"_tag":"App"},{"_tag":"Label","key":"team"},{"_tag":"Label","key":"user"}]}"#,
    );
    refuse_with::<SpendQuery>(
        r#"{"boundaries":[0,1],"groupBy":[{"_tag":"Meter"},{"_tag":"Meter"}]}"#,
        &["groupBy"],
    );
    refuse_with::<SpendQuery>(
        r#"{"boundaries":[0,1],"groupBy":[{"_tag":"Label","key":"team"},{"_tag":"Label","key":"team"}]}"#,
        &["groupBy"],
    );
    refuse_with::<SpendQuery>(
        r#"{"boundaries":[0,1],"groupBy":[{"_tag":"Label"}]}"#,
        &["key"],
    );
}

#[test]
fn a_spend_grouping_takes_every_facet_and_no_more_label_keys_than_a_reservation_carries() {
    // A report groups by each facet at most once, and by no more label keys than a reservation
    // carries.
    let labels = |count: usize| -> Vec<String> {
        (0..count)
            .map(|index| format!(r#"{{"_tag":"Label","key":"k{index}"}}"#))
            .collect()
    };
    let query =
        |facets: &[String]| format!(r#"{{"boundaries":[0,1],"groupBy":[{}]}}"#, facets.join(","));
    accept::<SpendQuery>(r#"{"boundaries":[0,1],"groupBy":[]}"#);
    accept::<SpendQuery>(
        r#"{"boundaries":[0,1],"groupBy":[{"_tag":"App"},{"_tag":"Vendor"},{"_tag":"Meter"}]}"#,
    );
    let mut every: Vec<String> = ["App", "Environment", "Vendor", "Meter"]
        .iter()
        .map(|tag| format!(r#"{{"_tag":"{tag}"}}"#))
        .collect();
    every.extend(labels(MAX_LABELS));
    let grouped = accept::<SpendQuery>(&query(&every));
    assert_eq!(grouped.group_by.as_slice().len(), 4 + MAX_LABELS);
    refuse_with::<SpendQuery>(&query(&labels(MAX_LABELS + 1)), &["groupBy"]);
    refuse_with::<SpendQuery>(
        r#"{"boundaries":[0,1],"groupBy":[{"_tag":"App"},{"_tag":"App"}]}"#,
        &["groupBy"],
    );
}

#[test]
fn a_budget_refuses_anchors_and_window_lengths_past_those_whose_windows_stay_exact() {
    // model.test.ts: the last millisecond of 9999 and a century of 366-day years are the most.
    let window = |length: &str, anchor: &str| {
        BUDGET.replace(
            r#"{"length":{"_tag":"Months","count":1},"anchor":null}"#,
            &format!(r#"{{"length":{length},"anchor":{anchor}}}"#),
        )
    };
    let month = r#"{"_tag":"Months","count":1}"#;
    accept::<BudgetDefinition>(&window(month, "253402300799999"));
    refuse_with::<BudgetDefinition>(&window(month, "253402300800000"), &["window.anchor"]);
    accept::<BudgetDefinition>(&window(
        r#"{"_tag":"Duration","milliseconds":3162240000000}"#,
        "null",
    ));
    refuse_with::<BudgetDefinition>(
        &window(
            r#"{"_tag":"Duration","milliseconds":3162240000001}"#,
            "null",
        ),
        &["window.length", "3162240000000"],
    );
}

#[test]
fn an_authorization_requests_null_parameter_is_as_if_absent() {
    let with_null = accept::<AuthorizationRequest>(r#"{"clientId":"client_a","state":null}"#);
    let without = accept::<AuthorizationRequest>(r#"{"clientId":"client_a"}"#);
    assert_eq!(with_null, without);
    assert_eq!(without.state, None);
}

#[test]
fn a_decision_to_allow_names_the_organization() {
    let decision = accept::<AuthorizationDecision>(
        r#"{"request":{"clientId":"client_a"},"decision":{"_tag":"Allow","organization":"org_a"}}"#,
    );
    assert!(matches!(decision.decision, Decision::Allow { .. }));
    refuse_with::<AuthorizationDecision>(
        r#"{"request":{"clientId":"client_a"},"decision":{"_tag":"Allow"}}"#,
        &["organization"],
    );
    accept::<AuthorizationDecision>(r#"{"request":{"clientId":"c"},"decision":{"_tag":"Deny"}}"#);
}

#[test]
fn a_budget_state_encodes_in_contract_order_with_explicit_nulls() {
    let state = BudgetState {
        definition: accept(BUDGET),
        status: BudgetStatus::Frozen,
        alerts: AlertSet::defaults(),
        window: None,
        anchor: None,
        limit_microdollars: None,
        spend: vec![BudgetSpend {
            split: Split::empty(),
            quantity: 3,
            microdollars: 2,
            unpriced: 1,
        }],
    };
    let definition = r#"{"id":"daily","name":"Daily","meters":["tokens"],"unit":"units","limit":1000,"app":null,"environment":null,"labels":{},"splitBy":[],"window":{"length":{"_tag":"Months","count":1},"anchor":null}}"#;
    assert_eq!(
        encode(&state),
        format!(
            r#"{{"definition":{definition},"status":"frozen","alerts":[{{"kind":"spent","percent":100}},{{"kind":"pace","percent":100}}],"window":null,"anchor":null,"limitMicrodollars":null,"spend":[{{"split":{{}},"quantity":3,"microdollars":2,"unpriced":1}}]}}"#
        )
    );
}

#[test]
fn an_api_key_encodes_in_contract_order_with_explicit_nulls() {
    let key = ApiKey {
        id: KeyId::parse("k1").unwrap(),
        name: KeyName::parse("ci").unwrap(),
        role: KeyRole::Manager,
        app: None,
        environment: EnvironmentId::production(),
        created_at: Timestamp::new(5).unwrap(),
        last_used_at: None,
    };
    assert_eq!(
        encode(&key),
        r#"{"id":"k1","name":"ci","role":"manager","app":null,"environment":"production","createdAt":5,"lastUsedAt":null}"#
    );
}

#[test]
fn people_encode_their_missing_name_as_null() {
    let member = Member {
        person: PersonId::parse("user_a").unwrap(),
        email: Email::parse("a@b.co").unwrap(),
        name: None,
        role: PersonRole::Admin,
    };
    assert_eq!(
        encode(&member),
        r#"{"person":"user_a","email":"a@b.co","name":null,"role":"admin"}"#
    );

    let account = Account {
        person: AccountPerson {
            id: PersonId::parse("user_a").unwrap(),
            email: Email::parse("a@b.co").unwrap(),
            name: None,
            providers: vec![
                tidegate_domain::model::SignInProvider::Google,
                tidegate_domain::model::SignInProvider::GitHub,
            ],
        },
        organizations: vec![AccountOrganization {
            id: tidegate_domain::ids::TenantId::parse("org_a").unwrap(),
            name: tidegate_domain::ids::OrganizationName::parse("Test").unwrap(),
            role: PersonRole::Member,
        }],
    };
    assert_eq!(
        encode(&account),
        r#"{"person":{"id":"user_a","email":"a@b.co","name":null,"providers":["google","github"]},"organizations":[{"id":"org_a","name":"Test","role":"member"}]}"#
    );
}

#[test]
fn history_encodes_tags_first_then_fields_in_order() {
    let page = HistoryPage {
        entries: vec![HistoryEntry {
            sequence: 2,
            at: Timestamp::new(9).unwrap(),
            actor: Actor::Key {
                key: KeyId::parse("k1").unwrap(),
            },
            change: Change::LimitChanged {
                budget: BudgetId::parse("daily").unwrap(),
                before: Quantity::new(1).unwrap(),
                after: Quantity::new(2).unwrap(),
                unit: BudgetUnit::Units,
            },
        }],
        next: None,
    };
    assert_eq!(
        encode(&page),
        r#"{"entries":[{"sequence":2,"at":9,"actor":{"_tag":"Key","key":"k1"},"change":{"_tag":"LimitChanged","budget":"daily","before":1,"after":2,"unit":"units"}}],"next":null}"#
    );
    assert_eq!(
        encode(&Actor::person("user_a")),
        r#"{"_tag":"Person","user":"user_a"}"#
    );
}

#[test]
fn history_rows_from_before_apps_and_environments_read_with_the_defaults() {
    let change =
        accept::<Change>(r#"{"_tag":"KeyCreated","key":{"id":"k1","name":"ci","role":"spender"}}"#);
    assert_eq!(
        encode(&change),
        r#"{"_tag":"KeyCreated","key":{"id":"k1","name":"ci","role":"spender","app":null,"environment":"production"}}"#
    );
    let change = accept::<Change>(&format!(r#"{{"_tag":"BudgetDefined","budget":{BUDGET}}}"#));
    assert!(encode(&change).contains(r#""app":null,"environment":null"#));
}

#[test]
fn a_recorded_definition_with_a_key_its_type_lacks_is_refused() {
    // The history decodes recorded apps, meters, prices, and budgets with their request types,
    // which refuse unknown fields. Every recorded payload was encoded from those types, and the
    // one field ever removed, a budget's single `meter`, is read on purpose (`RecordedBudget`), so
    // none holds such a key; removing a field is then a decision about the recorded rows, not
    // something the reader quietly drops.
    refuse_with::<Change>(
        &format!(
            r#"{{"_tag":"BudgetDefined","budget":{}}}"#,
            BUDGET.replace(r#""labels""#, r#""colour":"red","labels""#)
        ),
        &["colour"],
    );
}

#[test]
fn a_fieldless_tag_refuses_extra_fields() {
    let query = |facet: &str| format!(r#"{{"boundaries":[0,1],"groupBy":[{facet}]}}"#);
    for tag in ["App", "Environment", "Vendor", "Meter"] {
        let grouped = accept::<SpendQuery>(&query(&format!(r#"{{"_tag":"{tag}"}}"#)));
        assert_eq!(
            encode(&grouped.group_by),
            format!(r#"[{{"_tag":"{tag}"}}]"#)
        );
        refuse_with::<SpendQuery>(&query(&format!(r#"{{"_tag":"{tag}","x":1}}"#)), &["x"]);
    }
    assert_eq!(
        encode(&Decision::Deny {}),
        r#"{"_tag":"Deny"}"#,
        "a fieldless tag still encodes as its tag alone"
    );
    refuse_with::<AuthorizationDecision>(
        r#"{"request":{"clientId":"c"},"decision":{"_tag":"Deny","x":1}}"#,
        &["x"],
    );
}

#[test]
fn a_consent_check_encodes_tagged_in_camel_case() {
    let valid = AuthorizationCheck::Valid {
        client: ConsentClient {
            name: "Claude".to_owned(),
        },
        redirect_uri: "https://claude.ai/cb".to_owned(),
    };
    assert_eq!(
        encode(&valid),
        r#"{"_tag":"Valid","client":{"name":"Claude"},"redirectUri":"https://claude.ai/cb"}"#
    );
    assert_eq!(
        encode(&AuthorizationCheck::Redirect {
            to: "https://x/cb?error=access_denied".to_owned()
        }),
        r#"{"_tag":"Redirect","to":"https://x/cb?error=access_denied"}"#
    );
}

#[test]
fn an_app_definition_is_just_its_id() {
    let app = accept::<tidegate_domain::model::AppDefinition>(r#"{"id":"web"}"#);
    assert_eq!(app.id, AppId::parse("web").unwrap());
    assert_eq!(encode(&app), r#"{"id":"web"}"#);
}

/// A budget's JSON with these fields in place of its meters.
fn budget_with(meters: &str) -> String {
    format!(
        r#"{{"id":"b",{meters},"limit":1,"labels":{{}},"splitBy":[],"window":{{"length":{{"_tag":"Months","count":1}},"anchor":null}}}}"#
    )
}

#[test]
fn a_budget_counts_one_meter_in_its_units_and_any_number_in_microdollars_each_once() {
    let accepts = |meters: &str| decode_budget(&budget_with(meters));
    assert!(accepts(r#""meters":["tokens"],"unit":"units""#).is_ok());
    assert!(accepts(r#""meters":["tokens"],"unit":"microdollars""#).is_ok());
    assert!(accepts(r#""meters":["input","output"],"unit":"microdollars""#).is_ok());
    let several = accepts(r#""meters":["input","output"],"unit":"units""#).unwrap_err();
    assert!(
        several.contains("a budget in units counts exactly one meter"),
        "{several}"
    );
    let none = accepts(r#""meters":[],"unit":"microdollars""#).unwrap_err();
    assert!(
        none.contains("meters: a budget counts 1 to 100 meters, not 0"),
        "{none}"
    );
    let twice = accepts(r#""meters":["input","input"],"unit":"microdollars""#).unwrap_err();
    assert!(
        twice.contains(r#"meter "input" appears more than once"#),
        "{twice}"
    );
    let hundred = (0..100).map(|n| format!(r#""m{n}""#)).collect::<Vec<_>>();
    assert!(
        accepts(&format!(
            r#""meters":[{}],"unit":"microdollars""#,
            hundred.join(",")
        ))
        .is_ok()
    );
    let past = format!(
        r#""meters":[{},"m100"],"unit":"microdollars""#,
        hundred.join(",")
    );
    assert!(accepts(&past).is_err());
    // The single-meter shape is only for requests to `POST …/budgets` and the history.
    refuse_with::<BudgetDefinition>(&budget_with(r#""meter":"tokens""#), &["meter"]);
}

fn decode_budget(json: &str) -> Result<BudgetDefinition, String> {
    crate::support::decode::<RecordedBudget>(json).map(|recorded| recorded.0)
}

#[test]
fn a_budgets_meters_are_a_set_kept_in_id_order() {
    let given = accept::<RecordedBudget>(&budget_with(
        r#""meters":["tokens","minutes","calls"],"unit":"microdollars""#,
    ))
    .0;
    let sorted = accept::<RecordedBudget>(&budget_with(
        r#""meters":["calls","minutes","tokens"],"unit":"microdollars""#,
    ))
    .0;
    assert_eq!(given, sorted);
    assert!(
        encode(&given).contains(r#""meters":["calls","minutes","tokens"],"unit":"microdollars""#),
        "{}",
        encode(&given)
    );
    assert!(matches!(given.meters, BudgetMeters::Microdollars(_)));
    assert_eq!(given.meters.unit(), BudgetUnit::Microdollars);
}

#[test]
fn a_recorded_budget_reads_either_shape_and_encodes_as_todays() {
    let today = accept::<RecordedBudget>(&budget_with(r#""meters":["tokens"],"unit":"units""#));
    let before = accept::<RecordedBudget>(&budget_with(r#""meter":"tokens""#));
    assert_eq!(before, today);
    assert_eq!(
        encode(&before),
        r#"{"id":"b","name":"b","meters":["tokens"],"unit":"units","limit":1,"app":null,"environment":null,"labels":{},"splitBy":[],"window":{"length":{"_tag":"Months","count":1},"anchor":null}}"#
    );
    refuse_with::<RecordedBudget>(
        &budget_with(r#""meter":"tokens","meters":["tokens"],"unit":"units""#),
        &["not both"],
    );
    refuse_with::<RecordedBudget>(&budget_with(r#""unit":"units""#), &["meters"]);
    refuse_with::<RecordedBudget>(&budget_with(r#""meters":["tokens"]"#), &["unit"]);
    refuse_with::<RecordedBudget>(
        &budget_with(r#""meters":["a","b"],"unit":"units""#),
        &["exactly one meter"],
    );
    refuse_with::<RecordedBudget>(&budget_with(r#""meter":null"#), &["meter"]);
}

#[test]
fn a_request_to_define_a_budget_has_a_name_an_id_or_both() {
    let fields = r#""meters":["tokens"],"unit":"units","limit":1,"labels":{},"splitBy":[],"window":{"length":{"_tag":"Months","count":1},"anchor":null}"#;
    let request = |identity: &str| format!("{{{identity}{fields}}}");
    let named = accept::<NewBudget>(&request(r#""name":"Tokens – monthly","#));
    assert_eq!(named.id, None);
    assert_eq!(
        named.name.as_ref().map(BudgetName::as_str),
        Some("Tokens – monthly")
    );
    let by_id = accept::<NewBudget>(&request(r#""id":"tokens","#));
    assert_eq!(by_id.name, None);
    // Defined by its id alone, a budget is named by its id.
    let id = BudgetId::parse("tokens").unwrap();
    assert_eq!(by_id.definition(id.clone()).name.as_str(), "tokens");
    let both = accept::<NewBudget>(&request(r#""id":"tokens","name":"Tokens","#));
    assert_eq!(both.definition(id).name.as_str(), "Tokens");
    refuse_with::<NewBudget>(&request(""), &["a `name`, an `id`, or both"]);
    refuse_with::<NewBudget>(
        &request(r#""name":" Tokens","#),
        &["name", "not a budget name"],
    );
    // One `meter`, as clients sent before budgets could be in micro-dollars, comes with an id and
    // no name, as they sent it.
    let single = r#""meter":"tokens","limit":1,"labels":{},"splitBy":[],"window":{"length":{"_tag":"Months","count":1},"anchor":null}"#;
    assert_eq!(
        accept::<NewBudget>(&format!(r#"{{"id":"tokens",{single}}}"#)),
        by_id
    );
    refuse_with::<NewBudget>(
        &format!(r#"{{"name":"Tokens",{single}}}"#),
        &["has an id and no name"],
    );
    refuse_with::<NewBudget>(
        &format!(r#"{{"id":"tokens","name":"Tokens",{single}}}"#),
        &["has an id and no name"],
    );
}

#[test]
fn the_history_reads_a_budget_recorded_before_budgets_had_names_as_named_by_its_id() {
    let unnamed = budget_with(r#""meters":["tokens"],"unit":"units""#);
    let named = accept::<RecordedBudget>(&unnamed).0;
    assert_eq!(named.name.as_str(), "b");
    let change = accept::<Change>(&format!(r#"{{"_tag":"BudgetDefined","budget":{unnamed}}}"#));
    assert!(
        encode(&change).contains(r#""id":"b","name":"b""#),
        "{}",
        encode(&change)
    );
    // A definition today always has a name.
    refuse_with::<BudgetDefinition>(&unnamed, &["name"]);
    let renamed = accept::<Change>(
        r#"{"_tag":"BudgetRenamed","budget":"b","before":"b","after":"Tokens – monthly"}"#,
    );
    assert_eq!(
        renamed,
        Change::BudgetRenamed {
            budget: BudgetId::parse("b").unwrap(),
            before: BudgetName::parse("b").unwrap(),
            after: BudgetName::parse("Tokens – monthly").unwrap(),
        }
    );
}

#[test]
fn the_history_reads_a_budget_recorded_with_one_meter_as_that_meters_in_its_units() {
    let change = accept::<Change>(&format!(
        r#"{{"_tag":"BudgetDefined","budget":{}}}"#,
        budget_with(r#""meter":"tokens""#)
    ));
    let today = accept::<Change>(&format!(
        r#"{{"_tag":"BudgetDefined","budget":{}}}"#,
        budget_with(r#""meters":["tokens"],"unit":"units""#)
    ));
    assert_eq!(change, today);
    assert_eq!(accept::<Change>(&encode(&change)), change);
}

#[test]
fn a_limit_change_recorded_before_budgets_could_be_in_microdollars_is_in_units() {
    let change =
        accept::<Change>(r#"{"_tag":"LimitChanged","budget":"daily","before":1000,"after":500}"#);
    assert_eq!(
        encode(&change),
        r#"{"_tag":"LimitChanged","budget":"daily","before":1000,"after":500,"unit":"units"}"#
    );
    let in_dollars = accept::<Change>(
        r#"{"_tag":"LimitChanged","budget":"daily","before":1000,"after":500,"unit":"microdollars"}"#,
    );
    assert!(encode(&in_dollars).ends_with(r#""unit":"microdollars"}"#));
    refuse::<Change>(
        r#"{"_tag":"LimitChanged","budget":"daily","before":1000,"after":500,"unit":null}"#,
    );
}

#[test]
fn a_budget_status_is_active_frozen_or_archived() {
    for status in ["active", "frozen", "archived"] {
        let set = accept::<SetStatus>(&format!(r#"{{"status":"{status}"}}"#));
        assert_eq!(set.status.as_str(), status);
        assert_eq!(BudgetStatus::parse(status), Some(set.status));
        assert_eq!(encode(&set.status), format!(r#""{status}""#));
    }
    refuse::<SetStatus>(r#"{"status":"removed"}"#);
    refuse::<SetStatus>(r#"{"status":"Frozen"}"#);
    refuse::<SetStatus>(r#"{"status":null}"#);
    refuse::<SetStatus>("{}");
    refuse::<SetStatus>(r#"{"status":"frozen","limit":1}"#);
    refuse_with::<SetStatus>(r#"["frozen"]"#, &["expected an object"]);
    assert_eq!(BudgetStatus::parse("removed"), None);
}

#[test]
fn a_status_change_is_recorded_with_the_status_before_and_after() {
    let json =
        r#"{"_tag":"BudgetStatusChanged","budget":"daily","before":"active","after":"frozen"}"#;
    let change = accept::<Change>(json);
    assert_eq!(
        change,
        Change::BudgetStatusChanged {
            budget: BudgetId::parse("daily").unwrap(),
            before: BudgetStatus::Active,
            after: BudgetStatus::Frozen,
        }
    );
    assert_eq!(encode(&change), json);
    refuse::<Change>(
        r#"{"_tag":"BudgetStatusChanged","budget":"daily","before":"active","after":"gone"}"#,
    );
}

#[test]
fn a_request_object_sent_as_an_array_is_refused() {
    // serde's derived decoding would read each of these from its fields in order.
    let window = r#"{"length":{"_tag":"Months","count":1},"anchor":null}"#;
    refuse_with::<ReserveRequest>(r#"["r1",{"tokens":1},{}]"#, &["expected an object"]);
    refuse_with::<SettleRequest>(r#"["r1",{"tokens":1}]"#, &["expected an object"]);
    refuse_with::<KeyRequest>(
        r#"["ci","spender",null,"production"]"#,
        &["expected an object"],
    );
    refuse_with::<MeterDefinition>(r#"["tokens","acme","tokens"]"#, &["expected an object"]);
    refuse_with::<Price>(r#"["tokens",0,1,1]"#, &["expected an object"]);
    refuse_with::<SetLimit>("[5]", &["expected an object"]);
    refuse_with::<BudgetDefinition>(
        &format!(r#"["b",["tokens"],"units",1,null,null,{{}},[],{window}]"#),
        &["expected an object"],
    );
    refuse_with::<RecordedBudget>(
        &format!(r#"["b",["tokens"],"units",null,1,null,null,{{}},[],{window}]"#),
        &["expected an object"],
    );
    // Inside a request too: a budget's window, and a tagged window length.
    refuse_with::<BudgetDefinition>(
        &budget_with(r#""meters":["t"],"unit":"units""#)
            .replace(window, r#"[{"_tag":"Months","count":1},null]"#),
        &["window", "expected an object"],
    );
    refuse_with::<WindowLength>(r#"["Months",1]"#, &["expected an object"]);
    refuse_with::<SpendQuery>("[[0,1]]", &["expected an object"]);
    refuse_with::<SpendFilter>(r#"[["nudge"]]"#, &["expected an object"]);
}

#[test]
fn a_persons_actor_records_what_they_acted_through_and_a_label_and_reads_rows_without_them() {
    // Rows written before either decode as a person with neither, and encode as they were.
    let old = accept::<Actor>(r#"{"_tag":"Person","user":"user_a"}"#);
    assert_eq!(old, Actor::person("user_a"));
    assert_eq!(encode(&old), r#"{"_tag":"Person","user":"user_a"}"#);

    let agent = Actor::person("user_a").through(Through::Agent {
        client: "Claude Code".to_owned(),
    });
    assert_eq!(
        encode(&agent),
        r#"{"_tag":"Person","user":"user_a","through":{"_tag":"Agent","client":"Claude Code"}}"#
    );
    let standing_in = Actor::person("user_s")
        .through(Through::Deployment {
            kind: Kind::parse("staff").unwrap(),
        })
        .labeled(ActorLabel::parse("Sam Lee (Example staff)").unwrap());
    let encoded = encode(&standing_in);
    assert_eq!(
        encoded,
        r#"{"_tag":"Person","user":"user_s","through":{"_tag":"Deployment","kind":"staff"},"label":"Sam Lee (Example staff)"}"#
    );
    assert_eq!(accept::<Actor>(&encoded), standing_in);
    // A key has neither.
    let key = Actor::Key {
        key: KeyId::parse("k1").unwrap(),
    };
    assert_eq!(key.clone().labeled(ActorLabel::parse("x").unwrap()), key);
    refuse_with::<Actor>(
        r#"{"_tag":"Person","user":"user_a","label":"two\nlines"}"#,
        &["label"],
    );
}

#[test]
fn the_deployment_acting_itself_is_recorded_by_its_label_and_names_no_person() {
    let job = Actor::deployment(ActorLabel::parse("Maintenance job").unwrap());
    let encoded = encode(&job);
    assert_eq!(
        encoded,
        r#"{"_tag":"Deployment","label":"Maintenance job"}"#
    );
    assert_eq!(accept::<Actor>(&encoded), job);
    // It acts through nothing, and a new label replaces its own.
    let through = job.clone().through(Through::Agent {
        client: "Claude Code".to_owned(),
    });
    assert_eq!(through, job);
    assert_eq!(
        job.labeled(ActorLabel::parse("Example Co").unwrap()),
        Actor::deployment(ActorLabel::parse("Example Co").unwrap())
    );
    // Its label is checked as a person's is, and it has no person to carry.
    refuse_with::<Actor>(r#"{"_tag":"Deployment"}"#, &["label"]);
    refuse_with::<Actor>(r#"{"_tag":"Deployment","label":""}"#, &["label"]);
    refuse_with::<Actor>(r#"{"_tag":"Deployment","label":"two\nlines"}"#, &["label"]);
    // Rows recorded before it still read as they were.
    for old in [
        r#"{"_tag":"Person","user":"user_a"}"#,
        r#"{"_tag":"Key","key":"k1"}"#,
    ] {
        assert_eq!(encode(&accept::<Actor>(old)), old);
    }
}

#[test]
fn a_deployments_entry_places_its_subject_in_its_summary_and_names_no_one_elsewhere() {
    let entry = |summary: &str, subject: Option<&str>, details: serde_json::Value| {
        DeploymentEntry::new(
            Kind::parse("access.granted").unwrap(),
            Summary::parse(summary).unwrap(),
            subject.map(|email| Email::parse(email).unwrap()),
            details,
        )
    };
    let change = entry(
        "granted {subject} read access",
        Some("ana@example.test"),
        serde_json::json!({ "role": "admin" }),
    )
    .unwrap()
    .into_change();
    let encoded = encode(&change);
    assert_eq!(
        encoded,
        r#"{"_tag":"Deployment","kind":"access.granted","summary":"granted {subject} read access","subject":"ana@example.test","details":{"role":"admin"}}"#
    );
    assert_eq!(accept::<Change>(&encoded), change);
    let unsubjected = entry("opened the organization", None, serde_json::json!({}))
        .unwrap()
        .into_change();
    assert!(encode(&unsubjected).contains(r#""subject":null"#));

    // A subject goes in its place once; without one there is no place; details are an object.
    for (summary, subject, details) in [
        (
            "granted someone access",
            Some("ana@example.test"),
            serde_json::json!({}),
        ),
        (
            "granted {subject} and {subject} access",
            Some("ana@example.test"),
            serde_json::json!({}),
        ),
        ("granted {subject} access", None, serde_json::json!({})),
        ("opened", None, serde_json::json!(["a"])),
    ] {
        assert!(entry(summary, subject, details).is_err(), "{summary}");
    }
    // A summary is one line, and a kind is an id.
    assert!(Summary::parse("two\nlines").is_err());
    assert!(Summary::parse("").is_err());
    assert!(Kind::parse("has spaces").is_err());
}

#[test]
fn a_deployments_entry_is_an_access_change_only_when_it_says_so_which_the_history_doesnt_record() {
    let entry = DeploymentEntry::new(
        Kind::parse("invitation.sent").unwrap(),
        Summary::parse("invited {subject} as an admin").unwrap(),
        Some(Email::parse("ana@example.test").unwrap()),
        serde_json::json!({}),
    )
    .unwrap();
    assert!(!entry.is_access_change());
    let marked = entry.clone().access_change();
    assert!(marked.is_access_change());
    assert_eq!(marked.into_change(), entry.into_change());
}

#[test]
fn tidegates_own_access_changes_are_people_and_keys() {
    let key = r#"{"id":"k1","name":"ci","role":"spender","app":null,"environment":"production"}"#;
    let member = r#"{"person":"user_a","email":"a@example.test","role":"member"}"#;
    for (json, access) in [
        (format!(r#"{{"_tag":"KeyCreated","key":{key}}}"#), true),
        (format!(r#"{{"_tag":"KeyRevoked","key":{key}}}"#), true),
        (format!(r#"{{"_tag":"MemberAdded","member":{member}}}"#), true),
        (format!(r#"{{"_tag":"MemberRemoved","member":{member}}}"#), true),
        (
            r#"{"_tag":"MemberRoleChanged","person":"user_a","email":"a@example.test","before":"member","after":"admin"}"#.to_owned(),
            true,
        ),
        (r#"{"_tag":"AlertAddressSet","address":"a@example.test"}"#.to_owned(), false),
        (
            r#"{"_tag":"Deployment","kind":"invitation.sent","summary":"invited {subject}","subject":"a@example.test","details":{}}"#.to_owned(),
            false,
        ),
    ] {
        assert_eq!(accept::<Change>(&json).changes_access(), access, "{json}");
    }
}

#[test]
fn slack_channel_changes_recorded_before_access_changes_read_as_without_them() {
    let added = accept::<Change>(
        r##"{"_tag":"SlackChannelAdded","workspace":"Acme","channel":"#sre","alerts":{"_tag":"All"}}"##,
    );
    assert_eq!(
        encode(&added),
        r##"{"_tag":"SlackChannelAdded","workspace":"Acme","channel":"#sre","alerts":{"_tag":"All"},"accessChanges":false}"##,
    );
    let changed = accept::<Change>(
        r##"{"_tag":"SlackChannelAlertsChanged","workspace":"Acme","channel":"#sre","before":{"_tag":"All"},"after":{"_tag":"None"},"accessChangesAfter":true}"##,
    );
    assert_eq!(
        encode(&changed),
        r##"{"_tag":"SlackChannelAlertsChanged","workspace":"Acme","channel":"#sre","before":{"_tag":"All"},"after":{"_tag":"None"},"accessChangesBefore":false,"accessChangesAfter":true}"##,
    );
}

#[test]
fn a_set_of_alerts_is_kept_sorted_and_refuses_duplicates_and_more_than_ten() {
    let set: SetAlerts = accept(
        r#"{"alerts":[{"kind":"pace","percent":90},{"kind":"spent","percent":100},{"kind":"spent","percent":50}]}"#,
    );
    assert_eq!(
        encode(&set.alerts),
        r#"[{"kind":"spent","percent":50},{"kind":"spent","percent":100},{"kind":"pace","percent":90}]"#
    );
    assert!(accept::<SetAlerts>(r#"{"alerts":[]}"#).alerts.is_empty());
    refuse::<SetAlerts>(
        r#"{"alerts":[{"kind":"spent","percent":80},{"kind":"spent","percent":80}]}"#,
    );
    let eleven: Vec<String> = (1..=11)
        .map(|percent| format!(r#"{{"kind":"spent","percent":{percent}}}"#))
        .collect();
    refuse::<SetAlerts>(&format!(r#"{{"alerts":[{}]}}"#, eleven.join(",")));
    let ten = &eleven[..10];
    assert_eq!(
        accept::<SetAlerts>(&format!(r#"{{"alerts":[{}]}}"#, ten.join(",")))
            .alerts
            .as_slice()
            .len(),
        10
    );
}

#[test]
fn an_alerts_percent_is_1_to_1000_and_its_kind_spent_or_pace() {
    for alert in [
        r#"{"kind":"spent","percent":1}"#,
        r#"{"kind":"pace","percent":1000}"#,
    ] {
        accept::<Alert>(alert);
    }
    for alert in [
        r#"{"kind":"spent","percent":0}"#,
        r#"{"kind":"spent","percent":1001}"#,
        r#"{"kind":"spent","percent":50.5}"#,
        r#"{"kind":"reached","percent":50}"#,
        r#"{"kind":"spent"}"#,
        r#"{"kind":"spent","percent":50,"to":"me"}"#,
    ] {
        refuse::<Alert>(alert);
    }
}

#[test]
fn a_members_alert_setting_is_true_false_or_null_and_never_absent() {
    assert_eq!(
        accept::<SetAlertPreference>(r#"{"setting":null}"#).setting,
        None
    );
    assert_eq!(
        accept::<SetAlertPreference>(r#"{"setting":false}"#).setting,
        Some(false)
    );
    refuse_with::<SetAlertPreference>("{}", &["setting"]);
}
