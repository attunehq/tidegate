//! What a run measures besides latency: the CPU the server and Postgres spent, from their
//! containers' cgroups, and, from Postgres itself, its commits, the WAL it wrote, and what each
//! statement cost (`pg_stat_statements`, reset as the measurement starts).

use std::path::{Path, PathBuf};
use std::time::Duration;

use eyre::{WrapErr, eyre};
use serde::Serialize;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

/// A `name=path` argument.
pub fn parse_named(text: &str) -> Result<(String, PathBuf), String> {
    let (name, path) = text
        .split_once('=')
        .ok_or_else(|| format!("expected name=path, not {text}"))?;
    Ok((name.to_owned(), PathBuf::from(path)))
}

/// A connection to Postgres for measuring, with `pg_stat_statements` ready.
pub async fn database(url: &str) -> eyre::Result<PgPool> {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(10))
        .connect(url)
        .await
        .wrap_err("connecting to Postgres to measure it")?;
    sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .execute(&pool)
        .await
        .wrap_err("pg_stat_statements must be in shared_preload_libraries")?;
    Ok(pool)
}

/// The counters at one moment.
pub struct Snapshot {
    /// Each cgroup's CPU so far, in microseconds, by name.
    cpu: Vec<(String, u64)>,
    /// Postgres's commits and WAL bytes so far.
    database: Option<(i64, i64)>,
}

/// Resets Postgres's statement statistics, so what they hold at the end is the run's.
pub async fn reset_statements(pool: &PgPool) -> eyre::Result<()> {
    sqlx::query("SELECT pg_stat_statements_reset()")
        .execute(pool)
        .await?;
    Ok(())
}

/// Reads every counter.
pub async fn snapshot(
    cpu: &[(String, PathBuf)],
    database: Option<&PgPool>,
) -> eyre::Result<Snapshot> {
    let cpu = cpu
        .iter()
        .map(|(name, path)| Ok((name.clone(), usage_usec(path)?)))
        .collect::<eyre::Result<Vec<_>>>()?;
    let database = match database {
        Some(pool) => {
            let counters: (i64, i64) = sqlx::query_as(
                "SELECT (SELECT xact_commit FROM pg_stat_database
                         WHERE datname = current_database()),
                        (SELECT wal_bytes::bigint FROM pg_stat_wal)",
            )
            .fetch_one(pool)
            .await?;
            Some(counters)
        }
        None => None,
    };
    Ok(Snapshot { cpu, database })
}

/// A cgroup's CPU so far, in microseconds: `usage_usec` in its `cpu.stat`.
fn usage_usec(path: &Path) -> eyre::Result<u64> {
    let stat =
        std::fs::read_to_string(path).wrap_err_with(|| format!("reading {}", path.display()))?;
    stat.lines()
        .find_map(|line| line.strip_prefix("usage_usec "))
        .ok_or_else(|| eyre!("{} has no usage_usec", path.display()))?
        .trim()
        .parse()
        .wrap_err("usage_usec is a number")
}

/// One statement's cost over the run: executing it, and planning it (with
/// `pg_stat_statements.track_planning` on; otherwise 0), in milliseconds, and the buffers it
/// found in Postgres's cache and those it read from outside it.
#[derive(Serialize, sqlx::FromRow)]
pub struct Statement {
    pub query: String,
    pub calls: i64,
    pub total_ms: f64,
    pub mean_ms: f64,
    pub plans: i64,
    pub mean_plan_ms: f64,
    pub rows: i64,
    pub shared_hit: i64,
    pub shared_read: i64,
}

/// The statements that took Postgres longest over the run, the measuring's own left out.
pub async fn statements(pool: &PgPool) -> eyre::Result<Vec<Statement>> {
    Ok(sqlx::query_as(
        "SELECT regexp_replace(query, '\\s+', ' ', 'g') AS query, calls,
                total_exec_time + total_plan_time AS total_ms, mean_exec_time AS mean_ms, plans,
                mean_plan_time AS mean_plan_ms, rows, shared_blks_hit AS shared_hit,
                shared_blks_read AS shared_read
         FROM pg_stat_statements
         WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database())
           AND query NOT LIKE '%pg_stat%'
         ORDER BY total_exec_time + total_plan_time DESC
         LIMIT 20",
    )
    .fetch_all(pool)
    .await?)
}

/// What the counters moved by over a run of `requests` in `seconds`.
#[derive(Serialize)]
pub struct Measured {
    /// Each cgroup's CPU: milliseconds per request, and cores busy on average.
    cpu: Vec<Cpu>,
    /// Postgres's transactions per request, read-only ones and single statements included.
    #[serde(skip_serializing_if = "Option::is_none")]
    transactions_per_request: Option<f64>,
    /// Postgres's WAL per request, in bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    wal_bytes_per_request: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    statements: Vec<Statement>,
}

#[derive(Serialize)]
struct Cpu {
    name: String,
    ms_per_request: f64,
    cores: f64,
}

#[expect(clippy::cast_precision_loss, reason = "counters far below 2^52")]
pub fn compare(
    before: &Snapshot,
    after: &Snapshot,
    requests: u64,
    seconds: u64,
    statements: Vec<Statement>,
) -> Measured {
    let requests = requests.max(1) as f64;
    let cpu = before
        .cpu
        .iter()
        .zip(&after.cpu)
        .map(|((name, start), (_, end))| {
            let micros = end.saturating_sub(*start) as f64;
            Cpu {
                name: name.clone(),
                ms_per_request: micros / 1000.0 / requests,
                cores: micros / 1_000_000.0 / seconds.max(1) as f64,
            }
        })
        .collect();
    let moved = match (before.database, after.database) {
        (Some((commits, wal)), Some((commits_after, wal_after))) => Some((
            (commits_after - commits) as f64 / requests,
            (wal_after - wal) as f64 / requests,
        )),
        _ => None,
    };
    Measured {
        cpu,
        transactions_per_request: moved.map(|(commits, _)| commits),
        wal_bytes_per_request: moved.map(|(_, wal)| wal),
        statements,
    }
}

pub fn print(measured: &Measured) {
    for cpu in &measured.cpu {
        println!(
            "  cpu {:<9} {:>6.3} ms/request  {:>5.2} cores",
            cpu.name, cpu.ms_per_request, cpu.cores
        );
    }
    if let (Some(transactions), Some(wal)) = (
        measured.transactions_per_request,
        measured.wal_bytes_per_request,
    ) {
        println!("  postgres  {transactions:.2} transactions/request  {wal:.0} WAL bytes/request");
    }
    for statement in measured.statements.iter().take(10) {
        let query: String = statement.query.chars().take(80).collect();
        println!(
            "    {:>8} calls  {:>7.3} ms exec  {:>6} plans  {:>6.3} ms plan  {:>7.0} ms total  {query}",
            statement.calls,
            statement.mean_ms,
            statement.plans,
            statement.mean_plan_ms,
            statement.total_ms
        );
    }
}
