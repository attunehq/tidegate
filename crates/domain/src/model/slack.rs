//! Slack channels that budget alerts are posted to: which budgets' alerts each gets, and the
//! requests that connect, change, and disconnect one (DESIGN.md, "Slack").

use serde::de::{self, DeserializeOwned};
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::ToSchema;

use crate::ids::{AppId, BudgetId, SlackChannelId, SlackWorkspaceId};
use crate::maps::bounded_seq;
use crate::num::Timestamp;
use crate::value::quote;

/// The most budgets, and the most apps, one channel names.
pub const MAX_CHANNEL_CHOICES: usize = 100;

/// Which budgets' alerts a Slack channel gets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", tag = "_tag", deny_unknown_fields)]
pub enum ChannelAlerts {
    /// Every budget's, those defined later included.
    // An empty struct variant, not a unit one, so `deny_unknown_fields` refuses extra keys in it.
    All {},
    /// The chosen budgets', and those of every budget of the chosen apps, those defined later
    /// included. A budget that is both chosen and an app's posts once. A chosen budget or app that
    /// is removed leaves the choice with it; with none left, the channel gets nothing.
    Chosen {
        /// Budgets, by id: 0 to 100, each once, kept in id order.
        #[serde(deserialize_with = "id_set")]
        #[schema(max_items = 100)]
        budgets: Vec<BudgetId>,
        /// Apps, by id, whose budgets' alerts the channel gets (a budget of the organization's,
        /// counting every app, is no app's): 0 to 100, each once, kept in id order.
        #[serde(deserialize_with = "id_set")]
        #[schema(max_items = 100)]
        apps: Vec<AppId>,
    },
}

crate::object_only!(ChannelAlerts);

/// A list of ids as a set: at most [`MAX_CHANNEL_CHOICES`], none repeated, sorted.
fn id_set<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned + Ord + AsRef<str>,
{
    let mut ids = bounded_seq::<D, T>(deserializer, MAX_CHANNEL_CHOICES)?;
    ids.sort();
    if let Some(pair) = ids.windows(2).find(|pair| pair[0] == pair[1]) {
        return Err(de::Error::custom(format!(
            "{} appears more than once",
            quote(pair[0].as_ref())
        )));
    }
    Ok(ids)
}

/// Why Slack stopped taking a channel's posts, so none is posted until an admin adds the channel
/// again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SlackProblem {
    /// The channel was archived.
    Archived,
    /// The channel is gone, or Tidegate can no longer see it.
    ChannelNotFound,
    /// Tidegate's app was removed from the workspace, or its webhook for the channel was, or the
    /// workspace is gone.
    Removed,
    /// The workspace's admins don't allow posts there this way.
    Prohibited,
}

impl SlackProblem {
    /// The problem as the tables and the wire spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Archived => "archived",
            Self::ChannelNotFound => "channel_not_found",
            Self::Removed => "removed",
            Self::Prohibited => "prohibited",
        }
    }

    /// The problem the tables spell `value`, or `None` for any other text.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "archived" => Some(Self::Archived),
            "channel_not_found" => Some(Self::ChannelNotFound),
            "removed" => Some(Self::Removed),
            "prohibited" => Some(Self::Prohibited),
            _ => None,
        }
    }
}

/// A Slack channel the organization's budget alerts are posted to (`GET …/slack-channels`). Its
/// webhook, which posts to it, is never shown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SlackChannel {
    /// The workspace, by Slack's id.
    pub workspace_id: SlackWorkspaceId,
    /// The workspace's name, as Slack named it when the channel was added.
    pub workspace: String,
    /// The channel, by Slack's id.
    pub channel_id: SlackChannelId,
    /// The channel's name, as Slack named it when the channel was added, such as `#sre`.
    pub channel: String,
    /// Which budgets' alerts it gets.
    pub alerts: ChannelAlerts,
    /// When it was added, or last added again.
    pub added_at: Timestamp,
    /// Why Slack stopped taking its posts, or null while it takes them. Adding the channel again
    /// clears it.
    #[schema(required = true)]
    pub problem: Option<SlackProblem>,
}

/// A request to start adding a Slack channel (`POST …/slack-installs`): which budgets' alerts it
/// is to get. Slack asks which channel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct StartSlackInstall {
    /// Which budgets' alerts the channel is to get. A channel added again takes these in place of
    /// its own.
    pub alerts: ChannelAlerts,
}

crate::object_only!(StartSlackInstall);

/// Where to send the admin to choose a channel: Slack's page, which sends them back to Tidegate
/// to finish.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct SlackInstallStart {
    /// Slack's authorization URL.
    pub url: String,
}

/// A request to change which budgets' alerts a channel gets
/// (`PUT …/slack-channels/{workspace}/{channel}`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct SetChannelAlerts {
    /// Which budgets' alerts it gets from now on.
    pub alerts: ChannelAlerts,
}

crate::object_only!(SetChannelAlerts);
