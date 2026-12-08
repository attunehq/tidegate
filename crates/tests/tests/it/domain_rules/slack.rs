//! What Tidegate posts to Slack: a budget's alerts, saying what the mail says in Slack's markup,
//! with nothing an organization names able to make a link or a mention, kept to the length Slack
//! shows whole; and the post that greets a channel.

use serde_json::{Value, json};
use tidegate_domain::ids::{OrganizationName, TenantId};
use tidegate_domain::maps::Split;
use tidegate_domain::model::{Alert, AlertKind, BudgetDefinition, ChannelAlerts, Window};
use tidegate_domain::num::AlertPercent;
use tidegate_domain::rules::alerts::{AlertMail, Firing};
use tidegate_domain::rules::slack::{POST_LENGTH, alert_post, welcome_post};
use tidegate_domain::rules::totals::Total;
use tidegate_domain::site::Origin;

use super::utc;
use crate::support::accept;

fn origin() -> Origin {
    Origin::parse("https://tidegate.example.test").unwrap()
}

fn spent(percent: i64) -> Alert {
    Alert {
        kind: AlertKind::Spent,
        percent: AlertPercent::try_from(percent).unwrap(),
    }
}

fn december() -> Window {
    Window {
        start: utc("2026-12-01T00:00:00Z"),
        end: utc("2027-01-01T00:00:00Z"),
    }
}

/// The post's text, checking the rest of the post is Slack's markup with no unfurling.
fn text(post: &Value) -> &str {
    assert_eq!(post["mrkdwn"], true);
    assert_eq!(post["unfurl_links"], false);
    assert_eq!(post["unfurl_media"], false);
    post["text"].as_str().unwrap()
}

/// The post of `budget`'s `fired` alerts, in Attune, to a channel that gets `alerts`.
fn post_of(budget: &BudgetDefinition, fired: &[Firing], alerts: &ChannelAlerts) -> Value {
    let organization: OrganizationName = accept(r#""Attune""#);
    let tenant: TenantId = accept(r#""org_attune""#);
    let origin = origin();
    alert_post(
        &AlertMail {
            tenant: &tenant,
            organization: &organization,
            budget,
            window: december(),
            fired,
            origin: &origin,
        },
        alerts,
    )
}

fn split_budget() -> BudgetDefinition {
    accept(
        r#"{"id":"search","name":"search","meters":["gpt"],"unit":"units","limit":1000,
            "app":null,"environment":null,"labels":{},"splitBy":["team"],
            "window":{"length":{"_tag":"Months","count":1},"anchor":null}}"#,
    )
}

#[test]
fn an_alert_post_says_what_the_mail_says_and_why_the_channel_gets_it() {
    let budget: BudgetDefinition = accept(
        r#"{"id":"openai-monthly","name":"OpenAI – monthly","meters":["gpt"],"unit":"microdollars","limit":500000000,
            "app":null,"environment":null,"labels":{},"splitBy":[],
            "window":{"length":{"_tag":"Months","count":1},"anchor":null}}"#,
    );
    let fired = [Firing {
        alert: spent(100),
        split: Split::empty(),
        spent: Total::from(512_345_678_u64),
        reaches_at: None,
    }];

    let post = post_of(&budget, &fired, &ChannelAlerts::All {});

    assert_eq!(
        text(&post),
        "*<https://tidegate.example.test/budgets?organization=org_attune#budget-openai-monthly|\
         OpenAI – monthly reached 100% of its limit>*\n\
         OpenAI – monthly is a budget of Attune on Tidegate. Its limit is $500.00 a window; this \
         window runs from 2026-12-01 00:00 UTC to 2027-01-01 00:00 UTC.\n\
         \n\
         *Reached 100% of its limit:*\n\
         • $512.35 spent, 102% of the limit.\n\
         \n\
         _Posted here because an admin of Attune added this channel for every budget's alerts. \
         <https://tidegate.example.test/settings/alerts?organization=org_attune|Change it in \
         Tidegate>_"
    );
    let chosen = accept(r#"{"_tag":"Chosen","budgets":["openai-monthly"],"apps":[]}"#);
    assert!(
        text(&post_of(&budget, &fired, &chosen))
            .contains("for the alerts of chosen budgets and apps."),
    );
}

#[test]
fn nothing_a_split_names_can_make_a_link_or_a_mention() {
    let fired = [Firing {
        alert: spent(100),
        split: accept(r#"{"team":"<!channel> & <https://attacker.test|click>"}"#),
        spent: Total::from(1_000_u64),
        reaches_at: None,
    }];

    let post = post_of(&split_budget(), &fired, &ChannelAlerts::All {});

    let text = text(&post);
    assert!(
        text.contains("• team=&lt;!channel&gt; &amp; &lt;https://attacker.test|click&gt;: "),
        "{text}"
    );
    assert!(!text.contains("<!channel>"), "{text}");
}

#[test]
fn a_post_past_the_length_slack_shows_whole_is_cut_with_a_link_to_the_rest() {
    // Two alerts of ten splits each, with values near the longest a label's value may be, so
    // the post overflows.
    let long = "x".repeat(250);
    let fired: Vec<Firing> = (0..20)
        .map(|n| Firing {
            alert: spent(if n < 10 { 100 } else { 80 }),
            split: accept(&format!(r#"{{"team":"{n}{long}"}}"#)),
            spent: Total::from(1_000_u64),
            reaches_at: None,
        })
        .collect();

    let post = post_of(&split_budget(), &fired, &ChannelAlerts::All {});

    let text = text(&post);
    assert!(
        text.chars().count() <= POST_LENGTH,
        "{}",
        text.chars().count()
    );
    assert!(
        text.contains(
            "_…and more: <https://tidegate.example.test/budgets?organization=org_attune\
             #budget-search|see it in Tidegate>_\n\n_Posted here because"
        ),
        "{text}"
    );
    assert!(text.ends_with("|Change it in Tidegate>_"), "{text}");
}

#[test]
fn the_welcome_says_who_added_the_channel_and_what_it_will_get() {
    let tenant: TenantId = accept(r#""org_attune""#);

    let post = welcome_post(
        "Attune <& co>",
        "Ada Lovelace",
        &ChannelAlerts::All {},
        &origin(),
        &tenant,
    );

    assert_eq!(
        text(&post),
        "Ada Lovelace added this channel to Attune &lt;&amp; co&gt;'s budget alerts on Tidegate. \
         It will get every budget's alerts: a post as a budget's spend nears its limit.\n\
         \n\
         _<https://tidegate.example.test/settings/alerts?organization=org_attune|Change or remove \
         it in Tidegate>_"
    );
    assert_eq!(json!(post["mrkdwn"]), json!(true));
}
