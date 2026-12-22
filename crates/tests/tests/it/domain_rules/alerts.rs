//! Budget alerts' rules: which budgets may have them, when one fires, whom it is mailed to, what
//! the mail says, and when a failed mail is tried again.

use tidegate_domain::ids::{Email, OrganizationName, TenantId};
use tidegate_domain::maps::Split;
use tidegate_domain::model::{
    Alert, AlertKind, BudgetDefinition, PersonRole, RecordedBudget, Window, WindowLength,
};
use tidegate_domain::num::{AlertPercent, Quantity};
use tidegate_domain::rules::alerts::{
    AddressOnFile, AlertMail, Fired, FiredAlert, Firing, FiringRange, Member, Reason, Recipient,
    alert_letter, allows_alerts, check, confirmation_letter, firing_range, recipients, retry_after,
};
use tidegate_domain::rules::totals::Total;
use tidegate_domain::site::Origin;

use super::{HOUR, utc};
use crate::support::accept;

const DAY: i64 = 24 * HOUR;

fn alert(kind: AlertKind, percent: i64) -> Alert {
    Alert {
        kind,
        percent: AlertPercent::try_from(percent).unwrap(),
    }
}

fn spent(percent: i64) -> Alert {
    alert(AlertKind::Spent, percent)
}

fn pace(percent: i64) -> Alert {
    alert(AlertKind::Pace, percent)
}

fn limit(quantity: u64) -> Quantity {
    Quantity::new(quantity).unwrap()
}

/// A ten-day window from the epoch.
const TEN_DAYS: Window = Window {
    start: 0,
    end: 10 * DAY,
};

#[test]
fn budgets_of_a_day_or_longer_may_have_alerts() {
    let length = |json: &str| accept::<WindowLength>(json);
    assert!(!allows_alerts(length(
        r#"{"_tag":"Duration","milliseconds":86399999}"#
    )));
    assert!(allows_alerts(length(
        r#"{"_tag":"Duration","milliseconds":86400000}"#
    )));
    assert!(allows_alerts(length(r#"{"_tag":"Months","count":1}"#)));
}

#[test]
fn a_spent_alert_fires_once_spend_reaches_its_percent_of_the_limit() {
    let check_at = |alert: Alert, total: u64, of: u64| {
        check(alert, TEN_DAYS, DAY, Total::from(total), limit(of))
    };
    assert_eq!(check_at(spent(100), 999, 1000), None);
    assert_eq!(check_at(spent(100), 1000, 1000), Some(Fired::Spent));
    assert_eq!(check_at(spent(80), 800, 1000), Some(Fired::Spent));
    assert_eq!(check_at(spent(150), 1499, 1000), None);
    assert_eq!(check_at(spent(150), 1500, 1000), Some(Fired::Spent));
    // No spend fires nothing, even against a limit of 0; any spend past a limit of 0 fires.
    assert_eq!(check_at(spent(100), 0, 0), None);
    assert_eq!(check_at(spent(100), 1, 0), Some(Fired::Spent));
}

#[test]
fn a_pace_alert_fires_once_a_tenth_of_the_window_projects_spend_to_its_percent() {
    let check_at =
        |now: i64, total: u64| check(pace(100), TEN_DAYS, now, Total::from(total), limit(1000));
    // Before a tenth of the window has passed, no spend fires it.
    assert_eq!(check_at(DAY - 1, 999), None);
    // At a tenth: 100 a day for ten days is the limit, exactly.
    assert_eq!(check_at(DAY, 99), None);
    assert_eq!(
        check_at(DAY, 100),
        Some(Fired::Pace {
            reaches_at: 10 * DAY
        })
    );
    // 200 in the first day reaches it halfway through.
    assert_eq!(
        check_at(DAY, 200),
        Some(Fired::Pace {
            reaches_at: 5 * DAY
        })
    );
    // Spend already at the threshold is the spent alert's to report, not the pace alert's.
    assert_eq!(check_at(DAY, 1000), None);
    assert_eq!(check_at(DAY, 0), None);
}

#[test]
fn an_alerts_range_starts_at_the_least_spend_it_fires_for() {
    let range = |alert, now, of| firing_range(alert, TEN_DAYS, now, limit(of));
    // 33% of 1,000 is 330, and of 10 is 3.3, which only 4 whole units reach.
    let spent_33 = |least| Some(FiringRange { least, below: None });
    assert_eq!(range(spent(33), DAY, 1000), spent_33(330));
    assert_eq!(range(spent(33), DAY, 10), spent_33(4));
    assert_eq!(range(spent(100), DAY, 0), spent_33(1));
    // Three days in, 300 is on pace for 1,000, and 1,000 has reached it.
    assert_eq!(
        range(pace(100), 3 * DAY, 1000),
        Some(FiringRange {
            least: 300,
            below: Some(1000)
        })
    );
    assert_eq!(range(pace(100), DAY - 1, 1000), None);
    // The largest limit, percent, and window there are.
    let century = Window {
        start: 0,
        end: 36_525 * DAY,
    };
    let most = Quantity::MAX;
    assert_eq!(
        firing_range(pace(1000), century, century.end - 1, most).map(|range| range.below),
        Some(Some(i64::try_from(most.get()).unwrap() * 10))
    );
}

/// `alert`, fired for `firings` and no more splits.
fn fired_for(alert: Alert, firings: Vec<Firing>) -> FiredAlert {
    FiredAlert {
        alert,
        splits: firings.len(),
        firings,
    }
}

fn email(address: &str) -> Email {
    Email::parse(address).unwrap()
}

fn member(address: &str, role: PersonRole, setting: Option<bool>, signed_in: bool) -> Member {
    Member {
        email: email(address),
        role,
        setting,
        signed_in,
    }
}

fn to(address: &str, reason: Reason) -> Recipient {
    Recipient {
        email: email(address),
        reason,
    }
}

#[test]
fn without_a_confirmed_address_admins_get_alerts_and_members_choose_to() {
    let members = [
        member("ada@example.test", PersonRole::Admin, None, true),
        member("bo@example.test", PersonRole::Admin, Some(false), true),
        member("max@example.test", PersonRole::Member, None, true),
        member("mia@example.test", PersonRole::Member, Some(true), true),
    ];
    let unconfirmed = AddressOnFile {
        address: email("alerts@example.test"),
        confirmed: false,
    };
    for address in [None, Some(&unconfirmed)] {
        assert_eq!(
            recipients(address, &members),
            [
                to("ada@example.test", Reason::Member),
                to("mia@example.test", Reason::Member),
            ],
            "{address:?}"
        );
    }
}

#[test]
fn a_confirmed_address_comes_first_and_admins_then_choose_to_get_alerts() {
    let address = AddressOnFile {
        address: email("alerts@example.test"),
        confirmed: true,
    };
    let members = [
        member("ada@example.test", PersonRole::Admin, None, true),
        member("bo@example.test", PersonRole::Admin, Some(true), true),
        member("alerts@example.test", PersonRole::Member, Some(true), true),
    ];
    assert_eq!(
        recipients(Some(&address), &members),
        [
            to("alerts@example.test", Reason::Address),
            to("bo@example.test", Reason::Member),
        ]
    );
}

#[test]
fn no_one_who_has_never_signed_in_is_mailed_whatever_their_setting() {
    let members = [
        member("ada@example.test", PersonRole::Admin, None, false),
        member("mia@example.test", PersonRole::Member, Some(true), false),
    ];
    assert_eq!(recipients(None, &members), []);
}

/// A budget as `json` defines it, named by its id unless it has a `name`.
fn budget(json: &str) -> BudgetDefinition {
    accept::<RecordedBudget>(json).0
}

fn origin() -> Origin {
    Origin::parse("https://tidegate.example.test").unwrap()
}

fn organization() -> OrganizationName {
    accept(r#""Attune""#)
}

fn tenant() -> TenantId {
    accept(r#""org_attune""#)
}

fn split_of(team: &str) -> Split {
    accept(&format!(r#"{{"team":"{team}"}}"#))
}

#[test]
fn an_alert_mail_says_what_was_spent_of_the_limit_and_where_to_see_it() {
    let budget = budget(
        r#"{"id":"openai-monthly","name":"OpenAI – monthly","meters":["gpt"],"unit":"microdollars","limit":500000000,
            "app":null,"environment":null,"labels":{},"splitBy":[],
            "window":{"length":{"_tag":"Months","count":1},"anchor":null}}"#,
    );
    let organization = organization();
    let origin = origin();
    let fired = [fired_for(
        spent(100),
        vec![Firing {
            split: Split::empty(),
            spent: Total::from(512_345_678_u64),
            reaches_at: None,
        }],
    )];
    let tenant = tenant();
    let mail = AlertMail {
        tenant: &tenant,
        organization: &organization,
        budget: &budget,
        window: Window {
            start: utc("2026-12-01T00:00:00Z"),
            end: utc("2027-01-01T00:00:00Z"),
        },
        fired: &fired,
        origin: &origin,
    };

    let letter = alert_letter(&mail, Reason::Member);

    assert_eq!(
        letter.subject,
        "[Tidegate] OpenAI – monthly reached 100% of its limit"
    );
    assert_eq!(
        letter.body,
        "OpenAI – monthly is a budget of Attune on Tidegate. Its limit is $500.00 a window; this \
         window runs from 2026-12-01 00:00 UTC to 2027-01-01 00:00 UTC.\n\
         \n\
         Reached 100% of its limit:\n\
         - $512.35 spent, 102% of the limit.\n\
         \n\
         See the budget: https://tidegate.example.test/budgets?organization=org_attune#budget-openai-monthly\n\
         \n\
         --\n\
         You get this because you're a member of Attune on Tidegate with budget alerts on. To \
         stop them, turn budget alerts off in your settings: \
         https://tidegate.example.test/settings/account?organization=org_attune\n"
    );
    // To the alert address, the footer says why it gets it instead.
    let footer = alert_letter(&mail, Reason::Address).body;
    assert!(
        footer.ends_with(
            "--\nYou get this because this is Attune's alert address on Tidegate. An admin can \
             change the organization's alert address in its settings.\n"
        ),
        "{footer}"
    );
}

#[test]
fn an_alert_mail_leads_with_spend_reached_and_lists_the_first_splits_with_their_pace() {
    let budget = budget(
        r#"{"id":"search","meters":["gpt-input"],"unit":"units","limit":10000,
            "app":null,"environment":null,"labels":{},"splitBy":["team"],
            "window":{"length":{"_tag":"Months","count":1},"anchor":null}}"#,
    );
    let organization = organization();
    let origin = origin();
    let start = utc("2026-12-01T00:00:00Z");
    // 4,000 teams on pace to reach the limit, of which the job answers the busiest 22; and one
    // past 80% of it.
    let on_pace = FiredAlert {
        splits: 4_000,
        ..fired_for(
            pace(100),
            (0..22_u64)
                .map(|team| Firing {
                    split: split_of(&format!("t{team:02}")),
                    spent: Total::from(5_000 - team),
                    reaches_at: Some(start + 20 * DAY),
                })
                .collect(),
        )
    };
    let past = fired_for(
        spent(80),
        vec![Firing {
            split: split_of("search"),
            spent: Total::from(8_100_u64),
            reaches_at: None,
        }],
    );
    let fired = [on_pace, past];
    let tenant = tenant();
    let mail = AlertMail {
        tenant: &tenant,
        organization: &organization,
        budget: &budget,
        window: Window {
            start,
            end: utc("2027-01-01T00:00:00Z"),
        },
        fired: &fired,
        origin: &origin,
    };

    let letter = alert_letter(&mail, Reason::Member);

    assert_eq!(letter.subject, "[Tidegate] search reached 80% of its limit");
    let body = letter.body;
    let reached = body.find("Reached 80% of its limit:\n- team=search: 8,100 gpt-input units spent, 81% of the limit.\n");
    let on_pace = body.find(
        "On pace to reach 100% of its limit before it resets:\n\
         - team=t00: 5,000 gpt-input units spent, 50% of the limit. At this pace, it reaches \
         100% around 2026-12-21, 11 days before it resets.\n",
    );
    assert!(reached.is_some() && on_pace.is_some(), "{body}");
    assert!(reached < on_pace, "{body}");
    assert!(body.contains("- team=t19: "), "{body}");
    assert!(!body.contains("- team=t20: "), "{body}");
    assert!(body.contains("- and 3980 more.\n"), "{body}");
}

#[test]
fn a_pace_alert_alone_says_it_is_on_pace() {
    let budget = budget(
        r#"{"id":"daily","meters":["gpt"],"unit":"units","limit":100,
            "app":null,"environment":null,"labels":{},"splitBy":[],
            "window":{"length":{"_tag":"Duration","milliseconds":86400000},"anchor":0}}"#,
    );
    let organization = organization();
    let origin = origin();
    let fired = [fired_for(
        pace(90),
        vec![Firing {
            split: Split::empty(),
            spent: Total::from(30_u64),
            reaches_at: Some(18 * HOUR),
        }],
    )];
    let tenant = tenant();
    let mail = AlertMail {
        tenant: &tenant,
        organization: &organization,
        budget: &budget,
        window: Window { start: 0, end: DAY },
        fired: &fired,
        origin: &origin,
    };

    let letter = alert_letter(&mail, Reason::Member);

    assert_eq!(
        letter.subject,
        "[Tidegate] daily is on pace to reach 90% before it resets"
    );
    assert!(
        letter.body.contains(
            "- 30 gpt units spent, 30% of the limit. At this pace, it reaches 90% around \
             1970-01-01, less than a day before it resets.\n"
        ),
        "{}",
        letter.body
    );
}

#[test]
fn a_confirmation_mail_carries_its_link_and_says_how_long_it_works() {
    let letter = confirmation_letter(
        &organization(),
        &email("alerts@example.test"),
        &origin(),
        "tgv_abc",
    );
    assert_eq!(
        letter.subject,
        "[Tidegate] Confirm alerts@example.test for Attune's budget alerts"
    );
    assert!(
        letter
            .body
            .contains("\nhttps://tidegate.example.test/confirm-alert-address?token=tgv_abc\n"),
        "{}",
        letter.body
    );
    assert!(letter.body.contains("7 days"), "{}", letter.body);
}

#[test]
fn a_failed_mail_waits_a_minute_doubling_to_an_hour_and_is_given_up_on_its_eighth_try() {
    let waits: Vec<Option<i64>> = (1..=8).map(retry_after).collect();
    let minute = 60_000;
    assert_eq!(
        waits,
        [
            Some(minute),
            Some(2 * minute),
            Some(4 * minute),
            Some(8 * minute),
            Some(16 * minute),
            Some(32 * minute),
            Some(60 * minute),
            None,
        ]
    );
}
