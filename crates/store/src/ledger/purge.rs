//! Deleting a tenant's spend: a batch of its reservations at a time, with their lines and
//! charges, and the spend rows of ended windows they leave with no charges; and a batch of its
//! denials' records at a time ([`Ledger::purge_denials_batch`]). The retention purge deletes those
//! made before the tenant's cutoff; purging a whole tenant deletes all of them, once its budgets
//! are gone, which [`Ledger::purge_budgets_batch`] deletes a batch at a time first.
//!
//! Neither touches a budget's current window. A reservation with a charge in any budget's current
//! window, its *pin*, is never chosen, so every budget's live spend stays exactly what its limit
//! is judged against, and a settlement or a price change can still reach every reservation it
//! counts. A deleted charge in an ended window moves its spend row down by its amount, in the
//! same statement, so every spend row stays the sum of its charges.
//!
//! Each batch is one short transaction of its own, which locks only the reservations it deletes
//! (skipping any another call holds), their lines and charges, and the ended windows' spend rows
//! it moves, and shares the budgets its charges name, by id, so it and a budget's removal, which
//! deletes the same charges and spend rows, wait for each other rather than deadlock. Nothing
//! records progress: what is left is what the next batch deletes, so a purge that stops resumes by
//! running again. Within one run, a [`Cursor`] starts each batch after the last one's
//! reservations, so the pinned reservations among the oldest are passed over once a run, not once
//! a batch.

use snafu::ResultExt;
use sqlx::Connection;
use tidegate_domain::model::Purged;
use tidegate_domain::num::Timestamp;

use super::reconcile::raced;
use super::rows::BudgetRow;
use super::{Ledger, LedgerError, QuerySnafu};

/// How many times a batch that lost a race runs again before the purge gives up. A race is a
/// reconciling pass that added a charge to a line the batch deletes, after the batch's snapshot;
/// the batch run again sees the charge, in a pinned window, and passes that reservation over.
const BATCH_TRIES: u32 = 5;

/// Where the next batch of a run starts: after the last reservation the previous batch deleted,
/// in the order batches take them (when it was made, then its id).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    reserved_at: i64,
    id: String,
}

/// What one batch deleted, and where the next starts: `None` once a batch finds nothing left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Batch {
    /// What it deleted.
    pub purged: Purged,
    /// Where the next batch starts.
    pub next: Option<Cursor>,
}

/// What a batch of a tenant's budgets' deletion deleted ([`Ledger::purge_budgets_batch`]), or
/// all of them together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BudgetsPurged {
    /// Budgets deleted.
    pub budgets: u64,
    /// Their charges deleted.
    pub charges: u64,
    /// Their spend rows deleted.
    pub spend_rows: u64,
}

impl BudgetsPurged {
    /// Both counts together.
    #[must_use]
    pub fn plus(self, other: Self) -> Self {
        Self {
            budgets: self.budgets + other.budgets,
            charges: self.charges + other.charges,
            spend_rows: self.spend_rows + other.spend_rows,
        }
    }
}

/// Where each budget's current window starts, as a purge found it: a charge in that window or a
/// later one keeps its reservation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pins {
    budgets: Vec<String>,
    starts: Vec<i64>,
}

impl Pins {
    /// None: every reservation may go. For purging a whole tenant, whose budgets go first.
    pub fn none() -> Self {
        Self::default()
    }

    /// How many budgets have a current window.
    pub fn len(&self) -> usize {
        self.budgets.len()
    }

    /// Whether no budget has a current window.
    pub fn is_empty(&self) -> bool {
        self.budgets.is_empty()
    }
}

impl Ledger<'_> {
    /// Each budget's pin: the start of its window that holds `at`, archived budgets included,
    /// since an archived budget's current spend is still shown and a restored one keeps it. A
    /// budget with no window yet (no anchor and no reservation) has no charge to pin.
    pub async fn pins(&mut self, at: Timestamp) -> Result<Pins, LedgerError> {
        let budgets = self.all_budgets().await?;
        let mut pins = Pins::default();
        for budget in budgets {
            if let Some(window) = budget.window_at(at) {
                pins.budgets.push(budget.definition.id.as_str().to_owned());
                pins.starts.push(window.start);
            }
        }
        Ok(pins)
    }

    /// Deletes one batch of the tenant's reservations, up to `limit` of them, made before
    /// `before` (every one, if `None`) and after `after` (the previous batch's [`Batch::next`]),
    /// that no budget's current window counts (`pins`), oldest first: their charges, moving each
    /// spend row by what they added; their lines; themselves; and then the spend rows they moved
    /// that sit in ended windows and hold no charge any more. One transaction of its own, begun on
    /// the ledger's connection, of two statements, run again if it loses a race. Answers what it
    /// deleted and where the next batch starts; no next means nothing is left to delete.
    pub async fn purge_spend_batch(
        &mut self,
        before: Option<Timestamp>,
        after: Option<&Cursor>,
        pins: &Pins,
        limit: i64,
    ) -> Result<Batch, LedgerError> {
        let mut tries = 1;
        loop {
            match self.try_purge_spend_batch(before, after, pins, limit).await {
                Err(error) if raced(&error) && tries < BATCH_TRIES => tries += 1,
                outcome => return outcome,
            }
        }
    }

    /// [`Ledger::purge_spend_batch`], once.
    async fn try_purge_spend_batch(
        &mut self,
        before: Option<Timestamp>,
        after: Option<&Cursor>,
        pins: &Pins,
        limit: i64,
    ) -> Result<Batch, LedgerError> {
        let mut transaction = self.conn.begin().await.context(QuerySnafu {
            doing: "beginning a purge batch",
        })?;
        // `chosen` locks the batch's reservations, skipping any another call holds, so two
        // purges at once split the work, and a reconciling pass writing to one (which shares it)
        // is passed over; a pass that comes after waits, then finds it gone and writes nothing
        // for it. A pass that committed a charge after this batch's snapshot makes the line's
        // delete fail on the charge's foreign key, and the batch runs again. `held` shares the budgets their charges
        // name, by id, as every writer takes budgets, before any charge goes: a budget's removal
        // locks it to delete its charges and spend rows, so the two take turns. Every spend row
        // moves in key order, as every writer of spend rows takes them, through the same upsert a
        // settlement uses: the row exists, since a charge's foreign key names it. Foreign keys
        // check at the statement's end, so the charges, lines, and reservations go together.
        // `chosen` is an index range scan of `reservations_by_time` from `at`, the last batch's
        // last reservation, or the earliest moment for a run's first batch, which is past none,
        // up to `before`, or the latest moment for every reservation.
        let (at, past) = after.map_or((i64::MIN, ""), |cursor| {
            (cursor.reserved_at, cursor.id.as_str())
        });
        let moved = sqlx::query!(
            r#"WITH pins AS (
                 SELECT * FROM unnest($3::text[], $4::bigint[]) AS p (budget_id, window_start)
               ), chosen AS (
                 SELECT r.id, r.reserved_at FROM reservations r
                 WHERE r.tenant_id = $1 AND r.reserved_at < $2
                   AND r.reserved_at >= $6 AND (r.reserved_at > $6 OR r.id > $7)
                   AND NOT EXISTS (
                     SELECT 1 FROM charges c
                     JOIN pins p ON p.budget_id = c.budget_id AND c.window_start >= p.window_start
                     WHERE c.tenant_id = r.tenant_id AND c.reservation_id = r.id
                   )
                 ORDER BY r.reserved_at, r.id
                 LIMIT $5
                 FOR UPDATE OF r SKIP LOCKED
               ), held AS (
                 SELECT b.id FROM budgets b
                 WHERE b.tenant_id = $1 AND b.id IN (
                   SELECT c.budget_id FROM charges c JOIN chosen
                     ON c.tenant_id = $1 AND c.reservation_id = chosen.id
                 )
                 ORDER BY b.id COLLATE "C"
                 FOR KEY SHARE OF b
               ), lines AS (
                 SELECT l.reservation_id, l.meter_id FROM reservation_lines l
                 JOIN chosen ON l.tenant_id = $1 AND l.reservation_id = chosen.id
                 ORDER BY l.reservation_id, l.meter_id
                 FOR UPDATE OF l
               ), charges_gone AS (
                 DELETE FROM charges c USING chosen, held
                 WHERE c.tenant_id = $1 AND c.reservation_id = chosen.id AND c.budget_id = held.id
                 RETURNING c.budget_id, c.window_start, c.split, c.amount
               ), posted AS (
                 INSERT INTO spend AS s (tenant_id, budget_id, window_start, split, quantity)
                 SELECT $1, budget_id, window_start, split, -sum(amount)::bigint FROM charges_gone
                 GROUP BY budget_id, window_start, split
                 ORDER BY budget_id COLLATE "C", window_start, split
                 ON CONFLICT (tenant_id, budget_id, window_start, split)
                   DO UPDATE SET quantity = s.quantity + excluded.quantity
                 RETURNING s.budget_id, s.window_start, s.split
               ), lines_gone AS (
                 DELETE FROM reservation_lines l USING lines
                 WHERE l.tenant_id = $1 AND l.reservation_id = lines.reservation_id
                   AND l.meter_id = lines.meter_id
                 RETURNING 1
               ), gone AS (
                 DELETE FROM reservations r USING chosen
                 WHERE r.tenant_id = $1 AND r.id = chosen.id
                 RETURNING 1
               )
               SELECT (SELECT count(*) FROM gone) AS "reservations!",
                      (SELECT count(*) FROM lines_gone) AS "lines!",
                      (SELECT count(*) FROM charges_gone) AS "charges!",
                      (SELECT reserved_at FROM chosen ORDER BY reserved_at DESC, id DESC LIMIT 1)
                        AS "last_at?",
                      (SELECT id FROM chosen ORDER BY reserved_at DESC, id DESC LIMIT 1)
                        AS "last_id?",
                      ARRAY(SELECT budget_id FROM posted) AS "budgets!",
                      ARRAY(SELECT window_start FROM posted) AS "window_starts!",
                      ARRAY(SELECT split::text FROM posted) AS "splits!""#,
            self.tenant.as_str(),
            before.map_or(i64::MAX, Timestamp::get),
            &pins.budgets,
            &pins.starts,
            limit,
            at,
            past,
        )
        .fetch_one(&mut *transaction)
        .await
        .context(QuerySnafu {
            doing: "deleting a batch of reservations",
        })?;
        // The spend rows the batch moved that are now empty and in ended windows: no pin holds
        // their window, and no charge is left in them. No charge can be added to such a row
        // again, since charges are only ever added in current windows.
        let emptied = sqlx::query!(
            r#"WITH pins AS (
                 SELECT * FROM unnest($5::text[], $6::bigint[]) AS p (budget_id, window_start)
               ), moved AS (
                 SELECT * FROM unnest($2::text[], $3::bigint[], $4::text[])
                   AS m (budget_id, window_start, split)
               )
               DELETE FROM spend s USING moved m
               WHERE s.tenant_id = $1 AND s.budget_id = m.budget_id
                 AND s.window_start = m.window_start AND s.split = m.split::jsonb
                 AND NOT EXISTS (SELECT 1 FROM pins p
                                 WHERE p.budget_id = s.budget_id
                                   AND s.window_start >= p.window_start)
                 AND NOT EXISTS (SELECT 1 FROM charges c
                                 WHERE c.tenant_id = s.tenant_id AND c.budget_id = s.budget_id
                                   AND c.window_start = s.window_start AND c.split = s.split)"#,
            self.tenant.as_str(),
            &moved.budgets,
            &moved.window_starts,
            &moved.splits,
            &pins.budgets,
            &pins.starts,
        )
        .execute(&mut *transaction)
        .await
        .context(QuerySnafu {
            doing: "deleting emptied spend rows",
        })?;
        transaction.commit().await.context(QuerySnafu {
            doing: "committing a purge batch",
        })?;
        Ok(Batch {
            purged: Purged {
                reservations: count(moved.reservations),
                lines: count(moved.lines),
                charges: count(moved.charges),
                spend_rows: emptied.rows_affected(),
                denials: 0,
            },
            next: moved
                .last_at
                .zip(moved.last_id)
                .map(|(reserved_at, id)| Cursor { reserved_at, id }),
        })
    }

    /// Deletes one batch of the tenant's denials' records, up to `limit` of them, made before
    /// `before` (every one, if `None`), oldest first, and answers how many went. One statement of
    /// its own. No budget's window pins a denial, which charged nothing. It skips any another
    /// purge's batch holds, as [`Ledger::purge_spend_batch`] does, so two purges at once split the
    /// work: a batch short of `limit` left only what another batch holds and will delete, so the
    /// caller is done.
    pub async fn purge_denials_batch(
        &mut self,
        before: Option<Timestamp>,
        limit: i64,
    ) -> Result<u64, LedgerError> {
        let gone = sqlx::query!(
            r#"DELETE FROM denials d USING (
                 SELECT denied_at, id FROM denials
                 WHERE tenant_id = $1 AND denied_at < $2
                 ORDER BY denied_at, id
                 LIMIT $3
                 FOR UPDATE SKIP LOCKED
               ) chosen
               WHERE d.tenant_id = $1 AND d.denied_at = chosen.denied_at AND d.id = chosen.id"#,
            self.tenant.as_str(),
            before.map_or(i64::MAX, Timestamp::get),
            limit,
        )
        .execute(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "deleting a batch of denials",
        })?;
        Ok(gone.rows_affected())
    }

    /// Deletes one batch of the tenant's budgets, for purging the whole tenant: up to `limit` of
    /// the charges of its first budget, by id, moving each spend row down by what they added in
    /// the same statement, so every spend row stays the sum of its charges; then, once that
    /// budget has none left, the budget itself, with its meters, spend, and any charge a
    /// reconciling pass added meanwhile, as removing it would ([`Ledger::delete_budgets`]),
    /// recording nothing. One transaction of its own, begun on the ledger's connection, run again
    /// if it loses a race. `None` once the tenant has no budget left.
    ///
    /// Nothing can charge a budget once it is gone: a reconciling pass over it, or a reservation
    /// already running, fails on the foreign key its charge's spend row names, so a pass that
    /// overlaps the purge changes nothing and the job finds nothing of the tenant's left to claim.
    pub async fn purge_budgets_batch(
        &mut self,
        limit: i64,
    ) -> Result<Option<BudgetsPurged>, LedgerError> {
        let mut tries = 1;
        loop {
            match self.try_purge_budgets_batch(limit).await {
                Err(error) if raced(&error) && tries < BATCH_TRIES => tries += 1,
                outcome => return outcome,
            }
        }
    }

    /// [`Ledger::purge_budgets_batch`], once.
    async fn try_purge_budgets_batch(
        &mut self,
        limit: i64,
    ) -> Result<Option<BudgetsPurged>, LedgerError> {
        let mut transaction = self.conn.begin().await.context(QuerySnafu {
            doing: "beginning a batch of budgets",
        })?;
        let budget = sqlx::query_scalar!(
            "SELECT id FROM budgets WHERE tenant_id = $1 ORDER BY id LIMIT 1",
            self.tenant.as_str(),
        )
        .fetch_optional(&mut *transaction)
        .await
        .context(QuerySnafu {
            doing: "finding a budget to purge",
        })?;
        let Some(budget) = budget else {
            transaction.commit().await.context(QuerySnafu {
                doing: "committing a batch of budgets",
            })?;
            return Ok(None);
        };
        // The charges go in the order of the index that pages a budget's charges, locked as
        // they go; their spend rows move in key order, as every writer of spend rows takes them,
        // through the same upsert a settlement uses: each row exists, since a charge's foreign
        // key names it.
        let charges = sqlx::query_scalar!(
            r#"WITH chosen AS (
                 SELECT reservation_id, meter_id FROM charges
                 WHERE tenant_id = $1 AND budget_id = $2
                 ORDER BY window_start, split, reservation_id, meter_id
                 LIMIT $3
                 FOR UPDATE
               ), gone AS (
                 DELETE FROM charges c USING chosen
                 WHERE c.tenant_id = $1 AND c.budget_id = $2
                   AND c.reservation_id = chosen.reservation_id AND c.meter_id = chosen.meter_id
                 RETURNING c.window_start, c.split, c.amount
               ), posted AS (
                 INSERT INTO spend AS s (tenant_id, budget_id, window_start, split, quantity)
                 SELECT $1, $2, window_start, split, -sum(amount)::bigint FROM gone
                 GROUP BY window_start, split
                 ORDER BY window_start, split
                 ON CONFLICT (tenant_id, budget_id, window_start, split)
                   DO UPDATE SET quantity = s.quantity + excluded.quantity
               )
               SELECT count(*) AS "count!" FROM gone"#,
            self.tenant.as_str(),
            budget,
            limit,
        )
        .fetch_one(&mut *transaction)
        .await
        .context(QuerySnafu {
            doing: "deleting a batch of a budget's charges",
        })?;
        let mut purged = BudgetsPurged {
            budgets: 0,
            charges: count(charges),
            spend_rows: 0,
        };
        if charges < limit {
            let deleted = Ledger::new(&mut transaction, self.tenant.clone(), self.now)
                .delete_budgets(&[budget.as_str()])
                .await?;
            purged.budgets = u64::try_from(deleted.budgets.len()).unwrap_or(u64::MAX);
            purged.charges += deleted.charges;
            purged.spend_rows = deleted.spend_rows;
        }
        transaction.commit().await.context(QuerySnafu {
            doing: "committing a batch of budgets",
        })?;
        Ok(Some(purged))
    }

    /// What purging every reservation made before `before` (all, if `None`) that `pins` leave,
    /// and every denial's record made before it, would delete, counted in one statement that
    /// changes nothing: the dry run. Its spend rows are those of ended windows every one of whose
    /// charges would go.
    pub async fn count_purgeable(
        &mut self,
        before: Option<Timestamp>,
        pins: &Pins,
    ) -> Result<Purged, LedgerError> {
        let row = sqlx::query!(
            r#"WITH pins AS (
                 SELECT * FROM unnest($3::text[], $4::bigint[]) AS p (budget_id, window_start)
               ), chosen AS (
                 SELECT r.id FROM reservations r
                 WHERE r.tenant_id = $1 AND r.reserved_at < $2
                   AND NOT EXISTS (
                     SELECT 1 FROM charges c
                     JOIN pins p ON p.budget_id = c.budget_id AND c.window_start >= p.window_start
                     WHERE c.tenant_id = r.tenant_id AND c.reservation_id = r.id
                   )
               ), doomed AS (
                 SELECT c.budget_id, c.window_start, c.split, c.reservation_id
                 FROM charges c JOIN chosen ON c.tenant_id = $1 AND c.reservation_id = chosen.id
               ), touched AS (
                 SELECT DISTINCT budget_id, window_start, split FROM doomed
               )
               SELECT (SELECT count(*) FROM chosen) AS "reservations!",
                      (SELECT count(*) FROM reservation_lines l JOIN chosen
                         ON l.tenant_id = $1 AND l.reservation_id = chosen.id) AS "lines!",
                      (SELECT count(*) FROM doomed) AS "charges!",
                      (SELECT count(*) FROM touched t
                       WHERE NOT EXISTS (SELECT 1 FROM pins p
                                         WHERE p.budget_id = t.budget_id
                                           AND t.window_start >= p.window_start)
                         AND NOT EXISTS (
                           SELECT 1 FROM charges c
                           WHERE c.tenant_id = $1 AND c.budget_id = t.budget_id
                             AND c.window_start = t.window_start AND c.split = t.split
                             AND c.reservation_id NOT IN (SELECT id FROM chosen)
                         )) AS "spend_rows!",
                      (SELECT count(*) FROM denials
                       WHERE tenant_id = $1 AND denied_at < $2) AS "denials!""#,
            self.tenant.as_str(),
            before.map_or(i64::MAX, Timestamp::get),
            &pins.budgets,
            &pins.starts,
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "counting what a purge would delete",
        })?;
        Ok(Purged {
            reservations: count(row.reservations),
            lines: count(row.lines),
            charges: count(row.charges),
            spend_rows: count(row.spend_rows),
            denials: count(row.denials),
        })
    }

    /// Where the tenant's kept spend starts: null when nothing was ever purged.
    pub async fn kept_since(&mut self) -> Result<Option<Timestamp>, LedgerError> {
        let kept = sqlx::query_scalar!(
            "SELECT kept_since FROM retention WHERE tenant_id = $1",
            self.tenant.as_str(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading where the kept spend starts",
        })?
        .flatten();
        kept.map(Timestamp::try_from)
            .transpose()
            .map_err(super::rows::invalid("where the kept spend starts"))
    }

    /// Every budget, archived ones too, by id.
    pub(super) async fn all_budgets(&mut self) -> Result<Vec<super::rows::Budget>, LedgerError> {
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
               FROM budgets b WHERE b.tenant_id = $1 ORDER BY b.id"#,
            self.tenant.as_str(),
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "listing budgets",
        })?;
        rows.into_iter().map(BudgetRow::decode).collect()
    }
}

/// A count Postgres returned, which is never negative.
fn count(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}
