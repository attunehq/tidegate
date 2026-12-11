//! The spend report: what reservations spent in each of the query's periods,
//! by meter and by the group it asks for, of the reservations its filter counts.
//!
//! Its SQL depends on the query's grouping and filter, so it is built at runtime, binding every
//! label key and value; nothing from the request is ever put in the SQL text.

use std::collections::BTreeSet;
use std::time::Duration;

use snafu::ResultExt;
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, Postgres, QueryBuilder, Row};
use tidegate_domain::access::{Grant, Read};
use tidegate_domain::ids::{AppId, EnvironmentId, KeyHash, LabelKey, LabelValue, MeterId, Vendor};
use tidegate_domain::model::{SpendFilter, SpendGroupBy, SpendQuery, SpendReport};
use tidegate_domain::num::Timestamp;
use tidegate_domain::rules::prices::Schedules;
use tidegate_domain::rules::spend::{Group, SpendPart, SpendTotals, spend_parts};

use super::rows::{PriceRow, invalid, json, total};
use super::{Ledger, LedgerError, QuerySnafu};

/// The join that adds each reservation line's meter, as `m`, which only its vendor needs: every
/// line's meter exists (a foreign key), so the join drops and repeats no line.
const METERS: &str = " JOIN meters m ON m.tenant_id = l.tenant_id AND m.id = l.meter_id";

/// Builds the `BEGIN` statement for a spend report transaction, setting `statement_timeout`
/// locally in the same round trip so runaway queries cannot hold connections past the configured
/// spend timeout.
pub(crate) fn spend_begin_sql(timeout: Duration) -> AssertSqlSafe<String> {
    AssertSqlSafe(format!(
        "BEGIN READ ONLY ISOLATION LEVEL REPEATABLE READ; SET LOCAL statement_timeout = '{}ms'",
        timeout.as_millis()
    ))
}

impl Ledger<'_> {
    /// Loads the tenant's effective prices and `kept_since` in one compile-checked statement.
    async fn spend_metadata(&mut self) -> Result<(Schedules, Option<Timestamp>), LedgerError> {
        let row = sqlx::query!(
            r#"SELECT coalesce((
                        SELECT json_agg(json_build_object(
                          'meter_id', p.meter_id, 'starts_at', p.starts_at,
                          'microdollars', p.microdollars, 'units', p.units,
                          'tier_meters', p.tier_meters, 'tier_from', p.tier_from,
                          'tier_microdollars', p.tier_microdollars, 'tier_units', p.tier_units
                        ) ORDER BY p.meter_id, p.starts_at)
                        FROM tenant_prices p
                        WHERE p.tenant_id = $1
                      ), '[]') AS "prices!: Json<Vec<PriceRow>>",
                      (SELECT r.kept_since FROM retention r WHERE r.tenant_id = $1)
                        AS kept_since"#,
            self.tenant.as_str(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading spend metadata",
        })?;
        decode_metadata(row.prices.0, row.kept_since)
    }

    /// Loads the tenant's effective prices and `kept_since` while verifying `key` in the same
    /// compile-checked statement (`None` if the key was revoked).
    async fn spend_metadata_for_key(
        &mut self,
        key: &KeyHash,
    ) -> Result<Option<(Schedules, Option<Timestamp>)>, LedgerError> {
        let row = sqlx::query!(
            r#"WITH caller AS (
                 SELECT 1 FROM api_keys WHERE tenant_id = $1 AND hash = $2
               )
               SELECT EXISTS (SELECT 1 FROM caller) AS "caller!",
                      coalesce((
                        SELECT json_agg(json_build_object(
                          'meter_id', p.meter_id, 'starts_at', p.starts_at,
                          'microdollars', p.microdollars, 'units', p.units,
                          'tier_meters', p.tier_meters, 'tier_from', p.tier_from,
                          'tier_microdollars', p.tier_microdollars, 'tier_units', p.tier_units
                        ) ORDER BY p.meter_id, p.starts_at)
                        FROM tenant_prices p, caller
                        WHERE p.tenant_id = $1
                      ), '[]') AS "prices!: Json<Vec<PriceRow>>",
                      (SELECT r.kept_since FROM retention r, caller WHERE r.tenant_id = $1)
                        AS kept_since"#,
            self.tenant.as_str(),
            key.as_str(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading spend metadata",
        })?;
        if !row.caller {
            return Ok(None);
        }
        decode_metadata(row.prices.0, row.kept_since).map(Some)
    }

    /// The spend report (§5.27), of the reservations the tenant still keeps.
    ///
    /// Each reservation counts at its settled quantity, or its estimate until it settles, in the
    /// period it was made in, priced at its meter's price then. The range is cut at every
    /// boundary and wherever any meter's price starts inside it, and each part's spend is priced
    /// once; spend totals and distinct label keys are collected in a single pass over matching
    /// reservations, evaluating tiered steps through `price_step`.
    pub async fn spend(
        &mut self,
        _grant: &Grant<Read>,
        query: &SpendQuery,
    ) -> Result<SpendReport, LedgerError> {
        let (schedules, kept_since) = self.spend_metadata().await?;
        self.spend_with_schedules(query, &schedules, kept_since)
            .await
    }

    /// As [`Self::spend`], verifying `key` in the metadata statement (`None` if revoked) so warm
    /// API key calls skip a standalone `use_key` round trip while still reading live
    /// `tenant_prices` inside the transaction's snapshot.
    pub(crate) async fn spend_for_key(
        &mut self,
        _grant: &Grant<Read>,
        key: &KeyHash,
        query: &SpendQuery,
    ) -> Result<Option<SpendReport>, LedgerError> {
        let Some((schedules, kept_since)) = self.spend_metadata_for_key(key).await? else {
            return Ok(None);
        };
        self.spend_with_schedules(query, &schedules, kept_since)
            .await
            .map(Some)
    }

    /// Executes the single-pass spend + label-keys query with already-loaded schedules and
    /// `kept_since`.
    async fn spend_with_schedules(
        &mut self,
        query: &SpendQuery,
        schedules: &Schedules,
        kept_since: Option<Timestamp>,
    ) -> Result<SpendReport, LedgerError> {
        let from = query
            .boundaries
            .first()
            .get()
            .max(kept_since.map_or(0, Timestamp::get));
        let to = query.boundaries.last().get();
        let parts = spend_parts(&query.boundaries, schedules);
        let mut sql =
            build_single_pass_sql(self.tenant.as_str(), query, &parts, schedules, from, to);
        let rows = sql
            .build()
            .fetch_all(&mut *self.conn)
            .await
            .context(QuerySnafu {
                doing: "adding up spend",
            })?;

        let read = |error| LedgerError::Query {
            doing: "reading a spend row",
            source: error,
        };
        let mut totals = SpendTotals::new(schedules);
        let mut label_keys: Vec<LabelKey> = Vec::new();

        for row in rows {
            let kind: i16 = row.try_get("kind").map_err(read)?;
            match kind {
                1 => accumulate_spend_row(&row, &parts, &mut totals)?,
                2 => {
                    let key: String = row.try_get("key").map_err(|error| LedgerError::Query {
                        doing: "reading spend's label keys",
                        source: error,
                    })?;
                    label_keys
                        .push(LabelKey::parse(&key).map_err(invalid("a reservation's label key"))?);
                }
                other => {
                    return Err(LedgerError::InvalidRow {
                        what: "a spend row's kind",
                        message: format!("unexpected row kind {other}"),
                    });
                }
            }
        }

        Ok(SpendReport {
            rows: totals.rows(),
            label_keys,
            kept_since,
        })
    }
}

/// Decodes the effective prices and optional `kept_since` timestamp returned by metadata queries.
fn decode_metadata(
    price_rows: Vec<PriceRow>,
    kept_since: Option<i64>,
) -> Result<(Schedules, Option<Timestamp>), LedgerError> {
    let prices = price_rows
        .into_iter()
        .map(PriceRow::decode)
        .collect::<Result<Vec<_>, _>>()?;
    let kept_since = kept_since
        .map(Timestamp::try_from)
        .transpose()
        .map_err(invalid("where the kept spend starts"))?;
    Ok((Schedules::new(prices), kept_since))
}

/// Decodes one spend aggregation row (`kind = 1`) and adds it to `totals`.
fn accumulate_spend_row(
    row: &sqlx::postgres::PgRow,
    parts: &[SpendPart],
    totals: &mut SpendTotals<'_>,
) -> Result<(), LedgerError> {
    let read = |error| LedgerError::Query {
        doing: "reading a spend row",
        source: error,
    };
    let part: i64 = row.try_get("part").map_err(read)?;
    let group: serde_json::Value = row.try_get("grp").map_err(read)?;
    let meter: String = row.try_get("meter_id").map_err(read)?;
    let step: i32 = row.try_get("step").map_err(read)?;
    let quantity: String = row.try_get("quantity").map_err(read)?;
    // `width_bucket` counts from 1.
    let part = usize::try_from(part - 1)
        .ok()
        .and_then(|index| parts.get(index))
        .ok_or_else(|| LedgerError::InvalidRow {
            what: "a spend row's part",
            message: format!("there is no part {part}"),
        })?;
    totals.add(
        part,
        json::<Group>("a spend row's group", group)?,
        MeterId::parse(&meter).map_err(invalid("a spend row's meter"))?,
        usize::try_from(step).map_err(invalid("a spend row's step"))?,
        total("a spend row's quantity", &quantity)?,
    );
    Ok(())
}

/// Builds the combined spend + label-keys SQL statement.
///
/// Combines spend aggregation and distinct `"C"`-ordered `label_keys` extraction in one `UNION ALL`
/// round trip while keeping both branches parallel-safe in Postgres. Joining `unnest(part_nums)`
/// against `width_bucket` gives Postgres the exact part cardinality so it chooses an in-memory
/// `Partial HashAggregate` instead of spilling an external merge sort, and `DISTINCT
/// jsonb_object_keys(r.labels)` keeps label-key output bounded by distinct key names even under
/// high-cardinality label values. Tiered meters evaluate their step through `price_step`.
fn build_single_pass_sql(
    tenant: &str,
    query: &SpendQuery,
    parts: &[SpendPart],
    schedules: &Schedules,
    from: i64,
    to: i64,
) -> QueryBuilder<Postgres> {
    let starts: Vec<i64> = parts.iter().map(|part| part.start.get()).collect();
    let part_nums: Vec<i64> = (1..=parts.len())
        .map(|i| i64::try_from(i).unwrap_or(i64::MAX))
        .collect();
    // The step of its price's tiers each line reached, read from its reservation's lines through
    // `price_step`, only on a meter that has a price with tiers; every other line is at step 0.
    let tiered: Vec<&str> = schedules
        .prices()
        .filter(|price| price.tiers.is_some())
        .map(|price| &price.meter)
        .filter(|meter| {
            query
                .filter
                .meters
                .as_ref()
                .is_none_or(|allowed| allowed.as_slice().contains(meter))
        })
        .map(MeterId::as_str)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let has_tiers = !tiered.is_empty();
    let by_vendor = query
        .group_by
        .as_slice()
        .iter()
        .any(|facet| matches!(facet, SpendGroupBy::Vendor {}));

    let mut sql =
        QueryBuilder::<Postgres>::new("(SELECT 1::int2 AS kind, s.part, jsonb_build_array(");
    let mut grp_args = sql.separated(", ");
    for (i, facet) in query.group_by.as_slice().iter().enumerate() {
        if matches!(facet, SpendGroupBy::Meter {}) {
            grp_args.push("s.meter_id");
        } else {
            grp_args.push(format!("s.g{i}"));
        }
    }
    sql.push(") AS grp, s.meter_id, ");
    if has_tiers {
        sql.push("s.step");
    } else {
        sql.push("0::int4 AS step");
    }
    sql.push(
        ", sum(s.qty)::text AS quantity, NULL::text AS key
         FROM (SELECT p.part",
    );
    for (i, facet) in query.group_by.as_slice().iter().enumerate() {
        if matches!(facet, SpendGroupBy::Meter {}) {
            continue;
        }
        sql.push(", ");
        match facet {
            SpendGroupBy::App {} => sql.push("r.app_id"),
            SpendGroupBy::Environment {} => sql.push("r.environment"),
            SpendGroupBy::Vendor {} => sql.push("m.vendor"),
            SpendGroupBy::Meter {} => unreachable!(),
            SpendGroupBy::Label { key } => {
                sql.push("(r.labels ->> ").push_bind(key.as_str()).push(")")
            }
        };
        sql.push(format!(" AS g{i}"));
    }
    sql.push(", l.meter_id");
    if has_tiers {
        sql.push(", CASE WHEN l.meter_id = ANY(")
            .push_bind(tiered)
            .push(
                "::text[]) THEN price_step(r.tenant_id, r.id, l.meter_id, r.reserved_at) \
                 ELSE 0 END AS step",
            );
    }
    sql.push(
        ", coalesce(l.actual, l.estimate) AS qty
         FROM reservations r
         LEFT JOIN unnest(",
    )
    .push_bind(part_nums)
    .push("::bigint[]) AS p(part) ON p.part = width_bucket(r.reserved_at, ")
    .push_bind(starts)
    .push(
        "::bigint[])::bigint
         JOIN reservation_lines l
           ON l.tenant_id = r.tenant_id AND l.reservation_id = r.id",
    );
    if by_vendor || query.filter.vendors.is_some() {
        sql.push(METERS);
    }
    push_range(&mut sql, tenant, from, to);
    push_reservation_filter(&mut sql, &query.filter);
    push_line_filter(&mut sql, &query.filter);

    sql.push(") s GROUP BY s.part");
    for (i, facet) in query.group_by.as_slice().iter().enumerate() {
        if !matches!(facet, SpendGroupBy::Meter {}) {
            sql.push(format!(", s.g{i}"));
        }
    }
    sql.push(", s.meter_id");
    if has_tiers {
        sql.push(", s.step");
    }
    sql.push(
        r#") UNION ALL (SELECT 2::int2 AS kind, NULL::bigint, NULL::jsonb, NULL::text,
                               NULL::int4, NULL::text, k.key
                        FROM (SELECT DISTINCT j.key COLLATE "C" AS key
                              FROM reservations r
                              CROSS JOIN LATERAL jsonb_object_keys(r.labels) AS j (key)"#,
    );
    push_range(&mut sql, tenant, from, to);
    push_reservation_filter(&mut sql, &query.filter);
    if query.filter.vendors.is_some() || query.filter.meters.is_some() {
        sql.push(" AND EXISTS (SELECT 1 FROM reservation_lines l");
        if query.filter.vendors.is_some() {
            sql.push(METERS);
        }
        sql.push(" WHERE l.tenant_id = r.tenant_id AND l.reservation_id = r.id");
        push_line_filter(&mut sql, &query.filter);
        sql.push(")");
    }
    sql.push(" ORDER BY 1) k)");

    sql
}

/// Appends the `WHERE` that keeps the tenant's reservations made from `from` up to `to`, which
/// reads them from `reservations_by_time`.
fn push_range(sql: &mut QueryBuilder<Postgres>, tenant: &str, from: i64, to: i64) {
    sql.push(" WHERE r.tenant_id = ")
        .push_bind(tenant)
        .push(" AND r.reserved_at >= ")
        .push_bind(from)
        .push(" AND r.reserved_at < ")
        .push_bind(to);
}

/// Appends the conditions, each after an `AND`, that keep the reservations `filter` counts by
/// their app, environment, and labels, over `reservations r`. Each facet lists at least one
/// value, by the filter's rules; values the tenant never used match nothing.
fn push_reservation_filter(sql: &mut QueryBuilder<Postgres>, filter: &SpendFilter) {
    if let Some(apps) = &filter.apps {
        let named = apps
            .as_slice()
            .iter()
            .flatten()
            .map(AppId::as_str)
            .collect::<Vec<_>>();
        let unnamed = apps.as_slice().iter().any(Option::is_none);
        match (named.is_empty(), unnamed) {
            // Null is keys without an app.
            (true, _) => sql.push(" AND r.app_id IS NULL"),
            (false, true) => sql
                .push(" AND (r.app_id = ANY(")
                .push_bind(named)
                .push(") OR r.app_id IS NULL)"),
            (false, false) => sql.push(" AND r.app_id = ANY(").push_bind(named).push(")"),
        };
    }
    if let Some(environments) = &filter.environments {
        let values = environments
            .as_slice()
            .iter()
            .map(EnvironmentId::as_str)
            .collect::<Vec<_>>();
        sql.push(" AND r.environment = ANY(")
            .push_bind(values)
            .push(")");
    }
    if let Some(labels) = &filter.labels {
        for (key, values) in labels.iter() {
            let values = values.iter().map(LabelValue::as_str).collect::<Vec<_>>();
            sql.push(" AND (r.labels ->> ")
                .push_bind(key.as_str())
                .push(") = ANY(")
                .push_bind(values)
                .push(")");
        }
    }
}

/// Appends the conditions, each after an `AND`, that keep the reservation lines `filter`
/// counts by their vendor and meter, over `reservation_lines l` and, where it names vendors,
/// `meters m`. Each facet lists at least one value, by the filter's rules.
fn push_line_filter(sql: &mut QueryBuilder<Postgres>, filter: &SpendFilter) {
    if let Some(vendors) = &filter.vendors {
        let values = vendors
            .as_slice()
            .iter()
            .map(Vendor::as_str)
            .collect::<Vec<_>>();
        sql.push(" AND m.vendor = ANY(").push_bind(values).push(")");
    }
    if let Some(meters) = &filter.meters {
        let values = meters
            .as_slice()
            .iter()
            .map(MeterId::as_str)
            .collect::<Vec<_>>();
        sql.push(" AND l.meter_id = ANY(")
            .push_bind(values)
            .push(")");
    }
}
