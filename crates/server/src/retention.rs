//! The retention purge across organizations: the policy that says what each keeps of its spend,
//! which the deployment supplies, and the purge that runs on it, as a task of `serve` once an
//! hour and as the operator's `purge-spend` command, which can count instead of delete
//! (DESIGN.md, "Retention").
//!
//! Every replica runs the task, as every replica runs the reconciling job, with no leader: two
//! purges at once skip each other's reservations, and each deletes what the other didn't.

use std::sync::Arc;
use std::time::Duration;

use snafu::{ResultExt, Snafu};
use sqlx::PgPool;
use tidegate_domain::ids::TenantId;
use tidegate_domain::model::Purged;
use tidegate_domain::num::Timestamp;
use tidegate_domain::rules::retention::cutoff;
use tidegate_store::accounts::AccountsError;
use tidegate_store::organizations;
use tidegate_store::retention::{self, Mode, Purge, RetentionError};

use crate::AppState;
use crate::deployment::{BoxError, BoxFuture};
use crate::log::{ErrorCause, fields};
use crate::printable::table_row;

/// What each organization keeps of its spend. The deployment supplies it
/// ([`crate::deployment::Deployment::retention`]); the purge asks it for every organization each
/// time it runs, and knows nothing of why an organization keeps what it keeps.
pub trait RetentionPolicy: Send + Sync {
    /// The moment before which `tenant`'s spend may be deleted at `now`, or `None` to keep all of
    /// it. The purge holds it to the start of the previous month in every time zone
    /// ([`tidegate_domain::rules::retention::floored`]), so a policy needs no floor of that kind;
    /// one with another (such as the earliest month a deployment hasn't finished counting)
    /// answers the earlier moment itself.
    fn cutoff<'a>(
        &'a self,
        pool: &'a PgPool,
        tenant: &'a TenantId,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Option<Timestamp>, BoxError>>;
}

/// The community edition's policy: each organization keeps what its own setting says, which is
/// forever unless the operator's `set-retention` set a number of days.
#[derive(Clone, Copy, Debug, Default)]
pub struct OwnSetting;

impl RetentionPolicy for OwnSetting {
    fn cutoff<'a>(
        &'a self,
        pool: &'a PgPool,
        tenant: &'a TenantId,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<Option<Timestamp>, BoxError>> {
        Box::pin(async move {
            let keep = retention::keep_setting(pool, tenant)
                .await
                .map_err(BoxError::from)?;
            Ok(cutoff(keep, now))
        })
    }
}

/// How often each replica runs the purge.
pub const PURGE_EVERY: Duration = Duration::from_hours(1);

/// How long after `serve` starts each replica first runs it, so a deploy's new replicas don't
/// purge before they have settled.
pub const FIRST_PURGE_AFTER: Duration = Duration::from_mins(5);

/// Why the purge couldn't run at all.
#[derive(Debug, Snafu)]
pub enum PurgeAllError {
    /// The organizations couldn't be listed.
    #[snafu(display("could not list the organizations"))]
    ListTenants {
        /// The failure.
        source: AccountsError,
    },
}

/// Why one organization's purge failed.
#[derive(Debug, Snafu)]
pub enum PurgeTenantError {
    /// The policy couldn't say what it keeps.
    #[snafu(display("the retention policy failed"))]
    Policy {
        /// The failure.
        source: BoxError,
    },
    /// The purge failed.
    #[snafu(transparent)]
    Purging {
        /// The failure.
        source: RetentionError,
    },
}

/// One organization's purge: what was purged (or, in a dry run, would be), or nothing for one
/// that keeps everything.
#[derive(Debug)]
pub struct TenantPurge {
    /// The organization.
    pub tenant: TenantId,
    /// What happened, or why it failed.
    pub outcome: Result<Option<Purge>, PurgeTenantError>,
}

/// Purges every organization's spend its policy no longer keeps at `now`, passing over an
/// organization being purged whole, which keeps nothing, or counts it in a dry run, an
/// organization at a time, until `stopping` says to stop, which it asks before each organization
/// and before each batch. One organization's failure doesn't stop the rest: each answers for
/// itself.
pub async fn purge_all(
    pool: &PgPool,
    policy: &dyn RetentionPolicy,
    now: Timestamp,
    mode: Mode,
    stopping: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<TenantPurge>, PurgeAllError> {
    let organizations = organizations::organizations(pool)
        .await
        .context(ListTenantsSnafu)?;
    let tenants: Vec<TenantId> = organizations
        .into_iter()
        .filter(|organization| organization.purged_at.is_none())
        .map(|organization| organization.id)
        .collect();
    let mut purges = Vec::with_capacity(tenants.len());
    for tenant in tenants {
        if stopping() {
            break;
        }
        let outcome = purge_one(pool, policy, &tenant, now, mode, stopping).await;
        purges.push(TenantPurge { tenant, outcome });
    }
    Ok(purges)
}

/// One organization's purge.
async fn purge_one(
    pool: &PgPool,
    policy: &dyn RetentionPolicy,
    tenant: &TenantId,
    now: Timestamp,
    mode: Mode,
    stopping: &(dyn Fn() -> bool + Sync),
) -> Result<Option<Purge>, PurgeTenantError> {
    let cutoff = policy
        .cutoff(pool, tenant, now)
        .await
        .context(PolicySnafu)?;
    Ok(retention::purge(pool, tenant, cutoff, now, mode, stopping).await?)
}

/// The task `serve` runs on each replica: the purge, first [`FIRST_PURGE_AFTER`] after it
/// starts, then every [`PURGE_EVERY`], until the server drains, which also stops a run before
/// its next batch. It logs each organization it deleted from, and each failure; an
/// organization that keeps everything, or had nothing to delete, logs nothing.
pub async fn purge_task(state: AppState, policy: Arc<dyn RetentionPolicy>) {
    let mut wait = FIRST_PURGE_AFTER;
    loop {
        if !sleep_unless_draining(&state, wait).await {
            return;
        }
        wait = PURGE_EVERY;
        let now = state.clock.now();
        let draining = || state.draining.is_draining();
        match purge_all(&state.pool, policy.as_ref(), now, Mode::Delete, &draining).await {
            Ok(purges) => {
                for purge in purges {
                    log_purge(&state, &purge);
                }
            }
            Err(error) => state.log.error(
                "The retention purge couldn't run",
                fields([(
                    "error",
                    snafu::Report::from_error(&error).to_string().into(),
                )]),
            ),
        }
    }
}

/// Sleeps for `wait`, a second at a time, so the task ends promptly once the server drains.
/// `false` if it began draining.
async fn sleep_unless_draining(state: &AppState, wait: Duration) -> bool {
    let step = Duration::from_secs(1);
    let mut slept = Duration::ZERO;
    while slept < wait {
        if state.draining.is_draining() {
            return false;
        }
        tokio::time::sleep(step).await;
        slept += step;
    }
    !state.draining.is_draining()
}

/// Logs one organization's purge, if it deleted anything or failed.
fn log_purge(state: &AppState, purge: &TenantPurge) {
    match &purge.outcome {
        Ok(Some(done)) if done.purged != Purged::default() => state.log.lifecycle(
            "The retention purge deleted spend",
            fields([
                ("tenant", purge.tenant.as_str().into()),
                ("cutoff", done.cutoff.get().into()),
                ("reservations", done.purged.reservations.into()),
                ("lines", done.purged.lines.into()),
                ("charges", done.purged.charges.into()),
                ("spend_rows", done.purged.spend_rows.into()),
                ("denials", done.purged.denials.into()),
            ]),
        ),
        Ok(_) => {}
        Err(error) => state.log.error(
            "The retention purge failed for an organization",
            fields([
                ("tenant", purge.tenant.as_str().into()),
                ("error", snafu::Report::from_error(error).to_string().into()),
            ]),
        ),
    }
}

/// What `purge-spend` prints: a header, then a line for each organization, tab-separated: its
/// id, the cutoff, where its kept spend starts, and what was deleted (or would be):
/// reservations, lines, charges, spend rows, and denials. One that keeps everything shows
/// `forever` for its cutoff, and dashes; one that failed shows its error.
pub fn purge_table(purges: &[TenantPurge]) -> String {
    let header = table_row(&[
        "id",
        "cutoff",
        "kept since",
        "reservations",
        "lines",
        "charges",
        "spend rows",
        "denials",
    ]);
    let lines = purges.iter().map(|purge| {
        let id = purge.tenant.as_str();
        match &purge.outcome {
            Ok(None) => table_row(&[id, "forever", "-", "-", "-", "-", "-", "-"]),
            Ok(Some(done)) => table_row(&[
                id,
                &done.cutoff.get().to_string(),
                &done
                    .kept_since
                    .map_or_else(|| "-".to_owned(), |at| at.get().to_string()),
                &done.purged.reservations.to_string(),
                &done.purged.lines.to_string(),
                &done.purged.charges.to_string(),
                &done.purged.spend_rows.to_string(),
                &done.purged.denials.to_string(),
            ]),
            Err(error) => table_row(&[id, &format!("ERROR: {}", ErrorCause::of(error).0)]),
        }
    });
    std::iter::once(header).chain(lines).collect()
}
