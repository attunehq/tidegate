//! Admission: what a deployment's policy says of each call to a tenant, after the tenant has
//! found who is calling, which [`crate::tenants`] asks as each call runs. It answers three things.
//!
//! 1. **Who stands in** ([`Admission::stand_in`]). Only for a person who isn't the tenant's
//!    member: whether they may act in it anyway, with what set of capabilities ([`tidegate_domain::access::CapabilitySet`]), and as what the
//!    history records them as. It may read the deployment's own tables on the call's connection;
//!    in a change's transaction it is told to take a share lock on what it reads, as the runner
//!    reads a member's row `FOR SHARE`, so whatever ends their standing in waits for a change of
//!    theirs in flight, and no change of theirs commits after it. Keys and members never reach
//!    it, so it costs their calls nothing.
//! 2. **Whether the call is admitted** ([`Admission::admit`]), once the caller's role or set
//!    allows it: a [`Permit`] the runner holds until the call has given its connection back, or
//!    a [`Refusal`] the API reports. It is synchronous and sends no statement, so it adds no round
//!    trip to any call. A deployment whose rule depends on its own tables keeps a snapshot of them
//!    that it refreshes, so a change of them applies to the calls that start a moment after it
//!    commits, as a frozen budget applies to the reservations that start after it.
//! 3. **What follows admission** ([`Admission::admitted`]): for a person standing in only, once
//!    their call is authorized and admitted, on the call's connection (in a change, its
//!    transaction, so what it writes commits or rolls back with the change). It may write the
//!    deployment's tables and append entries to the tenant's history. A refused call reaches no
//!    hook.
//!
//! [`AdmitAll`], which the `tidegate` binary runs, lets no one stand in and admits every call. A
//! self-hoster's policy could hold every organization read-only during maintenance by refusing
//! each call that needs anything but reading.

use std::any::Any;
use std::error::Error;
use std::fmt::{self, Debug};
use std::future::Future;
use std::pin::Pin;

use sqlx::PgConnection;
use tidegate_domain::access::{Caller, CapabilityKind, Identity, Refusal, SignedIn, StandIn};
use tidegate_domain::ids::{PersonId, TenantId};
use tidegate_domain::num::Timestamp;

use crate::extension::Extension;

/// A future a deployment's code hands the store, which runs it.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A failure of a deployment's own code, which fails the call with a 500, as a failure of the
/// store's own does; the request log records its causes.
pub type BoxError = Box<dyn Error + Send + Sync + 'static>;

/// What a call needs of its caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Needs<'a> {
    /// One of Tidegate's own calls, which needs this capability.
    Capability(CapabilityKind),
    /// One of the deployment's own operations, by the name it gave it, which needs this
    /// capability.
    Operation {
        /// The operation's name, such as `grant-access`.
        name: &'a str,
        /// The capability it needs.
        capability: CapabilityKind,
    },
    /// Asking what the caller may do in the tenant (`GET …/access`), which needs no capability.
    Access,
}

/// A call the policy is asked to admit, or told was admitted.
#[derive(Clone, Copy, Debug)]
pub struct Call<'a> {
    /// The tenant called.
    pub tenant: &'a TenantId,
    /// Who called, and how: a key, or a person through a session (with when it was made, and
    /// the provider and email that signed them in) or an agent's token (with its client).
    pub caller: &'a Caller,
    /// Who the tenant found them to be: a key and its role, a member and theirs, or a person
    /// standing in with their set.
    pub identity: &'a Identity,
    /// What the call needs.
    pub needs: Needs<'a>,
    /// The call's moment.
    pub now: Timestamp,
}

/// The question whether a person who isn't the tenant's member stands in.
#[derive(Debug)]
pub struct StandInQuestion<'a> {
    /// The tenant called.
    pub tenant: &'a TenantId,
    /// The person, who isn't its member.
    pub person: &'a PersonId,
    /// How they signed in.
    pub signed_in: &'a SignedIn,
    /// The call's moment.
    pub now: Timestamp,
    /// Whether the call is a change, in whose transaction the policy takes a share lock on the
    /// rows it reads (`FOR SHARE`), so ending what lets the person stand in waits for the change.
    pub share: bool,
    /// The call's connection, inside the change's transaction for a change.
    pub connection: &'a mut PgConnection,
}

/// What admitting a call gives the runner to hold until the call has given its connection back
/// to the pool, then drop, on success, refusal, or failure alike: such as a semaphore's permit
/// that caps an organization's calls in flight. Tidegate's own policy gives an empty one, which
/// allocates nothing.
pub struct Permit {
    /// What the permit holds, kept only to be dropped when the call ends. `None` for
    /// [`Permit::none`], which allocates nothing and needs no return-to-pool task.
    held: Option<Box<dyn Any + Send>>,
}

impl Permit {
    /// A permit holding `held`, which is dropped when the call ends.
    pub fn new(held: impl Any + Send) -> Self {
        Self {
            held: Some(Box::new(held)),
        }
    }

    /// A permit that holds nothing.
    pub fn none() -> Self {
        Self { held: None }
    }

    /// Whether the permit holds a deployment value whose drop must wait for the connection to
    /// return to the pool.
    pub(crate) fn has_held(&self) -> bool {
        self.held.is_some()
    }
}

impl Debug for Permit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Permit").finish_non_exhaustive()
    }
}

/// A deployment's admission policy (see the module's documentation). Each method answers as
/// Tidegate's own policy does unless the deployment says otherwise.
pub trait Admission: Debug + Send + Sync {
    /// Whether the person, who isn't the tenant's member, stands in, and if so with what set
    /// and label; `None` refuses them, as Tidegate refuses a person who isn't a member, with a
    /// 403. A failure fails the call.
    fn stand_in<'a>(
        &'a self,
        _question: StandInQuestion<'a>,
    ) -> BoxFuture<'a, Result<Option<StandIn>, BoxError>> {
        Box::pin(async { Ok(None) })
    }

    /// Whether the call is admitted: the permit to hold while it runs, or the refusal. It must
    /// answer from memory: it is asked on every call, keys' reservations included, and sends no
    /// statement.
    fn admit(&self, _call: &Call<'_>) -> Result<Permit, Refusal> {
        Ok(Permit::none())
    }

    /// What follows admitting a person standing in, before their call runs, on its connection:
    /// in a change, inside its transaction. It may write the deployment's tables and note
    /// entries for the tenant's history ([`Extension::note`]), which are recorded as the person's.
    /// A failure fails the call, and a change's transaction rolls back.
    fn admitted<'a>(
        &'a self,
        _call: &'a Call<'a>,
        _extension: &'a mut Extension<'_, '_>,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async { Ok(()) })
    }
}

/// The `tidegate` binary's policy: no one stands in, and every call is admitted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AdmitAll;

impl Admission for AdmitAll {}
