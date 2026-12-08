//! Graceful shutdown: on SIGTERM or SIGINT the server reports not ready for
//! `SHUTDOWN_DRAIN_MS` so the load balancer stops sending traffic, then stops accepting and lets
//! open requests finish for up to `SHUTDOWN_TIMEOUT_MS`, then closes the pool.
//!
//! [`crate::serve`] runs the sequence; this module holds its parts.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::signal::unix::{SignalKind, signal};

/// Whether the server is draining. Shared by the shutdown sequence, which sets it, and `/ready`,
/// which reads it.
#[derive(Clone, Debug, Default)]
pub struct Draining(Arc<AtomicBool>);

impl Draining {
    /// Starts draining.
    pub fn start(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Whether the server is draining.
    pub fn is_draining(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// How the server stops once asked to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stopping {
    /// How long it keeps serving, reporting itself not ready, before it stops accepting
    /// (`SHUTDOWN_DRAIN_MS`).
    pub drain: Duration,
    /// How long it then waits for requests in flight (`SHUTDOWN_TIMEOUT_MS`).
    pub timeout: Duration,
}

/// A future that finishes on the first SIGTERM or SIGINT. The handlers are installed here, before
/// it is awaited, and [`crate::cli::Server::start`] takes the future, so a signal that arrives
/// while the server starts is not missed (and doesn't kill the process as the default action
/// would).
pub fn signals() -> std::io::Result<impl Future<Output = ()> + Send + 'static> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    })
}
