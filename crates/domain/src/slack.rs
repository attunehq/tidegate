//! Posting budget alerts to Slack: Tidegate's Slack app, the authorization URL an admin adds a
//! channel through, reading Slack's answer to the code exchange, and reading a webhook's answer to
//! a post. The HTTP calls are the server's (`crates/server/src/slack.rs`).
//!
//! An admin adds a channel through Slack's OAuth flow with the `incoming-webhook` scope alone:
//! Slack asks which channel, and the exchange answers a webhook that posts to that channel and
//! nothing else. Tidegate keeps the webhook and drops the access token the exchange also
//! answers, never storing or logging it, so all it holds is the power to post in the channels
//! admins chose (DESIGN.md, "Slack").

use std::fmt;

use serde::Deserialize;
use url::Url;

use crate::ids::{SlackChannelId, SlackWorkspaceId};
use crate::model::SlackProblem;
use crate::site::Origin;

/// How long an admin has to choose a channel at Slack, from the moment Tidegate sends them there:
/// ten minutes. Past it, Slack's answer finishes nothing, and they start again.
pub const INSTALL_LIFETIME_MS: i64 = 10 * 60 * 1000;

/// Tidegate's Slack app, or the dev stand-in for it: where an admin chooses a channel, where the
/// code is traded, and where its webhooks must point. A plain struct, so tests and `pnpm dev` can
/// point it at their own.
#[derive(Clone)]
pub struct SlackApp {
    /// Where the admin is sent to choose a channel.
    pub authorization_endpoint: Url,
    /// Where the server trades the code for the channel's webhook (`oauth.v2.access`).
    pub token_endpoint: Url,
    /// What every webhook's URL starts with: Slack's `https://hooks.slack.com/`. A webhook
    /// anywhere else is refused, so Tidegate never posts anywhere but Slack.
    pub webhook_prefix: String,
    /// The app's client id at Slack.
    pub client_id: String,
    /// The app's client secret at Slack. `Debug` hides it.
    pub client_secret: String,
}

impl fmt::Debug for SlackApp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlackApp")
            .field(
                "authorization_endpoint",
                &self.authorization_endpoint.as_str(),
            )
            .field("token_endpoint", &self.token_endpoint.as_str())
            .field("webhook_prefix", &self.webhook_prefix)
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .finish()
    }
}

impl SlackApp {
    /// Slack, with the app's client id and secret there.
    pub fn slack(client_id: String, client_secret: String) -> Self {
        Self {
            authorization_endpoint: fixed_url("https://slack.com/oauth/v2/authorize"),
            token_endpoint: fixed_url("https://slack.com/api/oauth.v2.access"),
            webhook_prefix: "https://hooks.slack.com/".to_owned(),
            client_id,
            client_secret,
        }
    }

    /// The dev stand-in for Slack (`tools/dev-identity.ts`) at `origin`, which serves Slack's
    /// paths, and the webhooks it answers, under `/slack/` of that one origin.
    pub fn stand_in(
        origin: &Origin,
        client_id: String,
        client_secret: String,
    ) -> Result<Self, url::ParseError> {
        Ok(Self {
            authorization_endpoint: Url::parse(&format!("{origin}/slack/oauth/v2/authorize"))?,
            token_endpoint: Url::parse(&format!("{origin}/slack/api/oauth.v2.access"))?,
            webhook_prefix: format!("{origin}/slack/hooks/"),
            client_id,
            client_secret,
        })
    }

    /// Where to send an admin to choose a channel: the authorization endpoint with the app's
    /// client id, the `incoming-webhook` scope alone, the callback URI, and `state`. The
    /// endpoint's own query, if it has one, is replaced.
    pub fn authorization_url(&self, redirect_uri: &str, state: &str) -> Url {
        let mut url = self.authorization_endpoint.clone();
        url.query_pairs_mut()
            .clear()
            .append_pair("client_id", &self.client_id)
            .append_pair("scope", "incoming-webhook")
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("state", state);
        url
    }
}

/// One of Slack's fixed endpoints, written as a literal above.
fn fixed_url(text: &'static str) -> Url {
    match Url::parse(text) {
        Ok(url) => url,
        // Only the literal URLs above reach here, and they parse (a test builds `slack`).
        Err(error) => unreachable!("{text} is not a URL: {error}"),
    }
}

/// A channel's webhook: the URL that posts to it. A secret, since whoever holds it can post
/// there, so `Debug` hides it and it has no `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct Webhook(String);

impl Webhook {
    /// The webhook as the tables hold it, which was checked when it was added.
    pub fn stored(url: String) -> Self {
        Self(url)
    }

    /// The URL, to post to or to store.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Webhook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Webhook(<redacted>)")
    }
}

/// The channel an admin chose, as Slack's exchange answered it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    /// The workspace, by Slack's id.
    pub workspace_id: SlackWorkspaceId,
    /// The workspace's name.
    pub workspace: String,
    /// The channel, by Slack's id.
    pub channel_id: SlackChannelId,
    /// The channel's name, such as `#sre`.
    pub channel: String,
    /// The webhook that posts to it.
    pub webhook: Webhook,
}

/// Why Slack's answer to the exchange couldn't be used. Its `Display` is the reason the log
/// records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlackFailure {
    /// `Slack's token endpoint answered <status>`.
    TokenStatus(u16),
    /// `Slack refused the code: <error>`: an answer with `ok` false, naming its error
    /// (`invalid_code`, `bad_redirect_uri`, `invalid_client_id`, ...). Only the error's code is
    /// kept.
    CodeRefused(String),
    /// `Slack's token endpoint answered no channel`: no webhook, workspace, or channel, or an id
    /// that isn't Slack's form.
    NoChannel,
    /// `Slack's token endpoint answered a webhook that isn't Slack's`.
    WebhookElsewhere,
}

impl fmt::Display for SlackFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TokenStatus(status) => write!(f, "Slack's token endpoint answered {status}"),
            Self::CodeRefused(error) => write!(f, "Slack refused the code: {error}"),
            Self::NoChannel => f.write_str("Slack's token endpoint answered no channel"),
            Self::WebhookElsewhere => {
                f.write_str("Slack's token endpoint answered a webhook that isn't Slack's")
            }
        }
    }
}

/// The form to POST to the token endpoint, in order: `client_id`, `client_secret`, `code`,
/// `redirect_uri`.
pub fn token_request_form(
    app: &SlackApp,
    code: &str,
    redirect_uri: &str,
) -> Vec<(&'static str, String)> {
    vec![
        ("client_id", app.client_id.clone()),
        ("client_secret", app.client_secret.clone()),
        ("code", code.to_owned()),
        ("redirect_uri", redirect_uri.to_owned()),
    ]
}

/// The channel the token endpoint's answer names, or why there is none.
///
/// Slack answers a code it won't trade with a 200 whose `ok` is false and whose `error` names
/// why. The webhook must start with the app's [`SlackApp::webhook_prefix`]. The access token the
/// answer also carries is never read.
pub fn read_token_response(
    app: &SlackApp,
    status: u16,
    body: &[u8],
) -> Result<Installed, SlackFailure> {
    if !(200..300).contains(&status) {
        return Err(SlackFailure::TokenStatus(status));
    }
    let Ok(response) = serde_json::from_slice::<TokenResponse>(body) else {
        return Err(SlackFailure::NoChannel);
    };
    if !response.ok {
        return Err(SlackFailure::CodeRefused(error_code(
            response.error.as_deref().unwrap_or_default(),
        )));
    }
    let (Some(team), Some(hook)) = (response.team, response.incoming_webhook) else {
        return Err(SlackFailure::NoChannel);
    };
    let (Ok(workspace_id), Ok(channel_id)) = (
        SlackWorkspaceId::parse(&team.id),
        SlackChannelId::parse(&hook.channel_id),
    ) else {
        return Err(SlackFailure::NoChannel);
    };
    if !hook.url.starts_with(&app.webhook_prefix) || Url::parse(&hook.url).is_err() {
        return Err(SlackFailure::WebhookElsewhere);
    }
    Ok(Installed {
        workspace_id,
        workspace: name_or(team.name, &team.id),
        channel_id,
        channel: name_or(hook.channel, &hook.channel_id),
        webhook: Webhook(hook.url),
    })
}

/// A name Slack gave, on one line and at most 200 characters, or the id when it gave none.
fn name_or(name: Option<String>, id: &str) -> String {
    let name = name
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect::<String>();
    if name.trim().is_empty() {
        id.to_owned()
    } else {
        name
    }
}

/// The part of the token endpoint's answer Tidegate reads. Anything else in it, the access token
/// included, is ignored.
#[derive(Deserialize)]
struct TokenResponse {
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    team: Option<Team>,
    #[serde(default)]
    incoming_webhook: Option<IncomingWebhook>,
}

#[derive(Deserialize)]
struct Team {
    id: String,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize)]
struct IncomingWebhook {
    #[serde(default)]
    channel: Option<String>,
    channel_id: String,
    url: String,
}

/// An error's code as the log may record it: its letters, digits, and underscores, at most 64 of
/// them, since the code is Slack's text, and a log line is no place for anything else.
fn error_code(error: &str) -> String {
    let code: String = error
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(64)
        .collect();
    if code.is_empty() {
        "an unnamed error".to_owned()
    } else {
        code
    }
}

/// What came of posting to a webhook, from its answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Posted {
    /// Slack took it.
    Sent,
    /// It may go through on another try: Slack was busy, limited the rate, or failed.
    Later {
        /// What Slack said, for the logs: its status, and its error's code.
        summary: String,
    },
    /// No post to the channel can go through until an admin adds it again.
    Broken {
        /// Why.
        problem: SlackProblem,
        /// What Slack said, for the logs.
        summary: String,
    },
    /// This post can never go through, though the channel may take others, such as one Slack
    /// found malformed.
    Never {
        /// What Slack said, for the logs.
        summary: String,
    },
}

/// What a webhook's answer to a post means. A webhook answers `ok` with a 200 when it takes a
/// post, and otherwise a status with its error's code as the body: the code decides, since Slack
/// has answered the same code with more than one status over the years, and the status decides
/// only for a code Slack doesn't document (a 429 or 5xx is tried again, as is any other code,
/// within the post's tries).
pub fn read_post_response(status: u16, body: &str) -> Posted {
    let code = error_code(body.trim());
    let summary = format!("Slack's webhook answered {status} ({code})");
    if (200..300).contains(&status) {
        return Posted::Sent;
    }
    let broken = |problem| Posted::Broken {
        problem,
        summary: summary.clone(),
    };
    match code.as_str() {
        "channel_is_archived" => broken(SlackProblem::Archived),
        "channel_not_found" | "user_not_found" => broken(SlackProblem::ChannelNotFound),
        "no_service" | "no_service_id" | "no_active_hooks" | "invalid_token" | "no_team"
        | "team_disabled" => broken(SlackProblem::Removed),
        "action_prohibited" | "posting_to_general_channel_denied" => {
            broken(SlackProblem::Prohibited)
        }
        "invalid_payload" | "no_text" | "too_many_attachments" => Posted::Never { summary },
        _ => Posted::Later { summary },
    }
}

/// The cookie that ties a channel's addition to the browser that started it: `__Host-` over
/// HTTPS, as the sign-in cookie is ([`crate::sign_in::cookie_name`]). Starting an addition sets
/// it to the addition's `state`, and the callback finishes only an addition whose `state` the
/// cookie holds, so no one can start an addition in their own organization and have someone else
/// finish it, posting into a channel of theirs.
pub fn install_cookie_name(origin: &Origin) -> &'static str {
    if origin.is_https() {
        "__Host-tidegate-slack"
    } else {
        "tidegate-slack"
    }
}

/// The `Set-Cookie` value that starts an addition: its `state`, for [`INSTALL_LIFETIME_MS`].
pub fn install_cookie(origin: &Origin, state: &str) -> String {
    set_install_cookie(origin, state, INSTALL_LIFETIME_MS / 1000)
}

/// The `Set-Cookie` value that ends an addition, however it ended: every callback answer
/// carries it.
pub fn clear_install_cookie(origin: &Origin) -> String {
    set_install_cookie(origin, "", 0)
}

fn set_install_cookie(origin: &Origin, value: &str, max_age: i64) -> String {
    let secure = if origin.is_https() { "; Secure" } else { "" };
    // Lax, since Slack sends the browser back with a top-level navigation from its own site.
    format!(
        "{}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}",
        install_cookie_name(origin)
    )
}

/// How adding a channel ended, which the callback sends the admin back to the settings with, for
/// the page to say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallOutcome {
    /// The channel was added.
    Added,
    /// The admin cancelled at Slack.
    Cancelled,
    /// The addition was too old, already finished, or started in another browser, or its session
    /// ended.
    Expired,
    /// The admin may no longer change the organization's alerts.
    Forbidden,
    /// Slack's exchange failed.
    Failed,
    /// This Tidegate posts nothing to Slack.
    Off,
}

impl InstallOutcome {
    /// The outcome as the settings page's `slack` parameter spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
            Self::Forbidden => "forbidden",
            Self::Failed => "failed",
            Self::Off => "off",
        }
    }

    /// Where the callback sends the admin: the alerts settings, in the organization if known,
    /// saying how it ended.
    pub fn location(self, origin: &Origin, tenant: Option<&crate::ids::TenantId>) -> String {
        match tenant {
            Some(tenant) => format!(
                "{origin}/settings/alerts?organization={}&slack={}",
                tenant.as_str(),
                self.as_str()
            ),
            None => format!("{origin}/settings/alerts?slack={}", self.as_str()),
        }
    }
}

/// What Slack's callback carries, once checked against the browser's cookie.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallCallback {
    /// The code to trade (possibly empty, which Slack then refuses).
    pub code: String,
    /// The addition's `state`.
    pub state: String,
}

/// The callback's query checked against the addition the browser's `cookie` names: its `state`
/// must be the cookie's, else the addition is [`InstallOutcome::Expired`] (none started here, or
/// it ended); then a `code`, or, when Slack sends an `error` instead, as when the admin cancels,
/// [`InstallOutcome::Cancelled`] with the `state`, so the addition is still taken and ended.
pub fn read_install_callback(
    cookie: Option<&str>,
    query: Option<&str>,
) -> Result<InstallCallback, (InstallOutcome, Option<String>)> {
    let pairs = url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
        .into_owned()
        .collect::<Vec<_>>();
    let value = |name: &str| {
        pairs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    };
    let state = value("state").filter(|state| !state.is_empty());
    let matched = state
        .clone()
        .filter(|state| cookie.is_some_and(|cookie| cookie == state));
    let Some(state) = matched else {
        return Err((InstallOutcome::Expired, None));
    };
    match (value("code"), value("error")) {
        (Some(code), None) => Ok(InstallCallback { code, state }),
        _ => Err((InstallOutcome::Cancelled, Some(state))),
    }
}
