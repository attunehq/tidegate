//! Logs: JSON lines on stdout, one per request and one per lifecycle step. A
//! request's line has its method, path (never its query string, which may hold codes), status,
//! `duration_ms`, and, for a 5xx, the error's cause. Errors are logged once, here. The one
//! exception to stdout is `create-organization`, whose stdout is the new organization's id alone,
//! so its line goes to stderr.
//!
//! A handler that fails hands its cause to the log by inserting an [`ErrorCause`] into the
//! response's extensions; [`requests`] reads it. Every failing response carries its cause this
//! way, whether it comes from an [`ApiError`](crate::http::error::ApiError), the sign-in pages,
//! or the MCP endpoint, so no handler logs on its own.
//!
//! Every line is one object whose first keys are `timestamp` (ISO 8601 in UTC, to the
//! millisecond), `level` (`INFO`, `WARN`, or `ERROR`), and `message`:
//!
//! ```text
//! {"timestamp":"2026-12-02T21:01:23.110Z","level":"INFO","message":"request","method":"GET","path":"/budgets","status":200,"duration_ms":3}
//! {"timestamp":"2026-12-02T21:01:24.000Z","level":"ERROR","message":"request","method":"POST","path":"/tenants/org_a/reservations","status":500,"duration_ms":5002,"cause":"…"}
//! {"timestamp":"2026-12-02T21:01:25.000Z","level":"INFO","message":"Tidegate is serving on port 8080","port":8080}
//! ```
//!
//! Successful liveness and readiness probes log nothing: the kubelet and the load balancer ask
//! several times a second between them, so their lines would be most of the log and say nothing.
//! A probe that fails is logged, as the record of when and why a replica left service.

use std::fmt;
use std::io::Write as _;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use serde::Serialize;
use tidegate_store::clock::Clock;

/// What made a response fail, for the request's log line. Never sent to the client.
#[derive(Clone, Debug)]
pub struct ErrorCause(pub String);

impl ErrorCause {
    /// The cause of `error`: its message and each of its sources', joined by `: `, on one line.
    /// A source whose message the cause already ends with is left out: many errors, sqlx's among
    /// them, end their own message with their source's, which would otherwise be said twice.
    pub fn of(error: &(dyn std::error::Error + 'static)) -> Self {
        let mut cause = error.to_string();
        let mut source = error.source();
        while let Some(next) = source {
            let message = next.to_string();
            if !cause.ends_with(&message) {
                cause.push_str(": ");
                cause.push_str(&message);
            }
            source = next.source();
        }
        Self(cause)
    }
}

/// How much a line matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Level {
    /// The server working as it should.
    Info,
    /// Something an operator may want to look at, which the server carried on through.
    Warn,
    /// A request the server failed.
    Error,
}

/// Where log lines go: each call is one whole line, without its newline. Tests implement it to
/// read what the server logged.
pub trait RawLog: Send + Sync + 'static {
    /// Writes one line.
    fn write(&self, line: &str);
}

/// The log capability: a cheap, shareable handle on a [`RawLog`], with the clock its lines are
/// stamped by.
#[derive(Clone)]
pub struct Log {
    sink: Arc<dyn RawLog>,
    clock: Clock,
}

impl fmt::Debug for Log {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Log")
    }
}

impl Log {
    /// A log that writes to `sink`, stamping lines with `clock`.
    pub fn new(sink: impl RawLog, clock: Clock) -> Self {
        Self {
            sink: Arc::new(sink),
            clock,
        }
    }

    /// The process's log: JSON lines on stdout, stamped by the system clock.
    pub fn stdout() -> Self {
        Self::new(Stdout, Clock::system())
    }

    /// The same lines on stderr, for a command whose stdout is its result.
    pub fn stderr() -> Self {
        Self::new(Stderr, Clock::system())
    }

    /// Logs a lifecycle step, such as listening or draining, with its fields.
    pub fn lifecycle(&self, event: &str, fields: serde_json::Map<String, serde_json::Value>) {
        self.line(Level::Info, event, fields);
    }

    /// Logs something the server carried on through, with its fields.
    pub fn warning(&self, event: &str, fields: serde_json::Map<String, serde_json::Value>) {
        self.line(Level::Warn, event, fields);
    }

    /// Logs a failure that needs a person, with its fields.
    pub fn error(&self, event: &str, fields: serde_json::Map<String, serde_json::Value>) {
        self.line(Level::Error, event, fields);
    }

    /// Logs one line.
    fn line(
        &self,
        level: Level,
        message: &str,
        fields: serde_json::Map<String, serde_json::Value>,
    ) {
        self.write(&Line {
            timestamp: self.timestamp(),
            level,
            message,
            fields,
        });
    }

    /// The time now, as lines carry it.
    fn timestamp(&self) -> String {
        let now = self.clock.now().get();
        match jiff::Timestamp::from_millisecond(now) {
            Ok(at) => at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
            // The clock's timestamps are within 1970 to 9999, which jiff holds; were one not,
            // its milliseconds still say when.
            Err(_out_of_range) => now.to_string(),
        }
    }

    /// Writes a line's JSON.
    fn write(&self, line: &impl Serialize) {
        match serde_json::to_string(line) {
            Ok(text) => self.sink.write(&text),
            // Every line is strings, numbers, and a map with string keys, which always encode.
            Err(_encoding_error) => self
                .sink
                .write(r#"{"level":"ERROR","message":"a log line could not be encoded"}"#),
        }
    }
}

/// A lifecycle line.
#[derive(Serialize)]
struct Line<'a> {
    timestamp: String,
    level: Level,
    message: &'a str,
    #[serde(flatten)]
    fields: serde_json::Map<String, serde_json::Value>,
}

/// A request's line.
#[derive(Serialize)]
struct RequestLine<'a> {
    timestamp: String,
    level: Level,
    message: &'static str,
    method: &'a str,
    path: &'a str,
    status: u16,
    duration_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    cause: Option<&'a str>,
}

/// Standard output, one line per write.
struct Stdout;

impl RawLog for Stdout {
    fn write(&self, line: &str) {
        let mut out = std::io::stdout().lock();
        match writeln!(out, "{line}") {
            // The log is where a failure would be reported; a write it can't make has nowhere
            // else to go, and the request it records must not fail over it.
            Ok(()) | Err(_) => {}
        }
    }
}

/// Standard error, one line per write.
struct Stderr;

impl RawLog for Stderr {
    fn write(&self, line: &str) {
        let mut out = std::io::stderr().lock();
        match writeln!(out, "{line}") {
            // As for stdout: a write the log can't make has nowhere else to go.
            Ok(()) | Err(_) => {}
        }
    }
}

/// Logs each request's line once it is answered, with the response's [`ErrorCause`] if it is a
/// 5xx and has one.
pub async fn requests(State(log): State<Log>, request: Request, next: Next) -> Response {
    #[expect(
        clippy::disallowed_methods,
        reason = "the request log's timer is where durations are measured"
    )]
    let started = Instant::now();
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let mut response = next.run(request).await;
    let cause = response.extensions_mut().remove::<ErrorCause>();
    let status = response.status();
    if is_quiet_probe(&method, &path, status) {
        return response;
    }
    let cause = cause.filter(|_| status.is_server_error());
    log.write(&RequestLine {
        timestamp: log.timestamp(),
        level: if cause.is_some() {
            Level::Error
        } else {
            Level::Info
        },
        message: "request",
        method: method.as_str(),
        path: &path,
        status: status.as_u16(),
        duration_ms: duration_ms(started.elapsed()),
        cause: cause.as_ref().map(|cause| cause.0.as_str()),
    });
    response
}

/// Whether a request is a probe that succeeded, which logs no line.
fn is_quiet_probe(method: &Method, path: &str, status: StatusCode) -> bool {
    (method == Method::GET || method == Method::HEAD)
        && (path == "/health" || path == "/ready")
        && status.is_success()
}

/// A line's fields, from name and value pairs.
pub fn fields<const N: usize>(
    pairs: [(&str, serde_json::Value); N],
) -> serde_json::Map<String, serde_json::Value> {
    pairs
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
}

/// A duration in whole milliseconds, as lines carry durations.
pub fn duration_ms(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Logs a lifecycle step on stdout, such as a command's outcome, before the server's state (and
/// its [`Log`]) exists.
pub fn lifecycle(event: &str, fields: serde_json::Map<String, serde_json::Value>) {
    Log::stdout().lifecycle(event, fields);
}
