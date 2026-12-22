//! What the GitHub App records of each job, across organizations, and the worker's claims on
//! them (DESIGN.md, "GitHub Actions"). A webhook's delivery merges its facts into the job's or
//! run's row and makes the job due; each replica's worker claims one due job at a time under a
//! lease, takes one step, and writes what came of it, guarded by the lease and by the job's
//! version, so a delivery that lands during a step leaves the job due again. Nothing here calls
//! GitHub or reserves: the server does both, as the connection's key, through the tenant
//! runner.
//!
//! Every statement is one round trip that commits alone, as the outbox's are; none spans two
//! organizations' rows but the claim, which reads one job.

use snafu::{ResultExt, Snafu};
use sqlx::PgPool;
use sqlx::types::Json;
use tidegate_domain::github_app::{Completion, JobFacts, Outcome, RunFacts, Skip, minutes};
use tidegate_domain::ids::{AppId, EnvironmentId, KeyHash, MeterId, TenantId};
use tidegate_domain::model::{GitHubSettings, ReserveRequest};
use tidegate_domain::num::{GitHubId, Timestamp};

/// How long a claimed job is held from the other replicas: a minute, in milliseconds. A step is
/// at most a few of GitHub's calls and the tenant's, each bounded far below it.
pub const LEASE_MS: i64 = 60_000;

/// How long a job or run with nothing due is kept after its last delivery: a week.
pub const KEPT_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// How long a job's durations are kept after its last run: 90 days.
pub const DURATIONS_KEPT_MS: i64 = 90 * 24 * 60 * 60 * 1000;

/// How many rows the cleaner deletes in each statement.
const CLEAN_BATCH: i64 = 1_000;

/// Why the App's rows couldn't be read or written: a 500 for a delivery, which GitHub shows as
/// failed, or a failed turn for the worker or cleaner, which tries again on its next.
#[derive(Debug, Snafu)]
pub enum GitHubStoreError {
    /// A statement failed.
    #[snafu(display("the GitHub App's rows failed while {doing}"))]
    Statement {
        /// What it was doing, such as `claiming a job`.
        doing: &'static str,
        /// The failure.
        source: sqlx::Error,
    },
    /// A row broke one of today's value rules.
    #[snafu(display("the GitHub App read {what} that breaks a value rule: {message}"))]
    InvalidRow {
        /// What was read.
        what: &'static str,
        /// The rule it broke.
        message: String,
    },
}

fn invalid<E: std::fmt::Display>(what: &'static str) -> impl FnOnce(E) -> GitHubStoreError {
    move |error| GitHubStoreError::InvalidRow {
        what,
        message: error.to_string(),
    }
}

/// What a delivery did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recorded {
    /// Its installation isn't connected to an organization, so nothing was recorded.
    NotConnected,
    /// It told nothing new.
    Unchanged,
    /// It changed a job, which is now due for the worker.
    Due,
}

/// Records a job's delivery: its row made, or its completion merged in (once: a completion
/// already there stays), and then due, with every try ahead of it, whatever a step before it
/// spent. A completion of a job that ran also pushes its minutes onto its durations, in the same
/// statement, whoever reserved it.
pub async fn record_job(
    pool: &PgPool,
    facts: &JobFacts,
    now: Timestamp,
) -> Result<Recorded, GitHubStoreError> {
    let timed = facts.completion.map_or(0, minutes);
    let labels = serde_json::to_value(&facts.labels).unwrap_or_default();
    let row = sqlx::query!(
        r#"WITH installation AS (
             SELECT tenant_id, id FROM github_installations WHERE id = $1
           ), job AS (
             INSERT INTO github_jobs
               (tenant_id, installation_id, id, run_id, run_attempt, repository, public_repo,
                workflow_name, name, branch, labels, started_at, completed_at, ran, due_at,
                seen_at, default_branch)
             SELECT tenant_id, id, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $14,
                    $16
             FROM installation
             ON CONFLICT (tenant_id, id) DO UPDATE SET
               started_at = EXCLUDED.started_at,
               completed_at = EXCLUDED.completed_at,
               ran = EXCLUDED.ran,
               version = github_jobs.version + 1,
               due_at = EXCLUDED.due_at,
               tries = 0,
               seen_at = EXCLUDED.seen_at
             WHERE github_jobs.completed_at IS NULL AND EXCLUDED.completed_at IS NOT NULL
             RETURNING tenant_id, installation_id
           ), timed AS (
             INSERT INTO github_durations
               (tenant_id, installation_id, repository, workflow_name, job, minutes, updated_at)
             SELECT tenant_id, installation_id, $5, $7, $8, ARRAY[$15::bigint], $14 FROM job
             WHERE $15::bigint > 0
             ON CONFLICT (tenant_id, installation_id, repository, workflow_name, job)
             DO UPDATE SET minutes = (ARRAY[$15::bigint] || github_durations.minutes)[1:10],
                           updated_at = EXCLUDED.updated_at
           )
           SELECT EXISTS (SELECT FROM installation) AS "connected!",
                  EXISTS (SELECT FROM job) AS "changed!""#,
        facts.installation.as_i64(),
        facts.job.as_i64(),
        facts.run.as_i64(),
        facts.attempt,
        facts.repository,
        facts.public,
        facts.workflow_name,
        facts.name,
        facts.branch,
        labels,
        facts.completion.map(|c| c.started_at.get()),
        facts.completion.map(|c| c.completed_at.get()),
        facts.completion.map(|c| c.ran),
        now.get(),
        i64::try_from(timed).unwrap_or(i64::MAX),
        facts.default_branch,
    )
    .fetch_one(pool)
    .await
    .context(StatementSnafu {
        doing: "recording a job",
    })?;
    Ok(match (row.connected, row.changed) {
        (false, _) => Recorded::NotConnected,
        (true, false) => Recorded::Unchanged,
        (true, true) => Recorded::Due,
    })
}

/// Records a workflow run's facts, from its delivery or GitHub's API. A run's facts don't change,
/// so a second delivery only marks it seen.
pub async fn record_run(
    pool: &PgPool,
    installation: GitHubId,
    facts: &RunFacts,
    now: Timestamp,
) -> Result<Recorded, GitHubStoreError> {
    let row = sqlx::query!(
        r#"WITH installation AS (
             SELECT tenant_id, id FROM github_installations WHERE id = $1
           ), run AS (
             INSERT INTO github_runs (tenant_id, installation_id, id, workflow, event, actor, seen_at)
             SELECT tenant_id, id, $2, $3, $4, $5, $6 FROM installation
             ON CONFLICT (tenant_id, id) DO UPDATE SET seen_at = EXCLUDED.seen_at
             RETURNING id
           )
           SELECT EXISTS (SELECT FROM installation) AS "connected!""#,
        installation.as_i64(),
        facts.run.as_i64(),
        facts.workflow,
        facts.event,
        facts.actor,
        now.get(),
    )
    .fetch_one(pool)
    .await
    .context(StatementSnafu {
        doing: "recording a run",
    })?;
    Ok(if row.connected {
        Recorded::Unchanged
    } else {
        Recorded::NotConnected
    })
}

/// Marks an installation's connection uninstalled, once.
pub async fn record_uninstalled(
    pool: &PgPool,
    installation: GitHubId,
    now: Timestamp,
) -> Result<(), GitHubStoreError> {
    sqlx::query!(
        "UPDATE github_installations SET uninstalled_at = $2
         WHERE id = $1 AND uninstalled_at IS NULL",
        installation.as_i64(),
        now.get(),
    )
    .execute(pool)
    .await
    .context(StatementSnafu {
        doing: "recording an uninstallation",
    })?;
    Ok(())
}

/// A job the worker claimed: its facts, and where it stands.
#[derive(Clone, Debug)]
pub struct Claimed {
    /// Its organization.
    pub tenant: TenantId,
    /// The installation it came through.
    pub installation: GitHubId,
    /// The job.
    pub job: GitHubId,
    /// Its run.
    pub run: GitHubId,
    /// Its repository.
    pub repository: String,
    /// Whether the repository is public.
    pub public: bool,
    /// Its workflow's name.
    pub workflow_name: String,
    /// Its name.
    pub name: String,
    /// Its head branch.
    pub branch: Option<String>,
    /// Its repository's default branch.
    pub default_branch: Option<String>,
    /// Its runner labels.
    pub labels: Vec<String>,
    /// How it ended, if it has.
    pub completion: Option<Completion>,
    /// Its version when claimed.
    pub version: i64,
    /// Its planned reservation.
    pub plan: Option<ReserveRequest>,
    /// What came of it.
    pub outcome: Option<Outcome>,
    /// When GitHub answered its run's cancellation, once it has.
    pub cancelled_at: Option<Timestamp>,
    /// Whether GitHub has accepted its run's cancellation by force.
    pub force_cancelled: bool,
    /// Whether its minutes are counted.
    pub settled: bool,
    /// How many times its steps have failed since one last succeeded.
    pub tries: i32,
    /// The claim's lease, which its write must still hold.
    pub lease: String,
}

/// Claims the job due longest, if any is due and not leased, under `lease` for [`LEASE_MS`].
pub async fn claim(
    pool: &PgPool,
    now: Timestamp,
    lease: &str,
) -> Result<Option<Claimed>, GitHubStoreError> {
    let row = sqlx::query!(
        r#"WITH next AS (
             SELECT tenant_id, id FROM github_jobs
             WHERE due_at <= $1 AND (leased_until IS NULL OR leased_until <= $1)
             ORDER BY due_at LIMIT 1
             FOR UPDATE SKIP LOCKED
           )
           UPDATE github_jobs j SET lease = $2, leased_until = $1 + $3::bigint
           FROM next WHERE j.tenant_id = next.tenant_id AND j.id = next.id
           RETURNING j.tenant_id, j.installation_id, j.id, j.run_id, j.repository, j.public_repo,
                     j.workflow_name, j.name, j.branch, j.labels, j.started_at, j.completed_at,
                     j.ran, j.version, j.plan, j.outcome, j.cancelled_at, j.force_cancelled,
                     j.settled, j.tries, j.default_branch"#,
        now.get(),
        lease,
        LEASE_MS,
    )
    .fetch_optional(pool)
    .await
    .context(StatementSnafu {
        doing: "claiming a job",
    })?;
    let Some(row) = row else {
        return Ok(None);
    };
    let completion = match (row.started_at, row.completed_at, row.ran) {
        (Some(started_at), Some(completed_at), Some(ran)) => Some(Completion {
            started_at: Timestamp::try_from(started_at).map_err(invalid("a job's start"))?,
            completed_at: Timestamp::try_from(completed_at)
                .map_err(invalid("a job's completion"))?,
            ran,
        }),
        _ => None,
    };
    Ok(Some(Claimed {
        tenant: TenantId::parse(&row.tenant_id).map_err(invalid("an organization's id"))?,
        installation: GitHubId::try_from(row.installation_id)
            .map_err(invalid("an installation's id"))?,
        job: GitHubId::try_from(row.id).map_err(invalid("a job's id"))?,
        run: GitHubId::try_from(row.run_id).map_err(invalid("a run's id"))?,
        repository: row.repository,
        public: row.public_repo,
        workflow_name: row.workflow_name,
        name: row.name,
        branch: row.branch,
        default_branch: row.default_branch,
        labels: serde_json::from_value(row.labels).map_err(invalid("a job's labels"))?,
        completion,
        version: row.version,
        plan: row
            .plan
            .map(serde_json::from_value)
            .transpose()
            .map_err(invalid("a job's plan"))?,
        outcome: row
            .outcome
            .map(|text| {
                Outcome::parse(&text).ok_or_else(|| GitHubStoreError::InvalidRow {
                    what: "a job's outcome",
                    message: format!("{text:?} is not an outcome"),
                })
            })
            .transpose()?,
        cancelled_at: row
            .cancelled_at
            .map(Timestamp::try_from)
            .transpose()
            .map_err(invalid("a cancellation's time"))?,
        force_cancelled: row.force_cancelled,
        settled: row.settled,
        tries: row.tries,
        lease: lease.to_owned(),
    }))
}

/// What a claimed job's step needs beside its row: its connection's settings and key, its run's
/// facts if they have come, and its recent runs' minutes, newest first.
#[derive(Clone, Debug)]
pub struct Context {
    /// How its connection meters.
    pub settings: GitHubSettings,
    /// The key its connection spends through, by its hash.
    pub key: KeyHash,
    /// That key's app, if it has one, which its reservations are.
    pub app: Option<AppId>,
    /// That key's environment, which its reservations are in.
    pub environment: EnvironmentId,
    /// Its run's facts, once a delivery or GitHub's API brought them.
    pub run: Option<RunFacts>,
    /// Its last runs' minutes, newest first.
    pub recent: Vec<i64>,
}

/// A claimed job's context, or `None` if its connection is gone (disconnected while it was
/// claimed, which deletes the job too).
pub async fn context(pool: &PgPool, job: &Claimed) -> Result<Option<Context>, GitHubStoreError> {
    let row = sqlx::query!(
        r#"SELECT i.settings, k.hash, k.app_id, k.environment,
                  r.workflow AS "workflow?", r.event AS "event?", r.actor AS "actor?",
                  d.minutes AS "minutes?"
           FROM github_installations i
           JOIN api_keys k ON k.tenant_id = i.tenant_id AND k.id = i.key_id
           LEFT JOIN github_runs r ON r.tenant_id = i.tenant_id AND r.id = $3
           LEFT JOIN github_durations d
             ON d.tenant_id = i.tenant_id AND d.installation_id = i.id
             AND d.repository = $4 AND d.workflow_name = $5 AND d.job = $6
           WHERE i.tenant_id = $1 AND i.id = $2"#,
        job.tenant.as_str(),
        job.installation.as_i64(),
        job.run.as_i64(),
        job.repository,
        job.workflow_name,
        job.name,
    )
    .fetch_optional(pool)
    .await
    .context(StatementSnafu {
        doing: "reading a job's connection",
    })?;
    let Some(row) = row else {
        return Ok(None);
    };
    let run = match (row.workflow, row.event, row.actor) {
        (Some(workflow), Some(event), Some(actor)) => Some(RunFacts {
            run: job.run,
            workflow,
            event,
            actor,
        }),
        _ => None,
    };
    Ok(Some(Context {
        settings: serde_json::from_value(row.settings)
            .map_err(invalid("a GitHub connection's settings"))?,
        key: KeyHash::parse(&row.hash).map_err(invalid("a key's hash"))?,
        app: row
            .app_id
            .as_deref()
            .map(AppId::parse)
            .transpose()
            .map_err(invalid("a key's app"))?,
        environment: EnvironmentId::parse(&row.environment)
            .map_err(invalid("a key's environment"))?,
        run,
        recent: row.minutes.unwrap_or_default(),
    }))
}

/// What a step came to, to write to its job.
#[derive(Clone, Debug, Default)]
pub struct Progress {
    /// The reservation planned, and its meter.
    pub plan: Option<(ReserveRequest, MeterId)>,
    /// What came of the reservation, and why it was skipped, if it was.
    pub outcome: Option<(Outcome, Option<Skip>)>,
    /// When GitHub answered the run's cancellation, if this step asked for it.
    pub cancelled_at: Option<Timestamp>,
    /// Whether GitHub accepted the run's cancellation by force.
    pub force_cancelled: bool,
    /// Whether its minutes are counted.
    pub settled: bool,
    /// Why a step ended without doing what it was for, such as its meter being gone.
    pub note: Option<String>,
    /// When the next step is due, if one is.
    pub due: Option<Timestamp>,
}

/// Writes what a step came to, if the job's lease is still the claim's: due when its next step
/// is, or at once if a delivery changed the job meanwhile, or never if neither. Whether it was
/// written.
pub async fn finish(
    pool: &PgPool,
    job: &Claimed,
    progress: &Progress,
    now: Timestamp,
) -> Result<bool, GitHubStoreError> {
    let (plan, meter) = match &progress.plan {
        Some((plan, meter)) => (
            Some(serde_json::to_value(plan).map_err(invalid("a job's plan"))?),
            Some(meter.as_str()),
        ),
        None => (None, None),
    };
    let (outcome, reason) = match progress.outcome {
        Some((outcome, skip)) => (Some(outcome.as_str()), skip.map(Skip::as_str)),
        None => (None, None),
    };
    let written = sqlx::query_scalar!(
        "UPDATE github_jobs SET
           plan = COALESCE($4, plan),
           meter_id = COALESCE($5, meter_id),
           outcome = COALESCE($6, outcome),
           reason = COALESCE($7, reason),
           cancelled = cancelled OR $8::bigint IS NOT NULL,
           cancelled_at = COALESCE($8, cancelled_at),
           force_cancelled = force_cancelled OR $9,
           settled = settled OR $10,
           last_error = $11,
           tries = 0,
           lease = NULL,
           leased_until = NULL,
           due_at = CASE WHEN version <> $3 THEN $12::bigint ELSE $13 END
         WHERE tenant_id = $1 AND id = $2 AND lease = $14
         RETURNING id",
        job.tenant.as_str(),
        job.job.as_i64(),
        job.version,
        plan.map(Json) as _,
        meter,
        outcome,
        reason,
        progress.cancelled_at.map(Timestamp::get),
        progress.force_cancelled,
        progress.settled,
        progress.note,
        now.get(),
        progress.due.map(Timestamp::get),
        job.lease,
    )
    .fetch_optional(pool)
    .await
    .context(StatementSnafu {
        doing: "writing a job's step",
    })?;
    Ok(written.is_some())
}

/// Writes that a step failed, if the job's lease is still the claim's: due again at `retry` (or
/// at once, if a delivery changed the job meanwhile), or given up when `retry` is `None`.
pub async fn fail(
    pool: &PgPool,
    job: &Claimed,
    error: &str,
    retry: Option<Timestamp>,
    now: Timestamp,
) -> Result<bool, GitHubStoreError> {
    let written = sqlx::query_scalar!(
        "UPDATE github_jobs SET
           tries = tries + 1,
           last_error = $4,
           lease = NULL,
           leased_until = NULL,
           due_at = CASE WHEN version <> $3 THEN $5::bigint ELSE $6 END
         WHERE tenant_id = $1 AND id = $2 AND lease = $7
         RETURNING id",
        job.tenant.as_str(),
        job.job.as_i64(),
        job.version,
        error,
        now.get(),
        retry.map(Timestamp::get),
        job.lease,
    )
    .fetch_optional(pool)
    .await
    .context(StatementSnafu {
        doing: "writing a job's failure",
    })?;
    Ok(written.is_some())
}

/// What the cleaner deleted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cleaned {
    /// Jobs.
    pub jobs: u64,
    /// Runs.
    pub runs: u64,
    /// Jobs' durations.
    pub durations: u64,
}

/// Deletes jobs with nothing due and runs [`KEPT_MS`] after their last delivery, and durations
/// [`DURATIONS_KEPT_MS`] after their last run, a batch at a time.
pub async fn clean(pool: &PgPool, now: Timestamp) -> Result<Cleaned, GitHubStoreError> {
    let kept = now.get() - KEPT_MS;
    let durations_kept = now.get() - DURATIONS_KEPT_MS;
    let mut cleaned = Cleaned::default();
    loop {
        let deleted = sqlx::query!(
            "DELETE FROM github_jobs WHERE (tenant_id, id) IN (
               SELECT tenant_id, id FROM github_jobs
               WHERE seen_at < $1 AND due_at IS NULL LIMIT $2
             )",
            kept,
            CLEAN_BATCH,
        )
        .execute(pool)
        .await
        .context(StatementSnafu {
            doing: "deleting old jobs",
        })?
        .rows_affected();
        cleaned.jobs += deleted;
        if deleted < CLEAN_BATCH.unsigned_abs() {
            break;
        }
    }
    loop {
        let deleted = sqlx::query!(
            "DELETE FROM github_runs WHERE (tenant_id, id) IN (
               SELECT tenant_id, id FROM github_runs WHERE seen_at < $1 LIMIT $2
             )",
            kept,
            CLEAN_BATCH,
        )
        .execute(pool)
        .await
        .context(StatementSnafu {
            doing: "deleting old runs",
        })?
        .rows_affected();
        cleaned.runs += deleted;
        if deleted < CLEAN_BATCH.unsigned_abs() {
            break;
        }
    }
    loop {
        let deleted = sqlx::query!(
            "DELETE FROM github_durations
             WHERE (tenant_id, installation_id, repository, workflow_name, job) IN (
               SELECT tenant_id, installation_id, repository, workflow_name, job
               FROM github_durations WHERE updated_at < $1 LIMIT $2
             )",
            durations_kept,
            CLEAN_BATCH,
        )
        .execute(pool)
        .await
        .context(StatementSnafu {
            doing: "deleting old durations",
        })?
        .rows_affected();
        cleaned.durations += deleted;
        if deleted < CLEAN_BATCH.unsigned_abs() {
            break;
        }
    }
    Ok(cleaned)
}
