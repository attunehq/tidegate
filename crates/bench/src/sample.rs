//! The development organization's sample data, for `pnpm dev`: what a small product team's
//! Tidegate looks like after a month, so every page of the app has something to show on a fresh
//! database. `.eph` runs it on every start of the server, after `tools/seed-development.ts` makes
//! the organization and its people.
//!
//! The first run defines three apps, six meters and their prices, a key for each app (and one
//! for the assistant's staging), and seven budgets, as the admin, a day before the history
//! starts. It then reserves and settles the past 30 days of the apps' calls, through the store at
//! the time of each, as `seed`'s history is, so spend, charges, and the budgets' windows are what
//! the server itself would have made. Last, it sets each budget's limit from what its window now
//! holds, so the budgets show a spread: some comfortable, some near their limit, one at it. Each
//! later start does the same for a budget still at the first limit it was given.
//!
//! Every later run only fills in the calls since the last one, so the past 30 days stay full
//! however long ago the database was made, and nothing a person changed is touched. Each day's
//! calls are the same whenever they are made, so a later run continues the day an earlier one
//! stopped in. A run stopped partway is finished by the next: until the first call is made, each
//! start defines what is still missing, and a call reserved but not yet settled is settled. An
//! organization with a meter the sample doesn't define, exactly, is left alone.

use std::collections::HashSet;
use std::time::Duration;

use eyre::{WrapErr, eyre};
use serde_json::{Value, json};
use sqlx::PgPool;
use tidegate_domain::access::{Caller, SignedIn};
use tidegate_domain::credentials::new_key;
use tidegate_domain::errors::ReserveError;
use tidegate_domain::ids::{BudgetId, Email, KeyHash, TenantId};
use tidegate_domain::num::{Quantity, Timestamp};
use tidegate_store::accounts::find_or_make_person;
use tidegate_store::clock::Clock;
use tidegate_store::pool::{DatabaseConfig, connect};
use tidegate_store::tenants::Tenants;

use crate::load::mix;
use crate::seed::{At, DAY, answered, called, days, decode, months};

#[derive(clap::Args)]
pub struct Args {
    /// Postgres, migrated, with the development organization in it.
    #[arg(long, env = "DATABASE_URL")]
    database_url: String,
}

/// The development organization (`tools/dev-identity.ts`), with the one id a Tidegate's
/// organization has (`TenantId::default_organization`).
const TENANT: &str = "org_default";

/// Its admin, who defines what the sample defines.
const ADMIN: &str = "admin@example.test";

/// How far back the history goes.
const HISTORY_DAYS: i64 = 30;

/// The apps: each one's id, its share of the calls, in percent, and what its calls charge.
const APPS: [(&str, u64); 3] = [("assistant", 60), ("places", 25), ("ingest", 15)];

/// The meters: id, vendor, the vendor's name for it, and its price, in micro-dollars per so many
/// units.
const METERS: [(&str, &str, &str, u64, u64); 6] = [
    (
        "opus-input-tokens",
        "anthropic",
        "claude-opus input_tokens",
        15_000_000,
        1_000_000,
    ),
    (
        "opus-output-tokens",
        "anthropic",
        "claude-opus output_tokens",
        75_000_000,
        1_000_000,
    ),
    (
        "haiku-input-tokens",
        "anthropic",
        "claude-haiku input_tokens",
        1_000_000,
        1_000_000,
    ),
    (
        "haiku-output-tokens",
        "anthropic",
        "claude-haiku output_tokens",
        5_000_000,
        1_000_000,
    ),
    (
        "geocode-requests",
        "google-maps",
        "geocoding",
        5_000_000,
        1_000,
    ),
    (
        "embedding-tokens",
        "voyage",
        "embedding tokens",
        60_000,
        1_000_000,
    ),
];

/// The customers the calls are made for, which the per-customer budget keeps apart.
const CUSTOMERS: [&str; 6] = [
    "acme",
    "globex",
    "initech",
    "northwind",
    "umbrella",
    "wayfarer",
];

/// The keys: name, app, and environment.
const KEYS: [(&str, &str, &str); 4] = [
    ("assistant-api", "assistant", "production"),
    ("assistant-api (staging)", "assistant", "staging"),
    ("places-worker", "places", "production"),
    ("ingest-pipeline", "ingest", "production"),
];

/// Calls on an ordinary weekday at the start of the history; they grow by half over the month.
const CALLS_PER_DAY: u64 = 140;

pub async fn sample(args: Args) -> eyre::Result<()> {
    let pool = connect(&DatabaseConfig {
        url: args.database_url,
        pool_size: 8,
        timeout: Duration::from_secs(30),
    })?;
    let now = Clock::system().now().get();
    let tenant = TenantId::parse(TENANT).map_err(|e| eyre!("{e:?}"))?;
    let start = now - now.rem_euclid(DAY) - (HISTORY_DAYS - 1) * DAY;

    // The sample's last call: none until its first run has made one.
    let last_call: Option<i64> = sqlx::query_scalar(
        "SELECT max(reserved_at) FROM reservations WHERE tenant_id = $1 AND id LIKE 'sample-%'",
    )
    .bind(TENANT)
    .fetch_one(&pool)
    .await?;
    if last_call.is_none() {
        // A meter the sample doesn't define, exactly, is someone's own.
        let theirs: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM meters m WHERE m.tenant_id = $1 AND NOT EXISTS (
               SELECT 1 FROM unnest($2::text[], $3::text[], $4::text[]) AS s (id, vendor, meter)
               WHERE (s.id, s.vendor, s.meter) = (m.id, m.vendor, m.vendor_meter))",
        )
        .bind(TENANT)
        .bind(METERS.map(|meter| meter.0).to_vec())
        .bind(METERS.map(|meter| meter.1).to_vec())
        .bind(METERS.map(|meter| meter.2).to_vec())
        .fetch_one(&pool)
        .await?;
        if theirs > 0 {
            eprintln!("The Development organization has meters of its own; sampled nothing.");
            return Ok(());
        }
        define(&pool, &tenant, start - DAY).await?;
    }

    // The day the history began, from which its calls grow: the day after the sample's first
    // price starts, which outlasts any call retention purges.
    let priced: Option<i64> = sqlx::query_scalar(
        "SELECT min(starts_at) FROM prices WHERE tenant_id = $1 AND meter_id = $2",
    )
    .bind(TENANT)
    .bind(METERS[0].0)
    .fetch_one(&pool)
    .await?;
    let anchor = priced.map_or(start, |priced| priced - priced.rem_euclid(DAY) + DAY);
    let keys = keys(&pool).await?;
    leftover(&pool, &tenant, &keys).await?;
    // From the last call already made, or the history's start, to a minute ago.
    let from = last_call.map_or(start, |last| (last + 1).max(start));
    let until = now - 60_000;
    let made = history(&pool, &tenant, &keys, from, until, anchor).await?;
    limits(&pool, &tenant, now).await?;
    eprintln!("Sampled the Development organization: {made} calls since the last start.");
    Ok(())
}

/// The admin, as a session at `at`.
async fn admin(pool: &PgPool, at: Timestamp) -> eyre::Result<Caller> {
    let email = Email::parse(ADMIN).map_err(|e| eyre!("{e:?}"))?;
    let mut transaction = pool.begin().await?;
    let person = find_or_make_person(&mut transaction, &email, at).await?;
    transaction.commit().await?;
    Ok(Caller::Person {
        person,
        signed_in: SignedIn::Session {
            created_at: at,
            provider: None,
            email: None,
            hosted_domain: None,
        },
    })
}

/// The organization at a moment: its store, with a clock stopped then.
fn at(pool: &PgPool, at: i64) -> eyre::Result<Tenants> {
    let at = Timestamp::try_from(at).map_err(|e| eyre!("{e:?}"))?;
    Ok(Tenants::new(pool.clone(), Clock::new(At(at))))
}

/// Defines the apps, meters, prices, keys, and budgets, as the admin, at `when`.
async fn define(pool: &PgPool, tenant: &TenantId, when: i64) -> eyre::Result<()> {
    let store = at(pool, when)?;
    let admin = admin(pool, Timestamp::try_from(when).map_err(|e| eyre!("{e:?}"))?).await?;
    let org = store.get(tenant.clone());
    // What an earlier run, stopped partway, already defined.
    let apps = existing(pool, "SELECT id FROM apps WHERE tenant_id = $1").await?;
    let meters = existing(pool, "SELECT id FROM meters WHERE tenant_id = $1").await?;
    let prices = existing(pool, "SELECT meter_id FROM prices WHERE tenant_id = $1").await?;
    let defined = existing(pool, "SELECT id FROM budgets WHERE tenant_id = $1").await?;
    let named = existing(pool, "SELECT name FROM api_keys WHERE tenant_id = $1").await?;
    for (app, _) in APPS.into_iter().filter(|(app, _)| !apps.contains(*app)) {
        called(org.define_app(&admin, &decode(json!({ "id": app }))?).await)?;
    }
    for (id, vendor, vendor_meter, microdollars, units) in METERS {
        if !meters.contains(id) {
            let meter = json!({ "id": id, "vendor": vendor, "vendorMeter": vendor_meter });
            answered(org.define_meter(&admin, &decode(meter)?).await)?;
        }
        if !prices.contains(id) {
            let price = json!({
                "meter": id, "startsAt": when, "microdollars": microdollars, "units": units,
            });
            answered(org.set_price(&admin, &decode(price)?).await)?;
        }
    }
    for (id, fields) in budgets()
        .into_iter()
        .filter(|(id, _)| !defined.contains(*id))
    {
        // A round limit the history never reaches, until `limits` sets each from its spend.
        let mut definition = json!({
            "id": id, "app": null, "environment": null, "labels": {}, "splitBy": [],
        });
        if let (Some(definition), Some(fields)) = (definition.as_object_mut(), fields.as_object()) {
            for (key, value) in fields {
                definition.insert(key.clone(), value.clone());
            }
        }
        answered(org.define_budget(&admin, &decode(definition)?).await)?;
    }
    for (name, app, environment) in KEYS.into_iter().filter(|(name, ..)| !named.contains(*name)) {
        let key = new_key(&mut rand::rng());
        let request = json!({
            "name": name, "role": "spender", "app": app, "environment": environment,
        });
        answered(
            org.create_key(&admin, &key.id, &key.hash, &decode(request)?)
                .await,
        )?;
    }
    Ok(())
}

/// The ids (or names) `query` answers for the organization.
async fn existing(pool: &PgPool, query: &'static str) -> eyre::Result<HashSet<String>> {
    let rows: Vec<String> = sqlx::query_scalar(query)
        .bind(TENANT)
        .fetch_all(pool)
        .await?;
    Ok(rows.into_iter().collect())
}

/// The budgets: each one's id and definition, its name among it, with a first limit, in its unit,
/// that the history never reaches; [`limits`] then sets the one it keeps.
fn budgets() -> Vec<(&'static str, Value)> {
    let llm = [
        "opus-input-tokens",
        "opus-output-tokens",
        "haiku-input-tokens",
        "haiku-output-tokens",
    ];
    vec![
        (
            "ai-monthly",
            json!({
                "name": "AI models – monthly",
                "limit": 500_000_000u64, "meters": llm, "unit": "microdollars",
                "window": months(),
            }),
        ),
        (
            "assistant-daily",
            json!({
                "name": "Assistant – daily",
                "limit": 100_000_000u64, "meters": llm, "unit": "microdollars",
                "app": "assistant", "window": days(),
            }),
        ),
        (
            "opus-output-daily",
            json!({
                "name": "Opus output – daily",
                "limit": 1_000_000u64, "meters": ["opus-output-tokens"], "unit": "units",
                "window": days(),
            }),
        ),
        (
            "per-customer-daily",
            json!({
                "name": "Haiku input per customer – daily",
                "limit": 1_000_000u64, "meters": ["haiku-input-tokens"], "unit": "units",
                "splitBy": ["customer"], "window": days(),
            }),
        ),
        (
            "batch-monthly",
            json!({
                "name": "Batch jobs – monthly",
                "limit": 200_000_000u64,
                "meters": ["embedding-tokens", "haiku-input-tokens", "haiku-output-tokens"],
                "unit": "microdollars", "labels": { "job": "batch" }, "window": months(),
            }),
        ),
        (
            "geocoding-monthly",
            json!({
                "name": "Geocoding – monthly",
                "limit": 50_000u64, "meters": ["geocode-requests"], "unit": "units",
                "window": months(),
            }),
        ),
        (
            "staging-daily",
            json!({
                "name": "Staging – daily",
                "limit": 50_000_000u64, "meters": llm, "unit": "microdollars",
                "environment": "staging", "window": days(),
            }),
        ),
    ]
}

/// How full each budget's window is once its limit is set, in percent: over 100 is a limit
/// lowered below what the window already holds.
const FULL: [(&str, u64); 7] = [
    ("ai-monthly", 64),
    ("assistant-daily", 86),
    ("opus-output-daily", 41),
    ("per-customer-daily", 92),
    ("batch-monthly", 73),
    ("geocoding-monthly", 104),
    ("staging-daily", 22),
];

/// The sample's keys' hashes, by app and environment: only the keys it made, by their names.
async fn keys(pool: &PgPool) -> eyre::Result<Vec<(String, String, KeyHash)>> {
    let names: Vec<&str> = KEYS.iter().map(|key| key.0).collect();
    let rows: Vec<(Option<String>, String, String)> = sqlx::query_as(
        "SELECT app_id, environment, hash FROM api_keys
         WHERE tenant_id = $1 AND name = ANY($2) ORDER BY created_at",
    )
    .bind(TENANT)
    .bind(&names)
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .filter_map(|(app, environment, hash)| app.map(|app| (app, environment, hash)))
        .map(|(app, environment, hash)| {
            let hash = KeyHash::parse(&hash).map_err(|e| eyre!("{e:?}"))?;
            Ok((app, environment, hash))
        })
        .collect()
}

/// One call: when, by which key, and what it reserved, then actually used.
struct Call {
    id: String,
    at: i64,
    key: KeyHash,
    request: Value,
    actual: Value,
}

/// The calls of the day that begins at `day`, in order: as many as its weekday and the month's
/// growth since `anchor`, when the history began, make, at hours weighted to the working day.
/// They are the same whenever they are made.
fn day_calls(keys: &[(String, String, KeyHash)], day: i64, anchor: i64) -> eyre::Result<Vec<Call>> {
    // The calls grow by half over the history's first month, then hold.
    let index = u64::try_from(((day - anchor) / DAY).clamp(0, HISTORY_DAYS))?;
    // 1970-01-01 was a Thursday, so a day's index from it, plus three, mod seven, is its weekday
    // from Monday at 0.
    let weekend = ((day / DAY) + 3).rem_euclid(7) >= 5;
    let growth = 100 + index * 50 / u64::try_from(HISTORY_DAYS)?;
    let count = CALLS_PER_DAY * growth / 100 * if weekend { 2 } else { 5 } / 5;
    let seed = u64::try_from(day / DAY)?;
    let mut calls = Vec::new();
    for n in 0..count {
        calls.extend(scheduled(keys, seed, n)?);
    }
    calls.sort_by_key(|call| call.at);
    Ok(calls)
}

/// The `n`th call of the day `seed` days from 1970, whatever the day's count: what its draw picks.
fn scheduled(keys: &[(String, String, KeyHash)], seed: u64, n: u64) -> eyre::Result<Option<Call>> {
    let draw = mix(seed.wrapping_mul(0x1_0000) ^ n);
    let id = format!("sample-{seed}-{n}");
    let Some((key, request, actual)) = call(keys, &id, draw)? else {
        return Ok(None);
    };
    Ok(Some(Call {
        id,
        at: i64::try_from(seed)? * DAY + hour(draw)?,
        key,
        request,
        actual,
    }))
}

/// A moment of the day, in milliseconds, most likely in its working hours (UTC).
fn hour(draw: u64) -> eyre::Result<i64> {
    // Three draws, averaged, centred on the afternoon: a hump, not a flat day.
    let spread = (draw % 24 + (draw >> 8) % 24 + (draw >> 16) % 24) / 3;
    let hour = (spread + 3) % 24;
    let within = (draw >> 24) % 3_600_000;
    Ok(i64::try_from(hour * 3_600_000 + within)?)
}

/// The call `draw` picks: its key, its reservation, and what it actually used.
fn call(
    keys: &[(String, String, KeyHash)],
    id: &str,
    draw: u64,
) -> eyre::Result<Option<(KeyHash, Value, Value)>> {
    let roll = draw % 100;
    let app = if roll < APPS[0].1 {
        APPS[0].0
    } else if roll < APPS[0].1 + APPS[1].1 {
        APPS[1].0
    } else {
        APPS[2].0
    };
    let staging = app == "assistant" && (draw >> 7).is_multiple_of(7);
    let environment = if staging { "staging" } else { "production" };
    let Some((_, _, key)) = keys.iter().find(|(a, e, _)| a == app && e == environment) else {
        return Ok(None);
    };
    let customer = CUSTOMERS[usize::try_from((draw >> 12) % 6)?];
    let size = |shift: u32, low: u64, high: u64| low + (draw >> shift) % (high - low);
    let (quantities, job) = match app {
        "assistant" if (draw >> 20) % 10 < 3 => (
            json!({
                "opus-input-tokens": size(22, 2_000, 24_000),
                "opus-output-tokens": size(36, 300, 3_000),
            }),
            "interactive",
        ),
        "assistant" => (
            json!({
                "haiku-input-tokens": size(22, 1_000, 12_000),
                "haiku-output-tokens": size(36, 200, 2_000),
            }),
            "interactive",
        ),
        "places" => (
            json!({ "geocode-requests": size(22, 1, 40) }),
            "interactive",
        ),
        _ => (
            json!({
                "embedding-tokens": size(22, 50_000, 900_000),
                "haiku-input-tokens": size(36, 5_000, 60_000),
                "haiku-output-tokens": size(44, 500, 4_000),
            }),
            "batch",
        ),
    };
    let request = json!({
        "id": id, "quantities": quantities, "labels": { "customer": customer, "job": job },
    });
    // What it actually used: 70 to 100 percent of its estimate.
    let actual = request["quantities"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(meter, estimate)| {
            let estimate = estimate.as_u64().unwrap_or(1);
            let share = 70 + (draw >> 50) % 31;
            (meter.clone(), json!((estimate * share / 100).max(1)))
        })
        .collect::<serde_json::Map<_, _>>();
    Ok(Some((key.clone(), request, Value::Object(actual))))
}

/// Reserves and settles each call from `from` to `until`, at its time; a call a budget denies is
/// left unmade, as a service would leave it. Answers how many were made.
async fn history(
    pool: &PgPool,
    tenant: &TenantId,
    keys: &[(String, String, KeyHash)],
    from: i64,
    until: i64,
    anchor: i64,
) -> eyre::Result<u64> {
    let mut made = 0;
    let mut day = from - from.rem_euclid(DAY);
    while day < until {
        for call in day_calls(keys, day, anchor)? {
            if call.at < from || call.at >= until {
                continue;
            }
            let caller = Caller::Key(call.key.clone());
            let reserved = called(
                at(pool, call.at)?
                    .get(tenant.clone())
                    .reserve(&caller, &decode(call.request.clone())?)
                    .await,
            )?;
            match reserved {
                Ok(_) => {}
                Err(ReserveError::Denied(_)) => continue,
                Err(error) => return Err(eyre!("a sample call failed: {error:?}")),
            }
            settle(pool, tenant, &call).await?;
            made += 1;
        }
        day += DAY;
    }
    Ok(made)
}

/// Settles `call` a moment after it was reserved, with what it actually used.
async fn settle(pool: &PgPool, tenant: &TenantId, call: &Call) -> eyre::Result<()> {
    let settlement = json!({ "id": call.id, "quantities": call.actual });
    answered(
        at(pool, call.at + 1_500)?
            .get(tenant.clone())
            .settle(&Caller::Key(call.key.clone()), &decode(settlement)?)
            .await,
    )?;
    Ok(())
}

/// Settles the calls an earlier run reserved and was stopped before settling: each open
/// reservation whose id, time, and estimates are a sample call's.
async fn leftover(
    pool: &PgPool,
    tenant: &TenantId,
    keys: &[(String, String, KeyHash)],
) -> eyre::Result<()> {
    let open: Vec<(String, i64, Value)> = sqlx::query_as(
        "SELECT r.id, r.reserved_at, jsonb_object_agg(l.meter_id, l.estimate)
         FROM reservations r
         JOIN reservation_lines l ON (l.tenant_id, l.reservation_id) = (r.tenant_id, r.id)
         WHERE r.tenant_id = $1 AND r.id LIKE 'sample-%' AND r.settled_at IS NULL
         GROUP BY r.id, r.reserved_at",
    )
    .bind(TENANT)
    .fetch_all(pool)
    .await?;
    for (id, reserved_at, estimates) in open {
        let mut parts = id.trim_start_matches("sample-").splitn(2, '-');
        let (Some(Ok(seed)), Some(Ok(n))) = (
            parts.next().map(str::parse::<u64>),
            parts.next().map(str::parse::<u64>),
        ) else {
            continue;
        };
        let Some(call) = scheduled(keys, seed, n)? else {
            continue;
        };
        if call.id == id && call.at == reserved_at && call.request["quantities"] == estimates {
            settle(pool, tenant, &call).await?;
        }
    }
    Ok(())
}

/// Sets the limit of each budget still at the first one [`define`] gave it so its window now holds
/// the share of it [`FULL`] says. It runs on every start, so a first run stopped before it is
/// finished by the next; a limit a person set is theirs.
async fn limits(pool: &PgPool, tenant: &TenantId, now: i64) -> eyre::Result<()> {
    let first: Vec<(&str, Option<i64>)> = budgets()
        .into_iter()
        .map(|(id, fields)| (id, fields["limit"].as_i64()))
        .collect();
    let store = at(pool, now)?;
    let admin = admin(pool, Timestamp::try_from(now).map_err(|e| eyre!("{e:?}"))?).await?;
    let org = store.get(tenant.clone());
    for (id, full) in FULL {
        let limit: Option<i64> = sqlx::query_scalar(
            "SELECT limit_quantity FROM budgets WHERE tenant_id = $1 AND id = $2",
        )
        .bind(TENANT)
        .bind(id)
        .fetch_optional(pool)
        .await?;
        if limit.is_none()
            || first
                .iter()
                .all(|(each, first)| (*each, *first) != (id, limit))
        {
            continue;
        }
        let budget = BudgetId::parse(id).map_err(|e| eyre!("{e:?}"))?;
        let state = serde_json::to_value(answered(org.budget(&admin, &budget).await)?)
            .wrap_err("a budget's state didn't encode")?;
        let most = state["spend"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|spend| spend["quantity"].as_u64())
            .max()
            .unwrap_or(0);
        if most == 0 {
            continue;
        }
        let limit = Quantity::try_from(i64::try_from(round((most * 100).div_ceil(full)))?)
            .map_err(|e| eyre!("{e:?}"))?;
        answered(org.set_budget_limit(&admin, &budget, limit).await)?;
    }
    Ok(())
}

/// `quantity` rounded up to two significant digits, as a person would set a limit: 6,033,869
/// micro-dollars to $6.10.
fn round(quantity: u64) -> u64 {
    let mut step = 1;
    while quantity / step >= 100 {
        step *= 10;
    }
    quantity.div_ceil(step) * step
}
