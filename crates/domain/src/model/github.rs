//! The GitHub App's connections: a GitHub account's installation of the App, connected to an
//! organization, which meters its Actions jobs (DESIGN.md, "GitHub Actions").

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::ids::{AppId, EnvironmentId, KeyId, MeterId, RunnerLabel};
use crate::num::{EstimateMinutes, GitHubId, SafeInt, Timestamp};
use crate::value::InvalidValue;

/// The most runner labels a connection may name a meter for.
pub const MAX_RUNNER_METERS: usize = 100;

/// What kind of GitHub account an installation is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum GitHubAccountKind {
    /// A GitHub organization, whose owners may connect it.
    Organization,
    /// A person's own account, which only that account may connect.
    User,
}

impl GitHubAccountKind {
    /// The kind as the tables and the wire spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Organization => "organization",
            Self::User => "user",
        }
    }

    /// The kind the tables spell `text`, if it is one.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "organization" => Some(Self::Organization),
            "user" => Some(Self::User),
            _ => None,
        }
    }
}

/// The GitHub account an installation is on, as GitHub named it when it was connected. Its login
/// is GitHub's, so a plain string: the history keeps what it recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GitHubAccount {
    /// GitHub's id for the account.
    pub id: GitHubId,
    /// Its login, such as `attunehq`.
    pub login: String,
    /// Whether it is an organization or a person's own.
    pub kind: GitHubAccountKind,
}

/// Which meter each runner label's jobs count on, for labels GitHub's own don't cover: a larger
/// runner's name, or `self-hosted`. At most [`MAX_RUNNER_METERS`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, ToSchema)]
#[schema(value_type = BTreeMap<String, MeterId>)]
pub struct RunnerMeters(BTreeMap<RunnerLabel, MeterId>);

impl RunnerMeters {
    /// The meters, if there are at most [`MAX_RUNNER_METERS`].
    pub fn new(meters: BTreeMap<RunnerLabel, MeterId>) -> Result<Self, InvalidValue> {
        if meters.len() > MAX_RUNNER_METERS {
            return Err(InvalidValue::new(format!(
                "{} runner meters is too many: name at most {MAX_RUNNER_METERS}",
                meters.len()
            )));
        }
        Ok(Self(meters))
    }

    /// The meter a label's jobs count on, if the connection names one, in whatever case either
    /// wrote the label, since GitHub's labels ignore it. One written the same comes first.
    pub fn get(&self, label: &str) -> Option<&MeterId> {
        self.0.get(label).or_else(|| {
            self.iter()
                .find(|(named, _)| named.as_str().eq_ignore_ascii_case(label))
                .map(|(_, meter)| meter)
        })
    }

    /// Each label and its meter, by label.
    pub fn iter(&self) -> impl Iterator<Item = (&RunnerLabel, &MeterId)> {
        self.0.iter()
    }
}

impl<'de> Deserialize<'de> for RunnerMeters {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let meters = BTreeMap::<RunnerLabel, MeterId>::deserialize(deserializer)?;
        Self::new(meters).map_err(serde::de::Error::custom)
    }
}

/// How a connection meters its jobs. Every field may be left out of a request, for its default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", rename_all = "camelCase", deny_unknown_fields)]
pub struct GitHubSettings {
    /// The minutes a job reserves while it runs when Tidegate hasn't seen it finish; once it
    /// has, a job reserves what its own recent runs took. 10 when left out.
    #[serde(default = "default_estimate")]
    #[schema(required = true)]
    pub estimate_minutes: EstimateMinutes,
    /// Whether to count standard runners' minutes in public repositories, which GitHub doesn't
    /// bill. Off when left out.
    #[serde(default)]
    #[schema(required = true)]
    pub count_free_minutes: bool,
    /// The meter each runner label's jobs count on, for labels GitHub's own don't cover. None
    /// when left out.
    #[serde(default)]
    #[schema(required = true)]
    pub runner_meters: RunnerMeters,
}

/// The estimate of a connection whose admins haven't set one.
fn default_estimate() -> EstimateMinutes {
    EstimateMinutes::DEFAULT
}

impl Default for GitHubSettings {
    fn default() -> Self {
        Self {
            estimate_minutes: default_estimate(),
            count_free_minutes: false,
            runner_meters: RunnerMeters::default(),
        }
    }
}

crate::object_only!(GitHubSettings);

/// A request to connect a GitHub installation of the App to the organization.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct ConnectGitHub {
    /// The installation's id, as GitHub's redirect after installing the App names it. Only a
    /// claim: Tidegate asks GitHub who owns it.
    pub installation: GitHubId,
    /// The app its jobs' spend is counted for. Null (or absent) is the organization's.
    #[serde(default)]
    pub app: Option<AppId>,
    /// The environment its jobs spend in. Absent is production.
    #[serde(default = "EnvironmentId::production")]
    pub environment: EnvironmentId,
}

crate::object_only!(ConnectGitHub);

/// How many of a connection's jobs each step came to, over the last week.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct GitHubJobCounts {
    /// Reserved, and settled once done.
    pub granted: SafeInt,
    /// Denied by a budget, and their runs cancelled.
    pub denied: SafeInt,
    /// Reserved by someone else first, such as the action.
    pub covered: SafeInt,
    /// Nothing to meter: a self-hosted or unpriced runner, free minutes, or a meter missing.
    pub skipped: SafeInt,
    /// Ended without doing what a step was for: given up after ten tries, or refused for good,
    /// such as a cancellation GitHub refused (`docs/operating.md`).
    pub failed: SafeInt,
}

/// A runner label whose jobs Tidegate couldn't price over the last week, and how many there were.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct UnpricedRunner {
    /// The label.
    pub label: String,
    /// How many jobs ran on it.
    pub jobs: SafeInt,
}

/// A GitHub installation connected to the organization.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct GitHubConnection {
    /// The installation's id.
    pub installation: GitHubId,
    /// The account it is on.
    pub account: GitHubAccount,
    /// The key its jobs spend through; revoking it disconnects the installation.
    pub key: KeyId,
    /// The key's app, or null for the organization.
    pub app: Option<AppId>,
    /// The key's environment.
    pub environment: EnvironmentId,
    /// How it meters.
    pub settings: GitHubSettings,
    /// When it was connected.
    pub connected_at: Timestamp,
    /// When the App was uninstalled from the account, if it has been.
    pub uninstalled_at: Option<Timestamp>,
    /// What came of its jobs over the last week.
    pub week: GitHubJobCounts,
    /// The runner labels it couldn't price over the last week.
    pub unpriced: Vec<UnpricedRunner>,
}

/// The organization's GitHub installations, and the App's, for the page to link to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct GitHubConnections {
    /// Each connected installation, by account login.
    pub connections: Vec<GitHubConnection>,
}

/// A connection, as its history records it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GitHubInstallation {
    /// The installation's id.
    pub installation: GitHubId,
    /// The account it is on.
    pub account: GitHubAccount,
}
