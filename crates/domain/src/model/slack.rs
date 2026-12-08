//! Slack channels that budget alerts and access changes are posted to: which budgets' alerts each
//! gets, whether it gets the organization's access changes, and the requests that connect,
//! change, and disconnect one (DESIGN.md, "Slack").

use serde::de::{self, DeserializeOwned};
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::ToSchema;

use crate::ids::{AppId, BudgetId, SlackChannelId, SlackWorkspaceId};
use crate::maps::bounded_seq;
use crate::num::Timestamp;
use crate::value::{InvalidValue, quote};

/// The most budgets, and the most apps, one channel names.
pub const MAX_CHANNEL_CHOICES: usize = 100;

/// Which budgets' alerts a Slack channel gets: every budget's, the chosen ones', or none, for a
/// channel that gets only access changes ([`ChannelPosts`]).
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
    /// No budget's: the channel gets only the organization's access changes. Unlike a choice
    /// whose budgets and apps were all removed, which the channel was set to get and lost, this
    /// is what an admin chose.
    None {},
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

/// A Slack channel the organization's budget alerts or access changes are posted to
/// (`GET …/slack-channels`). Its webhook, which posts to it, is never shown.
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
    /// Whether it gets the organization's access changes: a post as a person is added, joins,
    /// changes role, leaves, or is removed, and as an API key is created or revoked.
    pub access_changes: bool,
    /// When it was added, or last added again.
    pub added_at: Timestamp,
    /// Why Slack stopped taking its posts, or null while it takes them. Adding the channel again
    /// clears it.
    #[schema(required = true)]
    pub problem: Option<SlackProblem>,
}

/// What a Slack channel gets: which budgets' alerts, and whether the organization's access
/// changes. It gets one or both: budget alerts of [`ChannelAlerts::None`] with access changes off
/// is refused. The request that starts adding a channel (`POST …/slack-installs`), where Slack
/// then asks which channel, and the one that changes what a channel gets
/// (`PUT …/slack-channels/{workspace}/{channel}`); a channel added again takes these in place of
/// its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ChannelPosts {
    /// Which budgets' alerts the channel gets.
    alerts: ChannelAlerts,
    /// Whether it gets the organization's access changes.
    access_changes: bool,
}

/// Why a channel can't get what was asked: nothing at all.
pub const NOTHING_POSTED: &str = "a channel gets budget alerts, access changes, or both";

impl ChannelPosts {
    /// What a channel gets, if it gets something: budget alerts other than
    /// [`ChannelAlerts::None`], access changes, or both.
    pub fn new(alerts: ChannelAlerts, access_changes: bool) -> Result<Self, InvalidValue> {
        if alerts == (ChannelAlerts::None {}) && !access_changes {
            return Err(InvalidValue::new(NOTHING_POSTED));
        }
        Ok(Self {
            alerts,
            access_changes,
        })
    }

    /// Which budgets' alerts the channel gets.
    pub fn alerts(&self) -> &ChannelAlerts {
        &self.alerts
    }

    /// Whether it gets the organization's access changes.
    pub fn access_changes(&self) -> bool {
        self.access_changes
    }
}

/// The fields of [`ChannelPosts`], before they are checked.
#[derive(Deserialize)]
#[serde(remote = "Self", rename_all = "camelCase", deny_unknown_fields)]
struct ChannelPostsFields {
    alerts: ChannelAlerts,
    access_changes: bool,
}

crate::object_only!(ChannelPostsFields, deserialize);

impl<'de> Deserialize<'de> for ChannelPosts {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // The trait's decoding, which reads only an object, not the derived inherent one.
        let fields = <ChannelPostsFields as Deserialize>::deserialize(deserializer)?;
        Self::new(fields.alerts, fields.access_changes).map_err(de::Error::custom)
    }
}

/// Where to send the admin to choose a channel: Slack's page, which sends them back to Tidegate
/// to finish.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct SlackInstallStart {
    /// Slack's authorization URL.
    pub url: String,
}
