//! Slack's pure half: the URL an admin is sent to, what the code exchange's answer comes to, what
//! a webhook's answer to a post means, the callback checked against its cookie, and what a
//! channel gets (which budgets' alerts, and whether access changes), as the API reads it. The HTTP is `server_slack`'s.

use tidegate_domain::model::{ChannelAlerts, ChannelPosts, NOTHING_POSTED, SlackProblem};
use tidegate_domain::site::Origin;
use tidegate_domain::slack::{
    InstallCallback, InstallOutcome, Posted, SlackApp, SlackFailure, Webhook, clear_install_cookie,
    install_cookie, read_install_callback, read_post_response, read_token_response,
};

use crate::support::{accept, refuse};

fn app() -> SlackApp {
    SlackApp::slack("1234.5678".to_owned(), "the-slack-secret".to_owned())
}

/// The token endpoint's answer for a channel, `#sre`, with `webhook` as its URL.
fn answer(webhook: &str) -> String {
    format!(
        r##"{{"ok":true,"access_token":"xoxb-never-read","token_type":"bot",
            "team":{{"id":"T0ACME","name":"Acme"}},
            "incoming_webhook":{{"channel":"#sre","channel_id":"C0SRE",
              "configuration_url":"https://acme.slack.com/services/B1","url":"{webhook}"}}}}"##
    )
}

const WEBHOOK: &str = "https://hooks.slack.com/services/T0ACME/B1/abc";

#[test]
fn an_admin_is_sent_to_slack_for_the_incoming_webhook_scope_alone() {
    let url = app().authorization_url("https://tidegate.example.test/auth/slack/callback", "st8");

    assert_eq!(
        url.as_str(),
        "https://slack.com/oauth/v2/authorize?client_id=1234.5678&scope=incoming-webhook\
         &redirect_uri=https%3A%2F%2Ftidegate.example.test%2Fauth%2Fslack%2Fcallback&state=st8"
    );
    // Neither the app nor a webhook shows its secret in a log.
    assert!(!format!("{:?}", app()).contains("the-slack-secret"));
    assert_eq!(
        format!("{:?}", Webhook::stored(WEBHOOK.to_owned())),
        "Webhook(<redacted>)"
    );
}

#[test]
fn the_exchange_answers_the_channel_the_admin_chose_and_its_webhook() {
    let installed = read_token_response(&app(), 200, answer(WEBHOOK).as_bytes()).unwrap();

    assert_eq!(installed.workspace_id.as_str(), "T0ACME");
    assert_eq!(installed.workspace, "Acme");
    assert_eq!(installed.channel_id.as_str(), "C0SRE");
    assert_eq!(installed.channel, "#sre");
    assert_eq!(installed.webhook.expose(), WEBHOOK);
}

#[test]
fn an_exchange_answer_without_a_usable_channel_says_why() {
    let check = |status: u16, body: &str, expected: SlackFailure| {
        assert_eq!(
            read_token_response(&app(), status, body.as_bytes()),
            Err(expected),
            "{status} {body}"
        );
    };
    check(500, &answer(WEBHOOK), SlackFailure::TokenStatus(500));
    check(
        200,
        r#"{"ok":false,"error":"invalid_code"}"#,
        SlackFailure::CodeRefused("invalid_code".to_owned()),
    );
    // Only the error's code reaches the log, whatever Slack's text holds.
    check(
        200,
        r#"{"ok":false,"error":"bad <script> code\nnext line"}"#,
        SlackFailure::CodeRefused("badscriptcodenextline".to_owned()),
    );
    check(
        200,
        r#"{"ok":false}"#,
        SlackFailure::CodeRefused("an unnamed error".to_owned()),
    );
    check(200, "not json", SlackFailure::NoChannel);
    check(
        200,
        r#"{"ok":true,"team":{"id":"T0ACME"}}"#,
        SlackFailure::NoChannel,
    );
    check(
        200,
        &answer(WEBHOOK).replace("C0SRE", "c0sre"),
        SlackFailure::NoChannel,
    );
    // A webhook anywhere but Slack's host, even one that starts like it, is never posted to.
    for elsewhere in [
        "https://hooks.slack.com.attacker.test/services/x",
        "http://hooks.slack.com/services/x",
        "https://attacker.test/?https://hooks.slack.com/",
    ] {
        check(200, &answer(elsewhere), SlackFailure::WebhookElsewhere);
    }
}

#[test]
fn an_exchange_answer_with_no_names_keeps_the_ids_as_names() {
    let body = answer(WEBHOOK)
        .replace(r#""name":"Acme""#, r#""name":"  ""#)
        .replace(r##""channel":"#sre","##, "");

    let installed = read_token_response(&app(), 200, body.as_bytes()).unwrap();

    assert_eq!(
        (installed.workspace.as_str(), installed.channel.as_str()),
        ("T0ACME", "C0SRE")
    );
}

#[test]
fn a_webhooks_answer_says_whether_the_post_went_and_if_not_whether_its_channel_still_takes_posts() {
    // What came of it, without what Slack said.
    let outcome = |status: u16, body: &str| match read_post_response(status, body) {
        Posted::Sent => "sent".to_owned(),
        Posted::Later { .. } => "later".to_owned(),
        Posted::Never { .. } => "never".to_owned(),
        Posted::Broken { problem, .. } => format!("broken: {}", problem.as_str()),
    };
    for (status, body, expected) in [
        (200, "ok", "sent"),
        (410, "channel_is_archived", "broken: archived"),
        (404, "channel_not_found", "broken: channel_not_found"),
        (404, "no_service", "broken: removed"),
        (403, "invalid_token", "broken: removed"),
        (403, "action_prohibited", "broken: prohibited"),
        (400, "invalid_payload", "never"),
        (400, "no_text", "never"),
        (429, "rate_limited", "later"),
        (500, "", "later"),
        // A code Slack doesn't document is tried again rather than breaking the channel.
        (404, "something_new", "later"),
    ] {
        assert_eq!(outcome(status, body), expected, "{status} {body:?}");
    }
    assert_eq!(
        read_post_response(404, "channel_not_found\n"),
        Posted::Broken {
            problem: SlackProblem::ChannelNotFound,
            summary: "Slack's webhook answered 404 (channel_not_found)".to_owned()
        }
    );
}

#[test]
fn the_callback_finishes_only_the_addition_its_browsers_cookie_names() {
    let check = |cookie: Option<&str>, query: &str| read_install_callback(cookie, Some(query));

    assert_eq!(
        check(Some("st8"), "code=c0de&state=st8"),
        Ok(InstallCallback {
            code: "c0de".to_owned(),
            state: "st8".to_owned()
        })
    );
    // An admin who cancels at Slack comes back with an error, and the addition still ends.
    assert_eq!(
        check(Some("st8"), "error=access_denied&state=st8"),
        Err((InstallOutcome::Cancelled, Some("st8".to_owned())))
    );
    // Another browser's addition, or none, finishes nothing and ends nothing.
    for (cookie, query) in [
        (None, "code=c0de&state=st8"),
        (Some("other"), "code=c0de&state=st8"),
        (Some(""), "code=c0de&state="),
        (Some("st8"), "code=c0de"),
    ] {
        assert_eq!(
            check(cookie, query),
            Err((InstallOutcome::Expired, None)),
            "{cookie:?} {query}"
        );
    }
    assert_eq!(
        read_install_callback(Some("st8"), None),
        Err((InstallOutcome::Expired, None))
    );
}

#[test]
fn the_install_cookie_is_host_only_over_https_and_every_callback_clears_it() {
    let https = Origin::parse("https://tidegate.example.test").unwrap();
    let http = Origin::parse("http://127.0.0.1:8080").unwrap();

    assert_eq!(
        install_cookie(&https, "st8"),
        "__Host-tidegate-slack=st8; Path=/; HttpOnly; SameSite=Lax; Max-Age=600; Secure"
    );
    assert_eq!(
        install_cookie(&http, "st8"),
        "tidegate-slack=st8; Path=/; HttpOnly; SameSite=Lax; Max-Age=600"
    );
    assert_eq!(
        clear_install_cookie(&https),
        "__Host-tidegate-slack=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0; Secure"
    );
}

#[test]
fn the_callback_sends_the_admin_back_to_the_alerts_settings_saying_how_it_ended() {
    let origin = Origin::parse("https://tidegate.example.test").unwrap();
    let tenant = accept(r#""org_attune""#);

    assert_eq!(
        InstallOutcome::Added.location(&origin, Some(&tenant)),
        "https://tidegate.example.test/settings/alerts?organization=org_attune&slack=added"
    );
    assert_eq!(
        InstallOutcome::Expired.location(&origin, None),
        "https://tidegate.example.test/settings/alerts?slack=expired"
    );
}

#[test]
fn a_channel_gets_every_budgets_alerts_or_chosen_budgets_and_apps_each_once_or_none() {
    assert_eq!(
        accept::<ChannelAlerts>(r#"{"_tag":"All"}"#),
        ChannelAlerts::All {}
    );
    assert_eq!(
        accept::<ChannelAlerts>(r#"{"_tag":"None"}"#),
        ChannelAlerts::None {}
    );
    // Kept in id order, however they were sent.
    let chosen: ChannelAlerts =
        accept(r#"{"_tag":"Chosen","budgets":["search","daily"],"apps":["web"]}"#);
    assert_eq!(
        serde_json::to_string(&chosen).unwrap(),
        r#"{"_tag":"Chosen","budgets":["daily","search"],"apps":["web"]}"#
    );

    for (json, says) in [
        (
            r#"{"_tag":"Chosen","budgets":["daily","daily"],"apps":[]}"#,
            "daily",
        ),
        (r#"{"_tag":"All","budgets":[]}"#, "budgets"),
        (r#"{"_tag":"Chosen","budgets":[]}"#, "apps"),
        (r#"{"_tag":"Some"}"#, "Some"),
        (r#"{"_tag":"None","budgets":[]}"#, "budgets"),
    ] {
        let message = refuse::<ChannelAlerts>(json);
        assert!(message.contains(says), "{json}: {message}");
    }
    let too_many = (0..=100)
        .map(|n| format!(r#""b{n:03}""#))
        .collect::<Vec<_>>()
        .join(",");
    refuse::<ChannelAlerts>(&format!(
        r#"{{"_tag":"Chosen","budgets":[{too_many}],"apps":[]}}"#
    ));
}

#[test]
fn a_channel_gets_budget_alerts_access_changes_or_both_but_never_nothing() {
    for (json, alerts, access_changes) in [
        (
            r#"{"alerts":{"_tag":"All"},"accessChanges":false}"#,
            ChannelAlerts::All {},
            false,
        ),
        (
            r#"{"alerts":{"_tag":"All"},"accessChanges":true}"#,
            ChannelAlerts::All {},
            true,
        ),
        (
            r#"{"alerts":{"_tag":"None"},"accessChanges":true}"#,
            ChannelAlerts::None {},
            true,
        ),
        // Chosen budgets and apps, none of them: what a channel whose choices were all removed
        // holds, and nothing a request can be refused for.
        (
            r#"{"alerts":{"_tag":"Chosen","budgets":[],"apps":[]},"accessChanges":false}"#,
            ChannelAlerts::Chosen {
                budgets: Vec::new(),
                apps: Vec::new(),
            },
            false,
        ),
    ] {
        let posts = accept::<ChannelPosts>(json);
        assert_eq!(posts.alerts(), &alerts, "{json}");
        assert_eq!(posts.access_changes(), access_changes, "{json}");
        assert_eq!(serde_json::to_string(&posts).unwrap(), json);
    }

    let nothing = refuse::<ChannelPosts>(r#"{"alerts":{"_tag":"None"},"accessChanges":false}"#);
    assert!(nothing.contains(NOTHING_POSTED), "{nothing}");
    assert!(ChannelPosts::new(ChannelAlerts::None {}, false).is_err());
    for (json, says) in [
        (r#"{"alerts":{"_tag":"All"}}"#, "accessChanges"),
        (r#"{"accessChanges":true}"#, "alerts"),
        (
            r#"{"alerts":{"_tag":"All"},"accessChanges":true,"more":1}"#,
            "more",
        ),
        ("[]", "object"),
    ] {
        let message = refuse::<ChannelPosts>(json);
        assert!(message.contains(says), "{json}: {message}");
    }
}
