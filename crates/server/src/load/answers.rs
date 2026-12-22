//! Sending answers. One may take many MB, and a client may read it slowly or never, so what a
//! replica holds of large ones is bounded apart from the calls that make them, which are over: none
//! keeps a slot while its client reads. What a connection has been given of its answer is its own, and
//! bounded there ([`crate::connection`]).
//!
//! When the memory is full, room is made by cutting off other answers, first those a client has left
//! for a while and never come back for ([`super::memory`] has the whole order). Such a client may
//! never read: what it took, its system took for it. All callers share the memory, strangers too:
//! only a call that has authenticated is ever given a large answer.
//!
//! Over HTTP/2, a connection carries many answers at once, and may be told to send none of one. The
//! server holds the part such an answer has been given for as long as the connection lasts, so there
//! each part is small, and an answer of any size is held here. There, too, an answer may wait behind
//! others that its client is busy reading, so a small one counts as left only once they all are
//! ([`Taken`]). A large one is judged by itself: it would hold much for a client that may never
//! take it.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use axum::body::{Body, Bytes, HttpBody as _};
use axum::http::HeaderValue;
use axum::http::header::CONTENT_LENGTH;
use axum::response::Response;
use futures_util::stream;
use snafu::Snafu;
use tidegate_domain::load::{
    ANSWER_BUFFERED, ANSWER_DEADLINE, ANSWER_PART, ANSWER_PAUSE, ANSWERS_PER_REPLICA, SMALL_ANSWER,
};
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::memory::{Holds, Memory, NoRoom, Place};
use super::now;
use crate::connection::{Link, Taken};
use crate::http::error::internal;

/// The memory a replica gives answers their clients have yet to read. Each place holds what is left
/// of its answer, so cutting one off frees that at once, whatever its connection is doing.
#[derive(Debug)]
pub(super) struct Answers(Arc<Memory<Rest>>);

/// What is left of an answer.
#[derive(Debug)]
struct Rest {
    bytes: Bytes,
    /// Whether its client has come back for more.
    came_back: bool,
    /// When its client began to take the current [`SMALL_ANSWER`] of it.
    began: Instant,
    /// Its connection's, if that carries others too and this is small.
    taken: Option<Taken>,
}

impl Holds for Rest {
    fn came_back(&self) -> bool {
        self.came_back
    }

    fn moved(&self) -> Option<Instant> {
        self.taken.as_ref().and_then(Taken::last)
    }

    fn began(&self) -> Option<Instant> {
        Some(self.began)
    }
}

impl Default for Answers {
    fn default() -> Self {
        Self(Memory::new(ANSWERS_PER_REPLICA, ANSWER_PAUSE))
    }
}

impl Answers {
    /// `response`, its body held here until its client has read it, or is cut off for not reading
    /// it. A body of unknown length is its connection's at once, since it is made only as it is
    /// read, and so is one of up to [`SMALL_ANSWER`] whose connection carries no others meanwhile.
    pub(super) async fn send(&self, response: Response, link: Option<Link>) -> Response {
        let (mut parts, body) = response.into_parts();
        let size = body
            .size_hint()
            .exact()
            .map(|bytes| usize::try_from(bytes).unwrap_or(usize::MAX));
        let taken = link.as_ref().and_then(Link::taken);
        let uncounted = if taken.is_some() { 0 } else { SMALL_ANSWER };
        let Some(size) = size.filter(|&size| size > uncounted) else {
            return Response::from_parts(parts, body);
        };
        if size > ANSWERS_PER_REPLICA {
            return internal(format!(
                "its answer takes {size} bytes, of at most {ANSWERS_PER_REPLICA} a replica holds"
            ));
        }
        let began = now();
        let rest = Rest {
            bytes: Bytes::new(),
            came_back: false,
            began,
            taken: taken.filter(|_| size <= SMALL_ANSWER),
        };
        let mut place = Place::new(&self.0, began, rest);
        // It has waited least, so it is the last to be cut off to make room for itself. If one that
        // came at the same moment cuts it off, its client is told as it reads it.
        match place.hold(size) {
            Ok(()) | Err(NoRoom) => {}
        }
        let whole = match axum::body::to_bytes(body, size).await {
            Ok(whole) => whole,
            Err(error) => return internal(format!("its answer could not be read: {error}")),
        };
        let _held = place.renew(now(), |rest| rest.bytes = whole);
        self.0.cut_off_after(ANSWER_DEADLINE);
        // The answer is incomplete unless all of this comes, which every client checks.
        parts
            .headers
            .insert(CONTENT_LENGTH, HeaderValue::from(size));
        let mut unread = Unread {
            place,
            size,
            given: 0,
            sending: None,
            link,
        };
        let sent = stream::poll_fn(move |context| unread.poll_part(context));
        Response::from_parts(parts, Body::from_stream(sent))
    }
}

/// Why an answer is cut off before its client has read it.
#[derive(Clone, Copy, Debug, Snafu)]
#[snafu(display("the client didn't read its answer in time"))]
struct NotRead;

/// An answer its client has yet to read.
#[derive(Debug)]
struct Unread {
    place: Place<Rest>,
    /// How long it is.
    size: usize,
    /// How much of it its connection has been given.
    given: usize,
    /// When its connection was given the last part, and what is over once the system has taken it.
    sending: Option<(Instant, oneshot::Receiver<()>)>,
    /// Its connection's, if it came over one.
    link: Option<Link>,
}

impl Unread {
    /// The answer's next part, once the system has taken the one before it, so that the server never
    /// holds more of an answer for its connection than that. A failure closes the connection.
    fn poll_part(&mut self, context: &mut Context<'_>) -> Poll<Option<Result<Bytes, NotRead>>> {
        if self.given == self.size {
            return Poll::Ready(None);
        }
        if self.place.poll_cut_off(context).is_ready() {
            return self.not_read();
        }
        let now = now();
        let mut came_back = false;
        if let Some((given, sending)) = &mut self.sending {
            // Nothing is ever sent on it: it ends when the part is dropped.
            let _ended = ready!(Pin::new(sending).poll(context));
            came_back = now.saturating_duration_since(*given) >= ANSWER_PAUSE
                || self.given >= ANSWER_BUFFERED;
        }
        let begins = self.given.is_multiple_of(SMALL_ANSWER);
        let taken = self.place.renew(now, |rest| {
            rest.came_back |= came_back;
            if begins {
                rest.began = now;
            }
            rest.bytes.split_to(rest.bytes.len().min(ANSWER_PART))
        });
        let Some(part) = taken else {
            return self.not_read();
        };
        self.given += part.len();
        let (sent, sending) = oneshot::channel();
        self.sending = Some((now, sending));
        let part = Part {
            bytes: part.to_vec(),
            taken: self.link.as_ref().and_then(Link::taken),
            _sent: sent,
        };
        Poll::Ready(Some(Ok(Bytes::from_owner(part))))
    }

    /// Gives up the rest of the answer, and what its connection holds of it.
    fn not_read<T>(&mut self) -> Poll<Option<Result<T, NotRead>>> {
        if let Some(Link::Alone(reset)) = &self.link {
            reset.on_close();
        }
        self.given = self.size;
        Poll::Ready(Some(Err(NotRead)))
    }
}

/// A part of an answer, dropped once the system has taken it: a copy, so that it doesn't keep
/// the rest of an answer that has been cut off.
struct Part {
    bytes: Vec<u8>,
    /// Its connection's, if that carries others too.
    taken: Option<Taken>,
    _sent: oneshot::Sender<()>,
}

impl AsRef<[u8]> for Part {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        if let Some(taken) = &self.taken {
            taken.set(now());
        }
    }
}
