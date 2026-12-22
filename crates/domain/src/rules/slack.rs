//! What Tidegate posts to a Slack channel: a budget's alerts that fired, which say what its mail
//! says, in Slack's markup; a change to who has access to the organization; and the message that
//! greets a channel as it is added.
//!
//! A post is Slack's `text`, in its `mrkdwn`: `*bold*`, `<url|label>` links, and `&`, `<`, and `>`
//! escaped wherever text comes from an organization (its name, a split's values), so nothing an
//! organization names can make a link or mention. Its JSON is what the outbox keeps and the
//! sender posts as it is.

use serde_json::{Value, json};

use crate::ids::TenantId;
use crate::model::{Actor, Change, ChannelAlerts, PersonRole, Through};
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
        ChannelAlerts::None {} => "no budget's alerts",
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
    for (each, firings) in &fired {
        lines.push(String::new());
        lines.push(format!("*{}:*", heading(each.alert)));
        for firing in firings.iter().take(POSTED_SPLITS) {
            let split = (!firing.split.as_map().is_empty()).then(|| split(&firing.split));
            lines.push(format!(
                "• {}",
                escape(&item(mail, each.alert, firing, split.as_deref()))
            ));
        }
        if each.splits > POSTED_SPLITS {
            lines.push(format!("• and {} more.", each.splits - POSTED_SPLITS));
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

/// What access changes are, as a channel's welcome says it.
const ACCESS_CHANGES: &str = "access changes: a post as people join, leave, or change roles, and \
                              as API keys are created or revoked";

/// What budget alerts are, as a channel's welcome says it.
const BUDGET_ALERTS: &str = "a post as a budget's spend nears its limit";

/// The post that greets a channel as an admin adds it: who added it, for which organization, and
/// what it will get: budget alerts (`alerts`), access changes (`access_changes`), or both.
pub fn welcome_post(
    organization: &str,
    added_by: &str,
    alerts: &ChannelAlerts,
    access_changes: bool,
    origin: &Origin,
    tenant: &TenantId,
) -> Value {
    let added = escape(added_by);
    let organization = escape(organization);
    let line = match (alerts, access_changes) {
        (ChannelAlerts::None {}, _) => format!(
            "{added} added this channel to {organization}'s alerts on Tidegate. It will get \
             {ACCESS_CHANGES}."
        ),
        (alerts @ (ChannelAlerts::All {} | ChannelAlerts::Chosen { .. }), false) => format!(
            "{added} added this channel to {organization}'s budget alerts on Tidegate. It will \
             get {}: {BUDGET_ALERTS}.",
            gets(alerts),
        ),
        (alerts @ (ChannelAlerts::All {} | ChannelAlerts::Chosen { .. }), true) => format!(
            "{added} added this channel to {organization}'s alerts on Tidegate. It will get {}: \
             {BUDGET_ALERTS}. It will also get {ACCESS_CHANGES}.",
            gets(alerts),
        ),
    };
    let url = channels_link(origin, tenant);
    let footer = format!("_{}_", link(&url, "Change or remove it in Tidegate"));
    post(&[line], &footer, &url)
}

/// A person an access change's post names, from their row: their name, if they have one, and
/// their email.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Named<'a> {
    /// Their name.
    pub name: Option<&'a str>,
    /// Their email.
    pub email: &'a str,
}

/// Who made a change, as an access change's post names them: a person by the label the history
/// recorded for them, else by their name and email (`person`, their row), else by their id,
/// followed by the agent they acted through, if any; a key by its id; the deployment by its
/// label. Not yet escaped.
pub fn actor_name(actor: &Actor, person: Option<Named<'_>>) -> String {
    match actor {
        Actor::Person {
            user,
            through,
            label,
        } => {
            let who = match (label, person) {
                (Some(label), _) => label.as_str().to_owned(),
                (
                    None,
                    Some(Named {
                        name: Some(name),
                        email,
                    }),
                ) => format!("{name} ({email})"),
                (None, Some(Named { name: None, email })) => email.to_owned(),
                (None, None) => user.clone(),
            };
            match through {
                Some(Through::Agent { client }) => format!("{who}, through {client},"),
                Some(Through::Deployment { .. }) | None => who,
            }
        }
        Actor::Key { key } => format!("key {}", key.as_str()),
        Actor::Deployment { label } => label.as_str().to_owned(),
    }
}

/// An access change's post, but for the change: the organization, who made the change (and, for
/// a person, their row, which [`actor_name`] reads), and where its footer links to.
#[derive(Clone, Copy, Debug)]
pub struct AccessPost<'a> {
    /// The organization's name.
    pub organization: &'a str,
    /// Who made the change.
    pub actor: &'a Actor,
    /// The actor's row, for a person.
    pub person: Option<Named<'a>>,
    /// Tidegate's origin, which the footer links to.
    pub origin: &'a Origin,
    /// The organization.
    pub tenant: &'a TenantId,
}

/// The post of a change to who has access to the organization, to a channel that gets access
/// changes: who made it and what it did, by the emails of the people it was about, then why the
/// channel gets it and where to change that. Tidegate's own access changes
/// ([`Change::changes_access`]) and a deployment's entry, which says its summary with its subject
/// in place, are posted; `None` for any other change. A deployment's entry is told whether or not
/// it was marked an access change: the caller asks only for those that were. A key is told by its
/// name, role, app, and environment, never its secret.
pub fn access_post(context: &AccessPost<'_>, change: &Change) -> Option<Value> {
    let organization = escape(context.organization);
    let by_themselves =
        |person: &str| matches!(context.actor, Actor::Person { user, .. } if user == person);
    let what = match change {
        Change::MemberAdded { member } if by_themselves(&member.person) => {
            format!("joined {organization} as {}.", as_role(member.role))
        }
        Change::MemberAdded { member } => format!(
            "added {} to {organization} as {}.",
            escape(&member.email),
            as_role(member.role),
        ),
        Change::MemberRoleChanged {
            email,
            after: PersonRole::Admin,
            ..
        } => format!("made {} an admin of {organization}.", escape(email)),
        Change::MemberRoleChanged {
            email,
            before,
            after,
            ..
        } => format!(
            "changed {}'s role in {organization} from {} to {}.",
            escape(email),
            before.as_str(),
            after.as_str(),
        ),
        Change::MemberRemoved { member } if by_themselves(&member.person) => {
            format!("left {organization}.")
        }
        Change::MemberRemoved { member } => format!(
            "removed {} from {organization} (was {}).",
            escape(&member.email),
            as_role(member.role),
        ),
        Change::KeyCreated { key } | Change::KeyRevoked { key } => {
            let verb = if matches!(change, Change::KeyCreated { .. }) {
                "created"
            } else {
                "revoked"
            };
            let holder = match &key.app {
                Some(app) => format!("{organization}'s app `{}`", escape(app.as_str())),
                None => organization.clone(),
            };
            format!(
                "{verb} {} key {} for {holder} in `{}`.",
                key.role.as_str(),
                escape(key.name.as_str()),
                escape(key.environment.as_str()),
            )
        }
        Change::Deployment {
            summary, subject, ..
        } => {
            let summary = summary.as_str();
            let said = match subject {
                Some(subject) => summary
                    .split(crate::model::SUBJECT)
                    .map(escape)
                    .collect::<Vec<_>>()
                    .join(&escape(subject.as_str())),
                None => escape(summary),
            };
            let end = if summary.ends_with(['.', '!', '?']) {
                ""
            } else {
                "."
            };
            format!("{said}{end}")
        }
        Change::AppDefined { .. }
        | Change::AppRemoved { .. }
        | Change::MeterDefined { .. }
        | Change::MeterRemoved { .. }
        | Change::PriceSet { .. }
        | Change::PriceRemoved { .. }
        | Change::BudgetDefined { .. }
        | Change::LimitChanged { .. }
        | Change::BudgetRemoved { .. }
        | Change::BudgetStatusChanged { .. }
        | Change::BudgetRenamed { .. }
        | Change::BudgetAlertsChanged { .. }
        | Change::AlertAddressSet { .. }
        | Change::AlertAddressRemoved { .. }
        | Change::SlackChannelAdded { .. }
        | Change::SlackChannelAlertsChanged { .. }
        | Change::SlackChannelRemoved { .. }
        | Change::GitHubConnected { .. }
        | Change::GitHubSettingsChanged { .. }
        | Change::GitHubDisconnected { .. } => return None,
    };
    let line = format!(
        "{} {what}",
        escape(&actor_name(context.actor, context.person))
    );
    let url = channels_link(context.origin, context.tenant);
    let footer = format!(
        "_Posted here because an admin of {organization} added this channel for access changes. \
         {}_",
        link(&url, "Change it in Tidegate"),
    );
    Some(post(&[line], &footer, &url))
}

/// A role, as a sentence says it.
fn as_role(role: PersonRole) -> &'static str {
    match role {
        PersonRole::Admin => "an admin",
        PersonRole::Member => "a member",
    }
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
