//! What a deployment adds to the server, when another binary runs it: routes of its own, under
//! addresses the server then keeps from the web app; tasks that run beside `serve` and stop with
//! it; migrations of its own, which `migrate` applies after Tidegate's and `serve` and `/ready`
//! check as they check Tidegate's; commands of its own; its sign-in policy; its admission policy;
//! and what each organization keeps of its spend.
//!
//! The binary is [`crate::cli::main`] with a [`Deployment`]. The `tidegate` binary's deployment
//! adds nothing (`()`); another binary implements the trait for a value holding what it needs,
//! such as configuration it read itself, and calls the same function.

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use axum::Router;
use axum::routing::MethodRouter;
use tidegate_domain::paths::{ServerPath, is_server_path};
use tidegate_domain::policy::{Closed, SignInPolicy};
use tidegate_store::admission::{Admission, AdmitAll};
/// A future a deployment hands the server, which runs it; and a failure of a deployment's own,
/// which the server reports as it reports its own: in a command, on stderr, with its causes,
/// before exiting 1; in a call, as a 500, with its causes in the request's log line.
pub use tidegate_store::admission::{BoxError, BoxFuture};
use tidegate_store::migrations::Migrations;

use crate::AppState;
pub use crate::load::RouteLane;
use crate::retention::{OwnSetting, RetentionPolicy};

/// What a deployment adds to the server. Every method adds nothing unless the deployment says
/// otherwise, so `()` is the server alone.
pub trait Deployment: Send + Sync {
    /// Its own sequences of migrations, each in its own table and Postgres schema, which
    /// `migrate` applies after Tidegate's, in order, and whose versions `serve` and `/ready`
    /// check as they check Tidegate's.
    fn migrations(&self) -> Vec<&'static Migrations> {
        Vec::new()
    }

    /// The usage of its own commands, which `help` prints after the server's, in the same
    /// layout.
    fn usage(&self) -> &'static str {
        ""
    }

    /// Its own command, when `arguments` (after the program's name) name one: the future that
    /// runs it. It sees the arguments before the server does, so a deployment may replace one of
    /// the server's commands, as it may add its own: one that must also delete the deployment's
    /// own rows, refuse by its own rule, or read its input elsewhere. `None` hands the arguments
    /// to the server's commands; if they name none either, the binary prints the usage and exits
    /// 2. A deployment that replaces a command should say so in its usage.
    fn command<'a>(
        &'a self,
        _arguments: &'a [String],
    ) -> Option<BoxFuture<'a, Result<(), BoxError>>> {
        None
    }

    /// Its sign-in policy, which `serve` holds in its state: who may sign in, and how an added
    /// person joins an organization. [`Closed`] unless it says otherwise.
    fn sign_in_policy(&self) -> Arc<dyn SignInPolicy> {
        Arc::new(Closed)
    }

    /// Its admission policy, which every call to a tenant asks after finding its caller: who
    /// that isn't a member stands in, whether each call is admitted, and what follows admitting
    /// a person standing in ([`tidegate_store::admission`]). [`AdmitAll`] unless it says
    /// otherwise.
    fn admission(&self) -> Arc<dyn Admission> {
        Arc::new(AdmitAll)
    }

    /// What it adds to `serve`, made from the server's state once `serve` has checked the
    /// schemas and before it listens: its routes and its tasks. A failure here stops `serve`, as
    /// a variable missing from the environment does, so a deployment reads and checks its own
    /// configuration here.
    fn serve<'a>(&'a self, _state: &'a AppState) -> BoxFuture<'a, Result<Additions, BoxError>> {
        Box::pin(async { Ok(Additions::default()) })
    }

    /// What each organization keeps of its spend, which the retention purge asks of every
    /// organization each time it runs, in `serve` and in `purge-spend`. Unless the deployment says
    /// otherwise, each keeps what its own setting says, which is forever until the operator's
    /// `set-retention` sets a number of days.
    fn retention(&self) -> Arc<dyn RetentionPolicy> {
        Arc::new(OwnSetting)
    }
}

/// The server alone.
impl Deployment for () {}

/// What a deployment adds to a server that serves.
#[derive(Debug, Default)]
pub struct Additions {
    /// Its routes, beside the server's, at addresses the server leaves free: `/`, for one, is the
    /// web app's until a deployment routes it, when its route answers there and the web app no
    /// longer does.
    pub routes: Routes,
    /// Its tasks, run beside the reconciling job.
    pub tasks: Vec<Task>,
}

/// Work that runs while the server serves, as the reconciling job does. It must finish once the
/// server drains ([`AppState::draining`]): the server waits for it, with the requests in flight
/// and within the same timeout, before it closes the pool, and cuts it off at that timeout.
pub struct Task {
    /// How the log names it when it is cut off, such as `the reconciling job's pass`.
    pub name: &'static str,
    /// The work.
    pub work: BoxFuture<'static, ()>,
}

impl Task {
    /// The task `name`, doing `work`.
    pub fn new(name: &'static str, work: impl Future<Output = ()> + Send + 'static) -> Self {
        Self {
            name,
            work: Box::pin(work),
        }
    }
}

impl fmt::Debug for Task {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Task")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Routes, with the addresses they keep from the web app. Each route claims the addresses it
/// answers ([`ServerPath::of_route`]), and [`Routes::claim`] keeps a namespace beyond them, so
/// an unknown address in it is a 404 rather than the web app's page.
///
/// A route's handlers take the server's state, [`AppState`]. A deployment whose handlers take
/// state of its own gives its router that state first (`Router::with_state`, which turns it
/// into a router over any state) and adds it with [`Routes::merge_router`].
///
/// Added routes pass the load gate untouched unless they register a lane ([`Routes::lane`]), so a
/// route that uses the database should: it then waits for its caller's and the replica's slots as
/// the server's own routes do, and its body is read within a deadline and the replica's memory for
/// them, up to 128 KiB unless its lane says otherwise ([`RouteLane::body_limit`]). An ungated
/// route's body is limited to 128 KiB too, but by nothing else.
///
/// A handler reaches other services through [`AppState::http`], so that it gives its slot to
/// another call while it waits for one. A handler that has a tenant check an API key says what came
/// of it with [`crate::load::token_proven`] or [`crate::load::token_refused`], so that the key
/// names its caller to the gate; [`crate::http::extract::Credential`] does so for a session.
#[derive(Debug, Default)]
pub struct Routes {
    router: Router<AppState>,
    paths: Vec<ServerPath>,
    lanes: Vec<RouteLane>,
}

impl Routes {
    /// No routes.
    pub fn new() -> Self {
        Self::default()
    }

    /// These routes, with `route` at `path` (in axum's syntax), which claims what
    /// [`ServerPath::of_route`] says. A path and method another route already answers, the
    /// server's or the deployment's, panics, as axum refuses it; `serve` builds its router before
    /// it listens, so that stops it as it starts.
    #[must_use]
    pub fn route(self, path: &str, route: MethodRouter<AppState>) -> Self {
        Self {
            router: self.router.route(path, route),
            paths: with(self.paths, ServerPath::of_route(path)),
            lanes: self.lanes,
        }
    }

    /// These routes, with every route of `router`, which claims `paths`: every address its
    /// routes answer, since an axum router can't list them.
    #[must_use]
    pub fn merge_router(self, router: Router<AppState>, paths: Vec<ServerPath>) -> Self {
        Self {
            router: self.router.merge(router),
            paths: self.paths.into_iter().chain(paths).collect(),
            lanes: self.lanes,
        }
    }

    /// These routes and `other`'s together, with both's claims and load-gate lanes.
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        Self {
            router: self.router.merge(other.router),
            paths: self.paths.into_iter().chain(other.paths).collect(),
            lanes: self.lanes.into_iter().chain(other.lanes).collect(),
        }
    }

    /// These routes, also claiming `path` though no route answers it.
    #[must_use]
    pub fn claim(self, path: ServerPath) -> Self {
        Self {
            paths: with(self.paths, path),
            ..self
        }
    }

    /// These routes, also holding requests matching `rule` in the load gate.
    #[must_use]
    pub fn lane(mut self, rule: RouteLane) -> Self {
        self.lanes.push(rule);
        self
    }

    /// What these routes claim.
    pub fn paths(&self) -> &[ServerPath] {
        &self.paths
    }

    /// What load-gate lanes these routes register.
    pub fn lanes(&self) -> &[RouteLane] {
        &self.lanes
    }

    /// Whether these routes claim `path`, a WHATWG-normalized, still percent-encoded pathname:
    /// [`is_server_path`] over their claims.
    pub fn is_server_path(&self, path: &str) -> bool {
        is_server_path(&self.paths, path)
    }

    /// The router, what it claims, and the load-gate lanes it registers.
    pub(crate) fn into_parts(self) -> (Router<AppState>, Vec<ServerPath>, Vec<RouteLane>) {
        (self.router, self.paths, self.lanes)
    }
}

/// `paths` with `path` after them.
fn with(mut paths: Vec<ServerPath>, path: ServerPath) -> Vec<ServerPath> {
    paths.push(path);
    paths
}
