//! The load gate: the middleware in front of every route that uses the database, which keeps
//! one caller, or a burst of them, from starving the rest (DESIGN.md, "Load"). It reads each
//! call's body, holds the call in a line until a slot is free, in the order calls came, and answers
//! it once it is clear it can't be served within the latency budget: a 429 `TooManyRequests` when
//! the line it was waiting in was the caller's own, and a 503 `Unavailable` when it was the
//! replica's, each with `Retry-After`. Which routes it holds, and who a caller is, are
//! [`tidegate_domain::load`]'s.
//!
//! A call in the general lane takes one of its caller's slots, then one of the replica's, of
//! which there are as many as the pool has connections, so the pool's own wait almost never
//! comes into it. A spend report takes its caller's one slot for reports, then one of the
//! replica's two for reports, then one of the replica's slots that every call shares. A caller that
//! has yet to authenticate on this replica, and so is told apart only by its address, first takes
//! one of the strangers' shares of those the replica's callers share, half of each: it waits for
//! that before it joins a line callers who have authenticated wait in, so however many
//! addresses calls come from, they only ever delay each other.
//!
//! Each slot is held from the moment the call takes it until its response is made, whether it
//! succeeds or fails, or until it is dropped, as when its client goes away, but for the time it
//! waits on another service ([`step_outside`]). A call holds at most one connection at a time, so
//! a replica holds no more connections than slots. (A connection goes back to the pool a round trip
//! after its call ends, since sqlx tests it on its way back, so a call that takes the slot in that
//! moment waits that long in the pool.)
//!
//! Everything here is the replica's own, in memory: replicas don't share their lines, as each
//! has its own pool.

mod answers;
mod bodies;
mod memory;
mod proven;
mod registrations;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Request, State};
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, Method};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tidegate_domain::access::Refusal;
use tidegate_domain::config::LoadConfig;
use tidegate_domain::credentials::{BearerToken, parse_bearer};
use tidegate_domain::errors::{Never, TooManyRequests, Unavailable};
use tidegate_domain::load::{
    BODY_LIMIT, CallerKey, Lane, OUTSIDE_PER_REPLICA, SPEND_FACTOR, SPEND_PER_CALLER,
    SPEND_PER_REPLICA, body_limit, caller, hopeless, lane, retry_after, strangers_share,
};
use tidegate_domain::paths::ServerPath;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

use crate::connection::Link;
use crate::http::error::ApiError;
use crate::http::extract::PreParsedBearer;
use crate::load::answers::Answers;
use crate::load::bodies::Bodies;
use crate::load::proven::Proven;
use crate::load::registrations::Registrations;
use crate::log::ErrorCause;

/// The header that names the tool an MCP `tools/call` runs.
const MCP_NAME: &str = "mcp-name";

/// The header that carries the addresses a request came through, which the trusted proxies in
/// front of the server append to.
const FORWARDED_FOR: &str = "x-forwarded-for";

/// The code a 503 the gate answers carries.
const BUSY: &str = "busy";

/// A load-gate lane for routes a deployment adds: every request matching `path` (and `method`,
/// when set) waits in `lane`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteLane {
    /// The HTTP method that waits, or `None` for any method on `path`.
    pub method: Option<Method>,
    /// The path or prefix that waits.
    pub path: ServerPath,
    /// The lane it waits in.
    pub lane: Lane,
    /// The most bytes of its body the gate reads; a longer one is 413. [`BODY_LIMIT`] unless
    /// [`Self::body_limit`] sets it.
    pub body_limit: usize,
}

impl RouteLane {
    /// Every request to `path`, of any method, waits in `lane`.
    pub fn any(path: ServerPath, lane: Lane) -> Self {
        Self {
            method: None,
            path,
            lane,
            body_limit: BODY_LIMIT,
        }
    }

    /// Every `method` request to `path` waits in `lane`.
    pub fn method(method: Method, path: ServerPath, lane: Lane) -> Self {
        Self {
            method: Some(method),
            path,
            lane,
            body_limit: BODY_LIMIT,
        }
    }

    /// The same rule, reading bodies of up to `bytes`. None can be larger than the half of
    /// [`tidegate_domain::load::BODIES_PER_REPLICA`] its caller shares with others.
    #[must_use]
    pub fn body_limit(self, bytes: usize) -> Self {
        Self {
            body_limit: bytes,
            ..self
        }
    }

    /// Whether a request with `method` and `path` matches this rule.
    pub fn matches(&self, method: &Method, path: &str) -> bool {
        self.method.as_ref().is_none_or(|m| m == method) && self.path.claims(path)
    }
}

/// The replica's load gate. Cheap to clone: every clone is the same gate.
#[derive(Clone, Debug)]
pub struct Gate {
    inner: Arc<Inner>,
    /// Additional lane rules registered by a deployment's added routes.
    lanes: Arc<[RouteLane]>,
}

#[derive(Debug)]
struct Inner {
    /// How many proxies in front of the server append to `X-Forwarded-For`.
    proxy_hops: u32,
    /// The replica's slots, one for each of the pool's connections, which every call takes.
    replica: Shared,
    /// Every call that uses the database but a spend report.
    general: Arc<LaneLines>,
    /// Spend reports.
    spend: Arc<LaneLines>,
    /// The calls to other services the replica's requests have in flight.
    outside: Shared,
    /// The tokens this replica has seen authenticate.
    proven: Proven,
    /// The memory the replica gives request bodies.
    bodies: Bodies,
    /// The memory the replica gives answers their clients have yet to read.
    answers: Answers,
    /// How often agents register with the replica.
    registrations: Registrations,
}

/// A lane's own lines, and what its calls take.
#[derive(Debug)]
struct LaneLines {
    /// How long a call of the lane may take, waiting included.
    budget: Duration,
    /// How many of the lane's slots each caller has.
    per_caller: usize,
    /// Each caller's line, while it has a call in flight or waiting, and how many it has.
    callers: Mutex<HashMap<CallerKey, Member>>,
    /// The replica's slots of the lane's own, taken before those every call shares: the spend
    /// lane's, none for the general lane.
    own: Option<Shared>,
    /// How long the lane's calls hold the replica's slot, of late.
    held: Estimate,
}

/// A caller's line in a lane, and how many of its calls hold or wait for one of its slots.
/// `line` is created lazily only once a caller saturates `per_caller` slots.
#[derive(Debug)]
struct Member {
    line: Option<Arc<Line>>,
    calls: usize,
}

impl Gate {
    /// The gate for a replica whose pool has `pool_size` connections, by `config`.
    pub fn new(pool_size: u32, config: &LoadConfig) -> Self {
        let lanes = |budget: Duration, per_caller: usize, own: Option<Shared>| {
            Arc::new(LaneLines {
                budget,
                per_caller,
                callers: Mutex::new(HashMap::new()),
                own,
                held: Estimate::default(),
            })
        };
        Self {
            inner: Arc::new(Inner {
                proxy_hops: config.proxy_hops,
                replica: Shared::new(count(pool_size)),
                general: lanes(config.budget, count(config.per_caller), None),
                spend: lanes(
                    config.budget.saturating_mul(SPEND_FACTOR),
                    SPEND_PER_CALLER,
                    Some(Shared::new(SPEND_PER_REPLICA)),
                ),
                outside: Shared::new(OUTSIDE_PER_REPLICA),
                proven: Proven::default(),
                bodies: Bodies::default(),
                answers: Answers::default(),
                registrations: Registrations::default(),
            }),
            lanes: Arc::from([]),
        }
    }

    /// The same gate (sharing its replica and caller slots), also holding requests matching
    /// `lanes`.
    #[must_use]
    pub fn with_lanes(&self, lanes: impl IntoIterator<Item = RouteLane>) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            lanes: self.lanes.iter().cloned().chain(lanes).collect(),
        }
    }

    /// The lane a request waits in and the most bytes of its body to read: the server's own
    /// ([`lane`], [`body_limit`]), or the first matching rule registered on this gate.
    fn rule_for(
        &self,
        method: &Method,
        path: &str,
        mcp_name: Option<&str>,
    ) -> Option<(Lane, usize)> {
        lane(method, path, mcp_name)
            .map(|lane| (lane, body_limit(path)))
            .or_else(|| {
                self.lanes
                    .iter()
                    .find(|rule| rule.matches(method, path))
                    .map(|rule| (rule.lane, rule.body_limit))
            })
    }

    /// Whether the token with this hash names its own caller now, having authenticated here of
    /// late ([`token_proven`]).
    pub fn knows(&self, token: &str) -> bool {
        self.inner.proven.holds(token, now())
    }

    /// How many callers the gate keeps a line for: those with a call in flight or waiting, in
    /// either lane. Every other caller's is gone.
    pub fn callers(&self) -> usize {
        [&self.inner.general, &self.inner.spend]
            .into_iter()
            .map(|lines| {
                lines
                    .callers
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .len()
            })
            .sum()
    }

    /// How many addresses the gate keeps count of for having registered agents of late: each only
    /// until it may register as many at once as one that never has.
    pub fn registering(&self) -> usize {
        self.inner.registrations.addresses()
    }

    /// Takes the slots a call of `lane` from `caller`, arrived at `arrived`, needs, waiting its
    /// turn for each; or the refusal, once it is clear the call can't be served within the lane's
    /// budget. `address` is its client's address, whoever the caller is, and `token` the hash of the
    /// token it presented, proven or not.
    async fn admit(
        &self,
        lane: Lane,
        caller: CallerKey,
        address: CallerKey,
        token: Option<String>,
        arrived: Instant,
    ) -> Result<Admitted, Refused> {
        let lines = match lane {
            Lane::General => &self.inner.general,
            Lane::Spend => &self.inner.spend,
        };
        let wait = Wait::Until {
            deadline: arrived + lines.budget,
            held: lines.held.get(),
        };
        let stranger = caller.is_stranger();
        let (joined, caller_line) = Joined::new(lines, caller);
        let own = match caller_line {
            Some(line) => Some(line.enter(wait).await.map_err(Refused::Caller)?),
            None => None,
        };
        let slots = self
            .inner
            .take(lines, stranger, wait)
            .await
            .map_err(Refused::Replica)?;
        Ok(Admitted {
            call: Arc::new(Call {
                gate: Arc::clone(&self.inner),
                lines: Arc::clone(lines),
                stranger,
                address,
                token,
                slots: Mutex::new(Some(slots)),
                returning: tokio::sync::Mutex::default(),
            }),
            _own: own,
            _joined: joined,
        })
    }
}

impl Inner {
    /// Takes the slots a call in the lane of `lines` shares with other callers' calls, waiting its
    /// turn for each: a `stranger`'s shares first, so that it holds nothing a caller who has
    /// authenticated waits for until it has them.
    async fn take(&self, lines: &LaneLines, stranger: bool, wait: Wait) -> Result<Slots, u32> {
        let shares = if stranger {
            [
                match &lines.own {
                    Some(own) => Some(own.strangers.enter(wait).await?),
                    None => None,
                },
                Some(self.replica.strangers.enter(wait).await?),
            ]
        } else {
            [None, None]
        };
        let lane = match &lines.own {
            Some(own) => Some(own.everyone.enter(wait).await?),
            None => None,
        };
        let replica = self.replica.everyone.enter(wait).await?;
        Ok(Slots {
            started: now(),
            _held: (replica, lane, shares),
        })
    }
}

/// The slots a call shares with other callers' calls, given back together.
#[derive(Debug)]
struct Slots {
    /// When it took the replica's.
    started: Instant,
    /// The replica's, the lane's own if it has one, and the strangers' shares of each if the
    /// caller is one.
    _held: (
        OwnedSemaphorePermit,
        Option<OwnedSemaphorePermit>,
        [Option<OwnedSemaphorePermit>; 2],
    ),
}

/// An admitted call, whose slots go back when it ends, however it ends.
struct Admitted {
    /// The call, which its handler reaches through [`CALL`].
    call: Arc<Call>,
    /// The caller's own slot, if its calls had saturated them.
    _own: Option<OwnedSemaphorePermit>,
    /// The call's place among its caller's calls, which lets the caller's line go once the last
    /// one ends.
    _joined: Joined,
}

/// A call the gate has admitted, while its handler runs.
#[derive(Debug)]
struct Call {
    gate: Arc<Inner>,
    /// Its lane, whose estimate each time it holds a slot joins.
    lines: Arc<LaneLines>,
    /// Whether its caller had yet to authenticate when it came.
    stranger: bool,
    /// Its client's address, whoever its caller is.
    address: CallerKey,
    /// The hash of the bearer token it presented, if it did.
    token: Option<String>,
    /// The slots it shares with other callers' calls: none while it waits on another service.
    slots: Mutex<Option<Slots>>,
    /// Held while it waits its turn to come back from another service.
    returning: tokio::sync::Mutex<()>,
}

tokio::task_local! {
    /// The call the running task's request is, once the gate has admitted it. Requests the gate
    /// lets pass have none, nor do background tasks.
    static CALL: Arc<Call>;
}

impl Call {
    /// Gives the shared slots back, adding how long they were held to the lane's estimate.
    fn give_back(&self) {
        let slots = self.slots().take();
        if let Some(slots) = slots {
            self.lines
                .held
                .add(now().saturating_duration_since(slots.started));
        }
    }

    /// Waits its turn for the shared slots again, unless it has them already: of several calls a
    /// request has out at once, the first back takes them for all, and a second that waited for
    /// more could be waiting for its own request to end.
    async fn come_back(&self) {
        let _returning = self.returning.lock().await;
        if self.slots().is_some() {
            return;
        }
        // Waiting its turn, it is never refused.
        if let Ok(slots) = self.gate.take(&self.lines, self.stranger, Wait::Turn).await {
            *self.slots() = Some(slots);
        }
    }

    fn slots(&self) -> MutexGuard<'_, Option<Slots>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The replica's requests have as many calls to other services in flight as they may
/// ([`OUTSIDE_PER_REPLICA`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Full;

/// Runs `work`, which calls another service, without holding a database slot: if this is a request
/// the gate admitted, its slots (but for its caller's own, so the caller's limit still bounds how
/// many it has out) go back while `work` runs, and it waits its turn for them again before this
/// returns. That wait is never refused, since what the call was for is already done; at most
/// [`OUTSIDE_PER_REPLICA`] calls are out or waiting to come back. Past that, `work` never runs.
/// Anywhere else, such as in a background task, this only runs `work`.
pub(crate) async fn step_outside<T>(work: impl Future<Output = T>) -> Result<T, Full> {
    let Ok(call) = CALL.try_with(Arc::clone) else {
        return Ok(work.await);
    };
    let _place = call.gate.outside.try_enter(call.stranger).ok_or(Full)?;
    call.give_back();
    let answer = work.await;
    call.come_back().await;
    Ok(answer)
}

/// The bearer token the running request presented is good, by the check that decides it: from here
/// on it names its own caller on this replica, for [`tidegate_domain::load::PROVEN_FOR`] since it
/// was last seen to be. [`crate::http::extract::Credential`] calls it for a session, and the
/// server's own handlers for the rest; a deployment's handler that has a tenant check an API key
/// may call it once the tenant has. Nothing else may: that a call succeeded doesn't say its token
/// was looked at.
pub fn token_proven() {
    with_token(|proven, token| proven.add(token, now()));
}

/// The bearer token the running request presented is refused: it stops naming a caller.
pub fn token_refused() {
    with_token(Proven::forget);
}

/// Calls `tell` with the running request's token, if it is one the gate admitted that has one.
fn with_token(tell: impl FnOnce(&Proven, &str)) {
    // Outside a gated request there is nothing to tell.
    if let Ok(call) = CALL.try_with(Arc::clone)
        && let Some(token) = &call.token
    {
        tell(&call.gate.proven, token);
    }
}

/// Counts the running request as an agent's registration, unless too many have come from its
/// address, or to the replica, of late ([`tidegate_domain::load::REGISTRATIONS_PER_ADDRESS`],
/// [`tidegate_domain::load::REGISTRATIONS_PER_REPLICA`]): then, the seconds to wait before trying
/// again. A request the gate didn't admit is never counted.
pub(crate) fn register() -> Result<(), u32> {
    CALL.try_with(|call| call.gate.registrations.take(&call.address, now()))
        .unwrap_or(Ok(()))
}

/// Why the gate refused a call, with the seconds to wait before trying again.
#[derive(Clone, Copy, Debug)]
enum Refused {
    /// The caller's own line couldn't serve it in time: a 429.
    Caller(u32),
    /// The replica's couldn't: a 503.
    Replica(u32),
    /// The replica had no memory for its body, or needed it for another's: a 503.
    Memory(u32),
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        let (seconds, why) = match self {
            Self::Caller(seconds) => {
                return ApiError::<Never>::TooManyRequests(TooManyRequests {
                    retry_after: seconds,
                })
                .into_response();
            }
            Self::Replica(seconds) => (
                seconds,
                "the replica's slots couldn't serve it within its budget",
            ),
            Self::Memory(seconds) => (seconds, "the replica's memory for request bodies is full"),
        };
        let mut response = ApiError::<Never>::NotAdmitted(Refusal::Unavailable(Unavailable::new(
            "Tidegate has too many calls in flight to serve this one in time.",
            Some(BUSY.to_owned()),
            Some(seconds),
        )))
        .into_response();
        response.extensions_mut().insert(ErrorCause(format!(
            "the load gate refused the call: {why}, retry after {seconds} s"
        )));
        response
    }
}

/// A caller's place in a lane: its line, made lazily only when its calls saturate `per_caller`,
/// and gone once its last call ends, so the gate keeps nothing of a caller that has none.
struct Joined {
    lines: Arc<LaneLines>,
    caller: CallerKey,
    /// True when this call took a caller slot directly without acquiring from `Member::line`.
    fast_slot: bool,
}

impl Joined {
    fn new(lines: &Arc<LaneLines>, caller: CallerKey) -> (Self, Option<Arc<Line>>) {
        let mut callers = lines.callers.lock().unwrap_or_else(PoisonError::into_inner);
        let member = callers.entry(caller.clone()).or_insert_with(|| Member {
            line: None,
            calls: 0,
        });
        let line = if let Some(line) = &member.line {
            Some(Arc::clone(line))
        } else if member.calls < lines.per_caller {
            None
        } else {
            let created = Arc::new(Line::with_available(0, lines.per_caller));
            member.line = Some(Arc::clone(&created));
            Some(created)
        };
        member.calls += 1;
        drop(callers);
        let fast_slot = line.is_none();
        (
            Self {
                lines: Arc::clone(lines),
                caller,
                fast_slot,
            },
            line,
        )
    }
}

impl Drop for Joined {
    fn drop(&mut self) {
        let mut callers = self
            .lines
            .callers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(member) = callers.get_mut(&self.caller) {
            if self.fast_slot
                && let Some(line) = &member.line
            {
                line.slots.add_permits(1);
            }
            member.calls = member.calls.saturating_sub(1);
            if member.calls == 0 {
                callers.remove(&self.caller);
            }
        }
    }
}

/// Slots the replica's callers share, with the strangers' share of them, which a stranger takes
/// first.
#[derive(Debug)]
struct Shared {
    everyone: Line,
    strangers: Line,
}

impl Shared {
    fn new(size: usize) -> Self {
        Self {
            everyone: Line::new(size),
            strangers: Line::new(strangers_share(size)),
        }
    }

    /// A slot (and a share, for a stranger) if one is free now.
    fn try_enter(
        &self,
        stranger: bool,
    ) -> Option<(OwnedSemaphorePermit, Option<OwnedSemaphorePermit>)> {
        let share = if stranger {
            Some(self.strangers.try_enter()?)
        } else {
            None
        };
        Some((self.everyone.try_enter()?, share))
    }
}

/// How long a call waits in a line.
#[derive(Clone, Copy, Debug)]
enum Wait {
    /// Until `deadline` at most, and not at all if the calls ahead clearly can't be served in time
    /// for it to be, with `held`, how long a call holds its slot, of late.
    Until {
        deadline: Instant,
        held: Option<Duration>,
    },
    /// Until its turn comes.
    Turn,
}

/// A line for a number of slots: a call takes a free slot, or waits behind the calls that came
/// before it (tokio's semaphore serves its waiters in order).
#[derive(Debug)]
struct Line {
    slots: Arc<Semaphore>,
    size: usize,
    /// How many calls are waiting.
    waiting: AtomicUsize,
}

impl Line {
    fn new(size: usize) -> Self {
        Self::with_available(size, size)
    }

    fn with_available(available: usize, size: usize) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(available)),
            size,
            waiting: AtomicUsize::new(0),
        }
    }

    /// A slot, if one is free now and no one waits for it.
    fn try_enter(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.slots).try_acquire_owned().ok()
    }

    /// A slot, now if one is free, or once the calls ahead have had theirs; or, refused as `wait`
    /// says, the seconds to wait before trying again.
    async fn enter(&self, wait: Wait) -> Result<OwnedSemaphorePermit, u32> {
        if let Some(slot) = self.try_enter() {
            return Ok(slot);
        }
        let ahead = self.waiting.fetch_add(1, Ordering::Relaxed);
        let _waiting = Waiting(&self.waiting);
        let turn = Arc::clone(&self.slots).acquire_owned();
        let (deadline, held) = match wait {
            // The semaphore is never closed, so this never refuses.
            Wait::Turn => return turn.await.map_err(|_closed| 1),
            Wait::Until { deadline, held } => (deadline, held),
        };
        let left = deadline.saturating_duration_since(now());
        // The calls queued before this one, when it is refused: at once, those it found; at its
        // deadline, those still waiting but itself.
        let refusal = |ahead: usize| retry_after(ahead, self.size, held);
        if hopeless(ahead, self.size, held, left) {
            return Err(refusal(ahead));
        }
        match tokio::time::timeout_at(deadline, turn).await {
            Ok(Ok(slot)) => Ok(slot),
            // The semaphore is never closed, so only the deadline refuses.
            Ok(Err(_)) | Err(_) => Err(refusal(
                self.waiting.load(Ordering::Relaxed).saturating_sub(1),
            )),
        }
    }
}

/// One call counted among a line's waiting, until it stops waiting, however it stops.
struct Waiting<'a>(&'a AtomicUsize);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Sentinel value in [`Estimate`] before any call has finished.
const NO_ESTIMATE: u64 = u64::MAX;

/// How long calls hold a slot, of late: a lock-free moving average in which each new call counts
/// for a fifth, so it follows a change in load within a few dozen calls. `None` until a call has
/// ended.
#[derive(Debug)]
struct Estimate(AtomicU64);

impl Default for Estimate {
    fn default() -> Self {
        Self(AtomicU64::new(NO_ESTIMATE))
    }
}

impl Estimate {
    fn get(&self) -> Option<Duration> {
        let nanos = self.0.load(Ordering::Relaxed);
        (nanos != NO_ESTIMATE).then(|| Duration::from_nanos(nanos))
    }

    fn add(&self, held: Duration) {
        let sample = u64::try_from(held.as_nanos())
            .unwrap_or(NO_ESTIMATE - 1)
            .min(NO_ESTIMATE - 1);
        let _updated = self
            .0
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                Some(if current == NO_ESTIMATE {
                    sample
                } else {
                    current.saturating_mul(4) / 5 + sample / 5
                })
            });
    }
}

/// The middleware: a request to a route that uses the database waits in its lane
/// ([`lane`]) for its slots, which it holds until it has answered; any other passes untouched. Its
/// answer then waits for its client to read it, in memory of its own ([`answers`]).
pub async fn gate(State(gate): State<Gate>, request: Request, next: Next) -> Response {
    let Some((lane, limit)) = gate.rule_for(
        request.method(),
        request.uri().path(),
        text(request.headers(), MCP_NAME),
    ) else {
        return next.run(request).await;
    };
    let link = request.extensions().get::<Link>().cloned();
    let response = in_turn(&gate, lane, limit, request, next).await;
    gate.inner.answers.send(response, link).await
}

/// The answer to `request`, which waits in `lane` for its slots and holds them until it is made. Its
/// body, of up to `limit` bytes, is read whole first, before it waits, so a client that sends one
/// slowly holds no slot while it does; the budget runs from when its headers arrived. A large body
/// may be cut off to make room for others until the call has its slots, and is then held until the
/// answer is made.
async fn in_turn(gate: &Gate, lane: Lane, limit: usize, request: Request, next: Next) -> Response {
    let arrived = now();
    let headers = request.headers();
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(address)| address.ip());
    let bearer = text(headers, AUTHORIZATION.as_str()).and_then(parse_bearer);
    let token = bearer.as_ref().map(|bearer| bearer.hash().to_owned());
    let told_apart = |proven: Option<&str>| {
        caller(
            proven,
            headers
                .get_all(FORWARDED_FOR)
                .iter()
                .filter_map(|value| value.to_str().ok()),
            peer,
            gate.inner.proxy_hops,
        )
    };
    let address = told_apart(None);
    let caller = told_apart(
        token
            .as_deref()
            .filter(|hash| gate.inner.proven.holds(hash, arrived)),
    );
    let (parts, body) = request.into_parts();
    let bodies = &gate.inner.bodies;
    let (body, place) = match bodies
        .read(body, caller.is_stranger(), limit, arrived)
        .await
    {
        Ok(read) => read,
        Err(unread) => return unread.into_response(),
    };
    let mut request = Request::from_parts(parts, Body::from(body));
    // The credential extractor takes it from here, rather than hash the token again.
    request.extensions_mut().insert(PreParsedBearer(
        bearer.and_then(BearerToken::into_api_bearer),
    ));
    // Its length is checked, against its own route's limit.
    DefaultBodyLimit::disable().apply(&mut request);
    let admission = gate.admit(lane, caller, address, token, arrived);
    let (admitted, held) = match place {
        None => (admission.await, None),
        Some(place) => match place.until_served(admission).await {
            Ok((admitted, held)) => (admitted, Some(held)),
            Err(unread) => return unread.into_response(),
        },
    };
    match admitted {
        Ok(admitted) => {
            let response = CALL
                .scope(Arc::clone(&admitted.call), next.run(request))
                .await;
            admitted.call.give_back();
            drop((admitted, held));
            response
        }
        Err(refused) => refused.into_response(),
    }
}

/// A header's value, as text, if it is.
fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// A count of slots, as a semaphore takes it.
fn count(slots: u32) -> usize {
    usize::try_from(slots).unwrap_or(usize::MAX).max(1)
}

/// The monotonic time, for deadlines and how long something took.
pub(crate) fn now() -> Instant {
    #[expect(
        clippy::disallowed_methods,
        reason = "it measures durations, as the request log's timer does"
    )]
    Instant::now()
}
