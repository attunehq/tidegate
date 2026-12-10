//! The load gate, as middleware in front of routes that hold their slot until the test lets them
//! go, on paused time, so a call waits exactly as long as the test says and a deadline arrives at
//! once: who waits and who is served, in what order, what a refusal answers, and that every slot
//! comes back however its call ends. Which routes wait, and who a caller is, are `domain_load`'s;
//! that a lost connection is a 503 is `server_http`'s and `server_api`'s.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use tidegate_domain::config::LoadConfig;
use tidegate_server::load::{self, Gate};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::server_support::{Answer, send};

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

/// A call that fails at once.
async fn failing(State(calls): State<Calls>, headers: HeaderMap) -> StatusCode {
    calls.enter(&headers);
    StatusCode::INTERNAL_SERVER_ERROR
}

/// The routes, behind a gate for a pool of `pool_size` with `per_caller` slots each and a
/// five-second budget.
fn gated(pool_size: u32, per_caller: u32) -> (Router, Gate, Calls) {
    let gate = Gate::new(
        pool_size,
        &LoadConfig {
            per_caller,
            budget: Duration::from_secs(5),
            proxy_hops: 0,
        },
    );
    let calls = Calls::new();
    let app = Router::new()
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
    format!("Bearer tg_{}", name.to_string().repeat(43))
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
