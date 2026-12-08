//! The connection pool, and which of its failures mean the database is out of reach.

use std::error::Error;
use std::str::FromStr;
use std::time::Duration;

use snafu::{ResultExt, Snafu};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

pub use tidegate_domain::config::DatabaseConfig;

/// How long an unused connection stays open: long enough that traffic in bursts, minutes apart,
/// finds its connections still open. A fresh connection pays for TCP, TLS, and authentication
/// before its call, and then for preparing each statement it hasn't run yet, a round trip each,
/// some of them while the call holds the rows it writes. Postgres holds at most the pool's size of idle connections per replica either way.
const IDLE_TIMEOUT: Duration = Duration::from_mins(10);

/// How many prepared statements each connection keeps: more than the store has (about 90, and
/// the spend report's few shapes), so none is ever evicted. sqlx's default is 100; an evicted
/// statement costs a round trip to close it, and preparing it again can land while a call holds
/// the rows it writes.
const STATEMENT_CACHE: usize = 256;

/// How long a connection lives before the pool replaces it: sqlx's default, kept explicitly, so
/// a long-lived process picks up server-side changes such as a rotated certificate.
const MAX_LIFETIME: Duration = Duration::from_mins(30);

/// The name each of this build's connections gives Postgres: `tidegate-` and the schema version
/// it needs, so a migration that the builds before it must not outlive can refuse to run while
/// one is connected, as schema 6 refuses while a session named `tidegate` (every build before it)
/// is.
pub const APPLICATION_NAME: &str = "tidegate-22";

/// Why the pool couldn't be made.
#[derive(Debug, Snafu)]
pub enum ConnectError {
    /// `DATABASE_URL` isn't a URL sqlx can connect with.
    #[snafu(display("DATABASE_URL is not a Postgres connection URL"))]
    ParseUrl {
        /// What sqlx made of it.
        source: sqlx::Error,
    },
}

/// The pool, connecting lazily: no connection is made until the first query, so the server
/// starts, and answers `/health`, while the database is unreachable. Every connection sets
/// `application_name` to [`APPLICATION_NAME`] and, as startup
/// options, `lock_timeout`, `statement_timeout`, and `idle_in_transaction_session_timeout` to
/// the configured timeout; acquiring a connection times out after it too. `sslrootcert` (or
/// `PGSSLROOTCERT`) is honored, for RDS's CA bundle.
pub fn connect(config: &DatabaseConfig) -> Result<PgPool, ConnectError> {
    // Parsing the URL starts from libpq's environment defaults, so `PGSSLROOTCERT` applies
    // unless the URL names its own `sslrootcert`. Every certificate in the file is trusted,
    // which RDS's global bundle needs.
    let options = PgConnectOptions::from_str(&config.url).context(ParseUrlSnafu)?;
    let timeout_ms = config.timeout.as_millis();
    // Startup options, not `SET`s after connecting: they hold from the connection's first
    // statement, with no extra round trip. A transaction-mode pooler in front of Postgres would
    // refuse them; Tidegate connects to Postgres directly.
    let options = options
        .application_name(APPLICATION_NAME)
        .statement_cache_capacity(STATEMENT_CACHE)
        .options([
            ("lock_timeout", timeout_ms),
            ("statement_timeout", timeout_ms),
            // A transaction left open, as by a process that stopped mid-call, gives up the rows
            // it holds.
            ("idle_in_transaction_session_timeout", timeout_ms),
        ]);
    let pool = PgPoolOptions::new()
        .max_connections(config.pool_size)
        .min_connections(0)
        // A bounded wait turns an exhausted pool or an unreachable database into a failed call
        // instead of a hung one.
        .acquire_timeout(config.timeout)
        .idle_timeout(IDLE_TIMEOUT)
        .max_lifetime(MAX_LIFETIME)
        // No ping before each use. It cost every call a round trip (a reservation makes five of
        // its own), and it couldn't make a connection safe to use: one alive at the ping can die
        // before the call's next statement, so a call must already survive a dead connection.
        // It does: a call that fails closes its connection rather than return it (`Held` in
        // `tenants.rs`; sqlx's own pool tests one on its way back), and the server answers a
        // failure of the connection or the pool with a 503 and `Retry-After: 1`
        // ([`lost_connection`]), which a client retries, as every reservation and settlement
        // carries its id. When Postgres restarts or fails over, as RDS does when it is patched,
        // each idle connection then fails one call, and the next gets a new one.
        .test_before_acquire(false)
        .connect_lazy_with(options);
    Ok(pool)
}

/// Whether `error`, or any error in its chain of causes, is the database's connection failing
/// rather than a statement: no connection could be had from the pool in time, or the pool is
/// closed; the connection's I/O or TLS failed, or its background worker stopped; or Postgres
/// ended the connection or refused it: a connection exception (SQLSTATE class `08`), an
/// administrator's or a crash's shutdown, or a server still starting or recovering (`57P01` to
/// `57P03`), or one with no connection to spare (`53300`). A call that failed so changed nothing
/// it didn't commit, and may succeed if tried again a moment later, on another connection, as
/// when Postgres fails over; the server answers it with a 503. Constraint violations, timeouts,
/// and every other error of a statement are not this.
pub fn lost_connection(error: &(dyn Error + 'static)) -> bool {
    let mut next = Some(error);
    while let Some(error) = next {
        if let Some(error) = error.downcast_ref::<sqlx::Error>()
            && is_connection_failure(error)
        {
            return true;
        }
        next = error.source();
    }
    false
}

/// Whether one of sqlx's errors is the connection's, as [`lost_connection`] says.
fn is_connection_failure(error: &sqlx::Error) -> bool {
    if let sqlx::Error::Database(database) = error {
        return database.code().is_some_and(|code| {
            code.starts_with("08") || matches!(&*code, "57P01" | "57P02" | "57P03" | "53300")
        });
    }
    matches!(
        error,
        sqlx::Error::Io(_)
            | sqlx::Error::Tls(_)
            | sqlx::Error::PoolTimedOut
            | sqlx::Error::PoolClosed
            | sqlx::Error::WorkerCrashed
    )
}
