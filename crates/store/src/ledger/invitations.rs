//! Invitation mail: queueing the mail to a person an admin adds to an organization, within the
//! day's caps ([`tidegate_domain::rules::invitations`]). Adding a member queues it here
//! ([`super::Ledger::add_member`]), and so may a deployment whose people join only once
//! they accept ([`crate::extension::Extension::mail_invitation`]), each in the transaction that
//! adds or invites them, so the mail goes out exactly when that commits.

use snafu::{OptionExt, ResultExt};
use sqlx::PgConnection;
use tidegate_domain::ids::{Email, OrganizationName, PersonId, TenantId};
use tidegate_domain::model::PersonRole;
use tidegate_domain::policy::Joining;
use tidegate_domain::rules::invitations::{
    INVITATION_CAP_MS, InvitationMail, Inviter, invitation_letter, may_mail_invitation,
};
use tidegate_domain::site::Origin;

use super::{LedgerError, MissingRowSnafu, QuerySnafu};
use crate::outbox::{MailKind, Queued, enqueue};

/// An invitation to mail, in an organization's call.
#[derive(Clone, Copy, Debug)]
pub struct Invitation<'a> {
    /// The admin who invited them, whom the mail names and whose day's invitation mail it counts
    /// against.
    pub inviter: &'a PersonId,
    /// The address invited, which the mail goes to.
    pub invitee: &'a Email,
    /// The role they join, or joined, with.
    pub role: PersonRole,
    /// Whether adding them made them a member, or they join once they accept.
    pub joining: Joining,
    /// What the deployment adds to the mail, as a paragraph of its own.
    pub note: Option<&'a str>,
    /// Tidegate's public origin, where they sign in.
    pub origin: &'a Origin,
}

/// What became of an invitation's mail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mailed {
    /// It is queued, to go out once the call commits.
    Queued,
    /// It isn't: the invitee's mailbox, or the inviter, has had the day's invitation mail.
    Capped,
}

impl Mailed {
    /// Whether it was mailed.
    pub fn is_queued(self) -> bool {
        self == Self::Queued
    }
}

/// Queues the mail of `invitation` to `tenant`, at `now`, on `connection`, inside the caller's
/// transaction, unless the invitee's mailbox or the inviter has had the day's invitation mail.
/// The mail is counted by mailbox ([`Email::mailbox`]), so an address and its tags share one cap;
/// mail an older build queued has none, and counts by its address.
/// A failure fails the call, which rolls back.
/// Two statements: the organization, the inviter, and the day's mail counted, then the mail.
///
/// Two invitations at once can each count the mail before the other's, so a cap can be passed by
/// as many as run at once. It bounds what one admin can make Tidegate send; it is not a count to
/// keep exact, and holding a lock across organizations to make it one would make every
/// invitation wait on every other.
pub async fn mail_invitation(
    connection: &mut PgConnection,
    tenant: &TenantId,
    now: i64,
    invitation: &Invitation<'_>,
) -> Result<Mailed, LedgerError> {
    let row = sqlx::query!(
        r#"SELECT (SELECT name FROM tenants WHERE id = $1) AS organization,
                  (SELECT email FROM people WHERE id = $2) AS inviter_email,
                  (SELECT name FROM people WHERE id = $2) AS inviter_name,
                  count(*) FILTER (WHERE coalesce(mailbox = $6, recipient = $3))
                    AS "to_mailbox!",
                  count(*) FILTER (WHERE requested_by = $2) AS "from_inviter!"
           FROM outbox
           WHERE kind = 'invitation' AND created_at > $4 - $5::bigint"#,
        tenant.as_str(),
        invitation.inviter.as_str(),
        invitation.invitee.as_str(),
        now,
        INVITATION_CAP_MS,
        invitation.invitee.mailbox(),
    )
    .fetch_one(&mut *connection)
    .await
    .context(QuerySnafu {
        doing: "counting the day's invitation mail",
    })?;
    if !may_mail_invitation(row.to_mailbox, row.from_inviter) {
        return Ok(Mailed::Capped);
    }
    let organization = row
        .organization
        .and_then(|name| OrganizationName::parse(&name).ok())
        .context(MissingRowSnafu {
            what: "organization with a valid name, of an invitation",
        })?;
    let inviter = Inviter {
        name: row.inviter_name,
        email: row
            .inviter_email
            .and_then(|email| Email::parse(&email).ok())
            .context(MissingRowSnafu {
                what: "inviter with a valid email",
            })?,
    };
    let letter = invitation_letter(&InvitationMail {
        organization: &organization,
        inviter: &inviter,
        invitee: invitation.invitee,
        role: invitation.role,
        joining: invitation.joining,
        note: invitation.note,
        origin: invitation.origin,
    });
    let queued = [Queued {
        tenant,
        recipient: invitation.invitee,
        letter: &letter,
        kind: MailKind::Invitation,
        requested_by: Some(invitation.inviter),
    }];
    enqueue(connection, now, &queued)
        .await
        .context(QuerySnafu {
            doing: "queueing an invitation",
        })?;
    Ok(Mailed::Queued)
}
