//! The one job: making a budget's charges agree with its reservation lines.
//!
//! A pass over a budget makes each charge in its current window what its line adds now (the
//! line's quantity, in units, or its cost at its meter's price when it was reserved, rounded up,
//! in micro-dollars), and, while the budget may still count the lines already in its window (a
//! budget defined with an anchor, until a pass has counted them all or it is archived), adds a
//! charge for each line in the window it doesn't yet charge. Each charge moves its spend row by
//! the difference in the same statement, so spend always equals its charges. For a budget in
//! micro-dollars, the pass first moves each of its meters' held price down to the meter's first.
//!
//! It is how a new budget counts the spend already in its window, how a price change reprices
//! the spend it covers, and how a charge a race left at its estimate is put right. Its work is
//! derived from the rows alone: there is no queue. A pass that loses a race with a removal ends
//! quietly, and leaves the budget as due as it was.
//!
//! The changing call runs a budget's first pass once it commits (defining it, or changing a price
//! it counts), and each replica's server claims a budget every few seconds and passes over it:
//! a budget a change marked due, once [`SETTLE_MS`] have passed since, and otherwise, as a daily
//! audit, the one passed longest ago, if that was more than a day ago. A pass reads its window a
//! page at a time, each page starting where the last ended, so it costs time in proportion to
//! its window's lines, read once.

use std::collections::{BTreeMap, HashMap};

use snafu::ResultExt;
use sqlx::PgPool;
use tidegate_domain::ids::{AppId, BudgetId, EnvironmentId, MeterId, TenantId};
use tidegate_domain::maps::Labels;
use tidegate_domain::model::{BudgetMeters, Window};
use tidegate_domain::num::Quantity;
use tidegate_domain::rules::prices::charged;
use tidegate_domain::rules::splits::split_of;
use tidegate_domain::rules::totals::Total;

use super::budgets::{Schedules, schedules_of};
use super::rows::{Budget, BudgetRow, PriceRow, invalid, json};
use super::{Ledger, LedgerError, QuerySnafu};
use crate::clock::Clock;

/// How many reservations, or charges, a pass reads at once.
const PAGE_ROWS: i64 = 2_000;

/// How long after a change marks a budget due the job waits to claim it, in milliseconds. A
/// reservation that read its prices before a price change committed can still write after it, in
/// a statement already under way, which the database's timeout (`DATABASE_TIMEOUT_MS`, 5 seconds
/// by default) bounds; a pass that read its lines before that write commits misses it. Twice the
/// default timeout lets every such reservation commit first, so the job's pass counts it and may
/// clear the mark. A deployment with a longer timeout can still have one commit later, which the
/// daily audit then counts. A budget's definition marks it too, though its fence leaves no
/// reservation in flight: its own pass clears the mark at once, and the wait keeps the job from
/// passing over the same window beside it.
pub const SETTLE_MS: i64 = 10_000;

/// How long a claim holds a due budget, in milliseconds: the job claims it again once this has
/// passed, unless its pass cleared the mark. So a pass that fails, or never finishes because its
/// replica stopped, is retried a minute later, and one budget that fails every time takes one
/// claim a minute, not every claim. A pass over the busiest window measured takes seconds; one
/// that took longer would only be joined by another replica's, and passes that overlap count
/// each line once.
pub const LEASE_MS: i64 = 60_000;

/// How long after its last claim the job's audit passes over a budget no change has marked due:
/// a day. The audit is the job's net, for what no mark covers (a pass the build before a deploy
/// cleared too early, a reservation that outlasted [`SETTLE_MS`]); a budget's marks do the rest.
pub const AUDIT_AFTER_MS: i64 = 86_400_000;

/// How far apart two replicas' clocks may be, at most, in milliseconds, which a pass allows for
/// before it stops the budget counting the lines already in its window (see [`Ledger::finish`]).
/// Their clocks are a few milliseconds apart; a minute costs only a pass in a window's last
/// minute leaving that to the budget's next.
pub const CLOCK_SKEW_MS: i64 = 60_000;

/// The budgets a change passes over once it commits.
#[derive(Debug, Default)]
pub struct Passes {
    budgets: Vec<BudgetId>,
    /// The marks these passes answer, which a clean pass clears: `None` for passes that clear
    /// none.
    marks: Option<i64>,
}

impl Passes {
    /// None.
    pub fn none() -> Self {
        Self::default()
    }

    /// The passes a price change runs over the budgets it marked due. They reprice what has
    /// committed, but clear no mark: a reservation that priced its lines before the change may
    /// still be writing them, and the job's pass after [`SETTLE_MS`] counts it.
    pub fn repricing(budgets: Vec<BudgetId>) -> Self {
        Self {
            budgets,
            marks: None,
        }
    }

    /// A new budget's first pass, which clears the mark its definition made (its first, so none
    /// of a change's before it): the definition's fence leaves no reservation it missed still
    /// writing. A price change that marks it before the pass ends leaves it due.
    pub fn defined(budget: BudgetId) -> Self {
        Self {
            budgets: vec![budget],
            marks: Some(0),
        }
    }
}

/// What a pass did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The charges it added.
    pub added: u64,
    /// The charges it corrected.
    pub corrected: u64,
    /// The lines it couldn't count: in micro-dollars with no price when they were reserved, or
    /// adding more than a spend row holds.
    pub skipped: u64,
    /// Whether it ended early, losing a race with a removal; the next pass does the rest.
    pub raced: bool,
}

/// The job's turn: the budget it claimed, and what its pass did or why it failed.
#[derive(Debug)]
pub struct Turn {
    /// The budget's tenant.
    pub tenant: TenantId,
    /// The budget.
    pub budget: BudgetId,
    /// What the pass did, or why it failed.
    pub outcome: Result<Outcome, LedgerError>,
}

/// Claims the budget whose turn it is and passes over it, or answers `None` if no budget needs a
/// pass now: a budget marked due whose [`SETTLE_MS`] have passed, the one claimed longest ago
/// first, else, for the daily audit, the budget claimed longest ago if that was over
/// [`AUDIT_AFTER_MS`] ago. Every budget not archived takes its turns, and so does every one in
/// micro-dollars, archived or not, since a price change reprices it.
///
/// The claim marks the budget claimed now, and holds a due budget for [`LEASE_MS`], so no other
/// replica claims it meanwhile; it stays due until a pass that began after its marks, this one or
/// a later one, finishes clean. The claim skips a budget another statement holds, so two
/// replicas rarely claim the same one, and a pass twice over one budget changes nothing the first
/// didn't. Both kinds of claim read `budgets_by_turn` from its start, so a tick with nothing to
/// do reads no budget.
pub async fn reconcile_next(pool: &PgPool, clock: &Clock) -> Result<Option<Turn>, LedgerError> {
    let mut connection = pool.acquire().await.context(QuerySnafu {
        doing: "acquiring a connection for the reconciling job",
    })?;
    let now = clock.now();
    let claimed = sqlx::query!(
        r#"WITH due AS (
             SELECT tenant_id, id FROM budgets
             WHERE reconcile_due AND due_at <= $1 AND (status <> 'archived' OR meter_id IS NULL)
             ORDER BY reconcile_due, reconciled_at, tenant_id, id
             LIMIT 1
             FOR NO KEY UPDATE SKIP LOCKED
           ), stale AS (
             SELECT tenant_id, id FROM budgets
             WHERE NOT reconcile_due AND reconciled_at <= $1 - $3::bigint
               AND (status <> 'archived' OR meter_id IS NULL)
               AND NOT EXISTS (SELECT 1 FROM due)
             ORDER BY reconcile_due, reconciled_at, tenant_id, id
             LIMIT 1
             FOR NO KEY UPDATE SKIP LOCKED
           ), next AS (
             SELECT tenant_id, id FROM due UNION ALL SELECT tenant_id, id FROM stale
           )
           UPDATE budgets b
           SET reconciled_at = $1,
               due_at = CASE WHEN b.reconcile_due THEN $1 + $2::bigint ELSE b.due_at END
           FROM next
           WHERE b.tenant_id = next.tenant_id AND b.id = next.id
           RETURNING b.tenant_id, b.id, b.due_marks"#,
        now.get(),
        LEASE_MS,
        AUDIT_AFTER_MS,
    )
    .fetch_optional(&mut *connection)
    .await;
    let claimed = match claimed {
        Ok(claimed) => claimed,
        Err(error) => {
            connection.close_on_drop();
            return Err(error).context(QuerySnafu {
                doing: "claiming a budget to pass over",
            });
        }
    };
    let Some(claimed) = claimed else {
        return Ok(None);
    };
    let tenant = TenantId::parse(&claimed.tenant_id).map_err(invalid("a budget's tenant"))?;
    let budget = BudgetId::parse(&claimed.id).map_err(invalid("a budget's id"))?;
    // Every mark the claim saw was made at least `SETTLE_MS` before it, since each mark puts the
    // claim that far off: so this pass, which begins after, may clear them all.
    let outcome = Ledger::new(&mut connection, tenant.clone(), now)
        .pass(&budget, Some(claimed.due_marks))
        .await;
    if outcome.is_err() {
        connection.close_on_drop();
    }
    Ok(Some(Turn {
        tenant,
        budget,
        outcome,
    }))
}

/// One line on a budget's meters, or one charge of the budget, as a page reads it.
struct PageRow {
    reservation_id: String,
    meter_id: String,
    reserved_at: i64,
    app_id: Option<String>,
    environment: String,
    labels: serde_json::Value,
    estimate: i64,
    actual: Option<i64>,
    /// The budget's charge for the line, as the page read it, if it has one.
    seen: Option<i64>,
    /// The charge's split, as stored, when the page reads charges.
    split: Option<serde_json::Value>,
    /// The quantity of each meter the line's reservation charges, its actual or else its
    /// estimate, which chooses the step of a price's tiers; empty where the page needn't know.
    quantities: BTreeMap<String, i64>,
}

/// A page of the budget's lines or charges, and where the next starts: `None` after the last.
struct Page<C> {
    rows: Vec<PageRow>,
    next: Option<C>,
}

/// Where the next page of lines starts: just past this reservation, by when it was made, then
/// its id.
struct PastReservation {
    reserved_at: i64,
    id: String,
}

/// Where the next page of charges starts: just past this charge, in `charges_by_spend`'s order.
struct PastCharge {
    split: serde_json::Value,
    reservation_id: String,
    meter_id: String,
}

/// What a page asks its write to do: each line to charge anew (no `seen`) or each charge to
/// correct from `seen`, with the amount it should be.
#[derive(Default)]
struct Want {
    reservations: Vec<String>,
    reserved_at: Vec<i64>,
    meters: Vec<String>,
    splits: Vec<String>,
    seen: Vec<Option<i64>>,
    amounts: Vec<String>,
}

impl Ledger<'_> {
    /// Passes over each budget, once a change that touched them has committed. A pass that
    /// fails is dropped here: the change left the budget due, so the job claims it once
    /// [`SETTLE_MS`] have passed, and logs a failure there.
    pub async fn pass_now(&mut self, passes: &Passes) {
        for budget in &passes.budgets {
            // The call has committed and answers its change either way; the job logs a pass
            // over this budget that keeps failing.
            match self.pass(budget, passes.marks).await {
                Ok(_) | Err(_) => {}
            }
        }
    }

    /// One pass over the budget, outside any transaction: each statement holds its rows only
    /// while it runs. If it finishes without losing a race, it clears the budget's due mark when
    /// `marks` is still the count of its marks (none was made since the claim, or the definition,
    /// that `marks` came from), and stops the budget counting the lines already in its window
    /// when that is safe ([`Ledger::finish`]).
    pub(super) async fn pass(
        &mut self,
        id: &BudgetId,
        marks: Option<i64>,
    ) -> Result<Outcome, LedgerError> {
        let row = sqlx::query!(
            r#"SELECT b.id, b.name, b.meter_id,
                      CASE WHEN b.meter_id IS NULL
                        THEN ARRAY(SELECT bm.meter_id FROM budget_meters bm
                                   WHERE bm.tenant_id = b.tenant_id AND bm.budget_id = b.id
                                   ORDER BY bm.meter_id)
                        ELSE ARRAY[b.meter_id]
                      END AS "meters!",
                      b.limit_quantity, b.app_id, b.environment, b.labels, b.split_by,
                      b.window_length, b.anchor, b.first_charged_at, b.status,
                      b.backfill_allowed,
                      (SELECT r.kept_since FROM retention r WHERE r.tenant_id = b.tenant_id)
                        AS kept_since
               FROM budgets b WHERE b.tenant_id = $1 AND b.id = $2"#,
            self.tenant.as_str(),
            id.as_str(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading a budget to pass over",
        })?;
        let Some(row) = row else {
            // Removed since it was claimed or changed.
            return Ok(Outcome {
                raced: true,
                ..Outcome::default()
            });
        };
        let may_add = row.backfill_allowed && row.status != "archived";
        let kept_since = row.kept_since;
        let budget = BudgetRow {
            id: row.id,
            name: row.name,
            meter_id: row.meter_id,
            meters: row.meters,
            limit_quantity: row.limit_quantity,
            app_id: row.app_id,
            environment: row.environment,
            labels: row.labels,
            split_by: row.split_by,
            window_length: row.window_length,
            anchor: row.anchor,
            first_charged_at: row.first_charged_at,
            status: row.status,
        }
        .decode()?;
        let schedules = match &budget.definition.meters {
            BudgetMeters::Units(_) => Schedules::new(),
            BudgetMeters::Microdollars(_) => {
                if !self.repair(id).await? {
                    return Ok(Outcome {
                        raced: true,
                        ..Outcome::default()
                    });
                }
                self.schedules(budget.definition.meters.ids()).await?
            }
        };
        // A budget with no anchor and no reservation yet has no window, so nothing to count,
        // and no line to add: one without an anchor never may.
        let Some(window) = budget.window_at(self.now) else {
            let outcome = Outcome::default();
            self.finish(id, marks, &outcome, false).await?;
            return Ok(outcome);
        };

        // A budget that may still add counts the lines in its window, but only those the
        // tenant still keeps: from where its kept spend starts, since older ones are gone or
        // held only by other budgets' windows. Any charge it already has before then is still
        // corrected, from its charges, after.
        let mut outcome = Outcome::default();
        let counts_from = window.start.max(kept_since.unwrap_or(i64::MIN));
        if may_add
            && self
                .pass_over_lines(&budget, &schedules, window, counts_from, &mut outcome)
                .await?
        {
            return Ok(outcome);
        }
        if (!may_add || counts_from > window.start)
            && self
                .pass_over_charges(&budget, &schedules, window, may_add, &mut outcome)
                .await?
        {
            return Ok(outcome);
        }
        // Every line it may count, counted: unless it skipped one, the budget has nothing left
        // to add, as long as no line from before its definition can fall in a later window.
        let counted = may_add
            && outcome.skipped == 0
            && window.end > self.now.get().saturating_add(CLOCK_SKEW_MS);
        self.finish(id, marks, &outcome, counted).await?;
        Ok(outcome)
    }

    /// Ends a pass that finished without losing a race, in one statement on the budget's row,
    /// or none when there is nothing to do. A pass that added a charge marks the budget due again,
    /// as a change does: a settlement of that line that ran while the pass wrote it couldn't see
    /// the charge, so left it at the estimate, and the job's pass [`SETTLE_MS`] later, once every
    /// such settlement has committed, corrects it. Any other pass clears the budget's due mark if
    /// `marks` is still its count of marks. And if the pass `counted` every line in its window
    /// the budget may add, it stops the budget adding more (`backfill_allowed`).
    ///
    /// Stopping is safe once a pass has added a charge for every line in the window that the
    /// budget counts, and skipped none, which the caller checks. The pass began after the
    /// definition committed, since it read the budget, so every reservation that committed before
    /// the definition was there for its pages to read. Every reservation that commits after the
    /// definition charges the budget itself: the definition's fence makes one already writing
    /// commit first, and one that planned without the budget and writes after plan again, with
    /// it (DESIGN.md, "Concurrency"). So no line the budget should count is left without a
    /// charge, in this window or a later one: a later window's lines are all reserved after the
    /// definition, and charge it themselves. The one exception is a reservation that committed
    /// before the definition but was timed in a later window, by a clock ahead of the pass's,
    /// within a window's last moments; the caller allows for that by not stopping a budget in its
    /// window's last [`CLOCK_SKEW_MS`], which a later pass does. A line skipped for want of a
    /// price, or because its spend row was full, keeps the budget adding, so the pass after a
    /// price change counts it.
    async fn finish(
        &mut self,
        id: &BudgetId,
        marks: Option<i64>,
        outcome: &Outcome,
        counted: bool,
    ) -> Result<(), LedgerError> {
        let finished = if outcome.added > 0 {
            sqlx::query!(
                "UPDATE budgets
                 SET reconcile_due = true, due_at = $3::bigint + $4, due_marks = due_marks + 1,
                     backfill_allowed = backfill_allowed AND NOT $5
                 WHERE tenant_id = $1 AND id = $2",
                self.tenant.as_str(),
                id.as_str(),
                self.now.get(),
                SETTLE_MS,
                counted,
            )
            .execute(&mut *self.conn)
            .await
        } else if marks.is_some() || counted {
            // `$3` is null for a pass that clears no mark, which every count is distinct from.
            sqlx::query!(
                "UPDATE budgets
                 SET reconcile_due = reconcile_due AND due_marks IS DISTINCT FROM $3,
                     backfill_allowed = backfill_allowed AND NOT $4
                 WHERE tenant_id = $1 AND id = $2",
                self.tenant.as_str(),
                id.as_str(),
                marks,
                counted,
            )
            .execute(&mut *self.conn)
            .await
        } else {
            return Ok(());
        };
        finished.context(QuerySnafu {
            doing: "finishing a pass over a budget",
        })?;
        Ok(())
    }

    /// Pages through the reservations in the budget's window from `from`, adding a charge for
    /// each line on its meters it counts but doesn't charge, and correcting each it charges
    /// wrongly, into `outcome`. `true` if a write lost a race with a removal, which ends the
    /// pass.
    async fn pass_over_lines(
        &mut self,
        budget: &Budget,
        schedules: &Schedules,
        window: Window,
        from: i64,
        outcome: &mut Outcome,
    ) -> Result<bool, LedgerError> {
        let mut after = None;
        loop {
            let page = self
                .lines_page(budget, from, window.end, after.as_ref())
                .await?;
            if self
                .write_wanted(budget, schedules, window, page.rows, true, outcome)
                .await?
            {
                return Ok(true);
            }
            match page.next {
                Some(next) => after = Some(next),
                None => return Ok(false),
            }
        }
    }

    /// Pages through the budget's charges in its window, correcting each that differs from what
    /// its line adds now, into `outcome`. `true` if a write lost a race with a removal, which
    /// ends the pass.
    async fn pass_over_charges(
        &mut self,
        budget: &Budget,
        schedules: &Schedules,
        window: Window,
        may_add: bool,
        outcome: &mut Outcome,
    ) -> Result<bool, LedgerError> {
        let mut after = None;
        loop {
            let page = self
                .charges_page(
                    budget,
                    window.start,
                    after.as_ref(),
                    tiered(budget, schedules),
                )
                .await?;
            if self
                .write_wanted(budget, schedules, window, page.rows, may_add, outcome)
                .await?
            {
                return Ok(true);
            }
            match page.next {
                Some(next) => after = Some(next),
                None => return Ok(false),
            }
        }
    }

    /// Writes what a page needs, into `outcome`. `true` if the write lost a race with a removal,
    /// which ends the pass.
    async fn write_wanted(
        &mut self,
        budget: &Budget,
        schedules: &Schedules,
        window: Window,
        rows: Vec<PageRow>,
        may_add: bool,
        outcome: &mut Outcome,
    ) -> Result<bool, LedgerError> {
        let want = want(budget, schedules, rows, may_add, outcome)?;
        if want.reservations.is_empty() {
            return Ok(false);
        }
        match self
            .write_page(&budget.definition.id, window.start, &want)
            .await
        {
            Ok((added, corrected)) => {
                outcome.added += added;
                outcome.corrected += corrected;
                Ok(false)
            }
            Err(error) if raced(&error) => {
                outcome.raced = true;
                Ok(true)
            }
            // A spend row this page would take past 2^63: its lines are skipped, as a line that
            // can't fit alone is, and the pass goes on to the next page.
            Err(error) if overflowed(&error) => {
                outcome.skipped += u64::try_from(want.reservations.len()).unwrap_or(u64::MAX);
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    /// Moves each of the budget's held prices down to its meter's first in effect, taking its
    /// budget meters in meter order: to the tenant's own, or, if that first is a list price, to
    /// its meter's list prices (null). One that holds the list prices holds from their first.
    /// `false` if the price it would hold was removed meanwhile, which ends the pass.
    async fn repair(&mut self, id: &BudgetId) -> Result<bool, LedgerError> {
        let repaired = sqlx::query!(
            r#"WITH first AS (
                 SELECT DISTINCT ON (meter_id) meter_id, starts_at, listed FROM tenant_prices
                 WHERE tenant_id = $1
                   AND meter_id IN (SELECT meter_id FROM budget_meters
                                    WHERE tenant_id = $1 AND budget_id = $2)
                 ORDER BY meter_id, starts_at
               ), late AS (
                 SELECT bm.meter_id, f.starts_at, f.listed FROM budget_meters bm
                 JOIN first f ON f.meter_id = bm.meter_id
                 WHERE bm.tenant_id = $1 AND bm.budget_id = $2
                   AND coalesce(bm.price_from, (SELECT min(d.starts_at) FROM default_prices d
                                                WHERE d.meter_id = bm.meter_id)) > f.starts_at
                 ORDER BY bm.meter_id COLLATE "C" FOR NO KEY UPDATE OF bm
               )
               UPDATE budget_meters bm
               SET price_from = CASE WHEN late.listed THEN NULL ELSE late.starts_at END
               FROM late
               WHERE bm.tenant_id = $1 AND bm.budget_id = $2 AND bm.meter_id = late.meter_id
                 AND coalesce(bm.price_from, (SELECT min(d.starts_at) FROM default_prices d
                                              WHERE d.meter_id = bm.meter_id)) > late.starts_at"#,
            self.tenant.as_str(),
            id.as_str(),
        )
        .execute(&mut *self.conn)
        .await;
        match repaired {
            Ok(_) => Ok(true),
            Err(error) if is_race(&error) => Ok(false),
            Err(error) => Err(error).context(QuerySnafu {
                doing: "moving a budget's held prices",
            }),
        }
    }

    /// The price schedules of `meters`, by meter.
    async fn schedules(&mut self, meters: &[MeterId]) -> Result<Schedules, LedgerError> {
        let meters = meters.iter().map(MeterId::as_str).collect::<Vec<_>>();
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
            doing: "reading a budget's meters' prices",
        })?;
        schedules_of(rows)
    }

    /// A page of the reservations made from `from` up to `end`, after `after`, by when each was
    /// made, then its id, with each one's lines on the budget's meters and the budget's charge
    /// for each, if any, and each one's quantities on every meter, which choose the step of a
    /// price's tiers. Two statements: the page of reservations, an index range scan of
    /// `reservations_by_time` that starts where the last page ended, and then their lines and
    /// charges, found by key. Joined in one statement, the planner may instead read every line
    /// on the budget's meters, from every window, into each page, which makes a pass over a busy
    /// window cost time in proportion to the square of its lines.
    async fn lines_page(
        &mut self,
        budget: &Budget,
        from: i64,
        end: i64,
        after: Option<&PastReservation>,
    ) -> Result<Page<PastReservation>, LedgerError> {
        // The first page starts at `from`, past every reservation made before `i64::MIN`, which
        // is none; each later one at the last page's last reservation, past its id.
        let (at, past) = after.map_or((i64::MIN, ""), |after| {
            (after.reserved_at, after.id.as_str())
        });
        let reservations = sqlx::query!(
            "SELECT id, reserved_at, app_id, environment, labels FROM reservations
             WHERE tenant_id = $1 AND reserved_at >= $2 AND reserved_at < $3
               AND (reserved_at > $4 OR id > $5)
             ORDER BY reserved_at, id
             LIMIT $6",
            self.tenant.as_str(),
            from.max(at),
            end,
            at,
            past,
            PAGE_ROWS,
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading a page of a budget's reservations",
        })?;
        let next = match reservations.last() {
            Some(last) if i64::try_from(reservations.len()).unwrap_or(i64::MAX) >= PAGE_ROWS => {
                Some(PastReservation {
                    reserved_at: last.reserved_at,
                    id: last.id.clone(),
                })
            }
            Some(_) | None => None,
        };
        if reservations.is_empty() {
            return Ok(Page {
                rows: Vec::new(),
                next,
            });
        }
        let ids = reservations
            .iter()
            .map(|reservation| reservation.id.as_str())
            .collect::<Vec<_>>();
        let meters = budget
            .definition
            .meters
            .ids()
            .iter()
            .map(MeterId::as_str)
            .collect::<Vec<_>>();
        // `OFFSET 0` keeps the budget's id out of the lookup, so each line's charges can only be
        // found by the line. Given the id, the planner, whose statistics say a new budget has
        // next to no charges, reads all of the budget's into every page instead.
        let lines = sqlx::query!(
            r#"SELECT l.reservation_id, l.meter_id, l.estimate, l.actual, c.amount AS "seen?"
               FROM reservation_lines l
               LEFT JOIN LATERAL (
                 SELECT ch.budget_id, ch.amount FROM charges ch
                 WHERE ch.tenant_id = l.tenant_id AND ch.reservation_id = l.reservation_id
                   AND ch.meter_id = l.meter_id
                 OFFSET 0
               ) c ON c.budget_id = $2
               WHERE l.tenant_id = $1 AND l.reservation_id = ANY($3::text[])"#,
            self.tenant.as_str(),
            budget.definition.id.as_str(),
            &ids as &[&str],
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading a page of a budget's lines",
        })?;
        let by_id = reservations
            .iter()
            .map(|reservation| (reservation.id.as_str(), reservation))
            .collect::<HashMap<_, _>>();
        let mut quantities: HashMap<&str, BTreeMap<String, i64>> = HashMap::new();
        for line in &lines {
            quantities
                .entry(line.reservation_id.as_str())
                .or_default()
                .insert(line.meter_id.clone(), line.actual.unwrap_or(line.estimate));
        }
        let mut rows = Vec::with_capacity(lines.len());
        for line in &lines {
            // A line of a reservation in the page, which the statement found by its id, on one
            // of the budget's meters.
            let Some(reservation) = by_id.get(line.reservation_id.as_str()) else {
                continue;
            };
            if !meters.contains(&line.meter_id.as_str()) {
                continue;
            }
            rows.push(PageRow {
                reserved_at: reservation.reserved_at,
                app_id: reservation.app_id.clone(),
                environment: reservation.environment.clone(),
                labels: reservation.labels.clone(),
                reservation_id: line.reservation_id.clone(),
                meter_id: line.meter_id.clone(),
                estimate: line.estimate,
                actual: line.actual,
                seen: line.seen,
                split: None,
                quantities: quantities
                    .get(line.reservation_id.as_str())
                    .cloned()
                    .unwrap_or_default(),
            });
        }
        Ok(Page { rows, next })
    }

    /// A page of the budget's charges in the window that starts at `start`, in the order of
    /// `charges_by_spend`, after `after`, each with its line, and, if `tiered`, its reservation's
    /// quantities on every meter, which choose the step of a price's tiers. The first page and
    /// the next are two statements, so each is an index range scan of `charges_by_spend` that
    /// starts where the last page ended.
    async fn charges_page(
        &mut self,
        budget: &Budget,
        start: i64,
        after: Option<&PastCharge>,
        tiered: bool,
    ) -> Result<Page<PastCharge>, LedgerError> {
        let rows =
            match after {
                None => sqlx::query_as!(
                    ChargeRow,
                    r#"SELECT c.reservation_id, c.meter_id, r.reserved_at, r.app_id, r.environment,
                          r.labels, l.estimate, l.actual, c.amount AS seen, c.split,
                          CASE WHEN $5::boolean THEN (
                            SELECT jsonb_object_agg(s.meter_id, coalesce(s.actual, s.estimate))
                            FROM reservation_lines s
                            WHERE s.tenant_id = c.tenant_id AND s.reservation_id = c.reservation_id
                          ) END AS quantities
                   FROM charges c
                   JOIN reservation_lines l
                     ON l.tenant_id = c.tenant_id AND l.reservation_id = c.reservation_id
                     AND l.meter_id = c.meter_id
                   JOIN reservations r ON r.tenant_id = c.tenant_id AND r.id = c.reservation_id
                   WHERE c.tenant_id = $1 AND c.budget_id = $2 AND c.window_start = $3
                   ORDER BY c.split, c.reservation_id, c.meter_id
                   LIMIT $4"#,
                    self.tenant.as_str(),
                    budget.definition.id.as_str(),
                    start,
                    PAGE_ROWS,
                    tiered,
                )
                .fetch_all(&mut *self.conn)
                .await,
                Some(after) => sqlx::query_as!(
                    ChargeRow,
                    r#"SELECT c.reservation_id, c.meter_id, r.reserved_at, r.app_id, r.environment,
                          r.labels, l.estimate, l.actual, c.amount AS seen, c.split,
                          CASE WHEN $8::boolean THEN (
                            SELECT jsonb_object_agg(s.meter_id, coalesce(s.actual, s.estimate))
                            FROM reservation_lines s
                            WHERE s.tenant_id = c.tenant_id AND s.reservation_id = c.reservation_id
                          ) END AS quantities
                   FROM charges c
                   JOIN reservation_lines l
                     ON l.tenant_id = c.tenant_id AND l.reservation_id = c.reservation_id
                     AND l.meter_id = c.meter_id
                   JOIN reservations r ON r.tenant_id = c.tenant_id AND r.id = c.reservation_id
                   WHERE c.tenant_id = $1 AND c.budget_id = $2 AND c.window_start = $3
                     AND (c.split, c.reservation_id, c.meter_id) > ($4, $5, $6)
                   ORDER BY c.split, c.reservation_id, c.meter_id
                   LIMIT $7"#,
                    self.tenant.as_str(),
                    budget.definition.id.as_str(),
                    start,
                    after.split,
                    after.reservation_id,
                    after.meter_id,
                    PAGE_ROWS,
                    tiered,
                )
                .fetch_all(&mut *self.conn)
                .await,
            }
            .context(QuerySnafu {
                doing: "reading a page of a budget's charges",
            })?;
        let next = match rows.last() {
            Some(last) if i64::try_from(rows.len()).unwrap_or(i64::MAX) >= PAGE_ROWS => {
                Some(PastCharge {
                    split: last.split.clone(),
                    reservation_id: last.reservation_id.clone(),
                    meter_id: last.meter_id.clone(),
                })
            }
            Some(_) | None => None,
        };
        let rows = rows
            .into_iter()
            .map(|row| -> Result<PageRow, LedgerError> {
                Ok(PageRow {
                    reservation_id: row.reservation_id,
                    meter_id: row.meter_id,
                    reserved_at: row.reserved_at,
                    app_id: row.app_id,
                    environment: row.environment,
                    labels: row.labels,
                    estimate: row.estimate,
                    actual: row.actual,
                    seen: Some(row.seen),
                    split: Some(row.split),
                    quantities: row
                        .quantities
                        .map(|quantities| json("a reservation's quantities", quantities))
                        .transpose()?
                        .unwrap_or_default(),
                })
            })
            .collect::<Result<_, LedgerError>>()?;
        Ok(Page { rows, next })
    }

    /// Writes a page's charges, in one statement, and moves each spend row by the difference.
    /// It adds a line's charge only if the budget, as the statement sees it, may still add (not
    /// archived, still counting its window), and corrects a charge only if it is still as the
    /// page read it, skipping one a settlement holds. Either only while the line's reservation is
    /// still the one the page read: `kept` shares each, found by its id and when it was made, so
    /// a reservation the retention purge deleted since, even one whose id a new reservation has
    /// taken, gets nothing, and the purge can't delete one while this writes to it. Answers how
    /// many it added and corrected.
    ///
    /// `kept` carries the whole page forward, and a charge is found by the tenant and budget it
    /// carries rather than by the parameters, so that every row is found by its key. The planner
    /// guesses that a page is a few rows and a new budget has next to no charges; given either to
    /// act on, it joins the page to itself row by row, or reads all of the budget's charges for
    /// each page, and a pass takes time in proportion to the square of its lines.
    async fn write_page(
        &mut self,
        budget: &BudgetId,
        window_start: i64,
        want: &Want,
    ) -> Result<(u64, u64), LedgerError> {
        let row = sqlx::query!(
            r#"WITH want AS (
                 SELECT $1::text AS tenant_id, $2::text AS budget_id, reservation_id, meter_id,
                        split, seen, amount::numeric AS amount, reserved_at
                 FROM unnest($4::text[], $5::text[], $6::text[], $7::bigint[], $8::text[],
                             $9::bigint[])
                   AS w (reservation_id, meter_id, split, seen, amount, reserved_at)
               ), kept AS (
                 SELECT w.tenant_id, w.budget_id, w.reservation_id, w.meter_id, w.split, w.seen,
                        w.amount
                 FROM want w
                 JOIN reservations r
                   ON r.tenant_id = $1 AND r.id = w.reservation_id
                   AND r.reserved_at = w.reserved_at
                 ORDER BY r.reserved_at, r.id
                 FOR KEY SHARE OF r
               ), allowed AS (
                 SELECT 1 FROM budgets
                 WHERE tenant_id = $1 AND id = $2 AND status <> 'archived' AND backfill_allowed
               ), added AS (
                 INSERT INTO charges
                   (tenant_id, reservation_id, meter_id, budget_id, window_start, split, amount)
                 SELECT $1, k.reservation_id, k.meter_id, $2, $3, k.split::jsonb,
                        k.amount::bigint
                 FROM kept k, allowed
                 WHERE k.seen IS NULL
                 ON CONFLICT (tenant_id, reservation_id, meter_id, budget_id) DO NOTHING
                 RETURNING window_start, split, amount::numeric AS change
               ), stale AS (
                 SELECT c.tenant_id, c.budget_id, c.reservation_id, c.meter_id, c.window_start,
                        c.split, k.amount, k.amount - k.seen AS change
                 FROM kept k
                 JOIN charges c
                   ON c.tenant_id = k.tenant_id AND c.budget_id = k.budget_id
                   AND c.reservation_id = k.reservation_id AND c.meter_id = k.meter_id
                   AND c.amount = k.seen
                 ORDER BY c.reservation_id, c.meter_id
                 FOR UPDATE OF c SKIP LOCKED
               ), corrected AS (
                 UPDATE charges c SET amount = st.amount::bigint FROM stale st
                 WHERE c.tenant_id = st.tenant_id AND c.budget_id = st.budget_id
                   AND c.reservation_id = st.reservation_id AND c.meter_id = st.meter_id
                 RETURNING st.window_start, st.split, st.change
               ), posted AS (
                 INSERT INTO spend AS s (tenant_id, budget_id, window_start, split, quantity)
                 SELECT $1, $2, window_start, split, sum(change)::bigint
                 FROM (SELECT * FROM added UNION ALL SELECT * FROM corrected) moved
                 GROUP BY window_start, split
                 ORDER BY window_start, split
                 ON CONFLICT (tenant_id, budget_id, window_start, split)
                   DO UPDATE SET quantity = s.quantity + excluded.quantity
               )
               SELECT (SELECT count(*) FROM added) AS "added!",
                      (SELECT count(*) FROM corrected) AS "corrected!""#,
            self.tenant.as_str(),
            budget.as_str(),
            window_start,
            &want.reservations,
            &want.meters,
            &want.splits,
            &want.seen as &[Option<i64>],
            &want.amounts,
            &want.reserved_at,
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "writing a page of a budget's charges",
        })?;
        Ok((
            u64::try_from(row.added).unwrap_or(0),
            u64::try_from(row.corrected).unwrap_or(0),
        ))
    }
}

/// One of the budget's charges, with its line and reservation, as a page of charges reads it.
struct ChargeRow {
    reservation_id: String,
    meter_id: String,
    reserved_at: i64,
    app_id: Option<String>,
    environment: String,
    labels: serde_json::Value,
    estimate: i64,
    actual: Option<i64>,
    seen: i64,
    split: serde_json::Value,
    quantities: Option<serde_json::Value>,
}

/// What a page asks its write to do: for each row the budget counts, its charge added (if the
/// budget may add and the line has none) or corrected (if it differs from what the line adds
/// now). A line it can't price, or whose amount a spend row can't hold, is skipped and counted.
fn want(
    budget: &Budget,
    schedules: &Schedules,
    rows: Vec<PageRow>,
    may_add: bool,
    outcome: &mut Outcome,
) -> Result<Want, LedgerError> {
    let definition = &budget.definition;
    let mut want = Want::default();
    for row in rows {
        if row.seen.is_none() && !may_add {
            continue;
        }
        let app = row
            .app_id
            .as_deref()
            .map(AppId::parse)
            .transpose()
            .map_err(invalid("a reservation's app"))?;
        let environment = EnvironmentId::parse(&row.environment)
            .map_err(invalid("a reservation's environment"))?;
        let labels = json::<Labels>("a reservation's labels", row.labels)?;
        let Some(split) = split_of(definition, app.as_ref(), &environment, &labels) else {
            continue;
        };
        let meter = MeterId::parse(&row.meter_id).map_err(invalid("a reservation line's meter"))?;
        let quantity = Quantity::try_from(row.actual.unwrap_or(row.estimate))
            .map_err(invalid("a reservation line's quantity"))?;
        let amount = match &definition.meters {
            BudgetMeters::Units(_) => Some(Total::from(quantity)),
            BudgetMeters::Microdollars(_) => schedules
                .get(&meter)
                .and_then(|schedule| schedule.price_at(row.reserved_at))
                .map(|price| {
                    charged(
                        quantity,
                        price.rate_for(|meter| {
                            row.quantities
                                .get(meter.as_str())
                                .and_then(|&quantity| Quantity::try_from(quantity).ok())
                        }),
                    )
                }),
        };
        let Some(amount) = amount.and_then(|amount| i64::try_from(amount.signed()).ok()) else {
            outcome.skipped += 1;
            continue;
        };
        if row.seen == Some(amount) {
            continue;
        }
        // A correction keeps the charge's own split; an addition takes the line's.
        let split = match &row.split {
            Some(stored) => stored.to_string(),
            None => serde_json::to_string(&split).map_err(invalid("a split"))?,
        };
        want.reservations.push(row.reservation_id);
        want.reserved_at.push(row.reserved_at);
        want.meters.push(row.meter_id);
        want.splits.push(split);
        want.seen.push(row.seen);
        want.amounts.push(amount.to_string());
    }
    Ok(want)
}

/// Whether a pass's statement failed because it lost a race with a removal (a foreign key
/// refusing it, SQLSTATE 23503) or with another writer (a deadlock, 40P01).
fn is_race(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .is_some_and(|code| code == "23503" || code == "40P01")
}

/// [`is_race`], of a ledger error.
pub(super) fn raced(error: &LedgerError) -> bool {
    matches!(error, LedgerError::Query { source, .. } if is_race(source))
}

/// Whether a ledger error is a sum past a column's range (SQLSTATE 22003).
fn overflowed(error: &LedgerError) -> bool {
    matches!(
        error,
        LedgerError::Query { source, .. }
            if source
                .as_database_error()
                .and_then(sqlx::error::DatabaseError::code)
                .is_some_and(|code| code == "22003")
    )
}

/// Whether a budget's charges can depend on its reservations' other lines: it is in micro-dollars
/// and one of its meters' prices has tiers, whose step a reservation's quantities choose.
fn tiered(budget: &Budget, schedules: &Schedules) -> bool {
    match &budget.definition.meters {
        BudgetMeters::Units(_) => false,
        BudgetMeters::Microdollars(meters) => meters.as_slice().iter().any(|meter| {
            schedules.get(meter.as_str()).is_some_and(|schedule| {
                schedule
                    .as_slice()
                    .iter()
                    .any(|price| price.tiers.is_some())
            })
        }),
    }
}
