//! An organization's members: the people who manage or read it.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::github::GitHubAccount;
use crate::ids::{Email, GitHubLogin, PersonId};

/// A person's role in an organization: an admin manages it, and a member only reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum PersonRole {
    /// Manages the organization: its definitions, keys, and members.
    Admin,
    /// Only reads.
    Member,
}

impl PersonRole {
    /// The role as the tables and the wire spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Member => "member",
        }
    }
}

/// A person in an organization, with their role there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct Member {
    /// Who they are.
    pub person: PersonId,
    /// Their email address, as it is on file.
    // A string, not an `Email`: one older than the rule can't keep everyone else from being listed.
    pub email: String,
    /// Their name, as their latest sign-in gave it (or GitHub, when added by their GitHub login),
    /// or null until then.
    pub name: Option<String>,
    /// Their role.
    pub role: PersonRole,
}

/// A person an admin added (`POST …/members`), and whether Tidegate mailed them that it did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct AddedMember {
    /// The member.
    #[serde(flatten)]
    pub member: Member,
    /// Whether Tidegate mailed them that they were added. False when the request said not to,
    /// when it sends no mail, when they were a member already, and when their mailbox, or the
    /// admin who added them, has had the day's invitation mail; then the admin tells them.
    pub mailed: bool,
}

/// A request to add a person to an organization, whether or not they have signed in yet: by
/// their email, or by their GitHub account's login, exactly one of the two.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberRequest {
    /// Who they are.
    pub addressee: Addressee,
    /// Their role.
    pub role: PersonRole,
    /// Whether Tidegate mails them that they were added, where it sends mail and has their
    /// address: true unless the admin says they'll tell them themselves.
    pub mail: bool,
}

/// Whom a request to add a person names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Addressee {
    /// The person with this email, who signs in with the Google account of it.
    Email(Email),
    /// The person with the GitHub account of this login, who signs in with it. GitHub says which
    /// account that is when they're added, and Tidegate keeps it by its id from then on.
    GitHub(GitHubLogin),
}

// The wire's spelling of [`MemberRequest`], whose doc comment is the API document's description.
/// A request to add a person to an organization, whether or not they have signed in yet: by
/// `email` or by `github` login, exactly one of the two.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
#[schema(as = MemberRequest)]
struct MemberRequestWire {
    /// Their email address, in lower case: they sign in with its Google account. Exactly one of
    /// `email` and `github`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    email: Option<Email>,
    /// Their GitHub account's login, in lower case: they sign in with that account. Exactly one
    /// of `email` and `github`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    github: Option<GitHubLogin>,
    /// Their role.
    role: PersonRole,
    /// Whether Tidegate mails them that they were added, and where to sign in, where it sends
    /// mail and has their address (never for a GitHub account, which has none it can use): true
    /// unless the admin says they'll tell them themselves.
    #[serde(default = "mail_by_default")]
    #[schema(default = true)]
    mail: bool,
}

/// An added person is mailed unless the request says not to.
fn mail_by_default() -> bool {
    true
}

crate::object_only!(MemberRequestWire);

impl<'de> Deserialize<'de> for MemberRequest {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = <MemberRequestWire as Deserialize>::deserialize(deserializer)?;
        let addressee = match (wire.email, wire.github) {
            (Some(email), None) => Addressee::Email(email),
            (None, Some(login)) => Addressee::GitHub(login),
            (Some(_), Some(_)) | (None, None) => {
                return Err(serde::de::Error::custom(
                    "name the person by exactly one of email and github",
                ));
            }
        };
        Ok(Self {
            addressee,
            role: wire.role,
            mail: wire.mail,
        })
    }
}

impl Serialize for MemberRequest {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (email, github) = match &self.addressee {
            Addressee::Email(email) => (Some(email.clone()), None),
            Addressee::GitHub(login) => (None, Some(login.clone())),
        };
        let wire = MemberRequestWire {
            email,
            github,
            role: self.role,
            mail: self.mail,
        };
        <MemberRequestWire as Serialize>::serialize(&wire, serializer)
    }
}

impl utoipa::PartialSchema for MemberRequest {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        <MemberRequestWire as utoipa::PartialSchema>::schema()
    }
}

impl ToSchema for MemberRequest {
    fn schemas(
        schemas: &mut Vec<(
            String,
            utoipa::openapi::RefOr<utoipa::openapi::schema::Schema>,
        )>,
    ) {
        <MemberRequestWire as ToSchema>::schemas(schemas);
    }
}

/// A person an admin adds, as the server found them, with their role: what the store adds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewMember {
    /// Who they are.
    pub newcomer: Newcomer,
    /// Their role.
    pub role: PersonRole,
    /// Whether Tidegate mails them that they were added, where it sends mail and has their
    /// address.
    pub mail: bool,
}

/// The person an admin adds: by the email the request named, or by the GitHub account GitHub
/// found for the login it named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Newcomer {
    /// The person with this email.
    Email(Email),
    /// The person who signs in with this GitHub account.
    GitHub(GitHubAccount),
}

impl NewMember {
    /// The person with `email`, as `role`, mailed if `mail`.
    pub fn by_email(email: Email, role: PersonRole, mail: bool) -> Self {
        Self {
            newcomer: Newcomer::Email(email),
            role,
            mail,
        }
    }
}

/// A request to change a member's role (`PUT …/members/{person}/role`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct SetRole {
    /// The new role.
    pub role: PersonRole,
}

/// What a membership is, as its history records it. Plain strings: the history keeps what it
/// recorded, whatever the rules were then.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MemberDescription {
    /// The person's id.
    pub person: String,
    /// Their email address.
    pub email: String,
    /// Their role.
    pub role: PersonRole,
}

crate::object_only!(SetRole);
