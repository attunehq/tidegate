//! What the tests share: decoding and encoding JSON as the server does, and a fresh database per
//! test on the shared Postgres server.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::str::FromStr;
use std::time::Duration;

use rand::RngExt;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use sha2::{Digest, Sha256};

use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, ConnectOptions, Connection, PgConnection, PgPool};
use tidegate_domain::access::{Caller, SignedIn};
use tidegate_domain::defaults::{default_meters, default_prices};
use tidegate_domain::ids::PersonId;
use tidegate_domain::maps::{MAX_FILTER_VALUES, MAX_LABELS};
use tidegate_domain::model::SignInProvider;
use tidegate_domain::num::Timestamp;
use tidegate_store::migrations::TIDEGATE;
use tidegate_store::pool::{self, DatabaseConfig};

/// `person`, as a caller signed in to the pages with Google, by a session made at the epoch
/// that recorded no email or managing domain.
pub fn session_caller(person: PersonId) -> Caller {
    Caller::Person {
        person,
        signed_in: SignedIn::Session {
            created_at: Timestamp::try_from(0).expect("the epoch is a time"),
            provider: Some(SignInProvider::Google),
            email: None,
            hosted_domain: None,
        },
    }
}

/// `price`, a price as setting it answers, as listing prices shows it: one of the organization's
/// own, not a list price.
pub fn own_price(price: &serde_json::Value) -> serde_json::Value {
    let mut listed = price.clone();
    listed["listPrice"] = serde_json::Value::Bool(false);
    listed
}

/// The largest filter a spend query may carry, whose every value is as long as its rule allows, in
/// four-byte characters where it allows them.
pub fn largest_spend_filter() -> serde_json::Value {
    let values = |value: fn(usize) -> String| (0..MAX_FILTER_VALUES).map(value).collect::<Vec<_>>();
    let labels: BTreeMap<_, _> = (0..MAX_LABELS)
        .map(|key| (format!("{key:k>64}"), values(|n| wide(n, 256))))
        .collect();
    json!({
        "apps": values(|n| format!("{n:a>128}")),
        "environments": values(|n| format!("{n:e>32}")),
        "vendors": values(|n| wide(n, 64)),
        "meters": values(|n| format!("{n:m>128}")),
        "labels": labels,
    })
}

/// The `n`th of some distinct texts of `length` characters, most of them of four bytes.
pub fn wide(n: usize, length: usize) -> String {
    format!("{n:\u{1f980}>length$}")
}

/// Decodes `json` as `T`, with the error as the server words a bad body: the path to the bad
/// value, then what is wrong with it.
pub fn decode<T: DeserializeOwned>(json: &str) -> Result<T, String> {
    let deserializer = &mut serde_json::Deserializer::from_str(json);
    serde_path_to_error::deserialize(deserializer).map_err(|error| {
        let path = error.path().to_string();
        format!("{path}: {}", error.into_inner())
    })
}

/// Decodes `json` as `T`, failing the test if it is refused.
pub fn accept<T: DeserializeOwned>(json: &str) -> T {
    match decode(json) {
        Ok(value) => value,
        Err(message) => panic!("expected {json} to decode, but it was refused: {message}"),
    }
}

/// The message `json` is refused with, failing the test if it decodes.
pub fn refuse<T: DeserializeOwned + Debug>(json: &str) -> String {
    match decode::<T>(json) {
        Ok(value) => panic!("expected {json} to be refused, but it decoded as {value:?}"),
        Err(message) => message,
    }
}

/// Asserts that `json` is refused, with a message holding every one of `parts`.
pub fn refuse_with<T: DeserializeOwned + Debug>(json: &str, parts: &[&str]) {
    let message = refuse::<T>(json);
    for part in parts {
        assert!(
            message.contains(part),
            "expected the refusal of {json} to mention {part:?}, but it said: {message}"
        );
    }
}

/// The JSON text of `value`, as the server sends it.
pub fn encode<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("every wire type encodes")
}

/// The shared Postgres server's URL: `DATABASE_URL`.
#[expect(
    clippy::disallowed_methods,
    reason = "the tests find the shared database server in the environment"
)]
pub fn database_url() -> String {
    std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the shared Postgres server, such as \
         postgres://tidegate:tidegate@127.0.0.1:55432/tidegate",
    )
}

/// The shared Postgres server, from [`database_url`], and a connection to it to create and drop
/// databases with.
async fn server() -> (PgConnectOptions, PgConnection) {
    let server =
        PgConnectOptions::from_str(&database_url()).expect("DATABASE_URL is a Postgres URL");
    let admin = server
        .connect()
        .await
        .expect("the shared Postgres server accepts connections");
    (server, admin)
}

/// Every test takes this advisory lock to find or make the template, so one makes it and the rest
/// wait, then find it made.
const TEMPLATE_LOCK: i64 = 0x7469_6465_6761_7465;

/// The template [`TestDatabase::new`] copies: a database Tidegate's migrations made, with the
/// default meters and list prices `tidegate migrate` writes after them, named for the migrations'
/// text and those defaults, so a change to either makes a template of its own. Made once per
/// Postgres server and set of migrations, by whichever test gets there first; `IS_TEMPLATE`
/// marks it finished, so one a killed run left half migrated is made again. Templates of other
/// migrations are dropped then, so no more than one is kept. Nothing connects to it once it is
/// made: Postgres copies a database only while no one else is connected to it.
async fn template(server: &PgConnectOptions, admin: &mut PgConnection) -> String {
    let mut digest = Sha256::new();
    for statements in TIDEGATE.versions {
        for statement in *statements {
            digest.update(statement.as_bytes());
            digest.update([0]);
        }
        digest.update([1]);
    }
    let meters = default_meters().expect("the default meters keep their values' rules");
    let prices = default_prices().expect("the list prices keep their values' rules");
    digest.update(format!("{meters:?}{prices:?}").as_bytes());
    let prefix: [u8; 8] = digest.finalize()[..8]
        .try_into()
        .expect("a SHA-256 digest is longer than 8 bytes");
    let name = format!("tidegate_template_{:016x}", u64::from_be_bytes(prefix));
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(TEMPLATE_LOCK)
        .execute(&mut *admin)
        .await
        .expect("the template's lock is taken");
    let made: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM pg_database WHERE datname = $1 AND datistemplate)",
    )
    .bind(&name)
    .fetch_one(&mut *admin)
    .await
    .expect("the server lists its databases");
    if !made {
        let others: Vec<String> = sqlx::query_scalar(
            "SELECT datname FROM pg_database WHERE datname LIKE 'tidegate_template_%'",
        )
        .fetch_all(&mut *admin)
        .await
        .expect("the server lists its databases");
        // The names are this function's, made of hex digits, so they are safe to put in the
        // statements. This one, if it is here, is one a killed run left half migrated.
        for other in others {
            // Each its own statement: Postgres drops a database only outside a transaction, and
            // statements sent together share one.
            sqlx::raw_sql(AssertSqlSafe(format!(
                "ALTER DATABASE \"{other}\" IS_TEMPLATE false"
            )))
            .execute(&mut *admin)
            .await
            .expect("an old template is unmarked");
            sqlx::raw_sql(AssertSqlSafe(format!(
                "DROP DATABASE \"{other}\" WITH (FORCE)"
            )))
            .execute(&mut *admin)
            .await
            .expect("an old template is dropped");
        }
        sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE \"{name}\"")))
            .execute(&mut *admin)
            .await
            .expect("the template is created");
        // The server's own pool, as the tests' databases were migrated with before.
        let pool = pool::connect(&DatabaseConfig {
            url: server.clone().database(&name).to_url_lossy().to_string(),
            pool_size: 1,
            timeout: Duration::from_secs(30),
        })
        .expect("the template's URL is a Postgres URL");
        tidegate_store::migrations::migrate(&pool)
            .await
            .expect("the migrations apply to a fresh database");
        tidegate_store::defaults::write_defaults(
            &pool,
            &meters,
            &prices,
            Timestamp::new(0).unwrap(),
        )
        .await
        .expect("the defaults write to a fresh database");
        pool.close().await;
        sqlx::raw_sql(AssertSqlSafe(format!(
            "ALTER DATABASE \"{name}\" WITH IS_TEMPLATE true ALLOW_CONNECTIONS false"
        )))
        .execute(&mut *admin)
        .await
        .expect("the template is marked finished");
    }
    sqlx::query("SELECT pg_advisory_unlock($1)")
        .bind(TEMPLATE_LOCK)
        .execute(&mut *admin)
        .await
        .expect("the template's lock is released");
    name
}

/// A database of the test's own, created on the shared server and dropped when the test ends,
/// whether it passes or fails.
pub struct TestDatabase {
    /// A pool on the database.
    pub pool: PgPool,
    /// The database's name.
    pub name: String,
    server: PgConnectOptions,
}

impl TestDatabase {
    /// A fresh database with today's schema: a copy of the server's template (see [`template`]),
    /// which the migrations made once, so a test pays for a copy, not for every migration.
    pub async fn new() -> Self {
        let (server, mut admin) = server().await;
        let template = template(&server, &mut admin).await;
        Self::create(server, admin, Some(&template)).await
    }

    /// A fresh, empty database, for the migrations' own tests.
    pub async fn unmigrated() -> Self {
        let (server, admin) = server().await;
        Self::create(server, admin, None).await
    }

    /// Creates the test's database with `admin`, empty or as a copy of `template`, and opens a
    /// pool on it.
    async fn create(
        server: PgConnectOptions,
        mut admin: PgConnection,
        template: Option<&str>,
    ) -> Self {
        let suffix: u64 = rand::rng().random();
        let name = format!("tidegate_test_{suffix:016x}");
        // Both names are ours, made of hex digits, so they are safe to put in the statement.
        let create = match template {
            None => format!("CREATE DATABASE \"{name}\""),
            Some(template) => format!("CREATE DATABASE \"{name}\" TEMPLATE \"{template}\""),
        };
        sqlx::raw_sql(AssertSqlSafe(create))
            .execute(&mut admin)
            .await
            .expect("the test's database is created");
        admin.close().await.expect("the admin connection closes");
        // The server's own pool, so every test runs with its settings, with a timeout long
        // enough that only a stuck test meets it.
        let url = server.clone().database(&name).to_url_lossy().to_string();
        let pool = pool::connect(&DatabaseConfig {
            url,
            pool_size: 5,
            timeout: Duration::from_secs(30),
        })
        .expect("the test database's URL is a Postgres URL");
        Self { pool, name, server }
    }

    /// The database's connection URL, for a pool of a test's own, such as one with a short
    /// timeout. It names the user, password, host, port, and database, but none of
    /// `DATABASE_URL`'s startup options.
    pub fn url(&self) -> String {
        self.server
            .clone()
            .database(&self.name)
            .to_url_lossy()
            .to_string()
    }
}

impl Drop for TestDatabase {
    /// Drops the database. `Drop` can't await, and the test's runtime may be the one running
    /// it, so this runs on a thread of its own with its own runtime, and waits for it. The pool
    /// isn't closed first: its connections belong to the test's runtime, which is blocked here,
    /// so closing them would never finish. `WITH (FORCE)` ends them instead.
    fn drop(&mut self) {
        let server = self.server.clone();
        let name = self.name.clone();
        let dropped = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime starts");
            runtime.block_on(async move {
                let mut admin = server.connect().await?;
                sqlx::raw_sql(AssertSqlSafe(format!(
                    "DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"
                )))
                .execute(&mut admin)
                .await?;
                admin.close().await
            })
        })
        .join();
        match dropped {
            Ok(Ok(())) => {}
            Ok(Err(error)) => eprintln!("could not drop test database {}: {error}", self.name),
            Err(_) => eprintln!("dropping test database {} panicked", self.name),
        }
    }
}
