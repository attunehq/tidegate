//! The task that clears what signing in leaves behind: sessions, links, codes, and grants that have
//! run out, and the agents that have gone unused ([`tidegate_store::clearing`]). No request waits
//! for it, and every replica runs it, with no leader.

use std::time::Duration;

use tidegate_store::clearing::{Cleared, clear};

use crate::AppState;
use crate::log::fields;
use crate::mail::sleep_unless_draining;

/// How often each replica clears: often enough that few more agents than
/// [`tidegate_domain::credentials::MAX_UNUSED_CLIENTS`] gather between one clearing and the next.
pub const CLEAR_EVERY: Duration = Duration::from_mins(1);

/// Clears once, until nothing is left to clear or the server drains, and logs how much, if any.
pub async fn clear_once(state: &AppState) {
    let draining = || state.draining.is_draining();
    match clear(&state.pool, state.clock.now(), &draining).await {
        Ok(cleared) if cleared == Cleared::default() => {}
        Ok(cleared) => state.log.lifecycle(
            "Cleared expired sign-ins and unused agents",
            fields([
                ("sessions", cleared.sessions.into()),
                ("links", cleared.links.into()),
                ("codes", cleared.codes.into()),
                ("grants", cleared.grants.into()),
                ("clients", cleared.clients.into()),
            ]),
        ),
        Err(error) => state.log.error(
            "Clearing expired sign-ins failed",
            fields([(
                "error",
                snafu::Report::from_error(&error).to_string().into(),
            )]),
        ),
    }
}

/// The task `serve` runs on each replica: [`clear_once`] every [`CLEAR_EVERY`], until the server
/// drains.
pub async fn clearing_task(state: AppState) {
    while sleep_unless_draining(&state, CLEAR_EVERY).await {
        clear_once(&state).await;
    }
}
