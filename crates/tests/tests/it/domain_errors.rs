//! Error envelopes: `{"_tag", "message", ...fields}`, with each tag's status.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde_json::json;
use tidegate_domain::errors::{
    AgentNotFound, AlreadySettled, AppHasKeys, AppHasSpend, AppNotFound, BadRequest,
    BudgetConflict, BudgetNotFound, Denied, ErrorEnvelope, Forbidden, Internal, KeyNotFound,
    LastAdmin, MemberConflict, MemberNotFound, MembershipNeedsAcceptance, MeterConflict,
    MeterHasSpend, MeterNotFound, MetersMismatch, MethodNotAllowed, NotFound, PayloadTooLarge,
    PriceConflict, PriceNotFound, ReservationConflict, ReservationNotFound, ReserveError,
    Unauthorized, UnknownApp, UnknownMeter, UnsupportedMediaType,
};
use tidegate_domain::ids::{
    AppId, BudgetId, BudgetName, Email, GrantId, KeyId, LabelKey, LabelValue, MeterId, PersonId,
    ReservationId,
};
use tidegate_domain::maps::Split;
use tidegate_domain::model::{BudgetUnit, Window};
use tidegate_domain::num::Timestamp;

use crate::support::encode;

/// Asserts `error` is answered with `status`, and encodes as its envelope: `_tag` first, then a
/// non-empty `message`, then exactly `fields` (each value as JSON text), in order.
fn check(error: &impl ErrorEnvelope, status: u16, tag: &str, fields: &[(&str, &str)]) {
    assert_eq!(error.status().as_u16(), status, "{tag}'s status");
    assert_eq!(error.tag(), tag);
    let message = error.message();
    assert!(!message.is_empty(), "{tag} has a message");
    let mut expected = format!(r#"{{"_tag":{},"message":{}"#, json!(tag), json!(message));
    for (name, value) in fields {
        write!(expected, ",{}:{}", json!(name), value).unwrap();
    }
    expected.push('}');
    assert_eq!(encode(error), expected);
}

fn budget() -> BudgetId {
    BudgetId::parse("daily").unwrap()
}

fn meter() -> MeterId {
    MeterId::parse("tokens").unwrap()
}

fn app() -> AppId {
    AppId::parse("web").unwrap()
}

fn reservation() -> ReservationId {
    ReservationId::parse("r1").unwrap()
}

fn person() -> PersonId {
    PersonId::parse("user_a").unwrap()
}

#[test]
fn denied_names_the_budget_and_what_it_held() {
    let split = Split::new(BTreeMap::from([(
        LabelKey::parse("team").unwrap(),
        LabelValue::parse("search").unwrap(),
    )]))
    .unwrap();
    // A day's window: Dec 4, 2026, to Dec 5.
    let window = Window {
        start: 1_796_342_400_000,
        end: 1_796_428_800_000,
    };
    let denied = Denied {
        budget: budget(),
        budget_name: BudgetName::parse("daily").unwrap(),
        split,
        window,
        unit: BudgetUnit::Microdollars,
        limit: 15_000_000,
        spent: 14_950_000,
        requested: 120_000,
        frozen: false,
        meter: None,
        scheduled: true,
    };
    check(
        &denied,
        429,
        "Denied",
        &[
            ("budget", r#""daily""#),
            ("budgetName", r#""daily""#),
            ("split", r#"{"team":"search"}"#),
            ("window", r#"{"start":1796342400000,"end":1796428800000}"#),
            ("unit", r#""microdollars""#),
            ("limit", "15000000"),
            ("spent", "14950000"),
            ("requested", "120000"),
            ("frozen", "false"),
        ],
    );
    assert_eq!(
        denied.message(),
        "budget daily has spent $14.95 of its $15.00 limit for team=search in this window, so it \
         refused $0.12 more. It resets Dec 5, 2026, 00:00 UTC."
    );
    // A budget that doesn't split names no one's spend.
    let whole = Denied {
        split: Split::empty(),
        ..denied.clone()
    };
    assert_eq!(
        whole.message(),
        "budget daily has spent $14.95 of its $15.00 limit in this window, so it refused $0.12 \
         more. It resets Dec 5, 2026, 00:00 UTC."
    );
    // It names the budget by its name, quoted when the name isn't as plain as an id.
    let named = Denied {
        budget_name: BudgetName::parse("OpenAI – monthly").unwrap(),
        ..whole.clone()
    };
    assert_eq!(
        named.message(),
        "budget \"OpenAI – monthly\" has spent $14.95 of its $15.00 limit in this window, so it \
         refused $0.12 more. It resets Dec 5, 2026, 00:00 UTC."
    );
    // Under a cent, a refusal reads as finely as it needs, never as nothing.
    let sliver = Denied {
        spent: 14_999_999,
        requested: 1_500,
        ..whole.clone()
    };
    assert_eq!(
        sliver.message(),
        "budget daily has spent $14.999999 of its $15.00 limit in this window, so it refused \
         $0.0015 more. It resets Dec 5, 2026, 00:00 UTC."
    );
    // A budget in units counts in its meter's, by name.
    let units = Denied {
        unit: BudgetUnit::Units,
        limit: 5_000,
        spent: 4_980,
        requested: 30,
        meter: Some(MeterId::parse("serp.searches").unwrap()),
        scheduled: true,
        ..whole.clone()
    };
    // Its envelope has the same fields: the meter is the message's alone.
    check(
        &units,
        429,
        "Denied",
        &[
            ("budget", r#""daily""#),
            ("budgetName", r#""daily""#),
            ("split", "{}"),
            ("window", r#"{"start":1796342400000,"end":1796428800000}"#),
            ("unit", r#""units""#),
            ("limit", "5000"),
            ("spent", "4980"),
            ("requested", "30"),
            ("frozen", "false"),
        ],
    );
    assert_eq!(
        units.message(),
        "budget daily has 4,980 of its 5,000 serp.searches spent in this window, so it refused 30 \
         more. It resets Dec 5, 2026, 00:00 UTC."
    );
    // A window that ends between minutes resets to the second.
    let anchored = Denied {
        window: Window {
            start: 1_796_376_615_000,
            end: 1_796_463_015_000,
        },
        ..units.clone()
    };
    assert!(
        anchored
            .message()
            .ends_with("It resets Dec 5, 2026, 09:30:15 UTC."),
        "{}",
        anchored.message()
    );
    // A budget never yet charged, with no anchor, has no window of its own to reset.
    let unscheduled = Denied {
        scheduled: false,
        ..units.clone()
    };
    assert_eq!(
        unscheduled.message(),
        "budget daily has 4,980 of its 5,000 serp.searches spent in this window, so it refused 30 \
         more."
    );
    // A frozen budget refuses whatever its spend, and says so instead; no reset frees it.
    let frozen = Denied {
        frozen: true,
        ..denied
    };
    assert_eq!(
        frozen.message(),
        "budget daily is frozen, so it refuses every reservation it counts"
    );
}

#[test]
fn not_found_errors_are_404_naming_what_is_missing() {
    let starts_at = Timestamp::new(7).unwrap();
    check(
        &BudgetNotFound { id: budget() },
        404,
        "BudgetNotFound",
        &[("id", r#""daily""#)],
    );
    check(
        &ReservationNotFound { id: reservation() },
        404,
        "ReservationNotFound",
        &[("id", r#""r1""#)],
    );
    check(
        &MeterNotFound { id: meter() },
        404,
        "MeterNotFound",
        &[("id", r#""tokens""#)],
    );
    check(
        &PriceNotFound {
            meter: meter(),
            starts_at,
        },
        404,
        "PriceNotFound",
        &[("meter", r#""tokens""#), ("startsAt", "7")],
    );
    check(
        &AppNotFound { id: app() },
        404,
        "AppNotFound",
        &[("id", r#""web""#)],
    );
    check(
        &KeyNotFound {
            id: KeyId::parse("k1").unwrap(),
        },
        404,
        "KeyNotFound",
        &[("id", r#""k1""#)],
    );
    check(
        &MemberNotFound { person: person() },
        404,
        "MemberNotFound",
        &[("person", r#""user_a""#)],
    );
    check(
        &AgentNotFound {
            id: GrantId::parse("grant_a1").unwrap(),
        },
        404,
        "AgentNotFound",
        &[("id", r#""grant_a1""#)],
    );
}

#[test]
fn conflicts_are_409() {
    let starts_at = Timestamp::new(7).unwrap();
    check(
        &MeterConflict { id: meter() },
        409,
        "MeterConflict",
        &[("id", r#""tokens""#)],
    );
    check(
        &MeterHasSpend { id: meter() },
        409,
        "MeterHasSpend",
        &[("id", r#""tokens""#)],
    );
    check(
        &AppHasSpend { id: app() },
        409,
        "AppHasSpend",
        &[("id", r#""web""#)],
    );
    check(
        &AppHasKeys { id: app() },
        409,
        "AppHasKeys",
        &[("id", r#""web""#)],
    );
    check(
        &PriceConflict {
            meter: meter(),
            starts_at,
        },
        409,
        "PriceConflict",
        &[("meter", r#""tokens""#), ("startsAt", "7")],
    );
    check(
        &BudgetConflict { id: budget() },
        409,
        "BudgetConflict",
        &[("id", r#""daily""#)],
    );
    check(
        &ReservationConflict { id: reservation() },
        409,
        "ReservationConflict",
        &[("id", r#""r1""#)],
    );
    check(
        &AlreadySettled { id: reservation() },
        409,
        "AlreadySettled",
        &[("id", r#""r1""#)],
    );
    check(
        &MemberConflict {
            email: Email::parse("a@b.co").unwrap(),
        },
        409,
        "MemberConflict",
        &[("email", r#""a@b.co""#)],
    );
    check(
        &LastAdmin { person: person() },
        409,
        "LastAdmin",
        &[("person", r#""user_a""#)],
    );
}

#[test]
fn unknown_references_are_422() {
    check(
        &UnknownMeter { meter: meter() },
        422,
        "UnknownMeter",
        &[("meter", r#""tokens""#)],
    );
    check(
        &UnknownApp { app: app() },
        422,
        "UnknownApp",
        &[("app", r#""web""#)],
    );
    check(
        &MetersMismatch { id: reservation() },
        422,
        "MetersMismatch",
        &[("id", r#""r1""#)],
    );
}

#[test]
fn transport_errors_carry_only_their_tag_and_message() {
    check(&Unauthorized {}, 401, "Unauthorized", &[]);
    check(&Forbidden {}, 403, "Forbidden", &[]);
    check(&NotFound {}, 404, "NotFound", &[]);
    check(&MethodNotAllowed {}, 405, "MethodNotAllowed", &[]);
    check(&Internal {}, 500, "Internal", &[]);
    check(
        &BadRequest::new("body.id: \"bad id\" is not an app id"),
        400,
        "BadRequest",
        &[],
    );
    check(
        &UnsupportedMediaType::new(Some("text/plain")),
        415,
        "UnsupportedMediaType",
        &[],
    );
    check(&PayloadTooLarge {}, 413, "PayloadTooLarge", &[]);
}

#[test]
fn a_membership_that_needs_acceptance_says_the_policys_own_words() {
    let refusal = MembershipNeedsAcceptance::new("Ask them to accept first.");
    check(&refusal, 409, "MembershipNeedsAcceptance", &[]);
    assert_eq!(refusal.message(), "Ask them to accept first.");
}

#[test]
fn a_bad_request_says_what_was_wrong_and_a_failure_says_nothing() {
    let bad = BadRequest::new("body.labels: key \"bad key\" is not a label key");
    assert_eq!(
        bad.message(),
        "body.labels: key \"bad key\" is not a label key"
    );
    assert!(
        UnsupportedMediaType::new(Some("text/plain"))
            .message()
            .contains("not \"text/plain\"")
    );
    // The client's header is repeated quoted and cut short, as any refused value is.
    let long = format!("text/{}", "x".repeat(500));
    let message = UnsupportedMediaType::new(Some(&long)).message();
    assert!(message.len() < 200, "{message}");
    assert!(
        UnsupportedMediaType::new(None)
            .message()
            .contains("application/json")
    );
}

#[test]
fn an_operations_error_encodes_as_the_tag_it_holds() {
    let error = ReserveError::UnknownMeter(UnknownMeter { meter: meter() });
    assert_eq!(error.status().as_u16(), 422);
    assert_eq!(error.tag(), "UnknownMeter");
    assert_eq!(encode(&error), encode(&UnknownMeter { meter: meter() }));
}
