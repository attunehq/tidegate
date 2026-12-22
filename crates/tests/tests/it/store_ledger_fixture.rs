//! What the ledger, access, tenant, and concurrency tests share: an organization of the test's
//! own, with an admin and a member, in a database of the test's own, on a clock the test sets.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use rand::RngExt;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sqlx::{Connection, PgConnection, PgPool, Postgres, Transaction};
use tidegate_domain::access::{Caller, Refused};
use tidegate_domain::credentials::hash_key;
use tidegate_domain::defaults::{default_meters, default_prices};
use tidegate_domain::ids::{KeyHash, PersonId, TenantId};
use tidegate_domain::model::{KeyRole, MeterDefinition, Price};
use tidegate_domain::num::Timestamp;
use tidegate_store::clock::{Clock, RawClock};
use tidegate_store::defaults::{DefaultsError, DefaultsWritten, write_defaults};
use tidegate_store::tenants::{Called, Tenant, Tenants};

use crate::support::TestDatabase;

/// An hour, in milliseconds.
pub const HOUR: i64 = 60 * 60 * 1000;

/// A day, in milliseconds.
pub const DAY: i64 = 24 * HOUR;

/// A moment, in epoch milliseconds, from an RFC 3339 time such as `2026-10-01T00:00:00Z`.
pub fn at(time: &str) -> i64 {
    time.parse::<jiff::Timestamp>()
        .expect("an RFC 3339 time")
        .as_millisecond()
}

/// The start of October 2026, where most tests' clocks start.
pub fn october() -> i64 {
    at("2026-10-01T00:00:00Z")
}

/// A value of a model type, decoded from JSON as the server decodes a request, so each test
/// states its inputs as a caller sends them.
pub fn decode<T: DeserializeOwned>(json: Value) -> T {
    let text = json.to_string();
    serde_json::from_value(json)
        .unwrap_or_else(|error| panic!("expected {text} to decode, but it was refused: {error}"))
}

/// A person to add, decoded from a request that names them by email, as the server decodes it:
/// one named by GitHub login needs GitHub to find its account first, which the store never asks.
pub fn new_member(json: Value) -> tidegate_domain::model::NewMember {
    use tidegate_domain::model::{Addressee, MemberRequest, NewMember};
    let request: MemberRequest = decode(json);
    match request.addressee {
        Addressee::Email(email) => NewMember::by_email(email, request.role, request.mail),
        Addressee::GitHub(login) => {
            panic!("a GitHub login, {login}, names no one until GitHub is asked")
        }
    }
}

/// A value as JSON, as the server sends it.
pub fn json_of<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).expect("every wire type encodes")
}

/// Asserts that `actual`, as JSON, has every field of `expected`, recursively: objects may have
/// more fields than expected, and arrays must have the same length, each element matching.
pub fn assert_matches<T: Serialize>(actual: &T, expected: &Value) {
    let actual = json_of(actual);
    assert!(
        matches(&actual, expected),
        "expected\n  {actual}\nto match\n  {expected}"
    );
}

fn matches(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => expected
            .iter()
            .all(|(key, value)| actual.get(key).is_some_and(|actual| matches(actual, value))),
        (Value::Array(actual), Value::Array(expected)) => {
            actual.len() == expected.len()
                && actual
                    .iter()
                    .zip(expected)
                    .all(|(actual, expected)| matches(actual, expected))
        }
        (actual, expected) => actual == expected,
    }
}

/// The answer of a call the tenant let through, failing the test if it failed or was refused.
pub fn allowed<T>(called: Called<T>) -> T {
    match called {
        Ok(Ok(answer)) => answer,
        Ok(Err(refused)) => panic!("the call was refused: {refused:?}"),
        Err(error) => panic!("the call failed: {error:?}"),
    }
}

/// Whether the tenant let a call through, or refused it, failing the test if it failed.
pub fn refusal<T>(called: Called<T>) -> Result<(), Refused> {
    match called {
        Ok(answer) => answer.map(|_| ()),
        Err(error) => panic!("the call failed: {error:?}"),
    }
}

/// A clock a test sets.
#[derive(Clone, Debug, Default)]
pub struct TestClock(Arc<AtomicI64>);

impl TestClock {
    /// Sets the time.
    pub fn set(&self, now: i64) {
        self.0.store(now, Ordering::SeqCst);
    }

    /// Moves the time on.
    pub fn advance(&self, by: i64) {
        self.0.fetch_add(by, Ordering::SeqCst);
    }

    /// The time.
    pub fn get(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

impl RawClock for TestClock {
    fn now(&self) -> Timestamp {
        Timestamp::try_from(self.get()).expect("the test clock is within the model's times")
    }
}

/// The admin every test organization has.
pub fn admin_id() -> PersonId {
    decode(Value::from("user_admin"))
}

/// The member, who only reads, every test organization has.
pub fn member_id() -> PersonId {
    decode(Value::from("user_member"))
}

/// The admin, as a caller.
pub fn admin() -> Caller {
    crate::support::session_caller(admin_id())
}

/// The member, as a caller.
pub fn member() -> Caller {
    crate::support::session_caller(member_id())
}

/// The hash a key named `name` is created with by [`create_key`].
pub fn hash_of(name: &str) -> KeyHash {
    hash_key(name)
}

/// A new organization in the database, with the admin and the member in it.
pub async fn new_organization(pool: &PgPool) -> TenantId {
    organization(
        pool,
        "INSERT INTO tenants (id, name, admins, last_change) VALUES ($1, 'Test', 1, 0)",
    )
    .await
}

/// A new organization made by `insert`, with the admin and the member in it.
async fn organization(pool: &PgPool, insert: &'static str) -> TenantId {
    let suffix: u64 = rand::rng().random();
    let id: TenantId = decode(Value::from(format!("org_test{suffix:016x}")));
    sqlx::query(insert)
        .bind(id.as_str())
        .execute(pool)
        .await
        .unwrap();
    for (person, role, name) in [
        (admin_id(), "admin", "Ada Admin"),
        (member_id(), "member", "Max Member"),
    ] {
        sqlx::query(
            "INSERT INTO people (id, email, name, created_at) VALUES ($1, $2, $3, 0)
             ON CONFLICT DO NOTHING",
        )
        .bind(person.as_str())
        .bind(format!("{role}@example.test"))
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO memberships (tenant_id, person_id, role) VALUES ($1, $2, $3)")
            .bind(id.as_str())
            .bind(person.as_str())
            .bind(role)
            .execute(pool)
            .await
            .unwrap();
    }
    id
}

/// Creates a key, as the admin, whose id and name are `name`, and returns the caller that bears
/// it. `app` must be defined already; without one the key is the organization's. Without an
/// `environment` it spends in production.
pub async fn create_key(
    tenant: &Tenant<'_>,
    name: &str,
    role: KeyRole,
    app: Option<&str>,
    environment: Option<&str>,
) -> Caller {
    let mut request = serde_json::json!({ "name": name, "role": role, "app": app });
    if let Some(environment) = environment {
        request["environment"] = Value::from(environment);
    }
    let created = allowed(
        tenant
            .create_key(
                &admin(),
                &decode(Value::from(name)),
                &hash_of(name),
                &decode(request),
            )
            .await,
    );
    if let Err(error) = created {
        panic!("creating key {name}: {error:?}");
    }
    Caller::Key(hash_of(name))
}

/// An organization of the test's own, in a database of its own, on a clock it sets.
pub struct Org {
    /// The database. It is dropped with the organization.
    pub database: TestDatabase,
    /// Every tenant, on the test's clock.
    pub tenants: Tenants,
    /// The organization's id.
    pub id: TenantId,
    /// The test's clock.
    pub clock: TestClock,
}

impl Org {
    /// A new organization, with its clock at `now`.
    pub async fn new(now: i64) -> Self {
        let database = TestDatabase::new().await;
        let clock = TestClock::default();
        clock.set(now);
        let tenants = Tenants::new(database.pool.clone(), Clock::new(clock.clone()));
        let id = new_organization(&database.pool).await;
        Self {
            database,
            tenants,
            id,
            clock,
        }
    }

    /// The organization's tenant.
    pub fn tenant(&self) -> Tenant<'_> {
        self.tenants.get(self.id.clone())
    }
}

/// Every spend row whose quantity isn't the sum of its charges' amounts, described, in every
/// tenant: none, while the ledger keeps its books.
pub async fn spend_off_its_charges(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT s.budget_id || ' at ' || s.window_start || ' ' || s.split::text || ': '
                || s.quantity || ', against charges of ' || coalesce(sum(c.amount), 0)
         FROM spend s
         LEFT JOIN charges c
           ON c.tenant_id = s.tenant_id AND c.budget_id = s.budget_id
           AND c.window_start = s.window_start AND c.split = s.split
         GROUP BY s.tenant_id, s.budget_id, s.window_start, s.split, s.quantity
         HAVING s.quantity <> coalesce(sum(c.amount), 0)
         ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Every charge that isn't what its line adds to its budget, described: the line's quantity
/// (settled, or else estimated) for a budget in units, or its cost at its meter's price when it
/// was reserved, at the rate of the step of the price's tiers its reservation reached, rounded
/// up, for one in micro-dollars. None, once the reconciling job has passed
/// over every budget since the last change.
pub async fn charges_off_their_lines(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT c.budget_id || ' charges ' || c.reservation_id || ' ' || c.meter_id || ' '
                || c.amount || ', not ' || coalesce(w.amount::text, 'unpriced')
         FROM charges c
         JOIN budgets b ON b.tenant_id = c.tenant_id AND b.id = c.budget_id
         JOIN reservation_lines l
           ON l.tenant_id = c.tenant_id AND l.reservation_id = c.reservation_id
           AND l.meter_id = c.meter_id
         JOIN reservations r ON r.tenant_id = c.tenant_id AND r.id = c.reservation_id
         CROSS JOIN LATERAL (
           SELECT CASE WHEN b.meter_id IS NOT NULL
                    THEN coalesce(l.actual, l.estimate)::numeric
                    ELSE (SELECT ceil(coalesce(l.actual, l.estimate)::numeric
                                      * coalesce(p.tier_microdollars[s.step], p.microdollars)
                                      / coalesce(p.tier_units[s.step], p.units))
                          FROM tenant_prices p
                          CROSS JOIN LATERAL (
                            SELECT price_step(c.tenant_id, c.reservation_id, c.meter_id,
                                              r.reserved_at) AS step
                          ) s
                          WHERE p.tenant_id = c.tenant_id AND p.meter_id = c.meter_id
                            AND p.starts_at <= r.reserved_at
                          ORDER BY p.starts_at DESC LIMIT 1)
                  END AS amount
         ) w
         WHERE w.amount IS DISTINCT FROM c.amount
         ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Locks a budget's spend rows until the transaction it answers ends, so a statement that
/// posts to them waits there, holding whatever it wrote before, until the test lets it go.
pub async fn hold_spend(
    pool: &PgPool,
    tenant: &TenantId,
    budget: &str,
) -> Transaction<'static, Postgres> {
    let mut holding = pool.begin().await.unwrap();
    let held =
        sqlx::query("SELECT 1 FROM spend WHERE tenant_id = $1 AND budget_id = $2 FOR UPDATE")
            .bind(tenant.as_str())
            .bind(budget)
            .fetch_all(&mut *holding)
            .await
            .unwrap();
    assert!(!held.is_empty(), "{budget} has no spend row to hold");
    holding
}

/// Waits until a session on the test's database waits on a lock another session holds.
pub async fn wait_for_a_lock_wait(pool: &PgPool) {
    wait_for_lock_waits(pool, 1).await;
}

/// Waits until `sessions` sessions on the test's database wait on locks others hold.
pub async fn wait_for_lock_waits(pool: &PgPool, sessions: i64) {
    let mut connection = pool.acquire().await.unwrap();
    for _ in 0..500 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(&mut *connection)
        .await
        .unwrap();
        if waiting >= sessions {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("fewer than {sessions} sessions waited on a lock within five seconds");
}

/// How many deadlocks Postgres broke in the test's database, once its sessions have ended
/// ([`observe_once_closed`]).
pub async fn deadlocks_once_closed(database: &TestDatabase, pools: &[PgPool]) -> i64 {
    let mut observer = observe_once_closed(database, pools).await;
    let deadlocks: Option<i64> = sqlx::query_scalar(
        "SELECT deadlocks FROM pg_stat_database WHERE datname = current_database()",
    )
    .fetch_one(&mut observer)
    .await
    .unwrap();
    deadlocks.unwrap_or(0)
}

/// A session that reads the test database's statistics once they are all in. Each session reports
/// its own as it ends, so this closes `pools` and the database's own pool, and waits until every
/// session has ended: the test makes no call after it.
pub async fn observe_once_closed(database: &TestDatabase, pools: &[PgPool]) -> PgConnection {
    for pool in pools {
        pool.close().await;
    }
    database.pool.close().await;
    let mut observer = PgConnection::connect(&database.url()).await.unwrap();
    for _ in 0..500 {
        let others: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND pid <> pg_backend_pid()",
        )
        .fetch_one(&mut observer)
        .await
        .unwrap();
        if others == 0 {
            return observer;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the test's sessions did not end within five seconds");
}

/// Writes the build's defaults to `pool` at `now`, as `tidegate migrate` does, with one more
/// default meter: `acme.tokens`, as vendor `acme` counts `tokens`, listed at each of `prices`, a
/// start, then the cost of a number of units in micro-dollars, then that number.
pub async fn list_prices(
    pool: &PgPool,
    prices: &[(i64, u64, u64)],
    now: i64,
) -> Result<DefaultsWritten, DefaultsError> {
    let mut meters = default_meters().unwrap();
    meters.push(decode::<MeterDefinition>(serde_json::json!({
        "id": "acme.tokens",
        "vendor": "acme",
        "vendorMeter": "tokens",
    })));
    let mut listed = default_prices().unwrap();
    listed.extend(prices.iter().map(|&(starts_at, microdollars, units)| {
        decode::<Price>(serde_json::json!({
            "meter": "acme.tokens",
            "startsAt": starts_at,
            "microdollars": microdollars,
            "units": units,
        }))
    }));
    write_defaults(pool, &meters, &listed, Timestamp::new(now).unwrap()).await
}

/// Makes `count` reservations of `tenant`'s, a millisecond apart from `first` on, each of 1 unit of
/// `meter` and with the labels the SQL `labels` gives for its number, `n`, straight in the
/// database: more than a test has time to make one by one.
pub async fn make_reservations(
    pool: &PgPool,
    tenant: &TenantId,
    meter: &str,
    first: i64,
    count: usize,
    labels: &str,
) {
    // `labels` is the test's own constant.
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "WITH made AS (
           INSERT INTO reservations (tenant_id, id, environment, labels, reserved_at)
           SELECT $1, 'made-' || n, 'production', {labels}, $3 + n - 1
           FROM generate_series(1, $4) n
           RETURNING tenant_id, id
         )
         INSERT INTO reservation_lines (tenant_id, reservation_id, meter_id, estimate)
         SELECT tenant_id, id, $2, 1 FROM made"
    )))
    .bind(tenant.as_str())
    .bind(meter)
    .bind(first)
    .bind(i64::try_from(count).unwrap())
    .execute(pool)
    .await
    .unwrap();
}

/// Labels for [`make_reservations`]: a member of its own on each reservation, `m00001` on.
pub const MEMBER_EACH: &str = "jsonb_build_object('member', 'm' || lpad(n::text, 5, '0'))";

/// Labels for [`make_reservations`]: 16 long keys of its own on each reservation, the most one
/// carries, which take [`LABEL_KEYS_BYTES`] of a spend report at least.
pub const LABEL_KEYS_OF_ITS_OWN: &str =
    "(SELECT jsonb_object_agg(rpad(n || '-' || k || '-', 64, 'k'), 'v')
   FROM generate_series(1, 16) k WHERE n > 0)";

/// See [`LABEL_KEYS_OF_ITS_OWN`].
pub const LABEL_KEYS_BYTES: usize = 16 * (64 + 256);
