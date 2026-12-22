//! The outbox: mail to send, written in the transaction that decided to send it, and sent by a
//! sender on every replica (DESIGN.md, "Alerts"). Each replica's sender claims the mail that is due
//! a few at a time, skipping what another holds, and the claim leases it: a sender that dies
//! mid-send leaves it to be claimed again once the lease is up, so a mail is sent at least once,
//! and twice only then. A mail that fails is tried again later, waiting longer each time, until
//! it has had [`MAIL_ATTEMPTS`] tries; then it is marked failed, as it is at once when no try
//! could deliver it. Sent and failed mail is kept a
//! week ([`MAIL_KEPT_MS`]), to read what went out, then deleted.
//!
//! Nothing here logs: the server logs each send by its id, kind, and organization, never by its
//! recipient or body.

use snafu::{ResultExt, Snafu};
use sqlx::{PgConnection, PgPool};
use tidegate_domain::ids::{Email, PersonId, TenantId};
use tidegate_domain::rules::alerts::{
    Letter, MAIL_ATTEMPTS, MAIL_KEPT_MS, MAIL_LEASE_MS, retry_after,
};

/// How many tries a mail has before it is marked failed.
pub const ATTEMPTS: i32 = MAIL_ATTEMPTS;

use crate::clock::Clock;

/// Why the outbox couldn't be read or written. Each fails the sender's or cleaner's turn, which
/// tries again on its next.
#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum OutboxError {
    /// A statement failed.
    #[snafu(display("the outbox failed while {doing}"))]
    Statement {
        /// What it was doing, such as `claiming mail`.
        doing: &'static str,
        /// The failure.
        source: sqlx::Error,
    },
}

/// What a mail is, which the logs name it by: the outbox's `kind` column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MailKind {
    /// A budget's alerts that fired.
    BudgetAlert,
    /// The link that confirms an organization's alert address.
    AlertAddressConfirmation,
    /// An invitation to an organization ([`crate::ledger::mail_invitation`]).
    Invitation,
}

impl MailKind {
    /// The kind as the outbox spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BudgetAlert => "budget_alert",
            Self::AlertAddressConfirmation => "alert_address_confirmation",
            Self::Invitation => "invitation",
        }
    }
}

/// A mail to queue.
#[derive(Clone, Debug)]
pub struct Queued<'a> {
    /// The organization it is about.
    pub tenant: &'a TenantId,
    /// Where it goes, as given. Its mailbox ([`Email::mailbox`]) is kept beside it, which the
    /// day's caps count by.
    pub recipient: &'a Email,
    /// What it says.
    pub letter: &'a Letter,
    /// What it is.
    pub kind: MailKind,
    /// The person at whose word it is sent, if a person asked for it: an invitation's inviter.
    pub requested_by: Option<&'a PersonId>,
}

/// Queues mail, due at once, on `connection`, inside the caller's transaction, so the mail is
/// queued exactly when what it reports commits. One statement, however many there are; none for
/// none.
pub(crate) async fn enqueue(
    connection: &mut PgConnection,
    now: i64,
    mail: &[Queued<'_>],
) -> Result<(), sqlx::Error> {
    if mail.is_empty() {
        return Ok(());
    }
    let tenants = mail
        .iter()
        .map(|mail| mail.tenant.as_str())
        .collect::<Vec<_>>();
    let recipients = mail
        .iter()
        .map(|mail| mail.recipient.as_str())
        .collect::<Vec<_>>();
    let mailboxes = mail
        .iter()
        .map(|mail| mail.recipient.mailbox())
        .collect::<Vec<_>>();
    let subjects = mail
        .iter()
        .map(|mail| mail.letter.subject.as_str())
        .collect::<Vec<_>>();
    let bodies = mail
        .iter()
        .map(|mail| mail.letter.body.as_str())
        .collect::<Vec<_>>();
    let kinds = mail
        .iter()
        .map(|mail| mail.kind.as_str())
        .collect::<Vec<_>>();
    let requesters = mail
        .iter()
        .map(|mail| mail.requested_by.map(PersonId::as_str))
        .collect::<Vec<_>>();
    sqlx::query!(
        "INSERT INTO outbox
           (tenant_id, recipient, mailbox, subject, body, kind, requested_by, created_at, due_at)
         SELECT m.tenant_id, m.recipient, m.mailbox, m.subject, m.body, m.kind, m.requested_by,
                $8, $8
         FROM unnest($1::text[], $2::text[], $3::text[], $4::text[], $5::text[], $6::text[],
                     $7::text[])
           AS m (tenant_id, recipient, mailbox, subject, body, kind, requested_by)",
        &tenants as &[&str],
        &recipients as &[&str],
        &mailboxes,
        &subjects as &[&str],
        &bodies as &[&str],
        &kinds as &[&str],
        &requesters as &[Option<&str>],
        now,
    )
    .execute(connection)
    .await?;
    Ok(())
}

/// A mail a sender claimed, to send.
#[derive(Clone, Debug)]
pub struct Claimed {
    /// Its id, which the logs name it by.
    pub id: i64,
    /// The organization it is about, if any.
    pub tenant: Option<String>,
    /// Where it goes.
    pub recipient: String,
    /// Its subject.
    pub subject: String,
    /// Its body, in plain text.
    pub body: String,
    /// What it is, as the outbox spells it.
    pub kind: String,
    /// How many tries it has had, this one included.
    pub attempts: i32,
}

/// What became of a mail that failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failed {
    /// It is due again at this moment.
    Retrying {
        /// When.
        at: i64,
    },
    /// It had its last try, or no try could deliver it, and is marked failed.
    GaveUp,
}

/// Whether a mail that failed may be tried again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retry {
    /// It may: the failure may pass, or be fixed, such as a server that was down or refused the
    /// deployment's login.
    Later,
    /// It may not: no try can deliver it, such as a recipient the server refused for good.
    Never,
}

/// The outbox, for the sender and the cleaner.
#[derive(Clone)]
pub struct Outbox {
    pool: PgPool,
    clock: Clock,
}

impl Outbox {
    /// The outbox on `pool`, at `clock`'s time.
    pub fn new(pool: PgPool, clock: Clock) -> Self {
        Self { pool, clock }
    }

    /// Claims up to `limit` mails that are due, oldest due first, skipping those another sender
    /// holds, and leases them: each is due again [`MAIL_LEASE_MS`] from now, should this sender
    /// not report it sent or failed, and has one more try counted.
    pub async fn claim(&self, limit: i64) -> Result<Vec<Claimed>, OutboxError> {
        let now = self.clock.now().get();
        sqlx::query_as!(
            Claimed,
            r#"WITH due AS (
                 SELECT id FROM outbox
                 WHERE sent_at IS NULL AND failed_at IS NULL AND due_at <= $1
                 ORDER BY due_at, id
                 LIMIT $2
                 FOR UPDATE SKIP LOCKED
               )
               UPDATE outbox o SET attempts = o.attempts + 1, due_at = $1 + $3::bigint
               FROM due WHERE o.id = due.id
               RETURNING o.id, o.tenant_id AS tenant, o.recipient, o.subject, o.body, o.kind,
                         o.attempts"#,
            now,
            limit,
            MAIL_LEASE_MS,
        )
        .fetch_all(&self.pool)
        .await
        .context(StatementSnafu {
            doing: "claiming mail",
        })
    }

    /// Marks a mail sent.
    pub async fn sent(&self, id: i64) -> Result<(), OutboxError> {
        let now = self.clock.now().get();
        sqlx::query!(
            "UPDATE outbox SET sent_at = $2, last_error = NULL WHERE id = $1",
            id,
            now,
        )
        .execute(&self.pool)
        .await
        .context(StatementSnafu {
            doing: "marking mail sent",
        })?;
        Ok(())
    }

    /// Records that a mail's `attempts`th try failed, with why: it is due again after
    /// [`retry_after`], or, past its last try or when `retry` is [`Retry::Never`], marked failed.
    pub async fn failed(
        &self,
        id: i64,
        attempts: i32,
        error: &str,
        retry: Retry,
    ) -> Result<Failed, OutboxError> {
        let now = self.clock.now().get();
        let outcome = match (retry, retry_after(attempts)) {
            (Retry::Later, Some(wait)) => Failed::Retrying { at: now + wait },
            (Retry::Later, None) | (Retry::Never, _) => Failed::GaveUp,
        };
        let (due_at, failed_at) = match outcome {
            Failed::Retrying { at } => (Some(at), None),
            Failed::GaveUp => (None, Some(now)),
        };
        sqlx::query!(
            "UPDATE outbox
             SET due_at = coalesce($2, due_at), failed_at = $3, last_error = $4
             WHERE id = $1 AND sent_at IS NULL",
            id,
            due_at,
            failed_at,
            error,
        )
        .execute(&self.pool)
        .await
        .context(StatementSnafu {
            doing: "recording a failed send",
        })?;
        Ok(outcome)
    }

    /// Deletes the mail sent or given up on over [`MAIL_KEPT_MS`] ago. Answers how many.
    pub async fn clean(&self) -> Result<u64, OutboxError> {
        let cutoff = self.clock.now().get() - MAIL_KEPT_MS;
        let deleted = sqlx::query!(
            "DELETE FROM outbox WHERE coalesce(sent_at, failed_at) < $1",
            cutoff,
        )
        .execute(&self.pool)
        .await
        .context(StatementSnafu {
            doing: "deleting old mail",
        })?;
        Ok(deleted.rows_affected())
    }
}
