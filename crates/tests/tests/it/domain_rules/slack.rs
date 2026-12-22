//! What Tidegate posts to Slack: a budget's alerts, saying what the mail says in Slack's markup,
//! with nothing an organization names able to make a link or a mention, kept to the length Slack
//! shows whole; a change to who has access to the organization, saying who did what to whom; and
//! the post that greets a channel.

use serde_json::{Value, json};
use tidegate_domain::ids::{ActorLabel, Email, Kind, Summary};
use tidegate_domain::ids::{OrganizationName, TenantId};
use tidegate_domain::maps::Split;
use tidegate_domain::model::{
    Actor, Alert, AlertKind, BudgetDefinition, Change, ChannelAlerts, DeploymentEntry, Through,
    Window,
};
use tidegate_domain::num::AlertPercent;
use tidegate_domain::rules::alerts::{AlertMail, FiredAlert, Firing};
use tidegate_domain::rules::slack::{
    AccessPost, Named, POST_LENGTH, access_post, actor_name, alert_post, welcome_post,
};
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
fn post_of(budget: &BudgetDefinition, fired: &[FiredAlert], alerts: &ChannelAlerts) -> Value {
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
    let fired = [FiredAlert {
        alert: spent(100),
        splits: 1,
        firings: vec![Firing {
            split: Split::empty(),
            spent: Total::from(512_345_678_u64),
            reaches_at: None,
        }],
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
    let fired = [FiredAlert {
        alert: spent(100),
        splits: 1,
        firings: vec![Firing {
            split: accept(r#"{"team":"<!channel> & <https://attacker.test|click>"}"#),
            spent: Total::from(1_000_u64),
            reaches_at: None,
        }],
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
    let fired = [100, 80].map(|percent| FiredAlert {
        alert: spent(percent),
        splits: 10,
        firings: (0..10)
            .map(|n| Firing {
                split: accept(&format!(r#"{{"team":"{n}{long}"}}"#)),
                spent: Total::from(1_000_u64),
                reaches_at: None,
            })
            .collect(),
    });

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
        false,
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
}

#[test]
fn the_welcome_says_a_channel_gets_access_changes_with_budget_alerts_or_alone() {
    let tenant: TenantId = accept(r#""org_attune""#);
    let welcome = |alerts: &ChannelAlerts| {
        let post = welcome_post("Attune", "Ada Lovelace", alerts, true, &origin(), &tenant);
        text(&post).lines().next().unwrap().to_owned()
    };

    assert_eq!(
        welcome(&ChannelAlerts::All {}),
        "Ada Lovelace added this channel to Attune's alerts on Tidegate. It will get every \
         budget's alerts: a post as a budget's spend nears its limit. It will also get access \
         changes: a post as people join, leave, or change roles, and as API keys are created or \
         revoked."
    );
    assert_eq!(
        welcome(&ChannelAlerts::None {}),
        "Ada Lovelace added this channel to Attune's alerts on Tidegate. It will get access \
         changes: a post as people join, leave, or change roles, and as API keys are created or \
         revoked."
    );
}

/// An access change's post's text, in Attune <& co>, by `actor`, whose row, for a person, is
/// Jess's.
fn access_text(actor: &Actor, change: &Change) -> Option<String> {
    let tenant: TenantId = accept(r#""org_attune""#);
    let origin = origin();
    let context = AccessPost {
        organization: "Attune <& co>",
        actor,
        person: Some(Named {
            name: Some("Jess"),
            email: "jess@attune.test",
        }),
        origin: &origin,
        tenant: &tenant,
    };
    access_post(&context, change).map(|post| text(&post).to_owned())
}

/// The first line of an access change's post, by Jess, `user_jess`.
fn by_jess(change: &str) -> String {
    let text = access_text(&Actor::person("user_jess"), &accept(change)).expect("posted");
    text.lines().next().unwrap().to_owned()
}

#[test]
fn an_access_change_says_who_did_what_to_whom_in_the_organization() {
    let attune = "Attune &lt;&amp; co&gt;";
    for (change, says) in [
        (
            r#"{"_tag":"MemberAdded","member":{"person":"user_alex","email":"alex@attune.test","role":"member"}}"#,
            format!("Jess (jess@attune.test) added alex@attune.test to {attune} as a member."),
        ),
        (
            r#"{"_tag":"MemberAdded","member":{"person":"user_jess","email":"jess@attune.test","role":"admin"}}"#,
            format!("Jess (jess@attune.test) joined {attune} as an admin."),
        ),
        (
            r#"{"_tag":"MemberRoleChanged","person":"user_alex","email":"alex@attune.test","before":"member","after":"admin"}"#,
            format!("Jess (jess@attune.test) made alex@attune.test an admin of {attune}."),
        ),
        (
            r#"{"_tag":"MemberRoleChanged","person":"user_alex","email":"alex@attune.test","before":"admin","after":"member"}"#,
            format!(
                "Jess (jess@attune.test) changed alex@attune.test's role in {attune} from admin \
                 to member."
            ),
        ),
        (
            r#"{"_tag":"MemberRemoved","member":{"person":"user_alex","email":"alex@attune.test","role":"admin"}}"#,
            format!(
                "Jess (jess@attune.test) removed alex@attune.test from {attune} (was an admin)."
            ),
        ),
        (
            r#"{"_tag":"MemberRemoved","member":{"person":"user_jess","email":"jess@attune.test","role":"member"}}"#,
            format!("Jess (jess@attune.test) left {attune}."),
        ),
        (
            r#"{"_tag":"KeyCreated","key":{"id":"k1","name":"ci <runner>","role":"spender","app":"web","environment":"staging"}}"#,
            format!(
                "Jess (jess@attune.test) created spender key ci &lt;runner&gt; for {attune}'s app \
                 `web` in `staging`."
            ),
        ),
        (
            r#"{"_tag":"KeyRevoked","key":{"id":"k1","name":"ci","role":"manager","app":null,"environment":"production"}}"#,
            format!("Jess (jess@attune.test) revoked manager key ci for {attune} in `production`."),
        ),
    ] {
        assert_eq!(by_jess(change), says);
    }
}

#[test]
fn an_access_changes_post_says_why_the_channel_gets_it_and_never_a_keys_secret() {
    let text = access_text(
        &Actor::person("user_jess"),
        &accept(
            r#"{"_tag":"KeyCreated","key":{"id":"k1","name":"ci","role":"spender","app":null,"environment":"production"}}"#,
        ),
    )
    .unwrap();

    assert!(
        text.ends_with(
            "\n\n_Posted here because an admin of Attune &lt;&amp; co&gt; added this channel for \
             access changes. <https://tidegate.example.test/settings/alerts?organization=\
             org_attune|Change it in Tidegate>_"
        ),
        "{text}"
    );
    assert!(!text.contains("k1"), "a key is told by its name: {text}");
}

#[test]
fn a_deployments_entry_posts_its_summary_with_its_subject_in_place() {
    let entry = |summary: &str, subject: Option<&str>| {
        DeploymentEntry::new(
            Kind::parse("invitation.sent").unwrap(),
            Summary::parse(summary).unwrap(),
            subject.map(|email| Email::parse(email).unwrap()),
            json!({}),
        )
        .unwrap()
        .access_change()
        .into_change()
    };
    let first = |change: &Change| {
        access_text(&Actor::person("user_jess"), change)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .to_owned()
    };

    assert_eq!(
        first(&entry(
            "invited {subject} as <an admin>",
            Some("alex@attune.test")
        )),
        "Jess (jess@attune.test) invited alex@attune.test as &lt;an admin&gt;."
    );
    assert_eq!(
        first(&entry("withdrew every invitation!", None)),
        "Jess (jess@attune.test) withdrew every invitation!"
    );
}

#[test]
fn a_change_that_isnt_to_access_posts_nothing() {
    let change: Change = accept(r#"{"_tag":"AlertAddressSet","address":"a@attune.test"}"#);
    assert_eq!(access_text(&Actor::person("user_jess"), &change), None);
}

#[test]
fn an_access_changes_actor_is_named_by_label_name_and_email_agent_key_or_deployment() {
    let jess = Some(Named {
        name: Some("Jess"),
        email: "jess@attune.test",
    });
    let agent = Actor::person("user_jess").through(Through::Agent {
        client: "Claude".to_owned(),
    });
    let staff =
        Actor::person("user_sam").labeled(ActorLabel::parse("Sam Lee (Example staff)").unwrap());
    let key: Actor = accept(r#"{"_tag":"Key","key":"k1"}"#);

    assert_eq!(
        actor_name(&Actor::person("user_jess"), jess),
        "Jess (jess@attune.test)"
    );
    assert_eq!(
        actor_name(
            &Actor::person("user_jess"),
            Some(Named {
                name: None,
                email: "jess@attune.test"
            })
        ),
        "jess@attune.test"
    );
    assert_eq!(actor_name(&Actor::person("user_gone"), None), "user_gone");
    assert_eq!(
        actor_name(&agent, jess),
        "Jess (jess@attune.test), through Claude,"
    );
    assert_eq!(actor_name(&staff, jess), "Sam Lee (Example staff)");
    assert_eq!(actor_name(&key, None), "key k1");
    assert_eq!(
        actor_name(&Actor::deployment(ActorLabel::tidegate()), None),
        "Tidegate"
    );
}
