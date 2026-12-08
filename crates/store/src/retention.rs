//! How long each organization keeps its spend, and the purge of what it no longer keeps
//! (DESIGN.md, "Retention").
//!
//! The setting is the operator's: forever unless `set-retention` set a number of days. Which
//! cutoff applies is the deployment's to say, through its retention policy; the community
//! edition's derives it from this setting. Given a cutoff, [`purge`] holds it to the start of the
//! previous month in every time zone ([`floored`]), moves where the organization's kept spend
//! starts forward to it, committed on its own, and only then deletes, a batch at a time, the
//! reservations made before it that no budget's current window holds, then the denials' records
//! made before it. So a reader, which starts at that moment, never sees a period that is half
//! deleted, and a purge that stops partway leaves nothing a reader can see.

use snafu::{ResultExt, Snafu};
use sqlx::PgPool;
use tidegate_domain::ids::TenantId;
use tidegate_domain::model::{Keep, Purged};
use tidegate_domain::num::{KeepDays, Timestamp};
use tidegate_domain::rules::retention::{floored, pinned_at};

use crate::ledger::{Ledger, LedgerError};

/// How many reservations, or denials' records, one purge batch deletes at most, each batch its
/// own transaction. On a maxed-out month of a free organization's spend, a batch of reservations
/// takes 50 to 160 ms; a denial's record is one small row, so its batch takes less.
pub const PURGE_BATCH: i64 = 1_000;

/// Why a retention read, write, or purge failed.
#[derive(Debug, Snafu)]
pub enum RetentionError {
    /// A statement failed.
    #[snafu(display("{doing} failed"))]
    Query {
        /// What was being done, such as `setting an organization's retention`.
        doing: &'static str,
        /// The failure.
        source: sqlx::Error,
    },
    /// The ledger failed, choosing pins, counting, or deleting a batch.
    #[snafu(display("the purge failed"))]
    Ledger {
        /// The failure.
        source: LedgerError,
    },
    /// A stored setting broke a value rule.
    #[snafu(display("organization {tenant} keeps {days} days, which is not a number of days"))]
    InvalidDays {
        /// The organization.
        tenant: String,
        /// What was stored.
        days: i32,
    },
}

/// Sets how long `tenant` keeps its spend, at `now`. `false` if there is no such organization.
/// Shortening it deletes spend at the next purge that can't be brought back; lengthening it brings
/// nothing back.
pub async fn set_keep(
    pool: &PgPool,
    tenant: &TenantId,
    keep: Keep,
    now: Timestamp,
) -> Result<bool, RetentionError> {
    let days = match keep {
        Keep::Forever => None,
        Keep::Days(days) => Some(i32::from(days.get())),
    };
    let set = sqlx::query!(
        "INSERT INTO retention (tenant_id, keep_days, set_at)
         SELECT id, $2, $3 FROM tenants WHERE id = $1
         ON CONFLICT (tenant_id) DO UPDATE SET keep_days = $2, set_at = $3",
        tenant.as_str(),
        days,
        now.get(),
    )
    .execute(pool)
    .await
    .context(QuerySnafu {
        doing: "setting an organization's retention",
    })?;
    Ok(set.rows_affected() > 0)
}

/// How long `tenant` keeps its spend by its own setting: forever unless the operator set it.
pub async fn keep_setting(pool: &PgPool, tenant: &TenantId) -> Result<Keep, RetentionError> {
    let days = sqlx::query_scalar!(
        "SELECT keep_days FROM retention WHERE tenant_id = $1",
        tenant.as_str(),
    )
    .fetch_optional(pool)
    .await
    .context(QuerySnafu {
        doing: "reading an organization's retention",
    })?
    .flatten();
    let Some(days) = days else {
        return Ok(Keep::Forever);
    };
    u16::try_from(days)
        .ok()
        .and_then(|days| KeepDays::new(days).ok())
        .map(Keep::Days)
        .ok_or_else(|| RetentionError::InvalidDays {
            tenant: tenant.as_str().to_owned(),
            days,
        })
}

/// Whether a purge deletes, or only counts what it would.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Count, in one read-only snapshot, and change nothing.
    DryRun,
    /// Delete.
    Delete,
}

/// What one organization's purge did, or in a dry run would do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Purge {
    /// The moment before which its reservations go: the policy's cutoff, held to [`floored`].
    pub cutoff: Timestamp,
    /// Where its kept spend starts: the cutoff, or later if an earlier purge, under a shorter
    /// window, moved it further. In a dry run, where it starts now.
    pub kept_since: Option<Timestamp>,
    /// What went, or would.
    pub purged: Purged,
}

/// Purges `tenant`'s spend made before `cutoff`, held to [`floored`] at `now`, or counts it in a
/// dry run. `None` if there is no cutoff: it keeps everything, and the purge reads and writes
/// nothing. It asks `stopping` before each batch, and stops with what it has deleted so far once
/// it says to; the next purge carries on where it stopped.
pub async fn purge(
    pool: &PgPool,
    tenant: &TenantId,
    cutoff: Option<Timestamp>,
    now: Timestamp,
    mode: Mode,
    stopping: &(dyn Fn() -> bool + Sync),
) -> Result<Option<Purge>, RetentionError> {
    let Some(cutoff) = cutoff.map(|cutoff| floored(cutoff, now)) else {
        return Ok(None);
    };
    let mut connection = pool.acquire().await.context(QuerySnafu {
        doing: "acquiring a connection for a purge",
    })?;
    let answer = match mode {
        Mode::DryRun => dry_run(&mut connection, tenant, cutoff, now).await,
        Mode::Delete => delete(&mut connection, tenant, cutoff, now, stopping).await,
    };
    if answer.is_err() {
        connection.close_on_drop();
    }
    answer.map(Some)
}

/// Counts what deleting before `cutoff` would delete, in one read-only snapshot.
async fn dry_run(
    connection: &mut sqlx::PgConnection,
    tenant: &TenantId,
    cutoff: Timestamp,
    now: Timestamp,
) -> Result<Purge, RetentionError> {
    use sqlx::Connection;
    let mut transaction = connection
        .begin_with("BEGIN READ ONLY ISOLATION LEVEL REPEATABLE READ")
        .await
        .context(QuerySnafu {
            doing: "beginning a dry run",
        })?;
    let mut ledger = Ledger::new(&mut transaction, tenant.clone(), now);
    let kept_since = ledger.kept_since().await.context(LedgerSnafu)?;
    let pins = ledger.pins(pinned_at(now)).await.context(LedgerSnafu)?;
    let purged = ledger
        .count_purgeable(Some(cutoff), &pins)
        .await
        .context(LedgerSnafu)?;
    transaction.commit().await.context(QuerySnafu {
        doing: "ending a dry run",
    })?;
    Ok(Purge {
        cutoff,
        kept_since,
        purged,
    })
}

/// Moves where the kept spend starts forward to `cutoff`, then deletes the reservations, then the
/// denials' records, before it, a batch at a time until a batch finds nothing, or `stopping`
/// says to stop.
async fn delete(
    connection: &mut sqlx::PgConnection,
    tenant: &TenantId,
    cutoff: Timestamp,
    now: Timestamp,
    stopping: &(dyn Fn() -> bool + Sync),
) -> Result<Purge, RetentionError> {
    let kept_since = sqlx::query_scalar!(
        r#"INSERT INTO retention AS r (tenant_id, kept_since) VALUES ($1, $2)
           ON CONFLICT (tenant_id)
             DO UPDATE SET kept_since = greatest(r.kept_since, excluded.kept_since)
           RETURNING r.kept_since AS "kept_since!""#,
        tenant.as_str(),
        cutoff.get(),
    )
    .fetch_one(&mut *connection)
    .await
    .context(QuerySnafu {
        doing: "moving where an organization's kept spend starts",
    })?;
    let mut ledger = Ledger::new(connection, tenant.clone(), now);
    let pins = ledger.pins(pinned_at(now)).await.context(LedgerSnafu)?;
    let mut purged = Purged::default();
    let mut after = None;
    while !stopping() {
        let batch = ledger
            .purge_spend_batch(Some(cutoff), after.as_ref(), &pins, PURGE_BATCH)
            .await
            .context(LedgerSnafu)?;
        purged = purged.plus(batch.purged);
        let Some(next) = batch.next else {
            break;
        };
        after = Some(next);
    }
    while !stopping() {
        let gone = ledger
            .purge_denials_batch(Some(cutoff), PURGE_BATCH)
            .await
            .context(LedgerSnafu)?;
        purged.denials += gone;
        if gone < PURGE_BATCH.unsigned_abs() {
            break;
        }
    }
    Ok(Purge {
        cutoff,
        kept_since: Timestamp::try_from(kept_since).ok(),
        purged,
    })
}
