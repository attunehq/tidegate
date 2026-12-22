//! Tidegate's HTTP server: the tenant and account API, the MCP server, the OAuth authorization
//! server agents sign in through, people's Google and GitHub sign-in, the web app's files, and the
//! `tidegate` binary's commands.
//!
//! The server holds its capabilities in one [`AppState`]: the pool (through the store's
//! [`Tenants`] and [`Accounts`]), the clock, the log, the mailer, the identity provider, and an
//! HTTP client for it, with the sign-in policy. [`routes`] wires every route to its handler, and [`router`] serves
//! them; another binary adds its own through a [`deployment::Deployment`].

pub mod api;
pub mod cli;
pub mod config;
mod connection;
pub mod deployment;
pub mod github;
pub mod github_app;
pub mod google;
pub mod http;
pub mod load;
pub mod log;
pub mod mail;
pub mod mcp;
pub mod oauth;
pub mod outside;
pub mod printable;
pub mod retention;
pub mod shutdown;
pub mod sign_in;
pub mod slack;
pub mod system;
pub mod web;

use std::future::{Future, IntoFuture};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::routing::{get, post};
use axum::serve::ListenerExt as _;
use snafu::{ResultExt, Snafu};
use sqlx::PgPool;
use tidegate_domain::config::LoadConfig;
use tidegate_domain::github::GitHubProvider;
use tidegate_domain::github_app::GitHubApp;
use tidegate_domain::google::IdentityProvider;
use tidegate_domain::load::BODY_LIMIT;
use tidegate_domain::paths::ServerPath;
use tidegate_domain::policy::{Closed, SignInPolicy};
use tidegate_domain::site::Origin;
use tidegate_domain::slack::SlackApp;
use tidegate_store::accounts::Accounts;
use tidegate_store::admission::Admission;
use tidegate_store::clock::Clock;
use tidegate_store::ledger::reconcile_next;
use tidegate_store::migrations::{Migrations, TIDEGATE};
use tidegate_store::tenants::Tenants;
use tokio::net::TcpListener;
use tower_http::catch_panic::CatchPanicLayer;

use crate::connection::Connections;
use crate::deployment::{Routes, Task};
use crate::load::Gate;
use crate::log::{Log, duration_ms, fields};
use crate::mail::Mailer;
use crate::outside::Outside;
use crate::shutdown::{Draining, Stopping};
use crate::system::Readiness;
use crate::web::WebApp;

/// Everything a handler may use. Cheap to clone: axum clones it for each request.
#[derive(Clone, Debug)]
pub struct AppState {
    /// The pool, for readiness.
    pub pool: PgPool,
    /// `DATABASE_TIMEOUT_MS`: `/ready` bounds its whole check (acquiring a connection and the
    /// query) by it, rather than each part separately, which could take twice as long.
    pub database_timeout: Duration,
    /// The load gate in front of the pool, which every route that uses the database waits in
    /// ([`load`]).
    pub load: Gate,
    /// Every tenant's ledger behind its access rules, under the deployment's admission policy
    /// ([`deployment::Deployment::admission`]).
    pub tenants: Tenants,
    /// People, sessions, and agents' OAuth state.
    pub accounts: Accounts,
    /// The time.
    pub clock: Clock,
    /// Where people and agents reach Tidegate.
    pub origin: Origin,
    /// Google, or the dev stand-in for it.
    pub identity: Arc<IdentityProvider>,
    /// GitHub, or the dev stand-in for it, when signing in with GitHub is configured.
    pub github: Option<Arc<GitHubProvider>>,
    /// The deployment's GitHub App, which meters and enforces GitHub Actions minutes, when it
    /// is configured ([`github_app`]).
    pub github_app: Option<Arc<GitHubApp>>,
    /// Wakes this replica's GitHub App worker when its webhook made a job due.
    pub github_jobs: Arc<tokio::sync::Notify>,
    /// The way to the services Tidegate calls: the identity providers, GitHub's API, and Slack.
    pub http: Outside,
    /// Who may sign in, and how an added person joins the organization: [`Closed`], unless the
    /// deployment gives its own ([`deployment::Deployment::sign_in_policy`]).
    pub sign_in_policy: Arc<dyn SignInPolicy>,
    /// Whether the server is shutting down, so `/ready` turns away new traffic.
    pub draining: Draining,
    /// The replica's readiness checks, which every probe of `/ready` at once shares.
    pub readiness: Arc<Readiness>,
    /// The web app's build, if this server serves it.
    pub web: Option<Arc<WebApp>>,
    /// Where request and lifecycle lines go: stdout, unless a test reads them.
    pub log: Log,
    /// What mail is sent with, or `None` when the deployment configures no SMTP server: then no
    /// budget alert or invitation is mailed, and an organization can't set an alert address.
    pub mail: Option<Mailer>,
    /// The Slack app budget alerts and access changes are posted through, or `None` when the
    /// deployment configures none: then no channel can be added, and nothing is posted.
    pub slack: Option<Arc<SlackApp>>,
    /// The sequences of migrations whose versions `/ready` checks: Tidegate's, then the
    /// deployment's.
    pub migrations: Arc<[&'static Migrations]>,
}

impl AppState {
    /// The state for a server on `pool` (whose bound is `database_timeout`), reading `clock`,
    /// served at `origin`, signing people in with `identity` through `http` under the
    /// [`Closed`] policy, and serving `web` if given. Its load gate has the defaults for the
    /// pool's size ([`LoadConfig::for_pool`]).
    pub fn new(
        pool: PgPool,
        database_timeout: Duration,
        clock: Clock,
        origin: Origin,
        identity: IdentityProvider,
        http: Outside,
        web: Option<WebApp>,
    ) -> Self {
        let pool_size = pool.options().get_max_connections();
        Self {
            load: Gate::new(pool_size, &LoadConfig::for_pool(pool_size)),
            tenants: Tenants::new(pool.clone(), clock.clone()),
            accounts: Accounts::new(pool.clone(), clock.clone()),
            pool,
            database_timeout,
            clock,
            origin,
            identity: Arc::new(identity),
            github: None,
            github_app: None,
            github_jobs: Arc::new(tokio::sync::Notify::new()),
            http,
            sign_in_policy: Arc::new(Closed),
            draining: Draining::default(),
            readiness: Arc::default(),
            web: web.map(Arc::new),
            log: Log::stdout(),
            mail: None,
            slack: None,
            migrations: Arc::new([&TIDEGATE]),
        }
    }

    /// The same state, its load gate configured by `config`, for its pool's size.
    #[must_use]
    pub fn with_load(self, config: &LoadConfig) -> Self {
        Self {
            load: Gate::new(self.pool.options().get_max_connections(), config),
            ..self
        }
    }

    /// The same state, logging to `log`, as a test that reads the log builds it.
    #[must_use]
    pub fn with_log(self, log: Log) -> Self {
        Self { log, ..self }
    }

    /// The same state, sending mail with `mail`, or none.
    #[must_use]
    pub fn with_mail(self, mail: Option<Mailer>) -> Self {
        Self { mail, ..self }
    }

    /// The same state, posting budget alerts and access changes to Slack through `slack`, or
    /// not at all.
    #[must_use]
    pub fn with_slack(self, slack: Option<SlackApp>) -> Self {
        let origin = slack.as_ref().map(|_app| self.origin.clone());
        Self {
            slack: slack.map(Arc::new),
            tenants: self.tenants.posting_to_slack(origin),
            ..self
        }
    }

    /// The same state, signing people in with `github` too, when it is configured.
    #[must_use]
    pub fn with_github(self, github: Option<GitHubProvider>) -> Self {
        Self {
            github: github.map(Arc::new),
            ..self
        }
    }

    /// The same state, with the deployment's GitHub App, when it is configured.
    #[must_use]
    pub fn with_github_app(self, app: Option<GitHubApp>) -> Self {
        Self {
            github_app: app.map(Arc::new),
            ..self
        }
    }

    /// The same state, checking a deployment's own `migrations` after Tidegate's.
    #[must_use]
    pub fn with_migrations(self, migrations: &[&'static Migrations]) -> Self {
        let all: Vec<&'static Migrations> = std::iter::once(&TIDEGATE)
            .chain(migrations.iter().copied())
            .collect();
        Self {
            migrations: all.into(),
            ..self
        }
    }

    /// The same state, under a deployment's sign-in policy.
    #[must_use]
    pub fn with_sign_in_policy(self, sign_in_policy: Arc<dyn SignInPolicy>) -> Self {
        Self {
            sign_in_policy,
            ..self
        }
    }

    /// The same state, its tenants under a deployment's admission policy.
    #[must_use]
    pub fn with_admission(self, admission: Arc<dyn Admission>) -> Self {
        Self {
            tenants: self.tenants.with_admission(admission),
            ..self
        }
    }
}

/// Every route of the server's wired to its handler, with the addresses it keeps from the web
/// app: those its routes answer (the guide's old addresses among them: `/guide`, and everything
/// under `/guide/`, which its `{page}` route claims; and `/community`), and the namespaces `/tenants`, `/account/`,
/// `/auth/`, `/.well-known/`, and `/github/`, whose unknown addresses are 404s rather than pages.
///
/// `/oauth/authorize` is not one: it is the web app's consent page. Nor is `/`, which the web app
/// answers by sending a person on to their first page; a deployment may route it instead, as it
/// may any address the server leaves free ([`deployment::Additions::routes`]).
pub fn routes() -> Routes {
    // The REST API: liveness, the signed-in person's account and the consent page's API, and the
    // tenant API, each routed from the operation the OpenAPI document describes.
    system::documented_routes()
        // Readiness, and the OpenAPI document.
        .route("/ready", get(system::ready))
        .route("/openapi.json", get(system::openapi))
        // The guide's old addresses, from when the app drew it; it is on Attune's site now.
        .route("/guide", get(web::guide))
        .route("/guide/{page}", get(web::guide_page))
        // Tidegate's community, on GitHub: the stable address everything links to for help.
        .route("/community", get(web::community))
        // Signing people in with Google and GitHub, and finishing a link of GitHub.
        .route("/auth/sign-in", get(sign_in::start))
        .route("/auth/callback", get(sign_in::callback))
        .route("/auth/github/sign-in", get(sign_in::start_github))
        .route("/auth/github/callback", get(sign_in::callback_github))
        // Finishing an admin's adding a Slack channel to the organization's budget alerts.
        .route("/auth/slack/callback", get(slack::callback))
        // The OAuth authorization server agents sign in through, and the MCP server.
        .route(
            "/.well-known/oauth-authorization-server",
            get(oauth::authorization_server_metadata).options(oauth::preflight),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(oauth::protected_resource_metadata),
        )
        .route(
            "/oauth/register",
            post(oauth::register).options(oauth::preflight),
        )
        .route("/oauth/token", post(oauth::token).options(oauth::preflight))
        .route("/mcp", post(mcp::handle))
        // GitHub's deliveries to the GitHub App.
        .route("/github/webhook", post(github_app::webhook))
        // The namespaces beyond the routes.
        .claim(ServerPath::Exact("/tenants".to_owned()))
        .claim(ServerPath::Prefix("/tenants/".to_owned()))
        .claim(ServerPath::Prefix("/account/".to_owned()))
        .claim(ServerPath::Prefix("/auth/".to_owned()))
        .claim(ServerPath::Prefix("/.well-known/".to_owned()))
        .claim(ServerPath::Prefix("/github/".to_owned()))
}

/// The server's [`routes`], served over `state`: [`router_with`] adding nothing.
pub fn router(state: AppState) -> Router {
    router_with(state, Routes::new())
}

/// The server's [`routes`] and a deployment's `added` ones, served over `state`. Routing is
/// strict: paths are case-sensitive, with no trailing or doubled slashes. An unknown path is the
/// web app for GET and HEAD when it is served and no route claims the path, else 404 `NotFound`;
/// a known path with another method is 405 `MethodNotAllowed`, with `Allow`. Every request,
/// added routes' too, is logged, and answered with 500 if its handler panics. Every request to a
/// server route that uses the database waits its turn in the load gate first ([`load`]), as does
/// any added route that registers a lane ([`Routes::lane`]).
pub fn router_with(state: AppState, added: Routes) -> Router {
    let (routes, paths, lanes) = routes().merge(added).into_parts();
    let paths: Arc<[ServerPath]> = paths.into();
    let gate = if lanes.is_empty() {
        state.load.clone()
    } else {
        state.load.with_lanes(lanes)
    };
    let fallback =
        async move |State(state): State<AppState>, method: Method, uri: Uri, headers: HeaderMap| {
            web::fallback(&state, &paths, &method, &uri, &headers)
        };
    routes
        // Anything else. The 405 fallback must come after every route: it applies to the routes
        // already added.
        .fallback(fallback)
        .method_not_allowed_fallback(http::error::method_not_allowed)
        // Inside the panic handler, so a call that panics gives its slots back.
        .layer(axum::middleware::from_fn_with_state(gate, load::gate))
        // For the routes the gate lets pass: it reads the others' bodies itself, by its own limits.
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        // Inside the log, so a panic is answered with a 500 that the log records.
        .layer(CatchPanicLayer::custom(http::error::panicked))
        .layer(axum::middleware::from_fn_with_state(
            state.log.clone(),
            log::requests,
        ))
        .with_state(state)
}

/// Why the server couldn't serve, or stopped with a failure.
#[derive(Debug, Snafu)]
pub enum ServeError {
    /// The port couldn't be listened on.
    #[snafu(display("could not listen on port {port}"))]
    Bind {
        /// The port.
        port: u16,
        /// The failure.
        source: std::io::Error,
    },
    /// The listener's address couldn't be read.
    #[snafu(display("could not read the address the server listens on"))]
    LocalAddress {
        /// The failure.
        source: std::io::Error,
    },
    /// The HTTP server failed.
    #[snafu(display("the HTTP server failed"))]
    Server {
        /// The failure.
        source: std::io::Error,
    },
    /// The HTTP server's task stopped abnormally.
    #[snafu(display("the HTTP server's task stopped abnormally"))]
    ServerTask {
        /// The failure.
        source: tokio::task::JoinError,
    },
}

/// A listener on `port` on every interface: IPv6 and, through it, IPv4 where the system allows,
/// or IPv4 alone where it has no IPv6.
pub async fn bind(port: u16) -> Result<TcpListener, ServeError> {
    match TcpListener::bind((Ipv6Addr::UNSPECIFIED, port)).await {
        Ok(listener) => Ok(listener),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::Unsupported
            ) =>
        {
            TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
                .await
                .context(BindSnafu { port })
        }
        Err(error) => Err(error).context(BindSnafu { port }),
    }
}

/// Serves `app` (the [`router`] over `state`, perhaps with more routes) on `listener` until `stop`
/// finishes, with the reconciling job and `tasks` running beside it, then stops: it reports
/// itself not ready (`/ready` answers 503 `stopping`) and keeps serving for `stopping.drain`, so
/// the load balancer takes it out of rotation, and the job and the tasks see that it drains;
/// then it stops accepting connections, closes idle ones, and waits up to `stopping.timeout` for
/// requests in flight, and, within the same timeout, for the job's pass under way and the tasks
/// to finish; then it closes the pool. If requests, the pass, or a task are still going at the
/// timeout, it returns at once, leaving them and the pool to end with the process, so stopping
/// never takes longer than `stopping.drain` and `stopping.timeout` together. Each step is a
/// lifecycle line in the log.
///
/// Connections have no header-read timeout, on purpose: see DESIGN.md's deliberate absences.
pub async fn serve(
    listener: TcpListener,
    app: Router,
    state: &AppState,
    tasks: Vec<Task>,
    stopping: Stopping,
    stop: impl Future<Output = ()> + Send,
) -> Result<(), ServeError> {
    let port = listener.local_addr().context(LocalAddressSnafu)?.port();
    let (close, closed) = tokio::sync::oneshot::channel::<()>();
    let mut server = tokio::spawn(
        // With each connection's address, which the load gate tells callers without a token
        // apart by.
        axum::serve(
            Connections(listener).tap_io(|connection| match connection.set_nodelay() {
                Ok(()) | Err(_) => {}
            }),
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            // Either the sequence below says to close, or it is gone; both mean close.
            match closed.await {
                Ok(()) | Err(_) => {}
            }
        })
        .into_future(),
    );
    state.log.lifecycle(
        &format!("Tidegate is serving on port {port}"),
        fields([("port", port.into())]),
    );
    let running: Vec<_> = std::iter::once(Task::new(
        "the reconciling job's pass",
        reconcile(state.clone()),
    ))
    .chain(tasks)
    .map(|task| (task.name, tokio::spawn(task.work)))
    .collect();

    stop.await;
    state.draining.start();
    let drain_ms = duration_ms(stopping.drain);
    state.log.lifecycle(
        &format!("Stopping: draining for {drain_ms} ms"),
        fields([("drain_ms", drain_ms.into())]),
    );
    tokio::time::sleep(stopping.drain).await;

    state
        .log
        .lifecycle("Stopping: closing the HTTP server", serde_json::Map::new());
    // The server's future holds the receiver until it finishes, so this only fails if the server
    // already stopped, which awaiting it below reports.
    match close.send(()) {
        Ok(()) | Err(()) => {}
    }
    // Requests in flight, the job's pass, and the tasks share one timeout.
    let deadline = tokio::time::sleep(stopping.timeout).deadline();
    match tokio::time::timeout_at(deadline, &mut server).await {
        Ok(finished) => finished.context(ServerTaskSnafu)?.context(ServerSnafu)?,
        Err(_elapsed) => {
            server.abort();
            let timeout_ms = duration_ms(stopping.timeout);
            state.log.warning(
                &format!("Stopping: requests still open after {timeout_ms} ms were cut off"),
                fields([("timeout_ms", timeout_ms.into())]),
            );
            // Each connection runs in a task of its own, which aborting the server leaves
            // running until the process exits, as it does once this returns. Closing the pool
            // would wait for the connections those requests hold, for up to the database timeout
            // past the one just spent, so the pool is left to close with the process: Postgres
            // rolls back the transactions its closed connections leave open.
            state.log.lifecycle("Stopped", serde_json::Map::new());
            return Ok(());
        }
    }

    // The job stops claiming once the server drains; a pass under way finishes first, or is
    // cut off at the timeout, like a request, each of its statements having committed alone.
    // Each task stops the same way.
    let mut cut_off = false;
    for (name, mut task) in running {
        if tokio::time::timeout_at(deadline, &mut task).await.is_err() {
            task.abort();
            cut_off = true;
            let timeout_ms = duration_ms(stopping.timeout);
            state.log.warning(
                &format!("Stopping: {name} still going after {timeout_ms} ms was cut off"),
                fields([("timeout_ms", timeout_ms.into())]),
            );
        }
    }
    if cut_off {
        state.log.lifecycle("Stopped", serde_json::Map::new());
        return Ok(());
    }
    state.log.lifecycle(
        "Stopping: closing the database pool",
        serde_json::Map::new(),
    );
    // A connection still held by a request that was cut off is closed when that request's task
    // ends; the pool doesn't wait past the database's own bound for it.
    if tokio::time::timeout(state.database_timeout, state.pool.close())
        .await
        .is_err()
    {
        state.log.warning(
            "Stopping: the database pool did not close in time",
            serde_json::Map::new(),
        );
    }
    state.log.lifecycle("Stopped", serde_json::Map::new());
    Ok(())
}

/// How long the reconciling job waits between turns.
const RECONCILE_EVERY: Duration = Duration::from_secs(2);

/// The reconciling job: every [`RECONCILE_EVERY`], it claims a budget that needs a pass, if any
/// does, and passes over it, making its charges agree with its reservation lines (DESIGN.md,
/// "Concurrency"), until the server drains. A budget needs one once a change has marked it due
/// and the reservations in flight then have committed, or, as a daily audit, once a day has
/// passed since its last; a tick with neither reads one index and claims nothing. A pass that
/// fails is logged as an error, and its budget stays due, claimed again a minute later; nothing
/// else waits on it.
async fn reconcile(state: AppState) {
    while !state.draining.is_draining() {
        tokio::time::sleep(RECONCILE_EVERY).await;
        if state.draining.is_draining() {
            break;
        }
        match reconcile_next(&state.pool, &state.clock).await {
            Ok(None) => {}
            Ok(Some(turn)) => match turn.outcome {
                Ok(outcome) => {
                    if outcome.skipped > 0 {
                        state.log.warning(
                            "The reconciling job skipped lines it can't count",
                            fields([
                                ("tenant", turn.tenant.as_str().into()),
                                ("budget", turn.budget.as_str().into()),
                                ("skipped", outcome.skipped.into()),
                            ]),
                        );
                    }
                }
                Err(error) => state.log.error(
                    "The reconciling job's pass failed",
                    fields([
                        ("tenant", turn.tenant.as_str().into()),
                        ("budget", turn.budget.as_str().into()),
                        (
                            "error",
                            snafu::Report::from_error(&error).to_string().into(),
                        ),
                    ]),
                ),
            },
            Err(error) => state.log.error(
                "The reconciling job couldn't claim a budget",
                fields([(
                    "error",
                    snafu::Report::from_error(&error).to_string().into(),
                )]),
            ),
        }
    }
}
