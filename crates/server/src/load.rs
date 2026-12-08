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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, FromRequest, Request, State};
use axum::http::HeaderMap;
use axum::http::header::AUTHORIZATION;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tidegate_domain::access::Refusal;
use tidegate_domain::config::LoadConfig;
use tidegate_domain::errors::{Never, TooManyRequests, Unavailable};
use tidegate_domain::load::{
    CallerKey, Lane, SPEND_FACTOR, SPEND_PER_CALLER, SPEND_PER_REPLICA, caller, hopeless, lane,
    retry_after,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

use crate::http::error::ApiError;
use crate::http::extract::body_rejection;
use crate::log::ErrorCause;

/// The header that names the tool an MCP `tools/call` runs.
const MCP_NAME: &str = "mcp-name";

/// The header that carries the addresses a request came through, which the trusted proxies in
/// front of the server append to.
const FORWARDED_FOR: &str = "x-forwarded-for";

/// The code a 503 the gate answers carries.
const BUSY: &str = "busy";

/// The replica's load gate. Cheap to clone: every clone is the same gate.
#[derive(Clone, Debug)]
pub struct Gate {
    inner: Arc<Inner>,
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
#[derive(Debug)]
struct Member {
    line: Arc<Line>,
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
        }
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
        let joined = Joined::new(lines, caller);
        let own = joined
            .line
            .enter(deadline, held)
            .await
            .map_err(Refused::Caller)?;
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
            _slots: [Some(slot), lane_slot, Some(own)],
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

/// A caller's place in a lane: its line, made when its first call arrives, and gone once its
/// last call ends, so the gate keeps nothing of a caller that has none.
struct Joined {
    lines: Arc<LaneLines>,
    caller: CallerKey,
    line: Arc<Line>,
}

impl Joined {
    fn new(lines: &Arc<LaneLines>, caller: CallerKey) -> Self {
        let mut callers = lines.callers.lock().unwrap_or_else(PoisonError::into_inner);
        let member = callers.entry(caller.clone()).or_insert_with(|| Member {
            line: Arc::new(Line::new(lines.per_caller)),
            calls: 0,
        });
        member.calls += 1;
        let line = Arc::clone(&member.line);
        drop(callers);
        Self {
            lines: Arc::clone(lines),
            caller,
            line,
        }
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
        Self {
            slots: Arc::new(Semaphore::new(size)),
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

/// How long calls hold a slot, of late: a moving average in which each new call counts for a
/// fifth, so it follows a change in load within a few dozen calls. `None` until a call has ended.
#[derive(Debug, Default)]
struct Estimate(Mutex<Option<Duration>>);

impl Estimate {
    fn get(&self) -> Option<Duration> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn add(&self, held: Duration) {
        let mut estimate = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        *estimate = Some(match *estimate {
            None => held,
            Some(before) => before.saturating_mul(4) / 5 + held / 5,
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
    let Some(lane) = lane(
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
    let caller = caller_of(headers, peer, gate.inner.proxy_hops);
    let (parts, body) = request.into_parts();
    let body = match Bytes::from_request(Request::from_parts(parts.clone(), body), &()).await {
        Ok(body) => body,
        Err(rejection) => return body_rejection(&rejection).into_response(),
    };
    match gate.admit(lane, caller, arrived).await {
        Ok(admitted) => {
            let response = next.run(Request::from_parts(parts, Body::from(body))).await;
            admitted.finish();
            response
        }
        Err(refused) => refused.into_response(),
    }
}

/// Who sent the request, as the gate tells callers apart.
fn caller_of(headers: &HeaderMap, peer: Option<IpAddr>, proxy_hops: u32) -> CallerKey {
    let forwarded = headers
        .get_all(FORWARDED_FOR)
        .iter()
        .filter_map(|value| value.to_str().ok());
    caller(
        text(headers, AUTHORIZATION.as_str()),
        forwarded,
        peer,
        proxy_hops,
    )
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
