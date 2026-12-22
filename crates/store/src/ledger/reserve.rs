//! Reserving the cost of a call against every budget that counts it, and settling it at the
//! actual quantities.
//!
//! A reservation reads what it needs in one statement, decides in Rust, and writes in one
//! statement: the write re-finds the key, checks the organization has made no change since the
//! read, takes the reservation's id, adds each budget's charge to its spend only where that stays
//! within the limit, and writes the lines and charges only if every budget took its charge. Its
//! row locks are a key-share lock on its tenant's row (which its foreign key takes anyway, and
//! which only defining a budget waits on), the spend rows it adds to, and, while a budget has
//! never been charged, that budget's row.
//!
//! When every budget it charges is anchored, the write runs alone, with no transaction around
//! it, and fails itself unless it grants the reservation whole (`abort_unless`, schema 12), so it
//! commits a whole grant or nothing, and holds its spend rows only while it runs and commits.
//! That is nearly every reservation, and it is what caps one busy organization, whose
//! reservations all queue on its organization-wide budgets' spend rows. Anything else, a write
//! that failed itself or one that may anchor a budget, runs in `BEGIN` · write · `COMMIT`,
//! holding its rows until the commit, so Rust can read what it found and roll it back: a refusal,
//! a plan made before a change, an id another call took, or a first charge placed in a window
//! already over. A settlement is one statement, with no transaction of its own.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::Deserialize;
use snafu::ResultExt;
use sqlx::{Connection, PgConnection, types::Json};
use tidegate_domain::access::{Grant, Refused, Spend, UsedKey};
use tidegate_domain::errors::{
    AlreadySettled, Denied, MetersMismatch, ReservationConflict, ReservationNotFound, ReserveError,
    SettleError, UnknownMeter, UnpricedMeter,
};
use tidegate_domain::ids::{
    AppId, EnvironmentId, KeyHash, KeyId, MeterId, ReservationId, TenantId,
};
use tidegate_domain::maps::{Labels, Split};
use tidegate_domain::model::{
    BudgetMeters, BudgetStatus, Reservation, ReserveRequest, SettleRequest, Settlement, StoredLine,
    StoredReservation, Window,
};
use tidegate_domain::num::{Quantity, Timestamp};
use tidegate_domain::rules::prices::charged;
use tidegate_domain::rules::splits::split_of;
use tidegate_domain::rules::totals::Total;
use tidegate_domain::rules::windows::window_at;

use super::budgets::{Schedules, schedules_of};
use super::rows::{Budget, BudgetRow, PriceRow, StateRow, invalid, json, key_role, total};
use super::{
    KEY_USE_EVERY, Ledger, LedgerError, MissingRowSnafu, QuerySnafu, UnpricedChargeSnafu, app_of,
};
use crate::cache::{CachedBudget, CachedTenant};
use crate::defaults::defaults_generation;

/// What a reservation reads before it decides, in one statement.
#[derive(Deserialize)]
struct Facts {
    /// The reservation with the request's id, if one was made.
    reservation: Option<StoredRow>,
    /// Which of the request's meters the tenant has.
    known: Vec<String>,
    /// The prices of the request's meters.
    prices: Vec<PriceRow>,
    /// Every budget, not archived, that counts one of the request's meters, by id (bytewise).
    budgets: Vec<BudgetRow>,
    /// The tenant's last change as the read saw it: the write goes ahead only if it is still
    /// the last.
    last_change: i64,
}

/// A reservation as stored, with its lines, as read from JSON.
#[derive(Deserialize)]
struct StoredRow {
    app_id: Option<String>,
    environment: String,
    labels: serde_json::Value,
    reserved_at: i64,
    settled_at: Option<i64>,
    lines: Vec<LineRow>,
}

/// One line of a stored reservation, as read from JSON.
#[derive(Deserialize)]
struct LineRow {
    meter_id: String,
    estimate: i64,
    actual: Option<i64>,
}

/// Outcome of a cached fast-path reservation attempt.
pub(crate) enum FastReserve {
    /// Granted and committed in one statement.
    Granted(Reservation),
    /// Could not complete via the fast path (stale snapshot, revoked key, duplicate id, denied,
    /// unanchored, unpriced, or unknown meter); caller should run the full diagnostic path.
    Fallback,
}

/// Result of a cold-cache single-statement load of API key, optional existing reservation, and
/// tenant configuration snapshot.
pub(crate) struct ColdReserve {
    /// The caller's key and its `last_used_at` timestamp, or `None` if unknown/revoked.
    pub(crate) key: Option<(UsedKey, Option<i64>)>,
    /// Existing reservation for the request's id, if one already exists.
    pub(crate) reservation: Option<StoredReservation>,
    /// Decoded tenant configuration snapshot (`None` if the key wasn't found or any unrelated row
    /// failed value validation, in which case callers fall back to meter-scoped reads).
    pub(crate) snapshot: Option<Arc<CachedTenant>>,
}

/// One API key row as read from JSON inside [`ColdReserveRow`].
#[derive(Deserialize)]
struct KeyRow {
    id: String,
    role: String,
    app_id: Option<String>,
    environment: String,
    last_used_at: Option<i64>,
}

/// One budget row with alerts and `due_marks`, as read from JSON for [`CachedTenant`].
#[derive(Deserialize)]
struct SnapshotBudgetRow {
    #[serde(flatten)]
    state: StateRow,
    due_marks: i64,
}

/// A tenant's full configuration snapshot, as read from JSON.
#[derive(Deserialize)]
struct SnapshotRow {
    last_change: Option<i64>,
    meters: Vec<String>,
    prices: Vec<PriceRow>,
    budgets: Vec<SnapshotBudgetRow>,
}

impl SnapshotRow {
    /// Decodes into a [`CachedTenant`], returning `None` if the tenant doesn't exist or any row
    /// breaks a value rule (preserving per-meter error isolation on corrupt unrelated rows).
    fn decode_cached(self, defaults_gen: u64) -> Option<Arc<CachedTenant>> {
        let last_change = self.last_change?;
        let meters = self
            .meters
            .iter()
            .map(|id| MeterId::parse(id))
            .collect::<Result<BTreeSet<_>, _>>()
            .ok()?;
        let schedules = schedules_of(self.prices).ok()?;
        let budgets = self
            .budgets
            .into_iter()
            .map(|row| {
                Ok::<_, LedgerError>(CachedBudget {
                    stated: row.state.decode()?,
                    due_marks: row.due_marks,
                })
            })
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        Some(Arc::new(CachedTenant::new(
            last_change,
            defaults_gen,
            meters,
            schedules,
            budgets,
        )))
    }
}

/// Combined JSON payload returned by [`Ledger::cold_reserve_load`].
#[derive(Deserialize)]
struct ColdReserveRow {
    key: Option<KeyRow>,
    reservation: Option<StoredRow>,
    snapshot: Option<SnapshotRow>,
}

impl StoredRow {
    /// The reservation the row holds.
    fn decode(self) -> Result<StoredReservation, LedgerError> {
        Ok(StoredReservation {
            app: self
                .app_id
                .as_deref()
                .map(AppId::parse)
                .transpose()
                .map_err(invalid("a reservation's app"))?,
            environment: EnvironmentId::parse(&self.environment)
                .map_err(invalid("a reservation's environment"))?,
            labels: json::<Labels>("a reservation's labels", self.labels)?,
            reserved_at: Timestamp::try_from(self.reserved_at)
                .map_err(invalid("a reservation's time"))?,
            settled_at: self
                .settled_at
                .map(Timestamp::try_from)
                .transpose()
                .map_err(invalid("a reservation's settlement"))?,
            lines: self
                .lines
                .into_iter()
                .map(|line| {
                    Ok(StoredLine {
                        meter: MeterId::parse(&line.meter_id)
                            .map_err(invalid("a reservation line's meter"))?,
                        estimate: Quantity::try_from(line.estimate)
                            .map_err(invalid("a reservation line's estimate"))?,
                        actual: line
                            .actual
                            .map(Quantity::try_from)
                            .transpose()
                            .map_err(invalid("a reservation line's actual quantity"))?,
                    })
                })
                .collect::<Result<_, LedgerError>>()?,
        })
    }
}

/// One budget's charge for a reservation, planned: where it counts, and what each of the
/// reservation's lines on the budget's meters adds, in the budget's unit.
struct Planned {
    budget: Budget,
    window: Window,
    /// Whether `window` is the budget's own, rather than the one its first charge would start.
    anchored: bool,
    split: Split,
    lines: Vec<(MeterId, Total)>,
}

impl Planned {
    /// What the reservation adds to the budget.
    fn amount(&self) -> Total {
        self.lines
            .iter()
            .fold(Total::ZERO, |sum, (_, amount)| sum + *amount)
    }

    /// The denial this budget gives at `status`, `limit`, and `spent`, if it refuses: frozen, or
    /// full.
    /// `scheduled` says whether `window` is the budget's own (`Denied::scheduled`).
    fn refusal(
        &self,
        window: Window,
        scheduled: bool,
        status: &str,
        limit: i64,
        spent: Total,
    ) -> Option<Denied> {
        let amount = self.amount();
        // Only a frozen budget refuses whatever its spend. An archived one counts nothing; the
        // one place this sees one is a budget archived after it refused, which it did for want
        // of room.
        let frozen = status == "frozen";
        let limit = u64::try_from(limit).unwrap_or(0);
        if !frozen && spent + amount <= Total::from(limit) {
            return None;
        }
        Some(Denied {
            budget: self.budget.definition.id.clone(),
            budget_name: self.budget.definition.name.clone(),
            split: self.split.clone(),
            window,
            unit: self.budget.definition.meters.unit(),
            limit,
            spent: spent.report(),
            requested: amount.report(),
            frozen,
            meter: self.budget.definition.meters.unit_meter().cloned(),
            scheduled,
        })
    }
}

/// Where the walk over a reservation's budgets ended.
enum Walk {
    /// Every budget that counts it, planned.
    Planned(Vec<Planned>),
    /// At a budget it can't plan: one that can't price the request, or a row that breaks a value
    /// rule. A budget before it may still refuse first.
    Stopped { planned: Vec<Planned>, stop: Stop },
}

/// Why the walk stopped at a budget.
enum Stop {
    /// A budget in micro-dollars whose meter has no price now.
    Unpriced(UnpricedMeter),
    /// A budget's row breaks a value rule.
    Fault(LedgerError),
}

/// Whether a write, which placed the charges of `budgets` in `windows`, placed one in a window that
/// ended before the call's time. That happens
/// when a budget the try planned as never charged was anchored meanwhile by a call that read the
/// time more than a window earlier and stalled before writing: the write puts a charge it finds
/// anchored in the first window. Another try, which finds the budget anchored as it plans, puts
/// the charge in the window that holds its time.
fn placed_in_a_window_over(
    now: Timestamp,
    planned: &[Planned],
    budgets: &[String],
    windows: &[i64],
) -> Result<bool, LedgerError> {
    for charge in planned
        .iter()
        .filter(|charge| charge.budget.anchor.is_none())
    {
        let id = charge.budget.definition.id.as_str();
        let Some(index) = budgets.iter().position(|budget| budget == id) else {
            continue;
        };
        let Some(&start) = windows.get(index) else {
            continue;
        };
        if start == charge.window.start {
            continue;
        }
        let anchor = Timestamp::try_from(start).map_err(invalid("a budget's anchor"))?;
        let holds = window_at(
            charge.budget.definition.window.length,
            anchor,
            now.max(anchor),
        );
        if holds.start != start {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A reservation's answer: granted or refused, or the caller refused.
type Answer = Result<Result<Reservation, ReserveError>, Refused>;

/// Why spend couldn't be recorded ([`Ledger::record_spent`]). Nothing was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordError {
    /// The id is a reservation's already: one of another request, or not settled.
    ReservationConflict(ReservationConflict),
    /// The tenant has no such meter.
    UnknownMeter(UnknownMeter),
    /// A budget in micro-dollars counts a meter that has no price now.
    UnpricedMeter(UnpricedMeter),
}

/// The one row [`record_statement`] returns.
struct Recorded {
    callers: i64,
    /// None if the tenant has changed since the plan's read, the key is gone, or the id is taken.
    made: i64,
    budgets: Vec<String>,
    windows: Vec<i64>,
}

/// The one row the reservation's write returns.
struct Written {
    /// Whether the tenant's last change was still the one the plan read, so the write went ahead.
    current: bool,
    callers: i64,
    existed: bool,
    room: bool,
    made: i64,
    posted: Vec<String>,
    budgets: Vec<String>,
    windows: Vec<i64>,
    statuses: Vec<String>,
    limits: Vec<i64>,
    spent: Vec<i64>,
}

impl Ledger<'_> {
    /// Loads the tenant's full configuration snapshot in one statement, for warming
    /// [`CachedTenant`].
    pub(crate) async fn load_tenant_snapshot(
        &mut self,
    ) -> Result<Option<Arc<CachedTenant>>, LedgerError> {
        let generation = defaults_generation();
        let row = sqlx::query_scalar!(
            r#"SELECT json_build_object(
                 'last_change', (SELECT last_change FROM tenants WHERE id = $1),
                 'meters', ARRAY(SELECT id FROM meters WHERE tenant_id = $1 ORDER BY id),
                 'prices', (
                   SELECT coalesce(json_agg(json_build_object(
                            'meter_id', meter_id, 'starts_at', starts_at,
                            'microdollars', microdollars, 'units', units,
                            'tier_meters', tier_meters, 'tier_from', tier_from,
                            'tier_microdollars', tier_microdollars, 'tier_units', tier_units
                          ) ORDER BY meter_id, starts_at), '[]')
                   FROM tenant_prices WHERE tenant_id = $1
                 ),
                 'budgets', (
                   SELECT coalesce(json_agg(json_build_object(
                            'id', b.id, 'name', b.name, 'meter_id', b.meter_id,
                            'meters', CASE WHEN b.meter_id IS NULL
                              THEN ARRAY(SELECT bm.meter_id FROM budget_meters bm
                                         WHERE bm.tenant_id = b.tenant_id AND bm.budget_id = b.id
                                         ORDER BY bm.meter_id)
                              ELSE ARRAY[b.meter_id] END,
                            'limit_quantity', b.limit_quantity, 'app_id', b.app_id,
                            'environment', b.environment, 'labels', b.labels,
                            'split_by', b.split_by, 'window_length', b.window_length,
                            'anchor', b.anchor, 'first_charged_at', b.first_charged_at,
                            'status', b.status, 'due_marks', b.due_marks,
                            'alerts', coalesce((SELECT json_agg(json_build_object(
                                                  'kind', a.kind, 'percent', a.percent))
                                                FROM budget_alerts a
                                                WHERE a.tenant_id = b.tenant_id
                                                  AND a.budget_id = b.id), '[]')
                          ) ORDER BY b.id), '[]')
                   FROM budgets b WHERE b.tenant_id = $1
                 )
               ) AS "snapshot!: Json<SnapshotRow>""#,
            self.tenant.as_str(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading a tenant's configuration snapshot",
        })?;
        Ok(row.0.decode_cached(generation))
    }

    /// Cold-cache load for a key-authenticated reservation: authenticates and touches the key,
    /// checks for an existing reservation with `id`, and loads the tenant configuration snapshot
    /// in one statement.
    pub(crate) async fn cold_reserve_load(
        &mut self,
        key: &KeyHash,
        id: &ReservationId,
    ) -> Result<ColdReserve, LedgerError> {
        let generation = defaults_generation();
        let row = sqlx::query_scalar!(
            r#"WITH touched AS (
                 UPDATE api_keys SET last_used_at = $4
                 WHERE tenant_id = $1 AND hash = $2
                   AND (last_used_at IS NULL OR last_used_at < $4 - $5::bigint)
                 RETURNING last_used_at
               ), caller AS (
                 SELECT id, role, app_id, environment,
                        coalesce((SELECT last_used_at FROM touched), last_used_at) AS last_used_at
                 FROM api_keys
                 WHERE tenant_id = $1 AND hash = $2
               )
               SELECT json_build_object(
                 'key', (SELECT json_build_object(
                   'id', id, 'role', role, 'app_id', app_id, 'environment', environment,
                   'last_used_at', last_used_at
                 ) FROM caller),
                 'reservation', CASE WHEN EXISTS (SELECT 1 FROM caller) THEN (
                   SELECT json_build_object(
                     'app_id', r.app_id, 'environment', r.environment, 'labels', r.labels,
                     'reserved_at', r.reserved_at, 'settled_at', r.settled_at,
                     'lines', (
                       SELECT coalesce(json_agg(json_build_object(
                                'meter_id', l.meter_id, 'estimate', l.estimate, 'actual', l.actual
                              ) ORDER BY l.meter_id), '[]')
                       FROM reservation_lines l
                       WHERE l.tenant_id = r.tenant_id AND l.reservation_id = r.id
                     )
                   )
                   FROM reservations r WHERE r.tenant_id = $1 AND r.id = $3
                 ) END,
                 'snapshot', CASE WHEN EXISTS (SELECT 1 FROM caller) THEN json_build_object(
                   'last_change', (SELECT last_change FROM tenants WHERE id = $1),
                   'meters', ARRAY(SELECT id FROM meters WHERE tenant_id = $1 ORDER BY id),
                   'prices', (
                     SELECT coalesce(json_agg(json_build_object(
                              'meter_id', meter_id, 'starts_at', starts_at,
                              'microdollars', microdollars, 'units', units,
                              'tier_meters', tier_meters, 'tier_from', tier_from,
                              'tier_microdollars', tier_microdollars, 'tier_units', tier_units
                            ) ORDER BY meter_id, starts_at), '[]')
                     FROM tenant_prices WHERE tenant_id = $1
                   ),
                   'budgets', (
                     SELECT coalesce(json_agg(json_build_object(
                              'id', b.id, 'name', b.name, 'meter_id', b.meter_id,
                              'meters', CASE WHEN b.meter_id IS NULL
                                THEN ARRAY(SELECT bm.meter_id FROM budget_meters bm
                                           WHERE bm.tenant_id = b.tenant_id AND bm.budget_id = b.id
                                           ORDER BY bm.meter_id)
                                ELSE ARRAY[b.meter_id] END,
                              'limit_quantity', b.limit_quantity, 'app_id', b.app_id,
                              'environment', b.environment, 'labels', b.labels,
                              'split_by', b.split_by, 'window_length', b.window_length,
                              'anchor', b.anchor, 'first_charged_at', b.first_charged_at,
                              'status', b.status, 'due_marks', b.due_marks,
                              'alerts', coalesce((SELECT json_agg(json_build_object(
                                                    'kind', a.kind, 'percent', a.percent))
                                                  FROM budget_alerts a
                                                  WHERE a.tenant_id = b.tenant_id
                                                    AND a.budget_id = b.id), '[]')
                            ) ORDER BY b.id), '[]')
                     FROM budgets b WHERE b.tenant_id = $1
                   )
                 ) END
               ) AS "cold!: Json<ColdReserveRow>""#,
            self.tenant.as_str(),
            key.as_str(),
            id.as_str(),
            self.now.get(),
            KEY_USE_EVERY,
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "loading reservation state",
        })?;
        let cold = row.0;
        let key = cold
            .key
            .map(|row| {
                Ok::<_, LedgerError>((
                    UsedKey {
                        id: KeyId::parse(&row.id).map_err(invalid("a key's id"))?,
                        role: key_role(&row.role)?,
                        app: app_of(row.app_id.as_deref(), "a key's app")?,
                        environment: EnvironmentId::parse(&row.environment)
                            .map_err(invalid("a key's environment"))?,
                    },
                    row.last_used_at,
                ))
            })
            .transpose()?;
        let reservation = cold.reservation.map(StoredRow::decode).transpose()?;
        let snapshot = cold
            .snapshot
            .and_then(|snap| snap.decode_cached(generation));
        Ok(ColdReserve {
            key,
            reservation,
            snapshot,
        })
    }

    /// Replays a reservation already read from storage against `grant` and `request`.
    pub(crate) fn replay_stored(
        existing: &StoredReservation,
        grant: &Grant<Spend>,
        request: &ReserveRequest,
    ) -> Result<Reservation, ReserveError> {
        replay(existing, grant, request)
    }

    /// Attempts to grant `request` in one auto-committed SQL statement planned from `snapshot`,
    /// re-verifying `tenants.last_change`, `api_keys`, `budgets.status`, `budgets.limit_quantity`,
    /// `budgets.due_marks`, reservation id uniqueness, and guarded `spend` updates atomically in
    /// Postgres.
    pub(crate) async fn reserve_cached(
        &mut self,
        grant: &Grant<Spend>,
        key: &KeyHash,
        request: &ReserveRequest,
        snapshot: &CachedTenant,
    ) -> Result<FastReserve, LedgerError> {
        // Every requested meter must exist in the snapshot; otherwise fall back so Postgres
        // confirms `UnknownMeter` rather than trusting a potentially stale cache.
        if !request
            .quantities
            .iter()
            .all(|(meter, _)| snapshot.meters.contains(meter))
        {
            return Ok(FastReserve::Fallback);
        }

        // Collect candidate active budgets in `budget.id` bytewise order (indices into
        // `snapshot.budgets`, which is already sorted bytewise).
        let single_slice: &[usize];
        let mut multi_indices: Vec<usize> = Vec::new();
        let candidates: &[usize] = if request.quantities.len() == 1 {
            if let Some((meter, _)) = request.quantities.iter().next() {
                single_slice = snapshot
                    .active_by_meter
                    .get(meter)
                    .map_or(&[], Vec::as_slice);
                single_slice
            } else {
                &[]
            }
        } else {
            for (meter, _) in request.quantities.iter() {
                if let Some(list) = snapshot.active_by_meter.get(meter) {
                    multi_indices.extend_from_slice(list);
                }
            }
            multi_indices.sort_unstable();
            multi_indices.dedup();
            &multi_indices
        };

        let mut budgets: Vec<&str> = Vec::with_capacity(candidates.len());
        let mut windows: Vec<i64> = Vec::with_capacity(candidates.len());
        let mut splits: Vec<String> = Vec::with_capacity(candidates.len());
        let mut amounts: Vec<i64> = Vec::with_capacity(candidates.len());
        let mut due_marks: Vec<i64> = Vec::with_capacity(candidates.len());
        let mut charge_budgets: Vec<&str> = Vec::with_capacity(candidates.len());
        let mut charge_meters: Vec<&str> = Vec::with_capacity(candidates.len());
        let mut charge_amounts: Vec<i64> = Vec::with_capacity(candidates.len());

        for &index in candidates {
            let cached = &snapshot.budgets[index];
            let budget = &cached.stated.budget;
            let definition = &budget.definition;
            let Some(split) = split_of(
                definition,
                grant.app(),
                grant.environment(),
                &request.labels,
            ) else {
                continue;
            };
            // Frozen or unanchored budgets go through the diagnostic/transactional path.
            if budget.status != BudgetStatus::Active {
                return Ok(FastReserve::Fallback);
            }
            let Some(window) = budget.window_at(self.now) else {
                return Ok(FastReserve::Fallback);
            };
            let mut total_amount = Total::ZERO;
            for meter in definition.meters.ids() {
                let Some(quantity) = request.quantities.get(meter.as_str()) else {
                    continue;
                };
                let amount = match &definition.meters {
                    BudgetMeters::Units(_) => Total::from(quantity),
                    BudgetMeters::Microdollars(_) => {
                        let Some(price) = snapshot
                            .schedules
                            .get(meter)
                            .and_then(|schedule| schedule.price_at(self.now.get()))
                        else {
                            return Ok(FastReserve::Fallback);
                        };
                        charged(
                            quantity,
                            price.rate_for(|m| request.quantities.get(m.as_str())),
                        )
                    }
                };
                let Ok(line_i64) = i64::try_from(amount.signed()) else {
                    return Ok(FastReserve::Fallback);
                };
                total_amount += amount;
                charge_budgets.push(definition.id.as_str());
                charge_meters.push(meter.as_str());
                charge_amounts.push(line_i64);
            }
            if total_amount > Total::from(definition.limit) {
                return Ok(FastReserve::Fallback);
            }
            let Ok(total_i64) = i64::try_from(total_amount.signed()) else {
                return Ok(FastReserve::Fallback);
            };
            budgets.push(definition.id.as_str());
            windows.push(window.start);
            splits.push(split_json(&split)?);
            amounts.push(total_i64);
            due_marks.push(cached.due_marks);
        }

        let line_meters: Vec<&str> = request
            .quantities
            .iter()
            .map(|(meter, _)| meter.as_str())
            .collect();
        let estimates: Vec<i64> = request
            .quantities
            .iter()
            .map(|(_, quantity)| quantity.as_i64())
            .collect();

        let result = sqlx::query_scalar!(
            r#"WITH current AS (
                 SELECT 1 FROM tenants WHERE id = $1 AND last_change = $15 FOR KEY SHARE
               ), caller AS (
                 SELECT 1 FROM api_keys WHERE tenant_id = $1 AND hash = $2 FOR KEY SHARE
               ), plan AS (
                 SELECT p.budget_id, p.window_start, p.split::jsonb AS split, p.amount,
                        b.limit_quantity AS lim
                 FROM unnest($8::text[], $9::bigint[], $10::text[], $11::bigint[], $12::bigint[])
                      AS p (budget_id, window_start, split, amount, due_marks)
                 JOIN budgets b
                   ON b.tenant_id = $1 AND b.id = p.budget_id
                  AND b.status = 'active'
                  AND p.amount <= b.limit_quantity
                  AND (b.meter_id IS NOT NULL OR b.due_marks = p.due_marks)
               ), made AS (
                 INSERT INTO reservations
                   (tenant_id, id, app_id, environment, labels, reserved_at)
                 SELECT $1, $3, $4, $5, $6, $7 FROM current, caller
                 WHERE (SELECT count(*) FROM plan) = cardinality($8::text[])
                 ON CONFLICT (tenant_id, id) DO NOTHING
                 RETURNING id
               ), posted AS (
                 INSERT INTO spend AS s (tenant_id, budget_id, window_start, split, quantity)
                 SELECT $1, p.budget_id, p.window_start, p.split, p.amount
                 FROM plan p, made
                 ORDER BY p.budget_id COLLATE "C", p.window_start, p.split
                 ON CONFLICT (tenant_id, budget_id, window_start, split) DO UPDATE
                   SET quantity = s.quantity + excluded.quantity
                   WHERE s.quantity::numeric + excluded.quantity
                     <= (SELECT q.lim FROM plan q WHERE q.budget_id = s.budget_id)
                 RETURNING 1
               ), granted AS (
                 SELECT count(*) = cardinality($8::text[]) AS ok FROM posted
               ), lines AS (
                 INSERT INTO reservation_lines (tenant_id, reservation_id, meter_id, estimate)
                 SELECT $1, made.id, l.meter_id, l.estimate
                 FROM made, granted, unnest($13::text[], $14::bigint[]) AS l (meter_id, estimate)
                 WHERE granted.ok
               ), charged AS (
                 INSERT INTO charges
                   (tenant_id, reservation_id, meter_id, budget_id, window_start, split, amount)
                 SELECT $1, made.id, c.meter_id, c.budget_id, p.window_start, p.split, c.amount
                 FROM made, granted,
                      unnest($16::text[], $17::text[], $18::bigint[])
                        AS c (budget_id, meter_id, amount)
                      JOIN plan p USING (budget_id)
                 WHERE granted.ok
               )
               SELECT abort_unless(
                 EXISTS (SELECT 1 FROM made) AND (SELECT ok FROM granted),
                 'the reservation was not granted whole'
               ) AS "whole!""#,
            self.tenant.as_str(),
            key.as_str(),
            request.id.as_str(),
            grant.app().map(AppId::as_str),
            grant.environment().as_str(),
            Json(&request.labels) as _,
            self.now.get(),
            &budgets as &[&str],
            &windows,
            &splits as &[String],
            &amounts,
            &due_marks,
            &line_meters as &[&str],
            &estimates,
            snapshot.last_change,
            &charge_budgets as &[&str],
            &charge_meters as &[&str],
            &charge_amounts,
        )
        .fetch_one(&mut *self.conn)
        .await;

        match result {
            Ok(_) => Ok(FastReserve::Granted(Reservation {
                id: request.id.clone(),
                reserved_at: self.now,
            })),
            Err(error) if is_not_whole(&error) => Ok(FastReserve::Fallback),
            Err(error) => Err(error).context(QuerySnafu {
                doing: "writing a reservation",
            }),
        }
    }

    /// Reserves the request's quantities against every budget that counts them, in the grant's
    /// app and environment, or finds the reservation already made (§5.16), as the key `key`,
    /// which the write finds again: a key revoked since the call found it is unauthenticated.
    ///
    /// The reservation is the app's that the grant's key belongs to, in the key's environment,
    /// never ones the request names. It is granted only if every budget it touches has room, and
    /// then charged to all of them; otherwise nothing is written but the denial's row in
    /// `denials`, which counts it as a request, so a retry is checked afresh, and counted again.
    /// The same id, request, app, and environment again returns the first grant, and records
    /// nothing.
    pub async fn reserve(
        &mut self,
        grant: &Grant<Spend>,
        key: &KeyHash,
        request: &ReserveRequest,
    ) -> Result<Answer, LedgerError> {
        self.reserve_with_change(grant, key, request)
            .await
            .map(|(answer, _)| answer)
    }

    /// [`Self::reserve`], also answering `tenants.last_change` as seen by the final try so the
    /// tenant cache knows whether another replica changed configuration.
    pub(crate) async fn reserve_with_change(
        &mut self,
        grant: &Grant<Spend>,
        key: &KeyHash,
        request: &ReserveRequest,
    ) -> Result<(Answer, i64), LedgerError> {
        // A try plans again if, as it writes, the tenant has changed since it read (a budget
        // defined meanwhile may count it), or if it finds a budget it planned as never charged
        // anchored, by a call whose first window ended before this call's time. Both are rare:
        // the first needs a change to commit within the moment between the try's read and its
        // write, and the second happens at most once for each budget, which is never unanchored
        // again.
        loop {
            if let Some((answer, last_change)) = self.try_reserve(grant, key, request).await? {
                if let Ok(Err(ReserveError::Denied(_))) = answer {
                    self.record_denial().await?;
                }
                return Ok((answer, last_change));
            }
        }
    }

    /// Records that a budget denied a reservation now, in a statement of its own, after the
    /// reservation's own statements have rolled back or written nothing. A grant is counted by
    /// its row in `reservations`; this is a denial's only record.
    async fn record_denial(&mut self) -> Result<(), LedgerError> {
        sqlx::query!(
            "INSERT INTO denials (tenant_id, denied_at) VALUES ($1, $2)",
            self.tenant.as_str(),
            self.now.get(),
        )
        .execute(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "recording a denied reservation",
        })?;
        Ok(())
    }

    /// One try of `reserve`, or none if it must plan again.
    async fn try_reserve(
        &mut self,
        grant: &Grant<Spend>,
        key: &KeyHash,
        request: &ReserveRequest,
    ) -> Result<Option<(Answer, i64)>, LedgerError> {
        let meters = request
            .quantities
            .iter()
            .map(|(meter, _)| meter.as_str())
            .collect::<Vec<_>>();
        let facts = self.reserve_facts(&request.id, &meters).await?;
        let last_change = facts.last_change;
        if let Some(existing) = facts.reservation {
            return Ok(Some((
                Ok(replay(&existing.decode()?, grant, request)),
                last_change,
            )));
        }
        if let Some(unknown) = first_unknown(request, &facts.known) {
            return Ok(Some((
                Ok(Err(ReserveError::UnknownMeter(unknown))),
                last_change,
            )));
        }
        let schedules = schedules_of(facts.prices)?;
        match self.walk(grant, request, facts.budgets, &schedules) {
            Walk::Planned(planned) => Ok(self
                .write(grant, key, request, last_change, &planned)
                .await?
                .map(|answer| (answer, last_change))),
            Walk::Stopped { planned, stop } => {
                // A budget before the one the walk stopped at, refusing now, refuses first.
                if let Some(denied) = self.first_refusal(&planned).await? {
                    return Ok(Some((Ok(Err(ReserveError::Denied(denied))), last_change)));
                }
                match stop {
                    Stop::Unpriced(unpriced) => Ok(Some((
                        Ok(Err(ReserveError::UnpricedMeter(unpriced))),
                        last_change,
                    ))),
                    Stop::Fault(error) => Err(error),
                }
            }
        }
    }

    /// The reservation with this id and its lines, which of `meters` exist, their prices,
    /// every budget that counts one of them, and the tenant's last change, in one statement.
    async fn reserve_facts(
        &mut self,
        id: &ReservationId,
        meters: &[&str],
    ) -> Result<Facts, LedgerError> {
        let facts = sqlx::query_scalar!(
            r#"SELECT json_build_object(
                 'reservation', (
                   SELECT json_build_object(
                     'app_id', r.app_id, 'environment', r.environment, 'labels', r.labels,
                     'reserved_at', r.reserved_at, 'settled_at', r.settled_at,
                     'lines', (
                       SELECT coalesce(json_agg(json_build_object(
                                'meter_id', l.meter_id, 'estimate', l.estimate, 'actual', l.actual
                              ) ORDER BY l.meter_id), '[]')
                       FROM reservation_lines l
                       WHERE l.tenant_id = r.tenant_id AND l.reservation_id = r.id
                     )
                   )
                   FROM reservations r WHERE r.tenant_id = $1 AND r.id = $2
                 ),
                 'known', ARRAY(SELECT id FROM meters WHERE tenant_id = $1 AND id = ANY($3)),
                 'prices', (
                   SELECT coalesce(json_agg(json_build_object(
                            'meter_id', meter_id, 'starts_at', starts_at,
                            'microdollars', microdollars, 'units', units,
                            'tier_meters', tier_meters, 'tier_from', tier_from,
                            'tier_microdollars', tier_microdollars, 'tier_units', tier_units
                          ) ORDER BY meter_id, starts_at), '[]')
                   FROM tenant_prices WHERE tenant_id = $1 AND meter_id = ANY($3)
                 ),
                 'budgets', (
                   SELECT coalesce(json_agg(json_build_object(
                            'id', b.id, 'name', b.name, 'meter_id', b.meter_id,
                            'meters', CASE WHEN b.meter_id IS NULL
                              THEN ARRAY(SELECT bm.meter_id FROM budget_meters bm
                                         WHERE bm.tenant_id = b.tenant_id AND bm.budget_id = b.id
                                         ORDER BY bm.meter_id)
                              ELSE ARRAY[b.meter_id] END,
                            'limit_quantity', b.limit_quantity, 'app_id', b.app_id,
                            'environment', b.environment, 'labels', b.labels,
                            'split_by', b.split_by, 'window_length', b.window_length,
                            'anchor', b.anchor, 'first_charged_at', b.first_charged_at,
                            'status', b.status
                          ) ORDER BY b.id), '[]')
                   FROM budgets b
                   WHERE b.tenant_id = $1 AND b.status <> 'archived' AND (
                     b.meter_id = ANY($3)
                     OR b.id IN (SELECT budget_id FROM budget_meters
                                 WHERE tenant_id = $1 AND meter_id = ANY($3))
                   )
                 ),
                 'last_change', (SELECT last_change FROM tenants WHERE id = $1)
               ) AS "facts!: Json<Facts>""#,
            self.tenant.as_str(),
            id.as_str(),
            meters as &[&str],
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading what a reservation needs",
        })?;
        Ok(facts.0)
    }

    /// Walks the reservation's budgets in id order, planning each one's charge, until one it
    /// can't plan. Each budget counts the lines on its meters together, so one in micro-dollars
    /// over several meters has room for all of them or refuses.
    fn walk(
        &self,
        grant: &Grant<Spend>,
        request: &ReserveRequest,
        budgets: Vec<BudgetRow>,
        schedules: &Schedules,
    ) -> Walk {
        let mut planned = Vec::new();
        for row in budgets {
            let budget = match row.decode() {
                Ok(budget) => budget,
                Err(error) => {
                    return Walk::Stopped {
                        planned,
                        stop: Stop::Fault(error),
                    };
                }
            };
            let definition = &budget.definition;
            let Some(split) = split_of(
                definition,
                grant.app(),
                grant.environment(),
                &request.labels,
            ) else {
                continue;
            };
            let mut lines = Vec::new();
            for meter in definition.meters.ids() {
                let Some(quantity) = request.quantities.get(meter.as_str()) else {
                    continue;
                };
                let amount = match &definition.meters {
                    BudgetMeters::Units(_) => Some(Total::from(quantity)),
                    // At its price now, at the step the request's own quantities reach on the
                    // price's tiers, which settling works out again from the actual ones.
                    BudgetMeters::Microdollars(_) => schedules
                        .get(meter)
                        .and_then(|schedule| schedule.price_at(self.now.get()))
                        .map(|price| {
                            charged(
                                quantity,
                                price.rate_for(|meter| request.quantities.get(meter.as_str())),
                            )
                        }),
                };
                let Some(amount) = amount else {
                    let unpriced = UnpricedMeter {
                        meter: meter.clone(),
                        budget: definition.id.clone(),
                    };
                    return Walk::Stopped {
                        planned,
                        stop: Stop::Unpriced(unpriced),
                    };
                };
                lines.push((meter.clone(), amount));
            }
            // A budget that has never been charged and has no anchor starts its first window
            // now.
            let own = budget.window_at(self.now);
            let anchored = own.is_some();
            let window =
                own.unwrap_or_else(|| window_at(definition.window.length, self.now, self.now));
            planned.push(Planned {
                budget,
                window,
                anchored,
                split,
                lines,
            });
        }
        Walk::Planned(planned)
    }

    /// The first of `planned`, in id order, that refuses its charge now: frozen, or without room
    /// in its window and split. One statement, for the walk's stops.
    async fn first_refusal(&mut self, planned: &[Planned]) -> Result<Option<Denied>, LedgerError> {
        if planned.is_empty() {
            return Ok(None);
        }
        let ids = planned
            .iter()
            .map(|charge| charge.budget.definition.id.as_str())
            .collect::<Vec<_>>();
        let windows = planned
            .iter()
            .map(|charge| charge.window.start)
            .collect::<Vec<_>>();
        let splits = splits_of(planned)?;
        let rows = sqlx::query!(
            r#"SELECT p.ord AS "ord!", b.status, b.limit_quantity,
                      coalesce(s.quantity, 0)::text AS "spent!"
               FROM unnest($2::text[], $3::bigint[], $4::text[]) WITH ORDINALITY
                    AS p (budget_id, window_start, split, ord)
               JOIN budgets b ON b.tenant_id = $1 AND b.id = p.budget_id
                 AND b.status <> 'archived'
               LEFT JOIN spend s ON s.tenant_id = $1 AND s.budget_id = p.budget_id
                 AND s.window_start = p.window_start AND s.split = p.split::jsonb
               ORDER BY p.ord"#,
            self.tenant.as_str(),
            &ids as &[&str],
            &windows,
            &splits,
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "checking a reservation's budgets",
        })?;
        for row in rows {
            let index = usize::try_from(row.ord - 1).map_err(invalid("a budget's position"))?;
            let Some(charge) = planned.get(index) else {
                continue;
            };
            let spent = total("a budget's spend", &row.spent)?;
            if let Some(denied) = charge.refusal(
                charge.window,
                charge.anchored,
                &row.status,
                row.limit_quantity,
                spent,
            ) {
                return Ok(Some(denied));
            }
        }
        Ok(None)
    }

    /// Writes the reservation and its charges, or answers why not: the key is gone, the id was
    /// taken, or a budget refuses; or none, to plan again, if the tenant has changed since
    /// `last_change`, which the plan was made at.
    ///
    /// A plan whose budgets are all anchored writes first as one statement that commits alone,
    /// holding its spend rows only while it runs and commits: it grants the reservation whole or
    /// fails, writing nothing, and then the write runs again as below. Every other write is
    /// `BEGIN` · write · `COMMIT`, since the first charge of a budget with no anchor may land in a
    /// window already over, which Rust finds between the write and the commit
    /// ([`placed_in_a_window_over`]).
    async fn write(
        &mut self,
        grant: &Grant<Spend>,
        key: &KeyHash,
        request: &ReserveRequest,
        last_change: i64,
        planned: &[Planned],
    ) -> Result<Option<Answer>, LedgerError> {
        let args = WriteArgs::new(
            &self.tenant,
            self.now,
            grant,
            key,
            request,
            last_change,
            planned,
        )?;

        if planned.iter().all(|charge| charge.budget.anchor.is_some()) {
            match write_statement(&mut *self.conn, &args, true).await {
                Ok(_) => {
                    return Ok(Some(Ok(Ok(Reservation {
                        id: request.id.clone(),
                        reserved_at: self.now,
                    }))));
                }
                // Not granted whole, so nothing was written: the write below finds out why, as
                // it would have had it come first, a moment later.
                Err(error) if is_not_whole(&error) => {}
                Err(error) => {
                    return Err(error).context(QuerySnafu {
                        doing: "writing a reservation",
                    });
                }
            }
        }

        let mut transaction = self.conn.begin().await.context(QuerySnafu {
            doing: "beginning a reservation",
        })?;
        let written = write_statement(&mut transaction, &args, false)
            .await
            .context(QuerySnafu {
                doing: "writing a reservation",
            })?;

        if !written.current {
            transaction.rollback().await.context(QuerySnafu {
                doing: "rolling back a reservation planned before a change",
            })?;
            return Ok(None);
        }
        if placed_in_a_window_over(self.now, planned, &written.budgets, &written.windows)? {
            transaction.rollback().await.context(QuerySnafu {
                doing: "rolling back a reservation to plan again",
            })?;
            return Ok(None);
        }
        let granted = written.made > 0 && written.posted.len() == written.budgets.len();
        if granted {
            transaction.commit().await.context(QuerySnafu {
                doing: "committing a reservation",
            })?;
            return Ok(Some(Ok(Ok(Reservation {
                id: request.id.clone(),
                reserved_at: self.now,
            }))));
        }
        transaction.rollback().await.context(QuerySnafu {
            doing: "rolling back a refused reservation",
        })?;
        if written.callers == 0 {
            return Ok(Some(Err(Refused::Unauthenticated)));
        }
        if written.existed || written.made == 0 {
            // Made before this write, or by another try of it that took the id while it ran,
            // which comes first, as it did before the refusal.
            return self
                .replay_winner(grant, request)
                .await
                .map(|answer| Some(Ok(answer)));
        }
        let live = planned
            .iter()
            .filter(|charge| {
                written
                    .budgets
                    .iter()
                    .any(|id| id == charge.budget.definition.id.as_str())
            })
            .collect::<Vec<_>>();
        if !written.room {
            // Nothing was written: the first budget, in id order, that is frozen or full.
            for (index, charge) in live.iter().enumerate() {
                let (Some(status), Some(&limit), Some(&spent)) = (
                    written.statuses.get(index),
                    written.limits.get(index),
                    written.spent.get(index),
                ) else {
                    continue;
                };
                let spent = Total::from(u64::try_from(spent).unwrap_or(0));
                if let Some(denied) =
                    charge.refusal(charge.window, charge.anchored, status, limit, spent)
                {
                    return Ok(Some(Ok(Err(ReserveError::Denied(denied)))));
                }
            }
        }
        // A budget filled while this write ran: the first, in id order, that took no charge, at
        // the window its charge was placed in.
        for (index, charge) in live.iter().enumerate() {
            let id = charge.budget.definition.id.as_str();
            if written.posted.iter().any(|posted| posted == id) {
                continue;
            }
            let start = written
                .windows
                .get(index)
                .copied()
                .unwrap_or(charge.window.start);
            // Another call anchored the budget meanwhile, at `start`: its first window.
            let window = if start == charge.window.start {
                charge.window
            } else {
                let start = Timestamp::try_from(start).map_err(invalid("a budget's anchor"))?;
                window_at(
                    charge.budget.definition.window.length,
                    start,
                    self.now.max(start),
                )
            };
            let (status, limit, spent) = self.spend_at(charge, window.start).await?;
            let denied = charge
                // Its charge was placed, so the window is its own by now.
                .refusal(window, true, &status, limit, spent)
                // It took no charge, so it refused, even if it has room again by now.
                .unwrap_or_else(|| Denied {
                    budget: charge.budget.definition.id.clone(),
                    budget_name: charge.budget.definition.name.clone(),
                    split: charge.split.clone(),
                    window,
                    unit: charge.budget.definition.meters.unit(),
                    limit: u64::try_from(limit).unwrap_or(0),
                    spent: spent.report(),
                    requested: charge.amount().report(),
                    frozen: false,
                    meter: charge.budget.definition.meters.unit_meter().cloned(),
                    scheduled: true,
                });
            return Ok(Some(Ok(Err(ReserveError::Denied(denied)))));
        }
        // The write found room and made the reservation, yet granted nothing and missed no
        // budget: its own rows disagree.
        MissingRowSnafu {
            what: "budget a refused reservation missed",
        }
        .fail()
    }

    /// One budget's status, limit, and spend in `window_start` and its split, now.
    async fn spend_at(
        &mut self,
        charge: &Planned,
        window_start: i64,
    ) -> Result<(String, i64, Total), LedgerError> {
        let row = sqlx::query!(
            r#"SELECT b.status, b.limit_quantity,
                      coalesce((SELECT s.quantity FROM spend s
                                WHERE s.tenant_id = b.tenant_id AND s.budget_id = b.id
                                  AND s.window_start = $3 AND s.split = $4), 0)::text AS "spent!"
               FROM budgets b WHERE b.tenant_id = $1 AND b.id = $2"#,
            self.tenant.as_str(),
            charge.budget.definition.id.as_str(),
            window_start,
            Json(&charge.split) as _,
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading a budget's spend",
        })?;
        match row {
            Some(row) => Ok((
                row.status,
                row.limit_quantity,
                total("a budget's spend", &row.spent)?,
            )),
            None => Ok((
                "archived".to_owned(),
                charge.budget.definition.limit.as_i64(),
                Total::ZERO,
            )),
        }
    }

    /// The answer to a reservation whose id another call took: its grant again, if the request
    /// is the same, else a conflict.
    async fn replay_winner(
        &mut self,
        grant: &Grant<Spend>,
        request: &ReserveRequest,
    ) -> Result<Result<Reservation, ReserveError>, LedgerError> {
        match self.reservation(&request.id).await? {
            Some(stored) => Ok(replay(&stored, grant, request)),
            None => Err(LedgerError::MissingRow {
                what: "reservation another call made",
            }),
        }
    }

    /// Settles a reservation at the actual quantities, or finds it settled the same way
    /// (§5.17), as the key `key`, which the statement finds again.
    ///
    /// The quantities must name exactly the reservation's meters, which is checked before
    /// whether it has settled. Each charge moves to what its line now adds, in the window it was
    /// charged in: the actual quantity, or its cost at its meter's price when it was reserved,
    /// rounded up. Any spending key settles any of the tenant's reservations. One statement:
    /// settling marks the reservation settled only if it wasn't, and the rest joins that row.
    pub async fn settle(
        &mut self,
        _grant: &Grant<Spend>,
        key: &KeyHash,
        request: &SettleRequest,
    ) -> Result<Result<Result<Settlement, SettleError>, Refused>, LedgerError> {
        let meters = request
            .quantities
            .iter()
            .map(|(meter, _)| meter.as_str())
            .collect::<Vec<_>>();
        let actuals = request
            .quantities
            .iter()
            .map(|(_, quantity)| quantity.as_i64())
            .collect::<Vec<_>>();
        // `caller` holds a share of the key, as a reservation's does. `same` is whether the
        // request names exactly the reservation's meters. `old` locks the
        // reservation's charges in one order; `moved` sets each to its new amount, priced in
        // Postgres as `charged` prices it in Rust, at the price when it was reserved (NULL if
        // none, which `NOT NULL` refuses), at the step of its tiers the actual quantities reach
        // (`Price::step_for`: a step's rate is its place in the tier arrays, which count from 1,
        // so step 0, the ordinary rate, finds none there and takes the price's own); `posted`
        // moves each spend row by the difference.
        // Neither writes a row the settlement leaves as it was: a charge whose amount stays, or a
        // spend row its charges' differences leave where it is, as the actual quantities that
        // equal the estimate do. A spend row is a busy organization's most contended row, so a
        // settlement that would only rewrite it takes no lock on it and writes no WAL for it.
        let row = sqlx::query!(
            r#"WITH caller AS (
                 SELECT 1 FROM api_keys WHERE tenant_id = $1 AND hash = $2 FOR KEY SHARE
               ), found AS (
                 SELECT reserved_at, settled_at FROM reservations WHERE tenant_id = $1 AND id = $3
               ), asked AS (
                 SELECT * FROM unnest($4::text[], $5::bigint[]) AS a (meter_id, actual)
               ), same AS (
                 SELECT ARRAY(SELECT meter_id FROM reservation_lines
                              WHERE tenant_id = $1 AND reservation_id = $3
                              ORDER BY meter_id COLLATE "C")
                        = ARRAY(SELECT meter_id COLLATE "C" FROM asked
                                ORDER BY meter_id COLLATE "C") AS ok
               ), won AS (
                 UPDATE reservations r SET settled_at = $6 FROM caller, same
                 WHERE r.tenant_id = $1 AND r.id = $3 AND r.settled_at IS NULL AND same.ok
                 RETURNING r.id, r.reserved_at
               ), lines AS (
                 UPDATE reservation_lines l SET actual = a.actual FROM won, asked a
                 WHERE l.tenant_id = $1 AND l.reservation_id = won.id AND l.meter_id = a.meter_id
               ), old AS (
                 SELECT c.meter_id, c.budget_id, c.window_start, c.split, c.amount,
                        b.meter_id IS NULL AS in_microdollars, won.reserved_at
                 FROM charges c JOIN won ON c.tenant_id = $1 AND c.reservation_id = won.id
                 JOIN budgets b ON b.tenant_id = c.tenant_id AND b.id = c.budget_id
                 ORDER BY c.meter_id COLLATE "C", c.budget_id COLLATE "C"
                 FOR UPDATE OF c
               ), meter_prices AS MATERIALIZED (
                 SELECT m.meter_id,
                        (SELECT div(a.actual::numeric * coalesce(p.tier_microdollars[s.step],
                                                                 p.microdollars)
                                    + coalesce(p.tier_units[s.step], p.units) - 1,
                                    coalesce(p.tier_units[s.step], p.units))
                         FROM tenant_prices p
                         CROSS JOIN LATERAL (
                           SELECT count(*)::integer AS step FROM unnest(p.tier_from) AS f (quantity)
                           WHERE f.quantity <= (SELECT coalesce(sum(t.actual), 0) FROM asked t
                                                WHERE t.meter_id = ANY (p.tier_meters))
                         ) s
                         WHERE p.tenant_id = $1 AND p.meter_id = m.meter_id
                           AND p.starts_at <= m.reserved_at
                         ORDER BY p.starts_at DESC LIMIT 1) AS new_amount
                 FROM (SELECT DISTINCT meter_id, reserved_at FROM old WHERE in_microdollars) m
                 JOIN asked a ON a.meter_id = m.meter_id
               ), priced AS (
                 SELECT o.*,
                        CASE WHEN NOT o.in_microdollars THEN a.actual::numeric
                             ELSE mp.new_amount END AS new_amount
                 FROM old o
                 JOIN asked a ON a.meter_id = o.meter_id
                 LEFT JOIN meter_prices mp ON o.in_microdollars AND mp.meter_id = o.meter_id
               ), moved AS (
                 UPDATE charges c SET amount = n.new_amount::bigint
                 FROM priced n
                 WHERE c.tenant_id = $1 AND c.reservation_id = $3 AND c.meter_id = n.meter_id
                   AND c.budget_id = n.budget_id AND c.amount IS DISTINCT FROM n.new_amount
                 RETURNING n.budget_id, n.window_start, n.split, n.new_amount - n.amount AS change
               ), posted AS (
                 INSERT INTO spend AS s (tenant_id, budget_id, window_start, split, quantity)
                 SELECT $1, budget_id, window_start, split, sum(change)::bigint FROM moved
                 GROUP BY budget_id, window_start, split HAVING sum(change) <> 0
                 ORDER BY budget_id COLLATE "C", window_start, split
                 ON CONFLICT (tenant_id, budget_id, window_start, split)
                   DO UPDATE SET quantity = s.quantity + excluded.quantity
               )
               SELECT (SELECT count(*) FROM caller) AS "callers!",
                      EXISTS (SELECT 1 FROM found) AS "found!",
                      (SELECT ok FROM same) AS "same!",
                      (SELECT settled_at FROM found) AS settled_at,
                      (SELECT reserved_at FROM found) AS found_reserved_at,
                      (SELECT count(*) FROM won) AS "won!""#,
            self.tenant.as_str(),
            key.as_str(),
            request.id.as_str(),
            &meters as &[&str],
            &actuals,
            self.now.get(),
        )
        .fetch_one(&mut *self.conn)
        .await;
        let row = match row {
            Ok(row) => row,
            // A line a budget in micro-dollars counts, reserved while its meter had no price:
            // defining such a budget and removing such a price are refused, so this is a broken
            // invariant.
            Err(error) if is_not_null_violation(&error) => {
                return UnpricedChargeSnafu {
                    reservation: request.id.as_str().to_owned(),
                }
                .fail();
            }
            Err(error) => {
                return Err(error).context(QuerySnafu {
                    doing: "settling a reservation",
                });
            }
        };
        if row.callers == 0 {
            return Ok(Err(Refused::Unauthenticated));
        }
        if row.won > 0 {
            return Ok(Ok(Ok(Settlement {
                id: request.id.clone(),
                settled_at: self.now,
            })));
        }
        if !row.found {
            return Ok(Ok(Err(SettleError::ReservationNotFound(
                ReservationNotFound {
                    id: request.id.clone(),
                },
            ))));
        }
        if !row.same {
            return Ok(Ok(Err(SettleError::MetersMismatch(MetersMismatch {
                id: request.id.clone(),
            }))));
        }
        // Settled before, or by another call while this one ran: the same quantities again are
        // the first settlement. Or deleted while this one waited for it, by a purge that held it
        // (DESIGN.md, "Retention"): the statement's snapshot still saw it, and it is gone now,
        // or its id, freed, already names a new reservation, made at another moment.
        let stored = self
            .reservation(&request.id)
            .await?
            .filter(|stored| Some(stored.reserved_at.get()) == row.found_reserved_at);
        let Some(stored) = stored else {
            return Ok(Ok(Err(SettleError::ReservationNotFound(
                ReservationNotFound {
                    id: request.id.clone(),
                },
            ))));
        };
        let Some(settled_at) = stored.settled_at else {
            return Err(LedgerError::MissingRow {
                what: "settlement another call made",
            });
        };
        let same = stored
            .lines
            .iter()
            .all(|line| line.actual == request.quantities.get(line.meter.as_str()));
        Ok(Ok(if same {
            Ok(Settlement {
                id: request.id.clone(),
                settled_at,
            })
        } else {
            Err(SettleError::AlreadySettled(AlreadySettled {
                id: request.id.clone(),
            }))
        }))
    }

    /// Records quantities already spent, as a reservation made and settled at them in one write,
    /// as the key `key`: every budget that counts them is charged, though it has no room or is
    /// frozen, since refusing can't undo them. For Tidegate's own code (the GitHub App counting a
    /// job that ran), never a caller's request: no endpoint or tool reaches it.
    ///
    /// Otherwise it is a reservation: in the grant's app and environment, at its meters' prices
    /// now, in its budgets' windows now, planned from the same read, writing only if the tenant
    /// has made no change since, and taking the same locks in the same order. The same id and
    /// request again records nothing.
    pub async fn record_spent(
        &mut self,
        grant: &Grant<Spend>,
        key: &KeyHash,
        request: &ReserveRequest,
    ) -> Result<Result<Result<(), RecordError>, Refused>, LedgerError> {
        // Plans again as a reservation does ([`Self::reserve_with_change`]), and if another call
        // took the id since the read, which the next read finds.
        loop {
            if let Some(answer) = self.try_record(grant, key, request).await? {
                return Ok(answer);
            }
        }
    }

    /// One try of [`Self::record_spent`], or none if it must plan again.
    async fn try_record(
        &mut self,
        grant: &Grant<Spend>,
        key: &KeyHash,
        request: &ReserveRequest,
    ) -> Result<Option<Result<Result<(), RecordError>, Refused>>, LedgerError> {
        let meters = request
            .quantities
            .iter()
            .map(|(meter, _)| meter.as_str())
            .collect::<Vec<_>>();
        let facts = self.reserve_facts(&request.id, &meters).await?;
        if let Some(existing) = facts.reservation {
            let existing = existing.decode()?;
            let recorded =
                existing.settled_at.is_some() && replay(&existing, grant, request).is_ok();
            return Ok(Some(Ok(if recorded {
                Ok(())
            } else {
                Err(RecordError::ReservationConflict(ReservationConflict {
                    id: request.id.clone(),
                }))
            })));
        }
        if let Some(unknown) = first_unknown(request, &facts.known) {
            return Ok(Some(Ok(Err(RecordError::UnknownMeter(unknown)))));
        }
        let schedules = schedules_of(facts.prices)?;
        let planned = match self.walk(grant, request, facts.budgets, &schedules) {
            Walk::Planned(planned) => planned,
            Walk::Stopped {
                stop: Stop::Unpriced(unpriced),
                ..
            } => return Ok(Some(Ok(Err(RecordError::UnpricedMeter(unpriced))))),
            Walk::Stopped {
                stop: Stop::Fault(error),
                ..
            } => return Err(error),
        };
        let args = WriteArgs::new(
            &self.tenant,
            self.now,
            grant,
            key,
            request,
            facts.last_change,
            &planned,
        )?;
        let mut transaction = self.conn.begin().await.context(QuerySnafu {
            doing: "beginning a record of spend",
        })?;
        let written = record_statement(&mut transaction, &args)
            .await
            .context(QuerySnafu {
                doing: "recording spend",
            })?;
        let recorded = written.made > 0
            && !placed_in_a_window_over(self.now, &planned, &written.budgets, &written.windows)?;
        if recorded {
            transaction.commit().await.context(QuerySnafu {
                doing: "committing a record of spend",
            })?;
            return Ok(Some(Ok(Ok(()))));
        }
        transaction.rollback().await.context(QuerySnafu {
            doing: "rolling back a record of spend",
        })?;
        Ok((written.callers == 0).then_some(Err(Refused::Unauthenticated)))
    }

    /// The tenant's reservation with this id, for a caller who may spend, or `None`.
    pub async fn stored_reservation(
        &mut self,
        _grant: &Grant<Spend>,
        id: &ReservationId,
    ) -> Result<Option<StoredReservation>, LedgerError> {
        self.reservation(id).await
    }

    /// The tenant's reservation with this id, with its lines, if it has one: one query, a row
    /// per line.
    async fn reservation(
        &mut self,
        id: &ReservationId,
    ) -> Result<Option<StoredReservation>, LedgerError> {
        let rows = sqlx::query!(
            r#"SELECT r.app_id, r.environment, r.labels, r.reserved_at, r.settled_at,
                      l.meter_id AS "meter_id?", l.estimate AS "estimate?", l.actual
               FROM reservations r
               LEFT JOIN reservation_lines l
                 ON l.tenant_id = r.tenant_id AND l.reservation_id = r.id
               WHERE r.tenant_id = $1 AND r.id = $2
               ORDER BY l.meter_id"#,
            self.tenant.as_str(),
            id.as_str(),
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "finding a reservation",
        })?;
        let mut rows = rows.into_iter();
        let Some(first) = rows.next() else {
            return Ok(None);
        };
        let mut stored = StoredRow {
            app_id: first.app_id.clone(),
            environment: first.environment.clone(),
            labels: first.labels.clone(),
            reserved_at: first.reserved_at,
            settled_at: first.settled_at,
            lines: Vec::new(),
        };
        for row in std::iter::once(first).chain(rows) {
            // A reservation always has a line; the join is outer only so that one without any
            // still reads as found, rather than being made again.
            let (Some(meter_id), Some(estimate)) = (row.meter_id, row.estimate) else {
                continue;
            };
            stored.lines.push(LineRow {
                meter_id,
                estimate,
                actual: row.actual,
            });
        }
        stored.decode().map(Some)
    }
}

/// The first of the request's meters, in id order, that isn't among `known`, the tenant's.
fn first_unknown(request: &ReserveRequest, known: &[String]) -> Option<UnknownMeter> {
    request
        .quantities
        .iter()
        .find(|(meter, _)| !known.iter().any(|id| id == meter.as_str()))
        .map(|(meter, _)| UnknownMeter {
            meter: meter.clone(),
        })
}

/// The answer to a reservation already made: the first grant again, if the request is the same
/// in every way (its app, environment, labels, and estimates), else a conflict. A settled
/// reservation still compares its estimates, and a retry naming an unknown meter is a conflict,
/// not an unknown meter.
fn replay(
    existing: &StoredReservation,
    grant: &Grant<Spend>,
    request: &ReserveRequest,
) -> Result<Reservation, ReserveError> {
    let estimates = existing
        .lines
        .iter()
        .map(|line| (line.meter.clone(), line.estimate))
        .collect::<BTreeMap<_, _>>();
    let same = existing.app.as_ref() == grant.app()
        && existing.environment == *grant.environment()
        && existing.labels == request.labels
        && estimates == *request.quantities.as_map();
    if same {
        Ok(Reservation {
            id: request.id.clone(),
            reserved_at: existing.reserved_at,
        })
    } else {
        Err(ReserveError::ReservationConflict(ReservationConflict {
            id: request.id.clone(),
        }))
    }
}

/// What a reservation's write binds, from its request and its plan, the same for both ways it
/// writes.
struct WriteArgs<'a> {
    tenant: &'a str,
    key: &'a str,
    id: &'a str,
    app: Option<&'a str>,
    environment: &'a str,
    labels: &'a Labels,
    now: i64,
    last_change: i64,
    /// One row per charge: the single source of every amount.
    charge_budgets: Vec<&'a str>,
    charge_meters: Vec<&'a str>,
    charge_amounts: Vec<String>,
    /// One row per budget.
    budgets: Vec<&'a str>,
    windows: Vec<i64>,
    splits: Vec<String>,
    unanchored: Vec<bool>,
    /// One row per line.
    line_meters: Vec<&'a str>,
    estimates: Vec<i64>,
}

impl<'a> WriteArgs<'a> {
    fn new(
        tenant: &'a TenantId,
        now: Timestamp,
        grant: &'a Grant<Spend>,
        key: &'a KeyHash,
        request: &'a ReserveRequest,
        last_change: i64,
        planned: &'a [Planned],
    ) -> Result<Self, LedgerError> {
        let (mut charge_budgets, mut charge_meters, mut charge_amounts) =
            (Vec::new(), Vec::new(), Vec::new());
        for charge in planned {
            for (meter, amount) in &charge.lines {
                charge_budgets.push(charge.budget.definition.id.as_str());
                charge_meters.push(meter.as_str());
                charge_amounts.push(amount.to_string());
            }
        }
        Ok(Self {
            tenant: tenant.as_str(),
            key: key.as_str(),
            id: request.id.as_str(),
            app: grant.app().map(AppId::as_str),
            environment: grant.environment().as_str(),
            labels: &request.labels,
            now: now.get(),
            last_change,
            charge_budgets,
            charge_meters,
            charge_amounts,
            budgets: planned
                .iter()
                .map(|charge| charge.budget.definition.id.as_str())
                .collect(),
            windows: planned.iter().map(|charge| charge.window.start).collect(),
            splits: splits_of(planned)?,
            unanchored: planned
                .iter()
                .map(|charge| charge.budget.anchor.is_none())
                .collect(),
            line_meters: request
                .quantities
                .iter()
                .map(|(meter, _)| meter.as_str())
                .collect(),
            estimates: request
                .quantities
                .iter()
                .map(|(_, quantity)| quantity.as_i64())
                .collect(),
        })
    }
}

/// The reservation's write, one statement. With `whole`, the statement fails with
/// [`NOT_WHOLE`], writing nothing, unless it granted the reservation: made it, and charged every
/// budget. That is how it runs alone, with no transaction around it, and still commits only a
/// whole grant. Without it, the statement answers what it found, and its transaction's commit
/// or rollback is the caller's.
///
/// `current` locks the tenant's row against a budget's definition, and finds it only if the
/// tenant has made no change since the plan's read: a definition that committed since, or that
/// holds the row now (this waits for it to commit, then reads the row again), may count this
/// reservation, so it plans again rather than miss it, and writes nothing. `caller` holds a share
/// of the key, so deleting it (revoking it, or purging its organization) waits for this to
/// commit, and a key deleted first is found by no one: no reservation writes after its key's
/// deletion commits. `want` holds each charge, `plan` each budget as this statement sees it (an
/// archived or removed one drops out), `room` whether each has room before anything is written
/// (so a refusal locks no budget or spend), `made` the reservation, whatever the room, so a retry
/// racing its first try waits on the first try's id and replays it rather than answering a
/// refusal for an id that is granted; `to_anchor` and `anchored` a budget's first charge, taken
/// in id order and written once, `placed` where each charge counts, `posted` the spend each
/// budget took (only within its limit, in one order every writer of spend shares), and `lines`
/// and `charged` the rest, only if every budget took its charge. `whole` is the guard, last.
async fn write_statement(
    conn: &mut PgConnection,
    args: &WriteArgs<'_>,
    whole: bool,
) -> Result<Written, sqlx::Error> {
    let row = sqlx::query!(
        r#"WITH current AS (
             SELECT 1 FROM tenants WHERE id = $1 AND last_change = $17 FOR KEY SHARE
           ), caller AS (
             SELECT 1 FROM api_keys WHERE tenant_id = $1 AND hash = $2 FOR KEY SHARE
           ), existing AS (
             SELECT 1 FROM reservations WHERE tenant_id = $1 AND id = $3
           ), want AS (
             SELECT budget_id, meter_id, amount::numeric AS amount
             FROM unnest($8::text[], $9::text[], $10::text[]) AS c (budget_id, meter_id, amount)
           ), plan AS (
             SELECT p.budget_id, p.window_start, p.split, p.unanchored, n.amount,
                    b.limit_quantity AS lim, b.status
             FROM unnest($11::text[], $12::bigint[], $13::text[], $14::bool[])
                  AS p (budget_id, window_start, split, unanchored)
             JOIN (SELECT budget_id, sum(amount) AS amount FROM want GROUP BY budget_id) n
               USING (budget_id)
             JOIN budgets b
               ON b.tenant_id = $1 AND b.id = p.budget_id AND b.status <> 'archived'
           ), seen AS (
             SELECT p.*, coalesce(s.quantity, 0) AS spent
             FROM plan p LEFT JOIN spend s ON s.tenant_id = $1 AND s.budget_id = p.budget_id
               AND s.window_start = p.window_start AND s.split = p.split::jsonb
           ), room AS (
             SELECT coalesce(bool_and(status = 'active' AND spent::numeric + amount <= lim), true)
                      AS ok
             FROM seen
           ), made AS (
             INSERT INTO reservations (tenant_id, id, app_id, environment, labels, reserved_at)
             SELECT $1, $3, $4, $5, $6, $7 FROM current, caller
             WHERE NOT EXISTS (SELECT 1 FROM existing)
             ON CONFLICT (tenant_id, id) DO NOTHING
             RETURNING id
           ), to_anchor AS (
             SELECT b.tenant_id, b.id, b.first_charged_at
             FROM budgets b JOIN plan p ON b.tenant_id = $1 AND b.id = p.budget_id
             WHERE p.unanchored AND EXISTS (SELECT 1 FROM made) AND (SELECT ok FROM room)
             ORDER BY b.id COLLATE "C" FOR NO KEY UPDATE OF b
           ), anchored AS (
             UPDATE budgets b SET first_charged_at = $7
             FROM to_anchor k
             WHERE b.tenant_id = k.tenant_id AND b.id = k.id AND k.first_charged_at IS NULL
             RETURNING b.id, b.first_charged_at
           ), placed AS (
             SELECT p.budget_id,
                    coalesce(a.first_charged_at, k.first_charged_at, p.window_start)
                      AS window_start,
                    p.split, p.amount, p.lim
             FROM plan p
             LEFT JOIN anchored a ON a.id = p.budget_id
             LEFT JOIN to_anchor k ON k.id = p.budget_id
           ), posted AS (
             INSERT INTO spend AS s (tenant_id, budget_id, window_start, split, quantity)
             SELECT $1, p.budget_id, p.window_start, p.split::jsonb, p.amount::bigint
             FROM placed p, made, room
             WHERE room.ok
             ORDER BY p.budget_id COLLATE "C", p.window_start, p.split::jsonb
             ON CONFLICT (tenant_id, budget_id, window_start, split) DO UPDATE
               SET quantity = s.quantity + excluded.quantity
               WHERE s.quantity::numeric + excluded.quantity
                 <= (SELECT q.lim FROM placed q WHERE q.budget_id = s.budget_id)
             RETURNING s.budget_id
           ), granted AS (
             SELECT count(*) = (SELECT count(*) FROM plan) AS ok FROM posted
           ), lines AS (
             INSERT INTO reservation_lines (tenant_id, reservation_id, meter_id, estimate)
             SELECT $1, made.id, l.meter_id, l.estimate
             FROM made, granted, unnest($15::text[], $16::bigint[]) AS l (meter_id, estimate)
             WHERE granted.ok
           ), charged AS (
             INSERT INTO charges
               (tenant_id, reservation_id, meter_id, budget_id, window_start, split, amount)
             SELECT $1, made.id, w.meter_id, w.budget_id, p.window_start, p.split::jsonb,
                    w.amount::bigint
             FROM made, granted, want w JOIN placed p USING (budget_id)
             WHERE granted.ok
           )
           SELECT EXISTS (SELECT 1 FROM current) AS "current!",
                  (SELECT count(*) FROM caller) AS "callers!",
                  EXISTS (SELECT 1 FROM existing) AS "existed!",
                  (SELECT ok FROM room) AS "room!",
                  (SELECT count(*) FROM made) AS "made!",
                  ARRAY(SELECT budget_id FROM posted ORDER BY budget_id COLLATE "C")
                    AS "posted!",
                  ARRAY(SELECT budget_id FROM placed ORDER BY budget_id COLLATE "C")
                    AS "budgets!",
                  ARRAY(SELECT window_start FROM placed ORDER BY budget_id COLLATE "C")
                    AS "windows!",
                  ARRAY(SELECT status FROM seen ORDER BY budget_id COLLATE "C")
                    AS "statuses!",
                  ARRAY(SELECT lim FROM seen ORDER BY budget_id COLLATE "C") AS "limits!",
                  ARRAY(SELECT least(spent, 9007199254740991)::bigint FROM seen
                        ORDER BY budget_id COLLATE "C") AS "spent!",
                  abort_unless(
                    NOT $18 OR (EXISTS (SELECT 1 FROM made) AND (SELECT ok FROM granted)),
                    'the reservation was not granted whole'
                  ) AS "whole!""#,
        args.tenant,
        args.key,
        args.id,
        args.app,
        args.environment,
        Json(args.labels) as _,
        args.now,
        &args.charge_budgets as &[&str],
        &args.charge_meters as &[&str],
        &args.charge_amounts as &[String],
        &args.budgets as &[&str],
        &args.windows,
        &args.splits as &[String],
        &args.unanchored,
        &args.line_meters as &[&str],
        &args.estimates,
        args.last_change,
        whole,
    )
    .fetch_one(conn)
    .await?;
    Ok(Written {
        current: row.current,
        callers: row.callers,
        existed: row.existed,
        room: row.room,
        made: row.made,
        posted: row.posted,
        budgets: row.budgets,
        windows: row.windows,
        statuses: row.statuses,
        limits: row.limits,
        spent: row.spent,
    })
}

/// The write of spend already made, one statement: [`write_statement`] without the room it
/// checks, with the reservation settled and its lines' actual quantities as it is made. Each CTE
/// is the one of the same name there. It is a statement of its own so that a reservation's, the
/// ledger's busiest, stays as it is.
async fn record_statement(
    conn: &mut PgConnection,
    args: &WriteArgs<'_>,
) -> Result<Recorded, sqlx::Error> {
    let row = sqlx::query!(
        r#"WITH current AS (
             SELECT 1 FROM tenants WHERE id = $1 AND last_change = $17 FOR KEY SHARE
           ), caller AS (
             SELECT 1 FROM api_keys WHERE tenant_id = $1 AND hash = $2 FOR KEY SHARE
           ), want AS (
             SELECT budget_id, meter_id, amount::numeric AS amount
             FROM unnest($8::text[], $9::text[], $10::text[]) AS c (budget_id, meter_id, amount)
           ), plan AS (
             SELECT p.budget_id, p.window_start, p.split, p.unanchored, n.amount
             FROM unnest($11::text[], $12::bigint[], $13::text[], $14::bool[])
                  AS p (budget_id, window_start, split, unanchored)
             JOIN (SELECT budget_id, sum(amount) AS amount FROM want GROUP BY budget_id) n
               USING (budget_id)
             JOIN budgets b
               ON b.tenant_id = $1 AND b.id = p.budget_id AND b.status <> 'archived'
           ), made AS (
             INSERT INTO reservations
               (tenant_id, id, app_id, environment, labels, reserved_at, settled_at)
             SELECT $1, $3, $4, $5, $6, $7, $7 FROM current, caller
             ON CONFLICT (tenant_id, id) DO NOTHING
             RETURNING id
           ), to_anchor AS (
             SELECT b.tenant_id, b.id, b.first_charged_at
             FROM budgets b JOIN plan p ON b.tenant_id = $1 AND b.id = p.budget_id
             WHERE p.unanchored AND EXISTS (SELECT 1 FROM made)
             ORDER BY b.id COLLATE "C" FOR NO KEY UPDATE OF b
           ), anchored AS (
             UPDATE budgets b SET first_charged_at = $7
             FROM to_anchor k
             WHERE b.tenant_id = k.tenant_id AND b.id = k.id AND k.first_charged_at IS NULL
             RETURNING b.id, b.first_charged_at
           ), placed AS (
             SELECT p.budget_id,
                    coalesce(a.first_charged_at, k.first_charged_at, p.window_start)
                      AS window_start,
                    p.split, p.amount
             FROM plan p
             LEFT JOIN anchored a ON a.id = p.budget_id
             LEFT JOIN to_anchor k ON k.id = p.budget_id
           ), posted AS (
             INSERT INTO spend AS s (tenant_id, budget_id, window_start, split, quantity)
             SELECT $1, p.budget_id, p.window_start, p.split::jsonb, p.amount::bigint
             FROM placed p, made
             ORDER BY p.budget_id COLLATE "C", p.window_start, p.split::jsonb
             ON CONFLICT (tenant_id, budget_id, window_start, split) DO UPDATE
               SET quantity = s.quantity + excluded.quantity
           ), lines AS (
             INSERT INTO reservation_lines
               (tenant_id, reservation_id, meter_id, estimate, actual)
             SELECT $1, made.id, l.meter_id, l.quantity, l.quantity
             FROM made, unnest($15::text[], $16::bigint[]) AS l (meter_id, quantity)
           ), charged AS (
             INSERT INTO charges
               (tenant_id, reservation_id, meter_id, budget_id, window_start, split, amount)
             SELECT $1, made.id, w.meter_id, w.budget_id, p.window_start, p.split::jsonb,
                    w.amount::bigint
             FROM made, want w JOIN placed p USING (budget_id)
           )
           SELECT (SELECT count(*) FROM caller) AS "callers!",
                  (SELECT count(*) FROM made) AS "made!",
                  ARRAY(SELECT budget_id FROM placed ORDER BY budget_id COLLATE "C")
                    AS "budgets!",
                  ARRAY(SELECT window_start FROM placed ORDER BY budget_id COLLATE "C")
                    AS "windows!""#,
        args.tenant,
        args.key,
        args.id,
        args.app,
        args.environment,
        Json(args.labels) as _,
        args.now,
        &args.charge_budgets as &[&str],
        &args.charge_meters as &[&str],
        &args.charge_amounts as &[String],
        &args.budgets as &[&str],
        &args.windows,
        &args.splits as &[String],
        &args.unanchored,
        &args.line_meters as &[&str],
        &args.estimates,
        args.last_change,
    )
    .fetch_one(conn)
    .await?;
    Ok(Recorded {
        callers: row.callers,
        made: row.made,
        budgets: row.budgets,
        windows: row.windows,
    })
}

/// One split as JSON text, avoiding serde for the common empty split `{}`.
fn split_json(split: &Split) -> Result<String, LedgerError> {
    if split.as_map().is_empty() {
        return Ok("{}".to_owned());
    }
    serde_json::to_string(split).map_err(invalid("a split"))
}

/// Each planned charge's split, as the JSON text Postgres reads as `jsonb`.
fn splits_of(planned: &[Planned]) -> Result<Vec<String>, LedgerError> {
    planned
        .iter()
        .map(|charge| split_json(&charge.split))
        .collect()
}

/// The SQLSTATE of `abort_unless` (schema 12), which the reservation's write raises when it runs
/// alone and would not grant the reservation whole: it wrote nothing.
const NOT_WHOLE: &str = "TG001";

/// Whether `error` is the reservation's write failing itself, with [`NOT_WHOLE`].
fn is_not_whole(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .is_some_and(|code| code == NOT_WHOLE)
}

/// Whether `error` is Postgres refusing a null in a `NOT NULL` column (SQLSTATE 23502).
fn is_not_null_violation(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .is_some_and(|code| code == "23502")
}
