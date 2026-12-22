//! Budgets: defining one, reading their states, changing a limit or a status, and removing one
//! with the meter or app it counts. A new budget defined with an anchor counts the spend already
//! in its current window on its first pass (`reconcile`), which the call runs once it commits.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use futures_util::TryStreamExt as _;
use serde::Deserialize;
use snafu::ResultExt;
use sqlx::types::Json;
use tidegate_domain::access::{Define, Grant, Read};
use tidegate_domain::errors::{
    AlertsNeedDailyWindows, BudgetConflict, BudgetError, BudgetNameTaken, BudgetNotFound,
    DefineBudgetError, RenameBudgetError, SetBudgetAlertsError, SetBudgetLimitError,
    SetBudgetStatusError, UnknownApp, UnknownMeter, UnpricedMeter,
};
use tidegate_domain::ids::{AppId, BudgetId, BudgetName, EnvironmentId, KeyHash, MeterId};
use tidegate_domain::maps::Split;
use tidegate_domain::model::{
    AlertSet, BudgetDefinition, BudgetMeters, BudgetSpend, BudgetState, BudgetStatus, BudgetTotal,
    Change, NewBudget, Price, Window,
};
use tidegate_domain::num::{Quantity, Timestamp};
use tidegate_domain::rules::alerts::allows_alerts;
use tidegate_domain::rules::budget::{MAX_SPLITS, Priced, limit_microdollars};
use tidegate_domain::rules::prices::{Period, Schedule};
use tidegate_domain::rules::totals::Total;

use super::reconcile::SETTLE_MS;
use super::rows::{Budget, BudgetRow, PriceRow, StateRow, Stated, invalid, split, total};
use super::{INSERT_TRIES, Ledger, LedgerError, MissingRowSnafu, QuerySnafu};
use crate::cache::{CachedBudget, CachedTenant};

/// Outcome of the 1-statement cached budget state read.
pub(crate) enum FastBudgets {
    /// Snapshot and key verified in Postgres; states assembled.
    Hit(Vec<BudgetState>),
    /// The API key no longer exists in Postgres.
    Unauthenticated,
    /// `tenants.last_change`, an unanchored budget's anchor, or a dollar budget's `due_marks`
    /// moved since the snapshot was cached.
    Stale,
    /// A unit budget needs per-period/tiered charge breakdown or the requested id wasn't in cache.
    Fallback,
}

/// One split's spend, in the JSON array of its window's that the state reads answer.
#[derive(Debug, Deserialize)]
struct SpentRow {
    split: serde_json::Value,
    quantity: String,
}

/// A window's spend, in the JSON array of [`Ledger::budgets_fast_for_key`].
#[derive(Debug, Deserialize)]
struct FastWindowRow {
    window: i64,
    splits: i64,
    total: String,
    spent: Vec<SpentRow>,
}

/// A budget's spend in its window, as its state shows it, in the budget's unit as kept.
#[derive(Debug, Default)]
struct WindowSpend {
    /// The splits that spent the most, as many as the answer has room for ([`MAX_SPLITS`]).
    spent: BTreeMap<Split, Total>,
    /// How many splits have spend there.
    splits: u64,
    /// The spend of all of them together.
    total: Total,
}

impl WindowSpend {
    fn decode(splits: i64, sum: &str, spent: Vec<SpentRow>) -> Result<Self, LedgerError> {
        Ok(Self {
            spent: spent
                .into_iter()
                .map(|row| Ok((split(row.split)?, total("a budget's spend", &row.quantity)?)))
                .collect::<Result<_, LedgerError>>()?,
            splits: splits.unsigned_abs(),
            total: total("a budget's spend", sum)?,
        })
    }
}

/// What a budget's window cost, for a window its meter's price cuts into parts or a price with
/// tiers: that of each split its state shows, and that of all of its splits together.
#[derive(Debug, Default)]
struct PartsCost {
    splits: BTreeMap<Split, Priced>,
    total: Priced,
}

/// What [`Ledger::delete_budgets`] deleted.
pub(super) struct DeletedBudgets {
    /// Each budget, by id, with the limit it had.
    pub(super) budgets: Vec<(String, i64)>,
    /// The charges that went with them.
    pub(super) charges: u64,
    /// The spend rows that went with them.
    pub(super) spend_rows: u64,
}

impl Ledger<'_> {
    /// Defines a budget, or finds it defined the same way (§5.11). Answers its id, and whether
    /// this call defined it: if so, the call passes over it once it commits, then reads its
    /// state.
    ///
    /// The budget a request names is the one with its id, if it has one, else the one in effect
    /// with its name, ignoring case; a request with no id defines a budget with an id Tidegate
    /// chooses. That budget, found, must count what the request asks for and, if the request
    /// names it, have its name, ignoring case; otherwise the request is refused, with no change.
    /// A new budget may not have the name of another in effect.
    ///
    /// An existing budget is checked first, so one with an unknown meter is a conflict. A budget
    /// defined with an anchor counts the matching spend already in its current window, but none
    /// from earlier windows, on its passes; one without counts from its first reservation on. A
    /// budget in micro-dollars needs a price now on each of its meters; it holds each meter's
    /// first price, which stays while it counts the meter, and a line it counts from before that
    /// price is skipped.
    ///
    /// A removal of the budget (with its app or a meter) can end the one the insert finds before
    /// it is read back ([`INSERT_TRIES`]); the definition is then tried again from the start, so
    /// its meters and app are checked anew. So is one whose chosen id another budget has.
    pub async fn define_budget(
        &mut self,
        grant: &Grant<Define>,
        new: &NewBudget,
    ) -> Result<Result<(BudgetId, bool), DefineBudgetError>, LedgerError> {
        for _ in 0..INSERT_TRIES {
            if let Some(answer) = self.try_define_budget(grant, new).await? {
                return Ok(answer);
            }
        }
        MissingRowSnafu {
            what: "budget a definition found, on every try",
        }
        .fail()
    }

    /// [`Self::define_budget`], once: `None` if the budget the insert found was removed before it
    /// was read back, or has the id this try chose.
    async fn try_define_budget(
        &mut self,
        grant: &Grant<Define>,
        new: &NewBudget,
    ) -> Result<Option<Result<(BudgetId, bool), DefineBudgetError>>, LedgerError> {
        let existing = match (&new.id, &new.name) {
            (Some(id), _) => self.budget_row(id).await?,
            (None, Some(name)) => self.budget_named(name).await?,
            (None, None) => None,
        };
        if let Some(existing) = existing {
            return Ok(Some(compare(&existing.budget, new)));
        }
        let definition = new.definition(match &new.id {
            Some(id) => id.clone(),
            None => BudgetId::generate(&mut rand::rng()),
        });
        let definition = &definition;
        let mut facts = self.definition_facts(definition).await?;
        // A budget's meters are a set, kept by id, so the first unknown one is the first by id.
        if let Some(meter) = definition
            .meters
            .ids()
            .iter()
            .find(|meter| !facts.known.iter().any(|known| known == meter.as_str()))
        {
            return Ok(Some(Err(DefineBudgetError::UnknownMeter(UnknownMeter {
                meter: meter.clone(),
            }))));
        }
        if let Some(app) = &definition.app
            && !facts.app_known
        {
            return Ok(Some(Err(DefineBudgetError::UnknownApp(UnknownApp {
                app: app.clone(),
            }))));
        }
        // A budget in units keeps its one meter in `meter_id`; one in micro-dollars has its
        // meters in `budget_meters`, each holding its first price: the tenant's own, or, if that
        // is a list price, its meter's list prices (null), which are never removed.
        // Each meter's first price is the one this call read, so a first price removed since
        // fails the insert on its foreign key, rather than leaving the budget holding a later
        // one, with no price now.
        let (units_meter, counted, first_prices) = match &definition.meters {
            BudgetMeters::Units(meter) => (Some(meter.as_str()), Vec::new(), Vec::new()),
            BudgetMeters::Microdollars(meters) => {
                let mut first_prices = Vec::new();
                for meter in meters.as_slice() {
                    let schedule = facts.prices.schedule(meter)?;
                    let (Some(_), Some(first)) = (
                        schedule.price_at(self.now.get()),
                        schedule.as_slice().first(),
                    ) else {
                        return Ok(Some(Err(DefineBudgetError::UnpricedMeter(UnpricedMeter {
                            meter: meter.clone(),
                            budget: definition.id.clone(),
                        }))));
                    };
                    let first = first.clone();
                    let held = (!facts.prices.is_listed(&first)).then(|| first.starts_at.get());
                    first_prices.push(held);
                }
                (
                    None,
                    meters.as_slice().iter().map(MeterId::as_str).collect(),
                    first_prices,
                )
            }
        };
        // A budget whose windows allow alerts starts with the default ones; any other, with none.
        let alerts = if allows_alerts(definition.window.length) {
            AlertSet::defaults()
        } else {
            AlertSet::default()
        };
        let (alert_kinds, alert_percents) = alert_columns(&alerts);
        // A budget with an anchor may add the lines already in its window; one without has
        // none to add. Every new budget is due its first pass, which the call runs once it
        // commits and which clears the mark; the job claims it only if that pass didn't, and
        // not before `SETTLE_MS`, so the two don't pass over a busy window together. It counts
        // as claimed now, so the job's daily audit comes to it a day from now.
        let defined = sqlx::query_scalar!(
            r#"WITH defined AS (
                 INSERT INTO budgets
                   (tenant_id, id, name, name_key, meter_id, limit_quantity, app_id, environment,
                    labels, split_by, window_length, anchor, backfill_allowed, reconcile_due,
                    due_at, reconciled_at)
                 VALUES ($1, $2, $17, $18, $3, $4, $5, $6, $7, $8, $9, $10,
                         $10::bigint IS NOT NULL, true, $13::bigint + $14, $13)
                 ON CONFLICT DO NOTHING
                 RETURNING id
               ), counted AS (
                 INSERT INTO budget_meters (tenant_id, budget_id, meter_id, price_from)
                 SELECT $1, defined.id, m.meter_id, m.price_from
                 FROM defined, unnest($11::text[], $12::bigint[]) AS m (meter_id, price_from)
               ), alerted AS (
                 INSERT INTO budget_alerts (tenant_id, budget_id, kind, percent)
                 SELECT $1, defined.id, a.kind, a.percent
                 FROM defined, unnest($15::text[], $16::integer[]) AS a (kind, percent)
               )
               SELECT EXISTS (SELECT 1 FROM defined) AS "defined!""#,
            self.tenant.as_str(),
            definition.id.as_str(),
            units_meter,
            definition.limit.as_i64(),
            definition.app.as_ref().map(AppId::as_str),
            definition.environment.as_ref().map(EnvironmentId::as_str),
            Json(&definition.labels) as _,
            Json(&definition.split_by) as _,
            Json(&definition.window.length) as _,
            definition.window.anchor.map(Timestamp::get),
            &counted as &[&str],
            &first_prices as &[Option<i64>],
            self.now.get(),
            SETTLE_MS,
            &alert_kinds as &[&str],
            &alert_percents,
            definition.name.as_str(),
            definition.name.key(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "defining a budget",
        })?;
        if !defined {
            // Its id is another budget's, defined by another call meanwhile, and perhaps removed
            // since; or its name is another budget's in effect.
            if let Some(existing) = self.budget_row(&definition.id).await? {
                return Ok(new.id.is_some().then(|| compare(&existing.budget, new)));
            }
            return Ok(match self.budget_named(&definition.name).await? {
                Some(named) if new.id.is_none() => Some(compare(&named.budget, new)),
                Some(named) => Some(Err(DefineBudgetError::BudgetNameTaken(BudgetNameTaken {
                    name: named.budget.definition.name.clone(),
                    budget: named.budget.definition.id,
                }))),
                None => None,
            });
        }
        self.record(
            grant,
            Change::BudgetDefined {
                budget: definition.clone(),
            },
        );
        // A reservation that read its budgets before this commits, and writes after this pass
        // reads its lines, would be in neither: the fence makes it commit first or plan again.
        self.fence();
        Ok(Some(Ok((definition.id.clone(), true))))
    }

    /// A budget's state, read after a change to it committed.
    pub async fn budget_state(&mut self, id: &BudgetId) -> Result<BudgetState, LedgerError> {
        let Some(budget) = self.budget_row(id).await? else {
            return MissingRowSnafu {
                what: "budget just changed",
            }
            .fail();
        };
        self.state(&budget).await
    }

    /// Reads one budget's or every budget's state in one statement against a verified
    /// [`CachedTenant`] snapshot and API key, avoiding `BEGIN`/`COMMIT` and redundant definition
    /// and price queries whenever no unit budget needs per-period/tiered charge scanning.
    pub(crate) async fn budgets_fast_for_key(
        &mut self,
        _grant: &Grant<Read>,
        key: &KeyHash,
        snapshot: &CachedTenant,
        only: Option<&BudgetId>,
    ) -> Result<FastBudgets, LedgerError> {
        let selected: &[CachedBudget] = match only {
            Some(id) => match snapshot.budget_index.get(id) {
                Some(&idx) => std::slice::from_ref(&snapshot.budgets[idx]),
                None => return Ok(FastBudgets::Fallback),
            },
            None => &snapshot.budgets,
        };
        let mut windows = Vec::with_capacity(selected.len());
        let mut unanchored = Vec::new();
        let mut mark_ids = Vec::new();
        let mut mark_values = Vec::new();
        let mut spend_indexes = Vec::new();
        let mut spend_ids = Vec::new();
        let mut spend_starts = Vec::new();

        for (index, cached) in selected.iter().enumerate() {
            let budget = &cached.stated.budget;
            let window = budget.window_at(self.now);
            if window.is_none() {
                unanchored.push(budget.definition.id.as_str());
            }
            match &budget.definition.meters {
                BudgetMeters::Microdollars(_) => {
                    mark_ids.push(budget.definition.id.as_str());
                    mark_values.push(cached.due_marks);
                }
                BudgetMeters::Units(meter) => {
                    if let Some(window) = window {
                        let schedule = snapshot.schedules.get(meter);
                        let periods = schedule.map(|s| s.periods(window));
                        if let Some(periods) = &periods
                            && periods.iter().any(|period| {
                                !period.spans(window)
                                    || period.price.is_some_and(|price| price.tiers.is_some())
                            })
                        {
                            return Ok(FastBudgets::Fallback);
                        }
                    }
                }
            }
            if let Some(window) = window {
                spend_indexes.push(index);
                spend_ids.push(budget.definition.id.as_str());
                spend_starts.push(window.start);
            }
            windows.push(window);
        }

        let row = sqlx::query!(
            r#"WITH current AS (
                 SELECT 1 FROM tenants WHERE id = $1 AND last_change = $2
               ), caller AS (
                 SELECT 1 FROM api_keys WHERE tenant_id = $1 AND hash = $3
               ), anchored_ok AS (
                 SELECT NOT EXISTS (
                   SELECT 1 FROM budgets
                   WHERE tenant_id = $1 AND id = ANY($4::text[]) AND first_charged_at IS NOT NULL
                 ) AS ok
               ), marks_ok AS (
                 SELECT NOT EXISTS (
                   SELECT 1
                   FROM unnest($5::text[], $6::bigint[]) AS m (budget_id, due_marks)
                   JOIN budgets b ON b.tenant_id = $1 AND b.id = m.budget_id
                   WHERE b.due_marks <> m.due_marks
                 ) AS ok
               ), windows AS (
                 SELECT w.*
                 FROM current, caller, anchored_ok, marks_ok,
                      unnest($7::text[], $8::bigint[]) WITH ORDINALITY
                        AS w (budget_id, window_start, ord)
                 WHERE anchored_ok.ok AND marks_ok.ok
               ), shown AS (
                 SELECT w.ord, top.split, top.quantity
                 FROM windows w
                 CROSS JOIN LATERAL (
                   SELECT t.split, t.quantity,
                          row_number() OVER (ORDER BY t.quantity DESC, t.split) AS place
                   FROM (
                     SELECT s.split, s.quantity FROM spend s
                     WHERE s.tenant_id = $1 AND s.budget_id = w.budget_id
                       AND s.window_start = w.window_start
                     ORDER BY s.quantity DESC, s.split
                     LIMIT $9
                   ) t
                 ) top
                 ORDER BY top.place, w.ord
                 LIMIT $9
               ), spent AS (
                 SELECT ord, json_agg(json_build_object(
                          'split', split, 'quantity', quantity::text
                        )) AS spent
                 FROM shown GROUP BY ord
               ), counted AS (
                 SELECT w.ord, c.splits, c.total, coalesce(spent.spent, '[]') AS spent
                 FROM windows w
                 CROSS JOIN LATERAL (
                   SELECT count(*) AS splits, coalesce(sum(s.quantity), 0)::text AS total
                   FROM spend s
                   WHERE s.tenant_id = $1 AND s.budget_id = w.budget_id
                     AND s.window_start = w.window_start
                 ) c
                 LEFT JOIN spent ON spent.ord = w.ord
               )
               SELECT EXISTS (SELECT 1 FROM current) AS "current!",
                      EXISTS (SELECT 1 FROM caller) AS "caller!",
                      (SELECT ok FROM anchored_ok) AS "anchored_ok!",
                      (SELECT ok FROM marks_ok) AS "marks_ok!",
                      coalesce((SELECT json_agg(json_build_object(
                        'window', ord, 'splits', splits, 'total', total, 'spent', spent
                      )) FROM counted), '[]') AS "windows!: Json<Vec<FastWindowRow>>""#,
            self.tenant.as_str(),
            snapshot.last_change,
            key.as_str(),
            &unanchored as &[&str],
            &mark_ids as &[&str],
            &mark_values,
            &spend_ids as &[&str],
            &spend_starts,
            room_for(&spend_ids),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading budgets' spend",
        })?;

        if !row.caller {
            return Ok(FastBudgets::Unauthenticated);
        }
        if !row.current || !row.anchored_ok || !row.marks_ok {
            return Ok(FastBudgets::Stale);
        }

        let mut spend = std::iter::repeat_with(WindowSpend::default)
            .take(selected.len())
            .collect::<Vec<_>>();
        for row in row.windows.0 {
            let index = bound_index(row.window, &spend_indexes)?;
            spend[index] = WindowSpend::decode(row.splits, &row.total, row.spent)?;
        }

        let states = selected
            .iter()
            .zip(windows)
            .zip(spend)
            .map(|((cached, window), spend)| {
                let definition = &cached.stated.budget.definition;
                match &definition.meters {
                    BudgetMeters::Microdollars(_) => state_of(
                        &cached.stated,
                        window,
                        Some(definition.limit.get()),
                        spend,
                        |_, spent| Priced::microdollars(spent),
                    ),
                    BudgetMeters::Units(meter) => {
                        let schedule = snapshot.schedules.get(meter);
                        let price_at = |at| schedule.and_then(|schedule| schedule.price_at(at));
                        let price = window.and_then(|window| price_at(window.start));
                        state_of(
                            &cached.stated,
                            window,
                            limit_microdollars(definition.limit, price_at(self.now.get())),
                            spend,
                            |_, spent| Priced::whole_window(spent, price),
                        )
                    }
                }
            })
            .collect();
        Ok(FastBudgets::Hit(states))
    }

    /// Every budget's state, by id (§5.12).
    pub async fn budgets(&mut self, _grant: &Grant<Read>) -> Result<Vec<BudgetState>, LedgerError> {
        let budgets = self.stated_budgets().await?;
        self.states(&budgets).await
    }

    /// One budget's state (§5.13).
    pub async fn budget(
        &mut self,
        _grant: &Grant<Read>,
        id: &BudgetId,
    ) -> Result<Result<BudgetState, BudgetError>, LedgerError> {
        match self.budget_row(id).await? {
            Some(budget) => Ok(Ok(self.state(&budget).await?)),
            None => Ok(Err(BudgetError::BudgetNotFound(BudgetNotFound {
                id: id.clone(),
            }))),
        }
    }

    /// Changes a budget's limit, from the next reservation on (§5.14). Answers its state.
    /// Reservations granted before keep their charges, and setting the limit it has changes and
    /// records nothing. It holds the budget's row from this statement to the commit, as a
    /// non-key update, which a reservation waits on only when it is the budget's first, and
    /// anchors it; one already past reading the limit is judged by the old one.
    pub async fn set_budget_limit(
        &mut self,
        grant: &Grant<Define>,
        id: &BudgetId,
        limit: Quantity,
    ) -> Result<Result<BudgetState, SetBudgetLimitError>, LedgerError> {
        let row = sqlx::query!(
            r#"WITH old AS (
                 SELECT limit_quantity FROM budgets WHERE tenant_id = $1 AND id = $2
                 FOR NO KEY UPDATE
               ), changed AS (
                 UPDATE budgets b SET limit_quantity = $3 FROM old
                 WHERE b.tenant_id = $1 AND b.id = $2 AND old.limit_quantity <> $3
               )
               SELECT (SELECT limit_quantity FROM old) AS before"#,
            self.tenant.as_str(),
            id.as_str(),
            limit.as_i64(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "changing a budget's limit",
        })?;
        let Some(before) = row.before else {
            return Ok(Err(SetBudgetLimitError::BudgetNotFound(BudgetNotFound {
                id: id.clone(),
            })));
        };
        let before = Quantity::try_from(before).map_err(invalid("a budget's limit"))?;
        let Some(budget) = self.budget_row(id).await? else {
            return MissingRowSnafu {
                what: "budget whose limit changed",
            }
            .fail();
        };
        if before != limit {
            self.record(
                grant,
                Change::LimitChanged {
                    budget: id.clone(),
                    before,
                    after: limit,
                    unit: budget.budget.definition.meters.unit(),
                },
            );
        }
        Ok(Ok(self.state(&budget).await?))
    }

    /// Freezes a budget, so it refuses every reservation it counts, whatever its spend; archives
    /// it, out of effect, so it counts and refuses nothing; or makes it active again. Answers its
    /// state. Its definition never changes. Archiving stops any count of the spend already in its
    /// window still under way, and an archived budget made active again counts from its next
    /// reservation: what was reserved while it was archived, or before, stays uncounted, and it
    /// may not have the name of another budget in effect. Setting the status it has changes and
    /// records nothing. It holds the row as a limit change does.
    pub async fn set_budget_status(
        &mut self,
        grant: &Grant<Define>,
        id: &BudgetId,
        status: BudgetStatus,
    ) -> Result<Result<BudgetState, SetBudgetStatusError>, LedgerError> {
        // An archived budget put back in effect may not have the name of another in effect.
        let row = sqlx::query!(
            r#"WITH old AS (
                 SELECT status, name, name_key FROM budgets WHERE tenant_id = $1 AND id = $2
                 FOR NO KEY UPDATE
               ), holder AS (
                 SELECT b.id, b.name FROM budgets b, old
                 WHERE old.status = 'archived' AND $3 <> 'archived'
                   AND b.tenant_id = $1 AND b.name_key = old.name_key
                   AND b.status <> 'archived' AND b.id <> $2
               ), changed AS (
                 UPDATE budgets b
                 SET status = $3, backfill_allowed = b.backfill_allowed AND $3 <> 'archived'
                 FROM old
                 WHERE b.tenant_id = $1 AND b.id = $2 AND old.status <> $3
                   AND NOT EXISTS (SELECT 1 FROM holder)
               )
               SELECT (SELECT status FROM old) AS before,
                      (SELECT id FROM holder LIMIT 1) AS holder,
                      (SELECT name FROM holder LIMIT 1) AS holder_name"#,
            self.tenant.as_str(),
            id.as_str(),
            status.as_str(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "changing a budget's status",
        })?;
        let Some(before) = row.before else {
            return Ok(Err(SetBudgetStatusError::BudgetNotFound(BudgetNotFound {
                id: id.clone(),
            })));
        };
        if let (Some(holder), Some(name)) = (row.holder, row.holder_name) {
            return Ok(Err(SetBudgetStatusError::BudgetNameTaken(
                BudgetNameTaken {
                    name: BudgetName::parse(&name).map_err(invalid("a budget's name"))?,
                    budget: BudgetId::parse(&holder).map_err(invalid("a budget's id"))?,
                },
            )));
        }
        let before = BudgetStatus::parse(&before).ok_or_else(|| LedgerError::InvalidRow {
            what: "a budget's status",
            message: format!("{before:?} is not a budget status"),
        })?;
        let Some(budget) = self.budget_row(id).await? else {
            return MissingRowSnafu {
                what: "budget whose status changed",
            }
            .fail();
        };
        if before != status {
            self.record(
                grant,
                Change::BudgetStatusChanged {
                    budget: id.clone(),
                    before,
                    after: status,
                },
            );
        }
        Ok(Ok(self.state(&budget).await?))
    }

    /// Renames a budget. Answers its state. A budget in effect may not take the name of another
    /// in effect, ignoring case; an archived one may, and is then held to it if it is put back in
    /// effect. Renaming it to the name it has changes and records nothing; to the same name in
    /// another case changes and records it. It holds the row as a limit change does. Two renames
    /// racing to one name end in the index's refusal of the second, as a 500.
    pub async fn rename_budget(
        &mut self,
        grant: &Grant<Define>,
        id: &BudgetId,
        name: &BudgetName,
    ) -> Result<Result<BudgetState, RenameBudgetError>, LedgerError> {
        let row = sqlx::query!(
            r#"WITH old AS (
                 SELECT name, status FROM budgets WHERE tenant_id = $1 AND id = $2
                 FOR NO KEY UPDATE
               ), holder AS (
                 SELECT b.id, b.name FROM budgets b, old
                 WHERE old.status <> 'archived'
                   AND b.tenant_id = $1 AND b.name_key = $4
                   AND b.status <> 'archived' AND b.id <> $2
               ), changed AS (
                 UPDATE budgets b SET name = $3, name_key = $4
                 FROM old
                 WHERE b.tenant_id = $1 AND b.id = $2 AND old.name <> $3
                   AND NOT EXISTS (SELECT 1 FROM holder)
               )
               SELECT (SELECT name FROM old) AS before, (SELECT id FROM holder LIMIT 1) AS holder,
                      (SELECT name FROM holder LIMIT 1) AS holder_name"#,
            self.tenant.as_str(),
            id.as_str(),
            name.as_str(),
            name.key(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "renaming a budget",
        })?;
        let Some(before) = row.before else {
            return Ok(Err(RenameBudgetError::BudgetNotFound(BudgetNotFound {
                id: id.clone(),
            })));
        };
        if let (Some(holder), Some(taken)) = (row.holder, row.holder_name) {
            return Ok(Err(RenameBudgetError::BudgetNameTaken(BudgetNameTaken {
                name: BudgetName::parse(&taken).map_err(invalid("a budget's name"))?,
                budget: BudgetId::parse(&holder).map_err(invalid("a budget's id"))?,
            })));
        }
        let before = BudgetName::parse(&before).map_err(invalid("a budget's name"))?;
        let Some(budget) = self.budget_row(id).await? else {
            return MissingRowSnafu {
                what: "budget just renamed",
            }
            .fail();
        };
        if before != *name {
            self.record(
                grant,
                Change::BudgetRenamed {
                    budget: id.clone(),
                    before,
                    after: name.clone(),
                },
            );
        }
        Ok(Ok(self.state(&budget).await?))
    }

    /// Replaces a budget's alerts. Answers its state. A budget whose windows are shorter than a
    /// day may have none, and setting the alerts it has changes and records nothing. It holds the
    /// budget's row from its first statement to the commit, as a limit change does, so two
    /// changes of its alerts take turns and each records what it found.
    pub async fn set_budget_alerts(
        &mut self,
        grant: &Grant<Define>,
        id: &BudgetId,
        alerts: &AlertSet,
    ) -> Result<Result<BudgetState, SetBudgetAlertsError>, LedgerError> {
        let row = sqlx::query_as!(
            StateRow,
            r#"SELECT b.id, b.name, b.meter_id,
                      CASE WHEN b.meter_id IS NULL
                        THEN ARRAY(SELECT bm.meter_id FROM budget_meters bm
                                   WHERE bm.tenant_id = b.tenant_id AND bm.budget_id = b.id
                                   ORDER BY bm.meter_id)
                        ELSE ARRAY[b.meter_id]
                      END AS "meters!",
                      b.limit_quantity, b.app_id, b.environment, b.labels, b.split_by,
                      b.window_length, b.anchor, b.first_charged_at, b.status,
                      coalesce((SELECT jsonb_agg(jsonb_build_object('kind', a.kind,
                                                                    'percent', a.percent))
                                FROM budget_alerts a
                                WHERE a.tenant_id = b.tenant_id AND a.budget_id = b.id),
                               '[]') AS "alerts!"
               FROM budgets b WHERE b.tenant_id = $1 AND b.id = $2
               FOR NO KEY UPDATE OF b"#,
            self.tenant.as_str(),
            id.as_str(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "finding a budget to change its alerts",
        })?;
        let Some(row) = row else {
            return Ok(Err(SetBudgetAlertsError::BudgetNotFound(BudgetNotFound {
                id: id.clone(),
            })));
        };
        let mut stated = row.decode()?;
        if !alerts.is_empty() && !allows_alerts(stated.budget.definition.window.length) {
            return Ok(Err(SetBudgetAlertsError::AlertsNeedDailyWindows(
                AlertsNeedDailyWindows { budget: id.clone() },
            )));
        }
        if stated.alerts != *alerts {
            let (kinds, percents) = alert_columns(alerts);
            // The ones it keeps stay as they are, and only the ones it drops are deleted, so no
            // row is deleted and inserted again in one statement.
            sqlx::query!(
                r#"WITH gone AS (
                     DELETE FROM budget_alerts
                     WHERE tenant_id = $1 AND budget_id = $2
                       AND (kind, percent) NOT IN (
                         SELECT * FROM unnest($3::text[], $4::integer[])
                       )
                   )
                   INSERT INTO budget_alerts (tenant_id, budget_id, kind, percent)
                   SELECT $1, $2, a.kind, a.percent
                   FROM unnest($3::text[], $4::integer[]) AS a (kind, percent)
                   ON CONFLICT DO NOTHING"#,
                self.tenant.as_str(),
                id.as_str(),
                &kinds as &[&str],
                &percents,
            )
            .execute(&mut *self.conn)
            .await
            .context(QuerySnafu {
                doing: "changing a budget's alerts",
            })?;
            self.record(
                grant,
                Change::BudgetAlertsChanged {
                    budget: id.clone(),
                    before: std::mem::replace(&mut stated.alerts, alerts.clone()),
                    after: alerts.clone(),
                },
            );
        }
        Ok(Ok(self.state(&stated).await?))
    }

    /// The budgets that count the app's reservations, by id.
    pub(super) async fn budgets_of_app(&mut self, app: &AppId) -> Result<Vec<Budget>, LedgerError> {
        let rows = sqlx::query_as!(
            BudgetRow,
            r#"SELECT b.id, b.name, b.meter_id,
                      CASE WHEN b.meter_id IS NULL
                        THEN ARRAY(SELECT bm.meter_id FROM budget_meters bm
                                   WHERE bm.tenant_id = b.tenant_id AND bm.budget_id = b.id
                                   ORDER BY bm.meter_id)
                        ELSE ARRAY[b.meter_id]
                      END AS "meters!",
                      b.limit_quantity, b.app_id, b.environment, b.labels, b.split_by,
                      b.window_length, b.anchor, b.first_charged_at, b.status
               FROM budgets b WHERE b.tenant_id = $1 AND b.app_id = $2 ORDER BY b.id"#,
            self.tenant.as_str(),
            app.as_str(),
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "finding an app's budgets",
        })?;
        rows.into_iter().map(BudgetRow::decode).collect()
    }

    /// The budgets that count the meter, by id: in units on it, and in micro-dollars over it.
    pub(super) async fn budgets_of_meter(
        &mut self,
        meter: &MeterId,
    ) -> Result<Vec<Budget>, LedgerError> {
        let rows = sqlx::query_as!(
            BudgetRow,
            r#"SELECT b.id, b.name, b.meter_id,
                      CASE WHEN b.meter_id IS NULL
                        THEN ARRAY(SELECT bm.meter_id FROM budget_meters bm
                                   WHERE bm.tenant_id = b.tenant_id AND bm.budget_id = b.id
                                   ORDER BY bm.meter_id)
                        ELSE ARRAY[b.meter_id]
                      END AS "meters!",
                      b.limit_quantity, b.app_id, b.environment, b.labels, b.split_by,
                      b.window_length, b.anchor, b.first_charged_at, b.status
               FROM budgets b
               WHERE b.tenant_id = $1 AND (
                 b.meter_id = $2
                 OR b.id IN (SELECT budget_id FROM budget_meters
                             WHERE tenant_id = $1 AND meter_id = $2)
               )
               ORDER BY b.id"#,
            self.tenant.as_str(),
            meter.as_str(),
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "finding a meter's budgets",
        })?;
        rows.into_iter().map(BudgetRow::decode).collect()
    }

    /// Removes budgets and their spend, keeping the reservations they counted, as the meter or
    /// app they count is removed (a budget on its own is archived, never removed), recording
    /// each removal in id order. Only budgets [`Ledger::delete_budgets`] removes are recorded,
    /// with the limit they had then, so a budget another call removed meanwhile isn't recorded
    /// twice.
    pub(super) async fn remove_budgets(
        &mut self,
        grant: &Grant<Define>,
        budgets: Vec<Budget>,
    ) -> Result<(), LedgerError> {
        if budgets.is_empty() {
            return Ok(());
        }
        let ids = budgets
            .iter()
            .map(|budget| budget.definition.id.as_str())
            .collect::<Vec<_>>();
        let deleted = self.delete_budgets(&ids).await?;
        for mut budget in budgets {
            let Some((_, limit)) = deleted
                .budgets
                .iter()
                .find(|(id, _)| id == budget.definition.id.as_str())
            else {
                continue;
            };
            budget.definition.limit =
                Quantity::try_from(*limit).map_err(invalid("a budget's limit"))?;
            self.record(
                grant,
                Change::BudgetRemoved {
                    budget: budget.definition,
                },
            );
        }
        Ok(())
    }

    /// Deletes budgets, with their meters, charges, and spend, and answers each one it deleted,
    /// by id, with the limit it had then, and how many charges and spend rows went with them. Two
    /// statements, taking their locks in the order every
    /// writer shares: the budgets' meters, then the budgets themselves, each in id order. A
    /// charge a reservation or pass wrote meanwhile makes it fail on its foreign key: the tenant
    /// changed. Records nothing: removing a meter or app records what it removes, and purging a
    /// tenant records nothing at all.
    pub(super) async fn delete_budgets(
        &mut self,
        ids: &[&str],
    ) -> Result<DeletedBudgets, LedgerError> {
        sqlx::query!(
            r#"WITH locked AS (
                 SELECT budget_id, meter_id FROM budget_meters
                 WHERE tenant_id = $1 AND budget_id = ANY($2)
                 ORDER BY budget_id COLLATE "C", meter_id COLLATE "C"
                 FOR UPDATE
               )
               DELETE FROM budget_meters bm USING locked l
               WHERE bm.tenant_id = $1 AND bm.budget_id = l.budget_id AND bm.meter_id = l.meter_id"#,
            self.tenant.as_str(),
            ids as &[&str],
        )
        .execute(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "removing budgets' meters",
        })?;
        // A budget's meters, app, and the rest of its definition never change; only its limit
        // can, so the removal answers the limit it removed.
        let row = sqlx::query!(
            r#"WITH locked AS (
                 SELECT id FROM budgets WHERE tenant_id = $1 AND id = ANY($2)
                 ORDER BY id COLLATE "C"
                 FOR UPDATE
               ), charges_gone AS (
                 DELETE FROM charges c USING locked l
                 WHERE c.tenant_id = $1 AND c.budget_id = l.id
                 RETURNING 1
               ), spend_gone AS (
                 DELETE FROM spend s USING locked l
                 WHERE s.tenant_id = $1 AND s.budget_id = l.id
                 RETURNING 1
               ), gone AS (
                 DELETE FROM budgets b USING locked l
                 WHERE b.tenant_id = $1 AND b.id = l.id
                 RETURNING b.id, b.limit_quantity
               )
               SELECT ARRAY(SELECT id FROM gone ORDER BY id) AS "ids!",
                      ARRAY(SELECT limit_quantity FROM gone ORDER BY id) AS "limits!",
                      (SELECT count(*) FROM charges_gone) AS "charges!",
                      (SELECT count(*) FROM spend_gone) AS "spend_rows!""#,
            self.tenant.as_str(),
            ids as &[&str],
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "removing budgets",
        })?;
        Ok(DeletedBudgets {
            budgets: row.ids.into_iter().zip(row.limits).collect(),
            charges: row.charges.unsigned_abs(),
            spend_rows: row.spend_rows.unsigned_abs(),
        })
    }

    /// The tenant's budget with this id, with its alerts, if it has one.
    pub(super) async fn budget_row(
        &mut self,
        id: &BudgetId,
    ) -> Result<Option<Stated>, LedgerError> {
        let row = sqlx::query_as!(
            StateRow,
            r#"SELECT b.id, b.name, b.meter_id,
                      CASE WHEN b.meter_id IS NULL
                        THEN ARRAY(SELECT bm.meter_id FROM budget_meters bm
                                   WHERE bm.tenant_id = b.tenant_id AND bm.budget_id = b.id
                                   ORDER BY bm.meter_id)
                        ELSE ARRAY[b.meter_id]
                      END AS "meters!",
                      b.limit_quantity, b.app_id, b.environment, b.labels, b.split_by,
                      b.window_length, b.anchor, b.first_charged_at, b.status,
                      coalesce((SELECT jsonb_agg(jsonb_build_object('kind', a.kind,
                                                                    'percent', a.percent))
                                FROM budget_alerts a
                                WHERE a.tenant_id = b.tenant_id AND a.budget_id = b.id),
                               '[]') AS "alerts!"
               FROM budgets b WHERE b.tenant_id = $1 AND b.id = $2"#,
            self.tenant.as_str(),
            id.as_str(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "finding a budget",
        })?;
        row.map(StateRow::decode).transpose()
    }

    /// The tenant's budget in effect (not archived) with this name, ignoring case, with its
    /// alerts, if it has one.
    pub(super) async fn budget_named(
        &mut self,
        name: &BudgetName,
    ) -> Result<Option<Stated>, LedgerError> {
        let row = sqlx::query_as!(
            StateRow,
            r#"SELECT b.id, b.name, b.meter_id,
                      CASE WHEN b.meter_id IS NULL
                        THEN ARRAY(SELECT bm.meter_id FROM budget_meters bm
                                   WHERE bm.tenant_id = b.tenant_id AND bm.budget_id = b.id
                                   ORDER BY bm.meter_id)
                        ELSE ARRAY[b.meter_id]
                      END AS "meters!",
                      b.limit_quantity, b.app_id, b.environment, b.labels, b.split_by,
                      b.window_length, b.anchor, b.first_charged_at, b.status,
                      coalesce((SELECT jsonb_agg(jsonb_build_object('kind', a.kind,
                                                                    'percent', a.percent))
                                FROM budget_alerts a
                                WHERE a.tenant_id = b.tenant_id AND a.budget_id = b.id),
                               '[]') AS "alerts!"
               FROM budgets b
               WHERE b.tenant_id = $1 AND b.name_key = $2 AND b.status <> 'archived'"#,
            self.tenant.as_str(),
            name.key(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "finding a budget by its name",
        })?;
        row.map(StateRow::decode).transpose()
    }

    /// Every budget, archived ones too, by id, with its alerts.
    async fn stated_budgets(&mut self) -> Result<Vec<Stated>, LedgerError> {
        let rows = sqlx::query_as!(
            StateRow,
            r#"SELECT b.id, b.name, b.meter_id,
                      CASE WHEN b.meter_id IS NULL
                        THEN ARRAY(SELECT bm.meter_id FROM budget_meters bm
                                   WHERE bm.tenant_id = b.tenant_id AND bm.budget_id = b.id
                                   ORDER BY bm.meter_id)
                        ELSE ARRAY[b.meter_id]
                      END AS "meters!",
                      b.limit_quantity, b.app_id, b.environment, b.labels, b.split_by,
                      b.window_length, b.anchor, b.first_charged_at, b.status,
                      coalesce((SELECT jsonb_agg(jsonb_build_object('kind', a.kind,
                                                                    'percent', a.percent))
                                FROM budget_alerts a
                                WHERE a.tenant_id = b.tenant_id AND a.budget_id = b.id),
                               '[]') AS "alerts!"
               FROM budgets b WHERE b.tenant_id = $1 ORDER BY b.id"#,
            self.tenant.as_str(),
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "listing budgets",
        })?;
        rows.into_iter().map(StateRow::decode).collect()
    }

    /// What defining a budget checks before it writes, in one read: which of its meters the
    /// tenant has, the app it names, if any, and every price of its meters, by meter, then start.
    async fn definition_facts(
        &mut self,
        definition: &BudgetDefinition,
    ) -> Result<DefinitionFacts, LedgerError> {
        let meters = definition
            .meters
            .ids()
            .iter()
            .map(MeterId::as_str)
            .collect::<Vec<_>>();
        // An aggregate with no `GROUP BY` always makes one row, so a budget whose meters have no
        // price, or don't exist, still reads its facts.
        let row = sqlx::query!(
            r#"SELECT
                 ARRAY(SELECT id FROM meters WHERE tenant_id = $1 AND id = ANY($2::text[])
                       ORDER BY id) AS "known!",
                 ($3::text IS NULL
                  OR EXISTS (SELECT 1 FROM apps WHERE tenant_id = $1 AND id = $3)) AS "app_known!",
                 coalesce(p.meters, '{}') AS "price_meters!",
                 coalesce(p.starts, '{}') AS "price_starts!",
                 coalesce(p.microdollars, '{}') AS "price_microdollars!",
                 coalesce(p.units, '{}') AS "price_units!",
                 coalesce(p.listed, '{}') AS "price_listed!"
               FROM (
                 SELECT array_agg(meter_id ORDER BY meter_id, starts_at) AS meters,
                        array_agg(starts_at ORDER BY meter_id, starts_at) AS starts,
                        array_agg(microdollars ORDER BY meter_id, starts_at) AS microdollars,
                        array_agg(units ORDER BY meter_id, starts_at) AS units,
                        array_agg(listed ORDER BY meter_id, starts_at) AS listed
                 FROM tenant_prices WHERE tenant_id = $1 AND meter_id = ANY($2::text[])
               ) p"#,
            self.tenant.as_str(),
            &meters as &[&str],
            definition.app.as_ref().map(AppId::as_str),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "finding a new budget's meters, app, and prices",
        })?;
        let rows = row
            .price_meters
            .into_iter()
            .zip(row.price_starts)
            .zip(row.price_microdollars)
            .zip(row.price_units)
            .zip(row.price_listed)
            // Defining a budget asks only whether each meter has a price, now and first, and
            // whether its first is a list price, so the read leaves the prices' tiers out.
            .map(
                |((((meter_id, starts_at), microdollars), units), listed)| PriceRow {
                    meter_id,
                    starts_at,
                    microdollars,
                    units,
                    listed,
                    tier_meters: None,
                    tier_from: None,
                    tier_microdollars: None,
                    tier_units: None,
                },
            );
        Ok(DefinitionFacts {
            known: row.known,
            app_known: row.app_known,
            prices: Prices::new(rows),
        })
    }

    /// One budget's state, as [`Self::states`] works it out.
    async fn state(&mut self, budget: &Stated) -> Result<BudgetState, LedgerError> {
        match self.states(std::slice::from_ref(budget)).await?.pop() {
            Some(state) => Ok(state),
            None => MissingRowSnafu {
                what: "state of the budget asked for",
            }
            .fail(),
        }
    }

    /// Each budget's state, in the order given: its current window and its spend there (§3.1), of
    /// the splits that spent the most ([`MAX_SPLITS`]) and of all of them together, for a budget
    /// in units each reservation priced at its meter's price when it was made, for one in
    /// micro-dollars as kept, since each line was priced when it was charged.
    ///
    /// However many budgets there are, it reads in at most three statements: the prices of the
    /// meters the budgets in units count, if there are any; the spend in every anchored budget's
    /// window; and, if the price of any budget in units changes inside its window, the spend in
    /// each part of every such window. Each budget's state is then worked out from those as it
    /// would be alone.
    async fn states(&mut self, stated: &[Stated]) -> Result<Vec<BudgetState>, LedgerError> {
        let budgets = &stated
            .iter()
            .map(|stated| &stated.budget)
            .collect::<Vec<_>>();
        let schedules = self.units_schedules(budgets).await?;
        let windows = budgets
            .iter()
            .map(|budget| budget.window_at(self.now))
            .collect::<Vec<_>>();
        let spend = self.spend_in(budgets, &windows).await?;
        // Each budget in units with a window, cut where its meter's price changes. A part that
        // spans the whole window holds all of its spend, unless its price has tiers; otherwise
        // the window is read part by part, each summing the reservations made in it by the step
        // of its price's tiers they reached.
        let periods = schedules
            .iter()
            .zip(&windows)
            .map(|(schedule, window)| match (schedule, window) {
                (Some(schedule), Some(window)) => schedule.periods(*window),
                _ => Vec::new(),
            })
            .collect::<Vec<_>>();
        let mut between = self
            .cost_between(budgets, &windows, &periods, &spend)
            .await?;

        Ok(stated
            .iter()
            .zip(windows)
            .zip(spend)
            .enumerate()
            .map(|(index, ((stated, window), spend))| {
                let limit = stated.budget.definition.limit;
                let Some(schedule) = &schedules[index] else {
                    return state_of(stated, window, Some(limit.get()), spend, |_, spent| {
                        Priced::microdollars(spent)
                    });
                };
                let limit = limit_microdollars(limit, schedule.price_at(self.now.get()));
                if let Some(cost) = between.remove(&index) {
                    state_of(stated, window, limit, spend, |split, _| match split {
                        Some(split) => cost.splits.get(split).copied().unwrap_or_default(),
                        None => cost.total,
                    })
                } else {
                    let price = window.and_then(|window| schedule.price_at(window.start));
                    state_of(stated, window, limit, spend, |_, spent| {
                        Priced::whole_window(spent, price)
                    })
                }
            })
            .collect())
    }

    /// By each budget's index, the schedule of its meter for a budget in units, which prices its
    /// spend, and `None` for one in micro-dollars, whose spend was priced as it was charged; from
    /// one read of the prices of every meter a budget in units counts, and none if there is none.
    /// Each meter's prices are decoded the first time a budget counts it, so a price row that
    /// breaks a value rule fails only a call that reads a budget in units on its meter.
    async fn units_schedules(
        &mut self,
        budgets: &[&Budget],
    ) -> Result<Vec<Option<Schedule>>, LedgerError> {
        let meters = budgets
            .iter()
            .filter_map(|budget| match &budget.definition.meters {
                BudgetMeters::Units(meter) => Some(meter.as_str()),
                BudgetMeters::Microdollars(_) => None,
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        if meters.is_empty() {
            return Ok(vec![None; budgets.len()]);
        }
        let rows = sqlx::query_as!(
            PriceRow,
            r#"SELECT meter_id AS "meter_id!", starts_at AS "starts_at!",
                      microdollars AS "microdollars!", units AS "units!", listed AS "listed!",
                      tier_meters, tier_from, tier_microdollars, tier_units
               FROM tenant_prices
               WHERE tenant_id = $1 AND meter_id = ANY($2::text[]) ORDER BY meter_id, starts_at"#,
            self.tenant.as_str(),
            &meters as &[&str],
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading budgets' meters' prices",
        })?;
        let mut prices = Prices::new(rows);
        budgets
            .iter()
            .map(|budget| match &budget.definition.meters {
                BudgetMeters::Units(meter) => Ok(Some(prices.schedule(meter)?.clone())),
                BudgetMeters::Microdollars(_) => Ok(None),
            })
            .collect()
    }

    /// The spend in each budget's window, as kept, by the budget's index, from one read of every
    /// window (none for a budget without one, and no read if no budget has one). Of the splits, it
    /// answers those with the highest places in their windows, by spend, as many as an answer has
    /// room for ([`room_for`]). Postgres reads all of a window's splits, to count them and find the
    /// ones that spent the most, but keeps and answers only those. No index is in order of spend:
    /// it would have to change with every reservation (DESIGN.md, "Concurrency").
    async fn spend_in(
        &mut self,
        budgets: &[&Budget],
        windows: &[Option<Window>],
    ) -> Result<Vec<WindowSpend>, LedgerError> {
        let mut spend = std::iter::repeat_with(WindowSpend::default)
            .take(budgets.len())
            .collect::<Vec<_>>();
        // The index of each budget with a window, in the order they are bound.
        let mut indexes = Vec::new();
        let mut ids = Vec::new();
        let mut starts = Vec::new();
        for (index, (budget, window)) in budgets.iter().zip(windows).enumerate() {
            if let Some(window) = window {
                indexes.push(index);
                ids.push(budget.definition.id.as_str());
                starts.push(window.start);
            }
        }
        if indexes.is_empty() {
            return Ok(spend);
        }
        let rows = sqlx::query!(
            r#"WITH windows AS (
                 SELECT * FROM unnest($2::text[], $3::bigint[]) WITH ORDINALITY
                   AS w (budget_id, window_start, ord)
               ), shown AS (
                 SELECT w.ord, top.split, top.quantity
                 FROM windows w
                 CROSS JOIN LATERAL (
                   SELECT t.split, t.quantity,
                          row_number() OVER (ORDER BY t.quantity DESC, t.split) AS place
                   FROM (
                     SELECT s.split, s.quantity FROM spend s
                     WHERE s.tenant_id = $1 AND s.budget_id = w.budget_id
                       AND s.window_start = w.window_start
                     ORDER BY s.quantity DESC, s.split
                     LIMIT $4
                   ) t
                 ) top
                 ORDER BY top.place, w.ord
                 LIMIT $4
               ), spent AS (
                 SELECT ord, json_agg(json_build_object(
                          'split', split, 'quantity', quantity::text
                        )) AS spent
                 FROM shown GROUP BY ord
               )
               SELECT w.ord AS "window!", counted.splits AS "splits!", counted.total AS "total!",
                      coalesce(spent.spent, '[]') AS "spent!: Json<Vec<SpentRow>>"
               FROM windows w
               CROSS JOIN LATERAL (
                 SELECT count(*) AS splits, coalesce(sum(s.quantity), 0)::text AS total
                 FROM spend s
                 WHERE s.tenant_id = $1 AND s.budget_id = w.budget_id
                   AND s.window_start = w.window_start
               ) counted
               LEFT JOIN spent ON spent.ord = w.ord"#,
            self.tenant.as_str(),
            &ids as &[&str],
            &starts,
            room_for(&ids),
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading budgets' spend",
        })?;
        for row in rows {
            let index = bound_index(row.window, &indexes)?;
            spend[index] = WindowSpend::decode(row.splits, &row.total, row.spent.0)?;
        }
        Ok(spend)
    }

    /// What was spent in the windows of the budgets whose `periods` cut them or whose prices have
    /// tiers cost, by the budget's index: of each split in its `spend`, and of all of its splits
    /// together. From one read of every such window, and none if there is none, which sums only
    /// the reservations made in each part, by the step of the part's price's tiers each reached
    /// (0 for the ordinary rate). Each reservation falls in at most one of a window's parts,
    /// since they don't overlap. One timed before its window, which only a budget's first window
    /// holds (`Budget::window_at`), falls in the first part, and reaches the step of that part's
    /// price.
    async fn cost_between(
        &mut self,
        budgets: &[&Budget],
        windows: &[Option<Window>],
        periods: &[Vec<Period<'_>>],
        spend: &[WindowSpend],
    ) -> Result<BTreeMap<usize, PartsCost>, LedgerError> {
        // The parts of the windows cut, each by the budget's index and the part's price, in the
        // order they are bound.
        let mut cut = Vec::new();
        let (mut ids, mut window_starts) = (Vec::new(), Vec::new());
        let (mut starts, mut ends, mut tiered) = (Vec::new(), Vec::new(), Vec::new());
        // The splits shown, each with its budget's index, which the parts carry too.
        let (mut owners, mut shown_owners, mut shown) = (Vec::new(), Vec::new(), Vec::new());
        let mut costs = BTreeMap::new();
        for (index, ((budget, window), periods)) in
            budgets.iter().zip(windows).zip(periods).enumerate()
        {
            let Some(window) = window else { continue };
            let has_tiers =
                |period: &Period<'_>| period.price.is_some_and(|price| price.tiers.is_some());
            if periods
                .iter()
                .all(|period| period.spans(*window) && !has_tiers(period))
            {
                continue;
            }
            costs.insert(index, PartsCost::default());
            let owner = i64::try_from(index).map_err(invalid("a budget's index"))?;
            for period in periods {
                cut.push((index, period.price));
                ids.push(budget.definition.id.as_str());
                window_starts.push(window.start);
                starts.push(period.start);
                ends.push(period.end);
                tiered.push(has_tiers(period));
                owners.push(owner);
            }
            for split in spend[index].spent.keys() {
                shown_owners.push(owner);
                shown.push(Json(split));
            }
        }
        if cut.is_empty() {
            return Ok(costs);
        }
        // Each part's spend at each step, over every split, priced once all of it is added up.
        let mut totals: BTreeMap<(usize, usize), Total> = BTreeMap::new();
        // A part whose price has tiers reads each charge's step from its reservation's lines; a
        // part whose price has none skips that, as every charge there is at step 0. The splits the
        // state leaves out are summed together, with a null split. `IN` hashes the splits shown
        // once, whatever the planner's statistics say of a new budget's charges. Its rows are
        // priced as they arrive, so what it holds depends on the splits shown and the prices, not
        // on how many parts each split spent in.
        let mut rows = sqlx::query!(
            r#"SELECT p.part AS "part!", t.split AS "split?", s.step AS "step!",
                      sum(c.amount)::text AS "quantity!"
               FROM unnest($2::text[], $3::bigint[], $4::bigint[], $5::bigint[], $6::boolean[],
                           $7::bigint[])
                 WITH ORDINALITY
                 AS p (budget_id, window_start, start_at, end_at, tiered, owner, part)
               JOIN charges c
                 ON c.tenant_id = $1 AND c.budget_id = p.budget_id AND c.window_start = p.window_start
               JOIN reservations r
                 ON r.tenant_id = c.tenant_id AND r.id = c.reservation_id
                 AND greatest(r.reserved_at, c.window_start) >= p.start_at
                 AND greatest(r.reserved_at, c.window_start) < p.end_at
               CROSS JOIN LATERAL (
                 SELECT CASE WHEN (p.owner, c.split)
                               IN (SELECT * FROM unnest($8::bigint[], $9::jsonb[]))
                   THEN c.split END AS split
               ) t
               CROSS JOIN LATERAL (
                 SELECT CASE WHEN p.tiered
                   THEN price_step($1, c.reservation_id, c.meter_id,
                                   greatest(r.reserved_at, c.window_start))
                   ELSE 0 END AS step
               ) s
               GROUP BY p.part, t.split, s.step"#,
            self.tenant.as_str(),
            &ids as &[&str],
            &window_starts,
            &starts,
            &ends,
            &tiered,
            &owners,
            &shown_owners,
            &shown as _,
        )
        .fetch(&mut *self.conn);
        while let Some(row) = rows.try_next().await.context(QuerySnafu {
            doing: "reading budgets' spend by price",
        })? {
            // `WITH ORDINALITY` counts from 1.
            let (part, (index, price)) = usize::try_from(row.part - 1)
                .ok()
                .and_then(|part| Some((part, *cut.get(part)?)))
                .ok_or_else(|| LedgerError::InvalidRow {
                    what: "a price period",
                    message: format!("there is no part {}", row.part),
                })?;
            let step = usize::try_from(row.step).map_err(invalid("a step of a price's tiers"))?;
            let spent = total("a budget's spend by price", &row.quantity)?;
            *totals.entry((part, step)).or_default() += spent;
            if let Some(shown) = row.split {
                costs
                    .entry(index)
                    .or_default()
                    .splits
                    .entry(split(shown)?)
                    .or_default()
                    .add(spent, price, step);
            }
        }
        for ((part, step), spent) in totals {
            let (index, price) = cut[part];
            costs
                .entry(index)
                .or_default()
                .total
                .add(spent, price, step);
        }
        Ok(costs)
    }
}

/// How many splits an answer with these budgets' windows has room for: [`MAX_SPLITS`], or one each
/// if there are more budgets than that.
fn room_for(windows: &[&str]) -> i64 {
    i64::try_from(windows.len().max(MAX_SPLITS)).unwrap_or(i64::MAX)
}

/// The budget's index in `indexes` that a statement's `WITH ORDINALITY`, which counts from 1,
/// numbered `ord`.
fn bound_index(ord: i64, indexes: &[usize]) -> Result<usize, LedgerError> {
    usize::try_from(ord - 1)
        .ok()
        .and_then(|bound| indexes.get(bound).copied())
        .ok_or_else(|| LedgerError::InvalidRow {
            what: "a budget's spend row",
            message: format!("there is no budget {ord}"),
        })
}

/// A budget's state, from what was read of it. `cost_of` prices the spend it is given: a split's,
/// or, for no split, all of them together.
fn state_of(
    stated: &Stated,
    window: Option<Window>,
    limit_microdollars: Option<u64>,
    spend: WindowSpend,
    cost_of: impl Fn(Option<&Split>, Total) -> Priced,
) -> BudgetState {
    let budget = &stated.budget;
    let total = cost_of(None, spend.total);
    BudgetState {
        definition: budget.definition.clone(),
        status: budget.status,
        alerts: stated.alerts.clone(),
        window,
        anchor: budget.anchor,
        limit_microdollars,
        spend: spend
            .spent
            .into_iter()
            .map(|(split, quantity)| {
                let cost = cost_of(Some(&split), quantity);
                BudgetSpend {
                    split,
                    quantity: quantity.report(),
                    microdollars: cost.microdollars.report(),
                    unpriced: cost.unpriced.report(),
                }
            })
            .collect(),
        splits: spend.splits,
        total: BudgetTotal {
            quantity: spend.total.report(),
            microdollars: total.microdollars.report(),
            unpriced: total.unpriced.report(),
        },
    }
}

/// The answer to defining a budget the request names, by its id or, without one, by its name:
/// its id again, not new, if it counts what the request asks for and has the name the request
/// asks for, if any, ignoring case; else a conflict, by id, or, for a request by name, the name
/// taken. The stored definition has the current limit, so the original definition sent again
/// after a limit change is a conflict.
fn compare(existing: &Budget, new: &NewBudget) -> Result<(BudgetId, bool), DefineBudgetError> {
    let named = new
        .name
        .as_ref()
        .is_none_or(|name| name.key() == existing.definition.name.key());
    if named && existing.definition.same_settings(new) {
        return Ok((existing.definition.id.clone(), false));
    }
    Err(match (&new.id, &new.name) {
        (None, Some(_)) => DefineBudgetError::BudgetNameTaken(BudgetNameTaken {
            name: existing.definition.name.clone(),
            budget: existing.definition.id.clone(),
        }),
        _ => DefineBudgetError::BudgetConflict(BudgetConflict {
            id: existing.definition.id.clone(),
        }),
    })
}

/// A set of alerts as the columns the statements bind: each one's kind, and its percent.
fn alert_columns(alerts: &AlertSet) -> (Vec<&'static str>, Vec<i32>) {
    alerts
        .as_slice()
        .iter()
        .map(|alert| (alert.kind.as_str(), i32::from(alert.percent.get())))
        .unzip()
}

/// Meters' price schedules, by meter.
pub(crate) type Schedules = BTreeMap<MeterId, Schedule>;

/// The schedules price rows hold, by meter.
pub(super) fn schedules_of(rows: Vec<PriceRow>) -> Result<Schedules, LedgerError> {
    let mut prices: BTreeMap<MeterId, Vec<_>> = BTreeMap::new();
    for row in rows {
        let price = row.decode()?;
        prices.entry(price.meter.clone()).or_default().push(price);
    }
    Ok(prices
        .into_iter()
        .map(|(meter, prices)| (meter, Schedule::new(prices)))
        .collect())
}

/// Meters' prices as a call has read them: each meter's rows as stored, decoded into its
/// schedule the first time a budget prices the meter. So a price row that breaks a value rule
/// fails only a call that prices its meter, as when each meter's prices were read on their own.
#[derive(Default)]
pub(super) struct Prices {
    /// The rows of each meter not yet decoded, by meter id, each meter's by start.
    rows: BTreeMap<String, Vec<PriceRow>>,
    /// The list prices among them, by meter id and start.
    listed: BTreeSet<(String, i64)>,
    /// Each meter's schedule, once decoded.
    schedules: Schedules,
}

impl Prices {
    /// The prices `rows` hold, by meter, then start. A meter with no row has no price.
    pub(super) fn new(rows: impl IntoIterator<Item = PriceRow>) -> Self {
        let mut prices = Self::default();
        for row in rows {
            if row.listed {
                prices.listed.insert((row.meter_id.clone(), row.starts_at));
            }
            prices
                .rows
                .entry(row.meter_id.clone())
                .or_default()
                .push(row);
        }
        prices
    }

    /// Whether `price` is a list price rather than the tenant's own.
    fn is_listed(&self, price: &Price) -> bool {
        self.listed
            .contains(&(price.meter.as_str().to_owned(), price.starts_at.get()))
    }

    /// `meter`'s schedule, decoded from its rows the first time it is asked for.
    fn schedule(&mut self, meter: &MeterId) -> Result<&Schedule, LedgerError> {
        match self.schedules.entry(meter.clone()) {
            Entry::Occupied(schedule) => Ok(schedule.into_mut()),
            Entry::Vacant(entry) => {
                let prices = self
                    .rows
                    .remove(meter.as_str())
                    .unwrap_or_default()
                    .into_iter()
                    .map(PriceRow::decode)
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(entry.insert(Schedule::new(prices)))
            }
        }
    }
}

/// What defining a budget checks before it writes.
struct DefinitionFacts {
    /// The ids of the definition's meters that the tenant has.
    known: Vec<String>,
    /// Whether the tenant has the app the definition names, or it names none.
    app_known: bool,
    /// Every price of the definition's meters.
    prices: Prices,
}
