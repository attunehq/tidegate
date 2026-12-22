//! Who may do what in a tenant.
//!
//! Each call names its caller, and how they signed in; the tenant finds what its own records say
//! of them ([`Found`]), [`identify`] turns that into an [`Identity`] or a refusal, and
//! [`authorize`] checks the role against the capability the call needs. Only `authorize` makes a
//! [`Grant`], and every ledger method demands a grant of exactly the capability it needs, so a
//! call can't reach the ledger without passing the check, and a grant to read can't define or
//! spend. What an identity may do is also reported, as a set of capabilities
//! ([`Identity::capabilities`]), so a client shows each control by what its caller may do rather
//! than by the name of their role.
//!
//! A role is a member's, a key's, or a [`CapabilitySet`] a deployment names: for a person who
//! isn't a member but whom the deployment's policy lets stand in ([`StandIn`]), or for an
//! operation the deployment vouches for itself ([`vouch`]). A set never holds spend, which only
//! keys do, members, whose changes are judged by the caller's own membership, or leave, which
//! needs a membership to leave.

use std::marker::PhantomData;

use serde::Serialize;
use utoipa::ToSchema;

use crate::errors::{NotAdmitted, Unavailable};
use crate::ids::{ActorLabel, AppId, EnvironmentId, KeyHash, KeyId, Kind, PersonId};
use crate::model::SignInProvider;
use crate::model::{Actor, KeyRole, PersonRole, Through};
use crate::num::Timestamp;

mod sealed {
    /// Only this module's capabilities are capabilities.
    pub trait Sealed {}
}

/// What a call needs its caller's role to allow. Implemented only by this module's marker types,
/// so the set can't grow outside it.
pub trait Capability: sealed::Sealed + 'static {
    /// Which capability this is.
    const KIND: CapabilityKind;
}

/// The capabilities, as values, for the role table and for reporting what a caller may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
#[schema(as = Capability)]
pub enum CapabilityKind {
    /// Read apps, environments, meters, prices, budgets, and spend.
    Read,
    /// Reserve and settle.
    Spend,
    /// Define and remove apps and meters, define budgets and change their limits and statuses,
    /// and set and remove prices.
    Define,
    /// Read the keys (never their secrets), the members, and the change history.
    Audit,
    /// Create and revoke keys.
    Keys,
    /// Add and remove members, and change their roles.
    Members,
    /// Leave the organization: remove oneself from its members. Also what a member needs to
    /// read and set their own settings there, such as whether budget alerts are mailed to them,
    /// which only a member acting as themselves has.
    Leave,
}

impl CapabilityKind {
    /// Every capability, in the order a report lists them.
    pub const ALL: [Self; 7] = [
        Self::Read,
        Self::Spend,
        Self::Define,
        Self::Audit,
        Self::Keys,
        Self::Members,
        Self::Leave,
    ];
}

macro_rules! capability {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name {}

        impl sealed::Sealed for $name {}

        impl Capability for $name {
            const KIND: CapabilityKind = CapabilityKind::$name;
        }
    };
}

capability! {
    /// Read apps, environments, meters, prices, budgets, and spend.
    Read
}
capability! {
    /// Reserve and settle.
    Spend
}
capability! {
    /// Define and remove apps and meters, define budgets and change their limits and statuses,
    /// and set and remove prices.
    Define
}
capability! {
    /// Read the keys (never their secrets), the members, and the change history.
    Audit
}
capability! {
    /// Create and revoke keys.
    Keys
}
capability! {
    /// Add and remove members, and change their roles.
    Members
}
capability! {
    /// Leave the organization: remove oneself from its members. Also what a member needs to
    /// read and set their own settings there, such as whether budget alerts are mailed to them,
    /// which only a member acting as themselves has.
    Leave
}

/// A capability a deployment may name in a [`CapabilitySet`]: every capability but spend, which
/// only keys do; members, since adding, removing, and changing the role of a member are judged
/// by the caller's own membership, in the statement that makes them; and leave, which needs a
/// membership to leave.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Delegable {
    /// Read apps, environments, meters, prices, budgets, and spend.
    Read,
    /// Define and remove apps and meters, define budgets and change their limits and statuses,
    /// and set and remove prices.
    Define,
    /// Read the keys (never their secrets), the members, and the change history.
    Audit,
    /// Create and revoke keys.
    Keys,
}

impl Delegable {
    /// The capability it is.
    pub fn kind(self) -> CapabilityKind {
        match self {
            Self::Read => CapabilityKind::Read,
            Self::Define => CapabilityKind::Define,
            Self::Audit => CapabilityKind::Audit,
            Self::Keys => CapabilityKind::Keys,
        }
    }

    /// Its bit in a set.
    fn bit(self) -> u8 {
        match self {
            Self::Read => 1,
            Self::Define => 2,
            Self::Audit => 4,
            Self::Keys => 8,
        }
    }
}

/// A set of capabilities a deployment names, as the role of a person standing in or of an
/// operation it vouches for: a set rather than a role, since what a deployment lets someone do
/// (reading and defining, say) need not be any role's. Made only of [`Delegable`] capabilities,
/// so it can't hold spend, members, or leave.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CapabilitySet(u8);

impl CapabilitySet {
    /// The set of `capabilities`.
    pub fn of(capabilities: impl IntoIterator<Item = Delegable>) -> Self {
        Self(
            capabilities
                .into_iter()
                .fold(0, |bits, capability| bits | capability.bit()),
        )
    }

    /// Whether the set holds `capability`.
    pub fn contains(self, capability: CapabilityKind) -> bool {
        let delegable = match capability {
            CapabilityKind::Read => Delegable::Read,
            CapabilityKind::Define => Delegable::Define,
            CapabilityKind::Audit => Delegable::Audit,
            CapabilityKind::Keys => Delegable::Keys,
            CapabilityKind::Spend | CapabilityKind::Members | CapabilityKind::Leave => {
                return false;
            }
        };
        self.0 & delegable.bit() != 0
    }
}

/// A caller's role in a tenant: a person's there, their key's, or a set of capabilities the
/// deployment named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// A person's role in the organization.
    Person(PersonRole),
    /// A key's role.
    Key(KeyRole),
    /// A set the deployment named: a person standing in, or an operation it vouches for.
    Set(CapabilitySet),
}

impl Role {
    /// Whether the role allows the capability. People manage the tenant and never spend; a
    /// member only looks; any person may leave. Keys spend; a manager key also defines, and no
    /// key sees or manages keys or members, or has a membership to leave. It is not a hierarchy:
    /// a member may audit, which a manager key may not, and a manager key may define, which a
    /// member may not. A set allows what it holds.
    pub fn allows(self, capability: CapabilityKind) -> bool {
        use CapabilityKind::{Audit, Define, Keys, Leave, Members, Read, Spend};
        match self {
            Self::Set(set) => set.contains(capability),
            Self::Person(PersonRole::Admin) => match capability {
                Read | Define | Audit | Keys | Members | Leave => true,
                Spend => false,
            },
            Self::Person(PersonRole::Member) => match capability {
                Read | Audit | Leave => true,
                Spend | Define | Keys | Members => false,
            },
            Self::Key(KeyRole::Manager) => match capability {
                Read | Spend | Define => true,
                Audit | Keys | Members | Leave => false,
            },
            Self::Key(KeyRole::Spender) => match capability {
                Read | Spend => true,
                Define | Audit | Keys | Members | Leave => false,
            },
        }
    }
}

/// How a person signed in for a call, as the server found it from their bearer token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignedIn {
    /// A session, which signing in to the pages made.
    Session {
        /// When the session was made: when the person signed in.
        created_at: Timestamp,
        /// The provider that signed them in, if the session recorded one this build knows.
        provider: Option<SignInProvider>,
        /// The email the provider reported then, if the session recorded it. For Google it is
        /// the person's only where [`is_authoritative`](crate::google::is_authoritative) says
        /// so.
        email: Option<String>,
        /// The domain whose owner manages the account, as the provider named it then (Google's
        /// `hd`), if it named one and the session recorded it.
        hosted_domain: Option<String>,
    },
    /// An agent's access token, which the person let the agent have.
    Agent {
        /// The agent's OAuth client id.
        client: String,
        /// The name the agent registered with, which the history records for its changes.
        name: String,
    },
}

/// How recent a sign-in must be for what only the person themselves should do, such as linking
/// another account to sign in with: ten minutes, in milliseconds. A session is good for 30 days,
/// so whoever holds one someone else made, stolen from a browser or a log, can use it for that
/// long; a recent sign-in proves the person is at the provider now.
pub const RECENT_SIGN_IN_MS: i64 = 10 * 60 * 1000;

impl SignedIn {
    /// Whether this is a session made within [`RECENT_SIGN_IN_MS`] before `now` (or after it, as a
    /// clock a replica reads may run a little behind another's). An agent's token never is: the
    /// person signed in to let the agent in, not to act now.
    pub fn is_recent(&self, now: Timestamp) -> bool {
        match self {
            Self::Session { created_at, .. } => {
                now.get().saturating_sub(created_at.get()) <= RECENT_SIGN_IN_MS
            }
            Self::Agent { .. } => false,
        }
    }
}

/// Who a call to a tenant comes from, as the server found them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Caller {
    /// A person the server verified a session or an agent's token for. The tenant checks they
    /// are one of its members, and finds their role there, or asks the deployment whether they
    /// stand in.
    Person {
        /// The person.
        person: PersonId,
        /// How they signed in.
        signed_in: SignedIn,
    },
    /// A request bearing an API key, by its secret's hash. The tenant checks it is one of its
    /// keys.
    Key(KeyHash),
}

impl Caller {
    /// The person calling, if a person is.
    pub fn person(&self) -> Option<&PersonId> {
        match self {
            Self::Person { person, .. } => Some(person),
            Self::Key(_) => None,
        }
    }
}

/// A call the tenant refuses before running it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The key is not one of this tenant's (or the tenant doesn't exist): 401.
    Unauthenticated,
    /// The person is not one of its members, or the caller's role does not allow the call: 403.
    Forbidden,
    /// The deployment's admission policy refused the call: 403 or 503, with its reason.
    NotAdmitted(Refusal),
}

/// Why a deployment's admission policy refused a call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The call isn't allowed now, such as a change while the deployment holds the
    /// organization read-only: 403.
    NotAdmitted(NotAdmitted),
    /// The deployment can't take the call now, such as one over a limit of calls in flight; the
    /// caller may retry, after the time it names if it names one: 503.
    Unavailable(Unavailable),
}

/// A person who isn't a member, whom the deployment's policy lets act in the tenant anyway:
/// with what set of capabilities, and as what the history records them as (the person, through
/// the kind of access the deployment names, labeled as it says).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StandIn {
    /// What they may do.
    pub capabilities: CapabilitySet,
    /// The kind of access they act through, such as `staff`.
    pub kind: Kind,
    /// What the history shows for them, such as `Sam Lee (Example staff)`.
    pub label: ActorLabel,
}

/// A key a tenant found by its hash, as the ledger's `use_key` returns it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsedKey {
    /// The key's id.
    pub id: KeyId,
    /// What it may do.
    pub role: KeyRole,
    /// The app it spends for, or none for the organization.
    pub app: Option<AppId>,
    /// The environment it spends in.
    pub environment: EnvironmentId,
}

/// What the tenant's own records say of a caller, found as its call starts: a person's role,
/// which the ledger's `membership` finds, or a key, which its `use_key` finds (recording the use,
/// to the minute, even when the key's role then refuses the call). `None` when the tenant has no such
/// member or key. A person who isn't a member may stand in, as the deployment's policy says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// The person's role in the tenant, if they are a member.
    Person(Option<PersonRole>),
    /// The key, if it is one of the tenant's.
    Key(Option<UsedKey>),
    /// A person who isn't a member, standing in.
    StandIn(StandIn),
}

/// Who a caller is in a tenant: what the history records them as, their role, and their key's
/// app and environment. [`identify`] makes one from the tenant's own records, and [`vouch`] one
/// the deployment vouches for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    actor: Actor,
    role: Role,
    app: Option<AppId>,
    environment: EnvironmentId,
}

impl Identity {
    /// What the history records the caller as.
    pub fn actor(&self) -> &Actor {
        &self.actor
    }

    /// The caller's role.
    pub fn role(&self) -> Role {
        self.role
    }

    /// Every capability the caller's role allows, in [`CapabilityKind::ALL`]'s order: what the
    /// caller may do in the tenant, for a client to show its controls by.
    pub fn capabilities(&self) -> Vec<CapabilityKind> {
        CapabilityKind::ALL
            .into_iter()
            .filter(|capability| self.role.allows(*capability))
            .collect()
    }

    /// The app the caller spends for: its key's. None for a key without one, and for a person.
    pub fn app(&self) -> Option<&AppId> {
        self.app.as_ref()
    }

    /// The environment the caller spends in: its key's. Production for a person.
    pub fn environment(&self) -> &EnvironmentId {
        &self.environment
    }

    /// A grant for capability `C`, if the caller's role allows it, else 403: what [`authorize`]
    /// does for an identity already found.
    pub fn grant<C: Capability>(&self) -> Result<Grant<C>, Refused> {
        if !self.role.allows(C::KIND) {
            return Err(Refused::Forbidden);
        }
        Ok(Grant {
            actor: self.actor.clone(),
            role: self.role,
            app: self.app.clone(),
            environment: self.environment.clone(),
            _capability: PhantomData,
        })
    }
}

/// The caller's identity, from the tenant's own record of them, or the refusal: a person who is
/// not a member, and doesn't stand in, is forbidden, and a key that is not the tenant's is
/// unauthenticated. The history records a person who signed in through an agent as acting
/// through it, by its name, and one standing in as acting through the access the deployment
/// names, with its label.
pub fn identify(caller: &Caller, found: Found) -> Result<Identity, Refused> {
    match (caller, found) {
        (Caller::Person { .. }, Found::Person(None)) => Err(Refused::Forbidden),
        (Caller::Person { person, signed_in }, Found::Person(Some(role))) => Ok(Identity {
            actor: person_actor(person, signed_in),
            role: Role::Person(role),
            app: None,
            environment: EnvironmentId::production(),
        }),
        (Caller::Person { person, .. }, Found::StandIn(stand_in)) => Ok(Identity {
            actor: Actor::person(person.as_str())
                .through(Through::Deployment {
                    kind: stand_in.kind,
                })
                .labeled(stand_in.label),
            role: Role::Set(stand_in.capabilities),
            app: None,
            environment: EnvironmentId::production(),
        }),
        (Caller::Key(_), Found::Key(Some(key))) => Ok(Identity {
            actor: Actor::Key { key: key.id },
            role: Role::Key(key.role),
            app: key.app,
            environment: key.environment,
        }),
        // An unknown key, or a record of the other kind of caller (which the tenant never
        // finds), identifies no one.
        (Caller::Key(_), Found::Key(None) | Found::Person(_) | Found::StandIn(_))
        | (Caller::Person { .. }, Found::Key(_)) => Err(Refused::Unauthenticated),
    }
}

/// What the history records a person as: themselves, through the agent they signed in with if
/// they did.
pub fn person_actor(person: &PersonId, signed_in: &SignedIn) -> Actor {
    let actor = Actor::person(person.as_str());
    match signed_in {
        SignedIn::Session { .. } => actor,
        SignedIn::Agent { name, .. } => actor.through(Through::Agent {
            client: name.clone(),
        }),
    }
}

/// An identity the deployment vouches for, by a rule of its own, with the capabilities it names:
/// the one way past the role table. Only a deployment's own code calls it, for an operation it
/// runs on a tenant itself (the tenant runner's `vouched`); no route of Tidegate's reaches it.
/// The actor is what the history records: a person labeled by the deployment, or, for what it
/// does with no person behind it, such as a scheduled job, the deployment itself
/// ([`Actor::Deployment`]).
pub fn vouch(actor: Actor, capabilities: CapabilitySet) -> Identity {
    Identity {
        actor,
        role: Role::Set(capabilities),
        app: None,
        environment: EnvironmentId::production(),
    }
}

/// A grant for capability `C`, if the identified caller's role allows it, else the refusal. A
/// refused identity is returned unchanged.
pub fn authorize<C: Capability>(identity: &Result<Identity, Refused>) -> Result<Grant<C>, Refused> {
    identity.as_ref().map_err(Clone::clone)?.grant()
}

/// Proof that a caller's role allows capability `C`, with who the caller is. Only [`authorize`]
/// makes one, after checking, as its call starts, and the ledger demands one for every call. Its fields are private, so nothing else can build one, and it is not `Clone`,
/// so one check can't be copied into another call.
#[derive(Debug)]
pub struct Grant<C: Capability> {
    actor: Actor,
    role: Role,
    app: Option<AppId>,
    environment: EnvironmentId,
    _capability: PhantomData<fn() -> C>,
}

impl<C: Capability> Grant<C> {
    /// What the history records the caller as.
    pub fn actor(&self) -> &Actor {
        &self.actor
    }

    /// The caller's role: a member's, a key's, or the set a deployment named.
    pub fn role(&self) -> Role {
        self.role
    }

    /// The app the caller spends for: its key's. None for a key without one, and for a person.
    pub fn app(&self) -> Option<&AppId> {
        self.app.as_ref()
    }

    /// The environment the caller spends in: its key's. Production for a person, who never
    /// spends.
    pub fn environment(&self) -> &EnvironmentId {
        &self.environment
    }
}
