//! Budget alerts in the store (DESIGN.md, "Alerts"): a budget's alerts and their history, the
//! job that fires them and queues their mail, whom it mails, a member's own setting, the
//! organization's alert address and its confirmation, and the outbox the sender drains.

use serde_json::{Value, json};
use sqlx::PgPool;
use tidegate_domain::access::{Caller, Refused};
use tidegate_domain::errors::{SetAlertAddressError, SetBudgetAlertsError, TooManyConfirmations};
use tidegate_domain::ids::{Email, PersonId};
use tidegate_domain::model::{
    AlertAddress, AlertPreference, AlertSet, BudgetState, BudgetStatus, KeyRole,
};
use tidegate_domain::num::Quantity;
use tidegate_domain::rules::alerts::{
    ALERT_COOLDOWN_MS, FIRED_SPLITS, MAIL_KEPT_MS, MAIL_LEASE_MS,
};
use tidegate_domain::site::Origin;
use tidegate_store::clock::Clock;
use tidegate_store::ledger::{AlertsChecked, Deliveries, check_alerts, confirm_alert_address};
use tidegate_store::outbox::{Failed, Outbox, Retry};
use tidegate_store::tenants::Tenant;

use crate::store_ledger_fixture::{
    DAY, HOUR, MEMBER_EACH, Org, admin, admin_id, allowed, create_key, decode, make_reservations,
    member, member_id, october, refusal,
};

/// How a deployment that sends mail and posts nothing to Slack delivers.
const MAIL: Deliveries = Deliveries {
    mail: true,
    slack: false,
};

pub fn origin() -> Origin {
    Origin::parse("https://tidegate.example.test").unwrap()
}

fn alerts(json: Value) -> AlertSet {
    decode(json)
}

/// An organization with a manager key and a meter, `tokens`, on a clock the test sets.
pub struct Watched {
    pub org: Org,
    pub manager: Caller,
    pub clock: Clock,
}

impl Watched {
    pub async fn new(now: i64) -> Self {
        let org = Org::new(now).await;
        let manager = create_key(&org.tenant(), "manager", KeyRole::Manager, None, None).await;
        let meter = decode(json!({ "id": "tokens", "vendor": "acme", "vendorMeter": "tokens" }));
        allowed(org.tenant().define_meter(&manager, &meter).await).unwrap();
        let clock = Clock::new(org.clock.clone());
        Self {
            org,
            manager,
            clock,
        }
    }

    pub fn tenant(&self) -> Tenant<'_> {
        self.org.tenant()
    }

    pub fn pool(&self) -> &PgPool {
        &self.org.database.pool
    }

    /// Defines a budget of `tokens` in units, with no labels or split, and day-long windows from
    /// October 1, unless `fields` say otherwise.
    pub async fn budget(&self, id: &str, limit: u64, fields: Value) -> BudgetState {
        let mut definition = json!({
            "id": id, "meters": ["tokens"], "unit": "units", "limit": limit,
            "labels": {}, "splitBy": [],
            "window": { "length": { "_tag": "Duration", "milliseconds": DAY }, "anchor": october() },
        });
        for (key, value) in fields.as_object().unwrap() {
            definition[key] = value.clone();
        }
        allowed(
            self.tenant()
                .define_budget(&self.manager, &decode(definition))
                .await,
        )
        .unwrap()
    }

    pub async fn reserve(&self, id: &str, quantity: u64, labels: Value) {
        let request =
            decode(json!({ "id": id, "quantities": { "tokens": quantity }, "labels": labels }));
        allowed(self.tenant().reserve(&self.manager, &request).await)
            .unwrap_or_else(|error| panic!("reserving {id}: {error:?}"));
    }

    async fn set_alerts(
        &self,
        budget: &str,
        set: Value,
    ) -> Result<BudgetState, SetBudgetAlertsError> {
        allowed(
            self.tenant()
                .set_budget_alerts(&admin(), &decode(json!(budget)), &alerts(set))
                .await,
        )
    }

    async fn set_limit(&self, budget: &str, limit: u64) {
        allowed(
            self.tenant()
                .set_budget_limit(
                    &admin(),
                    &decode(json!(budget)),
                    Quantity::new(limit).unwrap(),
                )
                .await,
        )
        .unwrap();
    }

    async fn set_status(&self, budget: &str, status: BudgetStatus) {
        allowed(
            self.tenant()
                .set_budget_status(&admin(), &decode(json!(budget)), status)
                .await,
        )
        .unwrap();
    }

    /// The job's pass, as a deployment that sends mail and no Slack runs it.
    async fn check(&self) -> AlertsChecked {
        let checked = check_alerts(self.pool(), &self.clock, &origin(), MAIL)
            .await
            .unwrap();
        assert!(checked.failures.is_empty(), "{checked:?}");
        checked
    }

    /// Records that `person` has signed in, as a sign-in does.
    pub async fn sign_in(&self, person: &PersonId) {
        sqlx::query(
            "INSERT INTO person_identities (provider, subject, person_id, created_at)
             VALUES ('google', $1, $1, 0)",
        )
        .bind(person.as_str())
        .execute(self.pool())
        .await
        .unwrap();
    }

    /// Each mail in the outbox, in the order queued: its recipient, subject, and kind.
    async fn outbox(&self) -> Vec<(String, String, String)> {
        sqlx::query_as("SELECT recipient, subject, kind FROM outbox ORDER BY id")
            .fetch_all(self.pool())
            .await
            .unwrap()
    }

    async fn bodies(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT body FROM outbox ORDER BY id")
            .fetch_all(self.pool())
            .await
            .unwrap()
    }

    /// The tags of the organization's history, oldest first.
    pub async fn history(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT change->>'_tag' FROM changes WHERE tenant_id = $1 ORDER BY sequence",
        )
        .bind(self.org.id.as_str())
        .fetch_all(self.pool())
        .await
        .unwrap()
    }
}

fn mail(recipient: &str, subject: &str, kind: &str) -> (String, String, String) {
    (recipient.to_owned(), subject.to_owned(), kind.to_owned())
}

// A budget's alerts.

#[tokio::test]
async fn a_new_budget_has_the_default_alerts_unless_its_windows_are_shorter_than_a_day() {
    let watched = Watched::new(october() + 9 * HOUR).await;

    let daily = watched.budget("daily", 100, json!({})).await;
    let monthly = watched
        .budget(
            "monthly",
            100,
            json!({ "window": { "length": { "_tag": "Months", "count": 1 }, "anchor": null } }),
        )
        .await;
    let hourly = watched
        .budget(
            "hourly",
            100,
            json!({ "window": { "length": { "_tag": "Duration", "milliseconds": HOUR }, "anchor": null } }),
        )
        .await;

    assert_eq!(daily.alerts, AlertSet::defaults());
    assert_eq!(monthly.alerts, AlertSet::defaults());
    assert!(hourly.alerts.is_empty());
    // Reads answer them too.
    let read = allowed(
        watched
            .tenant()
            .budget(&member(), &decode(json!("daily")))
            .await,
    )
    .unwrap();
    assert_eq!(read.alerts, AlertSet::defaults());
}

#[tokio::test]
async fn setting_a_budgets_alerts_records_a_change_only_when_they_change() {
    let watched = Watched::new(october() + 9 * HOUR).await;
    watched.budget("daily", 100, json!({})).await;
    let before = watched.history().await;

    let set = watched
        .set_alerts(
            "daily",
            json!([{ "kind": "spent", "percent": 50 }, { "kind": "spent", "percent": 90 }]),
        )
        .await
        .unwrap();
    let again = watched
        .set_alerts(
            "daily",
            json!([{ "kind": "spent", "percent": 90 }, { "kind": "spent", "percent": 50 }]),
        )
        .await
        .unwrap();

    assert_eq!(set, again);
    assert_eq!(
        set.alerts,
        alerts(json!([{ "kind": "spent", "percent": 50 }, { "kind": "spent", "percent": 90 }]))
    );
    let after = watched.history().await;
    assert_eq!(after.len(), before.len() + 1, "{after:?}");
    let change: Value = sqlx::query_scalar(
        "SELECT change FROM changes WHERE tenant_id = $1 ORDER BY sequence DESC LIMIT 1",
    )
    .bind(watched.org.id.as_str())
    .fetch_one(watched.pool())
    .await
    .unwrap();
    assert_eq!(
        change,
        json!({
            "_tag": "BudgetAlertsChanged", "budget": "daily",
            "before": [{ "kind": "spent", "percent": 100 }, { "kind": "pace", "percent": 100 }],
            "after": [{ "kind": "spent", "percent": 50 }, { "kind": "spent", "percent": 90 }],
        })
    );
    // None at all is a change too, and the budget then fires nothing.
    let none = watched.set_alerts("daily", json!([])).await.unwrap();
    assert!(none.alerts.is_empty());
    watched.reserve("r1", 100, json!({})).await;
    assert_eq!(watched.check().await.budgets, 0);
}

#[tokio::test]
async fn setting_alerts_is_refused_a_reader_an_unknown_budget_and_one_shorter_than_a_day() {
    let watched = Watched::new(october() + 9 * HOUR).await;
    watched
        .budget(
            "hourly",
            100,
            json!({ "window": { "length": { "_tag": "Duration", "milliseconds": HOUR }, "anchor": null } }),
        )
        .await;
    let set = alerts(json!([{ "kind": "spent", "percent": 100 }]));

    assert_eq!(
        refusal(
            watched
                .tenant()
                .set_budget_alerts(&member(), &decode(json!("hourly")), &set)
                .await
        ),
        Err(Refused::Forbidden)
    );
    assert!(matches!(
        watched.set_alerts("nope", json!([])).await,
        Err(SetBudgetAlertsError::BudgetNotFound(_))
    ));
    assert!(matches!(
        watched
            .set_alerts("hourly", json!([{ "kind": "spent", "percent": 100 }]))
            .await,
        Err(SetBudgetAlertsError::AlertsNeedDailyWindows(_))
    ));
    // Taking none from it is no change, and refused nothing.
    assert!(
        watched
            .set_alerts("hourly", json!([]))
            .await
            .unwrap()
            .alerts
            .is_empty()
    );
}

// The job.

#[tokio::test]
async fn an_alert_fires_once_a_window_and_again_at_a_new_limit_or_in_the_next_window() {
    let watched = Watched::new(october() + 9 * HOUR).await;
    watched.sign_in(&admin_id()).await;
    watched.budget("daily", 10, json!({})).await;
    watched.reserve("r1", 10, json!({})).await;

    let first = watched.check().await;
    let second = watched.check().await;

    assert_eq!((first.budgets, first.fired, first.mailed), (1, 1, 1));
    assert_eq!((second.fired, second.mailed), (0, 0));
    assert_eq!(
        watched.outbox().await,
        [mail(
            "admin@example.test",
            "[Tidegate] daily reached 100% of its limit",
            "budget_alert"
        )]
    );

    // A higher limit arms them again: the spend is now on pace to reach it, nine hours in. It
    // waits out the quarter hour since the budget's last mail, then fires.
    watched.set_limit("daily", 20).await;
    assert_eq!(watched.check().await.fired, 0, "the cooldown");
    watched.org.clock.advance(ALERT_COOLDOWN_MS - 1);
    assert_eq!(watched.check().await.fired, 0, "the cooldown's last moment");
    watched.org.clock.advance(1);
    let raised = watched.check().await;
    assert_eq!((raised.fired, raised.mailed), (1, 1));
    watched.reserve("r2", 10, json!({})).await;
    watched.org.clock.advance(ALERT_COOLDOWN_MS);
    assert_eq!(
        watched.check().await.fired,
        1,
        "spend reached the new limit"
    );

    // The next day's window fires anew.
    watched.org.clock.set(october() + DAY + 9 * HOUR);
    watched.reserve("r3", 20, json!({})).await;
    let next = watched.check().await;
    assert_eq!((next.fired, next.mailed), (1, 1));
    let subjects: Vec<String> = watched
        .outbox()
        .await
        .into_iter()
        .map(|(_, s, _)| s)
        .collect();
    assert_eq!(
        subjects,
        [
            "[Tidegate] daily reached 100% of its limit",
            "[Tidegate] daily is on pace to reach 100% before it resets",
            "[Tidegate] daily reached 100% of its limit",
            "[Tidegate] daily reached 100% of its limit",
        ]
    );
}

#[tokio::test]
async fn a_pace_alert_waits_for_a_tenth_of_the_window() {
    let watched = Watched::new(october() + HOUR).await;
    watched.budget("daily", 100, json!({})).await;
    watched.reserve("r1", 50, json!({})).await;

    // An hour into a day, 50 would be 1,200 by its end; but too little of the day has passed.
    assert_eq!(watched.check().await.fired, 0);

    watched.org.clock.set(october() + 3 * HOUR);
    assert_eq!(watched.check().await.fired, 1);
}

#[tokio::test]
async fn frozen_and_archived_budgets_fire_nothing_until_active_again() {
    let watched = Watched::new(october() + 9 * HOUR).await;
    watched.budget("daily", 10, json!({})).await;
    watched.reserve("r1", 10, json!({})).await;

    for status in [BudgetStatus::Frozen, BudgetStatus::Archived] {
        watched.set_status("daily", status).await;
        let checked = watched.check().await;
        assert_eq!((checked.budgets, checked.fired), (0, 0), "{status:?}");
    }
    watched.set_status("daily", BudgetStatus::Active).await;
    assert_eq!(watched.check().await.fired, 1);
}

#[tokio::test]
async fn alerts_that_fire_within_the_cooldown_wait_and_are_mailed_together_after_it() {
    let watched = Watched::new(october() + 9 * HOUR).await;
    watched.sign_in(&admin_id()).await;
    watched.budget("daily", 100, json!({})).await;
    watched
        .set_alerts(
            "daily",
            json!([
                { "kind": "spent", "percent": 50 },
                { "kind": "spent", "percent": 80 },
                { "kind": "spent", "percent": 100 },
            ]),
        )
        .await
        .unwrap();
    watched.reserve("r1", 50, json!({})).await;
    assert_eq!(watched.check().await.mailed, 1);

    // Spend climbs through both other thresholds within the quarter hour.
    watched.org.clock.advance(60_000);
    watched.reserve("r2", 30, json!({})).await;
    let climbing = watched.check().await;
    watched.org.clock.advance(60_000);
    watched.reserve("r3", 20, json!({})).await;
    let full = watched.check().await;
    watched.org.clock.advance(ALERT_COOLDOWN_MS);
    let after = watched.check().await;

    assert_eq!((climbing.fired, full.fired), (0, 0));
    assert_eq!((after.fired, after.mailed), (2, 1));
    assert_eq!(watched.outbox().await.len(), 2);
}

#[tokio::test]
async fn a_member_whose_email_on_file_is_not_an_address_is_skipped_not_every_recipient() {
    let watched = Watched::new(october() + 9 * HOUR).await;
    watched.sign_in(&admin_id()).await;
    watched.sign_in(&member_id()).await;
    sqlx::query("UPDATE people SET email = 'Not An Address' WHERE id = $1")
        .bind(member_id().as_str())
        .execute(watched.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE memberships SET budget_alerts = true WHERE person_id = $1")
        .bind(member_id().as_str())
        .execute(watched.pool())
        .await
        .unwrap();
    watched.budget("daily", 10, json!({})).await;
    watched.reserve("r1", 10, json!({})).await;

    let checked = watched.check().await;

    assert_eq!(checked.mailed, 1);
    assert_eq!(checked.skipped, [(watched.org.id.clone(), member_id())]);
    assert_eq!(watched.outbox().await[0].0, "admin@example.test");
}

#[tokio::test]
async fn a_split_budget_fires_for_each_split_in_one_mail_to_each_recipient() {
    let watched = Watched::new(october() + 9 * HOUR).await;
    watched.sign_in(&admin_id()).await;
    watched
        .budget("by-team", 10, json!({ "splitBy": ["team"] }))
        .await;
    for (id, team) in [("r1", "search"), ("r2", "ads"), ("r3", "web")] {
        let quantity = if team == "web" { 1 } else { 10 };
        watched.reserve(id, quantity, json!({ "team": team })).await;
    }

    let checked = watched.check().await;

    assert_eq!((checked.fired, checked.mailed), (2, 1));
    let body = &watched.bodies().await[0];
    assert!(body.contains("- team=ads: 10 tokens units spent"), "{body}");
    assert!(
        body.contains("- team=search: 10 tokens units spent"),
        "{body}"
    );
    assert!(!body.contains("team=web"), "{body}");
}

/// A budget split by a label with a value for every reservation has a split for each, and an alert
/// says how many reached its limit, but fires for only so many in a window.
#[tokio::test]
async fn an_alert_counts_every_split_it_fires_for_and_records_the_highest_spending() {
    let made = usize::try_from(FIRED_SPLITS).unwrap() + 2;
    let watched = Watched::new(october() + 9 * HOUR).await;
    watched.sign_in(&admin_id()).await;
    make_reservations(
        watched.pool(),
        &watched.org.id,
        "tokens",
        october(),
        made,
        MEMBER_EACH,
    )
    .await;
    watched
        .budget("by-member", 1, json!({ "splitBy": ["member"] }))
        .await;
    watched
        .set_alerts("by-member", json!([{ "kind": "spent", "percent": 100 }]))
        .await
        .unwrap();
    // The last two spend more, though their names sort last.
    for (id, member) in [("more-1", "m01001"), ("more-2", "m01002")] {
        let settled = decode(
            json!({ "id": id, "quantities": { "tokens": 0 }, "labels": { "member": member } }),
        );
        allowed(watched.tenant().reserve(&watched.manager, &settled).await).unwrap();
        let settled = decode(json!({ "id": id, "quantities": { "tokens": 5 } }));
        allowed(watched.tenant().settle(&watched.manager, &settled).await).unwrap();
    }

    let checked = watched.check().await;

    let recorded = usize::try_from(FIRED_SPLITS).unwrap();
    assert_eq!((checked.fired, checked.mailed), (recorded, 1));
    let body = &watched.bodies().await[0];
    assert!(
        body.contains("- member=m01002: 6 tokens units spent"),
        "{body}"
    );
    assert!(body.contains("and 982 more"), "{body}");
    let last: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM alert_firings WHERE split = '{\"member\": \"m01002\"}')",
    )
    .fetch_one(watched.pool())
    .await
    .unwrap();
    assert!(last, "the split that spent the most was not recorded");

    // It has fired for as many as it does in a window, so the two left wait for the next.
    watched.org.clock.advance(ALERT_COOLDOWN_MS + 1);
    assert_eq!(watched.check().await.fired, 0);
    assert_eq!(watched.outbox().await.len(), 1);
}

#[tokio::test]
async fn only_members_who_signed_in_and_want_alerts_are_mailed() {
    let watched = Watched::new(october() + 9 * HOUR).await;
    watched.budget("a", 10, json!({})).await;
    watched.budget("b", 10, json!({})).await;
    watched.budget("c", 10, json!({})).await;
    // The member wants alerts, but hasn't signed in; the admin, by default, has neither.
    allowed(
        watched
            .tenant()
            .set_alert_preference(&member(), Some(true), true)
            .await,
    );
    watched.reserve("r1", 10, json!({})).await;

    let nobody = watched.check().await;
    assert_eq!((nobody.fired, nobody.mailed), (3, 0));
    assert_eq!(watched.outbox().await, []);

    // Once both have signed in, each gets their own mail of what fires next.
    watched.sign_in(&admin_id()).await;
    watched.sign_in(&member_id()).await;
    watched.org.clock.set(october() + DAY + 9 * HOUR);
    watched.reserve("r2", 10, json!({})).await;
    let both = watched.check().await;
    assert_eq!((both.fired, both.mailed), (3, 6));
    let mut recipients: Vec<String> = watched
        .outbox()
        .await
        .into_iter()
        .map(|(r, _, _)| r)
        .collect();
    recipients.sort();
    recipients.dedup();
    assert_eq!(recipients, ["admin@example.test", "member@example.test"]);
}

// A member's own setting.

#[tokio::test]
async fn a_member_sets_their_own_alerts_which_records_nothing_in_the_history() {
    let watched = Watched::new(october() + 9 * HOUR).await;
    let before = watched.history().await;

    let default = allowed(watched.tenant().alert_preference(&member(), true).await);
    let on = allowed(
        watched
            .tenant()
            .set_alert_preference(&member(), Some(true), true)
            .await,
    );
    watched.sign_in(&member_id()).await;
    let signed_in = allowed(watched.tenant().alert_preference(&member(), true).await);
    let mail_off = allowed(watched.tenant().alert_preference(&member(), false).await);
    let admin_default = allowed(watched.tenant().alert_preference(&admin(), true).await);

    let preference = |setting, emailed| AlertPreference { setting, emailed };
    assert_eq!(default, preference(None, false));
    assert_eq!(
        on,
        preference(Some(true), false),
        "not mailed before signing in"
    );
    assert_eq!(signed_in, preference(Some(true), true));
    assert_eq!(mail_off, preference(Some(true), false));
    assert_eq!(
        admin_default,
        preference(None, false),
        "the admin hasn't signed in"
    );
    assert_eq!(watched.history().await, before);
    // A key has no self to set it for.
    assert_eq!(
        refusal(
            watched
                .tenant()
                .alert_preference(&watched.manager, true)
                .await
        ),
        Err(Refused::Forbidden)
    );
}

// The organization's alert address.

/// The token in the confirmation mail last queued.
async fn token_of(watched: &Watched) -> String {
    let body = watched.bodies().await.pop().expect("a mail");
    let start = body.find("token=").expect("a link") + "token=".len();
    body[start..].split_whitespace().next().unwrap().to_owned()
}

async fn set_address(watched: &Watched, address: &str) -> AlertAddress {
    allowed(
        watched
            .tenant()
            .set_alert_address(&admin(), &Email::parse(address).unwrap(), Some(&origin()))
            .await,
    )
    .unwrap()
}

#[tokio::test]
async fn an_alert_address_is_confirmed_by_the_link_mailed_to_it() {
    let watched = Watched::new(october() + 9 * HOUR).await;

    let set = set_address(&watched, "alerts@example.test").await;

    assert_eq!(
        set,
        AlertAddress {
            address: Some(Email::parse("alerts@example.test").unwrap()),
            confirmed: false,
        }
    );
    assert_eq!(
        watched.outbox().await,
        [mail(
            "alerts@example.test",
            "[Tidegate] Confirm alerts@example.test for Test's budget alerts",
            "alert_address_confirmation"
        )]
    );
    let token = token_of(&watched).await;
    assert!(token.starts_with("tgv_"), "{token}");
    // A wrong token confirms nothing; the right one confirms it, once.
    assert_eq!(
        confirm_alert_address(watched.pool(), &watched.clock, "tgv_wrong")
            .await
            .unwrap(),
        None
    );
    let confirmed = confirm_alert_address(watched.pool(), &watched.clock, &token)
        .await
        .unwrap()
        .expect("confirmed");
    assert_eq!(confirmed.address.as_str(), "alerts@example.test");
    assert_eq!(confirmed.organization.as_str(), "Test");
    assert_eq!(
        confirm_alert_address(watched.pool(), &watched.clock, &token)
            .await
            .unwrap(),
        None,
        "a link works once"
    );
    let read = allowed(watched.tenant().alert_address(&member()).await);
    assert!(read.confirmed);
    // Setting the confirmed address again changes nothing and mails nothing.
    let history = watched.history().await;
    assert!(set_address(&watched, "alerts@example.test").await.confirmed);
    assert_eq!(watched.outbox().await.len(), 1);
    assert_eq!(watched.history().await, history);
    // Alerts now go to it, and not to the admin, who gets them by default only without one.
    watched.sign_in(&admin_id()).await;
    watched.budget("daily", 10, json!({})).await;
    watched.reserve("r1", 10, json!({})).await;
    assert_eq!(watched.check().await.mailed, 1);
    assert_eq!(watched.outbox().await[1].0, "alerts@example.test");
}

#[tokio::test]
async fn a_confirmation_expires_after_a_week_and_is_mailed_again_at_most_once_a_minute() {
    let watched = Watched::new(october() + 9 * HOUR).await;
    set_address(&watched, "alerts@example.test").await;
    let first = token_of(&watched).await;

    // Again at once: no new mail, and the first link is still the one that works.
    set_address(&watched, "alerts@example.test").await;
    assert_eq!(watched.outbox().await.len(), 1);
    let hash: Option<String> = sqlx::query_scalar("SELECT token_hash FROM alert_addresses")
        .fetch_one(watched.pool())
        .await
        .unwrap();
    assert_eq!(hash, Some(tidegate_domain::credentials::sha256_hex(&first)));
    // A minute on: a new link, and the old one stops working.
    watched.org.clock.advance(60_000);
    set_address(&watched, "alerts@example.test").await;
    assert_eq!(watched.outbox().await.len(), 2);
    let second = token_of(&watched).await;
    assert_ne!(first, second);
    assert_eq!(
        confirm_alert_address(watched.pool(), &watched.clock, &first)
            .await
            .unwrap(),
        None
    );
    // A week on, the newer link has expired too.
    watched.org.clock.advance(7 * DAY + 1);
    assert_eq!(
        confirm_alert_address(watched.pool(), &watched.clock, &second)
            .await
            .unwrap(),
        None
    );
}

/// Sets the address, as [`set_address`] does, answering the refusal, if any.
async fn try_address(
    watched: &Watched,
    address: &str,
) -> Result<AlertAddress, SetAlertAddressError> {
    allowed(
        watched
            .tenant()
            .set_alert_address(&admin(), &Email::parse(address).unwrap(), Some(&origin()))
            .await,
    )
}

#[tokio::test]
async fn an_organization_mails_ten_confirmations_a_day_and_a_refusal_changes_nothing() {
    let watched = Watched::new(october() + 9 * HOUR).await;
    // Switching back and forth mails each time: ten in all, the organization's day.
    for address in ["a", "b", "a", "b", "a", "b", "a", "b", "a", "c"] {
        set_address(&watched, &format!("{address}@example.test")).await;
    }
    let history = watched.history().await;

    assert_eq!(
        try_address(&watched, "d@example.test").await,
        Err(SetAlertAddressError::TooManyConfirmations(
            TooManyConfirmations {}
        ))
    );
    assert_eq!(watched.outbox().await.len(), 10);
    assert_eq!(
        watched.history().await,
        history,
        "a refusal records nothing"
    );
    assert_eq!(
        allowed(watched.tenant().alert_address(&admin()).await).address,
        Some(Email::parse("c@example.test").unwrap()),
        "a refusal leaves the address before"
    );
    // A day on, it may mail again.
    watched.org.clock.advance(DAY);
    set_address(&watched, "d@example.test").await;
    assert_eq!(watched.outbox().await.len(), 11);
}

#[tokio::test]
async fn an_address_counts_the_confirmations_every_organization_mailed_it() {
    let watched = Watched::new(october() + 9 * HOUR).await;
    // Five links mailed to it by others: organizations apart from this one.
    sqlx::query(
        "INSERT INTO outbox (recipient, subject, body, kind, created_at, due_at)
         SELECT 'x@example.test', 'subject', 'body', 'alert_address_confirmation', $1, $1
         FROM generate_series(1, 5)",
    )
    .bind(watched.clock.now().get())
    .execute(watched.pool())
    .await
    .unwrap();

    assert_eq!(
        try_address(&watched, "x@example.test").await,
        Err(SetAlertAddressError::TooManyConfirmations(
            TooManyConfirmations {}
        ))
    );
    assert!(try_address(&watched, "y@example.test").await.is_ok());
}

#[tokio::test]
async fn an_address_counts_the_confirmations_mailed_to_its_mailbox_whatever_name_it_was_given() {
    let watched = Watched::new(october() + 9 * HOUR).await;
    for tag in 1..=5 {
        set_address(&watched, &format!("ada+{tag}@example.test")).await;
    }

    assert_eq!(
        try_address(&watched, "ada+6@example.test").await,
        Err(SetAlertAddressError::TooManyConfirmations(
            TooManyConfirmations {}
        ))
    );
    assert!(try_address(&watched, "bea@example.test").await.is_ok());
    assert_eq!(
        watched.outbox().await[4].0,
        "ada+5@example.test",
        "a confirmation goes to the address as given"
    );
}

/// An alert address kept from before the email rule refused its kind.
async fn set_old_address(watched: &Watched, address: &str) {
    sqlx::query(
        "INSERT INTO alert_addresses (tenant_id, address, set_at, confirmed_at)
         VALUES ($1, $2, 0, 0)",
    )
    .bind(watched.org.id.as_str())
    .bind(address)
    .execute(watched.pool())
    .await
    .unwrap();
}

#[tokio::test]
async fn an_alert_address_that_breaks_the_email_rule_is_left_out_and_the_admins_are_mailed() {
    let watched = Watched::new(october() + 9 * HOUR).await;
    set_old_address(&watched, "Alerts <alerts@example.test>").await;
    watched.sign_in(&admin_id()).await;
    watched.budget("daily", 10, json!({})).await;
    watched.reserve("r1", 10, json!({})).await;

    let checked = watched.check().await;

    assert!(checked.failures.is_empty(), "{:?}", checked.failures);
    assert_eq!(checked.unusable, std::slice::from_ref(&watched.org.id));
    assert_eq!(checked.mailed, 1);
    assert_eq!(watched.outbox().await[0].0, "admin@example.test");
}

#[tokio::test]
async fn an_alert_address_that_breaks_the_email_rule_reads_as_none_and_can_be_replaced() {
    let watched = Watched::new(october() + 9 * HOUR).await;
    set_old_address(&watched, "Alerts <alerts@example.test>").await;
    watched.sign_in(&admin_id()).await;

    assert_eq!(
        allowed(watched.tenant().alert_address(&admin()).await),
        AlertAddress {
            address: None,
            confirmed: false,
        }
    );
    assert_eq!(
        allowed(watched.tenant().alert_preference(&admin(), true).await),
        AlertPreference {
            setting: None,
            emailed: true,
        },
        "an admin is mailed by default without one"
    );
    let set = set_address(&watched, "alerts@example.test").await;
    assert_eq!(
        set.address,
        Some(Email::parse("alerts@example.test").unwrap())
    );
}

#[tokio::test]
async fn a_member_whose_email_on_file_is_not_an_address_reads_their_setting_and_is_mailed_nothing()
{
    let watched = Watched::new(october() + 9 * HOUR).await;
    watched.sign_in(&admin_id()).await;
    let emailed = async || allowed(watched.tenant().alert_preference(&admin(), true).await).emailed;
    assert!(emailed().await);

    sqlx::query("UPDATE people SET email = 'ü@example.test' WHERE id = 'user_admin'")
        .execute(watched.pool())
        .await
        .unwrap();

    assert!(!emailed().await);
}

#[tokio::test]
async fn an_alert_address_is_the_admins_to_set_and_remove_and_its_changes_are_recorded() {
    let watched = Watched::new(october() + 9 * HOUR).await;
    let address = Email::parse("alerts@example.test").unwrap();
    assert_eq!(
        refusal(
            watched
                .tenant()
                .set_alert_address(&member(), &address, Some(&origin()))
                .await
        ),
        Err(Refused::Forbidden)
    );
    // A deployment that sends no mail has no address to confirm.
    assert!(
        allowed(
            watched
                .tenant()
                .set_alert_address(&admin(), &address, None)
                .await
        )
        .is_err()
    );
    assert_eq!(
        allowed(watched.tenant().alert_address(&member()).await),
        AlertAddress {
            address: None,
            confirmed: false
        }
    );
    let before = watched.history().await.len();

    set_address(&watched, "alerts@example.test").await;
    set_address(&watched, "team@example.test").await;
    allowed(watched.tenant().remove_alert_address(&admin()).await);
    allowed(watched.tenant().remove_alert_address(&admin()).await);

    assert_eq!(
        watched.history().await[before..],
        ["AlertAddressSet", "AlertAddressSet", "AlertAddressRemoved"]
    );
    assert_eq!(
        allowed(watched.tenant().alert_address(&admin()).await).address,
        None
    );
}

// The outbox.

/// Queues `count` mails, due at `due_at`, straight into the outbox.
async fn queue(pool: &PgPool, count: i64, due_at: i64) {
    sqlx::query(
        "INSERT INTO outbox (recipient, subject, body, kind, created_at, due_at)
         SELECT 'r' || n || '@example.test', 'subject', 'body', 'budget_alert', $2, $2
         FROM generate_series(1, $1) AS n",
    )
    .bind(count)
    .bind(due_at)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_claim_leases_its_mail_until_sent_or_its_lease_runs_out() {
    let watched = Watched::new(october()).await;
    let outbox = Outbox::new(watched.pool().clone(), watched.clock.clone());
    queue(watched.pool(), 3, october()).await;

    let claimed = outbox.claim(2).await.unwrap();
    assert_eq!(claimed.len(), 2);
    assert!(claimed.iter().all(|mail| mail.attempts == 1));
    let rest = outbox.claim(10).await.unwrap();
    assert_eq!(rest.len(), 1, "what is claimed is not claimed again");
    outbox.sent(claimed[0].id).await.unwrap();
    assert_eq!(outbox.claim(10).await.unwrap().len(), 0);

    // A sender that died: its lease runs out, and the unsent mail is claimed again.
    watched.org.clock.advance(MAIL_LEASE_MS);
    let again = outbox.claim(10).await.unwrap();
    let mut ids: Vec<i64> = again.iter().map(|mail| mail.id).collect();
    ids.sort_unstable();
    assert_eq!(ids, [claimed[1].id, rest[0].id]);
    assert!(again.iter().all(|mail| mail.attempts == 2));
}

#[tokio::test]
async fn a_failed_mail_is_retried_later_and_given_up_on_after_its_eighth_try() {
    let watched = Watched::new(october()).await;
    let outbox = Outbox::new(watched.pool().clone(), watched.clock.clone());
    queue(watched.pool(), 1, october()).await;

    let mail = outbox.claim(1).await.unwrap().remove(0);
    let failed = outbox
        .failed(mail.id, mail.attempts, "421 try later", Retry::Later)
        .await
        .unwrap();
    assert_eq!(
        failed,
        Failed::Retrying {
            at: october() + 60_000
        }
    );
    assert_eq!(outbox.claim(1).await.unwrap().len(), 0);
    watched.org.clock.advance(60_000);
    let attempts = loop {
        let mail = outbox.claim(1).await.unwrap().remove(0);
        match outbox
            .failed(mail.id, mail.attempts, "421 try later", Retry::Later)
            .await
            .unwrap()
        {
            Failed::Retrying { at } => watched.org.clock.set(at),
            Failed::GaveUp => break mail.attempts,
        }
    };
    assert_eq!(attempts, 8);
    watched.org.clock.advance(DAY);
    assert_eq!(outbox.claim(1).await.unwrap().len(), 0, "given up on");
    let (failed_at, error): (Option<i64>, Option<String>) =
        sqlx::query_as("SELECT failed_at, last_error FROM outbox")
            .fetch_one(watched.pool())
            .await
            .unwrap();
    assert!(failed_at.is_some());
    assert_eq!(error.as_deref(), Some("421 try later"));
}

#[tokio::test]
async fn a_mail_no_try_could_deliver_is_given_up_on_at_once() {
    let watched = Watched::new(october()).await;
    let outbox = Outbox::new(watched.pool().clone(), watched.clock.clone());
    queue(watched.pool(), 1, october()).await;

    let mail = outbox.claim(1).await.unwrap().remove(0);
    let failed = outbox
        .failed(mail.id, mail.attempts, "550 no such mailbox", Retry::Never)
        .await
        .unwrap();

    assert_eq!(failed, Failed::GaveUp);
    watched.org.clock.advance(DAY);
    assert_eq!(outbox.claim(1).await.unwrap().len(), 0, "given up on");
}

#[tokio::test]
async fn two_senders_claim_different_mail() {
    let watched = Watched::new(october()).await;
    let outbox = Outbox::new(watched.pool().clone(), watched.clock.clone());
    queue(watched.pool(), 10, october()).await;

    let (first, second) = tokio::join!(outbox.claim(6), outbox.claim(6));

    let mut ids: Vec<i64> = first
        .unwrap()
        .into_iter()
        .chain(second.unwrap())
        .map(|mail| mail.id)
        .collect();
    ids.sort_unstable();
    let before = ids.len();
    ids.dedup();
    assert_eq!((before, ids.len()), (10, 10));
}

#[tokio::test]
async fn mail_sent_or_given_up_on_is_deleted_after_a_week_and_unsent_mail_never() {
    let watched = Watched::new(october()).await;
    let outbox = Outbox::new(watched.pool().clone(), watched.clock.clone());
    queue(watched.pool(), 2, october()).await;
    let mail = outbox.claim(1).await.unwrap().remove(0);
    outbox.sent(mail.id).await.unwrap();

    watched.org.clock.advance(MAIL_KEPT_MS);
    assert_eq!(outbox.clean().await.unwrap(), 0);
    watched.org.clock.advance(1);
    assert_eq!(outbox.clean().await.unwrap(), 1);
    watched.org.clock.advance(365 * DAY);
    assert_eq!(outbox.clean().await.unwrap(), 0);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM outbox")
        .fetch_one(watched.pool())
        .await
        .unwrap();
    assert_eq!(left, 1);
}
