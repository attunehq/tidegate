//! One tenant's ledger, for one call. It runs on the connection the tenant runner gives it,
//! inside the transaction the runner opened for a change, and never begins or commits itself,
//! except a reservation, which writes as a statement that commits alone, or in a transaction of
//! its own. Every method but the two that
//! find the caller takes a [`Grant`] of exactly the capability it needs, which only
//! `access::authorize` makes.
//!
//! Each method returns its success, or its declared domain error from
//! [`tidegate_domain::errors`] (an ordinary answer: the transaction commits), or a
//! [`LedgerError`], which fails the call with a 500 and rolls the transaction back.
//!
//! No call locks the tenant. Each fact two calls could race on has a home that holds it
//! (DESIGN.md, "Concurrency"): a number that must stay within a bound is one row moved by a
//! guarded `x = x + n` (a budget's spend in a window and split, an organization's admin count and
//! last change); a fact about another row is a constraint (a reservation's id, a meter or app
//! still existing, a budget in micro-dollars having a first price); and a value recomputed from
//! other rows is made right by the reconciling job (`reconcile`). A change reads what it needs,
//! decides, and writes; a race its reads lost ends in the constraint's refusal, a 500 that says
//! the tenant changed meanwhile. One race has none of those homes: a reservation that read its
//! budgets before a new one was defined. A reservation writes only if the tenant's last change is
//! the one it read, and defining a budget fences reservations off before it commits
//! ([`Ledger::write_history`]), so the reservation either commits first, and the new budget's
//! own pass counts it, or plans again, with the new budget.
//!
//! - `budgets`: defining, reading, limiting, and removing budgets, changing their alerts, and a
//!   budget's state.
//! - `alerts`: a member's own alert setting, the organization's alert address and its
//!   confirmation, and the job that checks every active budget's alerts and mails what fired.
//! - `slack`: the Slack channels an organization's alerts and access changes are posted to, and
//!   adding one through Slack. An access change's posts are queued as its history is written
//!   ([`Ledger::write_history`]).
//! - `github`: an organization's GitHub connections: connecting, their settings, and
//!   disconnecting.
//! - `reconcile`: the job that makes each budget's charges agree with its reservation lines.
//! - `purge`: deleting a tenant's spend, a batch at a time, never from a current window, and a
//!   whole tenant's budgets, for purging the tenant.
//! - `reserve`: reserving and settling, and recording what was spent without a reservation.
//! - `spend`: the spend report.
//! - `rows`: decoding rows through today's value rules.

mod alerts;
mod budgets;
mod github;
mod invitations;
mod purge;
mod reconcile;
mod reserve;
mod rows;
mod slack;
mod spend;

use std::collections::BTreeSet;

use snafu::{ResultExt, Snafu};
use sqlx::PgConnection;
use sqlx::types::Json;
use tidegate_domain::access::{
    Audit, Caller, Capability, Define, Found, Grant, Keys, Leave, Members, Read, UsedKey,
};
use tidegate_domain::defaults::Revision;
use tidegate_domain::ending::erased_subject;
use tidegate_domain::errors::{
    AddMemberError, AppHasKeys, AppHasSpend, AppNotFound, CreateKeyError, DefineMeterError,
    KeyNotFound, LastAdmin, MemberConflict, MemberNotFound, MeterConflict, MeterHasSpend,
    MeterNotFound, PriceConflict, PriceInUse, PriceNotFound, RemoveAppError, RemoveMemberError,
    RemoveMeterError, RemovePriceError, RevokeKeyError, SetMemberRoleError, SetPriceError,
    SpendReportTooLarge, UnknownApp, UnknownMeter,
};
use tidegate_domain::ids::{
    AppId, BudgetId, EnvironmentId, KeyHash, KeyId, KeyName, MeterId, PersonId, SlackChannelId,
    SlackWorkspaceId, TenantId, Vendor, VendorMeter,
};
use tidegate_domain::model::{
    Actor, AddedMember, ApiKey, AppDefinition, Change, DeploymentEntry, EffectivePrice,
    HistoryEntry, HistoryPage, KeyDescription, KeyRequest, Member, MemberDescription,
    MeterDefinition, NewMember, Newcomer, PersonRole, Price,
};
use tidegate_domain::num::{MAX_SAFE, SafeInt, Timestamp};
use tidegate_domain::rules::history::{HISTORY_ROWS, history_page};
use tidegate_domain::rules::slack::{AccessPost, Named, access_post};
use tidegate_domain::site::Origin;

use crate::accounts::find_or_make_github_person;
use crate::slack::{PostKind, QueuedPost, enqueue_posts};

pub use self::alerts::{AlertsChecked, Deliveries, check_alerts, confirm_alert_address};
pub(crate) use self::budgets::{FastBudgets, Schedules};
pub use self::invitations::{Invitation, Mailed, mail_invitation};
pub use self::purge::{Batch, BudgetsPurged, Cursor, Pins};
pub use self::reconcile::{
    AUDIT_AFTER_MS, CLOCK_SKEW_MS, LEASE_MS, Outcome, Passes, SETTLE_MS, Turn, reconcile_next,
};
pub(crate) use self::reserve::FastReserve;
pub use self::reserve::RecordError;
use self::rows::{PriceRow, invalid, json, key_role, person_role};
pub(crate) use self::rows::{Stated, TierColumns};
pub use self::slack::{StartedInstall, take_slack_install};

/// Why a ledger call failed. Each is a 500 for the call, and its transaction rolls back.
#[derive(Debug, Snafu)]
pub enum LedgerError {
    /// A statement failed: a lock or statement timeout, a deadlock, or a constraint refusing a
    /// write that lost a race with another call, which changed the tenant meanwhile.
    #[snafu(display("the ledger failed while {doing}"))]
    Query {
        /// What the ledger was doing, such as `writing a reservation`.
        doing: &'static str,
        /// The failure.
        source: sqlx::Error,
    },
    /// A row broke one of today's value rules.
    #[snafu(display("the ledger read {what} that breaks a value rule: {message}"))]
    InvalidRow {
        /// What was read, such as `a budget's labels`.
        what: &'static str,
        /// The rule it broke.
        message: String,
    },
    /// A statement that always returns a row returned none, or a row another call wrote was
    /// gone when this one read it.
    #[snafu(display("the ledger found no {what}, though it must exist"))]
    MissingRow {
        /// What was missing, such as `budget just defined`.
        what: &'static str,
    },
    /// Finding or making the person an admin added by their GitHub account failed.
    #[snafu(display("the ledger couldn't find or make the person to add"))]
    Person {
        /// The failure.
        source: Box<crate::accounts::AccountsError>,
    },
    /// A spend report grew too large to answer. The tenant's call answers it as the operation's
    /// own error; it is the ledger's failure only so that its connection is closed.
    #[snafu(display("the spend report is too large to answer"))]
    SpendReportTooLarge {
        /// The error to answer.
        refusal: SpendReportTooLarge,
    },
    /// A settlement found a line a budget in micro-dollars counts reserved while its meter had
    /// no price. A reservation such a budget would count without a price is refused, the job
    /// skips such a line rather than charging it, and a budget's first price can't be removed,
    /// so this is a broken invariant.
    #[snafu(display("reservation {reservation} has a line a budget in micro-dollars can't price"))]
    UnpricedCharge {
        /// The reservation being settled.
        reservation: String,
    },
}

/// `MAX_SAFE` as the `bigint` the history's first page reads before.
const NEWEST: i64 = MAX_SAFE.cast_signed();

/// How often a key's last use is recorded, at most: once a minute, in milliseconds.
pub(crate) const KEY_USE_EVERY: i64 = 60_000;

/// How many times a call that defines or adds a row tries, when each time its insert finds the
/// row there and a concurrent removal ends it before the call reads it back. Such an insert
/// (`ON CONFLICT DO NOTHING`) locks nothing it finds, so the call then comes after the removal
/// and inserts again; each retry needs another removal to commit in that moment, so a few are
/// plenty. Past them the call fails, having changed nothing.
pub(super) const INSERT_TRIES: usize = 4;

/// One tenant's ledger for one call: the call's connection, the tenant, the one moment the call
/// happens at, and the changes the call has made, which the runner writes to the history last,
/// just before it commits.
pub struct Ledger<'c> {
    conn: &'c mut PgConnection,
    tenant: TenantId,
    now: Timestamp,
    changes: Vec<Noted>,
    /// Whether the call's history write fences reservations off first (see
    /// [`Ledger::write_history`]): set by a change a reservation must not slip past, defining a
    /// budget.
    fences: bool,
    /// Tidegate's origin, which the posts of the call's access changes link to, when the
    /// deployment posts to Slack; `None`, and they aren't posted ([`Ledger::write_history`]).
    slack: Option<Origin>,
}

/// A change the call made, for the history, and whether it changes who has access to the
/// organization, so the Slack channels that get access changes are told of it.
struct Noted {
    /// The change.
    change: Change,
    /// Whether it is an access change: one of Tidegate's own ([`Change::changes_access`]), or a
    /// deployment's entry marked one ([`DeploymentEntry::access_change`]).
    access: bool,
}

impl Noted {
    /// One of Tidegate's own changes, an access change if it is one.
    fn own(change: Change) -> Self {
        let access = change.changes_access();
        Self { change, access }
    }
}

impl<'c> Ledger<'c> {
    /// The ledger of `tenant`, on `conn`, at `now`, posting none of its access changes to
    /// Slack.
    pub fn new(conn: &'c mut PgConnection, tenant: TenantId, now: Timestamp) -> Self {
        Self {
            conn,
            tenant,
            now,
            changes: Vec::new(),
            fences: false,
            slack: None,
        }
    }

    /// The same ledger, posting its access changes to the organization's Slack channels that get
    /// them, linking to `origin`, when given: the deployment posts to Slack.
    #[must_use]
    pub fn posting_to_slack(self, origin: Option<Origin>) -> Self {
        Self {
            slack: origin,
            ..self
        }
    }

    /// The tenant whose ledger this is.
    pub fn tenant(&self) -> &TenantId {
        &self.tenant
    }

    /// The moment the call happens at.
    pub fn now(&self) -> Timestamp {
        self.now
    }

    /// The call's connection.
    pub fn connection(&mut self) -> &mut PgConnection {
        self.conn
    }

    /// What the tenant's records say of `caller`, in one statement: a person's role, or the key
    /// with their hash (recording its use).
    pub async fn find_caller(&mut self, caller: &Caller) -> Result<Found, LedgerError> {
        match caller {
            Caller::Key(hash) => self.use_key(hash).await.map(Found::Key),
            Caller::Person { person, .. } => {
                self.membership(person, false).await.map(Found::Person)
            }
        }
    }

    /// The tenant's key with this hash, recording that it was used now if it hasn't been in the
    /// last minute, even if its role then refuses the call. `None` if no key of the tenant's has
    /// it.
    pub async fn use_key(&mut self, hash: &KeyHash) -> Result<Option<UsedKey>, LedgerError> {
        self.use_key_record(hash)
            .await
            .map(|found| found.map(|(used, _)| used))
    }

    /// As [`Self::use_key`], also answering the key's `last_used_at` timestamp after the update
    /// so the replica cache knows when the next once-a-minute update is due.
    pub(crate) async fn use_key_record(
        &mut self,
        hash: &KeyHash,
    ) -> Result<Option<(UsedKey, Option<i64>)>, LedgerError> {
        let row = sqlx::query!(
            "WITH touched AS (
               UPDATE api_keys SET last_used_at = $3
               WHERE tenant_id = $1 AND hash = $2
                 AND (last_used_at IS NULL OR last_used_at < $3 - $4::bigint)
               RETURNING last_used_at
             )
             SELECT id, role, app_id, environment,
                    coalesce((SELECT last_used_at FROM touched), last_used_at) AS last_used_at
             FROM api_keys
             WHERE tenant_id = $1 AND hash = $2",
            self.tenant.as_str(),
            hash.as_str(),
            self.now.get(),
            KEY_USE_EVERY,
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "finding the caller's key",
        })?;
        row.map(|row| {
            Ok((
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
        .transpose()
    }

    /// The person's role in the tenant, if they are a member. With `share`, inside a change's
    /// transaction, it holds their membership row with `FOR SHARE` until the change commits, so
    /// their demotion or removal waits for the change, and the change can't commit after it.
    pub async fn membership(
        &mut self,
        person: &PersonId,
        share: bool,
    ) -> Result<Option<PersonRole>, LedgerError> {
        let role = if share {
            sqlx::query_scalar!(
                "SELECT role FROM memberships WHERE tenant_id = $1 AND person_id = $2 FOR SHARE",
                self.tenant.as_str(),
                person.as_str(),
            )
            .fetch_optional(&mut *self.conn)
            .await
        } else {
            sqlx::query_scalar!(
                "SELECT role FROM memberships WHERE tenant_id = $1 AND person_id = $2",
                self.tenant.as_str(),
                person.as_str(),
            )
            .fetch_optional(&mut *self.conn)
            .await
        }
        .context(QuerySnafu {
            doing: "finding the caller's membership",
        })?;
        role.as_deref().map(person_role).transpose()
    }

    /// The tenant's apps, by id, verifying `key` in the same statement (`None` if revoked).
    pub(crate) async fn apps_for_key(
        &mut self,
        _grant: &Grant<Read>,
        key: &KeyHash,
    ) -> Result<Option<Vec<AppDefinition>>, LedgerError> {
        let row = sqlx::query!(
            r#"WITH caller AS (
                 SELECT 1 FROM api_keys WHERE tenant_id = $1 AND hash = $2
               )
               SELECT EXISTS (SELECT 1 FROM caller) AS "caller!",
                      ARRAY(SELECT a.id FROM apps a, caller
                            WHERE a.tenant_id = $1 ORDER BY a.id) AS "ids!""#,
            self.tenant.as_str(),
            key.as_str(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "listing apps",
        })?;
        if !row.caller {
            return Ok(None);
        }
        row.ids
            .iter()
            .map(|id| {
                Ok(AppDefinition {
                    id: AppId::parse(id).map_err(invalid("an app's id"))?,
                })
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    }

    /// The tenant's environments, verifying `key` in the same statement (`None` if revoked).
    pub(crate) async fn environments_for_key(
        &mut self,
        _grant: &Grant<Read>,
        key: &KeyHash,
    ) -> Result<Option<Vec<EnvironmentId>>, LedgerError> {
        let production = EnvironmentId::production();
        let row = sqlx::query!(
            r#"WITH RECURSIVE caller AS (
                 SELECT 1 FROM api_keys WHERE tenant_id = $1 AND hash = $2
               ), spent (environment) AS (
                 SELECT min(r.environment) FROM reservations r, caller WHERE r.tenant_id = $1
                 UNION ALL
                 SELECT (SELECT min(r.environment) FROM reservations r
                         WHERE r.tenant_id = $1 AND r.environment > spent.environment)
                 FROM spent WHERE spent.environment IS NOT NULL
               ), all_envs AS (
                 SELECT $3::text COLLATE "C" AS environment FROM caller
                 UNION SELECT environment FROM api_keys WHERE tenant_id = $1
                   AND EXISTS (SELECT 1 FROM caller)
                 UNION SELECT environment FROM budgets
                   WHERE tenant_id = $1 AND environment IS NOT NULL
                     AND EXISTS (SELECT 1 FROM caller)
                 UNION SELECT environment FROM spent WHERE environment IS NOT NULL
               )
               SELECT EXISTS (SELECT 1 FROM caller) AS "caller!",
                      ARRAY(SELECT environment FROM all_envs ORDER BY environment) AS "names!""#,
            self.tenant.as_str(),
            key.as_str(),
            production.as_str(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "listing environments",
        })?;
        if !row.caller {
            return Ok(None);
        }
        row.names
            .iter()
            .map(|name| EnvironmentId::parse(name).map_err(invalid("an environment")))
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    }

    /// The tenant's meters, by id, verifying `key` in the same statement (`None` if revoked).
    pub(crate) async fn meters_for_key(
        &mut self,
        _grant: &Grant<Read>,
        key: &KeyHash,
    ) -> Result<Option<Vec<MeterDefinition>>, LedgerError> {
        let rows = sqlx::query!(
            r#"WITH caller AS (
                 SELECT 1 FROM api_keys WHERE tenant_id = $1 AND hash = $2
               )
               (SELECT '' AS "id!", '' AS "vendor!", '' AS "vendor_meter!", false AS "is_row!"
                FROM caller)
               UNION ALL
               (SELECT m.id, m.vendor, m.vendor_meter, true
                FROM meters m
                WHERE m.tenant_id = $1 AND EXISTS (SELECT 1 FROM caller)
                ORDER BY m.id)"#,
            self.tenant.as_str(),
            key.as_str(),
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "listing meters",
        })?;
        if rows.is_empty() {
            return Ok(None);
        }
        rows.into_iter()
            .filter(|row| row.is_row)
            .map(|row| meter_of(&row.id, &row.vendor, &row.vendor_meter))
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    }

    /// Every price in effect, verifying `key` in the same statement (`None` if revoked).
    pub(crate) async fn prices_for_key(
        &mut self,
        _grant: &Grant<Read>,
        key: &KeyHash,
    ) -> Result<Option<Vec<EffectivePrice>>, LedgerError> {
        let row = sqlx::query!(
            r#"WITH caller AS (
                 SELECT 1 FROM api_keys WHERE tenant_id = $1 AND hash = $2
               )
               SELECT EXISTS (SELECT 1 FROM caller) AS "caller!",
                      coalesce((
                        SELECT json_agg(json_build_object(
                          'meter_id', p.meter_id, 'starts_at', p.starts_at,
                          'microdollars', p.microdollars, 'units', p.units, 'listed', p.listed,
                          'tier_meters', p.tier_meters, 'tier_from', p.tier_from,
                          'tier_microdollars', p.tier_microdollars, 'tier_units', p.tier_units
                        ) ORDER BY p.meter_id, p.starts_at)
                        FROM tenant_prices p, caller
                        WHERE p.tenant_id = $1
                      ), '[]') AS "prices!: Json<Vec<PriceRow>>""#,
            self.tenant.as_str(),
            key.as_str(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "listing prices",
        })?;
        if !row.caller {
            return Ok(None);
        }
        row.prices
            .0
            .into_iter()
            .map(PriceRow::effective)
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    }

    /// Where the tenant's kept spend starts, verifying `key` in the same statement (`None` if
    /// revoked).
    pub(crate) async fn retention_for_key(
        &mut self,
        _grant: &Grant<Read>,
        key: &KeyHash,
    ) -> Result<Option<Option<Timestamp>>, LedgerError> {
        let row = sqlx::query!(
            r#"WITH caller AS (
                 SELECT 1 FROM api_keys WHERE tenant_id = $1 AND hash = $2
               )
               SELECT EXISTS (SELECT 1 FROM caller) AS "caller!",
                      (SELECT r.kept_since FROM retention r, caller WHERE r.tenant_id = $1)
                        AS kept_since"#,
            self.tenant.as_str(),
            key.as_str(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading where the kept spend starts",
        })?;
        if !row.caller {
            return Ok(None);
        }
        row.kept_since
            .map(Timestamp::try_from)
            .transpose()
            .map_err(invalid("where the kept spend starts"))
            .map(Some)
    }

    /// The tenant's apps, by id (§5.1).
    pub async fn apps(&mut self, _grant: &Grant<Read>) -> Result<Vec<AppDefinition>, LedgerError> {
        let ids = sqlx::query_scalar!(
            "SELECT id FROM apps WHERE tenant_id = $1 ORDER BY id",
            self.tenant.as_str(),
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "listing apps",
        })?;
        ids.iter()
            .map(|id| {
                Ok(AppDefinition {
                    id: AppId::parse(id).map_err(invalid("an app's id"))?,
                })
            })
            .collect()
    }

    /// Defines an app, or finds it defined (§5.2).
    pub async fn define_app(
        &mut self,
        grant: &Grant<Define>,
        app: &AppDefinition,
    ) -> Result<AppDefinition, LedgerError> {
        let added = sqlx::query_scalar!(
            "INSERT INTO apps (tenant_id, id) VALUES ($1, $2) ON CONFLICT DO NOTHING RETURNING id",
            self.tenant.as_str(),
            app.id.as_str(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "defining an app",
        })?;
        if added.is_some() {
            self.record(grant, Change::AppDefined { app: app.clone() });
        }
        Ok(app.clone())
    }

    /// Removes an app and its budgets, unless reservations or keys are its (§5.3). A
    /// reservation or key made for it meanwhile makes its removal fail: the tenant changed.
    pub async fn remove_app(
        &mut self,
        grant: &Grant<Define>,
        id: &AppId,
    ) -> Result<Result<(), RemoveAppError>, LedgerError> {
        let found = sqlx::query!(
            r#"SELECT EXISTS (SELECT 1 FROM apps WHERE tenant_id = $1 AND id = $2) AS "app!",
                      EXISTS (SELECT 1 FROM reservations WHERE tenant_id = $1 AND app_id = $2)
                        AS "spent!",
                      EXISTS (SELECT 1 FROM api_keys WHERE tenant_id = $1 AND app_id = $2)
                        AS "keys!""#,
            self.tenant.as_str(),
            id.as_str(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "checking an app",
        })?;
        if !found.app {
            return Ok(Err(RemoveAppError::AppNotFound(AppNotFound {
                id: id.clone(),
            })));
        }
        if found.spent {
            return Ok(Err(RemoveAppError::AppHasSpend(AppHasSpend {
                id: id.clone(),
            })));
        }
        if found.keys {
            return Ok(Err(RemoveAppError::AppHasKeys(AppHasKeys {
                id: id.clone(),
            })));
        }
        // Each budget goes with its spend, and the history records each removal.
        let budgets = self.budgets_of_app(id).await?;
        self.remove_budgets(grant, budgets).await?;
        sqlx::query!(
            "DELETE FROM apps WHERE tenant_id = $1 AND id = $2",
            self.tenant.as_str(),
            id.as_str(),
        )
        .execute(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "removing an app",
        })?;
        self.record(
            grant,
            Change::AppRemoved {
                app: AppDefinition { id: id.clone() },
            },
        );
        Ok(Ok(()))
    }

    /// Production and every environment a key, budget, or reservation names, by name (§5.4).
    pub async fn environments(
        &mut self,
        _grant: &Grant<Read>,
    ) -> Result<Vec<EnvironmentId>, LedgerError> {
        let production = EnvironmentId::production();
        // The environments reservations name are found by skipping through
        // `reservations_by_environment`, from each one to the next past it, one probe of the
        // index for each, however many reservations there are: Postgres has no skip scan of its
        // own, so a plain `SELECT environment FROM reservations` reads every reservation's entry.
        // The index is there for this query.
        let names = sqlx::query_scalar!(
            r#"WITH RECURSIVE spent (environment) AS (
                 SELECT min(environment) FROM reservations WHERE tenant_id = $1
                 UNION ALL
                 SELECT (SELECT min(r.environment) FROM reservations r
                         WHERE r.tenant_id = $1 AND r.environment > spent.environment)
                 FROM spent WHERE spent.environment IS NOT NULL
               )
               SELECT $2::text COLLATE "C" AS "environment!"
               UNION SELECT environment FROM api_keys WHERE tenant_id = $1
               UNION SELECT environment FROM budgets
                 WHERE tenant_id = $1 AND environment IS NOT NULL
               UNION SELECT environment FROM spent WHERE environment IS NOT NULL
               ORDER BY 1"#,
            self.tenant.as_str(),
            production.as_str(),
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "listing environments",
        })?;
        names
            .iter()
            .map(|name| EnvironmentId::parse(name).map_err(invalid("an environment")))
            .collect()
    }

    /// The tenant's meters, by id (§5.5).
    pub async fn meters(
        &mut self,
        _grant: &Grant<Read>,
    ) -> Result<Vec<MeterDefinition>, LedgerError> {
        let rows = sqlx::query!(
            "SELECT id, vendor, vendor_meter FROM meters WHERE tenant_id = $1 ORDER BY id",
            self.tenant.as_str(),
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "listing meters",
        })?;
        rows.iter()
            .map(|row| meter_of(&row.id, &row.vendor, &row.vendor_meter))
            .collect()
    }

    /// Defines a meter, or finds it defined the same way (§5.6).
    pub async fn define_meter(
        &mut self,
        grant: &Grant<Define>,
        meter: &MeterDefinition,
    ) -> Result<Result<MeterDefinition, DefineMeterError>, LedgerError> {
        // A removal of the meter can end the one the insert finds before it is read back
        // ([`INSERT_TRIES`]).
        for _ in 0..INSERT_TRIES {
            let added = sqlx::query_scalar!(
                "INSERT INTO meters (tenant_id, id, vendor, vendor_meter) VALUES ($1, $2, $3, $4)
                 ON CONFLICT DO NOTHING RETURNING id",
                self.tenant.as_str(),
                meter.id.as_str(),
                meter.vendor.as_str(),
                meter.vendor_meter.as_str(),
            )
            .fetch_optional(&mut *self.conn)
            .await
            .context(QuerySnafu {
                doing: "defining a meter",
            })?;
            if added.is_some() {
                self.record(
                    grant,
                    Change::MeterDefined {
                        meter: meter.clone(),
                    },
                );
                return Ok(Ok(meter.clone()));
            }
            if let Some(stored) = self.meter(&meter.id).await? {
                return Ok(if stored == *meter {
                    Ok(stored)
                } else {
                    Err(DefineMeterError::MeterConflict(MeterConflict {
                        id: meter.id.clone(),
                    }))
                });
            }
        }
        MissingRowSnafu {
            what: "meter a definition found, on every try",
        }
        .fail()
    }

    /// Removes a meter with its budgets and prices, unless a reservation charged it (§5.7). A
    /// reservation on it, or a budget counting it, made meanwhile makes its removal fail: the
    /// tenant changed.
    pub async fn remove_meter(
        &mut self,
        grant: &Grant<Define>,
        id: &MeterId,
    ) -> Result<Result<(), RemoveMeterError>, LedgerError> {
        // Any reservation line, settled or not, whether or not a budget counted it.
        let found = sqlx::query!(
            r#"SELECT m.id, m.vendor, m.vendor_meter,
                      EXISTS (SELECT 1 FROM reservation_lines
                              WHERE tenant_id = $1 AND meter_id = $2) AS "spent!"
               FROM meters m WHERE m.tenant_id = $1 AND m.id = $2"#,
            self.tenant.as_str(),
            id.as_str(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "checking a meter",
        })?;
        let Some(found) = found else {
            return Ok(Err(RemoveMeterError::MeterNotFound(MeterNotFound {
                id: id.clone(),
            })));
        };
        if found.spent {
            return Ok(Err(RemoveMeterError::MeterHasSpend(MeterHasSpend {
                id: id.clone(),
            })));
        }
        let meter = meter_of(&found.id, &found.vendor, &found.vendor_meter)?;
        // Budgets by id, then prices by start, each recorded in the history as its own removal.
        let budgets = self.budgets_of_meter(id).await?;
        self.remove_budgets(grant, budgets).await?;
        let prices = sqlx::query_as!(
            PriceRow,
            r#"WITH gone AS (
                 DELETE FROM prices WHERE tenant_id = $1 AND meter_id = $2
                 RETURNING meter_id, starts_at, microdollars, units, tier_meters, tier_from,
                           tier_microdollars, tier_units
               ), meter AS (
                 DELETE FROM meters WHERE tenant_id = $1 AND id = $2
               )
               SELECT meter_id AS "meter_id!", starts_at AS "starts_at!",
                      microdollars AS "microdollars!", units AS "units!", false AS "listed!",
                      tier_meters, tier_from, tier_microdollars, tier_units
               FROM gone ORDER BY starts_at"#,
            self.tenant.as_str(),
            id.as_str(),
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "removing a meter",
        })?;
        for price in prices {
            self.record(
                grant,
                Change::PriceRemoved {
                    price: price.decode()?,
                },
            );
        }
        self.record(grant, Change::MeterRemoved { meter });
        Ok(Ok(()))
    }

    /// Every price in effect, the tenant's own and list prices, by meter, then start (§5.8).
    pub async fn prices(
        &mut self,
        _grant: &Grant<Read>,
    ) -> Result<Vec<EffectivePrice>, LedgerError> {
        self.price_rows()
            .await?
            .into_iter()
            .map(PriceRow::effective)
            .collect()
    }

    /// Every price in effect of every meter, by meter, then start, as stored.
    async fn price_rows(&mut self) -> Result<Vec<PriceRow>, LedgerError> {
        sqlx::query_as!(
            PriceRow,
            r#"SELECT meter_id AS "meter_id!", starts_at AS "starts_at!",
                      microdollars AS "microdollars!", units AS "units!", listed AS "listed!",
                      tier_meters, tier_from, tier_microdollars, tier_units
               FROM tenant_prices WHERE tenant_id = $1 ORDER BY meter_id, starts_at"#,
            self.tenant.as_str(),
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "listing prices",
        })
    }

    /// Sets a price, or finds it set the same way (§5.9). Answers the stored price, and the
    /// budgets to pass over once the change commits.
    ///
    /// Spend in units is priced when it is read, so it follows the new price at once. The budgets
    /// in micro-dollars that count the meter are marked due, and recount the lines reserved in
    /// the price's time at it on their next pass, which the call runs after it commits if the
    /// price has started. A price before a meter's first becomes the one such a budget holds.
    pub async fn set_price(
        &mut self,
        grant: &Grant<Define>,
        price: &Price,
    ) -> Result<Result<(Price, Passes), SetPriceError>, LedgerError> {
        // `lowered` takes the meter's budget meters in budget order, before any budget is taken
        // (by the mark, in its own statement), the one order every writer of both shares. A
        // budget holding its meter's list prices (a null `price_from`) holds from the first.
        // A removal of the price, or of its meter, can end the one the insert finds before it is
        // read back ([`INSERT_TRIES`]); the meter's then gone is unknown. `missing` is the first
        // of the tiers' meters the tenant hasn't defined, which refuses the price as for an
        // unknown meter: a step that counts a meter no reservation can name would never apply.
        // A tiers' meter removed later only counts nothing, so it is not held.
        let tiers = TierColumns::of(price);
        let mut tries = 0;
        loop {
            tries += 1;
            let set = sqlx::query!(
                r#"WITH missing AS (
                     SELECT t.id FROM unnest($6::text[]) AS t (id)
                     WHERE NOT EXISTS (SELECT 1 FROM meters m WHERE m.tenant_id = $1 AND m.id = t.id)
                     ORDER BY t.id COLLATE "C" LIMIT 1
                   ), meter AS (
                     SELECT 1 FROM meters WHERE tenant_id = $1 AND id = $2
                   ), added AS (
                     INSERT INTO prices (tenant_id, meter_id, starts_at, microdollars, units,
                                         tier_meters, tier_from, tier_microdollars, tier_units)
                     SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9 FROM meter
                     WHERE NOT EXISTS (SELECT 1 FROM missing)
                     ON CONFLICT DO NOTHING RETURNING starts_at
                   ), listed AS (
                     SELECT min(starts_at) AS first FROM default_prices WHERE meter_id = $2
                   ), lowered AS (
                     SELECT bm.budget_id FROM budget_meters bm, added, listed
                     WHERE bm.tenant_id = $1 AND bm.meter_id = $2
                       AND coalesce(bm.price_from, listed.first) > added.starts_at
                     ORDER BY bm.budget_id COLLATE "C" FOR NO KEY UPDATE OF bm
                   ), moved AS (
                     UPDATE budget_meters bm SET price_from = $3 FROM lowered k, listed
                     WHERE bm.tenant_id = $1 AND bm.meter_id = $2 AND bm.budget_id = k.budget_id
                       AND coalesce(bm.price_from, listed.first) > $3
                   )
                   SELECT EXISTS (SELECT 1 FROM meter) AS "known!",
                          (SELECT id FROM missing) AS missing,
                          EXISTS (SELECT 1 FROM added) AS "added!""#,
                self.tenant.as_str(),
                price.meter.as_str(),
                price.starts_at.get(),
                price.microdollars.as_i64(),
                price.units.as_i64(),
                tiers.meters.as_deref() as Option<&[&str]>,
                tiers.from.as_deref(),
                tiers.microdollars.as_deref(),
                tiers.units.as_deref(),
            )
            .fetch_one(&mut *self.conn)
            .await
            .context(QuerySnafu {
                doing: "setting a price",
            })?;
            if !set.known {
                return Ok(Err(SetPriceError::UnknownMeter(UnknownMeter {
                    meter: price.meter.clone(),
                })));
            }
            if let Some(missing) = set.missing {
                return Ok(Err(SetPriceError::UnknownMeter(UnknownMeter {
                    meter: MeterId::parse(&missing).map_err(invalid("a price's tier meter"))?,
                })));
            }
            if set.added {
                break;
            }
            if let Some(stored) = self.price(&price.meter, price.starts_at).await? {
                return Ok(if stored == *price {
                    Ok((stored, Passes::none()))
                } else {
                    Err(SetPriceError::PriceConflict(PriceConflict {
                        meter: price.meter.clone(),
                        starts_at: price.starts_at,
                    }))
                });
            }
            if tries == INSERT_TRIES {
                return MissingRowSnafu {
                    what: "price a change found, on every try",
                }
                .fail();
            }
        }
        let passes = self.mark_due(&price.meter, price.starts_at).await?;
        self.record(
            grant,
            Change::PriceSet {
                price: price.clone(),
            },
        );
        Ok(Ok((price.clone(), passes)))
    }

    /// Removes a price (§5.10), so the meter's price before it lasts until the one after it
    /// starts. Answers the removed price, and the budgets to pass over once the change commits.
    ///
    /// The budgets in micro-dollars that count the meter are marked due, and recount the spend
    /// in its time at the price that now covers it. The price such a budget holds (its meter's
    /// first, when it was defined) stays while the budget counts the meter, since the spend in its
    /// time would have none: that is the foreign key from `budget_meters`, checked here first.
    pub async fn remove_price(
        &mut self,
        grant: &Grant<Define>,
        meter: &MeterId,
        starts_at: Timestamp,
    ) -> Result<Result<(Price, Passes), RemovePriceError>, LedgerError> {
        let removed = sqlx::query!(
            r#"WITH held AS (
                 SELECT budget_id FROM budget_meters
                 WHERE tenant_id = $1 AND meter_id = $2 AND price_from = $3
                 ORDER BY budget_id LIMIT 1
               ), gone AS (
                 DELETE FROM prices WHERE tenant_id = $1 AND meter_id = $2 AND starts_at = $3
                   AND NOT EXISTS (SELECT 1 FROM held)
                 RETURNING microdollars, units, tier_meters, tier_from, tier_microdollars,
                           tier_units
               )
               SELECT (SELECT budget_id FROM held) AS held,
                      (SELECT microdollars FROM gone) AS microdollars,
                      (SELECT units FROM gone) AS units,
                      (SELECT tier_meters FROM gone) AS tier_meters,
                      (SELECT tier_from FROM gone) AS tier_from,
                      (SELECT tier_microdollars FROM gone) AS tier_microdollars,
                      (SELECT tier_units FROM gone) AS tier_units"#,
            self.tenant.as_str(),
            meter.as_str(),
            starts_at.get(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "removing a price",
        })?;
        if let Some(budget) = removed.held {
            return Ok(Err(RemovePriceError::PriceInUse(PriceInUse {
                meter: meter.clone(),
                starts_at,
                budget: BudgetId::parse(&budget).map_err(invalid("a budget's id"))?,
            })));
        }
        let (Some(microdollars), Some(units)) = (removed.microdollars, removed.units) else {
            return Ok(Err(RemovePriceError::PriceNotFound(PriceNotFound {
                meter: meter.clone(),
                starts_at,
            })));
        };
        let price = PriceRow {
            meter_id: meter.as_str().to_owned(),
            starts_at: starts_at.get(),
            microdollars,
            units,
            listed: false,
            tier_meters: removed.tier_meters,
            tier_from: removed.tier_from,
            tier_microdollars: removed.tier_microdollars,
            tier_units: removed.tier_units,
        }
        .decode()?;
        let passes = self.mark_due(meter, starts_at).await?;
        self.record(
            grant,
            Change::PriceRemoved {
                price: price.clone(),
            },
        );
        Ok(Ok((price, passes)))
    }

    /// Marks every budget in micro-dollars that counts `meter`, archived ones included, due for a
    /// pass, taking them in id order, in a statement of its own after any of their budget meters
    /// (the one order between the tables every writer shares). The job claims them only from
    /// `SETTLE_MS` on: a reservation that priced its lines before this commits may write them
    /// after, and a pass that read its lines before then would miss it. Each mark counts, so a
    /// pass under way clears none made after it began. Answers the passes to run once the change
    /// commits, which reprice what has committed but leave the budgets due for the job: none for a
    /// price that starts later, which nothing reserved yet falls in.
    async fn mark_due(
        &mut self,
        meter: &MeterId,
        starts_at: Timestamp,
    ) -> Result<Passes, LedgerError> {
        let ids = sqlx::query_scalar!(
            r#"UPDATE budgets b
               SET reconcile_due = true, due_at = $3::bigint + $4, due_marks = b.due_marks + 1
               FROM (SELECT d.tenant_id, d.id FROM budgets d
                     WHERE d.tenant_id = $1 AND d.meter_id IS NULL
                       AND EXISTS (SELECT 1 FROM budget_meters bm
                                   WHERE bm.tenant_id = $1 AND bm.budget_id = d.id
                                     AND bm.meter_id = $2)
                     ORDER BY d.id COLLATE "C" FOR NO KEY UPDATE OF d) due
               WHERE b.tenant_id = due.tenant_id AND b.id = due.id
               RETURNING b.id"#,
            self.tenant.as_str(),
            meter.as_str(),
            self.now.get(),
            SETTLE_MS,
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "marking budgets to reprice",
        })?;
        if starts_at > self.now {
            return Ok(Passes::none());
        }
        ids.iter()
            .map(|id| BudgetId::parse(id).map_err(invalid("a budget's id")))
            .collect::<Result<Vec<_>, _>>()
            .map(Passes::repricing)
    }

    /// The tenant's keys, oldest first, never their hashes (§5.18).
    pub async fn keys(&mut self, _grant: &Grant<Audit>) -> Result<Vec<ApiKey>, LedgerError> {
        let rows = sqlx::query!(
            "SELECT id, name, role, app_id, environment, created_at, last_used_at FROM api_keys
             WHERE tenant_id = $1 ORDER BY created_at, id",
            self.tenant.as_str(),
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "listing keys",
        })?;
        rows.into_iter()
            .map(|row| {
                let key = key_of(
                    &row.id,
                    &row.name,
                    &row.role,
                    row.app_id.as_deref(),
                    &row.environment,
                )?;
                Ok(ApiKey {
                    id: key.id,
                    name: key.name,
                    role: key.role,
                    app: key.app,
                    environment: key.environment,
                    created_at: Timestamp::try_from(row.created_at)
                        .map_err(invalid("a key's creation"))?,
                    last_used_at: row
                        .last_used_at
                        .map(Timestamp::try_from)
                        .transpose()
                        .map_err(invalid("a key's last use"))?,
                })
            })
            .collect()
    }

    /// Creates a key with the id and secret hash the server chose (§5.19).
    pub async fn create_key(
        &mut self,
        grant: &Grant<Keys>,
        id: &KeyId,
        hash: &KeyHash,
        request: &KeyRequest,
    ) -> Result<Result<ApiKey, CreateKeyError>, LedgerError> {
        let created = sqlx::query_scalar!(
            "INSERT INTO api_keys (tenant_id, id, name, role, app_id, environment, hash, created_at)
             SELECT $1, $2, $3, $4, $5, $6, $7, $8
             WHERE $5::text IS NULL
                OR EXISTS (SELECT 1 FROM apps WHERE tenant_id = $1 AND id = $5)
             RETURNING id",
            self.tenant.as_str(),
            id.as_str(),
            request.name.as_str(),
            request.role.as_str(),
            request.app.as_ref().map(AppId::as_str),
            request.environment.as_str(),
            hash.as_str(),
            self.now.get(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "creating a key",
        })?;
        if created.is_none() {
            // Only a key for an app the tenant doesn't have is refused.
            let Some(app) = request.app.clone() else {
                return MissingRowSnafu {
                    what: "key just created",
                }
                .fail();
            };
            return Ok(Err(CreateKeyError::UnknownApp(UnknownApp { app })));
        }
        let key = KeyDescription {
            id: id.clone(),
            name: request.name.clone(),
            role: request.role,
            app: request.app.clone(),
            environment: request.environment.clone(),
        };
        self.record(grant, Change::KeyCreated { key: key.clone() });
        Ok(Ok(ApiKey {
            id: key.id,
            name: key.name,
            role: key.role,
            app: key.app,
            environment: key.environment,
            created_at: self.now,
            last_used_at: None,
        }))
    }

    /// Revokes a key (§5.20). A reservation or settlement already past finding the key may
    /// still finish; none that finds it afterward does.
    pub async fn revoke_key(
        &mut self,
        grant: &Grant<Keys>,
        id: &KeyId,
    ) -> Result<Result<(), RevokeKeyError>, LedgerError> {
        let row = sqlx::query!(
            "DELETE FROM api_keys WHERE tenant_id = $1 AND id = $2
             RETURNING id, name, role, app_id, environment",
            self.tenant.as_str(),
            id.as_str(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "revoking a key",
        })?;
        let Some(row) = row else {
            return Ok(Err(RevokeKeyError::KeyNotFound(KeyNotFound {
                id: id.clone(),
            })));
        };
        let key = key_of(
            &row.id,
            &row.name,
            &row.role,
            row.app_id.as_deref(),
            &row.environment,
        )?;
        self.record(grant, Change::KeyRevoked { key });
        Ok(Ok(()))
    }

    /// The tenant's members, by email (§5.23).
    pub async fn members(&mut self, _grant: &Grant<Audit>) -> Result<Vec<Member>, LedgerError> {
        let rows = sqlx::query!(
            "SELECT p.id AS person, p.email, p.name, m.role
             FROM memberships m JOIN people p ON p.id = m.person_id
             WHERE m.tenant_id = $1 ORDER BY p.email, p.id",
            self.tenant.as_str(),
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "listing members",
        })?;
        rows.into_iter()
            .map(|row| member_of(&row.person, &row.email, row.name, &row.role))
            .collect()
    }

    /// Adds the person the request names, or finds them a member with the same role (§5.24): by
    /// email, making them (as `candidate`) if no person has it; by GitHub account, making them
    /// from it if no person signs in with it ([`find_or_make_github_person`]). An admin added
    /// counts in the tenant's admins. A person newly added is mailed `invitation`, if given,
    /// within the day's caps ([`mail_invitation`]); one found a member already is not mailed
    /// again.
    pub async fn add_member(
        &mut self,
        grant: &Grant<Members>,
        request: &NewMember,
        candidate: &PersonId,
        invitation: Option<&Invitation<'_>>,
    ) -> Result<Result<AddedMember, AddMemberError>, LedgerError> {
        let member = match &request.newcomer {
            Newcomer::Email(email) => {
                // A person is everyone's, not the tenant's, so this row is not bound to the
                // tenant. It stays even if the membership below is refused. The update changes
                // nothing; it is there so the statement returns the person even when another
                // call made them meanwhile.
                let person = sqlx::query!(
                    "INSERT INTO people (id, email, name, created_at) VALUES ($1, $2, NULL, $3)
                     ON CONFLICT (email) DO UPDATE SET name = people.name
                     RETURNING id, name",
                    candidate.as_str(),
                    email.as_str(),
                    self.now.get(),
                )
                .fetch_one(&mut *self.conn)
                .await
                .context(QuerySnafu {
                    doing: "making a person",
                })?;
                Member {
                    person: PersonId::parse(&person.id).map_err(invalid("a person's id"))?,
                    email: email.as_str().to_owned(),
                    name: person.name,
                    role: request.role,
                }
            }
            Newcomer::GitHub(account) => {
                let person = find_or_make_github_person(&mut *self.conn, account, self.now)
                    .await
                    .map_err(|source| LedgerError::Person {
                        source: Box::new(source),
                    })?;
                Member {
                    person: person.id,
                    email: person.email,
                    name: person.name,
                    role: request.role,
                }
            }
        };
        // A removal of the same person by another admin can end the membership the insert finds
        // before it is read back ([`INSERT_TRIES`]).
        for _ in 0..INSERT_TRIES {
            let added = sqlx::query_scalar!(
                r#"WITH added AS (
                     INSERT INTO memberships (tenant_id, person_id, role) VALUES ($1, $2, $3)
                     ON CONFLICT DO NOTHING RETURNING role
                   ), counted AS (
                     UPDATE tenants SET admins = admins + 1 FROM added
                     WHERE id = $1 AND added.role = 'admin'
                   )
                   SELECT EXISTS (SELECT 1 FROM added) AS "added!""#,
                self.tenant.as_str(),
                member.person.as_str(),
                member.role.as_str(),
            )
            .fetch_one(&mut *self.conn)
            .await
            .context(QuerySnafu {
                doing: "adding a member",
            })?;
            if added {
                self.record(
                    grant,
                    Change::MemberAdded {
                        member: MemberDescription {
                            person: member.person.as_str().to_owned(),
                            email: member.email.clone(),
                            role: member.role,
                        },
                    },
                );
                let mailed = match invitation {
                    Some(invitation) => {
                        mail_invitation(&mut *self.conn, &self.tenant, self.now.get(), invitation)
                            .await?
                            .is_queued()
                    }
                    None => false,
                };
                return Ok(Ok(AddedMember { member, mailed }));
            }
            if let Some(role) = self.membership(&member.person, false).await? {
                return Ok(if role == request.role {
                    Ok(AddedMember {
                        member: Member { role, ..member },
                        mailed: false,
                    })
                } else {
                    Err(AddMemberError::MemberConflict(MemberConflict {
                        email: member.email,
                    }))
                });
            }
        }
        MissingRowSnafu {
            what: "membership an addition found, on every try",
        }
        .fail()
    }

    /// Changes a member's role, keeping an admin (§5.25), as the admin `me`, whose membership
    /// the statement locks with the target's, in one order: `None` if `me` is no longer an
    /// admin when it holds both.
    pub async fn set_member_role(
        &mut self,
        grant: &Grant<Members>,
        me: &PersonId,
        person: &PersonId,
        role: PersonRole,
    ) -> Result<Option<Result<Member, SetMemberRoleError>>, LedgerError> {
        // `counted` moves the admin count only when the target's being an admin changes, and
        // never to none; `changed` changes the role only where it differs, and where it moves an
        // admin, only if `counted` did.
        let row = sqlx::query!(
            r#"WITH both_rows AS (
                 SELECT person_id, role FROM memberships
                 WHERE tenant_id = $1 AND person_id IN ($2, $3)
                 ORDER BY person_id FOR NO KEY UPDATE
               ), allowed AS (
                 SELECT 1 FROM both_rows WHERE person_id = $2 AND role = 'admin'
               ), target AS (
                 SELECT role AS before FROM both_rows, allowed WHERE person_id = $3
               ), counted AS (
                 UPDATE tenants SET admins = admins + CASE WHEN $4 = 'admin' THEN 1 ELSE -1 END
                 FROM target
                 WHERE id = $1 AND (target.before = 'admin') <> ($4 = 'admin')
                   AND ($4 = 'admin' OR admins > 1)
                 RETURNING 1
               ), changed AS (
                 UPDATE memberships m SET role = $4 FROM target
                 WHERE m.tenant_id = $1 AND m.person_id = $3 AND target.before <> $4
                   AND ((target.before = 'admin') = ($4 = 'admin')
                        OR EXISTS (SELECT 1 FROM counted))
                 RETURNING 1
               )
               SELECT EXISTS (SELECT 1 FROM allowed) AS "allowed!",
                      (SELECT before FROM target) AS before,
                      EXISTS (SELECT 1 FROM changed) AS "changed!",
                      (SELECT p.email FROM people p WHERE p.id = $3) AS email,
                      (SELECT p.name FROM people p WHERE p.id = $3) AS name"#,
            self.tenant.as_str(),
            me.as_str(),
            person.as_str(),
            role.as_str(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "changing a member's role",
        })?;
        if !row.allowed {
            return Ok(None);
        }
        let (Some(before), Some(email)) = (row.before, row.email) else {
            return Ok(Some(Err(SetMemberRoleError::MemberNotFound(
                MemberNotFound {
                    person: person.clone(),
                },
            ))));
        };
        let before = person_role(&before)?;
        let member = member_of(person.as_str(), &email, row.name, role.as_str())?;
        if before == role {
            return Ok(Some(Ok(member)));
        }
        if !row.changed {
            return Ok(Some(Err(SetMemberRoleError::LastAdmin(LastAdmin {
                person: person.clone(),
            }))));
        }
        self.record(
            grant,
            Change::MemberRoleChanged {
                person: person.as_str().to_owned(),
                email: member.email.clone(),
                before,
                after: role,
            },
        );
        Ok(Some(Ok(member)))
    }

    /// Removes a member, keeping an admin (§5.26), as the admin `me`, whose membership the
    /// statement locks with the target's, in one order: `None` if `me` is no longer an admin
    /// when it holds both.
    pub async fn remove_member(
        &mut self,
        grant: &Grant<Members>,
        me: &PersonId,
        person: &PersonId,
    ) -> Result<Option<Result<(), RemoveMemberError>>, LedgerError> {
        // The person's agents' grants and codes in the tenant go with the membership: their
        // foreign keys cascade.
        let row = sqlx::query!(
            r#"WITH both_rows AS (
                 SELECT person_id, role FROM memberships
                 WHERE tenant_id = $1 AND person_id IN ($2, $3)
                 ORDER BY person_id FOR UPDATE
               ), allowed AS (
                 SELECT 1 FROM both_rows WHERE person_id = $2 AND role = 'admin'
               ), target AS (
                 SELECT role AS before FROM both_rows, allowed WHERE person_id = $3
               ), counted AS (
                 UPDATE tenants SET admins = admins - 1 FROM target
                 WHERE id = $1 AND target.before = 'admin' AND admins > 1
                 RETURNING 1
               ), removed AS (
                 DELETE FROM memberships m USING target
                 WHERE m.tenant_id = $1 AND m.person_id = $3
                   AND (target.before <> 'admin' OR EXISTS (SELECT 1 FROM counted))
                 RETURNING 1
               )
               SELECT EXISTS (SELECT 1 FROM allowed) AS "allowed!",
                      (SELECT before FROM target) AS before,
                      EXISTS (SELECT 1 FROM removed) AS "removed!",
                      (SELECT p.email FROM people p WHERE p.id = $3) AS email"#,
            self.tenant.as_str(),
            me.as_str(),
            person.as_str(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "removing a member",
        })?;
        if !row.allowed {
            return Ok(None);
        }
        let (Some(before), Some(email)) = (row.before, row.email) else {
            return Ok(Some(Err(RemoveMemberError::MemberNotFound(
                MemberNotFound {
                    person: person.clone(),
                },
            ))));
        };
        if !row.removed {
            return Ok(Some(Err(RemoveMemberError::LastAdmin(LastAdmin {
                person: person.clone(),
            }))));
        }
        let member = member_of(person.as_str(), &email, None, &before)?;
        self.record(
            grant,
            Change::MemberRemoved {
                member: MemberDescription {
                    person: person.as_str().to_owned(),
                    email: member.email.clone(),
                    role: member.role,
                },
            },
        );
        Ok(Some(Ok(())))
    }

    /// Removes `me` from the tenant's members, keeping an admin: leaving. It locks only their own
    /// membership, which it deletes, so it needs no order with another's. `None` if they are no
    /// longer a member when it holds the row. It is recorded as their removal, made by them.
    pub async fn leave(
        &mut self,
        grant: &Grant<Leave>,
        me: &PersonId,
    ) -> Result<Option<Result<(), RemoveMemberError>>, LedgerError> {
        // As in `remove_member`: the admin count moves only while it stays above zero, the
        // membership goes only if it did or they weren't an admin, and their agents' grants and
        // codes go with the membership. The row is locked as it is read, so the role the count
        // moves by is the one the delete removes.
        let row = sqlx::query!(
            r#"WITH mine AS (
                 SELECT role FROM memberships
                 WHERE tenant_id = $1 AND person_id = $2
                 FOR UPDATE
               ), counted AS (
                 UPDATE tenants SET admins = admins - 1 FROM mine
                 WHERE id = $1 AND mine.role = 'admin' AND admins > 1
                 RETURNING 1
               ), removed AS (
                 DELETE FROM memberships m USING mine
                 WHERE m.tenant_id = $1 AND m.person_id = $2
                   AND (mine.role <> 'admin' OR EXISTS (SELECT 1 FROM counted))
                 RETURNING 1
               )
               SELECT (SELECT role FROM mine) AS before,
                      EXISTS (SELECT 1 FROM removed) AS "removed!",
                      (SELECT p.email FROM people p WHERE p.id = $2) AS email"#,
            self.tenant.as_str(),
            me.as_str(),
        )
        .fetch_one(&mut *self.conn)
        .await
        .context(QuerySnafu { doing: "leaving" })?;
        let (Some(before), Some(email)) = (row.before, row.email) else {
            return Ok(None);
        };
        if !row.removed {
            return Ok(Some(Err(RemoveMemberError::LastAdmin(LastAdmin {
                person: me.clone(),
            }))));
        }
        let member = member_of(me.as_str(), &email, None, &before)?;
        self.record(
            grant,
            Change::MemberRemoved {
                member: MemberDescription {
                    person: me.as_str().to_owned(),
                    email: member.email.clone(),
                    role: member.role,
                },
            },
        );
        Ok(Some(Ok(())))
    }

    /// A page of the change history, newest first, from before `before` if given (§5.28). The
    /// cursor is exclusive: the next page asks for the changes before the last one shown.
    pub async fn history(
        &mut self,
        _grant: &Grant<Audit>,
        before: Option<SafeInt>,
    ) -> Result<HistoryPage, LedgerError> {
        let rows = sqlx::query!(
            "SELECT sequence, at, actor, change FROM changes
             WHERE tenant_id = $1 AND sequence < $2 ORDER BY sequence DESC LIMIT $3",
            self.tenant.as_str(),
            before.map_or(NEWEST, SafeInt::get),
            i64::try_from(HISTORY_ROWS).unwrap_or(i64::MAX),
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading the history",
        })?;
        let entries = rows
            .into_iter()
            .map(|row| {
                Ok(HistoryEntry {
                    sequence: row.sequence,
                    at: Timestamp::try_from(row.at).map_err(invalid("a change's time"))?,
                    actor: json::<Actor>("a change's actor", row.actor)?,
                    change: json::<Change>("a change", row.change)?,
                })
            })
            .collect::<Result<Vec<_>, LedgerError>>()?;
        Ok(history_page(entries))
    }

    /// Notes a change the call made, for the history. The grant is the proof the call may make
    /// it; the runner writes every change noted, as the grant's actor, just before it commits.
    fn record<C: Capability>(&mut self, _grant: &Grant<C>, change: Change) {
        self.changes.push(Noted::own(change));
    }

    /// Notes that the call's changes fence reservations off: its history write first locks the
    /// tenant's row against their writes. A reservation that read its budgets before the change
    /// commits then either wrote first, and commits before the change does, or writes after,
    /// finds the tenant changed since its read, and plans again. Either way, a pass over the
    /// budgets once the change commits sees every reservation that didn't plan with them.
    fn fence(&mut self) {
        self.fences = true;
    }

    /// Notes an entry a deployment made, for the history, which the runner writes as it writes
    /// the changes recorded: a deployment's entry is never one of Tidegate's own changes, so it
    /// needs no grant.
    pub(crate) fn note(&mut self, entry: DeploymentEntry) {
        let access = entry.is_access_change();
        self.changes.push(Noted {
            change: entry.into_change(),
            access,
        });
    }

    /// Makes `person` a member with `role`, keeping the tenant's count of admins, and records it
    /// as a member added: `None`, changing nothing, if they already are one. A person who isn't
    /// there to join, never made or erased ([`crate::ending::erase_person`]), fails it, checked
    /// under a share of their row in the statement that adds them, so an erasure that commits
    /// while this waits on it leaves no membership behind. It takes no grant:
    /// only an operation the deployment runs for a person by its own rule reaches it
    /// ([`crate::extension::ForPerson::add_member`]), for that person alone, and the history
    /// records them as its maker.
    pub(crate) async fn join(
        &mut self,
        person: &PersonId,
        role: PersonRole,
    ) -> Result<Option<Member>, LedgerError> {
        let row = sqlx::query!(
            r#"WITH found AS (
                 SELECT id, email, name FROM people
                 WHERE id = $2 AND google_subject IS DISTINCT FROM $4
                 FOR KEY SHARE
               ), added AS (
                 INSERT INTO memberships (tenant_id, person_id, role) SELECT $1, id, $3 FROM found
                 ON CONFLICT DO NOTHING RETURNING role
               ), counted AS (
                 UPDATE tenants SET admins = admins + 1 FROM added
                 WHERE id = $1 AND added.role = 'admin'
               )
               SELECT EXISTS (SELECT 1 FROM added) AS "added!", email, name FROM found"#,
            self.tenant.as_str(),
            person.as_str(),
            role.as_str(),
            erased_subject(person),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "adding a member who joined",
        })?;
        let Some(row) = row else {
            return MissingRowSnafu {
                what: "person joining",
            }
            .fail();
        };
        if !row.added {
            return Ok(None);
        }
        let member = member_of(person.as_str(), &row.email, row.name, role.as_str())?;
        self.changes.push(Noted::own(Change::MemberAdded {
            member: MemberDescription {
                person: member.person.as_str().to_owned(),
                email: member.email.clone(),
                role: member.role,
            },
        }));
        Ok(Some(member))
    }

    /// Gives the tenant one revision of the default meters: defines each of its meters the tenant
    /// lacks, and records each, in the revision's order. A meter the tenant already has under the
    /// same id is its own, whatever its definition. It takes no grant: only making an
    /// organization ([`crate::accounts::create_organization`]) and bringing one up to date
    /// ([`crate::accounts::give_defaults`]) reach it, and the history records the deployment as
    /// the maker. Ids are unique within the revision, or the insert fails the transaction. Their
    /// list prices are the deployment's, not the tenant's (`crate::defaults`).
    pub(crate) async fn give_defaults(&mut self, revision: &Revision) -> Result<(), LedgerError> {
        let defined = self.define_default_meters(&revision.meters).await?;
        self.changes.extend(
            revision
                .meters
                .iter()
                .filter(|meter| defined.contains(meter.id.as_str()))
                .map(|meter| {
                    Noted::own(Change::MeterDefined {
                        meter: meter.clone(),
                    })
                }),
        );
        Ok(())
    }

    /// Defines each of `meters` the tenant lacks, answering the ids it defined.
    async fn define_default_meters(
        &mut self,
        meters: &[MeterDefinition],
    ) -> Result<BTreeSet<String>, LedgerError> {
        if meters.is_empty() {
            return Ok(BTreeSet::new());
        }
        let ids: Vec<&str> = meters.iter().map(|meter| meter.id.as_str()).collect();
        let vendors: Vec<&str> = meters.iter().map(|meter| meter.vendor.as_str()).collect();
        let vendor_meters: Vec<&str> = meters
            .iter()
            .map(|meter| meter.vendor_meter.as_str())
            .collect();
        let defined = sqlx::query_scalar!(
            "INSERT INTO meters (tenant_id, id, vendor, vendor_meter)
             SELECT $1, m.id, m.vendor, m.vendor_meter
             FROM unnest($2::text[], $3::text[], $4::text[]) AS m (id, vendor, vendor_meter)
             ON CONFLICT DO NOTHING RETURNING id",
            self.tenant.as_str(),
            &ids as &[&str],
            &vendors as &[&str],
            &vendor_meters as &[&str],
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "defining the defaults' meters",
        })?;
        Ok(defined.into_iter().collect())
    }

    /// Appends the changes the call made to the history, in the order it made them, made by
    /// `actor` now, numbered on from the tenant's last change. The runner calls it last, just
    /// before it commits: the tenant's row it moves stays locked until then, so another change's
    /// numbers come after this one's commit, and the history is gapless in commit order. It is a
    /// non-key update, so reservations never wait on it, unless the call fences them off
    /// ([`Ledger::fence`]): then it first locks the row `FOR UPDATE`, which waits for every
    /// reservation writing now to commit and holds off every later one until this commits. It
    /// comes after every other row the change locks, so a reservation it waits for never waits
    /// for the change.
    ///
    /// First, it queues the posts of the call's access changes ([`Ledger::post_access_changes`]),
    /// in the same transaction, so every access change recorded is posted once and one that
    /// fails is posted nowhere.
    pub async fn write_history(&mut self, actor: &Actor) -> Result<(), LedgerError> {
        if self.changes.is_empty() {
            return Ok(());
        }
        self.post_access_changes(actor).await?;
        if self.fences {
            sqlx::query!(
                "SELECT 1 AS fenced FROM tenants WHERE id = $1 FOR UPDATE",
                self.tenant.as_str(),
            )
            .fetch_one(&mut *self.conn)
            .await
            .context(QuerySnafu {
                doing: "fencing reservations off",
            })?;
        }
        let noted = std::mem::take(&mut self.changes);
        let changes: Vec<&Change> = noted.iter().map(|noted| &noted.change).collect();
        let count = i64::try_from(changes.len()).unwrap_or(i64::MAX);
        sqlx::query!(
            "WITH next AS (
               UPDATE tenants SET last_change = last_change + $2 WHERE id = $1
               RETURNING last_change
             )
             INSERT INTO changes (tenant_id, sequence, at, actor, change)
             SELECT $1, next.last_change - $2 + c.ord, $3, $4, c.change
             FROM next, jsonb_array_elements($5) WITH ORDINALITY AS c (change, ord)",
            self.tenant.as_str(),
            count,
            self.now.get(),
            Json(actor) as _,
            Json(&changes) as _,
        )
        .execute(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "recording changes",
        })?;
        Ok(())
    }

    /// Locks the tenant's row as the history's write will (`FOR NO KEY UPDATE`), until the
    /// change commits, for a change about to lock a Slack channel's row. Every change that locks
    /// a channel takes the tenant first, as a change of an admin's membership already has (it
    /// keeps the tenant's count of admins), so no two changes ever wait on each other for them.
    /// Reservations only `KEY SHARE` the tenant's row, so they don't wait for it. One statement.
    pub(super) async fn lock_tenant_for_slack(&mut self) -> Result<(), LedgerError> {
        sqlx::query!(
            "SELECT 1 AS locked FROM tenants WHERE id = $1 FOR NO KEY UPDATE",
            self.tenant.as_str(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "locking the organization before its Slack channels",
        })?;
        Ok(())
    }

    /// Queues a post of each of the call's access changes, made by `actor`, to each of the
    /// organization's Slack channels that get access changes and that Slack hasn't stopped
    /// taking posts for, when the deployment posts to Slack. It locks those channels
    /// `FOR KEY SHARE` until the change commits, so a channel removed meanwhile waits for it
    /// rather than failing its post's reference, after the tenant's row
    /// ([`Ledger::lock_tenant_for_slack`]). Nothing for a call that made no access change; two
    /// statements when no channel gets them; three when one does.
    async fn post_access_changes(&mut self, actor: &Actor) -> Result<(), LedgerError> {
        let Some(origin) = self.slack.clone() else {
            return Ok(());
        };
        if !self.changes.iter().any(|noted| noted.access) {
            return Ok(());
        }
        self.lock_tenant_for_slack().await?;
        let person = match actor {
            Actor::Person { user, .. } => Some(user.as_str()),
            Actor::Key { .. } | Actor::Deployment { .. } => None,
        };
        let channels = sqlx::query!(
            r#"SELECT c.workspace_id, c.channel_id, t.name AS organization,
                      p.name AS "person_name?", p.email AS "person_email?"
               FROM slack_channels c
               JOIN tenants t ON t.id = c.tenant_id
               LEFT JOIN people p ON p.id = $2
               WHERE c.tenant_id = $1 AND c.access_changes AND c.problem IS NULL
               ORDER BY c.workspace_id, c.channel_id
               FOR KEY SHARE OF c"#,
            self.tenant.as_str(),
            person,
        )
        .fetch_all(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "reading the Slack channels that get access changes",
        })?;
        let Some(first) = channels.first() else {
            return Ok(());
        };
        let context = AccessPost {
            organization: &first.organization,
            actor,
            person: first.person_email.as_deref().map(|email| Named {
                name: first.person_name.as_deref(),
                email,
            }),
            origin: &origin,
            tenant: &self.tenant,
        };
        let payloads = self
            .changes
            .iter()
            .filter(|noted| noted.access)
            .filter_map(|noted| access_post(&context, &noted.change))
            .collect::<Vec<_>>();
        let ids = channels
            .iter()
            .map(|channel| {
                Ok((
                    SlackWorkspaceId::parse(&channel.workspace_id)
                        .map_err(invalid("a Slack workspace's id"))?,
                    SlackChannelId::parse(&channel.channel_id)
                        .map_err(invalid("a Slack channel's id"))?,
                ))
            })
            .collect::<Result<Vec<_>, LedgerError>>()?;
        let queued = payloads
            .iter()
            .flat_map(|payload| {
                ids.iter().map(|(workspace, channel)| QueuedPost {
                    tenant: &self.tenant,
                    workspace,
                    channel,
                    payload,
                    kind: PostKind::AccessChange,
                })
            })
            .collect::<Vec<_>>();
        enqueue_posts(&mut *self.conn, self.now.get(), &queued)
            .await
            .context(QuerySnafu {
                doing: "queueing access changes' Slack posts",
            })?;
        Ok(())
    }

    /// The tenant's meter with this id, if it has one.
    async fn meter(&mut self, id: &MeterId) -> Result<Option<MeterDefinition>, LedgerError> {
        let row = sqlx::query!(
            "SELECT id, vendor, vendor_meter FROM meters WHERE tenant_id = $1 AND id = $2",
            self.tenant.as_str(),
            id.as_str(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "finding a meter",
        })?;
        row.map(|row| meter_of(&row.id, &row.vendor, &row.vendor_meter))
            .transpose()
    }

    /// The meter's price that starts at `starts_at`, if it has one.
    async fn price(
        &mut self,
        meter: &MeterId,
        starts_at: Timestamp,
    ) -> Result<Option<Price>, LedgerError> {
        let row = sqlx::query_as!(
            PriceRow,
            r#"SELECT meter_id, starts_at, microdollars, units, false AS "listed!", tier_meters,
                      tier_from, tier_microdollars, tier_units
               FROM prices
               WHERE tenant_id = $1 AND meter_id = $2 AND starts_at = $3"#,
            self.tenant.as_str(),
            meter.as_str(),
            starts_at.get(),
        )
        .fetch_optional(&mut *self.conn)
        .await
        .context(QuerySnafu {
            doing: "finding a price",
        })?;
        row.map(PriceRow::decode).transpose()
    }
}

/// An app's id as a row holds it, or none.
fn app_of(app: Option<&str>, what: &'static str) -> Result<Option<AppId>, LedgerError> {
    app.map(AppId::parse).transpose().map_err(invalid(what))
}

/// A meter as a row of `meters` holds it.
fn meter_of(id: &str, vendor: &str, vendor_meter: &str) -> Result<MeterDefinition, LedgerError> {
    Ok(MeterDefinition {
        id: MeterId::parse(id).map_err(invalid("a meter's id"))?,
        vendor: Vendor::parse(vendor).map_err(invalid("a meter's vendor"))?,
        vendor_meter: VendorMeter::parse(vendor_meter)
            .map_err(invalid("a meter's vendor meter"))?,
    })
}

/// A key as a row of `api_keys` holds it, without its times.
fn key_of(
    id: &str,
    name: &str,
    role: &str,
    app: Option<&str>,
    environment: &str,
) -> Result<KeyDescription, LedgerError> {
    Ok(KeyDescription {
        id: KeyId::parse(id).map_err(invalid("a key's id"))?,
        name: KeyName::parse(name).map_err(invalid("a key's name"))?,
        role: key_role(role)?,
        app: app_of(app, "a key's app")?,
        environment: EnvironmentId::parse(environment).map_err(invalid("a key's environment"))?,
    })
}

/// A member as a membership joined to its person holds them.
fn member_of(
    person: &str,
    email: &str,
    name: Option<String>,
    role: &str,
) -> Result<Member, LedgerError> {
    Ok(Member {
        person: PersonId::parse(person).map_err(invalid("a person's id"))?,
        email: email.to_owned(),
        name,
        role: person_role(role)?,
    })
}
