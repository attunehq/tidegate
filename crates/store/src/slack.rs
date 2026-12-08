//! The Slack outbox: posts to send to the Slack channels organizations' budget alerts and access
//! changes go to, written in the transaction that decided to send them, and sent by a sender on every replica
//! that posts to Slack (DESIGN.md, "Slack"). It keeps the mail outbox's rules
//! ([`crate::outbox`]): a sender claims one due post at a time, skipping what another holds, and
//! the claim leases it; a post that fails is tried again later, waiting longer each time, until
//! it has had its tries; and sent and failed posts are kept a week, then deleted.
//!
//! One rule is Slack's own: a post Slack refuses because of its channel (archived, gone, or the
//! app removed) marks the channel broken, with why, and gives up every post still queued to it,
//! since none can go through until an admin adds the channel again, which clears the mark. No
//! post is queued to a broken channel, and none is claimed for one.
//!
//! Nothing here logs: the server logs each post by its id, kind, and organization, never its
//! channel's webhook or the post's text.

use serde_json::Value;
use snafu::ResultExt;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use tidegate_domain::ids::{SlackChannelId, SlackWorkspaceId, TenantId};
use tidegate_domain::model::SlackProblem;
use tidegate_domain::rules::alerts::{MAIL_KEPT_MS, MAIL_LEASE_MS, retry_after};
use tidegate_domain::slack::Webhook;

use crate::clock::Clock;
use crate::outbox::{Failed, OutboxError, Retry, StatementSnafu};

/// What a post is, which the logs name it by: the outbox's `kind` column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostKind {
    /// A budget's alerts that fired.
    BudgetAlert,
    /// The post that greets a channel as it is added.
    ChannelAdded,
    /// A change to who has access to the organization.
    AccessChange,
}

impl PostKind {
    /// The kind as the outbox spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BudgetAlert => "budget_alert",
            Self::ChannelAdded => "channel_added",
            Self::AccessChange => "access_change",
        }
    }
}

/// A post to queue.
#[derive(Clone, Debug)]
pub struct QueuedPost<'a> {
    /// The organization whose channel it goes to.
    pub tenant: &'a TenantId,
    /// The channel's workspace.
    pub workspace: &'a SlackWorkspaceId,
    /// The channel.
    pub channel: &'a SlackChannelId,
    /// What it posts: the JSON the webhook is sent.
    pub payload: &'a Value,
    /// What it is.
    pub kind: PostKind,
}

/// Queues posts, due at once, on `connection`, inside the caller's transaction, so a post is
/// queued exactly when what it reports commits. One statement, however many there are; none for
/// none.
pub(crate) async fn enqueue_posts(
    connection: &mut PgConnection,
    now: i64,
    posts: &[QueuedPost<'_>],
) -> Result<(), sqlx::Error> {
    if posts.is_empty() {
        return Ok(());
    }
    let tenants = posts
        .iter()
        .map(|post| post.tenant.as_str())
        .collect::<Vec<_>>();
    let workspaces = posts
        .iter()
        .map(|post| post.workspace.as_str())
        .collect::<Vec<_>>();
    let channels = posts
        .iter()
        .map(|post| post.channel.as_str())
        .collect::<Vec<_>>();
    let payloads = posts
        .iter()
        .map(|post| Json(post.payload))
        .collect::<Vec<_>>();
    let kinds = posts
        .iter()
        .map(|post| post.kind.as_str())
        .collect::<Vec<_>>();
    sqlx::query!(
        r#"INSERT INTO slack_outbox
             (tenant_id, workspace_id, channel_id, payload, kind, created_at, due_at)
           SELECT p.tenant_id, p.workspace_id, p.channel_id, p.payload, p.kind, $6, $6
           FROM unnest($1::text[], $2::text[], $3::text[], $4::jsonb[], $5::text[])
             AS p (tenant_id, workspace_id, channel_id, payload, kind)"#,
        &tenants as &[&str],
        &workspaces as &[&str],
        &channels as &[&str],
        &payloads as _,
        &kinds as &[&str],
        now,
    )
    .execute(connection)
    .await?;
    Ok(())
}

/// A post a sender claimed, to send.
#[derive(Clone, Debug)]
pub struct ClaimedPost {
    /// Its id, which the logs name it by.
    pub id: i64,
    /// The organization whose channel it goes to.
    pub tenant: String,
    /// What it is, as the outbox spells it.
    pub kind: String,
    /// How many tries it has had, this one included.
    pub attempts: i32,
    /// The webhook that posts to its channel.
    pub webhook: Webhook,
    /// What it posts.
    pub payload: Value,
}

/// The Slack outbox, for the sender and the cleaner.
#[derive(Clone)]
pub struct SlackOutbox {
    pool: PgPool,
    clock: Clock,
}

impl SlackOutbox {
    /// The outbox on `pool`, at `clock`'s time.
    pub fn new(pool: PgPool, clock: Clock) -> Self {
        Self { pool, clock }
    }

    /// Claims up to `limit` posts that are due, oldest due first, skipping those another sender
    /// holds and those to a broken channel, and leases them, as the mail outbox's claim does
    /// ([`crate::outbox::Outbox::claim`]).
    pub async fn claim(&self, limit: i64) -> Result<Vec<ClaimedPost>, OutboxError> {
        let now = self.clock.now().get();
        let rows = sqlx::query!(
            r#"WITH due AS (
                 SELECT o.id FROM slack_outbox o
                 JOIN slack_channels c
                   ON c.tenant_id = o.tenant_id AND c.workspace_id = o.workspace_id
                   AND c.channel_id = o.channel_id
                 WHERE o.sent_at IS NULL AND o.failed_at IS NULL AND o.due_at <= $1
                   AND c.problem IS NULL
                 ORDER BY o.due_at, o.id
                 LIMIT $2
                 FOR UPDATE OF o SKIP LOCKED
               )
               UPDATE slack_outbox o SET attempts = o.attempts + 1, due_at = $1 + $3::bigint
               FROM due, slack_channels c
               WHERE o.id = due.id AND c.tenant_id = o.tenant_id
                 AND c.workspace_id = o.workspace_id AND c.channel_id = o.channel_id
               RETURNING o.id, o.tenant_id, o.kind, o.attempts, c.webhook, o.payload"#,
            now,
            limit,
            MAIL_LEASE_MS,
        )
        .fetch_all(&self.pool)
        .await
        .context(StatementSnafu {
            doing: "claiming posts",
        })?;
        Ok(rows
            .into_iter()
            .map(|row| ClaimedPost {
                id: row.id,
                tenant: row.tenant_id,
                kind: row.kind,
                attempts: row.attempts,
                webhook: Webhook::stored(row.webhook),
                payload: row.payload,
            })
            .collect())
    }

    /// Marks a post sent.
    pub async fn sent(&self, id: i64) -> Result<(), OutboxError> {
        let now = self.clock.now().get();
        sqlx::query!(
            "UPDATE slack_outbox SET sent_at = $2, last_error = NULL WHERE id = $1",
            id,
            now,
        )
        .execute(&self.pool)
        .await
        .context(StatementSnafu {
            doing: "marking a post sent",
        })?;
        Ok(())
    }

    /// Records that a post's `attempts`th try failed, with why: it is due again after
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
            "UPDATE slack_outbox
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
            doing: "recording a failed post",
        })?;
        Ok(outcome)
    }

    /// Records that Slack refused a post because of its channel: marks the channel broken with
    /// `problem`, unless it was added again since the post was claimed (its webhook changed), and
    /// gives up the post and every other post still queued to the channel with it. One
    /// statement.
    pub async fn broken(
        &self,
        id: i64,
        webhook: &Webhook,
        problem: SlackProblem,
        error: &str,
    ) -> Result<(), OutboxError> {
        let now = self.clock.now().get();
        sqlx::query!(
            r#"WITH post AS (
                 SELECT tenant_id, workspace_id, channel_id FROM slack_outbox WHERE id = $1
               ), marked AS (
                 UPDATE slack_channels c SET problem = $3
                 FROM post p
                 WHERE c.tenant_id = p.tenant_id AND c.workspace_id = p.workspace_id
                   AND c.channel_id = p.channel_id AND c.webhook = $2
                 RETURNING c.tenant_id, c.workspace_id, c.channel_id
               ), given_up AS (
                 UPDATE slack_outbox o
                 SET failed_at = $4,
                     last_error = CASE WHEN o.id = $1 THEN $5
                                       ELSE 'its channel stopped taking posts' END
                 FROM marked m
                 WHERE o.tenant_id = m.tenant_id AND o.workspace_id = m.workspace_id
                   AND o.channel_id = m.channel_id AND o.sent_at IS NULL
                   AND o.failed_at IS NULL
                 RETURNING o.id
               )
               UPDATE slack_outbox SET failed_at = $4, last_error = $5
               WHERE id = $1 AND sent_at IS NULL AND failed_at IS NULL
                 AND NOT EXISTS (SELECT 1 FROM marked)"#,
            id,
            webhook.expose(),
            problem.as_str(),
            now,
            error,
        )
        .execute(&self.pool)
        .await
        .context(StatementSnafu {
            doing: "recording a channel that stopped taking posts",
        })?;
        Ok(())
    }

    /// Deletes the posts sent or given up on over [`MAIL_KEPT_MS`] ago, and the channel
    /// additions whose ten minutes are up. Answers how many posts.
    pub async fn clean(&self) -> Result<u64, OutboxError> {
        let now = self.clock.now().get();
        sqlx::query!("DELETE FROM slack_installs WHERE expires_at <= $1", now)
            .execute(&self.pool)
            .await
            .context(StatementSnafu {
                doing: "deleting channel additions left unfinished",
            })?;
        let deleted = sqlx::query!(
            "DELETE FROM slack_outbox WHERE coalesce(sent_at, failed_at) < $1",
            now - MAIL_KEPT_MS,
        )
        .execute(&self.pool)
        .await
        .context(StatementSnafu {
            doing: "deleting old posts",
        })?;
        Ok(deleted.rows_affected())
    }
}
