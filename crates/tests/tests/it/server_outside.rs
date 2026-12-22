//! Calls to other services, made by handlers behind the load gate to a stand-in on loopback
//! that answers when the test lets it: what such a call does with its slots while it waits, how it
//! takes them back, and how many a replica has out.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use tidegate_domain::config::LoadConfig;
use tidegate_domain::google::IdentityProvider;
use tidegate_domain::load::{OUTSIDE_PER_REPLICA, strangers_share};
use tidegate_domain::site::Origin;
use tidegate_server::google::http_client;
use tidegate_server::load::{self, Gate};
use tidegate_server::outside::{Outside, OutsideError};
use tidegate_server::router;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;

use crate::server_support::{Answer, send, state};

/// A signal a test waits for or gives, one permit at a time.
#[derive(Clone)]
struct Signal(Arc<Semaphore>);

impl Signal {
    fn new() -> Self {
        Self(Arc::new(Semaphore::new(0)))
    }

    fn give(&self, times: usize) {
        self.0.add_permits(times);
    }

    /// Waits for `times` of them, failing the test after ten seconds.
    async fn wait(&self, times: u32) {
        tokio::time::timeout(Duration::from_secs(10), self.0.acquire_many(times))
            .await
            .expect("the signal came in time")
            .unwrap()
            .forget();
    }
}

/// The stand-in service, and the held calls behind the gate.
#[derive(Clone)]
struct Held {
    /// A call has arrived.
    arrived: Signal,
    /// One may be answered.
    answer: Signal,
}

impl Held {
    fn new() -> Self {
        Self {
            arrived: Signal::new(),
            answer: Signal::new(),
        }
    }

    async fn hold(&self) {
        self.arrived.give(1);
        self.answer.wait(1).await;
    }
}

async fn hold(State(held): State<Held>) -> StatusCode {
    held.hold().await;
    StatusCode::IM_A_TEAPOT
}

/// A service on loopback that holds every request until the test answers it, and its origin.
async fn service() -> (Held, String) {
    let held = Held::new();
    let app = Router::new().fallback(hold).with_state(held.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (held, origin)
}

/// Behind a gate for a pool of `pool_size`: `/tenants/x/away`, which calls the service,
/// answering what it answered, or 502 when the replica has too many such calls out;
/// `/tenants/x/held`, which holds its slot until the test lets it go; and `/tenants/x/known`,
/// which proves its caller's token. `/tenants/x/both` makes two calls to the service at once.
struct Server {
    app: Router,
    service: Held,
    held: Held,
}

impl Server {
    async fn new(pool_size: u32, per_caller: u32, budget: Duration) -> Self {
        let (service, origin) = service().await;
        let outside = Outside::new(reqwest::Client::builder().build().unwrap());
        let both = {
            let (outside, origin) = (outside.clone(), origin.clone());
            async move || {
                let call = || outside.call(|client| client.get(&origin));
                let (one, other) = tokio::join!(call(), call());
                assert_eq!(one.unwrap().status, other.unwrap().status);
            }
        };
        let away = async move || match outside.call(|client| client.get(&origin)).await {
            Ok(answer) => answer.status,
            Err(OutsideError::Full) => StatusCode::BAD_GATEWAY,
            Err(failed @ OutsideError::Failed { .. }) => panic!("{failed}"),
        };
        let held = Held::new();
        let gate = Gate::new(
            pool_size,
            &LoadConfig {
                per_caller,
                budget,
                proxy_hops: 1,
            },
        );
        let app = Router::new()
            .route("/tenants/x/away", get(away))
            .route("/tenants/x/both", get(both))
            .route("/tenants/x/held", get(hold))
            .route("/tenants/x/known", get(async || load::token_proven()))
            .with_state(held.clone())
            .layer(axum::middleware::from_fn_with_state(gate, load::gate));
        Self { app, service, held }
    }

    /// Sends `GET path` as `caller`, in a task of its own: a token, for a letter.
    fn call(&self, path: &'static str, caller: char) -> JoinHandle<Answer> {
        let app = self.app.clone();
        let bearer = format!("Bearer tg_{}", caller.to_string().repeat(43));
        tokio::spawn(async move {
            send(
                &app,
                "GET",
                path,
                &[("authorization", &bearer)],
                Body::empty(),
            )
            .await
        })
    }

    async fn known(&self, callers: &str) {
        for caller in callers.chars() {
            let answer = self.call("/tenants/x/known", caller).await.unwrap();
            assert_eq!(answer.status, StatusCode::OK);
        }
    }
}

#[tokio::test]
async fn a_call_waiting_on_another_service_frees_the_replicas_slot_but_not_its_callers() {
    let server = Server::new(1, 1, Duration::from_secs(30)).await;
    server.known("ab").await;
    let away = server.call("/tenants/x/away", 'a');
    server.service.arrived.wait(1).await;

    // The replica's one slot serves another caller meanwhile.
    server.held.answer.give(1);
    let other = server.call("/tenants/x/held", 'b').await.unwrap();
    assert_eq!(other.status, StatusCode::IM_A_TEAPOT);
    server.held.arrived.wait(1).await;

    // Its own caller's next call waits for it, so its limit bounds how many it has out.
    let behind = server.call("/tenants/x/held", 'a');
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(server.held.arrived.0.available_permits(), 0);

    server.service.answer.give(1);
    server.held.answer.give(1);
    assert_eq!(away.await.unwrap().status, StatusCode::IM_A_TEAPOT);
    assert_eq!(behind.await.unwrap().status, StatusCode::IM_A_TEAPOT);
}

#[tokio::test]
async fn a_call_coming_back_waits_its_turn_past_its_budget_and_its_time_away_isnt_time_held() {
    let budget = Duration::from_millis(500);
    let server = Server::new(1, 1, budget).await;
    server.known("abc").await;
    let away = server.call("/tenants/x/away", 'a');
    server.service.arrived.wait(1).await;
    let holding = server.call("/tenants/x/held", 'b');
    server.held.arrived.wait(1).await;

    // The answer is in, but the replica's one slot is another's until past the budget.
    server.service.answer.give(1);
    tokio::time::sleep(budget * 2).await;
    assert!(!away.is_finished(), "it came back without a slot");
    server.held.answer.give(1);
    assert_eq!(holding.await.unwrap().status, StatusCode::IM_A_TEAPOT);
    assert_eq!(away.await.unwrap().status, StatusCode::IM_A_TEAPOT);
}

#[tokio::test]
async fn a_request_with_two_calls_out_at_once_takes_one_slot_back() {
    let server = Server::new(1, 1, Duration::from_secs(30)).await;
    server.known("ab").await;
    let both = server.call("/tenants/x/both", 'a');
    server.service.arrived.wait(2).await;
    server.service.answer.give(2);
    let both = tokio::time::timeout(Duration::from_secs(10), both).await;
    let both = both.expect("it waited for no slot of its own").unwrap();
    assert_eq!(both.status, StatusCode::OK);

    // And gives it back once.
    server.held.answer.give(1);
    let after = server.call("/tenants/x/held", 'b').await.unwrap();
    assert_eq!(after.status, StatusCode::IM_A_TEAPOT);
}

#[tokio::test]
async fn time_away_isnt_counted_as_time_a_call_holds_its_slot() {
    let budget = Duration::from_millis(500);
    let server = Server::new(1, 1, budget).await;
    server.known("abc").await;
    let away = server.call("/tenants/x/away", 'a');
    server.service.arrived.wait(1).await;
    // Counted, a fifth of this would be more than the whole budget.
    tokio::time::sleep(budget * 6).await;
    server.service.answer.give(1);
    assert_eq!(away.await.unwrap().status, StatusCode::IM_A_TEAPOT);

    // So a call that finds the slot taken waits for it, rather than being refused at once.
    let holding = server.call("/tenants/x/held", 'b');
    server.held.arrived.wait(1).await;
    let waiting = server.call("/tenants/x/held", 'c');
    tokio::time::sleep(budget / 10).await;
    server.held.answer.give(2);
    assert_eq!(holding.await.unwrap().status, StatusCode::IM_A_TEAPOT);
    assert_eq!(waiting.await.unwrap().status, StatusCode::IM_A_TEAPOT);
}

#[tokio::test]
async fn a_replica_has_a_bounded_number_of_calls_out_half_of_them_strangers() {
    let server = Server::new(4, 1000, Duration::from_secs(30)).await;
    server.known("a").await;
    let strangers = strangers_share(OUTSIDE_PER_REPLICA);
    let mut out: Vec<_> = (0..strangers)
        .map(|_| server.call("/tenants/x/away", 'x'))
        .collect();
    server
        .service
        .arrived
        .wait(u32::try_from(strangers).unwrap())
        .await;
    let refused = server.call("/tenants/x/away", 'x').await.unwrap();
    assert_eq!(refused.status, StatusCode::BAD_GATEWAY);

    let rest = OUTSIDE_PER_REPLICA - strangers;
    out.extend((0..rest).map(|_| server.call("/tenants/x/away", 'a')));
    server
        .service
        .arrived
        .wait(u32::try_from(rest).unwrap())
        .await;
    let refused = server.call("/tenants/x/away", 'a').await.unwrap();
    assert_eq!(refused.status, StatusCode::BAD_GATEWAY);

    server.service.answer.give(OUTSIDE_PER_REPLICA);
    for answer in out {
        assert_eq!(answer.await.unwrap().status, StatusCode::IM_A_TEAPOT);
    }
}

/// Through the server's own routes: a sign-in's callback waiting on the identity provider, over a
/// pool of one, and an unrelated call that needs the slot.
#[tokio::test]
async fn a_sign_in_waiting_on_its_provider_holds_no_slot() {
    let (provider, origin) = service().await;
    let (mut state, _) = state();
    state.identity = Arc::new(
        IdentityProvider::stand_in(
            &Origin::parse(&origin).unwrap(),
            "client".to_owned(),
            "secret".to_owned(),
        )
        .unwrap(),
    );
    state.http = http_client().unwrap();
    let app = router(state.with_load(&LoadConfig {
        per_caller: 1,
        budget: Duration::from_secs(1),
        proxy_hops: 1,
    }));

    let cookie = format!(
        "tidegate-sign-in={}.{}.L3NwZW5k.google",
        "a".repeat(32),
        "b".repeat(64)
    );
    let callback = format!("/auth/callback?code=c&state={}", "a".repeat(32));
    let signing_in = {
        let app = app.clone();
        tokio::spawn(async move {
            let headers = [("cookie", &*cookie), ("x-forwarded-for", "192.0.2.1")];
            send(&app, "GET", &callback, &headers, Body::empty()).await
        })
    };
    provider.arrived.wait(1).await;

    // Refused by its own rule, for naming no client, not by the gate.
    let headers = [("x-forwarded-for", "192.0.2.2")];
    let other = send(&app, "POST", "/oauth/token", &headers, Body::empty()).await;
    assert_eq!(other.status, StatusCode::UNAUTHORIZED, "{other:?}");

    provider.answer.give(1);
    assert_eq!(signing_in.await.unwrap().status, StatusCode::BAD_GATEWAY);
}
