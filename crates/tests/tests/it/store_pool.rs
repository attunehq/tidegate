//! The server's pool: each connection carries Tidegate's name and timeouts, and a connection
//! that died while idle fails one call as a lost connection and is then replaced.

use std::time::Duration;

use sqlx::PgPool;
use tidegate_store::migrations::REQUIRED_VERSION;
use tidegate_store::pool::{self, DatabaseConfig};

use crate::support::TestDatabase;

fn pool_with(database: &TestDatabase, pool_size: u32, timeout: Duration) -> PgPool {
    pool::connect(&DatabaseConfig {
        url: database.url(),
        pool_size,
        timeout,
    })
    .unwrap()
}

#[tokio::test]
async fn each_connection_names_itself_and_bounds_waits_by_the_timeout() {
    let database = TestDatabase::unmigrated().await;
    let pool = pool_with(&database, 2, Duration::from_millis(1500));

    let settings: (String, String, String, String) = sqlx::query_as(
        "SELECT current_setting('application_name'), current_setting('lock_timeout'), \
                current_setting('statement_timeout'), \
                current_setting('idle_in_transaction_session_timeout')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    // Named for the schema version this build needs, which is how a later version's migration
    // tells whether a replica of this build is still connected.
    assert_eq!(
        settings,
        (
            format!("tidegate-{REQUIRED_VERSION}"),
            "1500ms".to_owned(),
            "1500ms".to_owned(),
            "1500ms".to_owned()
        )
    );
}

#[tokio::test]
async fn a_connection_that_died_while_idle_fails_one_call_as_lost_and_the_next_gets_a_new_one() {
    let database = TestDatabase::unmigrated().await;
    let pool = pool_with(&database, 1, Duration::from_secs(5));
    let first: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&pool)
        .await
        .unwrap();

    // As a Postgres restart or failover ends every connection.
    let ended: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
        .bind(first)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(ended);

    // No ping before use: the call that gets the dead connection fails, as one whose connection
    // died after a ping would, and the failure is the connection's, which the server answers
    // with a 503 to retry.
    let failed = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
        .fetch_one(&pool)
        .await
        .unwrap_err();
    assert!(pool::lost_connection(&failed), "{failed:?}");

    let next: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&pool)
        .await
        .expect("the next call gets a live connection");
    assert_ne!(next, first);
}

#[tokio::test]
async fn a_statement_that_fails_on_a_live_connection_is_not_a_lost_connection() {
    let database = TestDatabase::unmigrated().await;
    let pool = pool_with(&database, 1, Duration::from_millis(200));

    for sql in [
        "SELECT pg_sleep(5)",
        "SELECT 1/0",
        "SELECT * FROM no_such_table",
    ] {
        let failed = sqlx::query(sql).execute(&pool).await.unwrap_err();
        assert!(!pool::lost_connection(&failed), "{sql}: {failed:?}");
    }
}
