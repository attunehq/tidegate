//! The tokens a replica has seen authenticate, which the gate tells callers apart by.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use tidegate_domain::load::{PROVEN_FOR, PROVEN_TOKENS};
use tokio::time::Instant;

/// The hashes of the last [`PROVEN_TOKENS`] tokens to authenticate on this replica, each with when
/// it last did, for [`PROVEN_FOR`]. It only says whose slots a call takes: every call's token is
/// still checked in the database.
#[derive(Debug, Default)]
pub(super) struct Proven(Mutex<HashMap<String, Instant>>);

impl Proven {
    /// Whether the token authenticated within [`PROVEN_FOR`] of `now`.
    pub(super) fn holds(&self, hash: &str, now: Instant) -> bool {
        self.tokens()
            .get(hash)
            .is_some_and(|at| now.saturating_duration_since(*at) < PROVEN_FOR)
    }

    /// The token authenticated at `now`.
    pub(super) fn add(&self, hash: &str, now: Instant) {
        let mut tokens = self.tokens();
        if let Some(at) = tokens.get_mut(hash) {
            *at = now;
            return;
        }
        // Only a token that wasn't known scans the rest, and only once the set is full: a few
        // microseconds, once a caller.
        if tokens.len() >= PROVEN_TOKENS
            && let Some(oldest) = tokens
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(hash, _)| hash.clone())
        {
            tokens.remove(&oldest);
        }
        tokens.insert(hash.to_owned(), now);
    }

    /// The token was refused: it no longer names a caller.
    pub(super) fn forget(&self, hash: &str) {
        self.tokens().remove(hash);
    }

    fn tokens(&self) -> MutexGuard<'_, HashMap<String, Instant>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
