//! The load gate: the middleware in front of every route that uses the database, which keeps
//! one caller, or a burst of them, from starving the rest (DESIGN.md, "Load"). It holds each
//! call in a line until a slot is free, in the order calls came, and answers the call once it
//! is clear it can't be served within the latency budget: a 429 `TooManyRequests` when the line
//! it was waiting in was the caller's own, and a 503 `Unavailable` when it was the replica's,
//! each with `Retry-After`. Which routes it holds, and who a caller is, are
//! [`tidegate_domain::load`]'s.
//!
//! A call in the general lane takes one of its caller's slots, then one of the replica's, of
//! which there are as many as the pool has connections, so the pool's own wait almost never
//! comes into it. A spend report takes its caller's one slot for reports, then one of the
//! replica's two for reports, then one of the replica's slots that every call shares. Each slot is
//! held from the moment the call takes it until its response is made, whether it succeeds or
//! fails, or until it is dropped, as when its client goes away; a call holds at most one
//! connection at a time, so a replica holds no more connections than slots. (A connection goes
//! back to the pool a round trip after its call ends, since sqlx tests it on its way back, so a
//! call that takes the slot in that moment waits that long in the pool.)
//!
//! Everything here is the replica's own, in memory: replicas don't share their lines, as each
//! has its own pool.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, FromRequest, Request, State};
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, Method};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tidegate_domain::access::Refusal;
use tidegate_domain::config::LoadConfig;
use tidegate_domain::credentials::{ApiBearer, parse_bearer};
use tidegate_domain::errors::{Never, TooManyRequests, Unavailable};
use tidegate_domain::load::{
    CallerKey, Lane, SPEND_FACTOR, SPEND_PER_CALLER, SPEND_PER_REPLICA, client_address, hopeless,
    lane, retry_after,
};
use tidegate_domain::paths::ServerPath;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

use crate::http::error::ApiError;
use crate::http::extract::{PreParsedBearer, body_rejection};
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
}

impl RouteLane {
    /// Every request to `path`, of any method, waits in `lane`.
    pub fn any(path: ServerPath, lane: Lane) -> Self {
        Self {
            method: None,
            path,
            lane,
        }
    }

    /// Every `method` request to `path` waits in `lane`.
    pub fn method(method: Method, path: ServerPath, lane: Lane) -> Self {
        Self {
            method: Some(method),
            path,
            lane,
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
    replica: Line,
    /// Every call that uses the database but a spend report.
    general: Arc<LaneLines>,
    /// Spend reports.
    spend: Arc<LaneLines>,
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
    /// The replica's line of the lane's own, before its slots every call shares: the spend
    /// lane's, none for the general lane.
    own: Option<Line>,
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
        let lanes = |budget: Duration, per_caller: usize, own: Option<Line>| {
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
                replica: Line::new(count(pool_size)),
                general: lanes(config.budget, count(config.per_caller), None),
                spend: lanes(
                    config.budget.saturating_mul(SPEND_FACTOR),
                    SPEND_PER_CALLER,
                    Some(Line::new(SPEND_PER_REPLICA)),
                ),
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

    /// The lane a request waits in: the server's own ([`lane`]), or the first matching rule
    /// registered on this gate.
    pub fn lane_for(&self, method: &Method, path: &str, mcp_name: Option<&str>) -> Option<Lane> {
        lane(method, path, mcp_name).or_else(|| {
            self.lanes
                .iter()
                .find(|rule| rule.matches(method, path))
                .map(|rule| rule.lane)
        })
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

    /// Takes the slots a call of `lane` from `caller`, arrived at `arrived`, needs, waiting its
    /// turn for each; or the refusal, once it is clear the call can't be served within the lane's
    /// budget.
    async fn admit(
        &self,
        lane: Lane,
        caller: CallerKey,
        arrived: Instant,
    ) -> Result<Admitted, Refused> {
        let lines = match lane {
            Lane::General => &self.inner.general,
            Lane::Spend => &self.inner.spend,
        };
        let deadline = arrived + lines.budget;
        let held = lines.held.get();
        let (joined, caller_line) = Joined::new(lines, caller);
        let own = match caller_line {
            Some(line) => Some(line.enter(deadline, held).await.map_err(Refused::Caller)?),
            None => None,
        };
        let lane_slot = match &lines.own {
            Some(line) => Some(line.enter(deadline, held).await.map_err(Refused::Replica)?),
            None => None,
        };
        let slot = self
            .inner
            .replica
            .enter(deadline, held)
            .await
            .map_err(Refused::Replica)?;
        Ok(Admitted {
            lines: Arc::clone(lines),
            started: now(),
            _slots: [Some(slot), lane_slot, own],
            _joined: joined,
        })
    }
}

/// A call's slots, held until it has answered.
struct Admitted {
    /// The lane, whose estimate the call's hold time joins.
    lines: Arc<LaneLines>,
    /// When it took the replica's slot.
    started: Instant,
    /// The replica's slot, the lane's own if it has one, and the caller's, given back in that
    /// order.
    _slots: [Option<OwnedSemaphorePermit>; 3],
    /// The call's place among its caller's calls, which lets the caller's line go once the last
    /// one ends.
    _joined: Joined,
}

impl Admitted {
    /// The call answered: its hold time joins the lane's estimate, and its slots go back.
    fn finish(self) {
        self.lines
            .held
            .add(now().saturating_duration_since(self.started));
    }
}

/// Why the gate refused a call, with the seconds to wait before trying again.
#[derive(Clone, Copy, Debug)]
enum Refused {
    /// The caller's own line couldn't serve it in time: a 429.
    Caller(u32),
    /// The replica's couldn't: a 503.
    Replica(u32),
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        match self {
            Self::Caller(seconds) => ApiError::<Never>::TooManyRequests(TooManyRequests {
                retry_after: seconds,
            })
            .into_response(),
            Self::Replica(seconds) => {
                let mut response =
                    ApiError::<Never>::NotAdmitted(Refusal::Unavailable(Unavailable::new(
                        "Tidegate has too many calls in flight to serve this one in time.",
                        Some(BUSY.to_owned()),
                        Some(seconds),
                    )))
                    .into_response();
                response.extensions_mut().insert(ErrorCause(format!(
                    "the load gate refused the call: the replica's slots couldn't serve it within its budget, retry after {seconds} s"
                )));
                response
            }
        }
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

    /// A slot, now if one is free, or once the calls ahead have had theirs; or, refused, the
    /// seconds to wait before trying again: at once, if the calls ahead clearly can't be served
    /// in time for this one to be (with `held`, how long a call holds its slot, of late), or at
    /// `deadline`.
    async fn enter(
        &self,
        deadline: Instant,
        held: Option<Duration>,
    ) -> Result<OwnedSemaphorePermit, u32> {
        if let Ok(slot) = Arc::clone(&self.slots).try_acquire_owned() {
            return Ok(slot);
        }
        let ahead = self.waiting.fetch_add(1, Ordering::Relaxed);
        let _waiting = Waiting(&self.waiting);
        let left = deadline.saturating_duration_since(now());
        // The calls queued before this one, when it is refused: at once, those it found; at its
        // deadline, those still waiting but itself.
        let refusal = |ahead: usize| retry_after(ahead, self.size, held);
        if hopeless(ahead, self.size, held, left) {
            return Err(refusal(ahead));
        }
        match tokio::time::timeout_at(deadline, Arc::clone(&self.slots).acquire_owned()).await {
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
/// ([`lane`]) for its slots, which it holds until it has answered; any other passes untouched.
/// Its body is read whole first, before it waits, so a client that sends one slowly holds no
/// slot while it does; the budget runs from when its headers arrived.
pub async fn gate(State(gate): State<Gate>, request: Request, next: Next) -> Response {
    let arrived = now();
    let headers = request.headers();
    let Some(lane) = gate.lane_for(
        request.method(),
        request.uri().path(),
        text(headers, MCP_NAME),
    ) else {
        return next.run(request).await;
    };
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(address)| address.ip().to_canonical());
    let (caller, bearer) = caller_and_bearer(headers, peer, gate.inner.proxy_hops);
    let (mut parts, body) = request.into_parts();
    let body = match Bytes::from_request(Request::new(body), &()).await {
        Ok(body) => body,
        Err(rejection) => return body_rejection(&rejection).into_response(),
    };
    parts.extensions.insert(PreParsedBearer(bearer));
    match gate.admit(lane, caller, arrived).await {
        Ok(admitted) => {
            let response = next.run(Request::from_parts(parts, Body::from(body))).await;
            admitted.finish();
            response
        }
        Err(refused) => refused.into_response(),
    }
}

/// Who sent the request, as the gate tells callers apart, alongside any pre-parsed REST API
/// bearer credential so [`crate::http::extract::Credential`] doesn't hash the token a second time.
fn caller_and_bearer(
    headers: &HeaderMap,
    peer: Option<IpAddr>,
    proxy_hops: u32,
) -> (CallerKey, Option<ApiBearer>) {
    if let Some(parsed) = text(headers, AUTHORIZATION.as_str()).and_then(parse_bearer) {
        let caller = CallerKey::Token(parsed.hash().to_owned());
        return (caller, parsed.into_api_bearer());
    }
    let forwarded = headers
        .get_all(FORWARDED_FOR)
        .iter()
        .filter_map(|value| value.to_str().ok());
    let caller = match client_address(forwarded, peer, proxy_hops) {
        Some(address) => CallerKey::Address(address),
        None => CallerKey::Unknown,
    };
    (caller, None)
}

/// A header's value, as text, if it is.
fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// A count of slots, as a semaphore takes it.
fn count(slots: u32) -> usize {
    usize::try_from(slots).unwrap_or(usize::MAX).max(1)
}

/// The monotonic time, for deadlines and how long a slot was held.
fn now() -> Instant {
    #[expect(
        clippy::disallowed_methods,
        reason = "the load gate measures durations, as the request log's timer does"
    )]
    Instant::now()
}
