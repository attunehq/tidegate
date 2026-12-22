//! The load gate, as middleware in front of routes that hold their slot until the test lets them
//! go, on paused time, so a call waits exactly as long as the test says and a deadline arrives at
//! once: who waits and who is served, in what order, what a refusal answers, and that every slot
//! comes back however its call ends; what a body may be; and which tokens name their own caller.
//! Which routes wait, and who a caller is, are `domain_load`'s; what a call to another service
//! does with its slots is `server_outside`'s; that a lost connection is a 503 is `server_http`'s
//! and `server_api`'s, and that each kind of token is proven where it is checked `server_api`'s
//! and `server_mcp_store`'s.

use std::future::{Future as _, pending, poll_fn};
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::routing::{get, post};
use http_body_util::channel::{Channel, Sender};
use http_body_util::{BodyExt as _, Full};
use tidegate_domain::config::LoadConfig;
use tidegate_domain::credentials::sha256_hex;
use tidegate_domain::load::{
    BODIES_PER_REPLICA, BODY_DEADLINE, BODY_LIMIT, Lane, PROVEN_FOR, PROVEN_TOKENS, SMALL_BODY,
    lane,
};
use tidegate_domain::paths::ServerPath;
use tidegate_server::deployment::Routes;
use tidegate_server::load::{self, Gate, RouteLane};
use tidegate_server::shutdown::Stopping;
use tidegate_server::{router_with, routes, serve};
use tidegate_store::pool::{self, DatabaseConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::server_support::{Answer, send, state, state_with};

/// What the routes behind the gate saw: each call's name, as it took its slots, and the permits
/// the held calls wait for.
#[derive(Clone)]
struct Calls {
    entered: Arc<Mutex<Vec<String>>>,
    release: Arc<Semaphore>,
}

impl Calls {
    fn new() -> Self {
        Self {
            entered: Arc::new(Mutex::new(Vec::new())),
            release: Arc::new(Semaphore::new(0)),
        }
    }

    /// The calls that took their slots, in order.
    fn entered(&self) -> Vec<String> {
        self.entered.lock().unwrap().clone()
    }

    /// Lets `n` held calls answer.
    fn release(&self, n: usize) {
        self.release.add_permits(n);
    }

    fn enter(&self, headers: &HeaderMap) {
        let name = headers["x-call"].to_str().unwrap().to_owned();
        self.entered.lock().unwrap().push(name);
    }
}

/// A call that holds its slots until the test releases it.
async fn held(State(calls): State<Calls>, headers: HeaderMap) -> StatusCode {
    calls.enter(&headers);
    calls.release.acquire().await.unwrap().forget();
    StatusCode::NO_CONTENT
}

/// A call that holds its slots for a second.
async fn second(State(calls): State<Calls>, headers: HeaderMap) -> StatusCode {
    calls.enter(&headers);
    tokio::time::sleep(Duration::from_secs(1)).await;
    StatusCode::NO_CONTENT
}

/// A call whose token is good, as a handler that checks one finds.
async fn proving() -> StatusCode {
    load::token_proven();
    StatusCode::NO_CONTENT
}

/// A call whose token is refused.
async fn refusing() -> StatusCode {
    load::token_refused();
    StatusCode::UNAUTHORIZED
}

/// A call that fails at once.
async fn failing(State(calls): State<Calls>, headers: HeaderMap) -> StatusCode {
    calls.enter(&headers);
    StatusCode::INTERNAL_SERVER_ERROR
}

/// The routes, behind a gate for a pool of `pool_size` with `per_caller` slots each and a
/// five-second budget, behind one proxy. `/tenants/known/spend` proves its caller's token, in
/// the spend lane, so that proving one doesn't tell the general lane how long a call takes.
fn gated(pool_size: u32, per_caller: u32) -> (Router, Gate, Calls) {
    let gate = Gate::new(
        pool_size,
        &LoadConfig {
            per_caller,
            budget: Duration::from_secs(5),
            proxy_hops: 1,
        },
    )
    .with_lanes([RouteLane::method(
        Method::POST,
        ServerPath::Exact("/upload".to_owned()),
        Lane::General,
    )
    .body_limit(BODIES_PER_REPLICA)]);
    let calls = Calls::new();
    let app = Router::new()
        .route("/tenants/known/spend", post(proving).delete(refusing))
        .route("/upload", post(held))
        .route("/tenants/org_a/meters", get(held))
        .route("/tenants/org_a/apps", get(second))
        .route("/tenants/org_a/keys", get(failing))
        .route("/tenants/org_a/spend", post(held))
        .route("/mcp", post(held))
        .route("/ready", get(held))
        .with_state(calls.clone())
        .layer(axum::middleware::from_fn_with_state(
            gate.clone(),
            load::gate,
        ));
    (app, gate, calls)
}

/// A caller's bearer token: a well-formed key, told apart by `name`'s letter.
fn key(name: char) -> String {
    format!("Bearer {}", secret(name))
}

/// The key [`key`] presents.
fn secret(name: char) -> String {
    format!("tg_{}", name.to_string().repeat(43))
}

/// Has the gate see each of `callers`' tokens authenticate.
async fn known(app: &Router, callers: &str) {
    for caller in callers.chars() {
        let answer = call(app, "POST", "/tenants/known/spend", caller, "known").await;
        assert_eq!(answer.unwrap().status, StatusCode::NO_CONTENT);
    }
}

/// Sends `GET path` from `address`, bearing `caller`'s token, named `call`, in a task of its own.
fn call_from(
    app: &Router,
    path: &'static str,
    address: &str,
    caller: char,
    call: &str,
) -> JoinHandle<Answer> {
    let forwarded = vec![("x-forwarded-for", address.to_owned())];
    call_with(app, "GET", path, caller, call, forwarded)
}

/// Sends `method path` as `caller`, named `call`, with `extra` headers, in a task of its own.
fn call_with(
    app: &Router,
    method: &'static str,
    path: &'static str,
    caller: char,
    call: &str,
    extra: Vec<(&'static str, String)>,
) -> JoinHandle<Answer> {
    let app = app.clone();
    let authorization = key(caller);
    let call = call.to_owned();
    tokio::spawn(async move {
        let mut headers: Vec<(&str, &str)> =
            vec![("authorization", &authorization), ("x-call", &call)];
        for (name, value) in &extra {
            headers.push((name, value));
        }
        send(&app, method, path, &headers, Body::empty()).await
    })
}

/// Sends `method path` as `caller`, named `call`, in a task of its own.
fn call(
    app: &Router,
    method: &'static str,
    path: &'static str,
    caller: char,
    call: &str,
) -> JoinHandle<Answer> {
    call_with(app, method, path, caller, call, Vec::new())
}

/// Lets every task run until none can go further, without moving the paused clock.
async fn settle() {
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
}

fn now() -> Instant {
    #[expect(
        clippy::disallowed_methods,
        reason = "the test reads the paused clock, to show a refusal took no time"
    )]
    Instant::now()
}

#[tokio::test(start_paused = true)]
async fn a_callers_calls_past_its_slots_wait_in_order_and_each_is_served_as_one_frees() {
    let (app, _, calls) = gated(10, 2);
    known(&app, "a").await;
    let mut answers = Vec::new();
    for name in ["first", "second", "third", "fourth"] {
        answers.push(call(&app, "GET", "/tenants/org_a/meters", 'a', name));
        settle().await;
    }
    assert_eq!(calls.entered(), ["first", "second"]);

    calls.release(1);
    settle().await;
    assert_eq!(calls.entered(), ["first", "second", "third"]);

    calls.release(3);
    for answer in answers {
        assert_eq!(answer.await.unwrap().status, StatusCode::NO_CONTENT);
    }
    assert_eq!(calls.entered(), ["first", "second", "third", "fourth"]);
}

#[tokio::test(start_paused = true)]
async fn a_call_its_caller_cant_serve_in_time_is_429_with_retry_after_and_others_are_served() {
    let (app, gate, calls) = gated(10, 1);
    known(&app, "ab").await;
    let first = call(&app, "GET", "/tenants/org_a/meters", 'a', "first");
    settle().await;

    // With no estimate yet, it waits its whole budget for the caller's one slot.
    let started = now();
    let waiting = call(&app, "GET", "/tenants/org_a/meters", 'a', "waiting");
    let other = call(&app, "GET", "/tenants/org_a/meters", 'b', "other");
    settle().await;
    assert_eq!(calls.entered(), ["first", "other"]);
    let refused = waiting.await.unwrap();
    let waited = now() - started;
    assert!(
        waited >= Duration::from_secs(5) && waited < Duration::from_millis(5_010),
        "it waited {waited:?}"
    );
    let message = refused.envelope(429, "TooManyRequests");
    assert!(message.contains("try again in 1 second"), "{message}");
    assert_eq!(refused.header("retry-after"), "1");
    assert_eq!(refused.json()["retryAfter"], 1);
    assert_eq!(calls.entered(), ["first", "other"], "it never ran");

    calls.release(2);
    assert_eq!(first.await.unwrap().status, StatusCode::NO_CONTENT);
    assert_eq!(other.await.unwrap().status, StatusCode::NO_CONTENT);
    assert_eq!(gate.callers(), 0, "no caller is kept once its calls end");
}

#[tokio::test(start_paused = true)]
async fn a_call_the_replica_cant_serve_in_time_is_503_busy_with_retry_after() {
    let (app, _, calls) = gated(2, 2);
    known(&app, "abc").await;
    let held = [
        call(&app, "GET", "/tenants/org_a/meters", 'a', "a"),
        call(&app, "GET", "/tenants/org_a/meters", 'b', "b"),
    ];
    settle().await;

    // Its caller has slots to spare; the replica has none.
    let refused = call(&app, "GET", "/tenants/org_a/meters", 'c', "c")
        .await
        .unwrap();
    refused.envelope(503, "Unavailable");
    assert_eq!(refused.json()["code"], "busy");
    assert_eq!(refused.header("retry-after"), "1");
    assert_eq!(calls.entered(), ["a", "b"]);

    calls.release(2);
    for answer in held {
        assert_eq!(answer.await.unwrap().status, StatusCode::NO_CONTENT);
    }
}

#[tokio::test(start_paused = true)]
async fn a_call_is_refused_at_once_when_the_calls_ahead_clearly_cant_finish_in_time() {
    let (app, _, calls) = gated(10, 1);
    known(&app, "a").await;
    // One call of a second, so the gate knows how long a call holds its slot.
    let timed = call(&app, "GET", "/tenants/org_a/apps", 'a', "timed");
    assert_eq!(timed.await.unwrap().status, StatusCode::NO_CONTENT);

    // One holds the caller's slot; four queue behind it, the last needing four seconds of waiting
    // and one of work, which its five-second budget still covers.
    let mut answers = vec![call(&app, "GET", "/tenants/org_a/meters", 'a', "held")];
    for name in ["q1", "q2", "q3", "q4"] {
        answers.push(call(&app, "GET", "/tenants/org_a/meters", 'a', name));
    }
    settle().await;

    // The fifth in line would need six: refused at once, before any time passes.
    let started = now();
    let refused = call(&app, "GET", "/tenants/org_a/meters", 'a', "q5")
        .await
        .unwrap();
    assert_eq!(now(), started);
    refused.envelope(429, "TooManyRequests");
    // Four ahead of it and the one holding the slot, a second each.
    assert_eq!(refused.header("retry-after"), "5");

    calls.release(5);
    for answer in answers {
        assert_eq!(answer.await.unwrap().status, StatusCode::NO_CONTENT);
    }
    assert_eq!(calls.entered(), ["timed", "held", "q1", "q2", "q3", "q4"]);
}

#[tokio::test(start_paused = true)]
async fn slots_come_back_when_a_call_succeeds_fails_or_its_client_goes_away() {
    let (app, gate, calls) = gated(1, 1);
    known(&app, "abc").await;

    let failed = call(&app, "GET", "/tenants/org_a/keys", 'a', "failed");
    assert_eq!(
        failed.await.unwrap().status,
        StatusCode::INTERNAL_SERVER_ERROR
    );

    // A client that goes away mid-call drops its request, and its slots with it.
    let abandoned = call(&app, "GET", "/tenants/org_a/meters", 'a', "abandoned");
    settle().await;
    let behind = call(&app, "GET", "/tenants/org_a/meters", 'b', "behind");
    settle().await;
    assert_eq!(calls.entered(), ["failed", "abandoned"]);
    abandoned.abort();
    settle().await;
    assert_eq!(calls.entered(), ["failed", "abandoned", "behind"]);

    // And one that waited, then went away, leaves its place in line.
    let waiter = call(&app, "GET", "/tenants/org_a/meters", 'c', "waiter");
    settle().await;
    waiter.abort();
    settle().await;

    calls.release(1);
    assert_eq!(behind.await.unwrap().status, StatusCode::NO_CONTENT);
    let after = call(&app, "GET", "/tenants/org_a/meters", 'a', "after");
    settle().await;
    assert_eq!(
        calls.entered(),
        ["failed", "abandoned", "behind", "after"],
        "the replica's one slot is free, and the caller's"
    );
    calls.release(1);
    assert_eq!(after.await.unwrap().status, StatusCode::NO_CONTENT);
    assert_eq!(gate.callers(), 0);
}

#[tokio::test(start_paused = true)]
async fn spend_reports_wait_one_a_caller_and_two_a_replica_beside_other_calls() {
    let (app, _, calls) = gated(10, 4);
    known(&app, "abc").await;
    let mut answers = vec![
        call(&app, "POST", "/tenants/org_a/spend", 'a', "a1"),
        call(&app, "POST", "/tenants/org_a/spend", 'a', "a2"),
        call(&app, "POST", "/tenants/org_a/spend", 'b', "b1"),
        call(&app, "POST", "/tenants/org_a/spend", 'c', "c1"),
    ];
    settle().await;
    // `a`'s second waits for its first; `c`'s for one of the replica's two.
    assert_eq!(calls.entered(), ["a1", "b1"]);

    // Other calls don't wait behind reports.
    answers.push(call(&app, "GET", "/tenants/org_a/meters", 'a', "read"));
    settle().await;
    assert_eq!(calls.entered(), ["a1", "b1", "read"]);

    calls.release(5);
    for answer in answers {
        assert_eq!(answer.await.unwrap().status, StatusCode::NO_CONTENT);
    }
    assert_eq!(calls.entered().len(), 5);
}

#[tokio::test(start_paused = true)]
async fn a_route_that_doesnt_use_the_database_never_waits() {
    let (app, _, calls) = gated(1, 1);
    let held = call(&app, "GET", "/tenants/org_a/meters", 'a', "held");
    settle().await;

    // The replica's one slot is taken; readiness still answers.
    let ready = call(&app, "GET", "/ready", 'a', "ready");
    settle().await;
    assert_eq!(calls.entered(), ["held", "ready"]);

    calls.release(2);
    assert_eq!(ready.await.unwrap().status, StatusCode::NO_CONTENT);
    assert_eq!(held.await.unwrap().status, StatusCode::NO_CONTENT);
}

#[tokio::test(start_paused = true)]
async fn mcp_spend_reports_wait_in_the_spend_lane_whether_plain_or_base64() {
    let (app, _, calls) = gated(10, 4);
    known(&app, "abc").await;
    let mcp = |caller: char, name: &str, mcp_name: &str| {
        call_with(
            &app,
            "POST",
            "/mcp",
            caller,
            name,
            vec![("mcp-name", mcp_name.to_owned())],
        )
    };

    // Three concurrent base64 spend_report calls from one caller: only one enters at a time.
    let mut answers = vec![
        mcp('a', "b64_a1", "=?base64?c3BlbmRfcmVwb3J0?="),
        mcp('a', "b64_a2", "=?base64?c3BlbmRfcmVwb3J0?="),
        mcp('a', "b64_a3", "=?base64?c3BlbmRfcmVwb3J0?="),
    ];
    settle().await;
    assert_eq!(calls.entered(), ["b64_a1"]);

    // Plain spend_report from a second caller takes the replica's second spend slot; a third
    // caller's base64 spend_report waits behind both.
    answers.push(mcp('b', "plain_b1", "spend_report"));
    answers.push(mcp('c', "b64_c1", "=?base64?c3BlbmRfcmVwb3J0?="));
    settle().await;
    assert_eq!(calls.entered(), ["b64_a1", "plain_b1"]);

    // Non-spend base64 and malformed base64 Mcp-Name headers stay in the general lane and do not
    // wait behind spend reports.
    answers.push(mcp('a', "list_apps", "=?base64?bGlzdF9hcHBz?="));
    answers.push(mcp('a', "malformed", "=?base64?!!?="));
    settle().await;
    assert_eq!(
        calls.entered(),
        ["b64_a1", "plain_b1", "list_apps", "malformed"]
    );

    calls.release(answers.len());
    for answer in answers {
        assert_eq!(answer.await.unwrap().status, StatusCode::NO_CONTENT);
    }
    assert_eq!(calls.entered().len(), 7);
}

#[tokio::test(start_paused = true)]
async fn a_token_names_its_own_caller_only_once_it_has_authenticated() {
    let (app, gate, calls) = gated(10, 1);

    // Two tokens no handler has checked, from one address: one caller, with one slot.
    let first = call(&app, "GET", "/tenants/org_a/meters", 'a', "a1");
    settle().await;
    let second = call(&app, "GET", "/tenants/org_a/meters", 'b', "b1");
    settle().await;
    assert_eq!(calls.entered(), ["a1"]);
    calls.release(2);
    for answer in [first, second] {
        assert_eq!(answer.await.unwrap().status, StatusCode::NO_CONTENT);
    }
    // Succeeding proved neither: the route looked at no token.
    assert!(!gate.knows(&sha256_hex(&secret('a'))));

    known(&app, "ab").await;
    let answers = [
        call(&app, "GET", "/tenants/org_a/meters", 'a', "a2"),
        call(&app, "GET", "/tenants/org_a/meters", 'b', "b2"),
    ];
    settle().await;
    assert_eq!(calls.entered(), ["a1", "b1", "a2", "b2"]);
    calls.release(2);
    for answer in answers {
        assert_eq!(answer.await.unwrap().status, StatusCode::NO_CONTENT);
    }

    // Refused once, such as when it is revoked, a token is no longer a caller's name.
    let refused = call(&app, "DELETE", "/tenants/known/spend", 'a', "refused");
    assert_eq!(refused.await.unwrap().status, StatusCode::UNAUTHORIZED);
    assert!(!gate.knows(&sha256_hex(&secret('a'))));
    assert!(gate.knows(&sha256_hex(&secret('b'))));
}

#[tokio::test(start_paused = true)]
async fn a_token_is_known_for_an_hour_since_it_last_authenticated_and_the_oldest_makes_room() {
    let (app, gate, _) = gated(10, 1);
    let knows = |name: char| gate.knows(&sha256_hex(&secret(name)));
    known(&app, "ab").await;
    tokio::time::advance(PROVEN_FOR / 2).await;
    known(&app, "a").await;
    tokio::time::advance(PROVEN_FOR / 2).await;
    assert!(knows('a'), "it authenticated half an hour ago");
    assert!(!knows('b'), "it authenticated an hour ago");

    // `a` is older than each of these: it is there until as many as the gate remembers are newer.
    for n in 0..PROVEN_TOKENS {
        assert!(knows('a'), "with {n} newer");
        tokio::time::advance(Duration::from_millis(1)).await;
        let bearer = format!("Bearer tg_{n:043}");
        let headers = [("authorization", &*bearer)];
        let answer = send(
            &app,
            "POST",
            "/tenants/known/spend",
            &headers,
            Body::empty(),
        )
        .await;
        assert_eq!(answer.status, StatusCode::NO_CONTENT);
    }
    assert!(!knows('a'));
}

#[tokio::test(start_paused = true)]
async fn callers_told_apart_by_address_take_at_most_half_the_slots_and_delay_no_one_else() {
    let (app, _, calls) = gated(4, 4);
    known(&app, "k").await;
    let addresses = ["192.0.2.1", "192.0.2.2", "192.0.2.3", "2001:db8::1"];
    let mut answers = Vec::new();
    for address in addresses {
        answers.push(call_from(
            &app,
            "/tenants/org_a/meters",
            address,
            'x',
            address,
        ));
        settle().await;
    }
    assert_eq!(calls.entered(), addresses[..2]);

    // The two waiting are in no line a known caller's calls join, which find the other half free.
    for name in ["k1", "k2"] {
        answers.push(call(&app, "GET", "/tenants/org_a/meters", 'k', name));
    }
    settle().await;
    assert_eq!(calls.entered()[2..], ["k1", "k2"]);

    // Refused, one of them is told the replica is busy: its own calls aren't what it waits for.
    let refused = call_from(&app, "/tenants/org_a/meters", "192.0.2.4", 'x', "refused");
    let refused = answered(refused).await;
    refused.envelope(503, "Unavailable");
    assert_eq!(refused.json()["code"], "busy");
    for answer in answers.drain(2..4) {
        answered(answer).await.envelope(503, "Unavailable");
    }
    calls.release(4);
    for answer in answers {
        assert_eq!(answer.await.unwrap().status, StatusCode::NO_CONTENT);
    }
}

#[tokio::test(start_paused = true)]
async fn callers_told_apart_by_address_take_one_of_the_replicas_two_slots_for_reports() {
    let (app, _, calls) = gated(10, 4);
    known(&app, "k").await;
    let report = |address: &str| {
        let forwarded = vec![("x-forwarded-for", address.to_owned())];
        call_with(
            &app,
            "POST",
            "/tenants/org_a/spend",
            'x',
            address,
            forwarded,
        )
    };
    let first = report("192.0.2.1");
    settle().await;
    let second = report("192.0.2.2");
    settle().await;
    let known = call(&app, "POST", "/tenants/org_a/spend", 'k', "k");
    settle().await;
    assert_eq!(calls.entered(), ["192.0.2.1", "k"]);

    calls.release(3);
    for answer in [first, second, known] {
        assert_eq!(answer.await.unwrap().status, StatusCode::NO_CONTENT);
    }
}

/// An answer that is due at once, or within what its call may wait: not once the test ends the
/// calls that hold everything.
async fn answered(answer: JoinHandle<Answer>) -> Answer {
    tokio::time::timeout(Duration::from_secs(60), answer)
        .await
        .expect("it was answered")
        .unwrap()
}

/// What each half of a replica's body memory holds.
const HALF: usize = BODIES_PER_REPLICA / 2;

/// A `POST /upload` whose body the test sends as it goes: dropping `body` finishes it.
struct Upload {
    body: Sender<Bytes>,
    answer: JoinHandle<Answer>,
}

/// Starts an upload from `address`, bearing `caller`'s token, whose first `bytes` bytes have come.
async fn upload(app: &Router, address: &str, caller: char, bytes: usize) -> Upload {
    let (app, address) = (app.clone(), address.to_owned());
    let (mut body, arriving) = Channel::<Bytes>::new(1);
    let answer = tokio::spawn(async move {
        let headers = [
            ("authorization", &*key(caller)),
            ("x-forwarded-for", &address),
            ("x-call", &address),
        ];
        send(&app, "POST", "/upload", &headers, Body::new(arriving)).await
    });
    body.send_data(vec![0; bytes].into()).await.unwrap();
    settle().await;
    Upload { body, answer }
}

impl Upload {
    /// `bytes` more of the body come.
    async fn send(&mut self, bytes: usize) {
        self.body.send_data(vec![0; bytes].into()).await.unwrap();
        settle().await;
    }

    /// The body has all come, so its call takes its slot.
    async fn finish(self) -> JoinHandle<Answer> {
        drop(self.body);
        settle().await;
        self.answer
    }

    /// Asserts that the body was cut off or refused for want of memory, and answered at once.
    async fn turned_away(self) {
        assert!(self.answer.is_finished(), "it is still arriving");
        let answer = self.answer.await.unwrap();
        answer.envelope(503, "Unavailable");
        assert_eq!(answer.json()["code"], "busy");
        assert_eq!(answer.header("retry-after"), "1");
        assert_eq!(answer.header("connection"), "close");
    }
}

#[tokio::test(start_paused = true)]
async fn a_new_body_cuts_off_those_arriving_longest_until_there_is_room_whatever_their_size() {
    let (app, _, calls) = gated(100, 100);
    known(&app, "k").await;
    // Bodies whose clients stop before the end.
    let first = upload(&app, "192.0.2.1", 'x', SMALL_BODY + 1).await;
    let second = upload(&app, "192.0.2.2", 'x', HALF / 2).await;
    let third = upload(&app, "192.0.2.3", 'x', HALF / 4).await;
    // One from a caller who has authenticated, in the other half.
    let known = upload(&app, "192.0.2.4", 'k', HALF).await;

    // One that needs a little more than is left, then a lot more.
    let mut newcomer = upload(&app, "192.0.2.5", 'x', HALF / 4).await;
    first.turned_away().await;
    assert!(!second.answer.is_finished());
    newcomer.send(HALF / 4).await;
    second.turned_away().await;

    let mut served = Vec::new();
    for unfinished in [newcomer, third, known] {
        assert!(!unfinished.answer.is_finished());
        served.push(unfinished.finish().await);
    }
    assert_eq!(calls.entered(), ["192.0.2.5", "192.0.2.3", "192.0.2.4"]);
    calls.release(3);
    for answer in served {
        assert_eq!(answer.await.unwrap().status, StatusCode::NO_CONTENT);
    }
}

#[tokio::test(start_paused = true)]
async fn a_body_being_served_is_never_cut_off_and_a_small_one_is_always_read() {
    let (app, _, calls) = gated(100, 100);
    let whole = upload(&app, "192.0.2.1", 'x', HALF - SMALL_BODY * 3).await;
    let whole = whole.finish().await;
    let mut unfinished = upload(&app, "192.0.2.2", 'x', SMALL_BODY + 1).await;

    // No one's leaving would make room for this one beside the whole one, so only it goes.
    upload(&app, "192.0.2.3", 'x', SMALL_BODY * 3 + 1)
        .await
        .turned_away()
        .await;
    assert!(!unfinished.answer.is_finished());

    // This one needs only the unfinished one's.
    let last = upload(&app, "192.0.2.4", 'x', SMALL_BODY * 3).await;
    unfinished.turned_away().await;
    let last = last.finish().await;

    // Nothing is left, and nothing can be cut off, but a small body, such as a reservation's, needs
    // none.
    unfinished = upload(&app, "192.0.2.5", 'x', SMALL_BODY + 1).await;
    unfinished.turned_away().await;
    let small = upload(&app, "192.0.2.6", 'x', SMALL_BODY).await;
    let small = small.finish().await;
    assert_eq!(calls.entered(), ["192.0.2.1", "192.0.2.4", "192.0.2.6"]);

    // Answered, each gives its own back.
    calls.release(4);
    for answer in [whole, last, small] {
        assert_eq!(answer.await.unwrap().status, StatusCode::NO_CONTENT);
    }
    let after = upload(&app, "192.0.2.7", 'x', HALF).await.finish().await;
    assert_eq!(after.await.unwrap().status, StatusCode::NO_CONTENT);
}

#[tokio::test(start_paused = true)]
async fn a_body_whose_call_waits_for_a_slot_is_cut_off_to_make_room_for_another() {
    let (app, _, calls) = gated(100, 1);
    // One of its caller's is being served, and two more, which have all come, wait behind it.
    let serving = upload(&app, "192.0.2.1", 'x', HALF / 4).await;
    let serving = serving.finish().await;
    let mut waiting = Vec::new();
    for _ in 0..2 {
        let next = upload(&app, "192.0.2.1", 'x', HALF / 4).await;
        waiting.push(next.finish().await);
    }
    assert_eq!(calls.entered(), ["192.0.2.1"]);

    // Another caller's needs the older one's room, and is served.
    let other = upload(&app, "192.0.2.2", 'x', HALF / 2).await;
    let other = other.finish().await;
    assert_eq!(calls.entered(), ["192.0.2.1", "192.0.2.2"]);
    let kept = waiting.pop().unwrap();
    let cut = waiting.pop().unwrap();
    assert!(cut.is_finished() && !kept.is_finished() && !serving.is_finished());
    cut.await.unwrap().envelope(503, "Unavailable");

    // The one cut off left its place in line, so the other is served next.
    calls.release(3);
    for answer in [serving, other, kept] {
        assert_eq!(answer.await.unwrap().status, StatusCode::NO_CONTENT);
    }
}

#[tokio::test(start_paused = true)]
async fn a_body_that_has_been_arriving_longest_is_cut_off_even_by_its_own_next_bytes() {
    let (app, _, _) = gated(100, 100);
    let mut slow = upload(&app, "192.0.2.1", 'x', 1).await;
    tokio::time::advance(Duration::from_millis(1)).await;
    // It began first, though it was small, and so held nothing, until after this one came.
    let prompt = upload(&app, "192.0.2.2", 'x', HALF).await;
    slow.send(SMALL_BODY).await;
    slow.turned_away().await;
    assert!(!prompt.answer.is_finished());

    // A client that goes away gives back what its body held.
    prompt.answer.abort();
    settle().await;
    let next = upload(&app, "192.0.2.3", 'x', HALF).await;
    assert!(!next.answer.is_finished());
}

#[tokio::test(start_paused = true)]
async fn a_body_cut_off_as_its_end_comes_is_turned_away_since_its_room_is_taken() {
    let (app, _, calls) = gated(100, 100);
    let rival = app.clone();
    let body = Full::new(Bytes::from(vec![0; SMALL_BODY + 1])).with_trailers(async move {
        // Another body comes and takes all the room between this one's last bytes and its end.
        let headers = [("x-forwarded-for", "192.0.2.2"), ("x-call", "192.0.2.2")];
        let body = Body::from(vec![0; HALF]);
        let mut rival = pin!(send(&rival, "POST", "/upload", &headers, body));
        poll_fn(|context| {
            assert!(rival.as_mut().poll(context).is_pending());
            Poll::Ready(None)
        })
        .await
    });
    let answer = tokio::spawn(async move {
        let headers = [("x-forwarded-for", "192.0.2.1"), ("x-call", "192.0.2.1")];
        send(&app, "POST", "/upload", &headers, Body::new(body)).await
    });
    answered(answer).await.envelope(503, "Unavailable");
    assert_eq!(calls.entered(), ["192.0.2.2"]);
}

/// Sends `request`, as written, to `app` over a connection of its own, and reads until the
/// server closes it.
async fn exchange(app: Router, request: &[u8]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let served = tokio::spawn(async move { axum::serve(listener, app).await });
    let mut connection = TcpStream::connect(address).await.unwrap();
    connection.write_all(request).await.unwrap();
    let mut answer = Vec::new();
    connection.read_to_end(&mut answer).await.unwrap();
    served.abort();
    String::from_utf8(answer).unwrap()
}

/// A `POST` to a gated route with these headers, and what of its body has come.
fn unfinished(headers: &str, body: &[u8]) -> Vec<u8> {
    let head =
        format!("POST /tenants/org_a/meters HTTP/1.1\r\nhost: x\r\nx-call: x\r\n{headers}\r\n");
    [head.as_bytes(), body].concat()
}

#[tokio::test(start_paused = true)]
async fn a_body_that_stops_arriving_is_408_at_its_deadline_and_the_connection_closes() {
    let (app, _, calls) = gated(1, 1);
    let started = now();
    let answer = exchange(app, &unfinished("content-length: 9\r\n", b"{")).await;
    assert_eq!(now() - started, BODY_DEADLINE);
    assert!(answer.starts_with("HTTP/1.1 408 "), "{answer}");
    assert!(answer.contains("\r\nconnection: close\r\n"), "{answer}");
    assert!(
        answer.contains(r#"{"_tag":"RequestTimeout","message":"#),
        "{answer}"
    );
    assert_eq!(calls.entered(), Vec::<String>::new());
}

#[tokio::test]
async fn a_body_past_its_limit_is_413_at_once_and_the_connection_closes() {
    let (app, _, calls) = gated(1, 1);
    // Declared, and none of it sent.
    let declared = format!("content-length: {}\r\n", BODY_LIMIT + 1);
    // Streamed, with more to come once it passes the limit.
    let chunk = format!("{:x}\r\n{}\r\n", BODY_LIMIT + 1, "x".repeat(BODY_LIMIT + 1));
    for request in [
        unfinished(&declared, b""),
        unfinished("transfer-encoding: chunked\r\n", chunk.as_bytes()),
    ] {
        let answer = tokio::time::timeout(Duration::from_secs(5), exchange(app.clone(), &request))
            .await
            .expect("it is answered, and the connection closed, before the body's deadline");
        assert!(answer.starts_with("HTTP/1.1 413 "), "{answer}");
        assert!(answer.contains("\r\nconnection: close\r\n"), "{answer}");
        assert!(answer.contains(r#""_tag":"PayloadTooLarge""#), "{answer}");
    }
    assert_eq!(calls.entered(), Vec::<String>::new());
}

#[tokio::test]
async fn a_connection_is_read_a_little_at_a_time_however_fast_its_client_sends() {
    const SENT: usize = 4 * 1024 * 1024;
    let largest_part = |mut body: Body| async move {
        let (mut largest, mut whole) = (0, 0);
        while let Some(frame) = body.frame().await {
            let part = frame.unwrap().into_data().unwrap().len();
            largest = largest.max(part);
            whole += part;
        }
        format!("{largest} of {whole}")
    };
    let app = Router::new()
        .route("/largest-part", post(largest_part))
        .layer(DefaultBodyLimit::disable());
    let (state, _) = state();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let stopping = Stopping {
        drain: Duration::ZERO,
        timeout: Duration::ZERO,
    };
    let served =
        tokio::spawn(
            async move { serve(listener, app, &state, Vec::new(), stopping, pending()).await },
        );
    let answer = reqwest::Client::builder()
        .build()
        .unwrap()
        .post(format!("http://{address}/largest-part"))
        .body(vec![0; SENT])
        .send()
        .await
        .unwrap();
    assert_eq!(answer.text().await.unwrap(), format!("8192 of {SENT}"));
    served.abort();
}

/// Every address the server's own routes claim either waits in the gate or is one of these, which
/// answer without the database (or, as `/ready`, must answer while the replica is busy), or are
/// namespaces with no route of their own. A new route fails here until it is given a lane in
/// `tidegate_domain::load::lane` or added to this list.
const UNGATED: &[&str] = &[
    "/health",
    "/ready",
    "/features",
    "/openapi.json",
    "/guide",
    "/guide/",
    "/community",
    "/auth/providers",
    "/auth/sign-in",
    "/auth/github/sign-in",
    "/.well-known/oauth-authorization-server",
    "/.well-known/oauth-protected-resource/mcp",
    "/auth/",
    "/.well-known/",
    "/github/",
];

#[test]
fn every_server_route_waits_in_the_gate_or_is_known_not_to_use_the_database() {
    for claim in routes().paths() {
        let (path, example) = match claim {
            ServerPath::Exact(path) => (path.as_str(), path.clone()),
            ServerPath::Prefix(prefix) => (prefix.as_str(), format!("{prefix}x/y")),
        };
        let waits = [Method::GET, Method::POST]
            .iter()
            .any(|method| lane(method, &example, None).is_some());
        assert!(
            waits != UNGATED.contains(&path),
            "{claim:?}: {}",
            if waits {
                "waits in the gate, so it can't be listed as ungated"
            } else {
                "neither waits in the gate nor is listed as ungated"
            }
        );
    }
}

#[tokio::test(start_paused = true)]
async fn deployment_registered_lanes_share_the_gate_and_leave_other_routes_ungated() {
    let base = Gate::new(
        1,
        &LoadConfig {
            per_caller: 1,
            budget: Duration::from_secs(5),
            proxy_hops: 0,
        },
    );
    let gate = base.with_lanes([
        RouteLane::method(
            Method::POST,
            ServerPath::Exact("/custom/write".to_owned()),
            Lane::General,
        ),
        RouteLane::any(
            ServerPath::Prefix("/custom/admin/".to_owned()),
            Lane::General,
        ),
    ]);
    let calls = Calls::new();
    let app = Router::new()
        .route("/tenants/known/spend", post(proving))
        .route("/tenants/org_a/meters", get(held))
        .route("/custom/write", post(held).get(held))
        .route("/custom/admin/status", get(held))
        .route("/custom/public", get(held))
        .with_state(calls.clone())
        .layer(axum::middleware::from_fn_with_state(
            gate.clone(),
            load::gate,
        ));

    known(&app, "abc").await;

    // Saturate the replica's single slot through a community route.
    let blocker = call(&app, "GET", "/tenants/org_a/meters", 'a', "blocker");
    settle().await;
    assert_eq!(calls.entered(), ["blocker"]);

    // Registered method-specific and prefix routes share the same replica slot and refuse with 503.
    let refused_write = call(&app, "POST", "/custom/write", 'b', "write")
        .await
        .unwrap();
    refused_write.envelope(503, "Unavailable");
    assert_eq!(refused_write.json()["code"], "busy");

    let refused_admin = call(&app, "GET", "/custom/admin/status", 'c', "admin")
        .await
        .unwrap();
    refused_admin.envelope(503, "Unavailable");
    assert_eq!(refused_admin.json()["code"], "busy");

    // Non-matching method on a method-specific rule and unregistered routes pass untouched.
    let ungated_get = call(&app, "GET", "/custom/write", 'd', "get-write");
    let ungated_public = call(&app, "GET", "/custom/public", 'e', "public");
    settle().await;
    assert_eq!(calls.entered(), ["blocker", "get-write", "public"]);

    calls.release(3);
    assert_eq!(blocker.await.unwrap().status, StatusCode::NO_CONTENT);
    assert_eq!(ungated_get.await.unwrap().status, StatusCode::NO_CONTENT);
    assert_eq!(ungated_public.await.unwrap().status, StatusCode::NO_CONTENT);
    assert_eq!(base.callers(), 0);
    assert_eq!(gate.callers(), 0);
}

#[tokio::test]
async fn router_with_gates_slack_callback_and_merged_deployment_lanes_without_opening_db_connections()
 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let db_addr = listener.local_addr().unwrap();
    let db_connects = Arc::new(AtomicUsize::new(0));
    let db_connects_task = Arc::clone(&db_connects);
    let accept_task = tokio::spawn(async move {
        while let Ok((_stream, _)) = listener.accept().await {
            db_connects_task.fetch_add(1, Ordering::SeqCst);
        }
    });

    let pool = pool::connect(&DatabaseConfig {
        url: format!("postgres://tidegate:tidegate@{db_addr}/tidegate"),
        pool_size: 1,
        timeout: Duration::from_secs(1),
    })
    .unwrap();
    let (state, _) = state_with(pool, Duration::from_secs(1), None);
    let state = state.with_load(&LoadConfig {
        per_caller: 1,
        budget: Duration::from_millis(50),
        proxy_hops: 0,
    });

    let entered = Arc::new(Semaphore::new(0));
    let release = Arc::new(Semaphore::new(0));
    let slow_entered = Arc::clone(&entered);
    let slow_release = Arc::clone(&release);
    let slow_routes = Routes::new()
        .route(
            "/deployment/slow",
            get(move || {
                let slow_entered = Arc::clone(&slow_entered);
                let slow_release = Arc::clone(&slow_release);
                async move {
                    slow_entered.add_permits(1);
                    slow_release.acquire().await.unwrap().forget();
                    StatusCode::NO_CONTENT
                }
            }),
        )
        .lane(RouteLane::any(
            ServerPath::Exact("/deployment/slow".to_owned()),
            Lane::General,
        ));
    let known_routes = Routes::new()
        .route("/deployment/known", post(proving))
        .lane(RouteLane::any(
            ServerPath::Exact("/deployment/known".to_owned()),
            Lane::Spend,
        ));
    let merged_routes = Routes::new()
        .route("/deployment/merged", post(|| async { StatusCode::OK }))
        .lane(RouteLane::method(
            Method::POST,
            ServerPath::Exact("/deployment/merged".to_owned()),
            Lane::General,
        ));
    let app = router_with(state, slow_routes.merge(merged_routes).merge(known_routes));
    for caller in ['a', 'b'] {
        let headers = [("authorization", &*key(caller))];
        let answer = send(&app, "POST", "/deployment/known", &headers, Body::empty()).await;
        assert_eq!(answer.status, StatusCode::NO_CONTENT);
    }

    let blocker_app = app.clone();
    let blocker = tokio::spawn(async move {
        send(
            &blocker_app,
            "GET",
            "/deployment/slow",
            &[("authorization", &key('a'))],
            Body::empty(),
        )
        .await
    });
    entered.acquire().await.unwrap().forget();

    let before = db_connects.load(Ordering::SeqCst);
    let slack = send(
        &app,
        "GET",
        "/auth/slack/callback?state=canary&code=canary",
        &[("cookie", "tidegate-slack=canary")],
        Body::empty(),
    )
    .await;
    slack.envelope(503, "Unavailable");
    assert_eq!(slack.json()["code"], "busy");
    assert_eq!(db_connects.load(Ordering::SeqCst) - before, 0);

    let merged = send(
        &app,
        "POST",
        "/deployment/merged",
        &[("authorization", &key('b'))],
        Body::empty(),
    )
    .await;
    merged.envelope(503, "Unavailable");
    assert_eq!(merged.json()["code"], "busy");
    assert_eq!(db_connects.load(Ordering::SeqCst) - before, 0);

    // Ungated community routes still answer immediately.
    let health = send(&app, "GET", "/health", &[], Body::empty()).await;
    assert_eq!(health.status, StatusCode::NO_CONTENT);
    let openapi = send(&app, "GET", "/openapi.json", &[], Body::empty()).await;
    assert_eq!(openapi.status, StatusCode::OK);

    release.add_permits(1);
    assert_eq!(blocker.await.unwrap().status, StatusCode::NO_CONTENT);
    accept_task.abort();
}
