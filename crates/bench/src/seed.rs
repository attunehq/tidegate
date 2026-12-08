//! Seeding: multi-tenant organizations, made through the store as the server would
//! make them, and their history, reserved and settled at times spread over the past month.
//!
//! A software service has many organizations, each its own shape, and a few far busier than the
//! rest. So each seeded organization draws its shape from its index: one to four apps, each with
//! a key in `production` and the first also in `staging`, and the organization's own key; three
//! to eight meters from [`CATALOG`]; and for each meter, budgets for the organization by month
//! and by day, one by month for each app, one for batch jobs, and on half the meters one split
//! by customer (three to eight budgets a meter). Each organization also has a budget in
//! micro-dollars over all its meters, and one over its first app's. Every limit is far beyond
//! what the load reserves, so nothing is denied and every request does a grant's full work.
//!
//! The history goes to organizations by the same skew the load uses ([`Zipf`]), so the busiest
//! organizations have the most rows, as they would.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use eyre::{WrapErr, bail, eyre};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use tidegate_domain::access::{Caller, Refused, SignedIn};
use tidegate_domain::credentials::{new_key, new_organization_id};
use tidegate_domain::ids::{Email, KeyHash, OrganizationName, TenantId};
use tidegate_domain::num::Timestamp;
use tidegate_store::accounts::{create_organization, find_or_make_person};
use tidegate_store::clock::{Clock, RawClock};
use tidegate_store::pool::{DatabaseConfig, connect};
use tidegate_store::tenants::{Called, Tenants};

use crate::load::{Zipf, mix};

/// The meters organizations draw theirs from, each with its price in micro-dollars per million
/// units.
pub const CATALOG: [(&str, u64); 8] = [
    ("opus-input-tokens", 15_000_000),
    ("opus-output-tokens", 75_000_000),
    ("sonnet-input-tokens", 3_000_000),
    ("sonnet-output-tokens", 15_000_000),
    ("maps-calls", 5_000_000_000),
    ("scrapes", 1_000_000_000),
    ("search-queries", 2_500_000_000),
    ("embedding-tokens", 20_000),
];

/// How many customers reservations are labelled with, which split budgets keep apart.
pub const CUSTOMERS: u64 = 50;

/// Where every budget's windows repeat from: the start of 2026.
const ANCHOR: i64 = 1_767_225_600_000;

/// A day, in milliseconds.
pub const DAY: i64 = 86_400_000;

/// How far back history goes: 30 days.
const HISTORY_SPAN: i64 = 30 * DAY;

/// A limit nothing reaches.
const NO_LIMIT: u64 = 1_000_000_000_000_000;

#[derive(clap::Args)]
pub struct Args {
    /// Postgres, migrated.
    #[arg(long, env = "DATABASE_URL")]
    database_url: String,
    /// How many organizations to make.
    #[arg(long, default_value_t = 200)]
    orgs: u32,
    /// How many reservations, settled, to spread over the organizations' past 30 days.
    #[arg(long, default_value_t = 0)]
    history: u64,
    /// How unevenly history falls on organizations: the Zipf exponent, as the load's `--skew`.
    #[arg(long, default_value_t = 1.0)]
    skew: f64,
    /// How many to make at once.
    #[arg(long, default_value_t = 32)]
    concurrency: u32,
    /// Where to write the plan.
    #[arg(long, default_value_os_t = crate::default_plan())]
    out: PathBuf,
}

/// What the load needs to know of what was seeded.
#[derive(Serialize, Deserialize)]
pub struct Plan {
    /// Busiest first, by the skew's ranking.
    pub orgs: Vec<OrgPlan>,
}

/// One organization: its id, its keys' secrets, its meters, and its budgets.
#[derive(Serialize, Deserialize)]
pub struct OrgPlan {
    pub id: String,
    pub keys: Vec<String>,
    pub meters: Vec<String>,
    pub budgets: Vec<String>,
}

/// A clock stopped at one moment, for a reservation made in the past.
pub struct At(pub Timestamp);

impl RawClock for At {
    fn now(&self) -> Timestamp {
        self.0
    }
}

pub async fn seed(args: Args) -> eyre::Result<()> {
    let pool = connect(&DatabaseConfig {
        url: args.database_url.clone(),
        pool_size: args.concurrency,
        timeout: Duration::from_secs(30),
    })?;
    let clock = Clock::system();
    let now = clock.now();
    let tenants = Tenants::new(pool.clone(), clock);

    let mut plan = Plan { orgs: Vec::new() };
    let mut spenders = Vec::new();
    for index in 0..args.orgs {
        let (org, keys) = organization(&pool, &tenants, index, now).await?;
        spenders.push(Spender {
            tenant: TenantId::parse(&org.id).map_err(|e| eyre!("{e:?}"))?,
            keys,
            meters: org.meters.clone(),
        });
        plan.orgs.push(org);
    }
    std::fs::write(&args.out, serde_json::to_vec_pretty(&plan)?)
        .wrap_err_with(|| format!("writing {}", args.out.display()))?;
    eprintln!(
        "seeded {} organizations; plan in {}",
        args.orgs,
        args.out.display()
    );

    if args.history > 0 {
        let zipf = Zipf::new(spenders.len(), args.skew);
        history(&pool, spenders, zipf, args.history, args.concurrency, now).await?;
    }
    Ok(())
}

/// An organization's keys' hashes and meters, which its history is reserved with.
struct Spender {
    tenant: TenantId,
    keys: Vec<KeyHash>,
    meters: Vec<String>,
}

/// Makes organization `index`, in its shape (see the module's documentation), as its admin, and
/// answers its plan and its keys' hashes.
async fn organization(
    pool: &PgPool,
    tenants: &Tenants,
    index: u32,
    now: Timestamp,
) -> eyre::Result<(OrgPlan, Vec<KeyHash>)> {
    let shape = mix(u64::from(index) ^ 0x0a9e);
    let apps = (0..=shape % 4)
        .map(|app| format!("app-{app}"))
        .collect::<Vec<_>>();
    let meter_count = 3 + usize::try_from((shape >> 8) % 6)?;
    let first_meter = usize::try_from((shape >> 16) % 8)?;
    let meters = (0..meter_count)
        .map(|offset| CATALOG[(first_meter + offset) % CATALOG.len()])
        .collect::<Vec<_>>();

    let name = OrganizationName::parse(&format!("Bench {index}")).map_err(|e| eyre!("{e:?}"))?;
    let email =
        Email::parse(&format!("bench-admin-{index}@example.test")).map_err(|e| eyre!("{e:?}"))?;
    let mut transaction = pool.begin().await?;
    let person = find_or_make_person(&mut transaction, &email, now).await?;
    // None of the default meters: each organization defines its own from [`CATALOG`], so the
    // shape stays the one earlier runs measured.
    let id = new_organization_id(&mut rand::rng());
    create_organization(&mut transaction, &id, &name, &person, &[], now).await?;
    transaction.commit().await?;
    let admin = Caller::Person {
        person,
        signed_in: SignedIn::Session {
            created_at: now,
            provider: None,
            email: None,
            hosted_domain: None,
        },
    };
    let tenant = tenants.get(id.clone());

    for app in &apps {
        called(
            tenant
                .define_app(&admin, &decode(json!({ "id": app }))?)
                .await,
        )?;
    }
    for (meter, microdollars) in &meters {
        let definition = json!({ "id": meter, "vendor": "bench", "vendorMeter": meter });
        answered(tenant.define_meter(&admin, &decode(definition)?).await)?;
        let price = json!({
            "meter": meter, "startsAt": ANCHOR, "microdollars": microdollars, "units": 1_000_000,
        });
        answered(tenant.set_price(&admin, &decode(price)?).await)?;
    }

    let mut budgets = Vec::new();
    for (position, (meter, _)) in meters.iter().enumerate() {
        let mut shapes = vec![
            ("month".to_owned(), json!({ "window": months() })),
            ("day".to_owned(), json!({ "window": days() })),
            (
                "batch".to_owned(),
                json!({ "window": days(), "labels": { "job": "batch" } }),
            ),
        ];
        for app in &apps {
            shapes.push((app.clone(), json!({ "window": months(), "app": app })));
        }
        if position % 2 == 0 {
            shapes.push((
                "by-customer".to_owned(),
                json!({ "window": days(), "splitBy": ["customer"] }),
            ));
        }
        for (suffix, fields) in shapes {
            let id = format!("{meter}-{suffix}");
            let mut definition = json!({
                "id": id, "meters": [meter], "unit": "units", "limit": NO_LIMIT,
                "app": null, "environment": null, "labels": {}, "splitBy": [],
            });
            merge(&mut definition, &fields);
            answered(tenant.define_budget(&admin, &decode(definition)?).await)?;
            budgets.push(id);
        }
    }
    let ids = meters.iter().map(|(meter, _)| *meter).collect::<Vec<_>>();
    for (id, app) in [("dollars", None), ("first-app-dollars", Some(&apps[0]))] {
        let definition = json!({
            "id": id, "meters": ids, "unit": "microdollars", "limit": NO_LIMIT,
            "app": app, "environment": null, "labels": {}, "splitBy": [], "window": months(),
        });
        answered(tenant.define_budget(&admin, &decode(definition)?).await)?;
        budgets.push(id.to_owned());
    }

    // Each app's key in production, the first app's also in staging, and the organization's.
    let mut keys = apps
        .iter()
        .map(|app| (Some(app.as_str()), "production"))
        .collect::<Vec<_>>();
    keys.push((Some(apps[0].as_str()), "staging"));
    keys.push((None, "production"));
    let mut secrets = Vec::new();
    let mut hashes = Vec::new();
    for (app, environment) in keys {
        let key = new_key(&mut rand::rng());
        let request = json!({
            "name": format!("bench {} {environment}", app.unwrap_or("org")),
            "role": "spender", "app": app, "environment": environment,
        });
        answered(
            tenant
                .create_key(&admin, &key.id, &key.hash, &decode(request)?)
                .await,
        )?;
        secrets.push(key.secret.expose().to_owned());
        hashes.push(key.hash);
    }
    Ok((
        OrgPlan {
            id: id.into_string(),
            keys: secrets,
            meters: ids.into_iter().map(str::to_owned).collect(),
            budgets,
        },
        hashes,
    ))
}

/// Reserves and settles `count` reservations at times spread over the past 30 days, across the
/// organizations and their keys, `concurrency` at once.
async fn history(
    pool: &PgPool,
    spenders: Vec<Spender>,
    zipf: Zipf,
    count: u64,
    concurrency: u32,
    now: Timestamp,
) -> eyre::Result<()> {
    let spenders = Arc::new((spenders, zipf));
    let next = Arc::new(AtomicU64::new(0));
    let mut workers = tokio::task::JoinSet::new();
    for _ in 0..concurrency {
        let (pool, spenders, next) = (pool.clone(), spenders.clone(), next.clone());
        workers.spawn(async move {
            loop {
                let n = next.fetch_add(1, Ordering::Relaxed);
                if n >= count {
                    return Ok::<_, eyre::Report>(());
                }
                let (spenders, zipf) = &*spenders;
                past_reservation(&pool, &spenders[zipf.pick(mix(n ^ 0x5eed))], n, now).await?;
                if n.is_multiple_of(100_000) && n > 0 {
                    eprintln!("history: {n} of {count}");
                }
            }
        });
    }
    while let Some(done) = workers.join_next().await {
        done??;
    }
    eprintln!("history: {count} reservations, settled");
    Ok(())
}

/// The `n`th reservation of the history: made at a time drawn from the past 30 days, and settled
/// two seconds later at what it actually cost, a little under its estimate.
async fn past_reservation(
    pool: &PgPool,
    spender: &Spender,
    n: u64,
    now: Timestamp,
) -> eyre::Result<()> {
    let draw = mix(n ^ 0xd1ce);
    let tenant = &spender.tenant;
    let key = &spender.keys[pick(draw >> 8, spender.keys.len())];
    let span = u64::try_from(HISTORY_SPAN)?;
    let at = now.get() - 60_000 - i64::try_from(mix(draw) % span)?;
    let request = crate::load::reservation(&format!("history-{n}"), draw, &spender.meters);
    let actual = crate::load::actual(&request);
    let reserve_at = Tenants::new(
        pool.clone(),
        Clock::new(At(Timestamp::try_from(at).map_err(|e| eyre!("{e:?}"))?)),
    );
    answered(
        reserve_at
            .get(tenant.clone())
            .reserve(&Caller::Key(key.clone()), &decode(request)?)
            .await,
    )?;
    let settle_at = Tenants::new(
        pool.clone(),
        Clock::new(At(
            Timestamp::try_from(at + 2_000).map_err(|e| eyre!("{e:?}"))?
        )),
    );
    let settlement = json!({ "id": format!("history-{n}"), "quantities": actual });
    answered(
        settle_at
            .get(tenant.clone())
            .settle(&Caller::Key(key.clone()), &decode(settlement)?)
            .await,
    )?;
    Ok(())
}

/// A month-long window, repeating from [`ANCHOR`].
pub fn months() -> Value {
    json!({ "length": { "_tag": "Months", "count": 1 }, "anchor": ANCHOR })
}

/// A day-long window, repeating from [`ANCHOR`].
pub fn days() -> Value {
    json!({ "length": { "_tag": "Duration", "milliseconds": DAY }, "anchor": ANCHOR })
}

/// `fields` written over `definition`'s.
fn merge(definition: &mut Value, fields: &Value) {
    if let (Some(definition), Some(fields)) = (definition.as_object_mut(), fields.as_object()) {
        for (key, value) in fields {
            definition.insert(key.clone(), value.clone());
        }
    }
}

/// One of `len` things, drawn from `draw`.
pub fn pick(draw: u64, len: usize) -> usize {
    usize::try_from(draw % u64::try_from(len).unwrap_or(1)).unwrap_or(0)
}

/// A model type from its JSON, as the server decodes a request.
pub fn decode<T: DeserializeOwned>(json: Value) -> eyre::Result<T> {
    serde_json::from_value(json).wrap_err("a seeded definition didn't decode")
}

/// The answer of a call the tenant let through.
pub fn called<T>(called: Called<T>) -> eyre::Result<T> {
    match called? {
        Ok(answer) => Ok(answer),
        Err(refused) => bail!("the call was refused: {}", refusal(&refused)),
    }
}

/// The answer of a call the tenant let through and that succeeded.
pub fn answered<T, E: std::fmt::Debug>(answer: Called<Result<T, E>>) -> eyre::Result<T> {
    called(answer)?.map_err(|error| eyre!("the call failed: {error:?}"))
}

fn refusal(refused: &Refused) -> &'static str {
    match refused {
        Refused::Unauthenticated => "unauthenticated",
        Refused::Forbidden => "forbidden",
        Refused::NotAdmitted(_) => "not admitted",
    }
}
