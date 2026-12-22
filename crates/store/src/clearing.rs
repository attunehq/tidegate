//! Clearing what people and agents left behind in signing in: the sessions, links in progress,
//! codes, and grants that have run out, and the agents that go unused, with no code and no grant.
//!
//! None of it is any request's work: a row that has run out is refused wherever it is used
//! ([`crate::accounts`]), so clearing only gives its room back, and a request neither waits for it
//! nor pays for a backlog of it. Each batch is one statement that skips the rows another holds, so
//! every replica clears, with no leader.

use snafu::ResultExt;
use sqlx::PgPool;
use sqlx::postgres::PgQueryResult;
use tidegate_domain::credentials::{CLIENT_LIFETIME_MS, MAX_UNUSED_CLIENTS};
use tidegate_domain::num::Timestamp;

use crate::accounts::{AccountsError, QuerySnafu};

/// The most rows one statement deletes or marks, so each holds its locks for tens of milliseconds,
/// and one that is cut off loses little.
pub const CLEAR_BATCH: i64 = 1_000;

/// How many rows of each kind were cleared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cleared {
    /// Sessions that ran out.
    pub sessions: u64,
    /// Links of a provider's account, started and never finished.
    pub links: u64,
    /// Agents' codes, issued and never traded in time.
    pub codes: u64,
    /// Agents' grants that ran out.
    pub grants: u64,
    /// Agents unused for too long, or past as many unused ones as are kept.
    pub clients: u64,
}

/// Deletes the sessions, links, codes, and grants that have run out by `now`, then the agents that go
/// unused ([`clear_clients`]). It asks `stopping` before each batch, and stops once it says to.
pub async fn clear(
    pool: &PgPool,
    now: Timestamp,
    stopping: &(dyn Fn() -> bool + Sync),
) -> Result<Cleared, AccountsError> {
    let now = now.get();
    let mut sessions = Batches::new(stopping);
    while sessions.more() {
        let deleted = sqlx::query!(
            "DELETE FROM sessions WHERE hash IN (
               SELECT hash FROM sessions WHERE expires_at <= $1
               ORDER BY expires_at LIMIT $2 FOR UPDATE SKIP LOCKED
             )",
            now,
            CLEAR_BATCH,
        )
        .execute(pool)
        .await
        .context(QuerySnafu {
            doing: "clearing expired sessions",
        })?;
        sessions.count(&deleted);
    }
    let mut links = Batches::new(stopping);
    while links.more() {
        let deleted = sqlx::query!(
            "DELETE FROM identity_links WHERE state_hash IN (
               SELECT state_hash FROM identity_links WHERE expires_at <= $1
               ORDER BY expires_at LIMIT $2 FOR UPDATE SKIP LOCKED
             )",
            now,
            CLEAR_BATCH,
        )
        .execute(pool)
        .await
        .context(QuerySnafu {
            doing: "clearing expired links",
        })?;
        links.count(&deleted);
    }
    let mut codes = Batches::new(stopping);
    while codes.more() {
        let deleted = sqlx::query!(
            "DELETE FROM oauth_codes WHERE hash IN (
               SELECT hash FROM oauth_codes WHERE expires_at <= $1
               ORDER BY expires_at LIMIT $2 FOR UPDATE SKIP LOCKED
             )",
            now,
            CLEAR_BATCH,
        )
        .execute(pool)
        .await
        .context(QuerySnafu {
            doing: "clearing expired codes",
        })?;
        codes.count(&deleted);
    }
    let mut grants = Batches::new(stopping);
    while grants.more() {
        let deleted = sqlx::query!(
            "DELETE FROM oauth_grants WHERE id IN (
               SELECT id FROM oauth_grants WHERE expires_at <= $1
               ORDER BY expires_at LIMIT $2 FOR UPDATE SKIP LOCKED
             )",
            now,
            CLEAR_BATCH,
        )
        .execute(pool)
        .await
        .context(QuerySnafu {
            doing: "clearing expired grants",
        })?;
        grants.count(&deleted);
    }
    let clients = clear_clients(pool, now, stopping).await?;
    Ok(Cleared {
        sessions: sessions.rows,
        links: links.rows,
        codes: codes.rows,
        grants: grants.rows,
        clients,
    })
}

/// Notes since when each agent has been unused, with no code and no grant, then deletes those that
/// had been for [`CLIENT_LIFETIME_MS`] when the newest agent registered. So an agent no longer
/// connected may come back with the id it keeps until another registers a day later. It also deletes
/// those past [`MAX_UNUSED_CLIENTS`], however short a time they have been unused, so that however
/// many register, they take only so much room: the ones unused longest, and of those noted at once,
/// the ones registered longest ago.
async fn clear_clients(
    pool: &PgPool,
    now: i64,
    stopping: &(dyn Fn() -> bool + Sync),
) -> Result<u64, AccountsError> {
    note_use(pool, now, stopping).await?;
    let newest = sqlx::query_scalar!("SELECT max(created_at) FROM oauth_clients")
        .fetch_one(pool)
        .await
        .context(QuerySnafu {
            doing: "finding when the newest client registered",
        })?;
    let oldest_kept = sqlx::query!(
        r#"SELECT unused_since AS "unused_since!", created_at FROM oauth_clients
           WHERE unused_since IS NOT NULL
           ORDER BY unused_since DESC, created_at DESC OFFSET $1 LIMIT 1"#,
        MAX_UNUSED_CLIENTS - 1,
    )
    .fetch_optional(pool)
    .await
    .context(QuerySnafu {
        doing: "finding the unused client to keep that has been unused longest",
    })?;
    // The first of those to keep, in the order they go. It is decided once, before the first batch,
    // so replicas clearing at once never delete more between them than one would.
    let Some((unused_since, created_at)) = newest
        .map(|newest| (newest - CLIENT_LIFETIME_MS + 1, i64::MIN))
        .max(oldest_kept.map(|oldest| (oldest.unused_since, oldest.created_at)))
    else {
        return Ok(0);
    };
    let mut clients = Batches::new(stopping);
    while clients.more() {
        let deleted = sqlx::query!(
            "DELETE FROM oauth_clients WHERE id IN (
               SELECT id FROM oauth_clients c
               WHERE (unused_since, created_at) < ($1, $2)
                 AND NOT EXISTS (SELECT 1 FROM oauth_codes WHERE client_id = c.id)
                 AND NOT EXISTS (SELECT 1 FROM oauth_grants WHERE client_id = c.id)
               ORDER BY unused_since, created_at LIMIT $3 FOR UPDATE OF c SKIP LOCKED
             )",
            unused_since,
            created_at,
            CLEAR_BATCH,
        )
        .execute(pool)
        .await;
        match deleted {
            // Someone let one in as the statement ran, so its reference refused the whole batch.
            // The next clearing sees who.
            Err(error) if is_foreign_key_violation(&error) => break,
            deleted => clients.count(&deleted.context(QuerySnafu {
                doing: "clearing unused clients",
            })?),
        }
    }
    Ok(clients.rows)
}

/// Marks each agent with no code and no grant as unused since `now`, unless it is marked already,
/// and unmarks each that has one. Issuing a code unmarks its agent too, but the build before this one
/// doesn't, and one issued as its agent is being marked can't.
async fn note_use(
    pool: &PgPool,
    now: i64,
    stopping: &(dyn Fn() -> bool + Sync),
) -> Result<(), AccountsError> {
    let mut used = Batches::new(stopping);
    while used.more() {
        let unmarked = sqlx::query!(
            "UPDATE oauth_clients SET unused_since = NULL WHERE id IN (
               SELECT id FROM oauth_clients c
               WHERE unused_since IS NOT NULL
                 AND (EXISTS (SELECT 1 FROM oauth_codes WHERE client_id = c.id)
                   OR EXISTS (SELECT 1 FROM oauth_grants WHERE client_id = c.id))
               LIMIT $1 FOR UPDATE OF c SKIP LOCKED
             )",
            CLEAR_BATCH,
        )
        .execute(pool)
        .await
        .context(QuerySnafu {
            doing: "unmarking clients in use",
        })?;
        used.count(&unmarked);
    }
    let mut unused = Batches::new(stopping);
    while unused.more() {
        let marked = sqlx::query!(
            "UPDATE oauth_clients SET unused_since = $1 WHERE id IN (
               SELECT id FROM oauth_clients c
               WHERE unused_since IS NULL
                 AND NOT EXISTS (SELECT 1 FROM oauth_codes WHERE client_id = c.id)
                 AND NOT EXISTS (SELECT 1 FROM oauth_grants WHERE client_id = c.id)
               ORDER BY unused_since, created_at LIMIT $2 FOR UPDATE OF c SKIP LOCKED
             )",
            now,
            CLEAR_BATCH,
        )
        .execute(pool)
        .await
        .context(QuerySnafu {
            doing: "marking unused clients",
        })?;
        unused.count(&marked);
    }
    Ok(())
}

/// Batches of up to [`CLEAR_BATCH`] rows, deleted or marked one after another until one finds fewer,
/// or `stopping` says to stop.
struct Batches<'a> {
    stopping: &'a (dyn Fn() -> bool + Sync),
    rows: u64,
    done: bool,
}

impl<'a> Batches<'a> {
    fn new(stopping: &'a (dyn Fn() -> bool + Sync)) -> Self {
        Self {
            stopping,
            rows: 0,
            done: false,
        }
    }

    /// Whether to run another.
    fn more(&self) -> bool {
        !self.done && !(self.stopping)()
    }

    /// Counts what one deleted or marked.
    fn count(&mut self, batch: &PgQueryResult) {
        self.rows += batch.rows_affected();
        self.done = batch.rows_affected() < CLEAR_BATCH.unsigned_abs();
    }
}

/// Whether `error` is Postgres refusing to delete a row another refers to (SQLSTATE 23503).
fn is_foreign_key_violation(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(sqlx::error::DatabaseError::is_foreign_key_violation)
}
