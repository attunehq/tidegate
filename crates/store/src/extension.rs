//! What a deployment's own code gets inside a call to a tenant: its operations, which the tenant
//! runner runs as it runs Tidegate's changes ([`crate::tenants::Tenant::extend`] and the rest),
//! and its admission policy's hook ([`crate::admission::Admission::admitted`]).
//!
//! An [`Extension`] is the call's connection (inside the change's transaction, for a change),
//! the tenant, the call's moment, and the entries the deployment notes for the tenant's history,
//! which the runner records, with the change's own, as the caller's, just before it commits. A
//! [`ForPerson`] is an [`Extension`] for a signed-in person the operation judges by its own rule,
//! whatever the tenant's records say of them, which can make that person, and no one else, a
//! member.

use snafu::ResultExt;
use sqlx::PgConnection;
use tidegate_domain::access::SignedIn;
use tidegate_domain::ids::{PersonId, TenantId};
use tidegate_domain::model::{DeploymentEntry, Member, PersonRole};
use tidegate_domain::num::Timestamp;

use crate::ledger::{Invitation, Ledger, Mailed, mail_invitation};
use crate::tenants::{LedgerSnafu, StoreError};

/// A deployment's handle on one call to a tenant (see the module's documentation).
pub struct Extension<'l, 'c> {
    ledger: &'l mut Ledger<'c>,
}

impl<'l, 'c> Extension<'l, 'c> {
    /// The handle on the call `ledger` runs.
    pub(crate) fn new(ledger: &'l mut Ledger<'c>) -> Self {
        Self { ledger }
    }

    /// The tenant called.
    pub fn tenant(&self) -> &TenantId {
        self.ledger.tenant()
    }

    /// The call's moment.
    pub fn now(&self) -> Timestamp {
        self.ledger.now()
    }

    /// The call's connection: in a change, inside its transaction, so what is written on it
    /// commits or rolls back with the change.
    pub fn connection(&mut self) -> &mut PgConnection {
        self.ledger.connection()
    }

    /// Notes an entry for the tenant's history, which the runner records as the caller's, in
    /// the history's sequence, after the entries noted before it: in a change, with the change's
    /// own, just before it commits; after the admission hook of a read, at once. An entry marked
    /// an access change ([`DeploymentEntry::access_change`]) is posted, as it is recorded and in
    /// the same transaction, to the organization's Slack channels that get access changes, when
    /// the deployment posts to Slack.
    pub fn note(&mut self, entry: DeploymentEntry) {
        self.ledger.note(entry);
    }

    /// Queues the mail of an invitation the operation made, within the day's caps, to go out
    /// once the change commits ([`crate::ledger::mail_invitation`]): for a deployment whose
    /// people join once they accept, which invites them its own way.
    pub async fn mail_invitation(
        &mut self,
        invitation: &Invitation<'_>,
    ) -> Result<Mailed, StoreError> {
        let tenant = self.ledger.tenant().clone();
        let now = self.ledger.now().get();
        mail_invitation(self.ledger.connection(), &tenant, now, invitation)
            .await
            .context(LedgerSnafu)
    }
}

impl std::fmt::Debug for Extension<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Extension")
            .field("tenant", self.ledger.tenant())
            .field("now", &self.ledger.now())
            .finish_non_exhaustive()
    }
}

/// A deployment's handle on an operation for a signed-in person whom it judges by its own rule,
/// such as a person joining an organization by a rule of the deployment's: an [`Extension`], with who they are and how they signed
/// in, which can make them a member.
#[derive(Debug)]
pub struct ForPerson<'l, 'c> {
    extension: Extension<'l, 'c>,
    person: &'l PersonId,
    signed_in: &'l SignedIn,
}

impl<'l, 'c> ForPerson<'l, 'c> {
    /// The handle on the call `ledger` runs for `person`, signed in as `signed_in`.
    pub(crate) fn new(
        ledger: &'l mut Ledger<'c>,
        person: &'l PersonId,
        signed_in: &'l SignedIn,
    ) -> Self {
        Self {
            extension: Extension::new(ledger),
            person,
            signed_in,
        }
    }

    /// The person.
    pub fn person(&self) -> &PersonId {
        self.person
    }

    /// How they signed in: when, and with which provider and email.
    pub fn signed_in(&self) -> &SignedIn {
        self.signed_in
    }

    /// The call's handle: its transaction, tenant, moment, and the history entries it notes.
    pub fn extension(&mut self) -> &mut Extension<'l, 'c> {
        &mut self.extension
    }

    /// Makes the person a member of the tenant, with `role`, keeping its count of admins, and
    /// records it in the history as their joining: a member added, by them. `None`, changing
    /// nothing, if they are already a member.
    pub async fn add_member(&mut self, role: PersonRole) -> Result<Option<Member>, StoreError> {
        self.extension
            .ledger
            .join(self.person, role)
            .await
            .context(LedgerSnafu)
    }
}
