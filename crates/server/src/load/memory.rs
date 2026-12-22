//! Memory that a replica's calls share, which makes room for a newcomer by cutting off others
//! ([`Held::make_room`]). Requests' bodies ([`super::bodies`]) and unread answers
//! ([`super::answers`]) each have their own.

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::time::Instant;

use super::now;

/// So many bytes, and what holds them. Each [`Place`] has a `T`, dropped as soon as the place is
/// cut off.
#[derive(Debug)]
pub(super) struct Memory<T> {
    size: usize,
    /// How long a client leaves what waits for it before that says it may never take it.
    pause: Duration,
    held: Mutex<Held<T>>,
}

#[derive(Debug)]
struct Held<T> {
    /// The bytes held by what can't be cut off.
    kept: usize,
    /// The bytes held by `places`.
    waiting: usize,
    /// What can be cut off, the one that has waited longest at the front.
    places: BTreeMap<Since, Waiting<T>>,
    /// How many times one has joined `places`, which tells apart those that have waited as long.
    joined: u64,
    /// Whether a task is cutting off what has waited too long ([`Memory::cut_off_after`]).
    timed: bool,
}

/// What a place holds for a client, and what that says of when it is cut off.
pub(super) trait Holds {
    /// Whether the client has left some of it for a while and then come back for more.
    fn came_back(&self) -> bool {
        false
    }

    /// When the client last took any of what this waits behind, if it waits behind something.
    fn moved(&self) -> Option<Instant> {
        None
    }

    /// When the client began on the stretch it is taking now, if it takes this in stretches. How
    /// long ago that was compares clients by how fast they read, which the wait for one part
    /// doesn't: that says as much of the network.
    fn began(&self) -> Option<Instant> {
        None
    }
}

impl Holds for () {}

/// When something began to wait, and its number among those that have.
type Since = (Instant, u64);

#[derive(Debug)]
struct Waiting<T> {
    bytes: usize,
    holds: T,
    /// Dropped with this, which tells the place it was cut off ([`Place::poll_cut_off`]).
    _keep: oneshot::Sender<()>,
}

/// There is no room, even were everything that can be cut off gone; or the place was cut off.
#[derive(Clone, Copy, Debug)]
pub(super) struct NoRoom;

impl<T> Memory<T> {
    pub(super) fn new(size: usize, pause: Duration) -> Arc<Self> {
        Arc::new(Self {
            size,
            pause,
            held: Mutex::new(Held {
                kept: 0,
                waiting: 0,
                places: BTreeMap::new(),
                joined: 0,
                timed: false,
            }),
        })
    }

    /// Has each place cut off once it has waited `limit`, whether or not anything asks for what it
    /// holds, by a task that runs for as long as there are any.
    pub(super) fn cut_off_after(self: &Arc<Self>, limit: Duration)
    where
        T: Send + 'static,
    {
        if std::mem::replace(&mut self.held().timed, true) {
            return;
        }
        let memory = Arc::clone(self);
        tokio::spawn(async move {
            while let Some(next) = memory.cut_off_overdue(limit) {
                tokio::time::sleep_until(next).await;
            }
        });
    }

    /// Cuts off each place that has waited `limit`, and says when the next will have, if any is
    /// left.
    fn cut_off_overdue(&self, limit: Duration) -> Option<Instant> {
        let now = now();
        // Dropped once the lock is let go.
        let mut gone = Vec::new();
        let mut held = self.held();
        let mut next = None;
        while let Some((&longest, _)) = held.places.first_key_value() {
            let due = longest.0 + limit;
            if due > now {
                next = Some(due);
                break;
            }
            gone.extend(held.leave(longest));
        }
        held.timed = next.is_some();
        drop(held);
        next
    }

    fn held(&self) -> MutexGuard<'_, Held<T>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<T> Held<T> {
    fn join(&mut self, at: Instant, waiting: Waiting<T>) -> Since {
        self.joined += 1;
        let since = (at, self.joined);
        self.waiting += waiting.bytes;
        self.places.insert(since, waiting);
        since
    }

    fn leave(&mut self, since: Since) -> Option<Waiting<T>> {
        let left = self.places.remove(&since)?;
        self.waiting = self.waiting.saturating_sub(left.bytes);
        Some(left)
    }
}

impl<T: Holds> Held<T> {
    /// Takes out places until no more than `most` bytes wait, for the caller to drop once it has let
    /// the lock go. First go those whose client has left them for `pause`, with whatever they wait
    /// behind, and has never come back: it may never take them. Of these, the longest left goes
    /// first. Then go the rest, the one whose client began on its stretch longest ago first.
    fn make_room(&mut self, most: usize, pause: Duration) -> Vec<Waiting<T>> {
        let Self {
            waiting, places, ..
        } = self;
        let mut gone = Vec::new();
        if let Some(then) = now().checked_sub(pause) {
            let never_back = places.extract_if(..=(then, u64::MAX), |_, Waiting { holds, .. }| {
                !holds.came_back() && holds.moved().is_none_or(|moved| moved <= then)
            });
            take_out(never_back, waiting, most, &mut gone);
        }
        if *waiting > most {
            let mut rest: Vec<_> = places
                .iter()
                .map(|(&since, Waiting { holds, .. })| {
                    let began = holds.began().unwrap_or(since.0);
                    (holds.moved().max(Some(began)), since)
                })
                .collect();
            rest.sort_unstable();
            let rest = rest
                .into_iter()
                .filter_map(|(_, since)| places.remove_entry(&since));
            take_out(rest, waiting, most, &mut gone);
        }
        gone
    }
}

/// Moves what `next` takes out to `gone`, until no more than `most` bytes are `waiting`.
fn take_out<T>(
    mut next: impl Iterator<Item = (Since, Waiting<T>)>,
    waiting: &mut usize,
    most: usize,
    gone: &mut Vec<Waiting<T>>,
) {
    while *waiting > most
        && let Some((_, place)) = next.next()
    {
        *waiting = waiting.saturating_sub(place.bytes);
        gone.push(place);
    }
}

/// A place in the memory, which holds its bytes until it is dropped, kept, or cut off to make room.
#[derive(Debug)]
pub(super) struct Place<T> {
    memory: Arc<Memory<T>>,
    since: Since,
    cut_off: oneshot::Receiver<()>,
}

impl<T> Place<T> {
    /// A place that has waited since `at`, with `holds`, and as yet no bytes.
    pub(super) fn new(memory: &Arc<Memory<T>>, at: Instant, holds: T) -> Self {
        let (keep, cut_off) = oneshot::channel();
        let since = memory.held().join(
            at,
            Waiting {
                bytes: 0,
                holds,
                _keep: keep,
            },
        );
        Self {
            memory: Arc::clone(memory),
            since,
            cut_off,
        }
    }

    /// Ready once it is cut off.
    pub(super) fn poll_cut_off(&mut self, context: &mut Context<'_>) -> Poll<()> {
        // Nothing is ever sent: it ends when the other end is dropped.
        Pin::new(&mut self.cut_off).poll(context).map(|_ended| ())
    }

    /// Holds `bytes` in all, cutting off others until there is room, if there can be
    /// ([`Held::make_room`]). This may be one of them.
    pub(super) fn hold(&self, bytes: usize) -> Result<(), NoRoom>
    where
        T: Holds,
    {
        let Memory { size, pause, .. } = *self.memory;
        let mut held = self.memory.held();
        if held.kept + bytes > size {
            return Err(NoRoom);
        }
        let own = held.places.get_mut(&self.since);
        let before = std::mem::replace(&mut own.ok_or(NoRoom)?.bytes, bytes);
        held.waiting = held.waiting.saturating_sub(before) + bytes;
        let most = size - held.kept;
        let gone = held.make_room(most, pause);
        let stays = held.places.contains_key(&self.since);
        drop(held);
        drop(gone);
        if stays { Ok(()) } else { Err(NoRoom) }
    }

    /// Runs `with` on what it holds, unless it was cut off, after which it has waited since `at`.
    pub(super) fn renew<U>(&mut self, at: Instant, with: impl FnOnce(&mut T) -> U) -> Option<U> {
        let mut held = self.memory.held();
        let mut own = held.leave(self.since)?;
        let answer = with(&mut own.holds);
        self.since = held.join(at, own);
        Some(answer)
    }

    /// Keeps its bytes from being cut off, unless they were, until the [`Kept`] is dropped.
    pub(super) fn keep(self) -> Result<Kept<T>, NoRoom> {
        let mut held = self.memory.held();
        let own = held.leave(self.since).ok_or(NoRoom)?;
        held.kept += own.bytes;
        Ok(Kept {
            memory: Arc::clone(&self.memory),
            bytes: own.bytes,
        })
    }
}

impl<T> Drop for Place<T> {
    fn drop(&mut self) {
        let left = self.memory.held().leave(self.since);
        // After the lock is let go.
        drop(left);
    }
}

/// Memory that can't be cut off, given back when this is dropped.
#[derive(Debug)]
pub(super) struct Kept<T> {
    memory: Arc<Memory<T>>,
    bytes: usize,
}

impl<T> Drop for Kept<T> {
    fn drop(&mut self) {
        let mut held = self.memory.held();
        held.kept = held.kept.saturating_sub(self.bytes);
    }
}
