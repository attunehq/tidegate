//! Reading requests' bodies, before their calls wait for a slot: each within its route's limit
//! and a deadline, and all of them within the memory a replica gives them.
//!
//! A replica gives half of that memory to callers who have authenticated and half to strangers, so
//! neither can use up the other's. When a half is full, room is made by cutting off the body that
//! has been arriving longest. A client that sends its body as fast as it can is done in
//! milliseconds, so what is cut off is a body whose client stopped sending, or sends slowly. A body
//! that has arrived whole is being served, and is never cut off.

use std::collections::BTreeMap;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::body::{Body, Bytes, HttpBody as _};
use axum::http::HeaderValue;
use axum::http::header::CONNECTION;
use axum::response::{IntoResponse as _, Response};
use tidegate_domain::errors::BadRequest;
use tidegate_domain::load::{BODIES_PER_REPLICA, BODY_DEADLINE, SMALL_BODY, strangers_share};
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::Refused;
use crate::http::error::Rejection;

/// The memory a replica gives request bodies.
#[derive(Debug)]
pub(super) struct Bodies {
    /// The callers' who have authenticated here.
    known: Arc<Half>,
    /// The strangers'.
    strangers: Arc<Half>,
}

/// Half of the memory, and what holds it. Bytes are counted as they arrive, not as a request
/// declares them, so a large declaration takes nothing from anyone.
#[derive(Debug)]
struct Half {
    size: usize,
    held: Mutex<Held>,
}

#[derive(Debug, Default)]
struct Held {
    /// The bytes of the bodies that have arrived whole, each until its request is answered.
    whole: usize,
    /// The bytes of the bodies still arriving.
    unfinished: usize,
    /// The bodies still arriving, the one that began first at the front.
    arriving: BTreeMap<Began, Unfinished>,
    /// How many bodies have joined `arriving`, which tells apart those that began together.
    joined: u64,
}

/// When a body's request arrived, and its number among those that have joined.
type Began = (Instant, u64);

/// A body still arriving, as its half counts it.
#[derive(Debug)]
struct Unfinished {
    bytes: usize,
    /// Dropped with this, which cuts the body off ([`Arriving::cut_off`]).
    _keep: oneshot::Sender<()>,
}

/// Why a request's body wasn't read.
#[derive(Debug)]
pub(super) enum Unread {
    /// It is past its route's limit, by its declared length or once that much had come. 413.
    TooLarge,
    /// It hadn't all come by the deadline. 408.
    TooSlow,
    /// The replica had no memory for it, or cut it off to make room for another. 503.
    NoRoom,
    /// The connection failed, or what came wasn't a body. 400.
    Broken(axum::Error),
}

impl Unread {
    /// The refusal, which also closes the connection: the rest of the body may still be coming, and
    /// reading it to reach the next request would be the work this refuses.
    pub(super) fn into_response(self) -> Response {
        /// How long a request refused for want of memory waits to try again, in seconds: most
        /// bodies are held for milliseconds.
        const RETRY_AFTER: u32 = 1;
        let mut response = match self {
            Self::TooLarge => Rejection::PayloadTooLarge.into_response(),
            Self::TooSlow => Rejection::RequestTimeout.into_response(),
            Self::NoRoom => Refused::Memory(RETRY_AFTER).into_response(),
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

impl Default for Bodies {
    fn default() -> Self {
        let strangers = strangers_share(BODIES_PER_REPLICA);
        Self {
            known: Half::new(BODIES_PER_REPLICA - strangers),
            strangers: Half::new(strangers),
        }
    }
}

impl Bodies {
    /// `body`, whole, if it is within `limit` and has all come within [`BODY_DEADLINE`] of
    /// `arrived`, when its request did; and its place in the memory, unless it is small
    /// ([`SMALL_BODY`]), to keep until the request is answered.
    pub(super) async fn read(
        &self,
        body: Body,
        stranger: bool,
        limit: usize,
        arrived: Instant,
    ) -> Result<(Bytes, Option<Whole>), Unread> {
        let declared = usize::try_from(body.size_hint().lower()).unwrap_or(usize::MAX);
        if declared > limit {
            return Err(Unread::TooLarge);
        }
        if body.is_end_stream() {
            return Ok((Bytes::new(), None));
        }
        let half = if stranger {
            &self.strangers
        } else {
            &self.known
        };
        let whole = half.collect(body, declared, limit, arrived);
        tokio::time::timeout_at(arrived + BODY_DEADLINE, whole)
            .await
            .unwrap_or(Err(Unread::TooSlow))
    }
}

impl Half {
    fn new(size: usize) -> Arc<Self> {
        Arc::new(Self {
            size,
            held: Mutex::default(),
        })
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn collect(
        self: &Arc<Self>,
        mut body: Body,
        declared: usize,
        limit: usize,
        arrived: Instant,
    ) -> Result<(Bytes, Option<Whole>), Unread> {
        // Room for all of a small one. A larger one finds more as it comes, not by what it declares.
        let mut read = Vec::with_capacity(declared.min(SMALL_BODY));
        // None while it is small.
        let mut arriving: Option<Arriving> = None;
        loop {
            let next = poll_fn(|context| Pin::new(&mut body).poll_frame(context));
            let frame = match &mut arriving {
                None => next.await,
                Some(arriving) => tokio::select! {
                    biased;
                    () = arriving.cut_off() => return Err(Unread::NoRoom),
                    frame = next => frame,
                },
            };
            let Some(frame) = frame else { break };
            // Trailers, the other kind of frame, say nothing Tidegate reads.
            let Ok(data) = frame.map_err(Unread::Broken)?.into_data() else {
                continue;
            };
            if data.len() > limit - read.len() {
                return Err(Unread::TooLarge);
            }
            let bytes = read.len() + data.len();
            if bytes > SMALL_BODY {
                arriving
                    .get_or_insert_with(|| Arriving::new(self, arrived))
                    .hold(bytes)?;
            }
            read.extend_from_slice(&data);
        }
        let whole = arriving.map(Arriving::finish).transpose()?;
        Ok((read.into(), whole))
    }
}

/// A body still arriving, which holds what has come of it until it is dropped, finished, or cut
/// off to make room for another.
#[derive(Debug)]
struct Arriving {
    half: Arc<Half>,
    began: Began,
    kept: oneshot::Receiver<()>,
}

impl Arriving {
    /// A body whose request arrived at `arrived`, holding nothing yet.
    fn new(half: &Arc<Half>, arrived: Instant) -> Self {
        let (keep, kept) = oneshot::channel();
        let mut held = half.held();
        held.joined += 1;
        let began = (arrived, held.joined);
        held.arriving.insert(
            began,
            Unfinished {
                bytes: 0,
                _keep: keep,
            },
        );
        drop(held);
        Self {
            half: Arc::clone(half),
            began,
            kept,
        }
    }

    /// Waits until it is cut off.
    async fn cut_off(&mut self) {
        // Nothing is ever sent: it ends when the other end is dropped.
        match (&mut self.kept).await {
            Ok(()) | Err(_) => {}
        }
    }

    /// Holds `bytes` in all, cutting off the bodies that have been arriving longest until there is
    /// room, if there can be, beside those that have arrived whole. This may be one of them.
    fn hold(&self, bytes: usize) -> Result<(), Unread> {
        let mut held = self.half.held();
        if held.whole + bytes > self.half.size {
            return Err(Unread::NoRoom);
        }
        let own = held.arriving.get_mut(&self.began).ok_or(Unread::NoRoom)?;
        let before = std::mem::replace(&mut own.bytes, bytes);
        held.unfinished = held.unfinished.saturating_sub(before) + bytes;
        while held.whole + held.unfinished > self.half.size
            && let Some((began, cut)) = held.arriving.pop_first()
        {
            held.unfinished = held.unfinished.saturating_sub(cut.bytes);
            if began == self.began {
                return Err(Unread::NoRoom);
            }
        }
        Ok(())
    }

    /// Counts it among the bodies that have arrived whole, unless it has been cut off.
    fn finish(self) -> Result<Whole, Unread> {
        let mut held = self.half.held();
        let own = held.arriving.remove(&self.began).ok_or(Unread::NoRoom)?;
        held.unfinished = held.unfinished.saturating_sub(own.bytes);
        held.whole += own.bytes;
        Ok(Whole {
            half: Arc::clone(&self.half),
            bytes: own.bytes,
        })
    }
}

impl Drop for Arriving {
    fn drop(&mut self) {
        let mut held = self.half.held();
        if let Some(own) = held.arriving.remove(&self.began) {
            held.unfinished = held.unfinished.saturating_sub(own.bytes);
        }
    }
}

/// The memory a body that has arrived whole holds, given back when this is dropped.
#[derive(Debug)]
pub(super) struct Whole {
    half: Arc<Half>,
    bytes: usize,
}

impl Drop for Whole {
    fn drop(&mut self) {
        let mut held = self.half.held();
        held.whole = held.whole.saturating_sub(self.bytes);
    }
}
