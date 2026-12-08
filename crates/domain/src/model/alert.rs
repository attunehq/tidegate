//! Budget alerts: what a budget's alerts are, who they are mailed to, and the organization's
//! address for them.

use serde::de;
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::openapi::RefOr;
use utoipa::openapi::schema::{ArrayBuilder, Schema};
use utoipa::{PartialSchema, ToSchema};

use crate::ids::{Email, OrganizationName};
use crate::maps::bounded_seq;
use crate::num::AlertPercent;
use crate::value::InvalidValue;

/// What an alert watches: spend reached, or spend on pace to reach, a percent of the limit.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum AlertKind {
    /// Fires once the window's spend reaches the percent of the limit.
    Spent,
    /// Fires once, at the window's pace so far, spend will reach the percent of the limit before
    /// the window ends.
    Pace,
}

impl AlertKind {
    /// The kind as the tables and the wire spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spent => "spent",
            Self::Pace => "pace",
        }
    }

    /// The kind the tables spell `value`, or `None` for any other text.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "spent" => Some(Self::Spent),
            "pace" => Some(Self::Pace),
            _ => None,
        }
    }
}

/// One of a budget's alerts: `{"kind": "spent", "percent": 100}`. Alerts order by kind, then
/// percent.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct Alert {
    /// What it watches.
    pub kind: AlertKind,
    /// The percent of the limit it fires at: 1 to 1000.
    pub percent: AlertPercent,
}

crate::object_only!(Alert);

/// The most alerts one budget has.
pub const MAX_ALERTS: usize = 10;

/// A budget's alerts: 0 to 10 of them, each once. They are a set, kept by kind, then percent,
/// whatever order a request listed them in.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct AlertSet(Vec<Alert>);

impl AlertSet {
    /// The set of these alerts, if there are at most [`MAX_ALERTS`] and none repeats.
    pub fn new(mut alerts: Vec<Alert>) -> Result<Self, InvalidValue> {
        if alerts.len() > MAX_ALERTS {
            return Err(InvalidValue::new(format!(
                "a budget has at most {MAX_ALERTS} alerts, not {}",
                alerts.len()
            )));
        }
        alerts.sort();
        if let Some(pair) = alerts.windows(2).find(|pair| pair[0] == pair[1]) {
            return Err(InvalidValue::new(format!(
                "the {} alert at {}% appears more than once",
                pair[0].kind.as_str(),
                pair[0].percent
            )));
        }
        Ok(Self(alerts))
    }

    /// The alerts a budget is defined with, where its windows allow alerts: spend reaching its
    /// limit, and spend on pace to reach it.
    pub fn defaults() -> Self {
        Self(vec![
            Alert {
                kind: AlertKind::Spent,
                percent: AlertPercent::HUNDRED,
            },
            Alert {
                kind: AlertKind::Pace,
                percent: AlertPercent::HUNDRED,
            },
        ])
    }

    /// The alerts, by kind, then percent.
    pub fn as_slice(&self) -> &[Alert] {
        &self.0
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<'de> Deserialize<'de> for AlertSet {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let alerts = bounded_seq::<D, Alert>(deserializer, MAX_ALERTS)?;
        Self::new(alerts).map_err(de::Error::custom)
    }
}

impl PartialSchema for AlertSet {
    fn schema() -> RefOr<Schema> {
        ArrayBuilder::new()
            .items(RefOr::Ref(utoipa::openapi::Ref::from_schema_name(
                Alert::name(),
            )))
            .max_items(Some(MAX_ALERTS))
            .unique_items(true)
            .into()
    }
}

impl ToSchema for AlertSet {
    fn schemas(schemas: &mut Vec<(String, RefOr<Schema>)>) {
        schemas.push((
            Alert::name().into_owned(),
            <Alert as PartialSchema>::schema(),
        ));
        <Alert as ToSchema>::schemas(schemas);
    }
}

/// A request to replace a budget's alerts (`PUT …/budgets/{id}/alerts`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct SetAlerts {
    /// Every alert the budget has from now on: 0 to 10, each once. A budget whose windows are
    /// shorter than a day has none.
    pub alerts: AlertSet,
}

crate::object_only!(SetAlerts);

/// Whether budget alerts are mailed to the person calling, in this organization
/// (`GET …/alert-preference`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct AlertPreference {
    /// Their own setting: true to be mailed, false not to be, or null for the default, which
    /// mails admins unless the organization has a confirmed alert address, and not members.
    #[schema(required = true)]
    pub setting: Option<bool>,
    /// Whether budget alerts are mailed to them now: by their setting or the default, if they
    /// have signed in at least once, and only while this Tidegate sends mail.
    pub emailed: bool,
}

/// A request to set one's own alert setting (`PUT …/alert-preference`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct SetAlertPreference {
    /// True to be mailed, false not to be, or null for the default. Required, though it may be
    /// null.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true)]
    pub setting: Option<bool>,
}

crate::object_only!(SetAlertPreference);

/// The organization's alert address (`GET …/alert-address`): one address, such as a team's
/// list, that every budget alert is mailed to once whoever reads it has confirmed it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct AlertAddress {
    /// The address, or null if the organization has none.
    pub address: Option<Email>,
    /// Whether someone at the address has confirmed it, from the link mailed to it. Alerts are
    /// mailed to it only once it is confirmed. False when there is no address.
    pub confirmed: bool,
}

/// A request to set the organization's alert address (`PUT …/alert-address`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct SetAlertAddress {
    /// The address, in lower case. A new address waits for its confirmation; the same address
    /// again, while unconfirmed, mails its link again.
    pub address: Email,
}

crate::object_only!(SetAlertAddress);

/// A confirmation of an organization's alert address, from the link mailed to it
/// (`POST /alert-address-confirmations`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct AlertAddressConfirmation {
    /// The token from the link.
    pub token: String,
}

crate::object_only!(AlertAddressConfirmation);

/// An alert address, confirmed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct ConfirmedAlertAddress {
    /// The organization whose alerts it receives, by name.
    pub organization: OrganizationName,
    /// The address.
    pub address: Email,
}

/// What this Tidegate offers that a deployment may leave off (`GET /features`), for the pages to
/// show only what works.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Features {
    /// Whether it sends mail: budget alerts, and the confirmation of an alert address. Off when
    /// the deployment configures no SMTP server.
    pub mail: bool,
    /// Whether it posts budget alerts to Slack channels. Off when the deployment configures no
    /// Slack app.
    pub slack: bool,
    /// The slug of its GitHub App, which meters and enforces GitHub Actions minutes, for the
    /// page to link to installing it (`https://github.com/apps/{slug}`); null when the deployment
    /// configures none.
    pub github_app: Option<String>,
}
