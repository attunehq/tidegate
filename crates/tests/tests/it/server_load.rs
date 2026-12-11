//! The load gate, as middleware in front of routes that hold their slot until the test lets them
//! go, on paused time, so a call waits exactly as long as the test says and a deadline arrives at
//! once: who waits and who is served, in what order, what a refusal answers, and that every slot
//! comes back however its call ends. Which routes wait, and who a caller is, are `domain_load`'s;
//! that a lost connection is a 503 is `server_http`'s and `server_api`'s.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::routing::{get, post};
use tidegate_domain::config::LoadConfig;
use tidegate_domain::load::{Lane, lane};
use tidegate_domain::paths::ServerPath;
use tidegate_server::deployment::Routes;
use tidegate_server::load::{self, Gate, RouteLane};
use tidegate_server::{router_with, routes};
use tidegate_store::pool::{self, DatabaseConfig};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::server_support::{Answer, send, state_with};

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
        .route("/tenants/org_a/meters", get(held))
        .route("/custom/write", post(held).get(held))
        .route("/custom/admin/status", get(held))
        .route("/custom/public", get(held))
        .with_state(calls.clone())
        .layer(axum::middleware::from_fn_with_state(
            gate.clone(),
            load::gate,
        ));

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
    let merged_routes = Routes::new()
        .route("/deployment/merged", post(|| async { StatusCode::OK }))
        .lane(RouteLane::method(
            Method::POST,
            ServerPath::Exact("/deployment/merged".to_owned()),
            Lane::General,
        ));
    let app = router_with(state, slow_routes.merge(merged_routes));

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
