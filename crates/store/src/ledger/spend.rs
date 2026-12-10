//! The spend report: what reservations spent in each of the query's periods,
//! by meter and by the group it asks for, of the reservations its filter counts.
//!
//! Its SQL depends on the query's grouping and filter, so it is built at runtime, binding every
//! label key and value; nothing from the request is ever put in the SQL text.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde::Deserialize;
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
use super::{Ledger, LedgerError, MissingRowSnafu, QuerySnafu};
use crate::cache::CachedTenant;

/// The join that adds each reservation line's meter, as `m`, which only its vendor needs: every
/// line's meter exists (a foreign key), so the join drops and repeats no line.
const METERS: &str = " JOIN meters m ON m.tenant_id = l.tenant_id AND m.id = l.meter_id";

/// Outcome of the verified-cache single-pass spend report read.
pub(crate) enum FastSpend {
    /// Key and `tenants.last_change` verified in Postgres; report assembled.
    Hit(SpendReport),
    /// The API key no longer exists in Postgres.
    Unauthenticated,
    /// `tenants.last_change` advanced since the snapshot was cached.
    Stale,
}

/// Builds the `BEGIN` statement for a spend report transaction, setting `statement_timeout`
/// locally in the same round trip so runaway queries cannot hold connections past the configured
/// spend timeout.
pub(crate) fn spend_begin_sql(timeout: Duration) -> AssertSqlSafe<String> {
    AssertSqlSafe(format!(
        "BEGIN READ ONLY ISOLATION LEVEL REPEATABLE READ; SET LOCAL statement_timeout = '{}ms'",
        timeout.as_millis()
    ))
}

/// Metadata needed to build an uncached spend report, loaded in one statement inside the
/// transaction's snapshot.
#[derive(Deserialize)]
struct SpendMetadata {
    prices: Vec<PriceRow>,
    kept_since: Option<i64>,
}

/// Active tiered pricing rules for the `(part, meter)` pairs in a spend query's range, flattened
/// into bound SQL array parameters for set-based tier step evaluation.
struct ActiveTiers<'a> {
    /// 1-based part numbers matching `width_bucket`.
    rule_parts: Vec<i64>,
    /// Priced meter ids for each tiered `(part, meter)` rule.
    rule_meters: Vec<&'a str>,
    /// Index into the deduplicated `over` meter groups for each rule.
    rule_groups: Vec<i32>,
    /// Postgres numeric array literals (`"{100,500}"`) of strictly increasing `step.from` thresholds.
    rule_froms: Vec<String>,
    /// Flattened `(group_id, meter_id)` pairs mapping each group to its `over` meters.
    group_ids: Vec<i32>,
    group_meters: Vec<&'a str>,
}

impl<'a> ActiveTiers<'a> {
    /// Collects every `(part, meter)` pair in `parts` whose active price in `schedules` has tiers,
    /// narrowing to `filter.meters` when specified.
    fn build(parts: &[SpendPart], schedules: &'a Schedules, filter: &SpendFilter) -> Self {
        let tiered_meters: BTreeSet<&MeterId> = schedules
            .prices()
            .filter(|price| price.tiers.is_some())
            .map(|price| &price.meter)
            .filter(|meter| {
                filter
                    .meters
                    .as_ref()
                    .is_none_or(|allowed| allowed.as_slice().contains(meter))
            })
            .collect();

        let mut over_groups: BTreeMap<&[MeterId], i32> = BTreeMap::new();
        let mut rule_parts = Vec::new();
        let mut rule_meters = Vec::new();
        let mut rule_groups = Vec::new();
        let mut rule_froms = Vec::new();
        let mut group_ids = Vec::new();
        let mut group_meters = Vec::new();

        for (index, part) in parts.iter().enumerate() {
            let Ok(part_num) = i64::try_from(index + 1) else {
                continue;
            };
            for meter in &tiered_meters {
                let Some(price) = schedules.price_at(meter.as_str(), part.start.get()) else {
                    continue;
                };
                let Some(tiers) = &price.tiers else {
                    continue;
                };
                let over = tiers.over.as_slice();
                let group_id = if let Some(&existing) = over_groups.get(over) {
                    existing
                } else {
                    let next_id = i32::try_from(over_groups.len()).unwrap_or(i32::MAX);
                    over_groups.insert(over, next_id);
                    for over_meter in over {
                        group_ids.push(next_id);
                        group_meters.push(over_meter.as_str());
                    }
                    next_id
                };
                let mut from_literal = String::from("{");
                for (step_idx, step) in tiers.steps.as_slice().iter().enumerate() {
                    if step_idx > 0 {
                        from_literal.push(',');
                    }
                    from_literal.push_str(&step.from.get().to_string());
                }
                from_literal.push('}');
                rule_parts.push(part_num);
                rule_meters.push(meter.as_str());
                rule_groups.push(group_id);
                rule_froms.push(from_literal);
            }
        }

        Self {
            rule_parts,
            rule_meters,
            rule_groups,
            rule_froms,
            group_ids,
            group_meters,
        }
    }

    fn is_empty(&self) -> bool {
        self.rule_parts.is_empty()
    }
}

/// Optional verified-cache guard parameters for [`execute_single_pass_spend`].
struct CacheGuard<'a> {
    key: &'a KeyHash,
    last_change: i64,
}

impl Ledger<'_> {
    /// Gives the rest of the read's transaction's statements `timeout`, in place of the database
    /// timeout every connection starts with: a spend report reads every reservation in its range,
    /// which for a busy organization's month takes seconds of the database's time.
    pub async fn spend_timeout(&mut self, timeout: Duration) -> Result<(), LedgerError> {
        let milliseconds = format!("{}ms", timeout.as_millis());
        sqlx::query!(
            "SELECT set_config('statement_timeout', $1, true)",
            milliseconds
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "giving a spend report its timeout",
        })?;
        Ok(())
    }

    /// Loads the tenant's effective prices and `kept_since` in one statement.
    async fn spend_metadata(&mut self) -> Result<(Schedules, Option<Timestamp>), LedgerError> {
        let row: Json<SpendMetadata> = sqlx::query_scalar(
            "SELECT json_build_object(
               'prices', (
                 SELECT coalesce(json_agg(json_build_object(
                          'meter_id', meter_id, 'starts_at', starts_at,
                          'microdollars', microdollars, 'units', units,
                          'tier_meters', tier_meters, 'tier_from', tier_from,
                          'tier_microdollars', tier_microdollars, 'tier_units', tier_units
                        ) ORDER BY meter_id, starts_at), '[]')
                 FROM tenant_prices WHERE tenant_id = $1
               ),
               'kept_since', (SELECT kept_since FROM retention WHERE tenant_id = $1)
             )",
        )
        .bind(self.tenant.as_str())
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading spend metadata",
        })?;
        let prices = row
            .0
            .prices
            .into_iter()
            .map(PriceRow::decode)
            .collect::<Result<Vec<_>, _>>()?;
        let kept_since = row
            .0
            .kept_since
            .map(Timestamp::try_from)
            .transpose()
            .map_err(invalid("where the kept spend starts"))?;
        Ok((Schedules::new(prices), kept_since))
    }

    /// The spend report (§5.27), of the reservations the tenant still keeps.
    ///
    /// Each reservation counts at its settled quantity, or its estimate until it settles, in the
    /// period it was made in, priced at its meter's price then. The range is cut at every
    /// boundary and wherever any meter's price starts inside it, and each part's spend is priced
    /// once; spend totals and distinct label keys are collected in a single pass over matching
    /// reservations.
    pub async fn spend(
        &mut self,
        _grant: &Grant<Read>,
        query: &SpendQuery,
    ) -> Result<SpendReport, LedgerError> {
        let (schedules, kept_since) = self.spend_metadata().await?;
        let from = query
            .boundaries
            .first()
            .get()
            .max(kept_since.map_or(0, Timestamp::get));
        let to = query.boundaries.last().get();
        self.spend_with_schedules(query, &schedules, from, to, kept_since)
            .await
    }

    /// Single-pass spend report using a cached tenant snapshot, verifying `key` existence and
    /// `tenants.last_change` and reading `retention.kept_since` in the same SQL statement.
    pub(crate) async fn spend_cached(
        &mut self,
        _grant: &Grant<Read>,
        key: &KeyHash,
        query: &SpendQuery,
        snapshot: &CachedTenant,
    ) -> Result<FastSpend, LedgerError> {
        let parts = spend_parts(&query.boundaries, &snapshot.spend_schedules);
        let guard = CacheGuard {
            key,
            last_change: snapshot.last_change,
        };
        let from = query.boundaries.first().get();
        let to = query.boundaries.last().get();
        let mut sql = build_single_pass_sql(
            self.tenant.as_str(),
            query,
            &parts,
            &snapshot.spend_schedules,
            from,
            to,
            Some(&guard),
        );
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
        let mut header: Option<(bool, bool, Option<Timestamp>)> = None;
        let mut totals = SpendTotals::new(&snapshot.spend_schedules);
        let mut label_set: BTreeSet<String> = BTreeSet::new();

        for row in rows {
            let kind: i16 = row.try_get("kind").map_err(read)?;
            match kind {
                0 => {
                    let key_ok: bool = row.try_get("key_ok").map_err(read)?;
                    let tenant_ok: bool = row.try_get("tenant_ok").map_err(read)?;
                    let kept_since: Option<i64> = row.try_get("kept_since").map_err(read)?;
                    let kept_since = kept_since
                        .map(Timestamp::try_from)
                        .transpose()
                        .map_err(invalid("where the kept spend starts"))?;
                    header = Some((key_ok, tenant_ok, kept_since));
                }
                1 => accumulate_spend_row(&row, &parts, &mut totals)?,
                2 => collect_label_keys(&row, &mut label_set)?,
                other => {
                    return Err(LedgerError::InvalidRow {
                        what: "a spend row's kind",
                        message: format!("unexpected row kind {other}"),
                    });
                }
            }
        }

        let (key_ok, tenant_ok, kept_since) = header.ok_or(
            MissingRowSnafu {
                what: "spend cache verification row",
            }
            .build(),
        )?;
        if !key_ok {
            return Ok(FastSpend::Unauthenticated);
        }
        if !tenant_ok {
            return Ok(FastSpend::Stale);
        }

        let label_keys = parse_label_keys(&label_set)?;
        Ok(FastSpend::Hit(SpendReport {
            rows: totals.rows(),
            label_keys,
            kept_since,
        }))
    }

    /// Executes the single-pass spend query with already-loaded schedules and `kept_since`.
    async fn spend_with_schedules(
        &mut self,
        query: &SpendQuery,
        schedules: &Schedules,
        from: i64,
        to: i64,
        kept_since: Option<Timestamp>,
    ) -> Result<SpendReport, LedgerError> {
        let parts = spend_parts(&query.boundaries, schedules);
        let mut sql = build_single_pass_sql(
            self.tenant.as_str(),
            query,
            &parts,
            schedules,
            from,
            to,
            None,
        );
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
        let mut label_set: BTreeSet<String> = BTreeSet::new();

        for row in rows {
            let kind: i16 = row.try_get("kind").map_err(read)?;
            match kind {
                1 => accumulate_spend_row(&row, &parts, &mut totals)?,
                2 => collect_label_keys(&row, &mut label_set)?,
                other => {
                    return Err(LedgerError::InvalidRow {
                        what: "a spend row's kind",
                        message: format!("unexpected row kind {other}"),
                    });
                }
            }
        }

        let label_keys = parse_label_keys(&label_set)?;
        Ok(SpendReport {
            rows: totals.rows(),
            label_keys,
            kept_since,
        })
    }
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

/// Collects label keys from one label-key row (`kind = 2`) into `label_set`.
fn collect_label_keys(
    row: &sqlx::postgres::PgRow,
    label_set: &mut BTreeSet<String>,
) -> Result<(), LedgerError> {
    let read = |error| LedgerError::Query {
        doing: "reading spend's label keys",
        source: error,
    };
    let keys: Option<Vec<String>> = row.try_get("keys").map_err(read)?;
    if let Some(keys) = keys {
        label_set.extend(keys);
    }
    Ok(())
}

/// Validates and converts the sorted (`"C"` / bytewise UTF-8) set of label key strings.
fn parse_label_keys(label_set: &BTreeSet<String>) -> Result<Vec<LabelKey>, LedgerError> {
    label_set
        .iter()
        .map(|key| LabelKey::parse(key).map_err(invalid("a reservation's label key")))
        .collect()
}

/// Builds the single-pass spend + label-keys SQL statement.
///
/// Uses `GROUPING SETS` over a single scan of `reservations` and `reservation_lines` so both spend
/// totals and distinct label keys are produced in one pass. Joining `unnest(part_nums)` against
/// `width_bucket` gives Postgres the exact part cardinality so it chooses an in-memory
/// `HashAggregate` instead of spilling an external sort. When tiered prices are active in the
/// range, tier steps are computed via set-based joins against the in-memory schedules and
/// `width_bucket(measure, tier_from)` instead of per-row `price_step` calls.
fn build_single_pass_sql(
    tenant: &str,
    query: &SpendQuery,
    parts: &[SpendPart],
    schedules: &Schedules,
    from: i64,
    to: i64,
    guard: Option<&CacheGuard<'_>>,
) -> QueryBuilder<Postgres> {
    let starts: Vec<i64> = parts.iter().map(|part| part.start.get()).collect();
    let part_nums: Vec<i64> = (1..=parts.len())
        .map(|i| i64::try_from(i).unwrap_or(i64::MAX))
        .collect();
    let active_tiers = ActiveTiers::build(parts, schedules, &query.filter);
    let has_tiers = !active_tiers.is_empty();
    let has_line_filter = query.filter.vendors.is_some() || query.filter.meters.is_some();
    let by_vendor = query
        .group_by
        .as_slice()
        .iter()
        .any(|facet| matches!(facet, SpendGroupBy::Vendor {}));

    let mut sql = QueryBuilder::<Postgres>::new("");
    let mut need_comma = false;

    if guard.is_some() || has_tiers {
        sql.push("WITH ");
    }

    if let Some(guard) = guard {
        sql.push(
            "guard AS (
               SELECT
                 EXISTS (SELECT 1 FROM api_keys WHERE tenant_id = ",
        )
        .push_bind(tenant)
        .push(" AND hash = ")
        .push_bind(guard.key.as_str())
        .push(
            ") AS key_ok,
                 EXISTS (SELECT 1 FROM tenants WHERE id = ",
        )
        .push_bind(tenant)
        .push(" AND last_change = ")
        .push_bind(guard.last_change)
        .push(
            ") AS tenant_ok,
                 (SELECT kept_since FROM retention WHERE tenant_id = ",
        )
        .push_bind(tenant)
        .push(") AS kept_since)");
        need_comma = true;
    }

    if has_tiers {
        if need_comma {
            sql.push(", ");
        }
        sql.push(
            "tier_rules AS (
               SELECT part, meter_id, group_id, tier_from_text::numeric[] AS tier_from
               FROM unnest(",
        )
        .push_bind(active_tiers.rule_parts)
        .push("::bigint[], ")
        .push_bind(active_tiers.rule_meters)
        .push("::text[], ")
        .push_bind(active_tiers.rule_groups)
        .push("::int4[], ")
        .push_bind(active_tiers.rule_froms)
        .push(
            "::text[]) AS t(part, meter_id, group_id, tier_from_text)
             ),
             tier_group_meters AS (
               SELECT group_id, meter_id
               FROM unnest(",
        )
        .push_bind(active_tiers.group_ids)
        .push("::int4[], ")
        .push_bind(active_tiers.group_meters)
        .push(
            "::text[]) AS gm(group_id, meter_id)
             ),
             matched AS (",
        );
        push_base_scan(
            &mut sql,
            tenant,
            query,
            &starts,
            &part_nums,
            from,
            to,
            guard.is_some(),
            by_vendor,
            true,
        );
        sql.push("), ");
        if has_line_filter {
            // When line filters narrow `matched`, tier measures must still sum all `over` meters
            // on each reservation that matched a tiered rule.
            sql.push(
                "tier_needed AS (
                   SELECT DISTINCT b.reservation_id, tr.group_id
                   FROM matched b
                   JOIN tier_rules tr ON tr.part = b.part AND tr.meter_id = b.meter_id
                 ),
                 tier_measures AS (
                   SELECT tn.reservation_id, tn.group_id,
                          coalesce(sum(coalesce(ol.actual, ol.estimate)), 0) AS measure
                   FROM tier_needed tn
                   JOIN tier_group_meters gm ON gm.group_id = tn.group_id
                   LEFT JOIN reservation_lines ol
                     ON ol.tenant_id = ",
            )
            .push_bind(tenant)
            .push(
                " AND ol.reservation_id = tn.reservation_id
                  AND ol.meter_id = gm.meter_id
                   GROUP BY tn.reservation_id, tn.group_id
                 )",
            );
        } else {
            // Without line filters, `matched` already contains every line of every matched
            // reservation, so tier measures are computed without scanning `reservation_lines`
            // again.
            sql.push(
                "tier_measures AS (
                   SELECT b.reservation_id, gm.group_id, sum(b.qty) AS measure
                   FROM matched b
                   JOIN tier_group_meters gm ON gm.meter_id = b.meter_id
                   GROUP BY b.reservation_id, gm.group_id
                 )",
            );
        }
    }

    if guard.is_some() {
        sql.push(
            " SELECT 0::int2 AS kind,
                     g.key_ok, g.tenant_ok, g.kept_since,
                     NULL::bigint AS part, NULL::jsonb AS grp, NULL::text AS meter_id,
                     NULL::int4 AS step, NULL::text AS quantity, NULL::text[] AS keys
              FROM guard g
              UNION ALL ",
        );
    }

    sql.push("SELECT CASE WHEN GROUPING(s.meter_id) = 0 THEN 1::int2 ELSE 2::int2 END AS kind");
    if guard.is_some() {
        sql.push(", NULL::bool AS key_ok, NULL::bool AS tenant_ok, NULL::bigint AS kept_since");
    }
    sql.push(", s.part, CASE WHEN GROUPING(s.meter_id) = 0 THEN jsonb_build_array(");
    let mut grp_args = sql.separated(", ");
    for (i, facet) in query.group_by.as_slice().iter().enumerate() {
        if matches!(facet, SpendGroupBy::Meter {}) {
            grp_args.push("s.meter_id");
        } else {
            grp_args.push(format!("s.g{i}"));
        }
    }
    sql.push(") END AS grp, s.meter_id, ");
    if has_tiers {
        sql.push("CASE WHEN GROUPING(s.meter_id) = 0 THEN s.step END AS step");
    } else {
        sql.push("CASE WHEN GROUPING(s.meter_id) = 0 THEN 0::int4 END AS step");
    }
    sql.push(
        ", CASE WHEN GROUPING(s.meter_id) = 0 THEN sum(s.qty)::text END AS quantity,
           CASE WHEN GROUPING(s.meter_id) = 1 AND s.labels <> '{}'::jsonb
                THEN ARRAY(SELECT jsonb_object_keys(s.labels)) END AS keys
         FROM (",
    );

    if has_tiers {
        sql.push("SELECT b.part");
        for (i, facet) in query.group_by.as_slice().iter().enumerate() {
            if !matches!(facet, SpendGroupBy::Meter {}) {
                sql.push(format!(", b.g{i}"));
            }
        }
        sql.push(
            ", b.meter_id, b.qty, b.labels,
               CASE WHEN tr.tier_from IS NULL THEN 0::int4
                    ELSE width_bucket(coalesce(tm.measure, 0), tr.tier_from)
               END AS step
             FROM matched b
             LEFT JOIN tier_rules tr ON tr.part = b.part AND tr.meter_id = b.meter_id
             LEFT JOIN tier_measures tm
               ON tm.reservation_id = b.reservation_id AND tm.group_id = tr.group_id",
        );
    } else {
        push_base_scan(
            &mut sql,
            tenant,
            query,
            &starts,
            &part_nums,
            from,
            to,
            guard.is_some(),
            by_vendor,
            false,
        );
    }

    sql.push(") s GROUP BY GROUPING SETS ((s.part");
    for (i, facet) in query.group_by.as_slice().iter().enumerate() {
        if !matches!(facet, SpendGroupBy::Meter {}) {
            sql.push(format!(", s.g{i}"));
        }
    }
    sql.push(", s.meter_id");
    if has_tiers {
        sql.push(", s.step");
    }
    sql.push("), (s.labels))");

    sql
}

/// Appends the base scan over `reservations r` and `reservation_lines l` (plus `meters m` when
/// vendor is needed), projecting `part`, group-by columns `g0..g{n-1}`, `meter_id`, `qty`, and
/// `labels` (and `reservation_id` when `include_reservation_id` is true).
#[expect(
    clippy::too_many_arguments,
    reason = "each parameter configures one clause of the single-pass base scan"
)]
fn push_base_scan(
    sql: &mut QueryBuilder<Postgres>,
    tenant: &str,
    query: &SpendQuery,
    starts: &[i64],
    part_nums: &[i64],
    from: i64,
    to: i64,
    with_guard: bool,
    by_vendor: bool,
    include_reservation_id: bool,
) {
    sql.push("SELECT ");
    if include_reservation_id {
        sql.push("r.id AS reservation_id, ");
    }
    sql.push("p.part");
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
    sql.push(", l.meter_id, coalesce(l.actual, l.estimate) AS qty, r.labels FROM ");
    if with_guard {
        sql.push(
            "guard g
             JOIN reservations r
               ON g.key_ok
              AND g.tenant_ok
              AND r.tenant_id = ",
        )
        .push_bind(tenant)
        .push(" AND r.reserved_at >= ")
        .push_bind(from)
        .push(" AND r.reserved_at >= coalesce(g.kept_since, 0) AND r.reserved_at < ")
        .push_bind(to);
    } else {
        sql.push("reservations r");
    }
    sql.push(" LEFT JOIN unnest(")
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
    if with_guard {
        sql.push(" WHERE true");
    } else {
        push_range(sql, tenant, from, to);
    }
    push_reservation_filter(sql, &query.filter);
    push_line_filter(sql, &query.filter);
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
