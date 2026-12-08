//! What Tidegate posts to a Slack channel: a budget's alerts that fired, which say what its mail
//! says, in Slack's markup, and the message that greets a channel as it is added.
//!
//! A post is Slack's `text`, in its `mrkdwn`: `*bold*`, `<url|label>` links, and `&`, `<`, and `>`
//! escaped wherever text comes from an organization (its name, a split's values), so nothing an
//! organization names can make a link or mention. Its JSON is what the outbox keeps and the
//! sender posts as it is.

use serde_json::{Value, json};

use crate::ids::TenantId;
use crate::model::ChannelAlerts;
use crate::rules::alerts::{AlertMail, budget_link, by_alert, heading, headline, item, summary};
use crate::rules::prose::split;
use crate::site::Origin;

/// The most split values one post lists for one alert; past it, the post says how many more.
/// Fewer than a mail's, so a post with every alert a budget can have stays inside the length
/// Slack shows whole.
pub const POSTED_SPLITS: usize = 10;

/// The longest post, in characters: Slack shows up to 4,000 of a message's text before it cuts
/// it, and a post past this ends with a line saying it was cut, and a link to the rest.
pub const POST_LENGTH: usize = 3_900;

/// Text from an organization, escaped for Slack's markup: `&`, `<`, and `>` (Slack's rule), so it
/// can't open a link or a mention.
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// A link, in Slack's markup: `<url|label>`, the label escaped, and `|` in it replaced, since it
/// would end the URL.
fn link(url: &str, label: &str) -> String {
    format!("<{url}|{}>", escape(label).replace('|', "¦"))
}

/// Where an admin changes which channels get alerts, in `tenant`.
pub fn channels_link(origin: &Origin, tenant: &TenantId) -> String {
    format!("{origin}/settings/alerts?organization={}", tenant.as_str())
}

/// What a channel gets, as its posts' footers say it.
fn gets(alerts: &ChannelAlerts) -> &'static str {
    match alerts {
        ChannelAlerts::All {} => "every budget's alerts",
        ChannelAlerts::Chosen { .. } => "the alerts of chosen budgets and apps",
    }
}

/// The post of a budget's alerts that fired in one pass, to a channel that gets `alerts`. It says
/// what the mail says ([`crate::rules::alerts::alert_letter`]): the most pressing alert first,
/// linking to the budget, then every alert, with the splits it fired for (the first
/// [`POSTED_SPLITS`], then how many more), then why the channel gets it and where to change that.
pub fn alert_post(mail: &AlertMail<'_>, alerts: &ChannelAlerts) -> Value {
    let budget = mail.budget;
    let fired = by_alert(mail.fired);
    let budget_url = budget_link(mail.origin, mail.tenant, budget);
    let mut lines = vec![
        format!("*{}*", link(&budget_url, &headline(budget, &fired))),
        escape(&summary(mail)),
    ];
    for (alert, firings) in &fired {
        lines.push(String::new());
        lines.push(format!("*{}:*", heading(*alert)));
        for firing in firings.iter().take(POSTED_SPLITS) {
            let split = (!firing.split.as_map().is_empty()).then(|| split(&firing.split));
            lines.push(format!(
                "• {}",
                escape(&item(mail, *alert, firing, split.as_deref()))
            ));
        }
        if firings.len() > POSTED_SPLITS {
            lines.push(format!("• and {} more.", firings.len() - POSTED_SPLITS));
        }
    }
    let footer = format!(
        "_Posted here because an admin of {} added this channel for {}. {}_",
        escape(mail.organization.as_str()),
        gets(alerts),
        link(
            &channels_link(mail.origin, mail.tenant),
            "Change it in Tidegate"
        ),
    );
    post(&lines, &footer, &budget_url)
}

/// The post that greets a channel as an admin adds it: who added it, for which organization, and
/// what it will get.
pub fn welcome_post(
    organization: &str,
    added_by: &str,
    alerts: &ChannelAlerts,
    origin: &Origin,
    tenant: &TenantId,
) -> Value {
    let lines = [format!(
        "{} added this channel to {}'s budget alerts on Tidegate. It will get {}: a post as a \
         budget's spend nears its limit.",
        escape(added_by),
        escape(organization),
        gets(alerts),
    )];
    let url = channels_link(origin, tenant);
    let footer = format!("_{}_", link(&url, "Change or remove it in Tidegate"));
    post(&lines, &footer, &url)
}

/// A post of `lines` and then `footer`, kept to [`POST_LENGTH`]: past it, lines are dropped from
/// the end, and a line linking to `more` says so, before the footer.
fn post(lines: &[String], footer: &str, more: &str) -> Value {
    let cut = format!("_…and more: {}_", link(more, "see it in Tidegate"));
    let mut text = String::new();
    let mut length = 0;
    let budget = POST_LENGTH.saturating_sub(footer.chars().count() + 2);
    for (index, line) in lines.iter().enumerate() {
        let size = line.chars().count() + 1;
        let reserve = if index + 1 == lines.len() {
            0
        } else {
            cut.chars().count() + 1
        };
        if length + size + reserve > budget {
            text.push_str(&cut);
            text.push('\n');
            break;
        }
        text.push_str(line);
        text.push('\n');
        length += size;
    }
    text.push('\n');
    text.push_str(footer);
    json!({
        "text": text,
        "mrkdwn": true,
        "unfurl_links": false,
        "unfurl_media": false,
    })
}
