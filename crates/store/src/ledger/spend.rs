//! The spend report: what reservations spent in each of the query's periods,
//! by meter and by the group it asks for, of the reservations its filter counts.
//!
//! Its SQL depends on the query's grouping and filter, so it is built at runtime, binding every
//! label key and value; nothing from the request is ever put in the SQL text.

use std::collections::BTreeSet;
use std::time::Duration;

use futures_util::TryStreamExt as _;
use snafu::ResultExt;
use sqlx::types::Json;
use sqlx::{Postgres, QueryBuilder, Row};
use tidegate_domain::access::{Grant, Read};
use tidegate_domain::ids::{AppId, EnvironmentId, LabelKey, LabelValue, MeterId, Vendor};
use tidegate_domain::model::groups::Group;
use tidegate_domain::model::{SpendFilter, SpendGroupBy, SpendQuery, SpendReport};
use tidegate_domain::num::Timestamp;
use tidegate_domain::rules::prices::Schedules;
use tidegate_domain::rules::spend::{SpendTotals, spend_parts};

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
    /// Its rows and label keys are read one at a time, never gathered first, and only until the
    /// report would take more than `most` bytes ([`SpendTotals`]). It then fails with
    /// [`LedgerError::SpendReportTooLarge`], so that its connection is closed, which ends the
    /// statement, rather than read to the end of the rows still arriving on it.
    ///
    /// Each reservation counts at its settled quantity, or its estimate until it settles, in the
    /// period it was made in, priced at its meter's price then. The range is cut at every
    /// boundary and wherever any meter's price starts inside it, and each part's spend is priced
    /// once; every part is added up in one query. The prices are read from the database for each
    /// report, never from a replica's cache, so a list price `tidegate migrate` changed counts at
    /// once.
    pub async fn spend(
        &mut self,
        _grant: &Grant<Read>,
        query: &SpendQuery,
        most: usize,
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
        let by_vendor = query
            .group_by
            .as_slice()
            .iter()
            .any(|facet| matches!(facet, SpendGroupBy::Vendor {}));

        // Only the range's reservations, read by time. The parts are back to back, in order, and
        // cover the range, so each of them is in the part whose start `width_bucket` finds by a
        // binary search of the parts' starts, counting from 1. Grouping by that number joined to
        // the list of the parts' numbers, rather than by `width_bucket` itself, tells the planner
        // how few parts there are: it then adds the lines up in a hash table in memory, where
        // otherwise it expects a group for nearly every line and sorts them all, on disk for a
        // busy month (docs/benchmarks.md).
        let mut sql = QueryBuilder::<Postgres>::new("SELECT p.part, jsonb_build_array(");
        let mut groups = sql.separated(", ");
        for facet in query.group_by.as_slice() {
            match facet {
                SpendGroupBy::App {} => groups.push("r.app_id"),
                SpendGroupBy::Environment {} => groups.push("r.environment"),
                SpendGroupBy::Vendor {} => groups.push("m.vendor"),
                SpendGroupBy::Meter {} => groups.push("l.meter_id"),
                SpendGroupBy::Label { key } => groups
                    .push("(r.labels ->> ")
                    .push_bind_unseparated(key.as_str())
                    .push_unseparated(")"),
            };
        }
        sql.push(") AS grp, l.meter_id, ");
        // The step of its price's tiers each line reached, read from its reservation's lines,
        // only on a meter that has a price with tiers; every other line is at step 0. Every
        // part has one price per meter, so the step is that price's. Reading it through
        // `price_step` keeps one SQL definition of a step (DESIGN.md, "Invariants").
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
        // A left join, so a reservation outside every part would fail to read as a row with no
        // part rather than go uncounted.
        sql.push(
            " AS step, sum(coalesce(l.actual, l.estimate))::text AS quantity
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
        sql.push(" GROUP BY p.part, grp, l.meter_id, step");
        let mut totals = SpendTotals::new(&schedules, most);
        let mut rows = sql.build().fetch(&mut *self.conn);
        while let Some(row) = rows.try_next().await.context(QuerySnafu {
            doing: "adding up spend",
        })? {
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
            let added = totals.add(
                part,
                &json::<Group>("a spend row's group", group)?,
                MeterId::parse(&meter).map_err(invalid("a spend row's meter"))?,
                usize::try_from(step).map_err(invalid("a spend row's step"))?,
                total("a spend row's quantity", &quantity)?,
            );
            added.map_err(|refusal| LedgerError::SpendReportTooLarge { refusal })?;
        }
        drop(rows);

        // The label keys of the range's reservations the filter counts, in a scan of their own:
        // adding them up in the spend's pass would group by every distinct labels object, which
        // for a label unique to each reservation is a group per reservation (docs/benchmarks.md).
        // A filter on lines keeps those with a line it counts; without one, every reservation in
        // the range counts, and its lines go unread. That takes each reservation to have a line,
        // as every request names a meter at least: one without would add its label keys here,
        // where joining its lines would leave it out.
        let mut sql = QueryBuilder::<Postgres>::new(
            r#"SELECT DISTINCT j.key COLLATE "C" AS key
               FROM reservations r CROSS JOIN LATERAL jsonb_object_keys(r.labels) AS j (key)"#,
        );
        push_range(&mut sql, self.tenant.as_str(), from, to);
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
        sql.push(" ORDER BY 1");
        let mut keys = sql.build_query_scalar::<String>().fetch(&mut *self.conn);
        while let Some(key) = keys.try_next().await.context(QuerySnafu {
            doing: "listing spend's label keys",
        })? {
            let key = LabelKey::parse(&key).map_err(invalid("a reservation's label key"))?;
            totals
                .add_label_key(key)
                .map_err(|refusal| LedgerError::SpendReportTooLarge { refusal })?;
        }
        drop(keys);

        totals
            .report(kept_since)
            .map_err(|refusal| LedgerError::SpendReportTooLarge { refusal })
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
