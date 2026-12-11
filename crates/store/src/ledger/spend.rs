//! The spend report: what reservations spent in each of the query's periods,
//! by meter and by the group it asks for, of the reservations its filter counts.
//!
//! Its SQL depends on the query's grouping and filter, so it is built at runtime, binding every
//! label key and value; nothing from the request is ever put in the SQL text.

use std::collections::BTreeSet;
use std::time::Duration;

use snafu::ResultExt;
use sqlx::types::Json;
use sqlx::{Postgres, QueryBuilder, Row};
use tidegate_domain::access::{Grant, Read};
use tidegate_domain::ids::{AppId, EnvironmentId, LabelKey, LabelValue, MeterId, Vendor};
use tidegate_domain::model::{SpendFilter, SpendGroupBy, SpendQuery, SpendReport};
use tidegate_domain::num::Timestamp;
use tidegate_domain::rules::prices::Schedules;
use tidegate_domain::rules::spend::{Group, SpendTotals, spend_parts};

use super::rows::{PriceRow, invalid, json, total};
use super::{Ledger, LedgerError, QuerySnafu};

/// The join that adds each reservation line's meter, as `m`, which only its vendor needs: every
/// line's meter exists (a foreign key), so the join drops and repeats no line.
const METERS: &str = " JOIN meters m ON m.tenant_id = l.tenant_id AND m.id = l.meter_id";

impl Ledger<'_> {
    /// The spend report (§5.27), of the reservations the tenant still keeps, its statements
    /// given `timeout` in place of the database timeout every connection starts with: a report
    /// reads every reservation in its range, which for a busy organization's month takes seconds
    /// of the database's time. It runs in a read's transaction, which the timeout lasts until.
    ///
    /// Each reservation counts at its settled quantity, or its estimate until it settles, in the
    /// period it was made in, priced at its meter's price then. The range is cut at every
    /// boundary and wherever any meter's price starts inside it, and each part's spend is priced
    /// once. The prices are read from the database for each report, never from a replica's
    /// cache, so a list price `tidegate migrate` changed counts at once. Every part, and the
    /// label keys, are added up in one pass over the range's reservations.
    pub async fn spend(
        &mut self,
        _grant: &Grant<Read>,
        query: &SpendQuery,
        timeout: Duration,
    ) -> Result<SpendReport, LedgerError> {
        let (schedules, kept_since) = self.spend_prices(timeout).await?;
        let parts = spend_parts(&query.boundaries, &schedules);
        let starts = parts
            .iter()
            .map(|part| part.start.get())
            .collect::<Vec<_>>();
        let numbers = (1..=i64::try_from(parts.len()).unwrap_or(i64::MAX)).collect::<Vec<_>>();
        // Only what the tenant still keeps: reservations from where its kept spend starts. A
        // few older ones a budget's current window still holds may remain, and counting them
        // would show a past that is part there and part gone.
        let (from, to) = (
            query
                .boundaries
                .first()
                .get()
                .max(kept_since.map_or(0, Timestamp::get)),
            query.boundaries.last().get(),
        );
        let facets = query.group_by.as_slice();
        let by_vendor = facets
            .iter()
            .any(|facet| matches!(facet, SpendGroupBy::Vendor {}));

        // Each of the range's lines the filter counts, read by time, with its reservation's part
        // and labels, the facets it is grouped by, and the step of its price's tiers it reached.
        // The parts are back to back, in order, and cover the range, so each line's reservation
        // is in the part whose start `width_bucket` finds by a binary search of the parts'
        // starts, counting from 1. Joining that to the parts' numbers tells the planner how few
        // parts there are, so it adds them up in memory rather than sorting every line.
        let mut sql = QueryBuilder::<Postgres>::new("WITH lines AS (SELECT p.part");
        for (index, facet) in facets.iter().enumerate() {
            match facet {
                SpendGroupBy::App {} => sql.push(", r.app_id"),
                SpendGroupBy::Environment {} => sql.push(", r.environment"),
                SpendGroupBy::Vendor {} => sql.push(", m.vendor"),
                SpendGroupBy::Meter {} => sql.push(", l.meter_id"),
                SpendGroupBy::Label { key } => sql
                    .push(", (r.labels ->> ")
                    .push_bind(key.as_str())
                    .push(")"),
            };
            sql.push(format_args!(" AS g{index}"));
        }
        sql.push(", l.meter_id, ");
        // The step is read from the line's reservation's lines, only on a meter that has a price
        // with tiers; every other line is at step 0. Every part has one price per meter, so the
        // step is that price's. `price_step` is the one place SQL reads a step, as settlement
        // and the operating guide's queries do (DESIGN.md, "Invariants").
        let tiered = schedules
            .prices()
            .filter(|price| price.tiers.is_some())
            .map(|price| price.meter.as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        if tiered.is_empty() {
            sql.push("0");
        } else {
            sql.push("CASE WHEN l.meter_id = ANY(")
                .push_bind(tiered)
                .push(
                    "::text[]) THEN price_step(r.tenant_id, r.id, l.meter_id, r.reserved_at) \
                     ELSE 0 END",
                );
        }
        sql.push(
            " AS step, coalesce(l.actual, l.estimate) AS quantity, r.labels
             FROM reservations r LEFT JOIN unnest(",
        )
        .push_bind(numbers)
        .push("::bigint[]) AS p (part) ON p.part = width_bucket(r.reserved_at, ")
        .push_bind(starts)
        .push(
            "::bigint[])
             JOIN reservation_lines l ON l.tenant_id = r.tenant_id AND l.reservation_id = r.id",
        );
        if by_vendor || query.filter.vendors.is_some() {
            sql.push(METERS);
        }
        push_range(&mut sql, self.tenant.as_str(), from, to);
        push_reservation_filter(&mut sql, &query.filter);
        push_line_filter(&mut sql, &query.filter);
        // The lines added up two ways at once: by part, group, meter, and step for the spend;
        // and by labels, whose keys are the report's label keys. Those are of the reservations
        // with a line the filter counts, which, as every reservation names a meter at least, is
        // every reservation in the range when the filter names no vendor or meter. Only the
        // distinct keys leave the database, however many distinct labels there are.
        sql.push(
            "), sums AS (
               SELECT GROUPING(meter_id) = 1 AS of_labels, part, jsonb_build_array(",
        );
        let mut groups = sql.separated(", ");
        for index in 0..facets.len() {
            groups.push(format_args!("g{index}"));
        }
        sql.push(
            ") AS grp, meter_id, step, sum(quantity)::text AS quantity, labels
               FROM lines GROUP BY GROUPING SETS ((part, ",
        );
        for index in 0..facets.len() {
            sql.push(format_args!("g{index}, "));
        }
        sql.push(
            "meter_id, step), (labels))
             )
             SELECT part, grp, meter_id, step, quantity, NULL::text AS key
             FROM sums WHERE NOT of_labels
             UNION ALL
             SELECT DISTINCT NULL::bigint, NULL::jsonb, NULL::text, NULL::integer, NULL::text, j.key
             FROM sums CROSS JOIN LATERAL jsonb_object_keys(sums.labels) AS j (key)
             WHERE of_labels",
        );
        let rows = sql
            .build()
            .fetch_all(&mut *self.conn)
            .await
            .context(QuerySnafu {
                doing: "adding up spend",
            })?;

        let mut totals = SpendTotals::new(&schedules);
        // Sorted as the API answers them, bytewise.
        let mut label_keys = BTreeSet::new();
        for row in rows {
            let read = |error| LedgerError::Query {
                doing: "reading a spend row",
                source: error,
            };
            let key: Option<String> = row.try_get("key").map_err(read)?;
            if let Some(key) = key {
                label_keys.insert(key);
                continue;
            }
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
        }
        let label_keys = label_keys
            .iter()
            .map(|key| LabelKey::parse(key).map_err(invalid("a reservation's label key")))
            .collect::<Result<Vec<_>, _>>()?;

        Ok(SpendReport {
            rows: totals.rows(),
            label_keys,
            kept_since,
        })
    }

    /// Every price in effect and where the tenant's kept spend starts, for a spend report, in
    /// one statement that also gives the rest of the read's transaction's statements `timeout`.
    async fn spend_prices(
        &mut self,
        timeout: Duration,
    ) -> Result<(Schedules, Option<Timestamp>), LedgerError> {
        let milliseconds = format!("{}ms", timeout.as_millis());
        let row = sqlx::query!(
            r#"SELECT set_config('statement_timeout', $2, true) AS "timeout!",
                      (SELECT kept_since FROM retention WHERE tenant_id = $1) AS kept_since,
                      coalesce((
                        SELECT json_agg(json_build_object(
                          'meter_id', p.meter_id, 'starts_at', p.starts_at,
                          'microdollars', p.microdollars, 'units', p.units,
                          'tier_meters', p.tier_meters, 'tier_from', p.tier_from,
                          'tier_microdollars', p.tier_microdollars, 'tier_units', p.tier_units
                        ) ORDER BY p.meter_id, p.starts_at)
                        FROM tenant_prices p
                        WHERE p.tenant_id = $1
                      ), '[]') AS "prices!: Json<Vec<PriceRow>>""#,
            self.tenant.as_str(),
            milliseconds,
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading a spend report's prices",
        })?;
        let prices = row
            .prices
            .0
            .into_iter()
            .map(PriceRow::decode)
            .collect::<Result<Vec<_>, _>>()?;
        let kept_since = row
            .kept_since
            .map(Timestamp::try_from)
            .transpose()
            .map_err(invalid("where the kept spend starts"))?;
        Ok((Schedules::new(prices), kept_since))
    }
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
