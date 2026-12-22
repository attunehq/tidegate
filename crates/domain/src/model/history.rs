//! A tenant's change history: every change to its apps, meters, prices, budgets, keys, and
//! members, and the entries a deployment records of its own, with who made each.
//!
//! Every name and email the history holds is in a field this module knows: an actor's person id
//! and label, a member's or role change's email, and an entry's subject. A deployment's entry
//! names no one in its summary or details.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

use crate::ids::{ActorLabel, BudgetId, BudgetName, Email, KeyId, Kind, Summary};
use crate::model::alert::AlertSet;
use crate::model::app::AppDefinition;
use crate::model::budget::{BudgetDefinition, BudgetStatus, BudgetUnit, recorded};
use crate::model::github::{GitHubInstallation, GitHubSettings};
use crate::model::key::KeyDescription;
use crate::model::member::{MemberDescription, PersonRole};
use crate::model::meter::MeterDefinition;
use crate::model::price::Price;
use crate::model::slack::ChannelAlerts;
use crate::num::{Quantity, Timestamp};
use crate::value::InvalidValue;

/// How many changes a page of the history holds.
pub const HISTORY_PAGE: usize = 100;

/// Who made a change: a person, by their id, a key, or the deployment itself. The person's field
/// is `user`, as the history has recorded people since Clerk named them, and it is a plain
/// string: the history keeps what it recorded.
///
/// A person may also carry what they acted through and a label to show for them, each recorded
/// with the change, as it was then. A person who acted as themselves, signed in to the pages,
/// carries neither, as every change recorded before them did, and decodes that way.
///
/// The deployment acts itself, with no person behind it, in what it runs on a tenant of its own
/// accord, such as a scheduled job or a command an operator runs on the server: the history
/// records it as that, by the label it gives, rather than as some person. It names no person, so
/// erasing one never needs to touch it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "_tag")]
pub enum Actor {
    /// A person, by their id.
    Person {
        /// The person's id.
        user: String,
        /// What they acted through, if not the pages: an agent, or a kind of access the
        /// deployment names.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        through: Option<Through>,
        /// What to show for them, as they were named when they acted, in place of looking them
        /// up among the organization's members: set for someone who isn't one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<ActorLabel>,
    },
    /// An API key, by its id.
    Key {
        /// The key's id.
        key: KeyId,
    },
    /// The deployment itself, with no person behind it: a scheduled job, or a command an
    /// operator runs on the server.
    Deployment {
        /// What to show for it, as it named itself when it acted, such as `Maintenance job`.
        label: ActorLabel,
    },
}

impl Actor {
    /// A person acting as themselves, through the pages.
    pub fn person(user: impl Into<String>) -> Self {
        Self::Person {
            user: user.into(),
            through: None,
            label: None,
        }
    }

    /// The deployment itself, labeled `label`.
    pub fn deployment(label: ActorLabel) -> Self {
        Self::Deployment { label }
    }

    /// The same actor, labeled `label`. A key has no label, and is returned as it is.
    #[must_use]
    pub fn labeled(self, label: ActorLabel) -> Self {
        match self {
            Self::Person { user, through, .. } => Self::Person {
                user,
                through,
                label: Some(label),
            },
            Self::Key { key } => Self::Key { key },
            Self::Deployment { .. } => Self::Deployment { label },
        }
    }

    /// The same actor, acting through `through`. A key and the deployment act through nothing,
    /// and are returned as they are.
    #[must_use]
    pub fn through(self, through: Through) -> Self {
        match self {
            Self::Person { user, label, .. } => Self::Person {
                user,
                through: Some(through),
                label,
            },
            actor @ (Self::Key { .. } | Self::Deployment { .. }) => actor,
        }
    }
}

/// What a person acted through, when not the pages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "_tag")]
pub enum Through {
    /// An agent they let in, by the name its OAuth client registered with. The history keeps
    /// the name it recorded, so it is a plain string.
    Agent {
        /// The agent's name.
        client: String,
    },
    /// A kind of access the deployment names, such as `staff`.
    Deployment {
        /// The kind.
        kind: Kind,
    },
}

/// A change to a tenant's apps, meters, prices, budgets, keys, or members, or an entry a
/// deployment recorded, as recorded.
// Recorded apps, meters, prices, and budgets decode with their request types, which refuse
// unknown fields, so a recorded row with an extra key fails the history read (the TypeScript
// reader dropped such keys). Every recorded payload was encoded from these types and no field of
// them has been removed, so no row holds one; removing a field later needs a decision about the
// recorded rows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "_tag")]
pub enum Change {
    /// An app was defined.
    AppDefined {
        /// The app.
        app: AppDefinition,
    },
    /// An app was removed.
    AppRemoved {
        /// The app.
        app: AppDefinition,
    },
    /// A meter was defined.
    MeterDefined {
        /// The meter.
        meter: MeterDefinition,
    },
    /// A meter was removed.
    MeterRemoved {
        /// The meter.
        meter: MeterDefinition,
    },
    /// A price was set.
    PriceSet {
        /// The price.
        price: Price,
    },
    /// A price was removed.
    PriceRemoved {
        /// The price.
        price: Price,
    },
    /// A budget was defined.
    BudgetDefined {
        /// The budget's definition, as defined. One recorded before budgets had names has none,
        /// and reads as named by its id; one recorded before budgets could be in micro-dollars
        /// has a single `meter`, and reads as that meter's, in its units.
        #[serde(deserialize_with = "recorded")]
        budget: BudgetDefinition,
    },
    /// A budget's limit changed.
    LimitChanged {
        /// The budget's id.
        budget: BudgetId,
        /// The limit before.
        before: Quantity,
        /// The limit after.
        after: Quantity,
        /// What the limits are in. Recorded before budgets could be in micro-dollars, units.
        #[serde(default = "units")]
        #[schema(required = true)]
        unit: BudgetUnit,
    },
    /// A budget was removed.
    BudgetRemoved {
        /// The budget's definition, as it stood, with its limit then. One recorded before
        /// budgets could be in micro-dollars has a single `meter`, and reads as that meter's, in
        /// its units.
        #[serde(deserialize_with = "recorded")]
        budget: BudgetDefinition,
    },
    /// A budget's status changed: it was frozen, archived, or made active again. Recorded only
    /// when the status differs from what it was.
    BudgetStatusChanged {
        /// The budget's id.
        budget: BudgetId,
        /// The status before.
        before: BudgetStatus,
        /// The status after.
        after: BudgetStatus,
    },
    /// A budget was renamed. Recorded only when the name differs from what it was.
    BudgetRenamed {
        /// The budget's id.
        budget: BudgetId,
        /// The name before.
        before: BudgetName,
        /// The name after.
        after: BudgetName,
    },
    /// A budget's alerts changed. Recorded only when the set differs from what it was.
    BudgetAlertsChanged {
        /// The budget's id.
        budget: BudgetId,
        /// The alerts before.
        before: AlertSet,
        /// The alerts after.
        after: AlertSet,
    },
    /// The organization's alert address was set: a new one, which waits for its confirmation.
    AlertAddressSet {
        /// The address. A plain string: the history keeps what it recorded.
        address: String,
    },
    /// The organization's alert address was removed.
    AlertAddressRemoved {
        /// The address it had.
        address: String,
    },
    /// A Slack channel was added to the organization's alerts, or added again, which replaces
    /// what it gets.
    SlackChannelAdded {
        /// The workspace's name, as Slack named it then. A plain string, as the history keeps
        /// what it recorded.
        workspace: String,
        /// The channel's name, as Slack named it then.
        channel: String,
        /// Which budgets' alerts it gets.
        alerts: ChannelAlerts,
        /// Whether it gets the organization's access changes. Recorded before channels could,
        /// false.
        #[serde(default, rename = "accessChanges")]
        #[schema(required = true)]
        access_changes: bool,
    },
    /// What a Slack channel gets changed: which budgets' alerts, whether access changes, or
    /// both. Recorded only when it differs.
    SlackChannelAlertsChanged {
        /// The workspace's name.
        workspace: String,
        /// The channel's name.
        channel: String,
        /// Which budgets' alerts it got before.
        before: ChannelAlerts,
        /// Which it gets after.
        after: ChannelAlerts,
        /// Whether it got access changes before. Recorded before channels could, false.
        #[serde(default, rename = "accessChangesBefore")]
        #[schema(required = true)]
        access_changes_before: bool,
        /// Whether it gets them after. Recorded before channels could, false.
        #[serde(default, rename = "accessChangesAfter")]
        #[schema(required = true)]
        access_changes_after: bool,
    },
    /// A Slack channel was removed from the organization's alerts.
    SlackChannelRemoved {
        /// The workspace's name.
        workspace: String,
        /// The channel's name.
        channel: String,
    },
    /// A GitHub installation was connected: its jobs spend through the key made with it, which
    /// the history records as created just before.
    GitHubConnected {
        /// The installation and its account.
        installation: GitHubInstallation,
        /// The key its jobs spend through.
        key: KeyId,
    },
    /// A GitHub connection's settings changed. Recorded only when they differ.
    GitHubSettingsChanged {
        /// The installation and its account.
        installation: GitHubInstallation,
        /// The settings before.
        before: GitHubSettings,
        /// The settings after.
        after: GitHubSettings,
    },
    /// A GitHub installation was disconnected, and its key, which the history records as revoked
    /// just before, with it.
    GitHubDisconnected {
        /// The installation and its account.
        installation: GitHubInstallation,
    },
    /// A key was created.
    KeyCreated {
        /// The key.
        key: KeyDescription,
    },
    /// A key was revoked.
    KeyRevoked {
        /// The key.
        key: KeyDescription,
    },
    /// A person was added.
    MemberAdded {
        /// The membership.
        member: MemberDescription,
    },
    /// A member's role changed.
    MemberRoleChanged {
        /// The person's id.
        person: String,
        /// Their email address.
        email: String,
        /// Their role before.
        before: PersonRole,
        /// Their role after.
        after: PersonRole,
    },
    /// A member was removed.
    MemberRemoved {
        /// The membership.
        member: MemberDescription,
    },
    /// An entry the deployment recorded of its own, in the history's sequence, made only from a
    /// checked `DeploymentEntry`.
    Deployment {
        /// What kind of entry it is, as the deployment names it.
        kind: Kind,
        /// What the history shows beside the actor. It names no one: where it holds
        /// `{subject}`, the subject is shown in its place.
        summary: Summary,
        /// The email of the person the entry is about, if any. A plain string: the history keeps
        /// what it recorded, whatever the rules were then.
        #[schema(required = true)]
        subject: Option<String>,
        /// Whatever else the deployment keeps with the entry, for itself: an object, which names
        /// no one.
        #[schema(value_type = Object)]
        details: Value,
    },
}

impl Change {
    /// Whether the change is one of Tidegate's own to who has access to the organization, which
    /// the Slack channels that get access changes are told of: a person added (or joining), a
    /// member's role changed, a member removed (or leaving), or a key created or revoked. A
    /// deployment's entry is one only when the deployment marked it so
    /// ([`DeploymentEntry::access_change`]), which the change itself doesn't record.
    pub fn changes_access(&self) -> bool {
        match self {
            Self::MemberAdded { .. }
            | Self::MemberRoleChanged { .. }
            | Self::MemberRemoved { .. }
            | Self::KeyCreated { .. }
            | Self::KeyRevoked { .. } => true,
            Self::AppDefined { .. }
            | Self::AppRemoved { .. }
            | Self::MeterDefined { .. }
            | Self::MeterRemoved { .. }
            | Self::PriceSet { .. }
            | Self::PriceRemoved { .. }
            | Self::BudgetDefined { .. }
            | Self::LimitChanged { .. }
            | Self::BudgetRemoved { .. }
            | Self::BudgetStatusChanged { .. }
            | Self::BudgetRenamed { .. }
            | Self::BudgetAlertsChanged { .. }
            | Self::AlertAddressSet { .. }
            | Self::AlertAddressRemoved { .. }
            | Self::SlackChannelAdded { .. }
            | Self::SlackChannelAlertsChanged { .. }
            | Self::SlackChannelRemoved { .. }
            | Self::GitHubConnected { .. }
            | Self::GitHubSettingsChanged { .. }
            | Self::GitHubDisconnected { .. }
            | Self::Deployment { .. } => false,
        }
    }
}

/// Where a deployment entry's summary shows its subject.
pub const SUBJECT: &str = "{subject}";

/// An entry a deployment appends to a tenant's history, checked: its summary places the
/// subject, with [`SUBJECT`], exactly when it has one, and only once.
///
/// An entry may also be a change to who has access to the organization, such as an invitation
/// sent, declined, or withdrawn ([`DeploymentEntry::access_change`]): then, as it is recorded, it
/// is posted to the organization's Slack channels that get access changes, as Tidegate's own
/// access changes are ([`Change::changes_access`]), the post saying who made it and its summary,
/// with its subject in place. Whether it was posted is not recorded in the history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeploymentEntry {
    kind: Kind,
    summary: Summary,
    subject: Option<Email>,
    details: Value,
    access_change: bool,
}

impl DeploymentEntry {
    /// The entry, if `summary` holds [`SUBJECT`] once when there is a subject and not at all
    /// when there is none, and `details` is an object. The details must name no one: every name
    /// and email in the history is in a field the history knows, so erasing a person can find
    /// it.
    pub fn new(
        kind: Kind,
        summary: Summary,
        subject: Option<Email>,
        details: Value,
    ) -> Result<Self, InvalidValue> {
        if !details.is_object() {
            return Err(InvalidValue::new(
                "an entry's details must be a JSON object",
            ));
        }
        let places = summary.as_str().matches(SUBJECT).count();
        match (&subject, places) {
            (Some(_), 1) | (None, 0) => Ok(Self {
                kind,
                summary,
                subject,
                details,
                access_change: false,
            }),
            (Some(_), _) => Err(InvalidValue::new(format!(
                "an entry with a subject must place it in its summary with {SUBJECT}, once"
            ))),
            (None, _) => Err(InvalidValue::new(format!(
                "an entry without a subject can't place one with {SUBJECT}"
            ))),
        }
    }

    /// The same entry, marked a change to who has access to the organization, so the Slack
    /// channels that get access changes are told of it as it is recorded.
    #[must_use]
    pub fn access_change(self) -> Self {
        Self {
            access_change: true,
            ..self
        }
    }

    /// Whether the entry is marked a change to who has access to the organization.
    pub fn is_access_change(&self) -> bool {
        self.access_change
    }

    /// The entry, as the history records it.
    pub fn into_change(self) -> Change {
        Change::Deployment {
            kind: self.kind,
            summary: self.summary,
            subject: self.subject.map(Email::into_string),
            details: self.details,
        }
    }
}

/// The unit of a limit change recorded before budgets could be in micro-dollars.
fn units() -> BudgetUnit {
    BudgetUnit::Units
}

/// One change, with when and by whom.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct HistoryEntry {
    /// Increases with each change, so it orders the history and pages through it.
    pub sequence: i64,
    /// When the change was made.
    pub at: Timestamp,
    /// Who made it.
    pub actor: Actor,
    /// What it was.
    pub change: Change,
}

/// Changes, newest first. `next` pages to the older ones, or is null at the first change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct HistoryPage {
    /// At most [`HISTORY_PAGE`] changes, newest first.
    pub entries: Vec<HistoryEntry>,
    /// The `before` that asks for the next, older page, or null on the last page.
    pub next: Option<i64>,
}
