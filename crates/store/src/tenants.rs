//! Tenants: each call to a tenant, behind its access rules. No call locks the tenant: each
//! fact two calls could race on has a home that holds it, a guarded row, a constraint, or the
//! reconciling job (DESIGN.md, "Concurrency"), and each call runs in one of three shapes.
//!
//! - A read, or a reservation or settlement: the caller is found in a statement of its own,
//!   which records a key's use at most once a minute, even if its role then refuses the call;
//!   then the call runs on the connection, opening any transaction it needs itself.
//! - A change, such as defining a budget or adding a member: `BEGIN`; the caller (a key found,
//!   and its use recorded, just before the `BEGIN`; a person's membership found inside it with
//!   `FOR SHARE`, so a demotion or removal waits for the change and the change can't commit
//!   after it); the change and its history (which, for a budget's definition, first fences
//!   reservations off, so none slips past its first pass); `COMMIT`. A change of a membership locks the caller's
//!   and the target's rows itself, in one order, so it finds its caller without the share lock,
//!   which would deadlock two admins acting on each other.
//! - Some changes then do more after they commit: defining a budget, or setting or removing a
//!   price, passes over the budgets it touches at once, rather than leaving them to the job.
//!
//! In each, once the caller is found, the deployment's admission policy
//! ([`crate::admission`]) is asked whether a person who isn't a member stands in (reading on the
//! call's connection, in a change's transaction with a share lock), then, once the caller's role
//! or set allows the call, whether it is admitted, which sends no statement; a person standing in
//! then reaches the policy's hook. A key's or a member's call sends exactly the statements it
//! would without a policy. The permit admission gives is held until the call has given its
//! connection back.
//!
//! A deployment's own operations run in the same shapes ([`Tenant::extend`],
//! [`Tenant::extend_then`], [`Tenant::extend_read`]), with the same lookup and admission, and
//! hand the operation an [`Extension`]: the transaction, and the history entries it notes, which
//! commit with its writes, in the history's sequence. Two more take no caller's lookup: an
//! operation the deployment vouches for itself ([`Tenant::vouched`]), and one for a signed-in
//! person it judges by its own rule ([`Tenant::for_person`]). No route of Tidegate's reaches either.
//!
//! A key that is not the tenant's (or a tenant that doesn't exist) is unauthenticated, and a
//! person who is not its member, nor standing in, is forbidden; either leaves nothing behind. On
//! a failure the connection is closed rather than returned to the pool, since it may be broken or
//! mid-transaction.
//!
//! Each method answers:
//! - `Err(StoreError)`: the call failed (a 500, or a 503 when it was the database's connection
//!   that failed: [`crate::pool::lost_connection`]).
//! - `Ok(Err(Refused))`: the tenant refused the caller (401 or 403), or admission refused the
//!   call (403 or 503).
//! - `Ok(Ok(answer))`: the operation ran; for an operation with declared errors, `answer` is
//!   itself a `Result` of its success or its domain error.
//!
//! | Method | Capability | | Method | Capability |
//! |---|---|---|---|---|
//! | apps, environments, meters, prices, budgets, budget, spend, retention | read | | reserve, settle | spend |
//! | define_app, remove_app, define_meter, remove_meter, set_price, remove_price, define_budget, set_budget_limit, set_budget_status, rename_budget, set_budget_alerts | define | | keys, members, history | audit |
//! | create_key, revoke_key | keys | | add_member, set_member_role, remove_member | members |
//! | remove_member of oneself | leave | | access | none: any caller the tenant identifies and admits |
//! | alert_address, slack_channels | audit | | set_alert_address, remove_alert_address, start_slack_install, add_slack_channel, set_slack_channel_alerts, remove_slack_channel | members |

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use snafu::{ResultExt, Snafu};
use sqlx::pool::PoolConnection;
use sqlx::{Connection, PgConnection, PgPool, Postgres};
use tidegate_domain::access::{
    Audit, Caller, Capability, CapabilitySet, Define, Found, Grant, Identity, Keys, Leave, Members,
    Read, Refused, Role, SignedIn, Spend, identify, person_actor, vouch,
};
use tidegate_domain::credentials::{Token, TokenKind, new_person_id, new_token};
use tidegate_domain::errors::{
    AddMemberError, BudgetError, ConnectGitHubError, CreateKeyError, DefineBudgetError,
    DefineMeterError, DisconnectGitHubError, MailOff, MembershipNeedsAcceptance, RemoveAppError,
    RemoveMemberError, RemoveMeterError, RemovePriceError, RemoveSlackChannelError,
    RenameBudgetError, ReserveError, RevokeKeyError, SetAlertAddressError, SetBudgetAlertsError,
    SetBudgetLimitError, SetBudgetStatusError, SetChannelAlertsError, SetGitHubSettingsError,
    SetMemberRoleError, SetPriceError, SettleError, SlackOff, StartSlackInstallError,
};
use tidegate_domain::ids::{
    ActorLabel, AppId, BudgetId, BudgetName, Email, EnvironmentId, KeyHash, KeyId, MeterId,
    PersonId, SlackChannelId, SlackWorkspaceId, TenantId,
};
use tidegate_domain::load::SPEND_FACTOR;
use tidegate_domain::model::{
    Access, Actor, AddedMember, AlertAddress, AlertPreference, AlertSet, ApiKey, AppDefinition,
    BudgetState, BudgetStatus, ChannelPosts, ConnectGitHub, EffectivePrice, GitHubAccount,
    GitHubConnection, GitHubSettings, HistoryPage, KeyRequest, Member, MeterDefinition, NewBudget,
    NewMember, Newcomer, PersonRole, Price, Reservation, ReserveRequest, Retention, SettleRequest,
    Settlement, SlackChannel, SlackInstallStart, SpendQuery, SpendReport,
};
use tidegate_domain::num::{GitHubId, Quantity, SafeInt, Timestamp};
use tidegate_domain::policy::{Joining, SignInPolicy};
use tidegate_domain::site::Origin;
use tidegate_domain::slack::{Installed, SlackApp};
use tokio::sync::oneshot;

use crate::admission::{Admission, AdmitAll, BoxError, Call, Needs, Permit, StandInQuestion};
use crate::cache::TenantCache;
use crate::clock::Clock;
use crate::extension::{Extension, ForPerson};
use crate::ledger::{
    FastBudgets, FastReserve, FastSpend, Invitation, Ledger, LedgerError, Passes, spend_begin_sql,
};

/// How long the runner waits to close a failed call's connection before it gives the call's
/// permit back anyway, as sqlx bounds closing a connection dropped to be closed.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// Why a tenant call failed. Each is a 500, but a connection's failure, which is a 503
/// ([`crate::pool::lost_connection`]).
#[derive(Debug, Snafu)]
#[snafu(visibility(pub(crate)))]
pub enum StoreError {
    /// No connection could be had from the pool in time.
    #[snafu(display("no database connection was free in time"))]
    Acquire {
        /// The failure.
        source: sqlx::Error,
    },
    /// A statement of the call's own transaction failed: begin, commit, or rollback.
    #[snafu(display("the call's transaction failed while {doing}"))]
    Transaction {
        /// What the runner was doing, such as `committing`.
        doing: &'static str,
        /// The failure.
        source: sqlx::Error,
    },
    /// The ledger failed.
    #[snafu(display("the ledger failed"))]
    Ledger {
        /// The failure.
        source: LedgerError,
    },
    /// The deployment's own code failed: its admission policy, or one of its operations.
    #[snafu(display("the deployment's {what} failed"))]
    Deployment {
        /// What failed, such as `admission policy`.
        what: &'static str,
        /// The failure.
        source: BoxError,
    },
}

/// What a tenant call answers: the failure, the tenant's refusal, or the operation's answer.
pub type Called<T> = Result<Result<T, Refused>, StoreError>;

/// Every Nth clean connection handoff returns through `PgPool` so sqlx still enforces
/// `max_lifetime` and `after_release` checks on long-lived connections.
const HANDOFF_LIFETIME_STRIDE: u64 = 256;

/// Direct clean-connection handoff and brief reuse shelf for tenant calls, avoiding sqlx's
/// background `ping()` round trip on every release under active traffic. Connections sit on the
/// shelf for at most ~20 ms of idleness before a lightweight reaper returns them to `PgPool`, and
/// every [`HANDOFF_LIFETIME_STRIDE`]th cycle returns through `PgPool` directly so `max_lifetime`
/// and health checks still apply.
#[derive(Debug, Default)]
struct Handoff {
    waiting: AtomicUsize,
    state: Mutex<HandoffState>,
    cycles: AtomicU64,
    tick: AtomicU64,
}

#[derive(Debug, Default)]
struct HandoffState {
    waiters: VecDeque<oneshot::Sender<PoolConnection<Postgres>>>,
    /// Recently returned clean connections `(conn, born_tick)` awaiting immediate reuse.
    ready: VecDeque<(PoolConnection<Postgres>, u64)>,
    reaper_running: bool,
}

impl Handoff {
    /// Pops the most recently returned clean connection if one is available.
    fn take_ready(&self) -> Option<PoolConnection<Postgres>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.ready.pop_back().map(|(conn, _)| conn)
    }

    /// Registers a waiter for a handed-off connection.
    fn register(&self) -> (WaiterGuard<'_>, oneshot::Receiver<PoolConnection<Postgres>>) {
        let (tx, rx) = oneshot::channel();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.waiters.push_back(tx);
        self.waiting.fetch_add(1, Ordering::Release);
        drop(state);
        (WaiterGuard(self), rx)
    }

    /// Hands `conn` directly to the oldest live waiter, or places it on the brief reuse shelf if
    /// the pool has more than two connections; returns `Err(conn)` when the connection should
    /// return through `PgPool` instead.
    fn release_clean(
        self: &Arc<Self>,
        mut conn: PoolConnection<Postgres>,
        pool: &PgPool,
    ) -> Result<(), PoolConnection<Postgres>> {
        if self
            .cycles
            .fetch_add(1, Ordering::Relaxed)
            .is_multiple_of(HANDOFF_LIFETIME_STRIDE)
        {
            return Err(conn);
        }
        if self.waiting.load(Ordering::Acquire) > 0 {
            loop {
                let next = {
                    let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                    state.waiters.pop_front()
                };
                let Some(tx) = next else {
                    break;
                };
                match tx.send(conn) {
                    Ok(()) => return Ok(()),
                    Err(returned) => conn = returned,
                }
            }
        }
        if pool.options().get_max_connections() <= 2 || pool.is_closed() {
            return Err(conn);
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return Err(conn);
        };
        let born = self.tick.load(Ordering::Relaxed);
        let spawn_reaper = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.ready.push_back((conn, born));
            if state.reaper_running {
                false
            } else {
                state.reaper_running = true;
                true
            }
        };
        if spawn_reaper {
            let handoff = Arc::clone(self);
            let pool = pool.clone();
            runtime.spawn(async move {
                handoff.reap(pool).await;
            });
        }
        Ok(())
    }

    /// Periodically returns idle shelved connections (or all connections when `pool` closes) back
    /// to `PgPool`, exiting as soon as the shelf is empty.
    async fn reap(self: Arc<Self>, pool: PgPool) {
        loop {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let now_tick = self.tick.fetch_add(1, Ordering::Relaxed) + 1;
            let closed = pool.is_closed();
            let mut expired = Vec::new();
            let empty = {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                if closed {
                    expired.extend(state.ready.drain(..).map(|(conn, _)| conn));
                } else {
                    while state
                        .ready
                        .front()
                        .is_some_and(|(_, born)| now_tick.saturating_sub(*born) >= 2)
                    {
                        if let Some((conn, _)) = state.ready.pop_front() {
                            expired.push(conn);
                        }
                    }
                }
                let empty = state.ready.is_empty();
                if empty {
                    state.reaper_running = false;
                }
                empty
            };
            drop(expired);
            if empty {
                break;
            }
        }
    }
}

/// Decrements [`Handoff::waiting`] when a waiting call either receives a connection or is dropped.
struct WaiterGuard<'a>(&'a Handoff);

impl Drop for WaiterGuard<'_> {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Every tenant, by its id: an organization's.
#[derive(Clone, Debug)]
pub struct Tenants {
    pool: PgPool,
    clock: Clock,
    admission: Arc<dyn Admission>,
    /// How long a spend report's statements may take: [`SPEND_FACTOR`] times the database
    /// timeout, which is the pool's acquire timeout ([`crate::pool::connect`] sets both).
    spend_timeout: Duration,
    /// Tidegate's origin, when the deployment posts to Slack: each change's access changes are
    /// then posted to the Slack channels that get them, linking to it
    /// ([`Ledger::posting_to_slack`]).
    slack: Option<Origin>,
    /// Per-replica verified cache of API key metadata and tenant configuration snapshots.
    cache: Arc<TenantCache>,
    /// Direct clean-connection handoff when the pool is saturated.
    handoff: Arc<Handoff>,
}

impl Tenants {
    /// The tenants in this database, with this clock, under the policy that admits every call
    /// ([`AdmitAll`]).
    pub fn new(pool: PgPool, clock: Clock) -> Self {
        let spend_timeout = pool
            .options()
            .get_acquire_timeout()
            .saturating_mul(SPEND_FACTOR);
        Self {
            pool,
            clock,
            admission: Arc::new(AdmitAll),
            spend_timeout,
            slack: None,
            cache: Arc::new(TenantCache::default()),
            handoff: Arc::new(Handoff::default()),
        }
    }

    /// The same tenants, posting their access changes to Slack, linking to `origin`, when given:
    /// the deployment posts to Slack.
    #[must_use]
    pub fn posting_to_slack(self, origin: Option<Origin>) -> Self {
        Self {
            slack: origin,
            ..self
        }
    }

    /// The same tenants, under a deployment's admission policy.
    #[must_use]
    pub fn with_admission(self, admission: Arc<dyn Admission>) -> Self {
        Self { admission, ..self }
    }

    /// One tenant, by the id the server checked the request's credential against.
    pub fn get(&self, tenant: TenantId) -> Tenant<'_> {
        Tenant {
            tenants: self,
            tenant,
        }
    }
}

/// How a change finds a person calling it, inside its transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Share {
    /// With `FOR SHARE` on their membership: every change but one of a membership.
    Locked,
    /// Without: a change of a membership, which locks the caller's row itself.
    Unlocked,
}

/// Where a call runs, which decides when the history entries the admission hook notes are
/// written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// On the connection, outside a transaction, or before a read's snapshot: at once.
    Outside,
    /// In a change's transaction: with the change's own, just before it commits.
    Change,
}

/// Result of checking the per-replica API key cache for a call needing capability `C`.
enum CachedGrant<'a, C: Capability> {
    /// Key was cached, not due for `last_used_at` refresh, authorized for `C`, and admitted.
    Granted(&'a KeyHash, Grant<C>),
    /// Key was cached and authorized for `C`, and admission refused the call.
    Refused(Refused),
    /// Caller is not a cached key, needs a `last_used_at` refresh, or lacks `C` (fall back to
    /// Postgres so unknown/revoked keys still receive `401` and refused keys still update
    /// `last_used_at`).
    Miss,
}

/// A call's connection and the permit admission put in its slot, which go back together: the
/// permit only once the connection is back in the pool or closed, whether the call returns or is
/// dropped before it does (as when its client goes away).
struct Held<'t> {
    /// The connection, until it is given back.
    connection: Option<PoolConnection<Postgres>>,
    /// The permit, if admission gave one.
    permit: Option<Permit>,
    /// The pool this connection belongs to (checked before direct handoff).
    pool: &'t PgPool,
    /// Direct handoff queue and brief reuse shelf for busy pools when no deployment permit must
    /// wait on `return_to_pool`.
    handoff: &'t Arc<Handoff>,
}

impl Held<'_> {
    /// Gives the connection back, closing it if `failed`, and drops the permit once it is back.
    ///
    /// When the call succeeded cleanly and holds no deployment-provided permit value (`AdmitAll` /
    /// `Permit::none`), a clean connection can be handed directly to a waiting tenant call or held
    /// briefly for immediate reuse without waiting on sqlx's background `ping()` round trip.
    fn release(&mut self, failed: bool) {
        let Some(mut connection) = self.connection.take() else {
            return;
        };
        let permit = self.permit.take();
        let has_held = permit.as_ref().is_some_and(Permit::has_held);
        if !has_held {
            if failed {
                connection.close_on_drop();
            } else if !self.pool.is_closed()
                && let Err(returned) = self.handoff.release_clean(connection, self.pool)
            {
                drop(returned);
            }
            return;
        }
        let returning: Pin<Box<dyn Future<Output = ()> + Send>> = if failed {
            Box::pin(async move {
                // As sqlx closes a connection dropped to be closed: bounded, so one that hangs
                // doesn't hold the permit for good.
                let _closed = tokio::time::timeout(CLOSE_TIMEOUT, connection.close()).await;
            })
        } else {
            let returned = connection.return_to_pool();
            drop(connection);
            Box::pin(returned)
        };
        // A call is only ever dropped outside a runtime when the process is ending; then the
        // connection and the permit just go together.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                returning.await;
                drop(permit);
            });
        }
    }
}

impl Drop for Held<'_> {
    /// Gives back what a call dropped before it returned still holds. Such a call may have
    /// stopped mid-statement or mid-transaction, so its connection is closed, as a failed call's
    /// is, rather than tested and reused.
    fn drop(&mut self) {
        self.release(true);
    }
}

/// One tenant's ledger behind its access rules, as the API and the MCP server call it. Each call
/// names its caller.
#[derive(Debug)]
pub struct Tenant<'t> {
    tenants: &'t Tenants,
    tenant: TenantId,
}

impl Tenant<'_> {
    /// The tenant's ledger for a call, on `connection`, at `now`, posting its access changes to
    /// Slack when the deployment does.
    fn ledger<'c>(&self, connection: &'c mut PgConnection, now: Timestamp) -> Ledger<'c> {
        Ledger::new(connection, self.tenant.clone(), now)
            .posting_to_slack(self.tenants.slack.clone())
    }

    /// Acquires a database connection, preferring a recently returned clean connection or an
    /// already-idle pool connection, then letting `pool.acquire()` grow the pool up to
    /// `max_connections` before racing direct handoff against `pool.acquire()` at saturation.
    async fn acquire_connection(&self) -> Result<PoolConnection<Postgres>, StoreError> {
        if let Some(connection) = self.tenants.handoff.take_ready() {
            return Ok(connection);
        }
        if let Some(connection) = self.tenants.pool.try_acquire() {
            return Ok(connection);
        }
        if self.tenants.pool.size() < self.tenants.pool.options().get_max_connections() {
            return self.tenants.pool.acquire().await.context(AcquireSnafu);
        }
        let (_guard, rx) = self.tenants.handoff.register();
        tokio::select! {
            biased;
            Ok(connection) = rx => Ok(connection),
            acquired = self.tenants.pool.acquire() => acquired.context(AcquireSnafu),
        }
    }

    /// Runs `call` with its connection, closing the connection rather than returning it to the
    /// pool if the call failed, since it may be broken or mid-transaction. The call's moment is
    /// the clock's now once it has its connection. The permit admission puts in the call's slot
    /// is dropped only after the connection is back in the pool (or closed), so it covers every
    /// moment the call holds one, whether the call returns or is dropped before it does.
    async fn with_connection<T>(
        &self,
        call: impl AsyncFnOnce(
            &mut PgConnection,
            Timestamp,
            &mut Option<Permit>,
        ) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut held = Held {
            connection: None,
            permit: None,
            pool: &self.tenants.pool,
            handoff: &self.tenants.handoff,
        };
        let connection = held.connection.insert(self.acquire_connection().await?);
        let now = self.tenants.clock.now();
        let answer = call(connection, now, &mut held.permit).await;
        held.release(answer.is_err());
        answer
    }

    /// Finds `caller` in Postgres, updating the per-replica key cache for API keys.
    async fn find_caller(
        &self,
        ledger: &mut Ledger<'_>,
        caller: &Caller,
    ) -> Result<Found, LedgerError> {
        match caller {
            Caller::Key(hash) => {
                let found = ledger.use_key_record(hash).await?;
                match &found {
                    Some((used, last_used_at)) => {
                        self.tenants
                            .cache
                            .put_key(&self.tenant, hash, used.clone(), *last_used_at);
                    }
                    None => self.tenants.cache.evict_key(&self.tenant, hash),
                }
                Ok(Found::Key(found.map(|(used, _)| used)))
            }
            Caller::Person { person, .. } => {
                ledger.membership(person, false).await.map(Found::Person)
            }
        }
    }

    /// Attempts to authorize and admit an API key caller from the per-replica key cache without a
    /// standalone `use_key` round trip.
    fn cached_key_grant<'a, C: Capability>(
        &self,
        caller: &'a Caller,
        now: Timestamp,
        permit: &mut Option<Permit>,
    ) -> CachedGrant<'a, C> {
        let Caller::Key(hash) = caller else {
            return CachedGrant::Miss;
        };
        let Some(cached) = self.tenants.cache.get_key(&self.tenant, hash) else {
            return CachedGrant::Miss;
        };
        if cached.needs_touch(now) {
            return CachedGrant::Miss;
        }
        let Ok(identity) = identify(caller, Found::Key(Some(cached.used.clone()))) else {
            return CachedGrant::Miss;
        };
        let Ok(grant) = identity.grant::<C>() else {
            return CachedGrant::Miss;
        };
        match self.admit(caller, &identity, Needs::Capability(C::KIND), now, permit) {
            Ok(()) => CachedGrant::Granted(hash, grant),
            Err(refused) => CachedGrant::Refused(refused),
        }
    }

    /// Who the caller is, from what the tenant found of them: for a person who isn't a member,
    /// whatever the admission policy says of them, read on the ledger's connection (with a share
    /// lock if `share`, in a change's transaction).
    async fn identity(
        &self,
        ledger: &mut Ledger<'_>,
        caller: &Caller,
        found: Found,
        share: bool,
    ) -> Result<Result<Identity, Refused>, StoreError> {
        let found =
            match (caller, found) {
                (Caller::Person { person, signed_in }, Found::Person(None)) => {
                    let now = ledger.now();
                    let question = StandInQuestion {
                        tenant: &self.tenant,
                        person,
                        signed_in,
                        now,
                        share,
                        connection: ledger.connection(),
                    };
                    match self.tenants.admission.stand_in(question).await.context(
                        DeploymentSnafu {
                            what: "admission policy",
                        },
                    )? {
                        Some(stand_in) => Found::StandIn(stand_in),
                        None => Found::Person(None),
                    }
                }
                (_, found) => found,
            };
        Ok(identify(caller, found))
    }

    /// Asks the admission policy to admit the call, putting its permit in `permit`.
    fn admit(
        &self,
        caller: &Caller,
        identity: &Identity,
        needs: Needs<'_>,
        now: Timestamp,
        permit: &mut Option<Permit>,
    ) -> Result<(), Refused> {
        let call = Call {
            tenant: &self.tenant,
            caller,
            identity,
            needs,
            now,
        };
        *permit = Some(
            self.tenants
                .admission
                .admit(&call)
                .map_err(Refused::NotAdmitted)?,
        );
        Ok(())
    }

    /// Runs the admission policy's hook, for a person standing in, on the ledger's connection,
    /// and records the history entries it notes as the caller's: at once outside a change, and
    /// with the change's own in one.
    async fn admitted(
        &self,
        ledger: &mut Ledger<'_>,
        caller: &Caller,
        identity: &Identity,
        needs: Needs<'_>,
        shape: Shape,
    ) -> Result<(), StoreError> {
        // Only a person standing in has a set as their role here: an identity the deployment
        // vouches for never reaches admission.
        if !matches!(identity.role(), Role::Set(_)) {
            return Ok(());
        }
        let call = Call {
            tenant: &self.tenant,
            caller,
            identity,
            needs,
            now: ledger.now(),
        };
        self.tenants
            .admission
            .admitted(&call, &mut Extension::new(ledger))
            .await
            .context(DeploymentSnafu {
                what: "admission policy",
            })?;
        if shape == Shape::Outside {
            ledger
                .write_history(identity.actor())
                .await
                .context(LedgerSnafu)?;
        }
        Ok(())
    }

    /// Identifies the caller from what the tenant found of them, authorizes the call for `C`,
    /// admits it (as one of Tidegate's calls, or the deployment's `operation`), and runs the
    /// hook for a person standing in: the grant, or the refusal.
    #[expect(
        clippy::too_many_arguments,
        reason = "each is one fact about the call, and the runners below are its only callers"
    )]
    async fn enter<C: Capability>(
        &self,
        ledger: &mut Ledger<'_>,
        caller: &Caller,
        found: Found,
        share: bool,
        operation: Option<&str>,
        shape: Shape,
        permit: &mut Option<Permit>,
    ) -> Result<Result<Grant<C>, Refused>, StoreError> {
        let identity = match self.identity(ledger, caller, found, share).await? {
            Ok(identity) => identity,
            Err(refused) => return Ok(Err(refused)),
        };
        let grant = match identity.grant::<C>() {
            Ok(grant) => grant,
            Err(refused) => return Ok(Err(refused)),
        };
        let needs = match operation {
            None => Needs::Capability(C::KIND),
            Some(name) => Needs::Operation {
                name,
                capability: C::KIND,
            },
        };
        if let Err(refused) = self.admit(caller, &identity, needs, ledger.now(), permit) {
            return Ok(Err(refused));
        }
        self.admitted(ledger, caller, &identity, needs, shape)
            .await?;
        Ok(Ok(grant))
    }

    /// Runs a read, or a reservation or settlement, as `caller`, with a grant of capability `C`:
    /// the caller found in a statement of its own, then `call` on the connection, which may still
    /// refuse the caller (a key revoked since it was found).
    async fn run_refusable<C: Capability, T>(
        &self,
        caller: &Caller,
        call: impl AsyncFnOnce(&mut Ledger<'_>, &Grant<C>) -> Result<Result<T, Refused>, LedgerError>,
    ) -> Called<T> {
        self.with_connection(async |connection, now, permit| {
            let mut ledger = self.ledger(connection, now);
            let found = self
                .find_caller(&mut ledger, caller)
                .await
                .context(LedgerSnafu)?;
            let entered = self
                .enter::<C>(
                    &mut ledger,
                    caller,
                    found,
                    false,
                    None,
                    Shape::Outside,
                    permit,
                )
                .await?;
            match entered {
                Ok(grant) => call(&mut ledger, &grant).await.context(LedgerSnafu),
                Err(refused) => Ok(Err(refused)),
            }
        })
        .await
    }

    /// Runs a single-statement `Read` call, taking a 1-RTT key-verified fast path when `caller` is
    /// a cached API key not due for a `last_used_at` refresh.
    async fn run_read_key_fast<T>(
        &self,
        caller: &Caller,
        fast: impl AsyncFnOnce(
            &mut Ledger<'_>,
            &Grant<Read>,
            &KeyHash,
        ) -> Result<Option<T>, LedgerError>,
        slow: impl AsyncFnOnce(&mut Ledger<'_>, &Grant<Read>) -> Result<T, LedgerError>,
    ) -> Called<T> {
        self.with_connection(async |connection, now, permit| {
            let mut ledger = self.ledger(connection, now);
            match self.cached_key_grant::<Read>(caller, now, permit) {
                CachedGrant::Granted(hash, grant) => {
                    return if let Some(answer) =
                        fast(&mut ledger, &grant, hash).await.context(LedgerSnafu)?
                    {
                        Ok(Ok(answer))
                    } else {
                        self.tenants.cache.evict_key(&self.tenant, hash);
                        Ok(Err(Refused::Unauthenticated))
                    };
                }
                CachedGrant::Refused(refused) => return Ok(Err(refused)),
                CachedGrant::Miss => {}
            }
            let found = self
                .find_caller(&mut ledger, caller)
                .await
                .context(LedgerSnafu)?;
            let entered = self
                .enter::<Read>(
                    &mut ledger,
                    caller,
                    found,
                    false,
                    None,
                    Shape::Outside,
                    permit,
                )
                .await?;
            match entered {
                Ok(grant) => slow(&mut ledger, &grant).await.map(Ok).context(LedgerSnafu),
                Err(refused) => Ok(Err(refused)),
            }
        })
        .await
    }

    /// Runs a read of one statement as `caller`, with a grant of capability `C`.
    async fn run<C: Capability, T>(
        &self,
        caller: &Caller,
        call: impl AsyncFnOnce(&mut Ledger<'_>, &Grant<C>) -> Result<T, LedgerError>,
    ) -> Called<T> {
        self.run_refusable(caller, async |ledger, grant| {
            call(ledger, grant).await.map(Ok)
        })
        .await
    }

    /// Runs a read of several statements as `caller`, with a grant of capability `C`: the
    /// caller found first, in a statement of its own (a key's use is a write, which a read-only
    /// transaction refuses), and admitted, then `call` in one `READ ONLY` transaction at
    /// `REPEATABLE READ`, so every statement sees the tenant at one moment, and none takes a
    /// lock. `operation` names a deployment's operation, for admission.
    async fn snapshot<C: Capability, T>(
        &self,
        caller: &Caller,
        operation: Option<&str>,
        call: impl AsyncFnOnce(&mut PgConnection, Timestamp, &Grant<C>) -> Result<T, StoreError>,
    ) -> Called<T> {
        self.with_connection(async |connection, now, permit| {
            let mut ledger = self.ledger(&mut *connection, now);
            let found = self
                .find_caller(&mut ledger, caller)
                .await
                .context(LedgerSnafu)?;
            let entered = self
                .enter::<C>(
                    &mut ledger,
                    caller,
                    found,
                    false,
                    operation,
                    Shape::Outside,
                    permit,
                )
                .await?;
            let grant = match entered {
                Ok(grant) => grant,
                Err(refused) => return Ok(Err(refused)),
            };
            let mut transaction = connection
                .begin_with("BEGIN READ ONLY ISOLATION LEVEL REPEATABLE READ")
                .await
                .context(TransactionSnafu {
                    doing: "beginning a read",
                })?;
            let answer = call(&mut transaction, now, &grant).await?;
            transaction.commit().await.context(TransactionSnafu {
                doing: "ending a read",
            })?;
            Ok(Ok(answer))
        })
        .await
    }

    /// [`Self::snapshot`] for one of Tidegate's reads, on the ledger.
    async fn read<C: Capability, T>(
        &self,
        caller: &Caller,
        call: impl AsyncFnOnce(&mut Ledger<'_>, &Grant<C>) -> Result<T, LedgerError>,
    ) -> Called<T> {
        self.snapshot(caller, None, async |connection, now, grant| {
            call(&mut self.ledger(connection, now), grant)
                .await
                .context(LedgerSnafu)
        })
        .await
    }

    /// Runs a change as `caller`, with a grant of capability `C`, in one transaction: a key found
    /// (recording its use) before it begins, a person found inside it as `share` says; then
    /// `call`, which makes the change; then its history; then the commit. A refused caller rolls
    /// back.
    async fn change<C: Capability, T>(
        &self,
        caller: &Caller,
        share: Share,
        call: impl AsyncFnOnce(&mut Ledger<'_>, &Grant<C>) -> Result<T, LedgerError>,
    ) -> Called<T> {
        self.change_then(caller, share, call, async |_, answer| Ok(answer))
            .await
    }

    /// [`Self::change`], then `after` on the same connection once it has committed, with the
    /// change's answer: passes over the budgets it touched, and reading what it answers.
    async fn change_then<C: Capability, T, U>(
        &self,
        caller: &Caller,
        share: Share,
        call: impl AsyncFnOnce(&mut Ledger<'_>, &Grant<C>) -> Result<T, LedgerError>,
        after: impl AsyncFnOnce(&mut Ledger<'_>, T) -> Result<U, LedgerError>,
    ) -> Called<U> {
        self.change_refusable(
            caller,
            share,
            async |ledger, grant| call(ledger, grant).await.map(Ok),
            after,
        )
        .await
    }

    /// [`Self::change_then`], with a `call` that may still refuse the caller (an admin demoted
    /// since they were found), which rolls back.
    async fn change_refusable<C: Capability, T, U>(
        &self,
        caller: &Caller,
        share: Share,
        call: impl AsyncFnOnce(&mut Ledger<'_>, &Grant<C>) -> Result<Result<T, Refused>, LedgerError>,
        after: impl AsyncFnOnce(&mut Ledger<'_>, T) -> Result<U, LedgerError>,
    ) -> Called<U> {
        let answered = self
            .transact(
                caller,
                share,
                None,
                async |ledger, grant| call(ledger, grant).await.context(LedgerSnafu),
                async |ledger, answer| after(ledger, answer).await.context(LedgerSnafu),
            )
            .await?;
        Ok(answered.and_then(|answer| answer))
    }

    /// Runs a change, Tidegate's or the deployment's `operation`, as `caller`, with a grant of
    /// capability `C`, in one transaction: a key found (recording its use) before it begins, a
    /// person found inside it as `share` says; admission; then `call`, which makes the change or
    /// refuses it with an `R`, which rolls back; then its history; then the commit; then `after`,
    /// on the same connection, with the change's answer.
    async fn transact<C: Capability, T, R, U>(
        &self,
        caller: &Caller,
        share: Share,
        operation: Option<&str>,
        call: impl AsyncFnOnce(&mut Ledger<'_>, &Grant<C>) -> Result<Result<T, R>, StoreError>,
        after: impl AsyncFnOnce(&mut Ledger<'_>, T) -> Result<U, StoreError>,
    ) -> Called<Result<U, R>> {
        self.with_connection(async |connection, now, permit| {
            // A key is found, and its use recorded, before the transaction, so its row is held no
            // longer than that statement; a key's revocation is not ordered against the change.
            let key_found = match caller {
                Caller::Key(_) => {
                    let mut ledger = self.ledger(&mut *connection, now);
                    Some(
                        self.find_caller(&mut ledger, caller)
                            .await
                            .context(LedgerSnafu)?,
                    )
                }
                Caller::Person { .. } => None,
            };
            let mut transaction = connection.begin().await.context(TransactionSnafu {
                doing: "beginning a change",
            })?;
            let mut ledger = self.ledger(&mut transaction, now);
            let locked = share == Share::Locked;
            let found = match (key_found, caller) {
                (Some(found), _) => found,
                (None, Caller::Key(_)) => Found::Key(None),
                (None, Caller::Person { person, .. }) => Found::Person(
                    ledger
                        .membership(person, locked)
                        .await
                        .context(LedgerSnafu)?,
                ),
            };
            let entered = self
                .enter::<C>(
                    &mut ledger,
                    caller,
                    found,
                    locked,
                    operation,
                    Shape::Change,
                    permit,
                )
                .await?;
            let outcome = match entered {
                Ok(grant) => match call(&mut ledger, &grant).await? {
                    Ok(answer) => {
                        ledger
                            .write_history(grant.actor())
                            .await
                            .context(LedgerSnafu)?;
                        transaction.commit().await.context(TransactionSnafu {
                            doing: "committing a change",
                        })?;
                        self.tenants.cache.invalidate_tenant(&self.tenant);
                        let mut ledger = self.ledger(connection, now);
                        return Ok(Ok(Ok(after(&mut ledger, answer).await?)));
                    }
                    Err(declined) => Ok(declined),
                },
                Err(refused) => Err(refused),
            };
            transaction.rollback().await.context(TransactionSnafu {
                doing: "rolling back a refused change",
            })?;
            Ok(outcome.map(Err))
        })
        .await
    }

    /// Runs the deployment's `operation` as `caller`, with a grant of capability `C`, as
    /// Tidegate's changes run, in one transaction: the caller found (a key before it begins; a
    /// person's membership inside it with a share lock, or, for a person who isn't a member,
    /// whether they stand in, with the policy's share lock); the call authorized for `C` and
    /// admitted as `operation`; then `call`, with the transaction and the grant (who the caller
    /// is, and their role or set), which writes the deployment's tables and notes the history's
    /// entries; then the history, as the grant's actor; then the commit. `Ok(Err(R))` from `call`
    /// refuses with the deployment's own refusal, and rolls everything back. Tidegate's own later
    /// features run this way too, rather than by a second way into a tenant's rows.
    pub async fn extend<C: Capability, T, R>(
        &self,
        caller: &Caller,
        operation: &str,
        call: impl AsyncFnOnce(&mut Extension<'_, '_>, &Grant<C>) -> Result<Result<T, R>, BoxError>,
    ) -> Called<Result<T, R>> {
        self.extend_then(caller, operation, call, async |_, answer| Ok(answer))
            .await
    }

    /// [`Self::extend`], then `after` on the same connection once the change has committed, with
    /// its answer: work that must not hold the change's transaction open, such as reading what to
    /// answer.
    pub async fn extend_then<C: Capability, T, R, U>(
        &self,
        caller: &Caller,
        operation: &str,
        call: impl AsyncFnOnce(&mut Extension<'_, '_>, &Grant<C>) -> Result<Result<T, R>, BoxError>,
        after: impl AsyncFnOnce(&mut PgConnection, T) -> Result<U, BoxError>,
    ) -> Called<Result<U, R>> {
        self.transact(
            caller,
            Share::Locked,
            Some(operation),
            async |ledger, grant| {
                call(&mut Extension::new(ledger), grant)
                    .await
                    .context(DeploymentSnafu { what: "operation" })
            },
            async |ledger, answer| {
                after(ledger.connection(), answer)
                    .await
                    .context(DeploymentSnafu { what: "operation" })
            },
        )
        .await
    }

    /// Runs the deployment's read `operation` as `caller`, with a grant of capability `C`, as
    /// Tidegate's reads of several statements run: the caller found and admitted (and the
    /// policy's hook run, for a person standing in), then `call` in one read-only snapshot, on
    /// its connection, at the call's moment.
    pub async fn extend_read<C: Capability, T>(
        &self,
        caller: &Caller,
        operation: &str,
        call: impl AsyncFnOnce(&mut PgConnection, Timestamp, &Grant<C>) -> Result<T, BoxError>,
    ) -> Called<T> {
        self.snapshot(caller, Some(operation), async |connection, now, grant| {
            call(connection, now, grant)
                .await
                .context(DeploymentSnafu { what: "operation" })
        })
        .await
    }

    /// Runs an operation the deployment authorizes by a rule of its own, as `actor`, which it
    /// vouches for, with the `capabilities` it names: the one way past the role table, which no
    /// route of Tidegate's reaches. The actor may be a person, or the deployment itself
    /// ([`Actor::Deployment`]) for what it runs with no person behind it, such as a scheduled
    /// job or an operator's command, which needs no session. There is no caller to find and
    /// nothing to admit: the deployment's rule is the whole decision. In one transaction: `call`, with a grant of `C`
    /// if the set holds it (else 403, before anything runs), which writes and notes entries; the
    /// history, as `actor`; the commit. `Ok(Err(R))` refuses and rolls back.
    pub async fn vouched<C: Capability, T, R>(
        &self,
        actor: Actor,
        capabilities: CapabilitySet,
        call: impl AsyncFnOnce(&mut Extension<'_, '_>, &Grant<C>) -> Result<Result<T, R>, BoxError>,
    ) -> Called<Result<T, R>> {
        let grant = match vouch(actor, capabilities).grant::<C>() {
            Ok(grant) => grant,
            Err(refused) => return Ok(Err(refused)),
        };
        self.with_connection(async |connection, now, _| {
            let mut transaction = connection.begin().await.context(TransactionSnafu {
                doing: "beginning a change",
            })?;
            let mut ledger = self.ledger(&mut transaction, now);
            let answer = call(&mut Extension::new(&mut ledger), &grant)
                .await
                .context(DeploymentSnafu { what: "operation" })?;
            match answer {
                Ok(answer) => {
                    ledger
                        .write_history(grant.actor())
                        .await
                        .context(LedgerSnafu)?;
                    transaction.commit().await.context(TransactionSnafu {
                        doing: "committing a change",
                    })?;
                    self.tenants.cache.invalidate_tenant(&self.tenant);
                    Ok(Ok(Ok(answer)))
                }
                Err(declined) => {
                    transaction.rollback().await.context(TransactionSnafu {
                        doing: "rolling back a refused change",
                    })?;
                    Ok(Ok(Err(declined)))
                }
            }
        })
        .await
    }

    /// Runs an operation for `person`, signed in as `signed_in`, whether or not they are a
    /// member, which the operation judges by the deployment's own rule: such as a person joining
    /// by their own acceptance. Nothing is looked up or admitted first. In one transaction:
    /// `call`, with a [`ForPerson`], which may make the person a member and notes entries; the
    /// history, as the person (through their agent, if they signed in with one), labeled `label`
    /// if given, for someone the history can't name from the members; the commit. `Ok(Err(R))`
    /// refuses and rolls back.
    pub async fn for_person<T, R>(
        &self,
        person: &PersonId,
        signed_in: &SignedIn,
        label: Option<ActorLabel>,
        call: impl AsyncFnOnce(&mut ForPerson<'_, '_>) -> Result<Result<T, R>, BoxError>,
    ) -> Result<Result<T, R>, StoreError> {
        let actor = person_actor(person, signed_in);
        let actor = match label {
            Some(label) => actor.labeled(label),
            None => actor,
        };
        self.with_connection(async |connection, now, _| {
            let mut transaction = connection.begin().await.context(TransactionSnafu {
                doing: "beginning a change",
            })?;
            let mut ledger = self.ledger(&mut transaction, now);
            let answer = call(&mut ForPerson::new(&mut ledger, person, signed_in))
                .await
                .context(DeploymentSnafu { what: "operation" })?;
            match answer {
                Ok(answer) => {
                    ledger.write_history(&actor).await.context(LedgerSnafu)?;
                    transaction.commit().await.context(TransactionSnafu {
                        doing: "committing a change",
                    })?;
                    self.tenants.cache.invalidate_tenant(&self.tenant);
                    Ok(Ok(answer))
                }
                Err(declined) => {
                    transaction.rollback().await.context(TransactionSnafu {
                        doing: "rolling back a refused change",
                    })?;
                    Ok(Err(declined))
                }
            }
        })
        .await
    }
    /// The tenant's apps. Needs read.
    pub async fn apps(&self, caller: &Caller) -> Called<Vec<AppDefinition>> {
        self.run_read_key_fast(
            caller,
            async |ledger, grant, key| ledger.apps_for_key(grant, key).await,
            async |ledger, grant| ledger.apps(grant).await,
        )
        .await
    }

    /// Defines an app. Needs define.
    pub async fn define_app(&self, caller: &Caller, app: &AppDefinition) -> Called<AppDefinition> {
        self.change(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Define>| ledger.define_app(grant, app).await,
        )
        .await
    }

    /// Removes an app. Needs define.
    pub async fn remove_app(
        &self,
        caller: &Caller,
        id: &AppId,
    ) -> Called<Result<(), RemoveAppError>> {
        self.change(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Define>| ledger.remove_app(grant, id).await,
        )
        .await
    }

    /// The tenant's environments. Needs read.
    pub async fn environments(&self, caller: &Caller) -> Called<Vec<EnvironmentId>> {
        self.run_read_key_fast(
            caller,
            async |ledger, grant, key| ledger.environments_for_key(grant, key).await,
            async |ledger, grant| ledger.environments(grant).await,
        )
        .await
    }

    /// The tenant's meters. Needs read.
    pub async fn meters(&self, caller: &Caller) -> Called<Vec<MeterDefinition>> {
        self.run_read_key_fast(
            caller,
            async |ledger, grant, key| ledger.meters_for_key(grant, key).await,
            async |ledger, grant| ledger.meters(grant).await,
        )
        .await
    }

    /// Defines a meter. Needs define.
    pub async fn define_meter(
        &self,
        caller: &Caller,
        meter: &MeterDefinition,
    ) -> Called<Result<MeterDefinition, DefineMeterError>> {
        self.change(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Define>| ledger.define_meter(grant, meter).await,
        )
        .await
    }

    /// Removes a meter. Needs define.
    pub async fn remove_meter(
        &self,
        caller: &Caller,
        id: &MeterId,
    ) -> Called<Result<(), RemoveMeterError>> {
        self.change(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Define>| ledger.remove_meter(grant, id).await,
        )
        .await
    }

    /// Every price. Needs read.
    pub async fn prices(&self, caller: &Caller) -> Called<Vec<EffectivePrice>> {
        self.run_read_key_fast(
            caller,
            async |ledger, grant, key| ledger.prices_for_key(grant, key).await,
            async |ledger, grant| ledger.prices(grant).await,
        )
        .await
    }

    /// Sets a price. Needs define.
    pub async fn set_price(
        &self,
        caller: &Caller,
        price: &Price,
    ) -> Called<Result<Price, SetPriceError>> {
        self.change_then(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Define>| ledger.set_price(grant, price).await,
            // The budgets the price reprices are recounted at once, over each one's current
            // window; any a pass misses, the job recounts, since they are due.
            async |ledger, changed| match changed {
                Ok((price, passes)) => {
                    ledger.pass_now(&passes).await;
                    Ok(Ok(price))
                }
                Err(error) => Ok(Err(error)),
            },
        )
        .await
    }

    /// Removes a price. Needs define.
    pub async fn remove_price(
        &self,
        caller: &Caller,
        meter: &MeterId,
        starts_at: Timestamp,
    ) -> Called<Result<Price, RemovePriceError>> {
        self.change_then(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Define>| {
                ledger.remove_price(grant, meter, starts_at).await
            },
            // The budgets the price reprices are recounted at once, over each one's current
            // window; any a pass misses, the job recounts, since they are due.
            async |ledger, changed| match changed {
                Ok((price, passes)) => {
                    ledger.pass_now(&passes).await;
                    Ok(Ok(price))
                }
                Err(error) => Ok(Err(error)),
            },
        )
        .await
    }

    /// Runs a read-only `REPEATABLE READ` transaction on an already-authorized connection.
    async fn read_authorized<C: Capability, T>(
        &self,
        connection: &mut PgConnection,
        now: Timestamp,
        grant: &Grant<C>,
        call: impl AsyncFnOnce(&mut Ledger<'_>, &Grant<C>) -> Result<T, LedgerError>,
    ) -> Result<T, StoreError> {
        let mut transaction = connection
            .begin_with("BEGIN READ ONLY ISOLATION LEVEL REPEATABLE READ")
            .await
            .context(TransactionSnafu {
                doing: "beginning a read",
            })?;
        let answer = call(&mut self.ledger(&mut transaction, now), grant)
            .await
            .context(LedgerSnafu)?;
        transaction.commit().await.context(TransactionSnafu {
            doing: "ending a read",
        })?;
        Ok(answer)
    }

    /// Attempts the 1-statement cached budget state read for a key caller already admitted via
    /// [`Self::cached_key_grant`], populating the tenant snapshot on a cold miss. Returns `None`
    /// when the caller must fall back to a `REPEATABLE READ` snapshot (and a boolean saying
    /// whether the key was already verified in Postgres).
    async fn try_budgets_fast(
        &self,
        ledger: &mut Ledger<'_>,
        grant: &Grant<Read>,
        key: &KeyHash,
        only: Option<&BudgetId>,
    ) -> Result<Result<Option<Vec<BudgetState>>, (Refused, bool)>, StoreError> {
        let snapshot = match self.tenants.cache.get_tenant(&self.tenant) {
            Some(snapshot) => snapshot,
            None => match ledger.load_tenant_snapshot().await.context(LedgerSnafu)? {
                Some(snapshot) => {
                    self.tenants
                        .cache
                        .put_tenant(&self.tenant, Arc::clone(&snapshot));
                    snapshot
                }
                None => return Ok(Ok(None)),
            },
        };
        match ledger
            .budgets_fast_for_key(grant, key, &snapshot, only)
            .await
            .context(LedgerSnafu)?
        {
            FastBudgets::Hit(states) => Ok(Ok(Some(states))),
            FastBudgets::Unauthenticated => {
                self.tenants.cache.evict_key(&self.tenant, key);
                Ok(Err((Refused::Unauthenticated, true)))
            }
            FastBudgets::Stale => {
                self.tenants.cache.invalidate_tenant(&self.tenant);
                Ok(Err((Refused::Forbidden, false)))
            }
            FastBudgets::Fallback => Ok(Ok(None)),
        }
    }

    /// Every budget's state. Needs read.
    pub async fn budgets(&self, caller: &Caller) -> Called<Vec<BudgetState>> {
        self.with_connection(async |connection, now, permit| {
            match self.cached_key_grant::<Read>(caller, now, permit) {
                CachedGrant::Granted(hash, grant) => {
                    let fast = {
                        let mut ledger = self.ledger(&mut *connection, now);
                        self.try_budgets_fast(&mut ledger, &grant, hash, None)
                            .await?
                    };
                    match fast {
                        Ok(Some(states)) => return Ok(Ok(states)),
                        Err((refused, true)) => return Ok(Err(refused)),
                        Err((_, false)) => {
                            // Key was verified in Postgres; snapshot was stale.
                            return self
                                .read_authorized(connection, now, &grant, async |ledger, grant| {
                                    ledger.budgets(grant).await
                                })
                                .await
                                .map(Ok);
                        }
                        Ok(None) => {
                            // Key was not verified yet; confirm before reading.
                            let mut ledger = self.ledger(&mut *connection, now);
                            if matches!(
                                self.find_caller(&mut ledger, caller)
                                    .await
                                    .context(LedgerSnafu)?,
                                Found::Key(None)
                            ) {
                                return Ok(Err(Refused::Unauthenticated));
                            }
                            return self
                                .read_authorized(connection, now, &grant, async |ledger, grant| {
                                    ledger.budgets(grant).await
                                })
                                .await
                                .map(Ok);
                        }
                    }
                }
                CachedGrant::Refused(refused) => return Ok(Err(refused)),
                CachedGrant::Miss => {}
            }
            let mut ledger = self.ledger(&mut *connection, now);
            let found = self
                .find_caller(&mut ledger, caller)
                .await
                .context(LedgerSnafu)?;
            let entered = self
                .enter::<Read>(
                    &mut ledger,
                    caller,
                    found,
                    false,
                    None,
                    Shape::Outside,
                    permit,
                )
                .await?;
            let grant = match entered {
                Ok(grant) => grant,
                Err(refused) => return Ok(Err(refused)),
            };
            self.read_authorized(connection, now, &grant, async |ledger, grant| {
                ledger.budgets(grant).await
            })
            .await
            .map(Ok)
        })
        .await
    }

    /// One budget's state. Needs read.
    pub async fn budget(
        &self,
        caller: &Caller,
        id: &BudgetId,
    ) -> Called<Result<BudgetState, BudgetError>> {
        self.with_connection(async |connection, now, permit| {
            match self.cached_key_grant::<Read>(caller, now, permit) {
                CachedGrant::Granted(hash, grant) => {
                    let fast = {
                        let mut ledger = self.ledger(&mut *connection, now);
                        self.try_budgets_fast(&mut ledger, &grant, hash, Some(id))
                            .await?
                    };
                    match fast {
                        Ok(Some(mut states)) => {
                            if let Some(state) = states.pop() {
                                return Ok(Ok(Ok(state)));
                            }
                        }
                        Err((refused, true)) => return Ok(Err(refused)),
                        Err((_, false)) => {
                            return self
                                .read_authorized(connection, now, &grant, async |ledger, grant| {
                                    ledger.budget(grant, id).await
                                })
                                .await
                                .map(Ok);
                        }
                        Ok(None) => {
                            let mut ledger = self.ledger(&mut *connection, now);
                            if matches!(
                                self.find_caller(&mut ledger, caller)
                                    .await
                                    .context(LedgerSnafu)?,
                                Found::Key(None)
                            ) {
                                return Ok(Err(Refused::Unauthenticated));
                            }
                            return self
                                .read_authorized(connection, now, &grant, async |ledger, grant| {
                                    ledger.budget(grant, id).await
                                })
                                .await
                                .map(Ok);
                        }
                    }
                }
                CachedGrant::Refused(refused) => return Ok(Err(refused)),
                CachedGrant::Miss => {}
            }
            let mut ledger = self.ledger(&mut *connection, now);
            let found = self
                .find_caller(&mut ledger, caller)
                .await
                .context(LedgerSnafu)?;
            let entered = self
                .enter::<Read>(
                    &mut ledger,
                    caller,
                    found,
                    false,
                    None,
                    Shape::Outside,
                    permit,
                )
                .await?;
            let grant = match entered {
                Ok(grant) => grant,
                Err(refused) => return Ok(Err(refused)),
            };
            self.read_authorized(connection, now, &grant, async |ledger, grant| {
                ledger.budget(grant, id).await
            })
            .await
            .map(Ok)
        })
        .await
    }

    /// Defines a budget. Needs define.
    pub async fn define_budget(
        &self,
        caller: &Caller,
        new: &NewBudget,
    ) -> Called<Result<BudgetState, DefineBudgetError>> {
        self.change_then(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Define>| ledger.define_budget(grant, new).await,
            // A new budget counts the spend already in its window at once, rather than at the
            // job's next turn; if this pass fails, the job's does it, since the budget is due.
            async |ledger, defined| match defined {
                Ok((id, new)) => {
                    if new {
                        ledger.pass_now(&Passes::defined(id.clone())).await;
                    }
                    ledger.budget_state(&id).await.map(Ok)
                }
                Err(error) => Ok(Err(error)),
            },
        )
        .await
    }

    /// Changes a budget's limit. Needs define.
    pub async fn set_budget_limit(
        &self,
        caller: &Caller,
        id: &BudgetId,
        limit: Quantity,
    ) -> Called<Result<BudgetState, SetBudgetLimitError>> {
        self.change(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Define>| ledger.set_budget_limit(grant, id, limit).await,
        )
        .await
    }

    /// Freezes, archives, or reactivates a budget. Needs define.
    pub async fn set_budget_status(
        &self,
        caller: &Caller,
        id: &BudgetId,
        status: BudgetStatus,
    ) -> Called<Result<BudgetState, SetBudgetStatusError>> {
        self.change(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Define>| ledger.set_budget_status(grant, id, status).await,
        )
        .await
    }

    /// Renames a budget. Needs define.
    pub async fn rename_budget(
        &self,
        caller: &Caller,
        id: &BudgetId,
        name: &BudgetName,
    ) -> Called<Result<BudgetState, RenameBudgetError>> {
        self.change(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Define>| ledger.rename_budget(grant, id, name).await,
        )
        .await
    }

    /// Replaces a budget's alerts. Needs define.
    pub async fn set_budget_alerts(
        &self,
        caller: &Caller,
        id: &BudgetId,
        alerts: &AlertSet,
    ) -> Called<Result<BudgetState, SetBudgetAlertsError>> {
        self.change(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Define>| ledger.set_budget_alerts(grant, id, alerts).await,
        )
        .await
    }

    /// Runs the authoritative reservation path after a cached fast-path fallback, evicting the
    /// key if revoked or invalidating the tenant snapshot if configuration or anchoring changed.
    async fn reserve_fallback(
        &self,
        ledger: &mut Ledger<'_>,
        grant: &Grant<Spend>,
        key: &KeyHash,
        request: &ReserveRequest,
        cached_last_change: Option<i64>,
    ) -> Result<Result<Result<Reservation, ReserveError>, Refused>, StoreError> {
        let (answer, last_change) = ledger
            .reserve_with_change(grant, key, request)
            .await
            .context(LedgerSnafu)?;
        if matches!(answer, Err(Refused::Unauthenticated)) {
            self.tenants.cache.evict_key(&self.tenant, key);
        } else if cached_last_change.is_some_and(|seen| seen != last_change)
            || matches!(answer, Ok(Ok(_)))
        {
            self.tenants.cache.invalidate_tenant(&self.tenant);
        }
        Ok(answer)
    }

    /// Reserves. Needs spend.
    pub async fn reserve(
        &self,
        caller: &Caller,
        request: &ReserveRequest,
    ) -> Called<Result<Reservation, ReserveError>> {
        let Caller::Key(key) = caller else {
            return self
                .run_refusable(caller, async |_, _: &Grant<Spend>| {
                    Ok(Err(Refused::Forbidden))
                })
                .await;
        };
        self.with_connection(async |connection, now, permit| {
            let mut ledger = self.ledger(connection, now);
            match self.cached_key_grant::<Spend>(caller, now, permit) {
                CachedGrant::Granted(hash, grant) => {
                    let snapshot = if let Some(snapshot) =
                        self.tenants.cache.get_tenant(&self.tenant)
                    {
                        Some(snapshot)
                    } else {
                        let loaded = ledger.load_tenant_snapshot().await.context(LedgerSnafu)?;
                        if let Some(snapshot) = &loaded {
                            self.tenants
                                .cache
                                .put_tenant(&self.tenant, Arc::clone(snapshot));
                        }
                        loaded
                    };
                    if let Some(snapshot) = snapshot {
                        if let FastReserve::Granted(reservation) = ledger
                            .reserve_cached(&grant, hash, request, &snapshot)
                            .await
                            .context(LedgerSnafu)?
                        {
                            return Ok(Ok(Ok(reservation)));
                        }
                        return self
                            .reserve_fallback(
                                &mut ledger,
                                &grant,
                                hash,
                                request,
                                Some(snapshot.last_change),
                            )
                            .await;
                    }
                    return self
                        .reserve_fallback(&mut ledger, &grant, hash, request, None)
                        .await;
                }
                CachedGrant::Refused(refused) => return Ok(Err(refused)),
                CachedGrant::Miss => {}
            }
            let cold = ledger
                .cold_reserve_load(key, &request.id)
                .await
                .context(LedgerSnafu)?;
            match &cold.key {
                Some((used, last_used_at)) => {
                    self.tenants
                        .cache
                        .put_key(&self.tenant, key, used.clone(), *last_used_at);
                }
                None => self.tenants.cache.evict_key(&self.tenant, key),
            }
            if let Some(snapshot) = &cold.snapshot {
                self.tenants
                    .cache
                    .put_tenant(&self.tenant, Arc::clone(snapshot));
            }
            let entered = self
                .enter::<Spend>(
                    &mut ledger,
                    caller,
                    Found::Key(cold.key.map(|(used, _)| used)),
                    false,
                    None,
                    Shape::Outside,
                    permit,
                )
                .await?;
            let grant = match entered {
                Ok(grant) => grant,
                Err(refused) => return Ok(Err(refused)),
            };
            if let Some(existing) = cold.reservation {
                return Ok(Ok(Ledger::replay_stored(&existing, &grant, request)));
            }
            if let Some(snapshot) = cold.snapshot {
                if let FastReserve::Granted(reservation) = ledger
                    .reserve_cached(&grant, key, request, &snapshot)
                    .await
                    .context(LedgerSnafu)?
                {
                    return Ok(Ok(Ok(reservation)));
                }
                return self
                    .reserve_fallback(
                        &mut ledger,
                        &grant,
                        key,
                        request,
                        Some(snapshot.last_change),
                    )
                    .await;
            }
            self.reserve_fallback(&mut ledger, &grant, key, request, None)
                .await
        })
        .await
    }

    /// Settles. Needs spend.
    pub async fn settle(
        &self,
        caller: &Caller,
        request: &SettleRequest,
    ) -> Called<Result<Settlement, SettleError>> {
        let Caller::Key(key) = caller else {
            return self
                .run_refusable(caller, async |_, _: &Grant<Spend>| {
                    Ok(Err(Refused::Forbidden))
                })
                .await;
        };
        self.with_connection(async |connection, now, permit| {
            let mut ledger = self.ledger(connection, now);
            match self.cached_key_grant::<Spend>(caller, now, permit) {
                CachedGrant::Granted(hash, grant) => {
                    let answer = ledger
                        .settle(&grant, hash, request)
                        .await
                        .context(LedgerSnafu)?;
                    if matches!(answer, Err(Refused::Unauthenticated)) {
                        self.tenants.cache.evict_key(&self.tenant, hash);
                    }
                    return Ok(answer);
                }
                CachedGrant::Refused(refused) => return Ok(Err(refused)),
                CachedGrant::Miss => {}
            }
            let found = self
                .find_caller(&mut ledger, caller)
                .await
                .context(LedgerSnafu)?;
            let entered = self
                .enter::<Spend>(
                    &mut ledger,
                    caller,
                    found,
                    false,
                    None,
                    Shape::Outside,
                    permit,
                )
                .await?;
            match entered {
                Ok(grant) => {
                    let answer = ledger
                        .settle(&grant, key, request)
                        .await
                        .context(LedgerSnafu)?;
                    if matches!(answer, Err(Refused::Unauthenticated)) {
                        self.tenants.cache.evict_key(&self.tenant, key);
                    }
                    Ok(answer)
                }
                Err(refused) => Ok(Err(refused)),
            }
        })
        .await
    }

    /// Runs an uncached spend report on an already-authorized connection inside a `READ ONLY`
    /// `REPEATABLE READ` transaction with `spend_timeout` set in the `BEGIN` round trip.
    async fn spend_authorized(
        &self,
        connection: &mut PgConnection,
        now: Timestamp,
        grant: &Grant<Read>,
        query: &SpendQuery,
    ) -> Result<SpendReport, StoreError> {
        let mut transaction = connection
            .begin_with(spend_begin_sql(self.tenants.spend_timeout))
            .await
            .context(TransactionSnafu {
                doing: "beginning a read",
            })?;
        let answer = self
            .ledger(&mut transaction, now)
            .spend(grant, query)
            .await
            .context(LedgerSnafu)?;
        transaction.commit().await.context(TransactionSnafu {
            doing: "ending a read",
        })?;
        Ok(answer)
    }

    /// The spend report. Needs read. Its statements may take [`SPEND_FACTOR`] times the
    /// database timeout, since a busy organization's month takes seconds to add up.
    pub async fn spend(&self, caller: &Caller, query: &SpendQuery) -> Called<SpendReport> {
        self.with_connection(async |connection, now, permit| {
            match self.cached_key_grant::<Read>(caller, now, permit) {
                CachedGrant::Granted(hash, grant) => {
                    let snapshot = if let Some(snapshot) =
                        self.tenants.cache.get_tenant(&self.tenant)
                    {
                        Some(snapshot)
                    } else {
                        let mut ledger = self.ledger(&mut *connection, now);
                        let loaded = ledger.load_tenant_snapshot().await.context(LedgerSnafu)?;
                        if let Some(snapshot) = &loaded {
                            self.tenants
                                .cache
                                .put_tenant(&self.tenant, Arc::clone(snapshot));
                        }
                        loaded
                    };
                    if let Some(snapshot) = snapshot {
                        let mut transaction = connection
                            .begin_with(spend_begin_sql(self.tenants.spend_timeout))
                            .await
                            .context(TransactionSnafu {
                                doing: "beginning a read",
                            })?;
                        let fast = self
                            .ledger(&mut transaction, now)
                            .spend_cached(&grant, hash, query, &snapshot)
                            .await
                            .context(LedgerSnafu)?;
                        match fast {
                            FastSpend::Hit(report) => {
                                transaction.commit().await.context(TransactionSnafu {
                                    doing: "ending a read",
                                })?;
                                return Ok(Ok(report));
                            }
                            FastSpend::Unauthenticated => {
                                transaction.commit().await.context(TransactionSnafu {
                                    doing: "ending a read",
                                })?;
                                self.tenants.cache.evict_key(&self.tenant, hash);
                                return Ok(Err(Refused::Unauthenticated));
                            }
                            FastSpend::Stale => {
                                // Key was verified in Postgres; snapshot was stale. Reuse the
                                // already-open REPEATABLE READ transaction (with spend_timeout
                                // already set) for a consistent fresh read.
                                self.tenants.cache.invalidate_tenant(&self.tenant);
                                let report = self
                                    .ledger(&mut transaction, now)
                                    .spend(&grant, query)
                                    .await
                                    .context(LedgerSnafu)?;
                                transaction.commit().await.context(TransactionSnafu {
                                    doing: "ending a read",
                                })?;
                                return Ok(Ok(report));
                            }
                        }
                    }
                    // Snapshot wasn't found (tenant missing); verify caller before falling back.
                    let mut ledger = self.ledger(&mut *connection, now);
                    if matches!(
                        self.find_caller(&mut ledger, caller)
                            .await
                            .context(LedgerSnafu)?,
                        Found::Key(None)
                    ) {
                        return Ok(Err(Refused::Unauthenticated));
                    }
                    return self
                        .spend_authorized(connection, now, &grant, query)
                        .await
                        .map(Ok);
                }
                CachedGrant::Refused(refused) => return Ok(Err(refused)),
                CachedGrant::Miss => {}
            }
            let mut ledger = self.ledger(&mut *connection, now);
            let found = self
                .find_caller(&mut ledger, caller)
                .await
                .context(LedgerSnafu)?;
            let entered = self
                .enter::<Read>(
                    &mut ledger,
                    caller,
                    found,
                    false,
                    None,
                    Shape::Outside,
                    permit,
                )
                .await?;
            match entered {
                Ok(grant) => self
                    .spend_authorized(connection, now, &grant, query)
                    .await
                    .map(Ok),
                Err(refused) => Ok(Err(refused)),
            }
        })
        .await
    }

    /// Where the tenant's kept spend starts. Needs read.
    pub async fn retention(&self, caller: &Caller) -> Called<Retention> {
        self.run_read_key_fast(
            caller,
            async |ledger, grant, key| {
                Ok(ledger
                    .retention_for_key(grant, key)
                    .await?
                    .map(|kept_since| Retention { kept_since }))
            },
            async |ledger, _grant| {
                Ok(Retention {
                    kept_since: ledger.kept_since().await?,
                })
            },
        )
        .await
    }

    /// The tenant's keys. Needs audit.
    pub async fn keys(&self, caller: &Caller) -> Called<Vec<ApiKey>> {
        self.run(caller, async |ledger, grant: &Grant<Audit>| {
            ledger.keys(grant).await
        })
        .await
    }

    /// Creates a key with an id and secret the server chose, before calling, keeping only the
    /// secret's hash. Needs keys.
    pub async fn create_key(
        &self,
        caller: &Caller,
        id: &KeyId,
        hash: &KeyHash,
        request: &KeyRequest,
    ) -> Called<Result<ApiKey, CreateKeyError>> {
        self.change(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Keys>| ledger.create_key(grant, id, hash, request).await,
        )
        .await
    }

    /// Revokes a key. Needs keys.
    pub async fn revoke_key(
        &self,
        caller: &Caller,
        id: &KeyId,
    ) -> Called<Result<(), RevokeKeyError>> {
        let answer = self
            .change(
                caller,
                Share::Locked,
                async |ledger, grant: &Grant<Keys>| ledger.revoke_key(grant, id).await,
            )
            .await?;
        if matches!(answer, Ok(Ok(()))) {
            self.tenants.cache.evict_tenant_keys(&self.tenant);
        }
        Ok(answer)
    }

    /// The organization's GitHub connections. Needs audit.
    pub async fn github_connections(&self, caller: &Caller) -> Called<Vec<GitHubConnection>> {
        self.read(caller, async |ledger, grant: &Grant<Audit>| {
            ledger.github_connections(grant).await
        })
        .await
    }

    /// Connects a GitHub installation on `account`, which the server has checked the caller's
    /// GitHub account owns, with a key whose id and secret's hash the server chose. A refusal
    /// rolls the key back with it. Needs keys.
    pub async fn connect_github(
        &self,
        caller: &Caller,
        request: &ConnectGitHub,
        account: &GitHubAccount,
        id: &KeyId,
        hash: &KeyHash,
    ) -> Called<Result<GitHubConnection, ConnectGitHubError>> {
        self.transact(
            caller,
            Share::Locked,
            None,
            async |ledger, grant: &Grant<Keys>| {
                ledger
                    .connect_github(grant, request, account, id, hash)
                    .await
                    .context(LedgerSnafu)
            },
            async |_, connection| Ok(connection),
        )
        .await
    }

    /// Sets how a GitHub connection meters. Needs define.
    pub async fn set_github_settings(
        &self,
        caller: &Caller,
        installation: GitHubId,
        settings: &GitHubSettings,
    ) -> Called<Result<GitHubSettings, SetGitHubSettingsError>> {
        self.change(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Define>| {
                ledger
                    .set_github_settings(grant, installation, settings)
                    .await
            },
        )
        .await
    }

    /// Disconnects a GitHub installation, revoking its key. Needs keys.
    pub async fn disconnect_github(
        &self,
        caller: &Caller,
        installation: GitHubId,
    ) -> Called<Result<(), DisconnectGitHubError>> {
        let answer = self
            .change(
                caller,
                Share::Locked,
                async |ledger, grant: &Grant<Keys>| {
                    ledger.disconnect_github(grant, installation).await
                },
            )
            .await?;
        if matches!(answer, Ok(Ok(()))) {
            self.tenants.cache.evict_tenant_keys(&self.tenant);
        }
        Ok(answer)
    }

    /// A page of the change history, newest first, from before `before` if given. Needs audit.
    pub async fn history(&self, caller: &Caller, before: Option<SafeInt>) -> Called<HistoryPage> {
        self.run(caller, async |ledger, grant: &Grant<Audit>| {
            ledger.history(grant, before).await
        })
        .await
    }

    /// The tenant's members. Needs audit.
    pub async fn members(&self, caller: &Caller) -> Called<Vec<Member>> {
        self.run(caller, async |ledger, grant: &Grant<Audit>| {
            ledger.members(grant).await
        })
        .await
    }

    /// Adds a member, if `policy` makes a person a member when added; otherwise refuses with the
    /// policy's message, once the caller is found to be allowed to add one, and changes nothing.
    /// A candidate id for a new person is made before the transaction, every call, and used only
    /// if no person has the email. A person newly added by email is mailed that they were,
    /// telling them to sign in at `mail_origin`, when the deployment sends mail (`Some`) and the
    /// request asks for it, within the day's caps; one added by GitHub account never is, since
    /// Tidegate has no address of theirs it can trust. Needs members.
    pub async fn add_member(
        &self,
        caller: &Caller,
        request: &NewMember,
        policy: &dyn SignInPolicy,
        mail_origin: Option<&Origin>,
    ) -> Called<Result<AddedMember, AddMemberError>> {
        let candidate = new_person_id(&mut rand::rng());
        let note = policy.invitation_note();
        let invitee = match &request.newcomer {
            Newcomer::Email(email) => Some(email),
            Newcomer::GitHub(_) => None,
        };
        // Only a person holds members, so a caller allowed to add one is always a person.
        let invitation = mail_origin
            .filter(|_origin| request.mail)
            .zip(invitee)
            .zip(caller.person())
            .map(|((origin, invitee), inviter)| Invitation {
                inviter,
                invitee,
                role: request.role,
                joining: Joining::WhenAdded,
                note: note.as_deref(),
                origin,
            });
        self.change(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Members>| match policy.joining() {
                Joining::WhenAdded => {
                    ledger
                        .add_member(grant, request, &candidate, invitation.as_ref())
                        .await
                }
                Joining::WhenAccepted => Ok(Err(AddMemberError::MembershipNeedsAcceptance(
                    MembershipNeedsAcceptance::new(policy.add_member_refusal()),
                ))),
            },
        )
        .await
    }

    /// Changes a member's role. Needs members.
    pub async fn set_member_role(
        &self,
        caller: &Caller,
        person: &PersonId,
        role: PersonRole,
    ) -> Called<Result<Member, SetMemberRoleError>> {
        self.change_refusable(
            caller,
            Share::Unlocked,
            async |ledger, grant: &Grant<Members>| {
                let Some(me) = caller.person() else {
                    return Ok(Err(Refused::Forbidden));
                };
                Ok(ledger
                    .set_member_role(grant, me, person, role)
                    .await?
                    .ok_or(Refused::Forbidden))
            },
            async |_, answer| Ok(answer),
        )
        .await
    }

    /// Whether budget alerts are mailed to the caller here, by their own setting; `mail` says
    /// whether the deployment sends mail at all. Needs leave: only a member acting as themselves
    /// has a setting of their own, never a key or a person standing in.
    pub async fn alert_preference(&self, caller: &Caller, mail: bool) -> Called<AlertPreference> {
        self.run_refusable(caller, async |ledger, grant: &Grant<Leave>| {
            let Some(me) = caller.person() else {
                return Ok(Err(Refused::Forbidden));
            };
            Ok(ledger
                .alert_preference(grant, me, mail)
                .await?
                .ok_or(Refused::Forbidden))
        })
        .await
    }

    /// Sets the caller's own setting for budget alerts here. Needs leave, as
    /// [`Self::alert_preference`] does. One statement, outside a transaction, which changes only
    /// the caller's membership: no history, and no lock held past it.
    pub async fn set_alert_preference(
        &self,
        caller: &Caller,
        setting: Option<bool>,
        mail: bool,
    ) -> Called<AlertPreference> {
        self.run_refusable(caller, async |ledger, grant: &Grant<Leave>| {
            let Some(me) = caller.person() else {
                return Ok(Err(Refused::Forbidden));
            };
            Ok(ledger
                .set_alert_preference(grant, me, setting, mail)
                .await?
                .ok_or(Refused::Forbidden))
        })
        .await
    }

    /// The organization's alert address. Needs audit.
    pub async fn alert_address(&self, caller: &Caller) -> Called<AlertAddress> {
        self.run(caller, async |ledger, grant: &Grant<Audit>| {
            ledger.alert_address(grant).await
        })
        .await
    }

    /// Sets the organization's alert address, and queues its confirmation, linking to `origin`'s
    /// page with a token made here. `None` for `origin` means the deployment sends no mail, and
    /// refuses it, once the caller is found allowed to. Needs members.
    pub async fn set_alert_address(
        &self,
        caller: &Caller,
        address: &Email,
        origin: Option<&Origin>,
    ) -> Called<Result<AlertAddress, SetAlertAddressError>> {
        let token = new_token(TokenKind::Confirmation, &mut rand::rng());
        self.change(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Members>| match origin {
                Some(origin) => ledger
                    .set_alert_address(grant, address, &token, origin)
                    .await
                    .map(|set| set.map_err(SetAlertAddressError::TooManyConfirmations)),
                None => Ok(Err(SetAlertAddressError::MailOff(MailOff {}))),
            },
        )
        .await
    }

    /// Removes the organization's alert address, if it has one. Needs members.
    pub async fn remove_alert_address(&self, caller: &Caller) -> Called<()> {
        self.change(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Members>| ledger.remove_alert_address(grant).await,
        )
        .await
    }

    /// Every Slack channel the organization's alerts are posted to. Needs audit.
    pub async fn slack_channels(&self, caller: &Caller) -> Called<Vec<SlackChannel>> {
        self.run(caller, async |ledger, grant: &Grant<Audit>| {
            ledger.slack_channels(grant).await
        })
        .await
    }

    /// Starts adding a Slack channel that is to get `posts`: records the addition as the
    /// caller's session, by its hash, under `state`, and answers where to send them,
    /// Slack's page for `slack`'s app, which sends them back to `origin`'s callback. `None` for
    /// `slack` means the deployment posts nothing to Slack, and refuses it, once the caller is
    /// found allowed to. Needs members, which only a person holds, through a session: a person's
    /// call carries `session`.
    pub async fn start_slack_install(
        &self,
        caller: &Caller,
        session: Option<&Token>,
        posts: &ChannelPosts,
        state: &Token,
        slack: Option<&SlackApp>,
        origin: &Origin,
    ) -> Called<Result<SlackInstallStart, StartSlackInstallError>> {
        self.change(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Members>| {
                let (Some(slack), Some(session)) = (slack, session) else {
                    return Ok(Err(StartSlackInstallError::SlackOff(SlackOff {})));
                };
                let started = ledger
                    .start_slack_install(grant, &session.hash(), posts, state)
                    .await?;
                Ok(started.map(|()| SlackInstallStart {
                    url: slack
                        .authorization_url(&origin.slack_callback_uri(), state.expose())
                        .to_string(),
                }))
            },
        )
        .await
    }

    /// Adds the Slack channel `installed`, getting `posts`, as the caller, whom its welcome
    /// post names, linking to `origin`. Needs members.
    pub async fn add_slack_channel(
        &self,
        caller: &Caller,
        installed: &Installed,
        posts: &ChannelPosts,
        origin: &Origin,
    ) -> Called<SlackChannel> {
        self.change_refusable(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Members>| {
                let Some(person) = caller.person() else {
                    return Ok(Err(Refused::Forbidden));
                };
                Ok(Ok(ledger
                    .add_slack_channel(grant, person, installed, posts, origin)
                    .await?))
            },
            async |_, added| Ok(added),
        )
        .await
    }

    /// Changes what a Slack channel gets. Needs members.
    pub async fn set_slack_channel_alerts(
        &self,
        caller: &Caller,
        workspace: &SlackWorkspaceId,
        channel: &SlackChannelId,
        posts: &ChannelPosts,
    ) -> Called<Result<SlackChannel, SetChannelAlertsError>> {
        self.change(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Members>| {
                ledger
                    .set_slack_channel_alerts(grant, workspace, channel, posts)
                    .await
            },
        )
        .await
    }

    /// Removes a Slack channel from the organization's alerts. Needs members.
    pub async fn remove_slack_channel(
        &self,
        caller: &Caller,
        workspace: &SlackWorkspaceId,
        channel: &SlackChannelId,
    ) -> Called<Result<(), RemoveSlackChannelError>> {
        self.change(
            caller,
            Share::Locked,
            async |ledger, grant: &Grant<Members>| {
                ledger.remove_slack_channel(grant, workspace, channel).await
            },
        )
        .await
    }

    /// What the caller may do in the tenant: every capability their role allows, or, for a
    /// person standing in, their set. Needs no capability, only a caller the tenant identifies
    /// (one of its members, one of its keys, or a person the admission policy lets stand in) and
    /// admission refuses nothing of, so a client shows a caller exactly what their calls would be
    /// let do.
    pub async fn access(&self, caller: &Caller) -> Called<Access> {
        self.with_connection(async |connection, now, permit| {
            let mut ledger = self.ledger(connection, now);
            let found = self
                .find_caller(&mut ledger, caller)
                .await
                .context(LedgerSnafu)?;
            let identity = match self.identity(&mut ledger, caller, found, false).await? {
                Ok(identity) => identity,
                Err(refused) => return Ok(Err(refused)),
            };
            if let Err(refused) = self.admit(caller, &identity, Needs::Access, now, permit) {
                return Ok(Err(refused));
            }
            self.admitted(
                &mut ledger,
                caller,
                &identity,
                Needs::Access,
                Shape::Outside,
            )
            .await?;
            Ok(Ok(Access {
                capabilities: identity.capabilities(),
            }))
        })
        .await
    }

    /// Removes a member. Needs members, except to remove oneself, which is leaving, and needs
    /// leave: any member may leave, but the last admin.
    pub async fn remove_member(
        &self,
        caller: &Caller,
        person: &PersonId,
    ) -> Called<Result<(), RemoveMemberError>> {
        if caller.person() == Some(person) {
            return self.leave(caller, person).await;
        }
        self.change_refusable(
            caller,
            Share::Unlocked,
            async |ledger, grant: &Grant<Members>| {
                let Some(me) = caller.person() else {
                    return Ok(Err(Refused::Forbidden));
                };
                Ok(ledger
                    .remove_member(grant, me, person)
                    .await?
                    .ok_or(Refused::Forbidden))
            },
            async |_, answer| Ok(answer),
        )
        .await
    }

    /// Removes `me`, the caller, from the tenant's members. Needs leave. Like every change of a
    /// membership, it finds its caller without the share lock, since its statement locks their
    /// row itself.
    async fn leave(&self, caller: &Caller, me: &PersonId) -> Called<Result<(), RemoveMemberError>> {
        self.change_refusable(
            caller,
            Share::Unlocked,
            async |ledger, grant: &Grant<Leave>| {
                Ok(ledger.leave(grant, me).await?.ok_or(Refused::Forbidden))
            },
            async |_, answer| Ok(answer),
        )
        .await
    }
}
