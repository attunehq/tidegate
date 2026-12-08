//! API keys: how a service authenticates its calls to a tenant.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::credentials::Token;
use crate::ids::{AppId, EnvironmentId, KeyId, KeyName};
use crate::num::Timestamp;

/// What a key may do: a spender key reserves, settles, and reads; a manager key also defines
/// apps, meters, prices, and budgets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum KeyRole {
    /// Reserves, settles, and reads.
    Spender,
    /// Also defines apps, meters, prices, and budgets.
    Manager,
}

impl KeyRole {
    /// The role as the tables and the wire spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spender => "spender",
            Self::Manager => "manager",
        }
    }
}

/// A request to create a key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct KeyRequest {
    /// Who holds the key, such as the service that sends it.
    pub name: KeyName,
    /// What it may do.
    pub role: KeyRole,
    /// The app the key spends for, fixed once it is created. Null (or absent) is a key for the
    /// organization.
    #[serde(default)]
    pub app: Option<AppId>,
    /// The environment the key spends in, fixed once it is created. Absent is production; null
    /// is refused.
    #[serde(default = "EnvironmentId::production")]
    pub environment: EnvironmentId,
}

/// What a key is, as its history records it: never its secret, nor the secret's hash. History
/// written before apps and environments reads as the organization's, in production.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct KeyDescription {
    /// The key's id.
    pub id: KeyId,
    /// Who holds it.
    pub name: KeyName,
    /// What it may do.
    pub role: KeyRole,
    /// The app it spends for, or null for the organization.
    #[serde(default)]
    pub app: Option<AppId>,
    /// The environment it spends in.
    #[serde(default = "EnvironmentId::production")]
    pub environment: EnvironmentId,
}

/// A key, as the keys list shows it: never its secret, nor the secret's hash.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApiKey {
    /// The key's id.
    pub id: KeyId,
    /// Who holds it.
    pub name: KeyName,
    /// What it may do.
    pub role: KeyRole,
    /// The app it spends for, or null for the organization.
    pub app: Option<AppId>,
    /// The environment it spends in.
    pub environment: EnvironmentId,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it last authenticated a call, or null if it never has.
    pub last_used_at: Option<Timestamp>,
}

/// A new key, with its secret. The secret is shown only here; Tidegate keeps only its hash.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct CreatedKey {
    /// The key.
    pub key: ApiKey,
    /// Its secret: `tg_` and 43 base64url characters.
    #[schema(value_type = String)]
    pub secret: Token,
}

crate::object_only!(KeyRequest);
