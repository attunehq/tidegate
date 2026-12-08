//! What the store's tests share beyond the fixture: the test database itself, which each test
//! gets of its own and which is dropped when it ends, and a count of the statements a call sends.
//!
//! The count is of sqlx's own record of each statement it runs: one `tracing` event, with the
//! target `sqlx::query`, when the statement finishes. Each `query!`, `execute`, and `fetch` is
//! one, and so is the tenant transaction's `COMMIT` or `ROLLBACK`. Its `BEGIN` is not: sqlx sends
//! `BEGIN` straight to the connection, unlogged. Neither is the pool's ping before handing out a
//! connection, which is no statement but a sync. So a count here is every statement a call sends
//! but its `BEGIN`: one less than what Postgres's `pg_stat_statements` and the bench count.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tidegate_domain::model::AppDefinition;
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::Interest;
use tracing::{Dispatch, Event, Metadata, Subscriber};

use crate::store_ledger_fixture::{Org, admin, allowed};
use crate::support::TestDatabase;

/// sqlx's target for the event it emits as each statement finishes.
const STATEMENT: &str = "sqlx::query";

/// A subscriber that counts sqlx's statement events and keeps nothing else.
struct Counter(Arc<AtomicUsize>);

impl Subscriber for Counter {
    // Asked each time, so a callsite registered before this subscriber still reaches it.
    fn register_callsite(&self, _: &'static Metadata<'static>) -> Interest {
        Interest::sometimes()
    }

    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.target() == STATEMENT
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        if event.metadata().target() == STATEMENT {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

/// Runs `call` and answers its result with the number of statements it sent but its `BEGIN`
/// (see the module's doc).
///
/// The counter is this thread's default subscriber while `call` runs. A `#[tokio::test]` runs on
/// one thread, and polls the call and its queries there, and nextest runs each test in a process
/// of its own, so nothing else is counted, and nothing leaks into another test.
pub async fn statements<F: Future>(call: F) -> (F::Output, usize) {
    let count = Arc::new(AtomicUsize::new(0));
    let dispatch = Dispatch::new(Counter(Arc::clone(&count)));
    // A guard rather than `with_default`, which would cover only making the future, not
    // polling it.
    let guard = tracing::dispatcher::set_default(&dispatch);
    let answer = call.await;
    drop(guard);
    (answer, count.load(Ordering::SeqCst))
}

#[tokio::test]
async fn a_test_database_is_its_own_and_is_dropped_after() {
    let database = TestDatabase::unmigrated().await;
    let name = database.name.clone();
    let current: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(current, name);

    drop(database);

    let other = TestDatabase::unmigrated().await;
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_database WHERE datname = $1")
        .bind(&name)
        .fetch_one(&other.pool)
        .await
        .unwrap();
    assert_eq!(remaining, 0, "database {name} should have been dropped");
}

#[tokio::test]
async fn counts_each_statement_and_the_commit_but_not_the_begin() {
    let org = Org::new(0).await;
    let pool = &org.database.pool;

    let ((), alone) = statements(async {
        sqlx::query("SELECT 1").execute(pool).await.unwrap();
    })
    .await;
    assert_eq!(alone, 1);

    let ((), transaction) = statements(async {
        let mut transaction = pool.begin().await.unwrap();
        sqlx::query("SELECT 1")
            .execute(&mut *transaction)
            .await
            .unwrap();
        transaction.commit().await.unwrap();
    })
    .await;
    assert_eq!(
        transaction, 2,
        "the SELECT and the COMMIT, but not the BEGIN"
    );

    // A tenant call that reads one thing: finding the person's membership and listing the apps,
    // each on its own, outside a transaction.
    let (apps, call) = statements(org.tenant().apps(&admin())).await;
    assert_eq!(allowed(apps), Vec::<AppDefinition>::new());
    assert_eq!(call, 2);
}
