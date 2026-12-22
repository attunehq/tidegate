//! The operating guide's queries (`docs/operating.md`), run against the schema the migrations
//! make, so a schema change that breaks one fails here rather than during an incident. So does
//! the deployment guide's query for emails on file that break the email rule.
//!
//! The budgets query works out each budget's current window in SQL, so it must agree with the
//! domain's window rule (`rules::windows::window_at`) on every kind of window. The tenant is
//! seeded with plain SQL, as the ledger leaves its rows: each charged budget's spend sits in the
//! window the rule gives, so a query that puts a window anywhere else misses its spend.

use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgPool};
use tidegate_domain::ending::erased_email;
use tidegate_domain::ids::{Email, PersonId};
use tidegate_domain::model::WindowLength;
use tidegate_domain::num::Timestamp;
use tidegate_domain::rules::windows::window_at;
use tidegate_store::clock::Clock;

use tidegate_domain::model::{BudgetStatus, KeyRole};

use crate::store_ledger_fixture::{Org, allowed, create_key, decode, json_of};
use crate::support::{TestDatabase, accept};

const OPERATING: &str = include_str!("../../../../docs/operating.md");
const DEPLOY: &str = include_str!("../../../../docs/deploy.md");

const HOUR: i64 = 60 * 60 * 1000;
const DAY: i64 = 24 * HOUR;

/// The body of every fenced `sql` block in the operating guide, in order.
fn queries() -> Vec<&'static str> {
    queries_in(OPERATING)
}

/// The body of every fenced `sql` block in `guide`, in order.
fn queries_in(guide: &'static str) -> Vec<&'static str> {
    let mut blocks = Vec::new();
    let mut rest = guide;
    while let Some(open) = rest.find("```sql\n") {
        let body = &rest[open + "```sql\n".len()..];
        let Some(close) = body.find("```") else {
            break;
        };
        blocks.push(&body[..close]);
        rest = &body[close + 3..];
    }
    blocks
}

/// The operating guide's query that starts with `start`.
fn query_starting(start: &str) -> &'static str {
    queries()
        .into_iter()
        .find(|sql| sql.starts_with(start))
        .unwrap_or_else(|| panic!("the operating guide has no query starting {start:?}"))
}

fn budgets_query() -> &'static str {
    query_starting("-- Each budget's spend in its current window")
}

fn charges_query() -> &'static str {
    query_starting("-- Each budget's spend in each window, against what its charges add up to")
}

fn instant(text: &str) -> i64 {
    text.parse::<jiff::Timestamp>().unwrap().as_millisecond()
}

/// `at` a year earlier in UTC, as JavaScript's `setUTCFullYear(year - 1)` makes it: February
/// 29 becomes March 1.
fn a_year_before(at: i64) -> i64 {
    let civil = TimeZone::UTC.to_datetime(jiff::Timestamp::from_millisecond(at).unwrap());
    let year = civil.year() - 1;
    let date = Date::new(year, civil.month(), civil.day())
        .unwrap_or_else(|_| Date::new(year, 3, 1).unwrap());
    TimeZone::UTC
        .to_timestamp(date.to_datetime(civil.time()))
        .unwrap()
        .as_millisecond()
}

/// A budget as the seed defines it.
struct Budget {
    id: &'static str,
    meter: &'static str,
    length: WindowLength,
    anchor: Option<i64>,
    split_by: Value,
}

/// What was seeded at `now`: the tenant, and each budget with the spend in its window.
struct Seeded {
    tenant: &'static str,
    budgets: Vec<(Budget, Vec<(Value, i64)>)>,
    now: i64,
}

fn duration(milliseconds: i64) -> WindowLength {
    accept(&json!({"_tag": "Duration", "milliseconds": milliseconds}).to_string())
}

fn months(count: u32) -> WindowLength {
    accept(&json!({"_tag": "Months", "count": count}).to_string())
}

/// The window that holds `now` of a budget charged at `now` (or never, if `charged` is false),
/// as the ledger finds it: from the budget's anchor, or else its first charge.
fn window_start(budget: &Budget, charged: bool, now: i64) -> Option<i64> {
    let anchor = budget.anchor.or(charged.then_some(now))?;
    Some(
        window_at(
            budget.length,
            Timestamp::new(anchor).unwrap(),
            Timestamp::new(now).unwrap(),
        )
        .start,
    )
}

/// Runs a seeding statement with its parameters given as JSON: strings bind as `text`, numbers
/// as `bigint`, objects and arrays as `jsonb`, and null as a `bigint` null, since every null the
/// seed writes is a time or a quantity.
async fn execute(pool: &PgPool, sql: &str, binds: &[Value]) {
    let mut query = sqlx::query(AssertSqlSafe(sql.to_owned()));
    for bind in binds {
        query = match bind {
            Value::Null => query.bind(None::<i64>),
            Value::String(text) => query.bind(text.clone()),
            Value::Number(number) => query.bind(number.as_i64().unwrap()),
            Value::Bool(_) | Value::Array(_) | Value::Object(_) => {
                query.bind(sqlx::types::Json(bind.clone()))
            }
        };
    }
    query
        .execute(pool)
        .await
        .unwrap_or_else(|error| panic!("seeding failed on {sql}: {error}"));
}

/// A tenant whose rows read as the ledger would leave them at `now`: two meters, budgets with
/// every kind of window, a key, two reservations (one settled) charged to every budget of the
/// `tokens` meter, and a little history.
async fn seed(pool: &PgPool, now: i64) -> Seeded {
    let tenant = "org_operating";
    execute(
        pool,
        // One admin, and the three changes below.
        "INSERT INTO tenants (id, name, admins, last_change) VALUES ($1, 'Operating', 1, 3)",
        &[json!(tenant)],
    )
    .await;
    execute(
        pool,
        "INSERT INTO people (id, email, name, google_subject, created_at)
         VALUES ('user_admin', 'admin@example.test', 'Ada Admin', 'google-ada', 0)",
        &[],
    )
    .await;
    execute(
        pool,
        "INSERT INTO memberships (tenant_id, person_id, role) VALUES ($1, 'user_admin', 'admin')",
        &[json!(tenant)],
    )
    .await;
    execute(
        pool,
        "INSERT INTO sessions (hash, person_id, created_at, expires_at)
         VALUES (repeat('a', 64), 'user_admin', $1, $2)",
        &[json!(now), json!(now + 30 * DAY)],
    )
    .await;
    for meter in ["tokens", "calls"] {
        execute(
            pool,
            "INSERT INTO meters (tenant_id, id, vendor, vendor_meter) VALUES ($1, $2, 'acme', $2)",
            &[json!(tenant), json!(meter)],
        )
        .await;
    }
    execute(
        pool,
        "INSERT INTO api_keys (tenant_id, id, name, role, hash, app_id, environment, created_at,
                               last_used_at)
         VALUES ($1, 'manager', 'manager', 'manager', repeat('b', 64), NULL, 'production', $2, $2)",
        &[json!(tenant), json!(now)],
    )
    .await;

    let budget = |id, length, anchor| Budget {
        id,
        meter: "tokens",
        length,
        anchor,
        split_by: json!([]),
    };
    let budgets = vec![
        budget("daily", duration(DAY), Some(instant("2026-10-01T00:00Z"))),
        budget(
            "future-anchor",
            duration(7 * DAY + 3 * HOUR),
            Some(now + 100 * DAY),
        ),
        budget("unanchored-hourly", duration(HOUR), None),
        budget("month-end", months(1), Some(instant("2025-01-31T12:00Z"))),
        // A year before an hour from now: this month's window starts after now, so last
        // month's holds it.
        budget(
            "later-this-month",
            months(1),
            Some(a_year_before(now + HOUR)),
        ),
        budget("quarterly", months(3), Some(instant("2030-05-15T08:30Z"))),
        budget("unanchored-monthly", months(1), None),
        Budget {
            split_by: json!(["member"]),
            ..budget("per-member", months(1), Some(instant("2026-01-01T00:00Z")))
        },
        Budget {
            meter: "calls",
            ..budget("never-charged", duration(DAY), None)
        },
        Budget {
            meter: "calls",
            ..budget(
                "anchored-unused",
                months(1),
                Some(instant("2026-03-31T00:00Z")),
            )
        },
    ];

    // r1 reserved 5 tokens for ada and settled at 3; r2 reserved 7 for bob, unsettled.
    for (reservation, member, estimate, actual) in
        [("r1", "ada", 5, Some(3)), ("r2", "bob", 7, None)]
    {
        execute(
            pool,
            "INSERT INTO reservations (tenant_id, id, app_id, environment, labels, reserved_at,
                                       settled_at)
             VALUES ($1, $2, NULL, 'production', $3, $4, $5)",
            &[
                json!(tenant),
                json!(reservation),
                json!({ "member": member }),
                json!(now),
                actual.map_or(Value::Null, |_| json!(now)),
            ],
        )
        .await;
        execute(
            pool,
            "INSERT INTO reservation_lines (tenant_id, reservation_id, meter_id, estimate, actual)
             VALUES ($1, $2, 'tokens', $3, $4)",
            &[
                json!(tenant),
                json!(reservation),
                json!(estimate),
                actual.map_or(Value::Null, |actual| json!(actual)),
            ],
        )
        .await;
    }

    let mut seeded = Vec::new();
    for budget in budgets {
        let charged = budget.meter == "tokens";
        execute(
            pool,
            "INSERT INTO budgets (tenant_id, id, meter_id, limit_quantity, app_id, environment,
                                  labels, split_by, window_length, anchor, first_charged_at,
                                  backfill_allowed, reconcile_due)
             VALUES ($1, $2, $3, 100, NULL, NULL, '{}', $4, $5, $6, $7, false, false)",
            &[
                json!(tenant),
                json!(budget.id),
                json!(budget.meter),
                budget.split_by.clone(),
                serde_json::to_value(budget.length).unwrap(),
                budget.anchor.map_or(Value::Null, |anchor| json!(anchor)),
                if charged { json!(now) } else { Value::Null },
            ],
        )
        .await;
        let spend = if !charged {
            Vec::new()
        } else if budget.split_by == json!([]) {
            vec![(json!({}), 3 + 7)]
        } else {
            vec![(json!({"member": "ada"}), 3), (json!({"member": "bob"}), 7)]
        };
        if let Some(start) = window_start(&budget, charged, now).filter(|_| charged) {
            for (split, quantity) in &spend {
                execute(
                    pool,
                    "INSERT INTO spend (tenant_id, budget_id, window_start, split, quantity)
                     VALUES ($1, $2, $3, $4, $5)",
                    &[
                        json!(tenant),
                        json!(budget.id),
                        json!(start),
                        split.clone(),
                        json!(quantity),
                    ],
                )
                .await;
            }
            for (reservation, member, amount) in [("r1", "ada", 3), ("r2", "bob", 7)] {
                let split = if budget.split_by == json!([]) {
                    json!({})
                } else {
                    json!({ "member": member })
                };
                execute(
                    pool,
                    "INSERT INTO charges (tenant_id, reservation_id, meter_id, budget_id,
                                          window_start, split, amount)
                     VALUES ($1, $2, 'tokens', $3, $4, $5, $6)",
                    &[
                        json!(tenant),
                        json!(reservation),
                        json!(budget.id),
                        json!(start),
                        split,
                        json!(amount),
                    ],
                )
                .await;
            }
        }
        seeded.push((budget, spend));
    }

    for (sequence, actor, change) in [
        (
            1,
            json!({"user": "user_admin"}),
            json!({"_tag": "KeyCreated", "key": {"id": "manager", "name": "manager",
                   "role": "manager", "app": null, "environment": "production"}}),
        ),
        (
            2,
            json!({"key": "manager"}),
            json!({"_tag": "BudgetDefined", "budget": {"id": "daily", "meter": "tokens",
                   "limit": 100}}),
        ),
        (
            3,
            json!({"key": "manager"}),
            json!({"_tag": "LimitChanged", "budget": "daily", "before": 100, "after": 200}),
        ),
    ] {
        execute(
            pool,
            "INSERT INTO changes (tenant_id, sequence, at, actor, change)
             VALUES ($1, $2, $3, $4, $5)",
            &[json!(tenant), json!(sequence), json!(now), actor, change],
        )
        .await;
    }

    Seeded {
        tenant,
        budgets: seeded,
        now,
    }
}

/// A row of the budgets query: the budget, the split, what it spent, and its window's start.
type Row = (String, Option<Value>, i64, Option<i64>);

/// What the budgets query should say of each budget: a row for each split that spent, or one
/// empty row.
fn expected(seeded: &Seeded) -> Vec<Row> {
    let mut rows = Vec::new();
    for (budget, spend) in &seeded.budgets {
        let start = window_start(budget, !spend.is_empty(), seeded.now);
        if spend.is_empty() {
            rows.push((budget.id.to_owned(), None, 0, start));
        }
        for (split, quantity) in spend {
            rows.push((budget.id.to_owned(), Some(split.clone()), *quantity, start));
        }
    }
    rows
}

fn sorted(mut rows: Vec<Row>) -> Vec<Row> {
    rows.sort_by_key(|row| {
        (
            row.0.clone(),
            row.1.as_ref().map(ToString::to_string),
            row.2,
            row.3,
        )
    });
    rows
}

#[tokio::test]
async fn the_operating_guides_queries_each_run_read_only_on_the_schema() {
    let database = TestDatabase::new().await;
    seed(&database.pool, Clock::system().now().get()).await;
    let mut connection = database.pool.acquire().await.unwrap();
    let queries = queries();
    assert!(queries.len() > 10, "found only {}", queries.len());

    for sql in queries {
        // The simple query protocol, as psql sends them: comments and a trailing `;` included.
        sqlx::raw_sql("BEGIN READ ONLY")
            .execute(&mut *connection)
            .await
            .unwrap();
        let ran = sqlx::raw_sql(AssertSqlSafe(sql))
            .execute(&mut *connection)
            .await;
        sqlx::raw_sql("ROLLBACK")
            .execute(&mut *connection)
            .await
            .unwrap();
        if let Err(error) = ran {
            panic!("The operating guide's query failed:\n{sql}\n{error}");
        }
    }
}

#[tokio::test]
async fn spend_against_its_charges_finds_only_spend_its_charges_dont_add_up_to() {
    let database = TestDatabase::new().await;
    let seeded = seed(&database.pool, instant("2026-12-02T03:00:00Z")).await;
    let query = charges_query();
    let mismatched = || async {
        sqlx::query_scalar::<_, String>(AssertSqlSafe(format!(
            "SELECT q.budget_id FROM ({}) q WHERE q.tenant_id = $1",
            query.trim().trim_end_matches(';')
        )))
        .bind(seeded.tenant)
        .fetch_all(&database.pool)
        .await
        .unwrap()
    };

    // Every split's charges add up, matched to their spend by the split's content.
    assert_eq!(mismatched().await, Vec::<String>::new());

    sqlx::query(
        "UPDATE spend SET quantity = quantity + 1
         WHERE budget_id = 'per-member' AND split = '{\"member\": \"bob\"}'",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    assert_eq!(mismatched().await, ["per-member"]);
}

/// The charges query's budgets whose spend doesn't add up, in the tenant.
async fn mismatched(pool: &PgPool, tenant: &str) -> Vec<String> {
    sqlx::query_scalar::<_, String>(AssertSqlSafe(format!(
        "SELECT q.budget_id FROM ({}) q WHERE q.tenant_id = $1",
        charges_query().trim().trim_end_matches(';')
    )))
    .bind(tenant)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn spend_against_its_charges_adds_up_budgets_in_units_and_in_microdollars_as_the_ledger_charges_them()
 {
    let org = Org::new(instant("2026-12-02T03:00:00Z")).await;
    let tenant = org.tenant();
    let manager = create_key(&tenant, "manager", KeyRole::Manager, None, None).await;
    for meter in ["tokens", "minutes"] {
        let definition = decode(json!({ "id": meter, "vendor": "acme", "vendorMeter": meter }));
        allowed(tenant.define_meter(&manager, &definition).await).unwrap();
    }
    // Tokens at 1.5 micro-dollars each, so each reservation's cost rounds, and minutes at 20.
    for (meter, microdollars, units) in [("tokens", 3, 2), ("minutes", 20, 1)] {
        let price = decode(
            json!({ "meter": meter, "startsAt": 0, "microdollars": microdollars, "units": units }),
        );
        allowed(tenant.set_price(&manager, &price).await).unwrap();
    }
    let month = json!({ "_tag": "Months", "count": 1 });
    let anchor = instant("2026-01-01T00:00Z");
    for (id, meters) in [
        ("in-units", json!({ "meters": ["tokens"], "unit": "units" })),
        (
            "in-dollars",
            json!({ "meters": ["tokens", "minutes"], "unit": "microdollars" }),
        ),
    ] {
        let mut definition = json!({
            "id": id, "limit": 100, "labels": {}, "splitBy": ["member"],
            "window": { "length": month, "anchor": anchor },
        });
        definition["meters"] = meters["meters"].clone();
        definition["unit"] = meters["unit"].clone();
        allowed(tenant.define_budget(&manager, &decode(definition)).await).unwrap();
    }
    for (id, tokens, member) in [("r1", 5, "ada"), ("r2", 7, "bob")] {
        let request = decode(json!({
            "id": id, "quantities": { "tokens": tokens, "minutes": 1 }, "labels": { "member": member },
        }));
        allowed(tenant.reserve(&manager, &request).await).unwrap();
    }
    let settle = decode(json!({ "id": "r1", "quantities": { "tokens": 3, "minutes": 1 } }));
    allowed(tenant.settle(&manager, &settle).await).unwrap();

    // 5 tokens settled at 3, so 4.5 micro-dollars counted as 5, and 7 at 10.5 counted as 11, and
    // a minute with each.
    let state = allowed(tenant.budget(&manager, &decode(json!("in-dollars"))).await).unwrap();
    assert_eq!(
        json_of(&state.spend),
        json!([
            { "split": { "member": "ada" }, "quantity": 25, "microdollars": 25, "unpriced": 0 },
            { "split": { "member": "bob" }, "quantity": 31, "microdollars": 31, "unpriced": 0 },
        ])
    );
    let pool = &org.database.pool;
    assert_eq!(
        mismatched(pool, org.id.as_str()).await,
        Vec::<String>::new()
    );

    // And it finds spend that has drifted from its charges.
    sqlx::query(
        "UPDATE spend SET quantity = quantity + 1 WHERE tenant_id = $1 AND budget_id = 'in-dollars'
           AND split = '{\"member\": \"ada\"}'",
    )
    .bind(org.id.as_str())
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(mismatched(pool, org.id.as_str()).await, ["in-dollars"]);
    sqlx::query(
        "UPDATE spend SET quantity = quantity - 1 WHERE tenant_id = $1 AND budget_id = 'in-dollars'
           AND split = '{\"member\": \"ada\"}'",
    )
    .bind(org.id.as_str())
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(
        mismatched(pool, org.id.as_str()).await,
        Vec::<String>::new()
    );

    // Every charge is what its line adds, until one is moved off it, spend and all, which the
    // charges query finds and the spend query doesn't.
    assert_eq!(
        off_their_lines(pool, org.id.as_str()).await,
        Vec::<String>::new()
    );
    sqlx::query(
        "WITH moved AS (
           UPDATE charges SET amount = amount + 2
           WHERE tenant_id = $1 AND budget_id = 'in-dollars' AND reservation_id = 'r2'
             AND meter_id = 'tokens'
           RETURNING window_start, split
         )
         UPDATE spend s SET quantity = s.quantity + 2 FROM moved
         WHERE s.tenant_id = $1 AND s.budget_id = 'in-dollars'
           AND s.window_start = moved.window_start AND s.split = moved.split",
    )
    .bind(org.id.as_str())
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(
        off_their_lines(pool, org.id.as_str()).await,
        ["in-dollars r2 tokens"]
    );
    assert_eq!(
        mismatched(pool, org.id.as_str()).await,
        Vec::<String>::new()
    );
}

/// The charges against their lines query's charges, as `budget reservation meter`, in the
/// tenant.
async fn off_their_lines(pool: &PgPool, tenant: &str) -> Vec<String> {
    sqlx::query_scalar::<_, String>(AssertSqlSafe(format!(
        "SELECT q.budget_id || ' ' || q.reservation_id || ' ' || q.meter_id FROM ({}) q
         WHERE q.tenant_id = $1",
        query_starting("-- Each charge whose amount differs from what its line adds now")
            .trim()
            .trim_end_matches(';')
    )))
    .bind(tenant)
    .fetch_all(pool)
    .await
    .unwrap()
}

// Mid-month; a short month after a long one, where windows anchored on the 31st clamp; a leap
// day; and the very start of a window.
#[tokio::test]
async fn the_budgets_query_puts_each_budgets_spend_in_its_window_mid_month() {
    check_budgets_at("2026-12-02T03:00:00.000Z").await;
}

#[tokio::test]
async fn the_budgets_query_puts_each_budgets_spend_in_its_window_in_a_short_month() {
    check_budgets_at("2027-02-15T00:00:00.000Z").await;
}

#[tokio::test]
async fn the_budgets_query_puts_each_budgets_spend_in_its_window_on_a_leap_day() {
    check_budgets_at("2028-02-29T13:00:00.000Z").await;
}

#[tokio::test]
async fn the_budgets_query_puts_each_budgets_spend_in_its_window_at_a_windows_start() {
    check_budgets_at("2026-03-31T00:00:00.000Z").await;
}

/// Seeds a tenant at `moment` and checks the budgets query, reading the time as `moment`,
/// against the windows and spend the seed put there.
async fn check_budgets_at(moment: &str) {
    let database = TestDatabase::new().await;
    let seeded = seed(&database.pool, instant(moment)).await;
    // The query reads the time from Postgres; here it reads the seed's.
    let query = budgets_query()
        .trim()
        .trim_end_matches(';')
        .replace("now()", &format!("'{moment}'::timestamptz"));

    let found: Vec<Row> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT q.budget, q.split, q.spent,
                (extract(epoch FROM q.window_start_utc) * 1000)::bigint AS start
         FROM ({query}) q
         WHERE q.tenant_id = $1"
    )))
    .bind(seeded.tenant)
    .fetch_all(&database.pool)
    .await
    .unwrap();

    let expected = expected(&seeded);
    assert_eq!(sorted(found), sorted(expected.clone()), "at {moment}");
    // The cases above are only worth checking while the seed has them.
    let rows_of = |budget: &str| expected.iter().filter(|row| row.0 == budget).count();
    assert_eq!(rows_of("per-member"), 2);
    assert!(
        expected
            .iter()
            .any(|row| row.0 == "never-charged" && row.3.is_none())
    );
}

/// A row of the budget history query: the change, the budget, the before and after, and who.
type HistoryRow = (String, String, Option<String>, Option<String>, String);

#[tokio::test]
async fn budget_history_lists_each_status_change_beside_definitions_and_limits() {
    let org = Org::new(instant("2026-12-02T03:00:00Z")).await;
    let tenant = org.tenant();
    let manager = create_key(&tenant, "manager", KeyRole::Manager, None, None).await;
    let meter = decode(json!({ "id": "tokens", "vendor": "acme", "vendorMeter": "tokens" }));
    allowed(tenant.define_meter(&manager, &meter).await).unwrap();
    let definition = decode(json!({
        "id": "daily", "meters": ["tokens"], "unit": "units", "limit": 100, "labels": {},
        "splitBy": [], "window": { "length": { "_tag": "Duration", "milliseconds": DAY }, "anchor": null },
    }));
    allowed(tenant.define_budget(&manager, &definition).await).unwrap();
    let daily = decode(json!("daily"));
    org.clock.advance(1_000);
    allowed(
        tenant
            .set_budget_limit(&manager, &daily, decode(json!(200)))
            .await,
    )
    .unwrap();
    for status in [BudgetStatus::Frozen, BudgetStatus::Archived] {
        org.clock.advance(1_000);
        allowed(tenant.set_budget_status(&manager, &daily, status).await).unwrap();
    }

    let history = queries()
        .into_iter()
        .find(|sql| sql.contains("'BudgetStatusChanged'"))
        .expect("the operating guide's budget history");
    let rows: Vec<HistoryRow> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT q.change, q.budget, q.before, q.after, q.by FROM ({}) q WHERE q.tenant_id = $1",
        history.trim().trim_end_matches(';')
    )))
    .bind(org.id.as_str())
    .fetch_all(&org.database.pool)
    .await
    .unwrap();
    let row = |change: &str, before: Option<&str>, after: Option<&str>| {
        (
            change.to_owned(),
            "daily".to_owned(),
            before.map(str::to_owned),
            after.map(str::to_owned),
            "key manager".to_owned(),
        )
    };
    assert_eq!(
        rows,
        [
            row("BudgetStatusChanged", Some("frozen"), Some("archived")),
            row("BudgetStatusChanged", Some("active"), Some("frozen")),
            row("LimitChanged", Some("100"), Some("200")),
            row("BudgetDefined", None, None),
        ]
    );
}

#[tokio::test]
async fn the_deployment_guide_finds_exactly_the_emails_on_file_that_break_the_email_rule() {
    let database = TestDatabase::new().await;
    let [query] = queries_in(DEPLOY)[..] else {
        panic!("the deployment guide has one query");
    };
    let cases: Value =
        serde_json::from_str(include_str!("../../../../src/email-cases.json")).unwrap();
    let mut expected = Vec::new();
    for (kind, breaks) in [("addresses", false), ("longLocals", true), ("others", true)] {
        for email in cases[kind].as_array().unwrap() {
            let email = email.as_str().unwrap();
            // Postgres text can't hold U+0000, so no such email is on file.
            if email.contains('\0') {
                continue;
            }
            assert_eq!(Email::parse(email).is_err(), breaks, "{email:?}");
            sqlx::query("INSERT INTO people (id, email, created_at) VALUES ($1, $1, 0)")
                .bind(email)
                .execute(&database.pool)
                .await
                .unwrap();
            if breaks {
                expected.push(email.to_owned());
            }
        }
    }

    // Someone erased has an email that isn't an address, on purpose.
    sqlx::query("INSERT INTO people (id, email, created_at) VALUES ('user_gone', $1, 0)")
        .bind(erased_email(&PersonId::parse("user_gone").unwrap()))
        .execute(&database.pool)
        .await
        .unwrap();

    let found: Vec<(String, String, String)> = sqlx::query_as(AssertSqlSafe(query))
        .fetch_all(&database.pool)
        .await
        .unwrap();

    let mut found: Vec<String> = found.into_iter().map(|(_, _, email)| email).collect();
    found.sort_unstable();
    expected.sort_unstable();
    assert_eq!(found, expected);
}
