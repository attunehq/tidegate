//! Clearing what signing in leaves behind, in Postgres: what has run out goes, what is in use
//! stays, and agents that go unused go too, once another registers a day later or there are too
//! many. That a row that has run out is refused before it is cleared, and that letting an agent in
//! again starts its day over, are `store_accounts`'.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use sqlx::PgPool;
use tidegate_domain::credentials::{CLIENT_LIFETIME_MS, MAX_UNUSED_CLIENTS};
use tidegate_domain::num::Timestamp;
use tidegate_store::clearing::{CLEAR_BATCH, Cleared, clear};

use crate::store_ledger_fixture::wait_for_a_lock_wait;
use crate::support::TestDatabase;

/// The time each test clears at: 2026-12-01T00:00Z.
const NOW: i64 = 1_796_083_200_000;

/// Runs each of `statements`.
async fn run(pool: &PgPool, statements: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(statements.to_owned()))
        .execute(pool)
        .await
        .unwrap();
}

/// A database with an organization, `org`, and a person in it, `user`.
async fn database() -> TestDatabase {
    let database = TestDatabase::new().await;
    run(
        &database.pool,
        "INSERT INTO tenants (id, name, admins, last_change) VALUES ('org', 'Test', 1, 0);
         INSERT INTO people (id, email, created_at) VALUES ('user', 'ada@example.test', 0);
         INSERT INTO memberships (tenant_id, person_id, role) VALUES ('org', 'user', 'admin');",
    )
    .await;
    database
}

/// Registers `count` agents, `{name}-1` on, a millisecond apart, the first at `first`.
async fn register(pool: &PgPool, name: &str, count: i64, first: i64) {
    run(
        pool,
        &format!(
            "INSERT INTO oauth_clients (id, name, redirect_uris, created_at)
             SELECT '{name}-' || n, 'Agent', '[]', {first} + n - 1
             FROM generate_series(1, {count}) n"
        ),
    )
    .await;
}

/// Lets the agent `client` in, until `expires_at`.
async fn grant(pool: &PgPool, client: &str, expires_at: i64) {
    run(
        pool,
        &format!(
            "INSERT INTO oauth_grants (id, client_id, tenant_id, person_id, access_hash,
               access_expires_at, refresh_hash, expires_at, created_at)
             VALUES ('{client}', '{client}', 'org', 'user', 'a-{client}', 0, 'r-{client}',
               {expires_at}, 0)"
        ),
    )
    .await;
}

/// Issues the agent `client` a code, good until `expires_at`.
async fn issue_code(pool: &PgPool, client: &str, expires_at: i64) {
    run(
        pool,
        &format!(
            "INSERT INTO oauth_codes (hash, client_id, tenant_id, person_id, redirect_uri,
               code_challenge, expires_at)
             VALUES ('{client}', '{client}', 'org', 'user', '', '', {expires_at})"
        ),
    )
    .await;
}

/// The keys of `table`, in order.
async fn keys(pool: &PgPool, table: &str, key: &str) -> Vec<String> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT {key} FROM {table} ORDER BY 1"
    )))
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Clears at `now`, until nothing is left to clear.
async fn clear_at(pool: &PgPool, now: i64) -> Cleared {
    clear(pool, Timestamp::try_from(now).unwrap(), &|| false)
        .await
        .unwrap()
}

/// Clears at [`NOW`], until nothing is left to clear.
async fn clear_now(pool: &PgPool) -> Cleared {
    clear_at(pool, NOW).await
}

/// Makes a session, a link, a code, and a grant good until `expires_at`, each with the key `key`.
async fn sign_ins(pool: &PgPool, key: &str, expires_at: i64) {
    run(
        pool,
        &format!(
            "INSERT INTO sessions (hash, person_id, created_at, expires_at)
             VALUES ('{key}', 'user', 0, {expires_at});
             INSERT INTO identity_links (state_hash, person_id, provider, expires_at)
             VALUES ('{key}', 'user', 'github', {expires_at});
             INSERT INTO oauth_clients (id, name, redirect_uris, created_at)
             VALUES ('{key}', 'Agent', '[]', 0);"
        ),
    )
    .await;
    issue_code(pool, key, expires_at).await;
    grant(pool, key, expires_at).await;
}

/// The keys of the sessions, links, codes, and grants left.
async fn left(pool: &PgPool) -> [Vec<String>; 4] {
    [
        keys(pool, "sessions", "hash").await,
        keys(pool, "identity_links", "state_hash").await,
        keys(pool, "oauth_codes", "hash").await,
        keys(pool, "oauth_grants", "id").await,
    ]
}

#[tokio::test]
async fn clears_what_has_run_out_and_only_that() {
    let database = database().await;
    let pool = &database.pool;
    sign_ins(pool, "live", NOW + 1).await;
    sign_ins(pool, "over", NOW).await;

    assert_eq!(
        clear_now(pool).await,
        Cleared {
            sessions: 1,
            links: 1,
            codes: 1,
            grants: 1,
            clients: 0,
        }
    );

    assert_eq!(left(pool).await, [["live"]; 4]);
    // The agent whose code and grant ran out may come back: no other has registered since.
    assert_eq!(keys(pool, "oauth_clients", "id").await, ["live", "over"]);
    assert_eq!(clear_now(pool).await, Cleared::default());
}

#[tokio::test]
async fn clearing_leaves_what_another_call_holds_and_never_waits_for_it() {
    let database = database().await;
    let pool = &database.pool;
    sign_ins(pool, "held", NOW - 1).await;
    sign_ins(pool, "over", NOW).await;
    let mut holding = pool.begin().await.unwrap();
    for held in [
        "SELECT 1 FROM sessions WHERE hash = 'held' FOR UPDATE",
        "SELECT 1 FROM identity_links WHERE state_hash = 'held' FOR UPDATE",
        "SELECT 1 FROM oauth_codes WHERE hash = 'held' FOR UPDATE",
        "SELECT 1 FROM oauth_grants WHERE id = 'held' FOR UPDATE",
    ] {
        sqlx::query(held).execute(&mut *holding).await.unwrap();
    }

    tokio::time::timeout(Duration::from_secs(5), clear_now(pool))
        .await
        .expect("it doesn't wait");

    assert_eq!(left(pool).await, [["held"]; 4]);
    holding.rollback().await.unwrap();
    clear_now(pool).await;
    assert_eq!(left(pool).await, [const { Vec::<String>::new() }; 4]);
}

/// How many agents are kept whose id starts with `name`, and when the oldest registered.
async fn kept(pool: &PgPool, name: &str) -> (i64, Option<i64>) {
    sqlx::query_as("SELECT count(*), min(created_at) FROM oauth_clients WHERE id LIKE $1 || '-%'")
        .bind(name)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn an_unused_agent_goes_once_another_registers_a_day_after_it_was_last_used() {
    let database = database().await;
    let pool = &database.pool;
    // All registered long ago: one no one let in, one whose access ends now, and two in use.
    register(pool, "never", 1, 0).await;
    register(pool, "ended", 1, 0).await;
    grant(pool, "ended-1", NOW).await;
    register(pool, "used", 2, 0).await;
    grant(pool, "used-1", 2 * NOW).await;
    issue_code(pool, "used-2", 2 * NOW).await;
    let agents = async || keys(pool, "oauth_clients", "id").await;
    let all = ["ended-1", "never-1", "used-1", "used-2"];

    assert_eq!(clear_now(pool).await.clients, 0);
    assert_eq!(agents().await, all);
    // However long ago that was, while no other registers.
    let years = 1_000 * CLIENT_LIFETIME_MS;
    assert_eq!(clear_at(pool, NOW + years).await, Cleared::default());
    // Nor when one does within the day.
    register(pool, "x-soon", 1, NOW + CLIENT_LIFETIME_MS - 1).await;
    assert_eq!(clear_at(pool, NOW + years).await, Cleared::default());

    register(pool, "x-later", 1, NOW + CLIENT_LIFETIME_MS).await;
    assert_eq!(clear_at(pool, NOW + years).await.clients, 2);
    assert_eq!(
        agents().await,
        ["used-1", "used-2", "x-later-1", "x-soon-1"]
    );
}

#[tokio::test]
async fn an_agent_the_build_before_let_in_is_unused_only_from_when_its_access_ends() {
    let database = database().await;
    let pool = &database.pool;
    register(pool, "agent", 1, NOW).await;
    clear_now(pool).await;
    let ends = NOW + 5 * CLIENT_LIFETIME_MS;
    // As that build does, without a word of it to the agent's own row.
    grant(pool, "agent-1", ends).await;
    clear_now(pool).await;

    register(pool, "other", 1, ends).await;
    let cleared = clear_at(pool, ends).await;

    assert_eq!((cleared.grants, cleared.clients), (1, 0));
    register(pool, "another", 1, ends + CLIENT_LIFETIME_MS).await;
    // With the other, unused from when it was first looked at.
    assert_eq!(clear_at(pool, ends + CLIENT_LIFETIME_MS).await.clients, 2);
}

#[tokio::test]
async fn keeps_only_so_many_unused_agents_those_unused_for_the_shortest_time() {
    let database = database().await;
    let pool = &database.pool;
    // The oldest of all: some in use, one of them only until now.
    register(pool, "used", 3, 0).await;
    grant(pool, "used-1", NOW + 1).await;
    issue_code(pool, "used-2", NOW + 1).await;
    grant(pool, "used-3", NOW).await;
    // More than are kept, by more than one batch, a while before.
    let over = CLEAR_BATCH + 5;
    register(pool, "unused", MAX_UNUSED_CLIENTS + over, NOW - 100_000).await;

    let cleared = clear_at(pool, NOW - 1).await;

    assert_eq!(i64::try_from(cleared.clients).unwrap(), over);
    let oldest = NOW - 100_000 + over;
    assert_eq!(
        kept(pool, "unused").await,
        (MAX_UNUSED_CLIENTS, Some(oldest)),
        "of those noted at once, the ones registered longest ago went"
    );
    // Exactly as many as are kept: none goes, until one more is unused.
    assert_eq!(clear_at(pool, NOW - 1).await, Cleared::default());
    assert_eq!(clear_now(pool).await.clients, 1);
    assert_eq!(
        kept(pool, "unused").await,
        (MAX_UNUSED_CLIENTS - 1, Some(oldest + 1))
    );
    assert_eq!(kept(pool, "used").await, (3, Some(0)));
}

#[tokio::test]
async fn an_agent_let_in_as_a_batch_runs_is_kept_and_the_rest_go_with_the_next_clearing() {
    let database = database().await;
    let pool = &database.pool;
    register(pool, "agent", MAX_UNUSED_CLIENTS + 2, 0).await;
    // A trigger that makes a batch wait after it has begun, so that it doesn't see what is written
    // from then on, while the test holds the advisory lock.
    run(
        pool,
        "CREATE FUNCTION pause_delete() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           PERFORM pg_advisory_xact_lock(1);
           RETURN NULL;
         END $$;
         CREATE TRIGGER pause BEFORE DELETE ON oauth_clients
           FOR EACH STATEMENT EXECUTE FUNCTION pause_delete();",
    )
    .await;
    let mut holding = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(1)")
        .execute(&mut *holding)
        .await
        .unwrap();
    let clearing = {
        let pool = pool.clone();
        tokio::spawn(async move { clear_now(&pool).await })
    };
    wait_for_a_lock_wait(pool).await;

    // Someone lets in the oldest, the first the batch would delete, through the build before.
    issue_code(pool, "agent-1", NOW + 1).await;
    holding.rollback().await.unwrap();

    assert_eq!(clearing.await.unwrap(), Cleared::default());
    assert_eq!(kept(pool, "agent").await, (MAX_UNUSED_CLIENTS + 2, Some(0)));
    assert_eq!(clear_now(pool).await.clients, 1);
    assert_eq!(keys(pool, "oauth_codes", "client_id").await, ["agent-1"]);
}

#[tokio::test]
async fn stops_between_batches_once_told_to_and_the_next_clearing_goes_on() {
    let database = database().await;
    let pool = &database.pool;
    register(pool, "agent", MAX_UNUSED_CLIENTS + 2 * CLEAR_BATCH + 1, 0).await;
    // One question before each table's first batch, all empty, one before the first batch of agents
    // in use again, there being none, and one before each batch it marks as unused; then one before
    // each batch it deletes: the answer to the third of those is to stop.
    let marked = u32::try_from((MAX_UNUSED_CLIENTS + 2 * CLEAR_BATCH) / CLEAR_BATCH + 1).unwrap();
    let asked = AtomicU32::new(0);
    let stopping = || asked.fetch_add(1, Ordering::Relaxed) >= 4 + 1 + marked + 2;

    let cleared = clear(pool, Timestamp::try_from(NOW).unwrap(), &stopping)
        .await
        .unwrap();

    assert_eq!(cleared.clients, 2 * CLEAR_BATCH.unsigned_abs());
    assert_eq!(clear_now(pool).await.clients, 1);
}

#[tokio::test]
async fn replicas_clearing_at_once_never_wait_for_each_other_or_clear_more_than_one_would() {
    let database = database().await;
    let pool = &database.pool;
    let over = 2 * CLEAR_BATCH;
    register(pool, "agent", MAX_UNUSED_CLIENTS + over, NOW - 500_000).await;
    // The oldest is held, as another replica's batch holds it.
    let mut holding = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM oauth_clients WHERE id = 'agent-1' FOR UPDATE")
        .execute(&mut *holding)
        .await
        .unwrap();

    let (one, other) = tokio::join!(clear_now(pool), clear_now(pool));

    assert_eq!(
        i64::try_from(one.clients + other.clients).unwrap(),
        over - 1
    );
    holding.rollback().await.unwrap();
    assert_eq!(clear_now(pool).await.clients, 1);
}
