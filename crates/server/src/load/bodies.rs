//! Reading requests' bodies, before their calls wait for a slot: each within its route's limit
//! and a deadline, and all of them within the memory a replica gives them.

use std::collections::HashMap;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::body::{Body, Bytes, HttpBody as _};
use axum::http::HeaderValue;
use axum::http::header::CONNECTION;
use axum::response::{IntoResponse as _, Response};
use tidegate_domain::errors::BadRequest;
use tidegate_domain::load::{BODIES_PER_CALLER, BODIES_PER_REPLICA, CallerKey, strangers_share};
use tokio::time::Instant;

use super::Refused;
use crate::http::error::Rejection;

/// The bytes of bodies a replica holds, by whose they are. They are counted as they arrive, not
/// as a request declares them, so a large declaration takes nothing from anyone.
#[derive(Debug, Default)]
pub(super) struct Bodies(Mutex<Held>);

#[derive(Debug, Default)]
struct Held {
    /// Every caller's.
    replica: usize,
    /// The strangers' among them.
    strangers: usize,
    /// Each caller's, while it has any.
    callers: HashMap<CallerKey, usize>,
}

/// Why a request's body wasn't read.
#[derive(Debug)]
pub(super) enum Unread {
    /// It is past its route's limit, by its declared length or once that much had come. 413.
    TooLarge,
    /// It hadn't all come by the deadline. 408.
    TooSlow,
    /// The replica has no memory for it, by its caller's share or by everyone's. 429 or 503.
    NoRoom(Refused),
    /// The connection failed, or what came wasn't a body. 400.
    Broken(axum::Error),
}

impl Unread {
    /// The refusal, which also closes the connection: the rest of the body may still be coming, and
    /// reading it to reach the next request would be the work this refuses.
    pub(super) fn into_response(self) -> Response {
        let mut response = match self {
            Self::TooLarge => Rejection::PayloadTooLarge.into_response(),
            Self::TooSlow => Rejection::RequestTimeout.into_response(),
            Self::NoRoom(refused) => refused.into_response(),
            Self::Broken(error) => Rejection::BadRequest(BadRequest::new(format!(
                "body: it could not be read: {error}"
            )))
            .into_response(),
        };
        response
            .headers_mut()
            .insert(CONNECTION, HeaderValue::from_static("close"));
        response
    }
}

/// One request's bytes among [`Bodies`], given back when it is dropped.
#[derive(Debug)]
pub(super) struct Holding {
    bodies: Arc<Bodies>,
    caller: CallerKey,
    bytes: usize,
}

impl Holding {
    /// Nothing yet, of `caller`'s.
    pub(super) fn new(bodies: &Arc<Bodies>, caller: CallerKey) -> Self {
        Self {
            bodies: Arc::clone(bodies),
            caller,
            bytes: 0,
        }
    }

    /// `body`, whole, counted here as it arrives, if it is within `limit` and has all come by
    /// `deadline`.
    pub(super) async fn read(
        &mut self,
        body: Body,
        limit: usize,
        deadline: Instant,
    ) -> Result<Bytes, Unread> {
        let declared = usize::try_from(body.size_hint().lower()).unwrap_or(usize::MAX);
        if declared > limit {
            return Err(Unread::TooLarge);
        }
        if body.is_end_stream() {
            return Ok(Bytes::new());
        }
        tokio::time::timeout_at(deadline, self.collect(body, declared, limit))
            .await
            .unwrap_or(Err(Unread::TooSlow))
    }

    async fn collect(
        &mut self,
        mut body: Body,
        declared: usize,
        limit: usize,
    ) -> Result<Bytes, Unread> {
        // Room for all of it at once, so that it isn't copied as it grows. The system finds memory
        // for it only as it is written.
        let mut read = Vec::with_capacity(declared);
        while let Some(frame) = poll_fn(|context| Pin::new(&mut body).poll_frame(context)).await {
            // Trailers, the other kind of frame, say nothing Tidegate reads.
            let Ok(data) = frame.map_err(Unread::Broken)?.into_data() else {
                continue;
            };
            if data.len() > limit - read.len() {
                return Err(Unread::TooLarge);
            }
            self.grow(data.len()).map_err(Unread::NoRoom)?;
            read.extend_from_slice(&data);
        }
        Ok(read.into())
    }

    /// Counts `more` bytes, if the caller, the strangers if it is one, and the replica have room.
    fn grow(&mut self, more: usize) -> Result<(), Refused> {
        /// How long a refused request waits to try again: most bodies are held for
        /// milliseconds.
        const RETRY_AFTER: u32 = 1;
        let mut held = self.bodies.held();
        let own = held.callers.get(&self.caller).copied().unwrap_or(0);
        if own + more > BODIES_PER_CALLER {
            return Err(Refused::Caller(RETRY_AFTER));
        }
        let stranger = self.caller.is_stranger();
        if held.replica + more > BODIES_PER_REPLICA
            || stranger && held.strangers + more > strangers_share(BODIES_PER_REPLICA)
        {
            return Err(Refused::Memory(RETRY_AFTER));
        }
        held.replica += more;
        if stranger {
            held.strangers += more;
        }
        held.callers.insert(self.caller.clone(), own + more);
        self.bytes += more;
        Ok(())
    }
}

impl Drop for Holding {
    fn drop(&mut self) {
        if self.bytes == 0 {
            return;
        }
        let mut held = self.bodies.held();
        held.replica = held.replica.saturating_sub(self.bytes);
        if self.caller.is_stranger() {
            held.strangers = held.strangers.saturating_sub(self.bytes);
        }
        if let Some(own) = held.callers.get_mut(&self.caller) {
            *own = own.saturating_sub(self.bytes);
            if *own == 0 {
                held.callers.remove(&self.caller);
            }
        }
    }
}

impl Bodies {
    fn held(&self) -> MutexGuard<'_, Held> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
