//! The clock: the store's one source of the time, so tests can set it.

use std::fmt;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use tidegate_domain::num::Timestamp;

/// What a clock does: say what time it is. Tests implement it to control time.
pub trait RawClock: Send + Sync + 'static {
    /// The time now.
    fn now(&self) -> Timestamp;
}

/// The clock capability: a cheap, shareable handle on a [`RawClock`].
#[derive(Clone)]
pub struct Clock(Arc<dyn RawClock>);

impl Clock {
    /// A clock that reads `raw`.
    pub fn new(raw: impl RawClock) -> Self {
        Self(Arc::new(raw))
    }

    /// The system's clock.
    pub fn system() -> Self {
        Self::new(SystemClock)
    }

    /// The time now.
    pub fn now(&self) -> Timestamp {
        self.0.now()
    }
}

impl fmt::Debug for Clock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Clock")
    }
}

/// The system's clock, in epoch milliseconds.
#[derive(Clone, Copy, Debug)]
pub struct SystemClock;

impl RawClock for SystemClock {
    #[expect(
        clippy::disallowed_methods,
        reason = "the system clock is where the time comes from"
    )]
    fn now(&self) -> Timestamp {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| {
                i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
            });
        // A clock set before 1970 reads as 1970, and one past the year 9999 as its end: neither
        // happens to a working server, and both keep every timestamp within the model's bounds.
        Timestamp::new(millis.clamp(0, Timestamp::LATEST.get())).unwrap_or(Timestamp::LATEST)
    }
}
