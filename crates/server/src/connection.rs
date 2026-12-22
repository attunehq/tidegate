//! Clients' connections, each read and written a little at a time, so that what a replica holds of
//! its requests and answers is close to what the load gate counts (DESIGN.md, "Load").
//!
//! hyper reads a connection into a buffer it doubles whenever a read fills it, to 400 KB, and
//! doesn't let that be set through axum. Those buffers would together take several times the memory the
//! bodies themselves are allowed.
//!
//! Linux holds what a connection has been given and its client has yet to take, in memory that
//! counts toward the container's, and keeps it even once the connection is closed. So a connection
//! is given little at a time, whatever its client asked for, and dropped once its client takes nothing
//! for [`tidegate_domain::load::ANSWER_DEADLINE`]. One whose answer is cut off is reset ([`Reset`]),
//! which gives back what Linux holds for it at once. An answer an HTTP/2 client has no room for
//! never gets this far: it is the load gate's to cut off.

use std::io::{self, IoSlice};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use axum::extract::Request;
use axum::extract::connect_info::{ConnectInfo, Connected};
use axum::http::Version;
use axum::serve::{IncomingStream, Listener};
#[cfg(target_os = "linux")]
use tidegate_domain::load::ANSWER_DEADLINE;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, ReadBuf, Take};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;

/// The most bytes read from a connection at once: hyper's first buffer's size, which it then
/// doubles once and no more.
const READ_AT_ONCE: u64 = 8 * 1024;

/// Once Linux has this many bytes of an answer it has yet to send, it takes no more of it. It doesn't
/// slow a client that reads: what has been sent and has yet to arrive isn't counted.
#[cfg(target_os = "linux")]
const UNSENT: u32 = 16 * 1024;

/// A listener whose connections are [`Connection`]s.
#[derive(Debug)]
pub(crate) struct Connections(pub(crate) TcpListener);

impl Listener for Connections {
    type Io = Connection;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Connection, SocketAddr) {
        let (stream, address) = Listener::accept(&mut self.0).await;
        // A connection whose options can't be set serves its client no worse.
        match set_options(&stream) {
            Ok(()) | Err(_) => {}
        }
        let connection = Connection {
            stream: stream.take(READ_AT_ONCE),
            reset: Reset::default(),
        };
        (connection, address)
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.0.local_addr()
    }
}

/// Has the system send what is written to `stream` at once, rather than wait to fill a packet, and,
/// on Linux, take little more than [`UNSENT`] before it has, and drop the connection once its client
/// has taken none of what is left for [`tidegate_domain::load::ANSWER_DEADLINE`], even if the server
/// has closed it.
fn set_options(stream: &TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)?;
    #[cfg(target_os = "linux")]
    {
        let socket = socket2::SockRef::from(stream);
        socket.set_tcp_notsent_lowat(UNSENT)?;
        socket.set_tcp_user_timeout(Some(ANSWER_DEADLINE))?;
    }
    Ok(())
}

/// Has a connection reset as it closes, on Linux: what the system holds for it is dropped at once,
/// rather than kept for a client that isn't reading.
#[derive(Clone, Debug, Default)]
pub(crate) struct Reset(Arc<AtomicBool>);

impl Reset {
    /// Has the connection reset once it closes.
    pub(crate) fn on_close(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// When a client last took a part of any answer from a connection that carries many at once. It takes
/// one at a time, so an answer may wait for the others although the client reads.
#[derive(Clone, Debug, Default)]
pub(crate) struct Taken(Arc<Mutex<Option<Instant>>>);

impl Taken {
    pub(crate) fn last(&self) -> Option<Instant> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn set(&self, at: Instant) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(at);
    }
}

/// What the load gate is told of the connection an answer goes to.
#[derive(Clone, Debug)]
pub(crate) enum Link {
    /// It carries one answer at a time.
    Alone(Reset),
    /// It carries many at once, as HTTP/2 does, and goes on when one fails.
    Shared(Taken),
}

impl Link {
    pub(crate) fn taken(&self) -> Option<Taken> {
        match self {
            Self::Alone(_) => None,
            Self::Shared(taken) => Some(taken.clone()),
        }
    }
}

/// What a connection's requests are told of it.
#[derive(Clone, Debug)]
pub(crate) struct Client {
    address: SocketAddr,
    reset: Reset,
    taken: Taken,
}

impl Connected<IncomingStream<'_, Connections>> for Client {
    fn connect_info(stream: IncomingStream<'_, Connections>) -> Self {
        Self {
            address: *stream.remote_addr(),
            reset: stream.io().reset.clone(),
            taken: Taken::default(),
        }
    }
}

/// `request`, with its client's address, as handlers expect it, and its connection's [`Link`].
pub(crate) async fn introduce(
    ConnectInfo(client): ConnectInfo<Client>,
    mut request: Request,
) -> Request {
    let link = if request.version() >= Version::HTTP_2 {
        Link::Shared(client.taken)
    } else {
        Link::Alone(client.reset)
    };
    let extensions = request.extensions_mut();
    extensions.insert(ConnectInfo(client.address));
    extensions.insert(link);
    request
}

/// A client's connection, which gives a read at most [`READ_AT_ONCE`] bytes.
#[derive(Debug)]
pub(crate) struct Connection {
    stream: Take<TcpStream>,
    reset: Reset,
}

impl Connection {
    fn stream(self: Pin<&mut Self>) -> Pin<&mut TcpStream> {
        Pin::new(self.get_mut().stream.get_mut())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // Only on Linux, whose memory it is for: macOS now and then loses a reset, and leaves the
        // client waiting.
        if cfg!(target_os = "linux") && self.reset.0.load(Ordering::Relaxed) {
            // If it can't be, it is closed as any other is.
            match self.stream.get_ref().set_zero_linger() {
                Ok(()) | Err(_) => {}
            }
        }
    }
}

impl AsyncRead for Connection {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.stream.set_limit(READ_AT_ONCE);
        Pin::new(&mut self.stream).poll_read(context, buffer)
    }
}

impl AsyncWrite for Connection {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.stream().poll_write(context, bytes)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        parts: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.stream().poll_write_vectored(context, parts)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.get_ref().is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.stream().poll_flush(context)
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.stream().poll_shutdown(context)
    }
}
