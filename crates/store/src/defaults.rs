//! The deployment's default meters and their list prices, in `default_meters` and
//! `default_prices` (DESIGN.md, "Model"). `tidegate migrate` writes them from the build's
//! ([`tidegate_domain::defaults`]) on every deploy, so changing a list price is changing the build:
//! a new price is a new row, and a wrong one is corrected in place. Every organization's prices
//! read them through `tenant_prices`, so nothing is copied into an organization, and its own
//! prices for a meter take over from the first of them.
//!
//! A list price is never removed, nor a default meter, nor its definition changed: budgets in
//! micro-dollars count spend at them, and a removed one would leave that spend without a price.
//! Writing refuses a build that would, before it changes anything.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

/// Monotonic counter bumped whenever [`write_defaults`] commits changes in this process, so any
/// in-memory tenant snapshot sees list-price updates immediately (e.g., in integration tests).
static DEFAULTS_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Current in-process generation of deployment list prices.
pub(crate) fn defaults_generation() -> u64 {
    DEFAULTS_GENERATION.load(Ordering::Acquire)
}

use serde::Serialize;
use snafu::{ResultExt, Snafu};
use sqlx::PgPool;
use sqlx::types::Json;
use tidegate_domain::model::{MeterDefinition, Price};
use tidegate_domain::num::Timestamp;

use crate::ledger::{SETTLE_MS, TierColumns};

/// Why writing the defaults failed.
#[derive(Debug, Snafu)]
pub enum DefaultsError {
    /// A statement failed.
    #[snafu(display("{doing} failed"))]
    Query {
        /// What was being done, such as `writing the list prices`.
        doing: &'static str,
        /// The failure.
        source: sqlx::Error,
    },
    /// The build lacks a default meter the database has, or defines it otherwise.
    #[snafu(display(
        "the default meter {meter} is missing from this build or defined differently in it; \
         default meters are only ever added"
    ))]
    MeterChanged {
        /// The meter's id.
        meter: String,
    },
    /// The build lacks a list price the database has.
    #[snafu(display(
        "the list price of {meter} from {starts_at} is missing from this build; list prices are \
         only ever added or corrected, since budgets count spend at them"
    ))]
    PriceRemoved {
        /// The price's meter.
        meter: String,
        /// When it starts.
        starts_at: i64,
    },
}

/// What writing the defaults changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DefaultsWritten {
    /// Default meters added.
    pub meters: u64,
    /// List prices added or corrected.
    pub prices: u64,
    /// Budgets in micro-dollars marked due a pass, since they count a meter whose list prices
    /// changed.
    pub budgets: u64,
}

/// Writes `meters` and `prices`, the build's defaults, at `now`, in one transaction: adds the
/// meters and prices the database lacks, corrects each price whose cost differs, and marks due
/// every budget in micro-dollars that counts a meter whose prices changed, in any organization, so
/// its spend is recounted at them. It first locks `default_prices` against other writers, so runs
/// that overlap, as two replicas' migrations can, write one at a time; reading prices waits on
/// none of it. Refuses, changing nothing, a build that lacks a meter or price the database has.
pub async fn write_defaults(
    pool: &PgPool,
    meters: &[MeterDefinition],
    prices: &[Price],
    now: Timestamp,
) -> Result<DefaultsWritten, DefaultsError> {
    let mut transaction = pool.begin().await.context(QuerySnafu {
        doing: "beginning to write the defaults",
    })?;
    sqlx::query!("LOCK TABLE default_meters, default_prices IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *transaction)
        .await
        .context(QuerySnafu {
            doing: "locking the defaults",
        })?;
    let stored_meters: BTreeMap<String, (String, String)> =
        sqlx::query!("SELECT id, vendor, vendor_meter FROM default_meters")
            .fetch_all(&mut *transaction)
            .await
            .context(QuerySnafu {
                doing: "reading the default meters",
            })?
            .into_iter()
            .map(|row| (row.id, (row.vendor, row.vendor_meter)))
            .collect();
    let built: BTreeMap<&str, (&str, &str)> = meters
        .iter()
        .map(|meter| {
            (
                meter.id.as_str(),
                (meter.vendor.as_str(), meter.vendor_meter.as_str()),
            )
        })
        .collect();
    for (id, (vendor, vendor_meter)) in &stored_meters {
        if built.get(id.as_str()) != Some(&(vendor.as_str(), vendor_meter.as_str())) {
            return MeterChangedSnafu { meter: id.clone() }.fail();
        }
    }
    let stored_prices: BTreeMap<(String, i64), Terms> = sqlx::query!(
        "SELECT meter_id, starts_at, microdollars, units, tier_meters, tier_from,
                tier_microdollars, tier_units
         FROM default_prices"
    )
    .fetch_all(&mut *transaction)
    .await
    .context(QuerySnafu {
        doing: "reading the list prices",
    })?
    .into_iter()
    .map(|row| {
        (
            (row.meter_id, row.starts_at),
            Terms {
                microdollars: row.microdollars,
                units: row.units,
                tier_meters: row.tier_meters,
                tier_from: row.tier_from,
                tier_microdollars: row.tier_microdollars,
                tier_units: row.tier_units,
            },
        )
    })
    .collect();
    let built_prices: BTreeSet<(&str, i64)> = prices
        .iter()
        .map(|price| (price.meter.as_str(), price.starts_at.get()))
        .collect();
    if let Some((meter, starts_at)) = stored_prices
        .keys()
        .find(|(meter, starts_at)| !built_prices.contains(&(meter.as_str(), *starts_at)))
    {
        return PriceRemovedSnafu {
            meter: meter.clone(),
            starts_at: *starts_at,
        }
        .fail();
    }

    let added: Vec<&MeterDefinition> = meters
        .iter()
        .filter(|meter| !stored_meters.contains_key(meter.id.as_str()))
        .collect();
    if !added.is_empty() {
        let ids: Vec<&str> = added.iter().map(|meter| meter.id.as_str()).collect();
        let vendors: Vec<&str> = added.iter().map(|meter| meter.vendor.as_str()).collect();
        let vendor_meters: Vec<&str> = added
            .iter()
            .map(|meter| meter.vendor_meter.as_str())
            .collect();
        sqlx::query!(
            "INSERT INTO default_meters (id, vendor, vendor_meter)
             SELECT * FROM unnest($1::text[], $2::text[], $3::text[])",
            &ids as &[&str],
            &vendors as &[&str],
            &vendor_meters as &[&str],
        )
        .execute(&mut *transaction)
        .await
        .context(QuerySnafu {
            doing: "adding default meters",
        })?;
    }
    let changed: Vec<&Price> = prices
        .iter()
        .filter(|price| {
            stored_prices.get(&(price.meter.as_str().to_owned(), price.starts_at.get()))
                != Some(&Terms::of(price))
        })
        .collect();
    let mut budgets = 0;
    if !changed.is_empty() {
        // As JSON rows of `default_prices`' own columns, since each price's tiers are an array
        // of its own length, which a statement's arrays of arrays can't hold.
        let rows: Vec<ListPriceRow<'_>> = changed
            .iter()
            .map(|price| ListPriceRow::of(price))
            .collect();
        sqlx::query!(
            "INSERT INTO default_prices (meter_id, starts_at, microdollars, units, tier_meters,
                                         tier_from, tier_microdollars, tier_units)
             SELECT meter_id, starts_at, microdollars, units, tier_meters, tier_from,
                    tier_microdollars, tier_units
             FROM jsonb_populate_recordset(null::default_prices, $1)
             ON CONFLICT (meter_id, starts_at) DO UPDATE
               SET microdollars = excluded.microdollars, units = excluded.units,
                   tier_meters = excluded.tier_meters, tier_from = excluded.tier_from,
                   tier_microdollars = excluded.tier_microdollars,
                   tier_units = excluded.tier_units",
            Json(&rows) as _,
        )
        .execute(&mut *transaction)
        .await
        .context(QuerySnafu {
            doing: "writing the list prices",
        })?;
        // As a price an admin sets marks the budgets that count its meter (`Ledger::set_price`),
        // in every organization, taking them by organization, then id, as every writer of
        // several does. The job claims them from `SETTLE_MS` on, and recounts their spend at the
        // prices as they now are, moving down any price a budget holds that is no longer its
        // meter's first.
        let repriced: Vec<&str> = changed
            .iter()
            .map(|price| price.meter.as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        budgets = sqlx::query_scalar!(
            r#"WITH due AS (
                 SELECT d.tenant_id, d.id FROM budgets d
                 WHERE d.meter_id IS NULL
                   AND EXISTS (SELECT 1 FROM budget_meters bm
                               WHERE bm.tenant_id = d.tenant_id AND bm.budget_id = d.id
                                 AND bm.meter_id = ANY($1::text[]))
                 ORDER BY d.tenant_id, d.id COLLATE "C" FOR NO KEY UPDATE OF d
               ), marked AS (
                 UPDATE budgets b
                 SET reconcile_due = true, due_at = $2::bigint + $3, due_marks = b.due_marks + 1
                 FROM due WHERE b.tenant_id = due.tenant_id AND b.id = due.id
                 RETURNING 1
               )
               SELECT count(*) AS "marked!" FROM marked"#,
            &repriced as &[&str],
            now.get(),
            SETTLE_MS,
        )
        .fetch_one(&mut *transaction)
        .await
        .context(QuerySnafu {
            doing: "marking budgets to reprice at the list prices",
        })?
        .cast_unsigned();
    }
    transaction.commit().await.context(QuerySnafu {
        doing: "committing the defaults",
    })?;
    if !added.is_empty() || !changed.is_empty() {
        DEFAULTS_GENERATION.fetch_add(1, Ordering::Release);
    }
    Ok(DefaultsWritten {
        meters: u64::try_from(added.len()).unwrap_or(u64::MAX),
        prices: u64::try_from(changed.len()).unwrap_or(u64::MAX),
        budgets,
    })
}

/// What a list price charges, as `default_prices` holds it: its rate and its tiers' columns, so a
/// price whose rate or tiers changed is written again.
#[derive(Debug, PartialEq, Eq)]
struct Terms {
    microdollars: i64,
    units: i64,
    tier_meters: Option<Vec<String>>,
    tier_from: Option<Vec<i64>>,
    tier_microdollars: Option<Vec<i64>>,
    tier_units: Option<Vec<i64>>,
}

impl Terms {
    /// What `price` charges.
    fn of(price: &Price) -> Self {
        let tiers = TierColumns::of(price);
        Self {
            microdollars: price.microdollars.as_i64(),
            units: price.units.as_i64(),
            tier_meters: tiers
                .meters
                .map(|meters| meters.into_iter().map(str::to_owned).collect()),
            tier_from: tiers.from,
            tier_microdollars: tiers.microdollars,
            tier_units: tiers.units,
        }
    }
}

/// A list price as a row of `default_prices`, which the statement writing it reads from JSON.
#[derive(Serialize)]
struct ListPriceRow<'a> {
    meter_id: &'a str,
    starts_at: i64,
    microdollars: i64,
    units: i64,
    tier_meters: Option<Vec<&'a str>>,
    tier_from: Option<Vec<i64>>,
    tier_microdollars: Option<Vec<i64>>,
    tier_units: Option<Vec<i64>>,
}

impl<'a> ListPriceRow<'a> {
    /// `price`'s row.
    fn of(price: &'a Price) -> Self {
        let tiers = TierColumns::of(price);
        Self {
            meter_id: price.meter.as_str(),
            starts_at: price.starts_at.get(),
            microdollars: price.microdollars.as_i64(),
            units: price.units.as_i64(),
            tier_meters: tiers.meters,
            tier_from: tiers.from,
            tier_microdollars: tiers.microdollars,
            tier_units: tiers.units,
        }
    }
}
