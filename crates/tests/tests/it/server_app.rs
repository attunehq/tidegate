//! The server's own concerns: its readiness, its log, the addresses it keeps from the web app,
//! and the web app's files.

use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Path as PathParam, State};
use axum::routing::get as route_get;
use rand::RngExt;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use tidegate_domain::paths::ServerPath;
use tidegate_server::deployment::Routes;
use tidegate_server::web::WebApp;
use tidegate_server::{router, router_with, routes};
use tidegate_store::migrations::REQUIRED_VERSION;
use tidegate_store::pool::{self, DatabaseConfig};

use crate::server_support::{app, get, send, state, state_with};
use crate::store_migrations::EXTRA;
use crate::support::TestDatabase;

#[tokio::test]
async fn is_ready_over_a_migrated_database_until_it_is_asked_to_stop() {
    let database = TestDatabase::new().await;
    let (state, _) = state_with(database.pool.clone(), Duration::from_secs(5), None);
    let app = router(state.clone());

    let ready = get(&app, "/ready").await;
    assert_eq!((ready.status.as_u16(), ready.body.as_str()), (200, "ready"));
    assert_eq!(ready.header("content-type"), "text/plain; charset=utf-8");

    state.draining.start();
    let stopping = get(&app, "/ready").await;
    assert_eq!(
        (stopping.status.as_u16(), stopping.body.as_str()),
        (503, "stopping")
    );
    // Liveness asks nothing of readiness: a stopping server is still alive.
    assert_eq!(get(&app, "/health").await.status.as_u16(), 204);
}

#[tokio::test]
async fn is_not_ready_over_a_database_without_the_schema_and_says_which_version_it_needs() {
    // The test's database, with a search path that finds none of its tables, as a database no
    // `migrate` has run on.
    let database = TestDatabase::new().await;
    let options = PgConnectOptions::from_str(&database.url())
        .unwrap()
        .options([("search_path", "tidegate_unmigrated")]);
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_lazy_with(options);
    let (state, lines) = state_with(pool, Duration::from_secs(5), None);

    let answer = get(&router(state), "/ready").await;
    let expected =
        format!("the database's schema is version 0; this server needs {REQUIRED_VERSION}");
    assert_eq!(
        (answer.status.as_u16(), answer.body.as_str()),
        (503, expected.as_str())
    );
    let logged = lines.all();
    assert_eq!(logged[0]["level"], "ERROR");
    assert_eq!(logged[0]["cause"], expected.as_str());
}

#[tokio::test]
async fn is_not_ready_until_a_deployments_own_schema_is_new_enough_too() {
    let database = TestDatabase::new().await;
    let (state, lines) = state_with(database.pool.clone(), Duration::from_secs(5), None);
    let app = router(state.with_migrations(&[&EXTRA]));

    let answer = get(&app, "/ready").await;
    let expected = "the database's extra schema is version 0; this server needs 2";
    assert_eq!(
        (answer.status.as_u16(), answer.body.as_str()),
        (503, expected)
    );
    assert_eq!(lines.all()[0]["cause"], expected);

    EXTRA.migrate(&database.pool).await.unwrap();
    // The last check answers for a second.
    let ready = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let answer = get(&app, "/ready").await;
            if answer.status.as_u16() == 200 {
                return answer;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("it is ready within a few seconds");
    assert_eq!((ready.status.as_u16(), ready.body.as_str()), (200, "ready"));
}

#[tokio::test]
async fn probes_at_once_share_one_check_which_never_answers_ready_past_the_start_of_draining() {
    let database = TestDatabase::new().await;
    let taken = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&taken);
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .before_acquire(move |_, _| {
            counter.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Ok(true) })
        })
        .connect(&database.url())
        .await
        .unwrap();
    let (state, _) = state_with(pool.clone(), Duration::from_secs(30), None);
    let app = router(state.clone());

    // Twenty probes, while another call has the pool's connection.
    let held = pool.acquire().await.unwrap();
    let before = taken.load(Ordering::Relaxed);
    let probes: Vec<_> = (0..20)
        .map(|_| {
            let app = app.clone();
            tokio::spawn(async move { get(&app, "/ready").await })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(held);
    for answer in probes {
        assert_eq!(answer.await.unwrap().status.as_u16(), 200);
    }
    assert_eq!(get(&app, "/ready").await.status.as_u16(), 200);
    assert_eq!(
        taken.load(Ordering::Relaxed) - before,
        1,
        "times they took a connection"
    );

    // Its answer isn't good once draining starts, though it is under a second old.
    state.draining.start();
    assert_eq!(get(&app, "/ready").await.status.as_u16(), 503);
}

#[tokio::test]
async fn is_not_ready_if_draining_starts_while_it_checks() {
    let (state, _) = state();
    let app = router(state.clone());
    let held = state.pool.acquire().await.unwrap();
    let probe = tokio::spawn(async move { get(&app, "/ready").await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    state.draining.start();
    drop(held);
    assert_eq!(probe.await.unwrap().body, "stopping");
}

#[tokio::test]
async fn is_not_ready_without_a_database_and_logs_why() {
    let pool = pool::connect(&DatabaseConfig {
        url: "postgres://tidegate@127.0.0.1:1/tidegate".to_owned(),
        pool_size: 1,
        timeout: Duration::from_secs(1),
    })
    .unwrap();
    // Readiness waits longer than the pool does, so the pool's own failure is what it reports,
    // not a race between two equal timers that a busy machine can lose.
    let (state, lines) = state_with(pool, Duration::from_secs(5), None);

    let answer = get(&router(state), "/ready").await;
    assert_eq!(
        (answer.status.as_u16(), answer.body.as_str()),
        (503, "no database")
    );
    let logged = lines.all();
    assert_eq!(logged.len(), 1, "{logged:?}");
    let cause = logged[0]["cause"].as_str().unwrap();
    assert!(
        cause.starts_with("readiness: Postgres did not answer: finding schema_migrations failed: "),
        "{cause}"
    );
    // The connection's failure is named once, not again as its own source.
    let refused = cause.rsplit(": ").next().unwrap();
    assert_eq!(cause.matches(refused).count(), 1, "{cause}");
}

#[tokio::test]
async fn is_not_ready_within_the_database_timeout_when_postgres_never_answers() {
    // A server that takes connections and never says a word, as a database behind a black hole.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    let held = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((connection, _)) = silent.accept().await {
            open.push(connection);
        }
    });
    let timeout = Duration::from_millis(300);
    let pool = pool::connect(&DatabaseConfig {
        url: format!("postgres://tidegate@127.0.0.1:{port}/tidegate"),
        pool_size: 1,
        timeout,
    })
    .unwrap();
    let (state, _) = state_with(pool, timeout, None);

    #[expect(
        clippy::disallowed_methods,
        reason = "the test measures how long the answer took"
    )]
    let started = Instant::now();
    let answer = get(&router(state), "/ready").await;
    assert_eq!(
        (answer.status.as_u16(), answer.body.as_str()),
        (503, "no database")
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "it answered after {:?}",
        started.elapsed()
    );
    held.abort();
}

#[tokio::test]
async fn leaves_out_the_probes_that_succeed_and_logs_every_other_request() {
    let database = TestDatabase::new().await;
    let (state, lines) = state_with(database.pool.clone(), Duration::from_secs(5), None);
    let app = router(state.clone());

    assert_eq!(get(&app, "/health").await.status.as_u16(), 204);
    assert_eq!(get(&app, "/ready").await.status.as_u16(), 200);
    assert_eq!(lines.requests(), Vec::<String>::new());

    state.draining.start();
    assert_eq!(get(&app, "/ready").await.status.as_u16(), 503);
    let refused = send(&app, "POST", "/tenants/x/reservations?code=secret", &[], "").await;
    assert_eq!(refused.status.as_u16(), 401);
    assert_eq!(
        lines.requests(),
        ["GET /ready 503", "POST /tenants/x/reservations 401"]
    );
    // A stopping server is working as it should, and a refusal is the client's: neither is an
    // error, nor has a cause. The query string, which may hold codes, is never logged.
    for line in lines.all() {
        assert_eq!(line["level"], "INFO", "{line}");
        assert!(line.get("cause").is_none(), "{line}");
        assert!(line["duration_ms"].is_u64(), "{line}");
        assert!(line["timestamp"].as_str().unwrap().ends_with('Z'), "{line}");
    }
}

/// A page's icon links: from the comment that opens them through the home-screen icon's link.
fn icon_tags(page: &str) -> &str {
    const LAST: &str = r#"<link rel="apple-touch-icon" href="/apple-touch-icon.png" />"#;
    let start = page
        .find("<!-- Attune's mark, from web/public")
        .expect("the page has its icon links");
    let end = page[start..]
        .find(LAST)
        .expect("the links end with the home-screen icon");
    &page[start..start + end + LAST.len()]
}

#[test]
fn the_app_shows_the_icons_the_build_holds() {
    let shell = include_str!("../../../../index.html");
    let public = concat!(env!("CARGO_MANIFEST_DIR"), "/../../web/public");
    for file in ["favicon.ico", "favicon.svg", "apple-touch-icon.png"] {
        assert!(
            icon_tags(shell).contains(&format!("href=\"/{file}\"")),
            "{file}"
        );
        assert!(
            std::path::Path::new(&format!("{public}/{file}")).is_file(),
            "{file}"
        );
    }
}

#[tokio::test]
async fn answers_only_its_own_routes_without_a_web_app() {
    let (app, _) = app();
    for page in ["/", "/budgets"] {
        get(&app, page).await.envelope(404, "NotFound");
    }
}

/// What the test build's `assets/x.js` holds, and what its compressed copies hold in its place.
/// The server picks among the build's copies and never compresses, so any bytes stand in for them.
const X_JS: &str = "console.log('x');\n";
const X_JS_BR: &str = "x.js, as Brotli\n";
const X_JS_GZ: &str = "x.js, as gzip\n";

/// A web app's build in a temporary directory, with a file beside it no address may reach.
struct Build {
    root: std::path::PathBuf,
}

impl Build {
    fn new() -> Self {
        let suffix: u64 = rand::rng().random();
        let root = std::env::temp_dir().join(format!("tidegate-app-{suffix:016x}"));
        let client = root.join("client");
        std::fs::create_dir_all(client.join("assets")).unwrap();
        std::fs::write(
            client.join("index.html"),
            "<!doctype html>\n<html>\n  <head>\n    <title>Tidegate</title>\n  </head>\n  <body>\n    <div id=\"root\"></div>\n  </body>\n</html>\n",
        )
        .unwrap();
        std::fs::write(client.join("index.html.gz"), "the page, as gzip\n").unwrap();
        std::fs::write(client.join("assets").join("x.js"), X_JS).unwrap();
        std::fs::write(client.join("assets").join("x.js.br"), X_JS_BR).unwrap();
        std::fs::write(client.join("assets").join("x.js.gz"), X_JS_GZ).unwrap();
        std::fs::write(client.join("robots.txt"), "User-agent: *\n").unwrap();
        std::fs::write(root.join("secret.txt"), "the secret\n").unwrap();
        Self { root }
    }

    fn client(&self) -> std::path::PathBuf {
        self.root.join("client")
    }

    fn app(&self) -> axum::Router {
        let web = WebApp::load(&self.client()).unwrap();
        let (state, _) = state_with(
            crate::server_support::idle_pool(),
            Duration::from_secs(5),
            Some(web),
        );
        router(state)
    }
}

impl Drop for Build {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.root) {
            eprintln!("could not remove {}: {error}", self.root.display());
        }
    }
}

#[test]
fn claims_its_own_paths_and_leaves_the_rest_to_the_web_app() {
    let routes = routes();
    for own in [
        "/health",
        "/ready",
        "/openapi.json",
        "/tenants",
        "/tenants/org_x/nope",
        "/account",
        "/account/nope",
        "/auth/nope",
        "/oauth/register",
        "/oauth/token",
        "/mcp",
        "/.well-known/x",
        "/guide",
        "/guide/budgets.md",
        "/guide/a/b",
        "/community",
    ] {
        assert!(routes.is_server_path(own), "{own} is the server's");
    }
    for app in [
        "/",
        "/budgets",
        "/keys/key_1",
        "/oauth/authorize",
        "/tenantsx",
        "/accounts",
        "/auth",
        "/mcp/x",
        "/health/x",
        "/index.html",
        "/guides",
        "/community/x",
    ] {
        assert!(!routes.is_server_path(app), "{app} is the web app's");
    }
}

/// What a deployment's own route, with state of its own, knows.
#[derive(Clone)]
struct Greeting(&'static str);

#[tokio::test]
async fn serves_a_deployments_routes_beside_its_own_and_never_the_web_app_at_their_addresses() {
    let build = Build::new();
    let web = WebApp::load(&build.client()).unwrap();
    let (state, lines) = state_with(
        crate::server_support::idle_pool(),
        Duration::from_secs(5),
        Some(web),
    );
    // One route over the server's state, and a router of the deployment's over its own,
    // which keeps the whole of `/extra/` from the web app.
    let own: Router<Greeting> = Router::new().route(
        "/extra/greetings/{name}",
        route_get(
            async |State(greeting): State<Greeting>, PathParam(name): PathParam<String>| {
                format!("{}, {name}", greeting.0)
            },
        ),
    );
    let added = Routes::new()
        .route(
            "/extra/origin",
            route_get(async |State(state): State<tidegate_server::AppState>| {
                state.origin.as_str().to_owned()
            }),
        )
        .merge_router(
            own.with_state(Greeting("Hello")),
            vec![ServerPath::Prefix("/extra/".to_owned())],
        );
    let app = router_with(state, added);

    let origin = get(&app, "/extra/origin").await;
    assert_eq!(
        (origin.status.as_u16(), origin.body.as_str()),
        (200, "http://127.0.0.1:8080")
    );
    let greeting = get(&app, "/extra/greetings/ada").await;
    assert_eq!(
        (greeting.status.as_u16(), greeting.body.as_str()),
        (200, "Hello, ada")
    );
    // An unknown address under what it claims is a 404, not the web app's page, as a server
    // path's is.
    let unknown = get(&app, "/extra/nope").await;
    assert_eq!(unknown.status.as_u16(), 404);
    assert!(unknown.body.contains("NotFound"), "{}", unknown.body);
    // A known address with another method is a 405, as the server's own are.
    let posted = send(
        &app,
        "POST",
        "/extra/origin",
        &[],
        axum::body::Body::empty(),
    )
    .await;
    assert_eq!(posted.status.as_u16(), 405);
    // What it doesn't claim stays the web app's, and the server's own routes still answer.
    for page in ["/extra", "/budgets"] {
        let answer = get(&app, page).await;
        assert_eq!(answer.status.as_u16(), 200, "{page}");
        assert!(answer.body.contains("<div id=\"root\"></div>"), "{page}");
    }
    assert_eq!(get(&app, "/health").await.status.as_u16(), 204);
    // Its requests are logged as the server's are.
    assert!(
        lines
            .requests()
            .iter()
            .any(|line| line.contains("/extra/origin")),
        "{:?}",
        lines.requests()
    );
}

#[tokio::test]
async fn a_deployment_may_take_the_root_from_the_web_app() {
    let build = Build::new();
    let web = WebApp::load(&build.client()).unwrap();
    let (state, _) = state_with(
        crate::server_support::idle_pool(),
        Duration::from_secs(5),
        Some(web),
    );
    // The server leaves `/` free, so a deployment's route there is no second route at a path
    // axum already has, which would panic as the router is built.
    let added = Routes::new().route("/", route_get(async || "the deployment's own page"));
    assert!(added.is_server_path("/"));
    let app = router_with(state, added);

    let root = get(&app, "/").await;
    assert_eq!(
        (root.status.as_u16(), root.body.as_str()),
        (200, "the deployment's own page")
    );
    // A query is the same address; another method there is the route's 405, not the web app's.
    assert_eq!(
        get(&app, "/?from=mail").await.body,
        "the deployment's own page"
    );
    let posted = send(&app, "POST", "/", &[], axum::body::Body::empty()).await;
    assert_eq!(posted.status.as_u16(), 405);
    // It claims `/` alone: every other page is still the web app's.
    for page in ["/budgets", "/spend", "/index.html"] {
        let answer = get(&app, page).await;
        assert_eq!(answer.status.as_u16(), 200, "{page}");
        assert!(answer.body.contains("<div id=\"root\"></div>"), "{page}");
    }
}

#[tokio::test]
async fn serves_its_page_for_each_of_its_addresses_which_no_other_site_may_frame() {
    let build = Build::new();
    let app = build.app();
    for path in [
        "/",
        "/budgets",
        "/keys/key_1",
        "/index.html",
        "/oauth/authorize?x=1",
        "/assets",
    ] {
        let answer = get(&app, path).await;
        assert_eq!(answer.status.as_u16(), 200, "{path}");
        assert_eq!(
            answer.header("content-type"),
            "text/html; charset=utf-8",
            "{path}"
        );
        assert_eq!(answer.header("cache-control"), "no-cache", "{path}");
        assert_eq!(
            answer.header("content-security-policy"),
            "frame-ancestors 'none'",
            "{path}"
        );
        assert_eq!(answer.header("x-frame-options"), "DENY", "{path}");
        assert!(answer.body.contains("<div id=\"root\"></div>"), "{path}");
    }
}

#[tokio::test]
async fn serves_its_assets_to_be_cached_for_good_and_its_other_files_to_be_checked() {
    let build = Build::new();
    let app = build.app();

    let asset = get(&app, "/assets/x.js").await;
    assert_eq!(asset.status.as_u16(), 200);
    assert!(asset.header("content-type").starts_with("text/javascript"));
    assert_eq!(
        asset.header("cache-control"),
        "public, max-age=31536000, immutable"
    );
    assert_eq!(asset.body, X_JS);

    let robots = get(&app, "/robots.txt").await;
    assert_eq!(robots.status.as_u16(), 200);
    assert!(robots.header("content-type").starts_with("text/plain"));
    assert_eq!(robots.header("cache-control"), "no-cache");
    // It has no compressed copies, so its answer never varies.
    assert!(!robots.headers.contains_key("vary"));

    // The URL standard resolves dot segments, as a browser would before asking.
    let resolved = get(&app, "/x/../robots.txt").await;
    assert_eq!(resolved.body, "User-agent: *\n");
}

#[tokio::test]
async fn sends_a_file_as_the_compressed_copy_the_browser_accepts_and_never_a_copy_by_its_own_name()
{
    let build = Build::new();
    let app = build.app();
    for (accept, coding, body) in [
        ("gzip, deflate, br, zstd", Some("br"), X_JS_BR),
        ("BR;q=0.5, gzip;q=1", Some("br"), X_JS_BR),
        ("*", Some("br"), X_JS_BR),
        ("gzip", Some("gzip"), X_JS_GZ),
        ("br;q=0, gzip", Some("gzip"), X_JS_GZ),
        ("*, br; q=0.000", Some("gzip"), X_JS_GZ),
        ("identity", None, X_JS),
        ("br;q=0, gzip;q=0", None, X_JS),
        ("*;q=0", None, X_JS),
        ("", None, X_JS),
    ] {
        let headers = [("accept-encoding", accept)];
        let answer = send(&app, "GET", "/assets/x.js", &headers, "").await;
        assert_eq!(answer.status.as_u16(), 200, "{accept}");
        assert_eq!(answer.body, body, "{accept}");
        let encoding = answer.headers.get("content-encoding");
        assert_eq!(
            encoding.map(|value| value.to_str().unwrap()),
            coding,
            "{accept}"
        );
        // Each copy keeps the file's own type and cache policy, and caches keep the codings apart.
        assert!(answer.header("content-type").starts_with("text/javascript"));
        assert_eq!(
            answer.header("cache-control"),
            "public, max-age=31536000, immutable"
        );
        assert_eq!(answer.header("vary"), "accept-encoding", "{accept}");
    }
    // A request without the header takes the file as it is.
    let plain = get(&app, "/assets/x.js").await;
    assert_eq!(plain.body, X_JS);
    assert!(!plain.headers.contains_key("content-encoding"));

    // The page is sent compressed the same way, with its own headers.
    let page = send(&app, "GET", "/budgets", &[("accept-encoding", "gzip")], "").await;
    assert_eq!(page.body, "the page, as gzip\n");
    assert_eq!(page.header("content-encoding"), "gzip");
    assert_eq!(page.header("content-type"), "text/html; charset=utf-8");
    assert_eq!(page.header("x-frame-options"), "DENY");

    // A copy is no file of its own: under `assets/` it is missing, and elsewhere it is the page.
    for path in ["/assets/x.js.br", "/assets/x.js.gz"] {
        get(&app, path).await.envelope(404, "NotFound");
    }
    let copy = get(&app, "/index.html.gz").await;
    assert!(copy.body.contains("<div id=\"root\"></div>"));
}

#[tokio::test]
async fn answers_a_missing_asset_and_a_server_address_with_no_route_with_404() {
    let build = Build::new();
    let app = build.app();
    for path in [
        "/assets/gone.js",
        "/assets/",
        "/tenants/org_x/nope",
        "/.well-known/x",
        "/account/nope",
        "/auth/nope",
        "/x/../tenants/abc",
        "/%ZZ",
    ] {
        let answer = get(&app, path).await;
        answer.envelope(404, "NotFound");
        assert!(!answer.body.contains("<div id=\"root\"></div>"), "{path}");
    }
    // Only GET and HEAD reach the web app.
    send(&app, "POST", "/budgets", &[], "")
        .await
        .envelope(404, "NotFound");
}

#[tokio::test]
async fn sends_community_to_tidegates_discussions() {
    // With the web app served, so the redirect is the server's, not the app's page.
    let build = Build::new();
    let app = build.app();
    for method in ["GET", "HEAD"] {
        let answer = send(&app, method, "/community", &[], "").await;
        assert_eq!(answer.status.as_u16(), 302, "{method}");
        assert_eq!(
            answer.header("location"),
            "https://github.com/attunehq/tidegate/discussions",
            "{method}"
        );
    }
}

#[tokio::test]
async fn sends_the_guides_old_addresses_on_to_attunes_site() {
    // With the web app served, so the redirects are the server's, not the app's page.
    let build = Build::new();
    let app = build.app();
    for (path, to) in [
        ("/guide", "https://attune.inc/tidegate/docs"),
        ("/guide/introduction", "https://attune.inc/tidegate/docs"),
        (
            "/guide/introduction.md",
            "https://attune.inc/tidegate/docs/_index.md",
        ),
        ("/guide/budgets", "https://attune.inc/tidegate/docs/budgets"),
        (
            "/guide/budgets.md",
            "https://attune.inc/tidegate/docs/budgets.md",
        ),
    ] {
        for method in ["GET", "HEAD"] {
            let answer = send(&app, method, path, &[], "").await;
            assert_eq!(answer.status.as_u16(), 301, "{method} {path}");
            assert_eq!(answer.header("location"), to, "{method} {path}");
        }
    }
    // Nothing else under `/guide` is a page, nor the web app's.
    for path in [
        "/guide/",
        "/guide/Budgets",
        "/guide/%62udgets",
        "/guide/a/b",
    ] {
        let answer = get(&app, path).await;
        answer.envelope(404, "NotFound");
        assert!(!answer.body.contains("<div id=\"root\"></div>"), "{path}");
    }
}

#[tokio::test]
async fn never_serves_a_file_outside_its_build() {
    let build = Build::new();
    let app = build.app();
    for path in [
        "/%2e%2e/secret.txt",
        "/..%2fsecret.txt",
        "/assets/..%2f..%2fsecret.txt",
        "/%2e%2e%2fsecret.txt",
        "/..%5csecret.txt",
        "/%2fsecret.txt",
        "/../secret.txt",
        "/..\\secret.txt",
    ] {
        let answer = get(&app, path).await;
        assert!(
            !answer.body.contains("the secret"),
            "{path} reached the secret"
        );
    }
}

#[test]
fn refuses_to_start_on_a_build_without_its_page() {
    let missing = Path::new("/nonexistent/tidegate-client");
    let error = WebApp::load(missing).unwrap_err();
    assert_eq!(
        error.to_string(),
        "could not read the web app's /nonexistent/tidegate-client/index.html"
    );
}
