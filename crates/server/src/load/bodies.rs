//! Reading requests' bodies, before their calls wait for a slot: each within its route's limit
//! and a deadline, and all of them within the memory a replica gives them.
//!
//! A replica gives half of that memory to callers who have authenticated and half to strangers, so
//! neither can use up the other's. When a half is full, room is made by cutting off the body whose
//! request came first among those not being served yet: still arriving, or arrived and waiting for
//! a slot. Most requests get theirs in milliseconds, so what is cut off is a body whose client
//! stopped sending or sends slowly, or whose caller has many calls waiting. A request being served
//! keeps its body.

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
    /// The bytes of the bodies whose requests are being served, each until its is answered.
    served: usize,
    /// The bytes of `unserved`.
    unserved_bytes: usize,
    /// The bodies whose requests aren't served yet, the one that began first at the front.
    unserved: BTreeMap<Began, Cuttable>,
    /// How many bodies have joined `unserved`, which tells apart those that began together.
    joined: u64,
}

/// When a body's request arrived, and its number among those that have joined.
type Began = (Instant, u64);

/// A body whose request isn't served yet, as its half counts it.
#[derive(Debug)]
struct Cuttable {
    bytes: usize,
    /// Dropped with this, which cuts the body off ([`Unserved::cut_off`]).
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
    /// ([`SMALL_BODY`]), which may still be cut off until the request is served.
    pub(super) async fn read(
        &self,
        body: Body,
        stranger: bool,
        limit: usize,
        arrived: Instant,
    ) -> Result<(Bytes, Option<Unserved>), Unread> {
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
    ) -> Result<(Bytes, Option<Unserved>), Unread> {
        // Room for all of a small one. A larger one finds more as it comes, not by what it declares.
        let mut read = Vec::with_capacity(declared.min(SMALL_BODY));
        // None while it is small.
        let mut place: Option<Unserved> = None;
        loop {
            let next = poll_fn(|context| Pin::new(&mut body).poll_frame(context));
            let frame = match &mut place {
                None => next.await,
                Some(place) => tokio::select! {
                    biased;
                    () = place.cut_off() => return Err(Unread::NoRoom),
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
                place
                    .get_or_insert_with(|| Unserved::new(self, arrived))
                    .hold(bytes)?;
            }
            read.extend_from_slice(&data);
        }
        Ok((read.into(), place))
    }
}

/// The place of a body whose request isn't served yet, which holds what has come of it until it is
/// dropped, served, or cut off to make room for another.
#[derive(Debug)]
pub(super) struct Unserved {
    half: Arc<Half>,
    began: Began,
    kept: oneshot::Receiver<()>,
}

impl Unserved {
    /// The place of a body whose request arrived at `arrived`, holding nothing yet.
    fn new(half: &Arc<Half>, arrived: Instant) -> Self {
        let (keep, kept) = oneshot::channel();
        let mut held = half.held();
        held.joined += 1;
        let began = (arrived, held.joined);
        held.unserved.insert(
            began,
            Cuttable {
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

    /// Holds `bytes` in all, cutting off the bodies that began first until there is room, if there
    /// can be, beside those being served. This may be one of them.
    fn hold(&self, bytes: usize) -> Result<(), Unread> {
        let mut held = self.half.held();
        if held.served + bytes > self.half.size {
            return Err(Unread::NoRoom);
        }
        let own = held.unserved.get_mut(&self.began).ok_or(Unread::NoRoom)?;
        let before = std::mem::replace(&mut own.bytes, bytes);
        held.unserved_bytes = held.unserved_bytes.saturating_sub(before) + bytes;
        while held.served + held.unserved_bytes > self.half.size
            && let Some((began, cut)) = held.unserved.pop_first()
        {
            held.unserved_bytes = held.unserved_bytes.saturating_sub(cut.bytes);
            if began == self.began {
                return Err(Unread::NoRoom);
            }
        }
        Ok(())
    }

    /// Runs `admission`, which waits for its request's slots, and once it has them keeps the body
    /// until the request is answered; or stops waiting when the body is cut off.
    pub(super) async fn until_served<T>(
        mut self,
        admission: impl Future<Output = T>,
    ) -> Result<(T, Served), Unread> {
        let admitted = tokio::select! {
            biased;
            () = self.cut_off() => return Err(Unread::NoRoom),
            admitted = admission => admitted,
        };
        Ok((admitted, self.serve()?))
    }

    /// Counts it among the bodies being served, unless it has been cut off.
    fn serve(self) -> Result<Served, Unread> {
        let mut held = self.half.held();
        let own = held.unserved.remove(&self.began).ok_or(Unread::NoRoom)?;
        held.unserved_bytes = held.unserved_bytes.saturating_sub(own.bytes);
        held.served += own.bytes;
        Ok(Served {
            half: Arc::clone(&self.half),
            bytes: own.bytes,
        })
    }
}

impl Drop for Unserved {
    fn drop(&mut self) {
        let mut held = self.half.held();
        if let Some(own) = held.unserved.remove(&self.began) {
            held.unserved_bytes = held.unserved_bytes.saturating_sub(own.bytes);
        }
    }
}

/// The memory the body of a request being served holds, given back when this is dropped.
#[derive(Debug)]
pub(super) struct Served {
    half: Arc<Half>,
    bytes: usize,
}

impl Drop for Served {
    fn drop(&mut self) {
        let mut held = self.half.held();
        held.served = held.served.saturating_sub(self.bytes);
    }
}
