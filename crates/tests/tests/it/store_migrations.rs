//! The schema's migrations: applying from scratch, idempotency, concurrent runs, failure rollback
//! and retry, `abort_unless`, readiness reporting, and deployment-specific sequences.

use std::str::FromStr;

use sqlx::PgPool;
use sqlx::postgres::PgConnectOptions;
use tidegate_store::migrations::{self, Migrations, REQUIRED_VERSION, TIDEGATE};

use crate::support::TestDatabase;

const DESCRIBE: &str = include_str!("../data/schema/describe.sql");
const CURRENT_SCHEMA: &str = include_str!("../data/schema/version-23.txt");

/// Every Tidegate migration version, in order.
fn every_version() -> Vec<i32> {
    (1..=REQUIRED_VERSION).collect()
}

/// Asserts that the database's schema is `expected`, a line per column, constraint, and index,
/// naming each line that is missing or extra.
async fn assert_schema(pool: &PgPool, expected: &str) {
    let actual: Vec<String> = sqlx::query_scalar(DESCRIBE).fetch_all(pool).await.unwrap();
    let expected: Vec<&str> = expected.lines().collect();
    let missing: Vec<&&str> = expected
        .iter()
        .filter(|line| !actual.iter().any(|a| a == **line))
        .collect();
    let extra: Vec<&String> = actual
        .iter()
        .filter(|line| !expected.contains(&line.as_str()))
        .collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "the schema differs.\nmissing: {missing:#?}\nextra: {extra:#?}"
    );
    assert_eq!(actual, expected, "the schema's lines are in another order");
}

/// The versions `schema_migrations` records, in order.
async fn recorded_versions(pool: &PgPool) -> Vec<i32> {
    sqlx::query_scalar("SELECT version FROM schema_migrations ORDER BY version")
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn migrate_brings_an_empty_database_to_the_required_version() {
    let database = TestDatabase::unmigrated().await;

    let version = migrations::migrate(&database.pool).await.unwrap();

    assert_eq!(version, REQUIRED_VERSION);
    assert_eq!(recorded_versions(&database.pool).await, every_version());
    assert_schema(&database.pool, CURRENT_SCHEMA).await;
}

#[tokio::test]
async fn migrating_a_migrated_database_changes_nothing() {
    let database = TestDatabase::new().await;
    let first: Vec<(i32, String)> =
        sqlx::query_as("SELECT version, applied_at::text FROM schema_migrations ORDER BY version")
            .fetch_all(&database.pool)
            .await
            .unwrap();

    let version = migrations::migrate(&database.pool).await.unwrap();

    let second: Vec<(i32, String)> =
        sqlx::query_as("SELECT version, applied_at::text FROM schema_migrations ORDER BY version")
            .fetch_all(&database.pool)
            .await
            .unwrap();
    assert_eq!(version, REQUIRED_VERSION);
    assert_eq!(second, first, "no version was applied again");
    assert_schema(&database.pool, CURRENT_SCHEMA).await;
}

#[tokio::test]
async fn overlapping_runs_both_succeed_and_apply_each_version_once() {
    // A few rounds, since how the two runs interleave varies from one to the next.
    for _ in 0..4 {
        let database = TestDatabase::unmigrated().await;

        let (first, second) = tokio::join!(
            migrations::migrate(&database.pool),
            migrations::migrate(&database.pool)
        );

        assert_eq!(first.unwrap(), REQUIRED_VERSION);
        assert_eq!(second.unwrap(), REQUIRED_VERSION);
        assert_eq!(recorded_versions(&database.pool).await, every_version());
        assert_schema(&database.pool, CURRENT_SCHEMA).await;
    }
}

#[tokio::test]
async fn schema_version_reports_the_latest_version_applied() {
    let database = TestDatabase::unmigrated().await;
    let version = || migrations::schema_version(&database.pool);

    assert_eq!(version().await.unwrap(), 0, "no schema_migrations table");
    assert_eq!(migrations::migrate_to(&database.pool, 0).await.unwrap(), 0);
    assert_eq!(
        version().await.unwrap(),
        0,
        "an empty schema_migrations table"
    );
    assert_eq!(migrations::migrate_to(&database.pool, 2).await.unwrap(), 2);
    assert_eq!(version().await.unwrap(), 2);
    assert_eq!(
        migrations::migrate(&database.pool).await.unwrap(),
        REQUIRED_VERSION
    );
    assert_eq!(version().await.unwrap(), REQUIRED_VERSION);
}

#[tokio::test]
async fn schema_version_is_zero_when_schema_migrations_is_off_the_search_path() {
    // How the readiness checks simulate a database never migrated.
    let database = TestDatabase::new().await;
    let elsewhere = PgConnectOptions::from_str(&database.url())
        .unwrap()
        .options([("search_path", "tidegate_unmigrated")]);
    let pool = PgPool::connect_with(elsewhere).await.unwrap();

    assert_eq!(migrations::schema_version(&pool).await.unwrap(), 0);
    assert_eq!(
        migrations::schema_version(&database.pool).await.unwrap(),
        REQUIRED_VERSION
    );
    pool.close().await;
}

#[tokio::test]
async fn abort_unless_fails_its_statement_and_everything_it_wrote_unless_ok() {
    let database = TestDatabase::new().await;

    let passed: bool = sqlx::query_scalar("SELECT abort_unless(true, 'unused')")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(passed);
    for ok in [Some(false), None] {
        // A statement that writes, then fails at the guard, as a reservation's write does when
        // it runs alone: no transaction around it, so its failure is its own rollback.
        let failed = sqlx::query(
            "WITH made AS (
               INSERT INTO tenants (id, name, admins, last_change) VALUES ('org_guarded', 'G', 1, 0)
               RETURNING id
             )
             SELECT abort_unless($1 AND EXISTS (SELECT 1 FROM made), 'not whole')",
        )
        .bind(ok)
        .execute(&database.pool)
        .await
        .unwrap_err();
        let failed = failed.as_database_error().unwrap();
        assert_eq!(failed.code().as_deref(), Some("TG001"));
        assert_eq!(failed.message(), "not whole");
        let made: i64 = sqlx::query_scalar("SELECT count(*) FROM tenants WHERE id = 'org_guarded'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
        assert_eq!(made, 0, "the failed statement wrote nothing");
    }
}

#[tokio::test]
async fn a_failed_version_records_nothing_and_a_later_run_applies_it() {
    const RETRYABLE: Migrations = Migrations {
        schema: Some("retryable"),
        table: "versions",
        versions: &[
            &["CREATE TABLE retryable.items (id text PRIMARY KEY, raw text NOT NULL)"],
            &[
                "ALTER TABLE retryable.items ADD COLUMN parsed jsonb",
                "UPDATE retryable.items SET parsed = raw::jsonb",
            ],
        ],
        required: 2,
    };
    let database = TestDatabase::new().await;
    assert_eq!(RETRYABLE.migrate_to(&database.pool, 1).await.unwrap(), 1);
    sqlx::query("INSERT INTO retryable.items (id, raw) VALUES ('bad', 'not json')")
        .execute(&database.pool)
        .await
        .unwrap();

    assert!(RETRYABLE.migrate(&database.pool).await.is_err());
    assert_eq!(RETRYABLE.version(&database.pool).await.unwrap(), 1);
    // The partial DDL from version 2 rolled back with the failed UPDATE.
    let parsed_column: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns
         WHERE table_schema = 'retryable' AND table_name = 'items' AND column_name = 'parsed'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(parsed_column, 0);

    sqlx::query("DELETE FROM retryable.items WHERE id = 'bad'")
        .execute(&database.pool)
        .await
        .unwrap();
    assert_eq!(RETRYABLE.migrate(&database.pool).await.unwrap(), 2);
    assert_eq!(RETRYABLE.version(&database.pool).await.unwrap(), 2);
}

/// A deployment's own sequence, in its own schema, beside Tidegate's: its tables reference
/// Tidegate's but are in its own schema.
pub const EXTRA: Migrations = Migrations {
    schema: Some("extra"),
    table: "schema_migrations",
    versions: &[
        &[r#"CREATE TABLE extra.notes (
          tenant_id text COLLATE "C" NOT NULL REFERENCES tenants (id),
          note text NOT NULL
        )"#],
        &["ALTER TABLE extra.notes ADD COLUMN made_at bigint"],
    ],
    required: 2,
};

/// The versions the deployment's own table records, in order.
async fn extra_versions(pool: &PgPool) -> Vec<i32> {
    sqlx::query_scalar("SELECT version FROM extra.schema_migrations ORDER BY version")
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_deployments_sequence_is_recorded_in_its_own_table_and_schema_and_leaves_tidegates_be() {
    let database = TestDatabase::new().await;
    assert_eq!(EXTRA.version(&database.pool).await.unwrap(), 0);
    assert_eq!(EXTRA.label(), "extra schema");
    assert_eq!(TIDEGATE.label(), "schema");

    assert_eq!(EXTRA.migrate_to(&database.pool, 1).await.unwrap(), 1);
    assert_eq!(EXTRA.migrate(&database.pool).await.unwrap(), 2);
    assert_eq!(EXTRA.migrate(&database.pool).await.unwrap(), 2);

    assert_eq!(extra_versions(&database.pool).await, [1, 2]);
    assert_eq!(recorded_versions(&database.pool).await, every_version());
    assert_eq!(
        migrations::schema_version(&database.pool).await.unwrap(),
        REQUIRED_VERSION
    );
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns
         WHERE table_schema = 'extra' AND table_name = 'notes' ORDER BY ordinal_position",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert_eq!(columns, ["tenant_id", "note", "made_at"]);
    // Tidegate's own schema is exactly what its versions build.
    assert_schema(&database.pool, CURRENT_SCHEMA).await;
}

#[tokio::test]
async fn overlapping_runs_of_a_deployments_sequence_both_succeed_and_make_its_schema_once() {
    for _ in 0..4 {
        let database = TestDatabase::new().await;

        let (first, second) =
            tokio::join!(EXTRA.migrate(&database.pool), EXTRA.migrate(&database.pool));

        assert_eq!(first.unwrap(), 2);
        assert_eq!(second.unwrap(), 2);
        assert_eq!(extra_versions(&database.pool).await, [1, 2]);
    }
}

#[tokio::test]
async fn a_deployments_failing_version_names_its_schema_and_leaves_the_version_before() {
    const FAILING: Migrations = Migrations {
        schema: Some("failing"),
        table: "versions",
        versions: &[
            &["CREATE TABLE failing.notes (note text)"],
            &["ALTER TABLE failing.nothing ADD COLUMN x bigint"],
        ],
        required: 2,
    };
    let database = TestDatabase::new().await;

    let error = FAILING.migrate(&database.pool).await.unwrap_err();

    assert_eq!(
        error.to_string(),
        "applying version 2 of the failing schema failed"
    );
    assert_eq!(FAILING.version(&database.pool).await.unwrap(), 1);
}
