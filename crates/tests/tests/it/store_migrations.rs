//! The schema's migrations: versions 1 to 4 build what the TypeScript runner built, version 5
//! turns splits into `jsonb` without losing a row, version 6 fills the facts the tenant's lock
//! used to guard or refuses to run, version 9 gives each person's Google account a row of the
//! accounts they sign in with, and runs may repeat or overlap. The same runner keeps a
//! deployment's own sequence in its own table and schema, beside Tidegate's.
//!
//! `data/schema/version-2.txt`, `version-3.txt`, and `version-4.txt` are
//! `data/schema/describe.sql` run against a database the TypeScript server's migration runner
//! (since deleted) migrated to that version; `version-5.txt` is the same with version 5's
//! statements applied on top, and differs from version 4 only in the two split columns;
//! `version-6.txt` is the same again with version 6's, `version-7.txt` with version 7's, which
//! adds two columns to `sessions`, `version-8.txt` with version 8's, which adds the `retention`
//! table, `version-9.txt` with version 9's, which adds the `person_identities` and
//! `identity_links` tables, `version-10.txt` with version 10's, which adds
//! `tenants.purged_at`, and `version-11.txt` with version 11's, which adds when the reconciling
//! job may next claim each budget and how many times it was marked due, and the index the job's
//! claims read, and `version-12.txt` with version 12's, which adds the guard a statement calls to
//! fail itself, `version-13.txt` with version 13's, which adds budgets' alerts, their firings,
//! the outbox, organizations' alert addresses, and each member's alert setting,
//! `version-14.txt` with version 14's, which adds the record of each denied reservation,
//! `version-15.txt` with version 15's, which adds who asked for each mail, and the index the
//! day's invitation mail is counted by, and `version-16.txt` with version 16's, which adds the
//! Slack channels organizations' alerts post to, what each gets, the additions in progress, and
//! the Slack outbox, `version-17.txt` with version 17's, which counts the revisions of the
//! defaults each organization has had, `version-18.txt` with version 18's, which adds the
//! GitHub App's connections, jobs, runs, and jobs' durations, `version-19.txt` with version
//! 19's, which names every budget, `version-20.txt` with version 20's, which adds the
//! deployment's default meters and list prices, and lets a budget hold a meter's list prices
//! rather than a price of the organization's own, and `version-21.txt` with version 21's, which
//! adds prices' and list prices' tiers, and the function a reservation line's step is read by.
//! Version 22 changes only rows; `version-23.txt` is `version-21.txt` with version 23's, which
//! adds whether each Slack channel gets access changes and whether it gets no budget's alerts,
//! and whether a channel being added is to get access changes.

use std::str::FromStr;

use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::PgConnectOptions;
use tidegate_store::migrations::{self, Migrations, REQUIRED_VERSION, TIDEGATE};

use crate::support::TestDatabase;

const DESCRIBE: &str = include_str!("../data/schema/describe.sql");
const VERSION_2: &str = include_str!("../data/schema/version-2.txt");
const VERSION_3: &str = include_str!("../data/schema/version-3.txt");
const VERSION_4: &str = include_str!("../data/schema/version-4.txt");
const VERSION_5: &str = include_str!("../data/schema/version-5.txt");
const VERSION_6: &str = include_str!("../data/schema/version-6.txt");
const VERSION_7: &str = include_str!("../data/schema/version-7.txt");
const VERSION_8: &str = include_str!("../data/schema/version-8.txt");
const VERSION_9: &str = include_str!("../data/schema/version-9.txt");
const VERSION_10: &str = include_str!("../data/schema/version-10.txt");
const VERSION_11: &str = include_str!("../data/schema/version-11.txt");
const VERSION_12: &str = include_str!("../data/schema/version-12.txt");
const VERSION_13: &str = include_str!("../data/schema/version-13.txt");
const VERSION_14: &str = include_str!("../data/schema/version-14.txt");
const VERSION_15: &str = include_str!("../data/schema/version-15.txt");
const VERSION_16: &str = include_str!("../data/schema/version-16.txt");
const VERSION_17: &str = include_str!("../data/schema/version-17.txt");
const VERSION_18: &str = include_str!("../data/schema/version-18.txt");
const VERSION_19: &str = include_str!("../data/schema/version-19.txt");
const VERSION_20: &str = include_str!("../data/schema/version-20.txt");
const VERSION_21: &str = include_str!("../data/schema/version-21.txt");
const VERSION_23: &str = include_str!("../data/schema/version-23.txt");

/// Every version, in order.
const EVERY_VERSION: [i32; 23] = [
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
];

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
async fn versions_one_and_two_build_the_schema_the_typescript_runner_built() {
    let database = TestDatabase::unmigrated().await;

    let version = migrations::migrate_to(&database.pool, 2).await.unwrap();

    assert_eq!(version, 2);
    assert_eq!(recorded_versions(&database.pool).await, [1, 2]);
    assert_schema(&database.pool, VERSION_2).await;
}

#[tokio::test]
async fn version_three_builds_the_schema_the_typescript_runner_built() {
    let database = TestDatabase::unmigrated().await;

    let version = migrations::migrate_to(&database.pool, 3).await.unwrap();

    assert_eq!(version, 3);
    assert_eq!(recorded_versions(&database.pool).await, [1, 2, 3]);
    assert_schema(&database.pool, VERSION_3).await;
}

#[tokio::test]
async fn version_four_builds_the_schema_the_typescript_runner_built() {
    let database = TestDatabase::unmigrated().await;

    let version = migrations::migrate_to(&database.pool, 4).await.unwrap();

    assert_eq!(version, 4);
    assert_eq!(recorded_versions(&database.pool).await, [1, 2, 3, 4]);
    assert_schema(&database.pool, VERSION_4).await;
}

#[tokio::test]
async fn version_four_makes_every_budget_active_and_holds_a_status_to_the_three() {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 3).await.unwrap();
    seed_typescript(&database.pool).await;

    migrations::migrate_to(&database.pool, 4).await.unwrap();

    let status: String = sqlx::query_scalar("SELECT status FROM budgets")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(status, "active");
    for status in ["frozen", "archived", "active"] {
        sqlx::query("UPDATE budgets SET status = $1")
            .bind(status)
            .execute(&database.pool)
            .await
            .unwrap();
    }
    let refused = sqlx::query("UPDATE budgets SET status = 'removed'")
        .execute(&database.pool)
        .await
        .unwrap_err();
    assert_eq!(
        refused.as_database_error().unwrap().constraint(),
        Some("budgets_status_check")
    );
}

#[tokio::test]
async fn migrate_brings_an_empty_database_to_the_required_version() {
    let database = TestDatabase::unmigrated().await;

    let version = migrations::migrate(&database.pool).await.unwrap();

    assert_eq!(version, 23);
    assert_eq!(version, REQUIRED_VERSION);
    assert_eq!(recorded_versions(&database.pool).await, EVERY_VERSION);
    assert_schema(&database.pool, VERSION_23).await;
}

#[tokio::test]
async fn version_twenty_three_keeps_every_channel_as_it_was_and_the_build_befores_writes() {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 22).await.unwrap();
    assert_schema(&database.pool, VERSION_21).await;
    // A channel of every budget's alerts, and one of chosen budgets, as the build before adds
    // them, and an addition it started.
    sqlx::raw_sql(
        "INSERT INTO tenants (id, name, admins, last_change) VALUES ('org_1', 'O', 1, 0);
         INSERT INTO people (id, email, created_at) VALUES ('user_a', 'a@example.test', 0);
         INSERT INTO sessions (hash, person_id, created_at, expires_at) VALUES ('s', 'user_a', 0, 1);
         INSERT INTO slack_channels
           (tenant_id, workspace_id, channel_id, workspace, channel, webhook, all_budgets, added_at)
         VALUES ('org_1', 'T1', 'CALL', 'W', '#all', 'https://hooks.slack.com/a', true, 0),
                ('org_1', 'T1', 'CCHOSEN', 'W', '#chosen', 'https://hooks.slack.com/c', false, 0);
         INSERT INTO slack_installs (state_hash, tenant_id, session_hash, alerts, expires_at)
         VALUES ('h', 'org_1', 's', '{\"_tag\": \"All\"}', 1)",
    )
    .execute(&database.pool)
    .await
    .unwrap();

    assert_eq!(
        migrations::migrate_to(&database.pool, 23).await.unwrap(),
        23
    );

    assert_schema(&database.pool, VERSION_23).await;
    // Every channel gets the budget alerts it got, and no access changes.
    let channels: Vec<(String, bool, bool, bool)> = sqlx::query_as(
        "SELECT channel_id, all_budgets, no_budgets, access_changes FROM slack_channels
         ORDER BY channel_id",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert_eq!(
        channels,
        [
            ("CALL".to_owned(), true, false, false),
            ("CCHOSEN".to_owned(), false, false, false),
        ]
    );
    let access: bool = sqlx::query_scalar("SELECT access_changes FROM slack_installs")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(!access);
    // The build before goes on adding channels, adding them again, and changing them, naming
    // neither column; a channel it adds gets budget alerts and no access changes.
    sqlx::raw_sql(
        "INSERT INTO slack_channels
           (tenant_id, workspace_id, channel_id, workspace, channel, webhook, all_budgets, added_at)
         VALUES ('org_1', 'T1', 'CNEW', 'W', '#new', 'https://hooks.slack.com/n', true, 0);
         UPDATE slack_channels SET all_budgets = false WHERE channel_id = 'CALL';
         INSERT INTO slack_installs (state_hash, tenant_id, session_hash, alerts, expires_at)
         VALUES ('h2', 'org_1', 's', '{\"_tag\": \"All\"}', 1)",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let added: (bool, bool) = sqlx::query_as(
        "SELECT no_budgets, access_changes FROM slack_channels WHERE channel_id = 'CNEW'",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(added, (false, false));
}

#[tokio::test]
async fn version_twenty_one_leaves_every_price_without_tiers_and_the_build_before_its_reads_and_writes()
 {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 20).await.unwrap();
    assert_schema(&database.pool, VERSION_20).await;
    // An organization's own price and a list price, as the build before writes them.
    sqlx::raw_sql(
        "INSERT INTO tenants (id, name, admins, last_change) VALUES ('org_1', 'O', 1, 0);
         INSERT INTO meters (tenant_id, id, vendor, vendor_meter) VALUES
           ('org_1', 'own', 'v', 'own'), ('org_1', 'listed', 'v', 'listed');
         INSERT INTO prices (tenant_id, meter_id, starts_at, microdollars, units)
           VALUES ('org_1', 'own', 0, 2, 1);
         INSERT INTO default_meters (id, vendor, vendor_meter) VALUES ('listed', 'v', 'listed');
         INSERT INTO default_prices (meter_id, starts_at, microdollars, units)
           VALUES ('listed', 0, 3, 1);
         INSERT INTO reservations (tenant_id, id, environment, reserved_at, labels)
           VALUES ('org_1', 'r', 'production', 10, '{}');
         INSERT INTO reservation_lines (tenant_id, reservation_id, meter_id, estimate)
           VALUES ('org_1', 'r', 'own', 1000000)",
    )
    .execute(&database.pool)
    .await
    .unwrap();

    assert_eq!(
        migrations::migrate_to(&database.pool, 21).await.unwrap(),
        21
    );

    assert_schema(&database.pool, VERSION_21).await;
    // Every price, the organization's and the list's, has no tiers, so every line reaches no step.
    let tiers: Vec<(String, bool, Option<Vec<i64>>)> = sqlx::query_as(
        "SELECT meter_id, listed, tier_from FROM tenant_prices
         WHERE tenant_id = 'org_1' ORDER BY meter_id",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert_eq!(
        tiers,
        [
            ("listed".to_owned(), true, None),
            ("own".to_owned(), false, None)
        ]
    );
    let step: i32 = sqlx::query_scalar("SELECT price_step('org_1', 'r', 'own', 10)")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(step, 0);
    // The build before goes on setting prices, which name no tier column, and reading them by
    // the columns it knows.
    sqlx::query(
        "INSERT INTO prices (tenant_id, meter_id, starts_at, microdollars, units)
         VALUES ('org_1', 'own', 100, 4, 1)",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let read: Vec<(String, i64, i64, i64, bool)> = sqlx::query_as(
        "SELECT meter_id, starts_at, microdollars, units, listed FROM tenant_prices
         WHERE tenant_id = 'org_1' ORDER BY meter_id, starts_at",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert_eq!(
        read,
        [
            ("listed".to_owned(), 0, 3, 1, true),
            ("own".to_owned(), 0, 2, 1, false),
            ("own".to_owned(), 100, 4, 1, false),
        ]
    );
}

#[tokio::test]
async fn version_nineteen_names_every_budget_by_its_id_and_each_in_effect_apart_ignoring_case() {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 18).await.unwrap();
    assert_schema(&database.pool, VERSION_18).await;
    // A budget, as the build before inserts one: with no name.
    let insert = |id: &str, status: &str| {
        format!(
            "INSERT INTO budgets (tenant_id, id, meter_id, limit_quantity, labels, split_by, \
             window_length, backfill_allowed, reconcile_due, status) \
             VALUES ('org_1', '{id}', 'tokens', 1, '{{}}', '[]', '{{}}', false, false, '{status}')"
        )
    };
    sqlx::raw_sql(
        "INSERT INTO tenants (id, name, admins, last_change) VALUES ('org_1', 'O', 1, 0);
         INSERT INTO meters (tenant_id, id, vendor, vendor_meter)
           VALUES ('org_1', 'tokens', 'openai', 'gpt')",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    // Ids compare byte for byte, so two budgets in effect may differ only in case; an archived one
    // may too.
    for (id, status) in [
        ("daily", "active"),
        ("Daily", "frozen"),
        ("DAILY", "archived"),
        ("weekly", "active"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(insert(id, status)))
            .execute(&database.pool)
            .await
            .unwrap();
    }

    assert_eq!(
        migrations::migrate_to(&database.pool, 19).await.unwrap(),
        19
    );

    assert_schema(&database.pool, VERSION_19).await;
    let names = || async {
        sqlx::query_as::<_, (String, String, String)>(
            "SELECT id, name, name_key FROM budgets ORDER BY id",
        )
        .fetch_all(&database.pool)
        .await
        .unwrap()
    };
    let named = |id: &str, name: &str, key: &str| (id.to_owned(), name.to_owned(), key.to_owned());
    assert_eq!(
        names().await,
        [
            named("DAILY", "DAILY", "daily"),
            named("Daily", "Daily", "daily"),
            named("daily", "daily (2)", "daily (2)"),
            named("weekly", "weekly", "weekly"),
        ]
    );
    // The build before goes on inserting budgets without a name: each is named by its id.
    sqlx::query(sqlx::AssertSqlSafe(insert("Monthly", "active")))
        .execute(&database.pool)
        .await
        .unwrap();
    assert!(
        names()
            .await
            .contains(&named("Monthly", "Monthly", "monthly"))
    );
    // No two budgets in effect share a name, ignoring case; an archived one may.
    let refused = sqlx::query(sqlx::AssertSqlSafe(insert("WEEKLY", "active")))
        .execute(&database.pool)
        .await
        .unwrap_err();
    assert_eq!(
        refused.as_database_error().unwrap().constraint(),
        Some("budgets_names_in_effect")
    );
    sqlx::query(sqlx::AssertSqlSafe(insert("WEEKLY", "archived")))
        .execute(&database.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn version_seventeen_counts_revision_one_of_the_defaults_had_by_the_organizations_made_with_it()
 {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 16).await.unwrap();
    assert_schema(&database.pool, VERSION_16).await;
    // As the build before leaves them: one organization made with the default meters, whose
    // history starts with Tidegate defining one; one made before default meters, whose history
    // starts with a person's change; and one with no history at all.
    sqlx::raw_sql(
        r#"INSERT INTO tenants (id, name, admins, last_change) VALUES
             ('org_defaults', 'D', 1, 1), ('org_before', 'B', 1, 1), ('org_empty', 'E', 1, 0);
           INSERT INTO changes (tenant_id, sequence, at, actor, change) VALUES
             ('org_defaults', 1, 0, '{"_tag": "Deployment", "label": "Tidegate"}',
              '{"_tag": "MeterDefined", "meter": {"id": "m", "vendor": "v", "vendorMeter": "n"}}'),
             ('org_before', 1, 0, '{"_tag": "Person", "user": "user_ada"}',
              '{"_tag": "MeterDefined", "meter": {"id": "m", "vendor": "v", "vendorMeter": "n"}}')"#,
    )
    .execute(&database.pool)
    .await
    .unwrap();

    assert_eq!(
        migrations::migrate_to(&database.pool, 17).await.unwrap(),
        17
    );

    assert_schema(&database.pool, VERSION_17).await;
    let defaults: Vec<(String, i32)> =
        sqlx::query_as("SELECT id, defaults FROM tenants ORDER BY id")
            .fetch_all(&database.pool)
            .await
            .unwrap();
    assert_eq!(
        defaults,
        [
            ("org_before".to_owned(), 0),
            ("org_defaults".to_owned(), 1),
            ("org_empty".to_owned(), 0),
        ]
    );
    // An organization the build before makes, which names no column, has had revision 1.
    sqlx::query(
        "INSERT INTO tenants (id, name, admins, last_change) VALUES ('org_new', 'N', 1, 0)",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let new: i32 = sqlx::query_scalar("SELECT defaults FROM tenants WHERE id = 'org_new'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(new, 1);
}

#[tokio::test]
async fn version_seven_adds_what_a_sessions_provider_said_which_older_sessions_lack() {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 6).await.unwrap();
    assert_schema(&database.pool, VERSION_6).await;
    // A session as the build before writes one, before and after version 7: it names neither.
    sqlx::query(
        "INSERT INTO people (id, email, created_at) VALUES ('user_ada', 'ada@example.test', 0)",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let insert = "INSERT INTO sessions (hash, person_id, created_at, expires_at)
                  VALUES ($1, 'user_ada', 0, 1)";
    sqlx::query(insert)
        .bind("before")
        .execute(&database.pool)
        .await
        .unwrap();

    assert_eq!(migrations::migrate_to(&database.pool, 7).await.unwrap(), 7);

    sqlx::query(insert)
        .bind("after")
        .execute(&database.pool)
        .await
        .unwrap();
    let naming_none: Vec<String> = sqlx::query_scalar(
        "SELECT hash FROM sessions
         WHERE provider IS NULL AND email IS NULL AND hosted_domain IS NULL ORDER BY hash",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert_eq!(naming_none, ["after", "before"]);
    assert_schema(&database.pool, VERSION_7).await;
}

#[tokio::test]
async fn version_ten_leaves_every_organization_live() {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 9).await.unwrap();
    assert_schema(&database.pool, VERSION_9).await;
    sqlx::query("INSERT INTO tenants (id, name, admins, last_change) VALUES ('org_a', 'A', 1, 0)")
        .execute(&database.pool)
        .await
        .unwrap();

    assert_eq!(
        migrations::migrate_to(&database.pool, 10).await.unwrap(),
        10
    );

    let purged: Option<i64> =
        sqlx::query_scalar("SELECT purged_at FROM tenants WHERE id = 'org_a'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(purged, None);
    assert_schema(&database.pool, VERSION_10).await;
}

#[tokio::test]
async fn version_eleven_leaves_every_budget_as_due_as_it_was_and_claimable_now() {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 5).await.unwrap();
    seed_version_five(&database.pool).await;
    migrations::migrate_to(&database.pool, 10).await.unwrap();
    assert_schema(&database.pool, VERSION_10).await;
    // One budget claimed since, and one never: the state the build before leaves.
    sqlx::query(
        "UPDATE budgets SET reconcile_due = false, reconciled_at = 1234 WHERE id = 'units'",
    )
    .execute(&database.pool)
    .await
    .unwrap();

    assert_eq!(
        migrations::migrate_to(&database.pool, 11).await.unwrap(),
        11
    );

    let budgets: Vec<(String, bool, i64, i64, i64)> = sqlx::query_as(
        "SELECT id, reconcile_due, reconciled_at, due_at, due_marks FROM budgets ORDER BY id",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert_eq!(
        budgets,
        [
            ("dollars".into(), true, 0, 0, 0),
            ("units".into(), false, 1234, 0, 0),
        ]
    );
    assert_schema(&database.pool, VERSION_11).await;
}

#[tokio::test]
async fn version_fifteen_keeps_the_mail_queued_before_it_asked_for_by_no_one() {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 14).await.unwrap();
    assert_schema(&database.pool, VERSION_14).await;
    sqlx::query(
        "INSERT INTO outbox (recipient, subject, body, kind, created_at, due_at)
         VALUES ('sam@example.test', 'subject', 'body', 'budget_alert', 0, 0)",
    )
    .execute(&database.pool)
    .await
    .unwrap();

    assert_eq!(
        migrations::migrate_to(&database.pool, 15).await.unwrap(),
        15
    );

    assert_schema(&database.pool, VERSION_15).await;
    let requested_by: Vec<Option<String>> = sqlx::query_scalar("SELECT requested_by FROM outbox")
        .fetch_all(&database.pool)
        .await
        .unwrap();
    assert_eq!(requested_by, [None]);
}

#[tokio::test]
async fn version_twelve_adds_a_guard_that_fails_its_statement_and_everything_it_wrote_unless_ok() {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 11).await.unwrap();
    assert_schema(&database.pool, VERSION_11).await;

    assert_eq!(
        migrations::migrate_to(&database.pool, 12).await.unwrap(),
        12
    );

    assert_schema(&database.pool, VERSION_12).await;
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
async fn version_thirteen_gives_each_budget_of_a_day_or_longer_the_default_alerts() {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 5).await.unwrap();
    seed_version_five(&database.pool).await;
    migrations::migrate_to(&database.pool, 12).await.unwrap();
    // The seed's two budgets exactly a day long, as the build before writes one; beside them,
    // one a month long and frozen, and one an hour long.
    sqlx::query(
        "UPDATE budgets SET window_length = '{\"_tag\":\"Duration\",\"milliseconds\":86400000}'",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO budgets (tenant_id, id, meter_id, limit_quantity, labels, split_by, \
                              window_length, status, backfill_allowed, reconcile_due) \
         VALUES ('org_1', 'monthly', 'tokens', 1000, '{}', '[]', \
                 '{\"_tag\":\"Months\",\"count\":1}', 'frozen', false, false), \
                ('org_1', 'hourly', 'tokens', 1000, '{}', '[]', \
                 '{\"_tag\":\"Duration\",\"milliseconds\":3600000}', 'active', false, false)",
    )
    .execute(&database.pool)
    .await
    .unwrap();

    assert_eq!(
        migrations::migrate_to(&database.pool, 13).await.unwrap(),
        13
    );

    let alerts: Vec<(String, String, i32)> = sqlx::query_as(
        "SELECT budget_id, kind, percent FROM budget_alerts ORDER BY budget_id, kind",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap();
    let defaults = |budget: &str| {
        [
            (budget.to_owned(), "pace".to_owned(), 100),
            (budget.to_owned(), "spent".to_owned(), 100),
        ]
    };
    let expected: Vec<_> = ["dollars", "monthly", "units"]
        .into_iter()
        .flat_map(defaults)
        .collect();
    assert_eq!(alerts, expected, "the hour-long budget has none");
    // Every member's setting is the default for their role.
    let settings: Vec<Option<bool>> = sqlx::query_scalar("SELECT budget_alerts FROM memberships")
        .fetch_all(&database.pool)
        .await
        .unwrap();
    assert_eq!(settings, [None, None, None, None]);
    assert_schema(&database.pool, VERSION_13).await;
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
    assert_schema(&database.pool, VERSION_23).await;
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
        assert_eq!(recorded_versions(&database.pool).await, EVERY_VERSION);
        assert_schema(&database.pool, VERSION_23).await;
    }
}

#[tokio::test]
async fn overlapping_runs_from_version_four_apply_each_later_version_once() {
    // Version 4 is the last the TypeScript server applied.
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 4).await.unwrap();

    let (first, second) = tokio::join!(
        migrations::migrate(&database.pool),
        migrations::migrate(&database.pool)
    );

    assert_eq!(first.unwrap(), REQUIRED_VERSION);
    assert_eq!(second.unwrap(), REQUIRED_VERSION);
    assert_eq!(recorded_versions(&database.pool).await, EVERY_VERSION);
    assert_schema(&database.pool, VERSION_23).await;
}

#[tokio::test]
async fn version_five_refuses_a_database_whose_version_four_was_the_splits() {
    // What an early build of the Rust server left: versions 1 to 4 recorded, the splits already
    // `jsonb`, and no status column.
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 5).await.unwrap();
    sqlx::raw_sql(
        "ALTER TABLE budgets DROP COLUMN status;
         DELETE FROM schema_migrations WHERE version = 5;",
    )
    .execute(&database.pool)
    .await
    .unwrap();

    let error = migrations::migrate(&database.pool).await.unwrap_err();

    let source = std::error::Error::source(&error).unwrap().to_string();
    assert!(
        source.contains("budgets has no status column") && source.contains("recreate it"),
        "{source}"
    );
    assert_eq!(recorded_versions(&database.pool).await, [1, 2, 3, 4]);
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

/// The splits the TypeScript server stored, as `JSON.stringify` wrote them: none, one label, two
/// labels in the budget's `splitBy` order, and a value that needed escaping.
const TS_SPLITS: [&str; 4] = [
    "{}",
    r#"{"member":"ada"}"#,
    r#"{"member":"ada","team":"core"}"#,
    r#"{"member":"o'brien \"ada\" \\ é"}"#,
];

/// Fills a database at version 3 or 4 with a budget, and spend and charges for each of
/// [`TS_SPLITS`], through the schema as the TypeScript server wrote it.
async fn seed_typescript(pool: &PgPool) {
    let setup = [
        "INSERT INTO tenants (id, name) VALUES ('org_1', 'Org')",
        "INSERT INTO meters (tenant_id, id, vendor, vendor_meter) \
         VALUES ('org_1', 'tokens', 'openai', 'gpt')",
        "INSERT INTO budgets (tenant_id, id, meter_id, limit_quantity, labels, split_by, window_length) \
         VALUES ('org_1', 'by_member', 'tokens', 1000, '{}', '[\"member\",\"team\"]', \
                 '{\"_tag\":\"Days\",\"count\":1}')",
        "INSERT INTO reservations (tenant_id, id, environment, labels, reserved_at) \
         VALUES ('org_1', 'res_1', 'production', '{}', 0)",
        "INSERT INTO reservation_lines (tenant_id, reservation_id, meter_id, estimate) \
         VALUES ('org_1', 'res_1', 'tokens', 10)",
    ];
    for statement in setup {
        sqlx::query(statement).execute(pool).await.unwrap();
    }
    for (window, split) in (0_i64..).zip(TS_SPLITS) {
        sqlx::query(
            "INSERT INTO spend (tenant_id, budget_id, window_start, split, quantity) \
             VALUES ('org_1', 'by_member', $1, $2, 10)",
        )
        .bind(window)
        .bind(split)
        .execute(pool)
        .await
        .unwrap();
    }
    // One reservation line counts once per budget, so the charge names one of the splits.
    sqlx::query(
        "INSERT INTO charges (tenant_id, reservation_id, meter_id, budget_id, window_start, split) \
         VALUES ('org_1', 'res_1', 'tokens', 'by_member', 2, $1)",
    )
    .bind(TS_SPLITS[2])
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn version_five_turns_the_typescript_servers_splits_into_json_objects() {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 4).await.unwrap();
    seed_typescript(&database.pool).await;

    assert_eq!(migrations::migrate_to(&database.pool, 5).await.unwrap(), 5);

    let spend: Vec<(i64, Value)> =
        sqlx::query_as("SELECT window_start, split FROM spend ORDER BY window_start")
            .fetch_all(&database.pool)
            .await
            .unwrap();
    assert_eq!(
        spend,
        [
            (0, json!({})),
            (1, json!({"member": "ada"})),
            (2, json!({"member": "ada", "team": "core"})),
            (3, json!({"member": "o'brien \"ada\" \\ é"})),
        ]
    );
    let charged: Value = sqlx::query_scalar("SELECT split FROM charges")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(charged, json!({"member": "ada", "team": "core"}));

    // The same content written in another key order and with other escapes finds the same rows:
    // splits compare by content now.
    let found: Vec<i64> = sqlx::query_scalar(
        "SELECT window_start FROM spend \
         WHERE split IN ($1::jsonb, $2::jsonb) ORDER BY window_start",
    )
    .bind(r#"{"team":"core","member":"ada"}"#)
    .bind(r#"{"member":"o'brien \u0022ada\u0022 \\ \u00e9"}"#)
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert_eq!(found, [2, 3]);
    let joined: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM charges JOIN spend USING (tenant_id, budget_id, window_start, split)",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(joined, 1, "the charge still meets its spend");
}

#[tokio::test]
async fn after_version_five_split_keys_still_hold_by_content() {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 4).await.unwrap();
    seed_typescript(&database.pool).await;
    migrations::migrate_to(&database.pool, 5).await.unwrap();

    // Spend's primary key refuses the same split in another key order.
    let duplicate = sqlx::query(
        "INSERT INTO spend (tenant_id, budget_id, window_start, split, quantity) \
         VALUES ('org_1', 'by_member', 2, '{\"team\":\"core\",\"member\":\"ada\"}', 1)",
    )
    .execute(&database.pool)
    .await
    .unwrap_err();
    assert_eq!(
        duplicate.as_database_error().unwrap().constraint(),
        Some("spend_pkey")
    );

    // The foreign key put back from charges to spend refuses a split with no spend.
    sqlx::query("DELETE FROM charges")
        .execute(&database.pool)
        .await
        .unwrap();
    let orphan = sqlx::query(
        "INSERT INTO charges (tenant_id, reservation_id, meter_id, budget_id, window_start, split) \
         VALUES ('org_1', 'res_1', 'tokens', 'by_member', 2, '{\"member\":\"grace\"}')",
    )
    .execute(&database.pool)
    .await
    .unwrap_err();
    assert_eq!(
        orphan.as_database_error().unwrap().constraint(),
        Some("charges_tenant_id_budget_id_window_start_split_fkey")
    );
}

#[tokio::test]
async fn a_failed_version_records_nothing_and_a_later_run_applies_it() {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 4).await.unwrap();
    // A split that isn't JSON can't convert, so version 5 fails partway and rolls back whole.
    seed_typescript(&database.pool).await;
    sqlx::query(
        "INSERT INTO spend (tenant_id, budget_id, window_start, split, quantity) \
         VALUES ('org_1', 'by_member', 9, 'not json', 1)",
    )
    .execute(&database.pool)
    .await
    .unwrap();

    let failed = migrations::migrate_to(&database.pool, 5).await;

    assert!(failed.is_err(), "version 5 can't convert 'not json'");
    assert_eq!(migrations::schema_version(&database.pool).await.unwrap(), 4);
    assert_schema(&database.pool, VERSION_4).await;

    sqlx::query("DELETE FROM spend WHERE window_start = 9")
        .execute(&database.pool)
        .await
        .unwrap();
    assert_eq!(migrations::migrate_to(&database.pool, 5).await.unwrap(), 5);
    assert_schema(&database.pool, VERSION_5).await;
}

/// Fills a database at version 5 with what the build before version 6 wrote: an organization
/// with two admins, a member, and three changes, and another with one admin and none; a meter
/// priced at 3 micro-dollars for 2 units from 0 and 5 for 1 from 100; a budget in its units and
/// one in micro-dollars; and two reservations, at 50 and at 150, each charged to both, with the
/// spend that adds up to.
async fn seed_version_five(pool: &PgPool) {
    let setup = [
        "INSERT INTO tenants (id, name) VALUES ('org_1', 'Org'), ('org_2', 'Other')",
        "INSERT INTO people (id, email, created_at) \
         VALUES ('p1', 'p1@example.com', 0), ('p2', 'p2@example.com', 0), \
                ('p3', 'p3@example.com', 0)",
        "INSERT INTO memberships (tenant_id, person_id, role) \
         VALUES ('org_1', 'p1', 'admin'), ('org_1', 'p2', 'admin'), ('org_1', 'p3', 'member'), \
                ('org_2', 'p1', 'admin')",
        "INSERT INTO changes (tenant_id, sequence, at, actor, change) \
         VALUES ('org_1', 1, 0, '{}', '{}'), ('org_1', 2, 0, '{}', '{}'), \
                ('org_1', 3, 0, '{}', '{}')",
        "INSERT INTO meters (tenant_id, id, vendor, vendor_meter) \
         VALUES ('org_1', 'tokens', 'openai', 'gpt')",
        "INSERT INTO prices (tenant_id, meter_id, starts_at, microdollars, units) \
         VALUES ('org_1', 'tokens', 0, 3, 2), ('org_1', 'tokens', 100, 5, 1)",
        "INSERT INTO budgets (tenant_id, id, meter_id, limit_quantity, labels, split_by, window_length) \
         VALUES ('org_1', 'units', 'tokens', 1000, '{}', '[]', '{\"_tag\":\"Days\",\"count\":1}'), \
                ('org_1', 'dollars', NULL, 1000, '{}', '[]', '{\"_tag\":\"Days\",\"count\":1}')",
        "INSERT INTO budget_meters (tenant_id, budget_id, meter_id) \
         VALUES ('org_1', 'dollars', 'tokens')",
        "INSERT INTO reservations (tenant_id, id, environment, labels, reserved_at) \
         VALUES ('org_1', 'r1', 'production', '{}', 50), ('org_1', 'r2', 'production', '{}', 150)",
        // The first is open at its estimate; the second settled at less than it.
        "INSERT INTO reservation_lines (tenant_id, reservation_id, meter_id, estimate, actual) \
         VALUES ('org_1', 'r1', 'tokens', 3, NULL), ('org_1', 'r2', 'tokens', 10, 4)",
        // 3 + 4 tokens; 3 tokens at 3 for 2 is 4.5, counted as 5, and 4 at 5 for 1 is 20.
        "INSERT INTO spend (tenant_id, budget_id, window_start, split, quantity) \
         VALUES ('org_1', 'units', 0, '{}', 7), ('org_1', 'dollars', 0, '{}', 25)",
        "INSERT INTO charges (tenant_id, reservation_id, meter_id, budget_id, window_start, split) \
         VALUES ('org_1', 'r1', 'tokens', 'units', 0, '{}'), \
                ('org_1', 'r1', 'tokens', 'dollars', 0, '{}'), \
                ('org_1', 'r2', 'tokens', 'units', 0, '{}'), \
                ('org_1', 'r2', 'tokens', 'dollars', 0, '{}')",
    ];
    for statement in setup {
        sqlx::query(statement).execute(pool).await.unwrap();
    }
}

#[tokio::test]
async fn version_six_fills_each_fact_the_tenants_lock_guarded_from_the_rows_already_there() {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 5).await.unwrap();
    seed_version_five(&database.pool).await;

    assert_eq!(migrations::migrate_to(&database.pool, 6).await.unwrap(), 6);
    assert_schema(&database.pool, VERSION_6).await;

    let amounts: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT reservation_id, budget_id, amount FROM charges ORDER BY reservation_id, budget_id",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert_eq!(
        amounts,
        [
            ("r1".into(), "dollars".into(), 5),
            ("r1".into(), "units".into(), 3),
            ("r2".into(), "dollars".into(), 20),
            ("r2".into(), "units".into(), 4),
        ]
    );
    let tenants: Vec<(String, i32, i64)> =
        sqlx::query_as("SELECT id, admins, last_change FROM tenants ORDER BY id")
            .fetch_all(&database.pool)
            .await
            .unwrap();
    assert_eq!(tenants, [("org_1".into(), 2, 3), ("org_2".into(), 1, 0)]);
    let budgets: Vec<(String, bool, bool, Option<i64>)> = sqlx::query_as(
        "SELECT id, backfill_allowed, reconcile_due, reconciled_at FROM budgets ORDER BY id",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert_eq!(
        budgets,
        [
            ("dollars".into(), false, true, None),
            ("units".into(), false, true, None),
        ]
    );
    let price_from: i64 = sqlx::query_scalar("SELECT price_from FROM budget_meters")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(price_from, 0, "the meter's first price");

    // That price can't go while the budget counts its meter.
    let refused = sqlx::query("DELETE FROM prices WHERE starts_at = 0")
        .execute(&database.pool)
        .await
        .unwrap_err();
    assert_eq!(
        refused.as_database_error().unwrap().constraint(),
        Some("budget_meters_price_from_fkey")
    );
}

#[tokio::test]
async fn version_six_refuses_spend_that_is_not_the_sum_of_its_charges() {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 5).await.unwrap();
    seed_version_five(&database.pool).await;
    sqlx::query("UPDATE spend SET quantity = 24 WHERE budget_id = 'dollars'")
        .execute(&database.pool)
        .await
        .unwrap();

    let error = migrations::migrate(&database.pool).await.unwrap_err();

    let source = std::error::Error::source(&error).unwrap().to_string();
    assert!(
        source.contains("1 spend rows are not the sum of their charges"),
        "{source}"
    );
    assert_eq!(migrations::schema_version(&database.pool).await.unwrap(), 5);
    assert_schema(&database.pool, VERSION_5).await;
}

/// 2026-12-01T00:00:00Z, where revision 3's copies of the list prices start.
const DECEMBER: i64 = 1_796_083_200_000;

#[tokio::test]
async fn version_twenty_two_removes_only_the_list_prices_copied_into_an_organization() {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 21).await.unwrap();
    // Revision 3 copied a list price, from December 1, into four meters, recorded as Tidegate's:
    // `copied` kept it alone, with a budget in micro-dollars holding it; `beside` also has a
    // price of the organization's own; `reset` had it removed and set again, at the same cost,
    // by an admin; and `changed` has a price Tidegate never set at that cost.
    let tidegate = r#"{"_tag": "Deployment", "label": "Tidegate"}"#;
    let admin = r#"{"_tag": "Person", "user": "usr_1"}"#;
    let set = |meter: &str, microdollars: i64| {
        format!(
            r#"{{"_tag": "PriceSet", "price": {{"meter": "{meter}", "startsAt": {DECEMBER},
                 "microdollars": {microdollars}, "units": 1000000}}}}"#
        )
    };
    let removed = r#"{"_tag": "PriceRemoved", "price": {"meter": "reset", "startsAt": 1796083200000,
                     "microdollars": 5, "units": 1000000}}"#;
    sqlx::raw_sql(
        "INSERT INTO tenants (id, name, admins, last_change) VALUES ('org_1', 'O', 1, 0);
         INSERT INTO meters (tenant_id, id, vendor, vendor_meter)
           SELECT 'org_1', id, 'acme', id FROM unnest(ARRAY['copied', 'beside', 'reset', 'changed']) id;
         INSERT INTO prices (tenant_id, meter_id, starts_at, microdollars, units) VALUES
           ('org_1', 'copied', 1796083200000, 5, 1000000),
           ('org_1', 'beside', 1796083200000, 5, 1000000),
           ('org_1', 'beside', 1798761600000, 7, 1000000),
           ('org_1', 'reset', 1796083200000, 5, 1000000),
           ('org_1', 'changed', 1796083200000, 6, 1000000);
         INSERT INTO budgets (tenant_id, id, limit_quantity, labels, split_by, window_length,
                              backfill_allowed, reconcile_due, name, name_key)
           VALUES ('org_1', 'dollars', 1, '{}', '[]', '{}', false, false, 'dollars', 'dollars');
         INSERT INTO budget_meters (tenant_id, budget_id, meter_id, price_from)
           VALUES ('org_1', 'dollars', 'copied', 1796083200000)",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let history = [
        (tidegate, set("copied", 5)),
        (tidegate, set("beside", 5)),
        (tidegate, set("reset", 5)),
        (tidegate, set("changed", 5)),
        (admin, removed.to_owned()),
        (admin, set("reset", 5)),
    ];
    for (sequence, (actor, change)) in (1_i64..).zip(history) {
        sqlx::query(
            "INSERT INTO changes (tenant_id, sequence, at, actor, change)
             VALUES ('org_1', $1, 0, $2::jsonb, $3::jsonb)",
        )
        .bind(sequence)
        .bind(actor)
        .bind(change)
        .execute(&database.pool)
        .await
        .unwrap();
    }

    assert_eq!(
        migrations::migrate_to(&database.pool, 22).await.unwrap(),
        22
    );

    let prices: Vec<(String, i64)> = sqlx::query_as(
        "SELECT meter_id, starts_at FROM prices ORDER BY meter_id COLLATE \"C\", starts_at",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert_eq!(
        prices,
        [
            ("beside".to_owned(), DECEMBER),
            ("beside".to_owned(), 1_798_761_600_000),
            ("changed".to_owned(), DECEMBER),
            ("reset".to_owned(), DECEMBER),
        ]
    );
    // The budget holds the meter's list prices now, and is due a pass to recount at them.
    let budget: (Option<i64>, bool, i64) = sqlx::query_as(
        "SELECT bm.price_from, b.reconcile_due, b.due_marks
         FROM budgets b JOIN budget_meters bm ON bm.tenant_id = b.tenant_id AND bm.budget_id = b.id",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(budget, (None, true, 1));
}

#[tokio::test]
async fn version_twenty_two_refuses_to_run_while_a_replica_of_the_build_before_twenty_is_connected()
{
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 21).await.unwrap();
    let old = PgConnectOptions::from_str(&database.url())
        .unwrap()
        .application_name("tidegate-19");
    let old = PgPool::connect_with(old).await.unwrap();

    let error = migrations::migrate(&database.pool).await.unwrap_err();

    let source = std::error::Error::source(&error).unwrap().to_string();
    assert!(source.contains("still connected"), "{source}");
    assert_eq!(
        migrations::schema_version(&database.pool).await.unwrap(),
        21
    );

    old.close().await;
    assert_eq!(
        migrations::migrate(&database.pool).await.unwrap(),
        REQUIRED_VERSION
    );
}

#[tokio::test]
async fn version_six_refuses_to_run_while_a_replica_of_the_build_before_is_connected() {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 5).await.unwrap();
    // The build before names its sessions `tidegate`.
    let old = PgConnectOptions::from_str(&database.url())
        .unwrap()
        .application_name("tidegate");
    let old = PgPool::connect_with(old).await.unwrap();

    let error = migrations::migrate(&database.pool).await.unwrap_err();

    let source = std::error::Error::source(&error).unwrap().to_string();
    assert!(source.contains("still connected"), "{source}");
    assert_eq!(migrations::schema_version(&database.pool).await.unwrap(), 5);

    old.close().await;
    assert_eq!(
        migrations::migrate(&database.pool).await.unwrap(),
        REQUIRED_VERSION
    );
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
    assert_eq!(recorded_versions(&database.pool).await, EVERY_VERSION);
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
    assert_schema(&database.pool, VERSION_23).await;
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

#[tokio::test]
async fn version_eight_builds_the_schema_the_build_before_nine_ran_on() {
    let database = TestDatabase::unmigrated().await;
    assert_eq!(migrations::migrate_to(&database.pool, 8).await.unwrap(), 8);
    assert_schema(&database.pool, VERSION_8).await;
}

#[tokio::test]
async fn version_nine_gives_each_linked_google_account_its_row_and_changes_no_person() {
    let database = TestDatabase::unmigrated().await;
    migrations::migrate_to(&database.pool, 8).await.unwrap();
    // People as the build before wrote them: two who signed in with Google, one who hasn't yet.
    sqlx::query(
        "INSERT INTO people (id, email, name, google_subject, created_at) VALUES
           ('user_ada', 'ada@example.test', 'Ada', 'google-ada', 1000),
           ('user_max', 'max@example.test', NULL, NULL, 2000),
           ('user_sam', 'sam@example.test', 'Sam', 'google-sam', 3000)",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let people = |pool: &PgPool| {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (String, String, Option<String>, Option<String>, i64)>(
                "SELECT id, email, name, google_subject, created_at FROM people ORDER BY id",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        }
    };
    let before = people(&database.pool).await;

    assert_eq!(migrations::migrate_to(&database.pool, 9).await.unwrap(), 9);

    let identities: Vec<(String, String, String, i64)> = sqlx::query_as(
        "SELECT provider, subject, person_id, created_at FROM person_identities ORDER BY person_id",
    )
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert_eq!(
        identities,
        [
            (
                "google".into(),
                "google-ada".into(),
                "user_ada".into(),
                1000
            ),
            (
                "google".into(),
                "google-sam".into(),
                "user_sam".into(),
                3000
            ),
        ]
    );
    // The build before still reads `google_subject`, so every person is as it was.
    assert_eq!(people(&database.pool).await, before);
    assert_schema(&database.pool, VERSION_9).await;

    // An account belongs to one person, and a person has one account of each provider.
    let taken =
        sqlx::query("INSERT INTO person_identities VALUES ('google', 'google-ada', 'user_max', 0)")
            .execute(&database.pool)
            .await
            .unwrap_err();
    assert_eq!(
        taken.as_database_error().unwrap().constraint(),
        Some("person_identities_pkey")
    );
    let second = sqlx::query(
        "INSERT INTO person_identities VALUES ('google', 'google-other', 'user_ada', 0)",
    )
    .execute(&database.pool)
    .await
    .unwrap_err();
    assert_eq!(
        second.as_database_error().unwrap().constraint(),
        Some("person_identities_person_id_provider_key")
    );
}
