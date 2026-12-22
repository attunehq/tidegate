//! A signed-in person's own account.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::ids::{GrantId, OrganizationName, PersonId, TenantId};
use crate::model::member::PersonRole;
use crate::num::Timestamp;

/// The person a session is for, and the organizations they are in, with their role in each.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct Account {
    /// Who they are.
    pub person: AccountPerson,
    /// Their organizations, by name.
    pub organizations: Vec<AccountOrganization>,
}

/// The person an account is for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct AccountPerson {
    /// Their id.
    pub id: PersonId,
    /// Their email address, as it is on file.
    pub email: String,
    /// Their name, from the provider they last signed in with, or null until they first sign in.
    pub name: Option<String>,
    /// The providers they sign in with, in this order: Google once they have signed in with it,
    /// GitHub once they have linked it.
    pub providers: Vec<SignInProvider>,
}

/// A provider a person signs in with. Google signs in anyone an organization added by email;
/// GitHub signs in only someone who linked their GitHub account from a signed-in session.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum SignInProvider {
    /// Google.
    Google,
    /// GitHub.
    #[serde(rename = "github")]
    GitHub,
}

impl SignInProvider {
    /// Its name, as the API and the `person_identities` table spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::GitHub => "github",
        }
    }

    /// The provider a stored name spells, if it is one.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "google" => Some(Self::Google),
            "github" => Some(Self::GitHub),
            _ => None,
        }
    }

    /// Its name as people read it.
    pub fn title(self) -> &'static str {
        match self {
            Self::Google => "Google",
            Self::GitHub => "GitHub",
        }
    }
}

/// The providers this Tidegate signs people in with: Google always, and GitHub when it is
/// configured. The sign-in page offers each.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct SignInProviders {
    /// Each provider, Google first.
    pub providers: Vec<SignInProvider>,
}

/// Where to send the person to link a provider's account to theirs: the provider's own sign-in
/// page, which sends them back to Tidegate to finish.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct LinkStart {
    /// The provider's authorization URL.
    pub url: String,
}

/// One of a person's organizations, with their role there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct AccountOrganization {
    /// The organization's id: its tenant's.
    pub id: TenantId,
    /// Its name.
    pub name: OrganizationName,
    /// The person's role in it.
    pub role: PersonRole,
}

/// An agent the person connected to Tidegate: their grant to it, in the one organization they
/// let it into. It lasts 30 days from its last refresh, which the agent does as it works.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConnectedAgent {
    /// The grant's id, which disconnecting names.
    pub id: GrantId,
    /// The name the agent registered with, such as `Claude Code`.
    pub name: String,
    /// The organization it acts in.
    pub organization: AgentOrganization,
    /// When the person let it in.
    pub created_at: Timestamp,
    /// When it stops working unless it refreshes its tokens before then.
    pub expires_at: Timestamp,
}

/// The organization a connected agent acts in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct AgentOrganization {
    /// The organization's id: its tenant's.
    pub id: TenantId,
    /// Its name.
    pub name: OrganizationName,
}
