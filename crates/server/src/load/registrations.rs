//! How often agents register with a replica, which the server bounds by rate as well as by how many
//! are in flight: anyone may register one, and each leaves a row behind (DESIGN.md, "Agents").

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tidegate_domain::load::{CallerKey, REGISTRATIONS_PER_ADDRESS, REGISTRATIONS_PER_REPLICA};
use tokio::time::Instant;

/// The replica's buckets of registrations.
#[derive(Debug, Default)]
pub(super) struct Registrations(Mutex<Buckets>);

/// Each bucket, as when it will be full again. One that is full is the same as none.
#[derive(Debug, Default)]
struct Buckets {
    replica: Option<Instant>,
    addresses: HashMap<CallerKey, Instant>,
}

impl Registrations {
    /// How many addresses have a bucket.
    pub(super) fn addresses(&self) -> usize {
        let buckets = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        buckets.addresses.len()
    }

    /// Counts a registration from `address` at `now`, or the seconds to wait before trying again,
    /// counting nothing, when its address's bucket or the replica's is empty.
    pub(super) fn take(&self, address: &CallerKey, now: Instant) -> Result<(), u32> {
        let mut buckets = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let full_in = |full_at: Option<&Instant>| {
            full_at.map_or(Duration::ZERO, |at| at.saturating_duration_since(now))
        };
        let address_full_in =
            REGISTRATIONS_PER_ADDRESS.take(full_in(buckets.addresses.get(address)))?;
        let replica_full_in = REGISTRATIONS_PER_REPLICA.take(full_in(buckets.replica.as_ref()))?;
        // Each registration counted keeps its address here a second longer, and the replica counts
        // 20 a second, so once the full ones are forgotten there are never more than a few hundred.
        buckets.addresses.retain(|_, full_at| *full_at > now);
        buckets
            .addresses
            .insert(address.clone(), now + address_full_in);
        buckets.replica = Some(now + replica_full_in);
        Ok(())
    }
}
