//! Slack channels in the store (DESIGN.md, "Slack"): adding one, changing which budgets' alerts it
//! gets, and removing it, with their history; starting and finishing an addition; which channels
//! a firing posts to; and the Slack outbox, with the channel a refused post marks broken. The
//! HTTP halves are `server_slack`'s, and the posts' text `domain_slack`'s.

use serde_json::{Value, json};
use sqlx::PgPool;
use tidegate_domain::access::{Caller, Refused};
use tidegate_domain::credentials::{TokenKind, new_token};
use tidegate_domain::errors::{
    RemoveSlackChannelError, SetChannelAlertsError, StartSlackInstallError,
};
use tidegate_domain::ids::{SlackChannelId, SlackWorkspaceId};
use tidegate_domain::model::{ChannelAlerts, KeyRole, SlackChannel, SlackProblem};
use tidegate_domain::rules::alerts::MAIL_KEPT_MS;
use tidegate_domain::slack::{INSTALL_LIFETIME_MS, Installed, Webhook};
use tidegate_store::ledger::{Deliveries, check_alerts, take_slack_install};
use tidegate_store::outbox::{Failed, Retry};
use tidegate_store::slack::SlackOutbox;

use crate::slack_support::{self, WORKSPACE, installed, start_install};
use crate::store_alerts::{Watched, origin};
use crate::store_ledger_fixture::{
    HOUR, admin, admin_id, allowed, assert_matches, create_key, decode, member, october, refusal,
};

/// How a deployment that posts to Slack and sends no mail delivers.
const SLACK: Deliveries = Deliveries {
    mail: false,
    slack: true,
};

fn alerts(json: Value) -> ChannelAlerts {
    decode(json)
}

fn workspace() -> SlackWorkspaceId {
    SlackWorkspaceId::parse(WORKSPACE).unwrap()
}

fn channel_id(id: &str) -> SlackChannelId {
    SlackChannelId::parse(id).unwrap()
}

/// An organization with an app, `web`, and a key of it, on a clock the test sets.
struct Channels {
    watched: Watched,
    web: Caller,
}

impl Channels {
    async fn new() -> Self {
        let watched = Watched::new(october() + 9 * HOUR).await;
        allowed(
            watched
                .tenant()
                .define_app(&admin(), &decode(json!({ "id": "web" })))
                .await,
        );
        let web = create_key(
            &watched.tenant(),
            "web-key",
            KeyRole::Spender,
            Some("web"),
            None,
        )
        .await;
        Self { watched, web }
    }

    fn pool(&self) -> &PgPool {
        self.watched.pool()
    }

    fn outbox(&self) -> SlackOutbox {
        SlackOutbox::new(self.pool().clone(), self.watched.clock.clone())
    }

    async fn add(&self, installed: &Installed, chosen: Value) -> SlackChannel {
        allowed(
            self.watched
                .tenant()
                .add_slack_channel(&admin(), installed, &alerts(chosen), &origin())
                .await,
        )
    }

    async fn set(&self, id: &str, chosen: Value) -> Result<SlackChannel, SetChannelAlertsError> {
        allowed(
            self.watched
                .tenant()
                .set_slack_channel_alerts(&admin(), &workspace(), &channel_id(id), &alerts(chosen))
                .await,
        )
    }

    async fn listed(&self) -> Value {
        serde_json::to_value(allowed(
            self.watched.tenant().slack_channels(&admin()).await,
        ))
        .unwrap()
    }

    /// Each post in the outbox, in the order queued: its channel and kind.
    async fn posts(&self) -> Vec<(String, String)> {
        sqlx::query_as("SELECT channel_id, kind FROM slack_outbox ORDER BY id")
            .fetch_all(self.pool())
            .await
            .unwrap()
    }

    /// The text of each post in the outbox, in the order queued.
    async fn texts(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT payload->>'text' FROM slack_outbox ORDER BY id")
            .fetch_all(self.pool())
            .await
            .unwrap()
    }

    /// Each post's id and whether it was given up on, in the order queued.
    async fn given_up(&self) -> Vec<(i64, bool)> {
        sqlx::query_as("SELECT id, failed_at IS NOT NULL FROM slack_outbox ORDER BY id")
            .fetch_all(self.pool())
            .await
            .unwrap()
    }

    async fn clear_posts(&self) {
        sqlx::query("DELETE FROM slack_outbox")
            .execute(self.pool())
            .await
            .unwrap();
    }

    /// The history's newest change.
    async fn last_change(&self) -> Value {
        sqlx::query_scalar(
            "SELECT change FROM changes WHERE tenant_id = $1 ORDER BY sequence DESC LIMIT 1",
        )
        .bind(self.watched.org.id.as_str())
        .fetch_one(self.pool())
        .await
        .unwrap()
    }
}

fn post(channel: &str, kind: &str) -> (String, String) {
    (channel.to_owned(), kind.to_owned())
}

// The channels.

#[tokio::test]
async fn an_added_channel_is_listed_greeted_and_recorded() {
    let channels = Channels::new().await;
    channels.watched.budget("daily", 10, json!({})).await;

    let added = channels
        .add(
            &installed("C1"),
            json!({ "_tag": "Chosen", "budgets": ["daily"], "apps": ["web"] }),
        )
        .await;

    let expected = json!({
        "workspaceId": WORKSPACE, "workspace": "Acme", "channelId": "C1", "channel": "#c1",
        "alerts": { "_tag": "Chosen", "budgets": ["daily"], "apps": ["web"] },
        "addedAt": october() + 9 * HOUR, "problem": null,
    });
    assert_eq!(serde_json::to_value(&added).unwrap(), expected);
    assert_eq!(channels.listed().await, json!([expected]));
    assert_eq!(channels.posts().await, [post("C1", "channel_added")]);
    let welcome = &channels.texts().await[0];
    assert!(
        welcome.contains("Test"),
        "names the organization: {welcome}"
    );
    assert!(welcome.contains("chosen budgets and apps"), "{welcome}");
    assert_matches(
        &channels.last_change().await,
        &json!({
            "_tag": "SlackChannelAdded", "workspace": "Acme", "channel": "#c1",
            "alerts": { "_tag": "Chosen", "budgets": ["daily"], "apps": ["web"] },
        }),
    );
}

#[tokio::test]
async fn adding_a_channel_again_replaces_its_webhook_and_choices_and_clears_its_problem() {
    let channels = Channels::new().await;
    channels.watched.budget("daily", 10, json!({})).await;
    channels
        .add(
            &installed("C1"),
            json!({ "_tag": "Chosen", "budgets": ["daily"], "apps": [] }),
        )
        .await;
    sqlx::query("UPDATE slack_channels SET problem = 'archived'")
        .execute(channels.pool())
        .await
        .unwrap();
    let again = Installed {
        channel: "#sre".to_owned(),
        webhook: Webhook::stored("https://hooks.slack.com/services/T0ACME/C1/rotated".to_owned()),
        ..installed("C1")
    };

    channels.add(&again, json!({ "_tag": "All" })).await;

    assert_matches(
        &channels.listed().await,
        &json!([{ "channelId": "C1", "channel": "#sre", "alerts": { "_tag": "All" }, "problem": null }]),
    );
    let webhook: String = sqlx::query_scalar("SELECT webhook FROM slack_channels")
        .fetch_one(channels.pool())
        .await
        .unwrap();
    assert_eq!(webhook, again.webhook.expose());
    let chosen: i64 = sqlx::query_scalar("SELECT count(*) FROM slack_channel_budgets")
        .fetch_one(channels.pool())
        .await
        .unwrap();
    assert_eq!(chosen, 0, "every budget's alerts leave no choices behind");
}

#[tokio::test]
async fn a_channels_alerts_change_is_recorded_only_when_they_change() {
    let channels = Channels::new().await;
    channels.watched.budget("daily", 10, json!({})).await;
    channels
        .add(&installed("C1"), json!({ "_tag": "All" }))
        .await;
    let added = channels.watched.history().await.len();

    channels.set("C1", json!({ "_tag": "All" })).await.unwrap();
    assert_eq!(channels.watched.history().await.len(), added, "no change");

    let changed = channels
        .set(
            "C1",
            json!({ "_tag": "Chosen", "budgets": ["daily"], "apps": ["web"] }),
        )
        .await
        .unwrap();

    assert_eq!(
        serde_json::to_value(&changed.alerts).unwrap(),
        json!({ "_tag": "Chosen", "budgets": ["daily"], "apps": ["web"] })
    );
    assert_matches(
        &channels.listed().await,
        &json!([{ "alerts": { "_tag": "Chosen", "budgets": ["daily"], "apps": ["web"] } }]),
    );
    assert_matches(
        &channels.last_change().await,
        &json!({
            "_tag": "SlackChannelAlertsChanged", "workspace": "Acme", "channel": "#c1",
            "before": { "_tag": "All" },
            "after": { "_tag": "Chosen", "budgets": ["daily"], "apps": ["web"] },
        }),
    );
}

#[tokio::test]
async fn changing_alerts_is_refused_an_unknown_channel_budget_or_app_and_changes_nothing() {
    let channels = Channels::new().await;
    channels.watched.budget("daily", 10, json!({})).await;
    channels
        .add(&installed("C1"), json!({ "_tag": "All" }))
        .await;
    let before = channels.listed().await;

    let unknown_channel = channels.set("C9", json!({ "_tag": "All" })).await;
    let unknown_budget = channels
        .set(
            "C1",
            json!({ "_tag": "Chosen", "budgets": ["daily", "nightly"], "apps": [] }),
        )
        .await;
    let unknown_app = channels
        .set(
            "C1",
            json!({ "_tag": "Chosen", "budgets": [], "apps": ["mobile"] }),
        )
        .await;

    assert!(
        matches!(&unknown_channel, Err(SetChannelAlertsError::SlackChannelNotFound(e)) if e.channel.as_str() == "C9"),
        "{unknown_channel:?}"
    );
    assert!(
        matches!(&unknown_budget, Err(SetChannelAlertsError::UnknownBudget(e)) if e.budget.as_str() == "nightly"),
        "{unknown_budget:?}"
    );
    assert!(
        matches!(&unknown_app, Err(SetChannelAlertsError::UnknownApp(_))),
        "{unknown_app:?}"
    );
    assert_eq!(channels.listed().await, before);
}

#[tokio::test]
async fn a_removed_channel_is_gone_with_its_posts_and_recorded() {
    let channels = Channels::new().await;
    channels
        .add(&installed("C1"), json!({ "_tag": "All" }))
        .await;
    channels
        .add(&installed("C2"), json!({ "_tag": "All" }))
        .await;

    let removed = allowed(
        channels
            .watched
            .tenant()
            .remove_slack_channel(&admin(), &workspace(), &channel_id("C1"))
            .await,
    );
    let again = allowed(
        channels
            .watched
            .tenant()
            .remove_slack_channel(&admin(), &workspace(), &channel_id("C1"))
            .await,
    );

    removed.unwrap();
    assert!(
        matches!(again, Err(RemoveSlackChannelError::SlackChannelNotFound(_))),
        "{again:?}"
    );
    assert_matches(&channels.listed().await, &json!([{ "channelId": "C2" }]));
    assert_eq!(channels.posts().await, [post("C2", "channel_added")]);
    assert_matches(
        &channels.last_change().await,
        &json!({ "_tag": "SlackChannelRemoved", "workspace": "Acme", "channel": "#c1" }),
    );
}

#[tokio::test]
async fn members_see_the_channels_and_only_admins_change_them() {
    let channels = Channels::new().await;
    channels
        .add(&installed("C1"), json!({ "_tag": "All" }))
        .await;
    let tenant = channels.watched.tenant();
    let all = alerts(json!({ "_tag": "All" }));
    let state = new_token(TokenKind::SlackInstall, &mut rand::rng());
    let session = new_token(TokenKind::Session, &mut rand::rng());

    let listed = allowed(tenant.slack_channels(&member()).await);

    assert_eq!(listed.len(), 1);
    let refusals = [
        refusal(
            tenant
                .start_slack_install(
                    &member(),
                    Some(&session),
                    &all,
                    &state,
                    Some(&slack_support::app()),
                    &origin(),
                )
                .await,
        ),
        refusal(
            tenant
                .add_slack_channel(&member(), &installed("C2"), &all, &origin())
                .await,
        ),
        refusal(
            tenant
                .set_slack_channel_alerts(&member(), &workspace(), &channel_id("C1"), &all)
                .await,
        ),
        refusal(
            tenant
                .remove_slack_channel(&member(), &workspace(), &channel_id("C1"))
                .await,
        ),
    ];
    assert_eq!(refusals.to_vec(), vec![Err(Refused::Forbidden); 4]);
    assert_eq!(channels.listed().await.as_array().unwrap().len(), 1);
}

// Adding one through Slack.

#[tokio::test]
async fn an_addition_is_finished_once_within_its_ten_minutes_as_the_session_that_started_it() {
    let channels = Channels::new().await;
    let tenant = channels.watched.tenant();
    let (state, session) = start_install(channels.pool(), &tenant, &origin()).await;
    let (late, _) = start_install(channels.pool(), &tenant, &origin()).await;
    let clock = &channels.watched.clock;

    let taken = take_slack_install(channels.pool(), clock, state.expose())
        .await
        .unwrap()
        .expect("taken");
    let twice = take_slack_install(channels.pool(), clock, state.expose())
        .await
        .unwrap();
    channels.watched.org.clock.advance(INSTALL_LIFETIME_MS);
    let expired = take_slack_install(channels.pool(), clock, late.expose())
        .await
        .unwrap();

    assert_eq!(taken.tenant, channels.watched.org.id);
    assert_eq!(taken.session_hash, session.hash());
    assert_eq!(taken.alerts, ChannelAlerts::All {});
    assert!(twice.is_none(), "an addition is finished once");
    assert!(expired.is_none(), "ten minutes on, it finishes nothing");
}

#[tokio::test]
async fn an_addition_ends_with_the_session_that_started_it() {
    let channels = Channels::new().await;
    let (state, session) =
        start_install(channels.pool(), &channels.watched.tenant(), &origin()).await;

    sqlx::query("DELETE FROM sessions WHERE hash = $1")
        .bind(session.hash())
        .execute(channels.pool())
        .await
        .unwrap();

    let taken = take_slack_install(channels.pool(), &channels.watched.clock, state.expose())
        .await
        .unwrap();
    assert!(taken.is_none());
}

#[tokio::test]
async fn starting_an_addition_answers_slacks_url_or_is_refused_and_records_nothing() {
    let channels = Channels::new().await;
    let tenant = channels.watched.tenant();
    let state = new_token(TokenKind::SlackInstall, &mut rand::rng());
    let session = slack_support::live_session(channels.pool()).await;
    let app = slack_support::app();
    let start = |chosen: Value, session, slack| {
        let tenant = &tenant;
        let state = &state;
        async move {
            allowed(
                tenant
                    .start_slack_install(
                        &admin(),
                        session,
                        &alerts(chosen),
                        state,
                        slack,
                        &origin(),
                    )
                    .await,
            )
        }
    };

    let unknown_budget = start(
        json!({ "_tag": "Chosen", "budgets": ["nightly"], "apps": [] }),
        Some(&session),
        Some(&app),
    )
    .await;
    let unknown_app = start(
        json!({ "_tag": "Chosen", "budgets": [], "apps": ["mobile"] }),
        Some(&session),
        Some(&app),
    )
    .await;
    let off = start(json!({ "_tag": "All" }), Some(&session), None).await;
    let no_session = start(json!({ "_tag": "All" }), None, Some(&app)).await;

    assert!(
        matches!(
            &unknown_budget,
            Err(StartSlackInstallError::UnknownBudget(_))
        ),
        "{unknown_budget:?}"
    );
    assert!(
        matches!(&unknown_app, Err(StartSlackInstallError::UnknownApp(_))),
        "{unknown_app:?}"
    );
    assert!(
        matches!(&off, Err(StartSlackInstallError::SlackOff(_))),
        "{off:?}"
    );
    assert!(
        matches!(&no_session, Err(StartSlackInstallError::SlackOff(_))),
        "an agent's token can't come back from Slack: {no_session:?}"
    );
    let recorded: i64 = sqlx::query_scalar("SELECT count(*) FROM slack_installs")
        .fetch_one(channels.pool())
        .await
        .unwrap();
    assert_eq!(recorded, 0);

    // With a session, the slack app, and choices it has: Slack's page for this addition.
    let url = url::Url::parse(
        &start(json!({ "_tag": "All" }), Some(&session), Some(&app))
            .await
            .unwrap()
            .url,
    )
    .unwrap();
    let query: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    assert_eq!(url.host_str(), Some("slack.com"));
    assert!(query.contains(&("scope".to_owned(), "incoming-webhook".to_owned())));
    assert!(query.contains(&("state".to_owned(), state.expose().to_owned())));
    assert!(query.contains(&(
        "redirect_uri".to_owned(),
        "https://tidegate.example.test/auth/slack/callback".to_owned()
    )));
}

// Which channels a firing posts to.

#[tokio::test]
async fn a_firing_posts_to_each_channel_that_gets_its_budget_its_app_or_everything() {
    let channels = Channels::new().await;
    let watched = &channels.watched;
    watched.budget("daily", 20, json!({})).await;
    watched
        .budget("web-daily", 10, json!({ "app": "web" }))
        .await;
    watched.budget("quiet", 100, json!({})).await;
    channels
        .add(&installed("CALL"), json!({ "_tag": "All" }))
        .await;
    channels
        .add(
            &installed("CBUDGET"),
            json!({ "_tag": "Chosen", "budgets": ["daily"], "apps": [] }),
        )
        .await;
    channels
        .add(
            &installed("CAPP"),
            json!({ "_tag": "Chosen", "budgets": [], "apps": ["web"] }),
        )
        .await;
    channels
        .add(
            &installed("CQUIET"),
            json!({ "_tag": "Chosen", "budgets": ["quiet"], "apps": [] }),
        )
        .await;
    channels
        .add(&installed("CBROKEN"), json!({ "_tag": "All" }))
        .await;
    sqlx::query("UPDATE slack_channels SET problem = 'removed' WHERE channel_id = 'CBROKEN'")
        .execute(channels.pool())
        .await
        .unwrap();
    channels.clear_posts().await;
    watched.reserve("r1", 10, json!({})).await;
    let request = decode(json!({ "id": "r2", "quantities": { "tokens": 10 }, "labels": {} }));
    allowed(watched.tenant().reserve(&channels.web, &request).await).unwrap();

    let checked = check_alerts(channels.pool(), &watched.clock, &origin(), SLACK)
        .await
        .unwrap();

    // `daily` counts both reservations and `web-daily` the app's; `quiet` neither.
    assert_eq!((checked.fired, checked.mailed), (2, 0), "{checked:?}");
    let mut posts = channels.posts().await;
    posts.sort();
    assert_eq!(
        posts,
        [
            post("CALL", "budget_alert"),
            post("CALL", "budget_alert"),
            post("CAPP", "budget_alert"),
            post("CBUDGET", "budget_alert"),
        ]
    );
    assert_eq!(checked.posted, 4);
    assert!(
        channels
            .texts()
            .await
            .iter()
            .all(|text| text.contains("reached 100% of its limit")),
        "{:?}",
        channels.texts().await
    );
}

#[tokio::test]
async fn a_deployment_that_posts_nothing_to_slack_queues_no_posts() {
    let channels = Channels::new().await;
    channels.watched.budget("daily", 10, json!({})).await;
    channels
        .add(&installed("C1"), json!({ "_tag": "All" }))
        .await;
    channels.clear_posts().await;
    channels.watched.reserve("r1", 10, json!({})).await;

    let mail_only = Deliveries {
        mail: true,
        slack: false,
    };
    let checked = check_alerts(
        channels.pool(),
        &channels.watched.clock,
        &origin(),
        mail_only,
    )
    .await
    .unwrap();

    assert_eq!((checked.fired, checked.posted), (1, 0));
    assert_eq!(channels.posts().await, []);
}

// The outbox.

#[tokio::test]
async fn a_post_refused_for_its_channel_marks_it_and_gives_up_every_post_queued_to_it() {
    let channels = Channels::new().await;
    channels
        .add(&installed("C1"), json!({ "_tag": "All" }))
        .await;
    channels
        .add(&installed("C1"), json!({ "_tag": "All" }))
        .await;
    channels
        .add(&installed("C2"), json!({ "_tag": "All" }))
        .await;
    let outbox = channels.outbox();
    let claimed = outbox.claim(1).await.unwrap();
    assert_eq!(claimed[0].webhook, slack_support::webhook("C1"));

    outbox
        .broken(
            claimed[0].id,
            &claimed[0].webhook,
            SlackProblem::Archived,
            "channel_is_archived",
        )
        .await
        .unwrap();

    assert_matches(
        &channels.listed().await,
        &json!([
            { "channelId": "C1", "problem": "archived" },
            { "channelId": "C2", "problem": null },
        ]),
    );
    let given_up: Vec<bool> = channels
        .given_up()
        .await
        .into_iter()
        .map(|(_, given_up)| given_up)
        .collect();
    assert_eq!(given_up, [true, true, false], "C2's post is still due");
    let rest = outbox.claim(10).await.unwrap();
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].webhook, slack_support::webhook("C2"));

    // Added again, it takes posts again: its own welcome first.
    channels
        .add(&installed("C1"), json!({ "_tag": "All" }))
        .await;
    assert_eq!(channels.listed().await[0]["problem"], Value::Null);
    let welcome = outbox.claim(10).await.unwrap();
    assert_eq!(welcome.len(), 1);
    assert_eq!(welcome[0].kind, "channel_added");
}

#[tokio::test]
async fn a_refusal_for_a_webhook_replaced_since_its_claim_gives_up_only_its_post() {
    let channels = Channels::new().await;
    channels
        .add(&installed("C1"), json!({ "_tag": "All" }))
        .await;
    let outbox = channels.outbox();
    let claimed = outbox.claim(1).await.unwrap();
    let rotated = Installed {
        webhook: Webhook::stored("https://hooks.slack.com/services/T0ACME/C1/rotated".to_owned()),
        ..installed("C1")
    };
    channels.add(&rotated, json!({ "_tag": "All" })).await;

    outbox
        .broken(
            claimed[0].id,
            &claimed[0].webhook,
            SlackProblem::Removed,
            "no_service",
        )
        .await
        .unwrap();

    assert_eq!(channels.listed().await[0]["problem"], Value::Null);
    let given_up: Vec<bool> = channels
        .given_up()
        .await
        .into_iter()
        .map(|(_, given_up)| given_up)
        .collect();
    assert_eq!(given_up, [true, false]);
    let next = outbox.claim(10).await.unwrap();
    assert_eq!(next[0].webhook, rotated.webhook);
}

#[tokio::test]
async fn a_failed_post_is_tried_again_later_and_given_up_on_when_no_try_could_post_it() {
    let channels = Channels::new().await;
    channels
        .add(&installed("C1"), json!({ "_tag": "All" }))
        .await;
    channels
        .add(&installed("C2"), json!({ "_tag": "All" }))
        .await;
    let outbox = channels.outbox();
    let now = channels.watched.clock.now().get();
    let claimed = outbox.claim(2).await.unwrap();

    let later = outbox
        .failed(claimed[0].id, claimed[0].attempts, "500", Retry::Later)
        .await
        .unwrap();
    let never = outbox
        .failed(
            claimed[1].id,
            claimed[1].attempts,
            "invalid_payload",
            Retry::Never,
        )
        .await
        .unwrap();

    assert_eq!(later, Failed::Retrying { at: now + 60_000 });
    assert_eq!(never, Failed::GaveUp);
    assert_eq!(outbox.claim(10).await.unwrap().len(), 0, "not due yet");
    channels.watched.org.clock.advance(60_000);
    let again = outbox.claim(10).await.unwrap();
    assert_eq!(again.len(), 1);
    assert_eq!((again[0].id, again[0].attempts), (claimed[0].id, 2));
}

#[tokio::test]
async fn posts_done_with_are_deleted_after_a_week_and_unfinished_additions_after_ten_minutes() {
    let channels = Channels::new().await;
    channels
        .add(&installed("C1"), json!({ "_tag": "All" }))
        .await;
    channels
        .add(&installed("C2"), json!({ "_tag": "All" }))
        .await;
    start_install(channels.pool(), &channels.watched.tenant(), &origin()).await;
    let outbox = channels.outbox();
    let sent = outbox.claim(1).await.unwrap();
    outbox.sent(sent[0].id).await.unwrap();

    channels.watched.org.clock.advance(INSTALL_LIFETIME_MS);
    assert_eq!(
        outbox.clean().await.unwrap(),
        0,
        "the sent post is kept a week"
    );
    channels.watched.org.clock.advance(MAIL_KEPT_MS);
    let deleted = outbox.clean().await.unwrap();

    assert_eq!(deleted, 1);
    assert_eq!(
        channels.posts().await,
        [post("C2", "channel_added")],
        "unsent posts stay"
    );
    let additions: i64 = sqlx::query_scalar("SELECT count(*) FROM slack_installs")
        .fetch_one(channels.pool())
        .await
        .unwrap();
    assert_eq!(additions, 0);
}

#[tokio::test]
async fn the_welcome_names_the_admin_who_added_the_channel() {
    let channels = Channels::new().await;

    channels
        .add(&installed("C1"), json!({ "_tag": "All" }))
        .await;

    let name: String = sqlx::query_scalar("SELECT coalesce(name, email) FROM people WHERE id = $1")
        .bind(admin_id().as_str())
        .fetch_one(channels.pool())
        .await
        .unwrap();
    let welcome = &channels.texts().await[0];
    assert!(welcome.contains(&name), "{welcome}");
    assert!(welcome.contains("every budget"), "{welcome}");
}
