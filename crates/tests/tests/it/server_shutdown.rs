//! Graceful shutdown over real connections: drain while reporting not ready, stop
//! accepting, let open requests finish (or cut them off at the timeout), then close the pool.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::routing::get;
use tidegate_server::shutdown::Stopping;
use tidegate_server::{AppState, ServeError, router, serve};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;

use crate::server_support::{Lines, idle_pool, state_with};
use crate::support::TestDatabase;

/// A request that holds its connection open until the test lets it go.
#[derive(Clone, Default)]
struct Slow {
    started: Arc<Notify>,
    release: Arc<Notify>,
}

/// The router over `state`, with `/slow`.
fn app(state: &AppState, slow: &Slow) -> Router {
    let slow = slow.clone();
    router(state.clone()).route(
        "/slow",
        get(async move || {
            slow.started.notify_one();
            slow.release.notified().await;
            "finished"
        }),
    )
}

/// A server running `app` on a port of its own, and the means to stop it.
struct Running {
    address: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    served: JoinHandle<Result<(), ServeError>>,
}

impl Running {
    async fn start(app: Router, state: &AppState, stopping: Stopping) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let state = state.clone();
        let served = tokio::spawn(async move {
            serve(listener, app, &state, Vec::new(), stopping, async move {
                match stopped.await {
                    Ok(()) | Err(_) => {}
                }
            })
            .await
        });
        Self {
            address,
            stop: Some(stop),
            served,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.address)
    }

    /// Asks the server to stop, as SIGTERM would.
    fn stop(&mut self) {
        self.stop.take().unwrap().send(()).unwrap();
    }

    /// Waits for the server to finish stopping, failing the test past `within`.
    async fn stopped(self, within: Duration) {
        tokio::time::timeout(within, self.served)
            .await
            .expect("the server stopped in time")
            .unwrap()
            .unwrap();
    }
}

/// Waits for `check` to hold, failing the test after five seconds.
async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    for _ in 0..500 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("expected {what} within five seconds");
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().build().unwrap()
}

/// Whether `lines` holds a lifecycle line with this message.
fn logged(lines: &Lines, message: &str) -> bool {
    lines.lifecycle().iter().any(|line| line == message)
}

#[tokio::test]
async fn drains_then_stops_accepting_then_finishes_open_requests_then_closes_the_pool() {
    let database = TestDatabase::new().await;
    let (state, lines) = state_with(database.pool.clone(), Duration::from_secs(5), None);
    let slow = Slow::default();
    let stopping = Stopping {
        drain: Duration::from_millis(500),
        timeout: Duration::from_secs(10),
    };
    let mut server = Running::start(app(&state, &slow), &state, stopping).await;
    let client = client();
    assert_eq!(
        client
            .get(server.url("/ready"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    let started = slow.started.notified();
    let open = tokio::spawn(client.get(server.url("/slow")).send());
    started.await;
    server.stop();

    // While it drains, it serves everything, and says it is not ready.
    eventually("draining", || state.draining.is_draining()).await;
    let ready = client.get(server.url("/ready")).send().await.unwrap();
    assert_eq!(ready.status(), 503);
    assert_eq!(ready.text().await.unwrap(), "stopping");
    assert_eq!(
        client
            .get(server.url("/health"))
            .send()
            .await
            .unwrap()
            .status(),
        204
    );

    // Then it stops accepting, while the open request still runs.
    eventually("closing", || {
        logged(&lines, "Stopping: closing the HTTP server")
    })
    .await;
    let address = server.address;
    let mut refused = false;
    for _ in 0..200 {
        if TcpStream::connect(address).await.is_err() {
            refused = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(refused, "the server still accepted connections");
    assert!(
        !database.pool.is_closed(),
        "the pool closed before the open request finished"
    );

    slow.release.notify_one();
    let finished = open.await.unwrap().unwrap();
    assert_eq!(finished.status(), 200);
    assert_eq!(finished.text().await.unwrap(), "finished");
    server.stopped(Duration::from_secs(5)).await;

    assert!(database.pool.is_closed());
    let port = address.port();
    assert_eq!(
        lines.lifecycle(),
        [
            format!("Tidegate is serving on port {port}"),
            "Stopping: draining for 500 ms".to_owned(),
            "Stopping: closing the HTTP server".to_owned(),
            "Stopping: closing the database pool".to_owned(),
            "Stopped".to_owned(),
        ]
    );
}

#[tokio::test]
async fn cuts_off_a_request_still_open_at_the_timeout_without_waiting_for_its_connection() {
    let database = TestDatabase::new().await;
    // A database timeout far past the shutdown timeout, which stopping must not wait out.
    let (state, lines) = state_with(database.pool.clone(), Duration::from_secs(30), None);
    let slow = Slow::default();
    let pool = database.pool.clone();
    let holding = router(state.clone()).route(
        "/slow",
        get({
            let slow = slow.clone();
            async move || {
                // Held as a request mid-transaction holds its connection.
                let _connection = pool.acquire().await.unwrap();
                slow.started.notify_one();
                slow.release.notified().await;
                "finished"
            }
        }),
    );
    let stopping = Stopping {
        drain: Duration::ZERO,
        timeout: Duration::from_millis(200),
    };
    let mut server = Running::start(holding, &state, stopping).await;

    let started = slow.started.notified();
    let open = tokio::spawn(client().get(server.url("/slow")).send());
    started.await;
    server.stop();
    server.stopped(Duration::from_secs(5)).await;

    let warning = lines
        .all()
        .into_iter()
        .find(|line| line["level"] == "WARN")
        .expect("a warning that a request was cut off");
    assert_eq!(
        warning["message"],
        "Stopping: requests still open after 200 ms were cut off"
    );
    assert_eq!(warning["timeout_ms"], 200);
    assert_eq!(
        lines.lifecycle().last().map(String::as_str),
        Some("Stopped")
    );
    open.abort();
}

#[tokio::test]
async fn an_idle_kept_alive_connection_does_not_hold_up_stopping() {
    let (state, _) = state_with(idle_pool(), Duration::from_secs(5), None);
    let stopping = Stopping {
        drain: Duration::ZERO,
        timeout: Duration::from_secs(30),
    };
    let mut server = Running::start(app(&state, &Slow::default()), &state, stopping).await;
    // The client keeps its connection open for the next request.
    let client = client();
    assert_eq!(
        client
            .get(server.url("/health"))
            .send()
            .await
            .unwrap()
            .status(),
        204
    );

    server.stop();
    server.stopped(Duration::from_secs(5)).await;
    drop(client);
}
