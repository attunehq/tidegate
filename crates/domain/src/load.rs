//! The load gate's pure half (the gate itself is the server's `load`): which requests wait in
//! it, and in which lane; who a request's caller is, before anything is looked up; how much of a
//! request the gate reads; and the arithmetic of waiting.
//!
//! The gate limits calls in flight, not requests a second: what runs out is the pool's
//! connections and the database's time, and a limit on calls in flight follows how long each
//! call takes, where a rate would have to guess it. Registering an agent is the one call with a
//! [`Rate`] too: it needs no credential and leaves a row behind, so what runs out is room for
//! rows, however quickly each is written.

use std::net::{IpAddr, Ipv6Addr};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http::Method;

/// The most spend reports one caller has in flight on a replica.
pub const SPEND_PER_CALLER: usize = 1;

/// The most spend reports a replica has in flight, of every caller.
pub const SPEND_PER_REPLICA: usize = 2;

/// How many times as long as another call a spend report may take, to run and to wait: its
/// statements' timeout is this many times the database's (15 seconds by default), and its
/// latency budget this many times the gate's.
pub const SPEND_FACTOR: u32 = 3;

/// How many tokens a replica remembers having authenticated, the one proven longest ago making
/// room for a new one: more than the callers one replica serves in an hour, in under a megabyte.
pub const PROVEN_TOKENS: usize = 4096;

/// How long a token names its own caller after it last authenticated. A caller idle for longer
/// is told apart by its address again, for its first call.
pub const PROVEN_FOR: Duration = Duration::from_hours(1);

/// The most calls to other services (Google, GitHub, Slack) a replica's requests have in flight
/// at once. They hold no database connection, so this bounds only the sockets and the requests
/// kept waiting; a sign-in takes a tenth of a second of one.
pub const OUTSIDE_PER_REPLICA: usize = 64;

/// The most bytes of a request's body the gate reads (128 KiB), unless its route takes more
/// ([`body_limit`]): enough for the largest valid body of each of the rest, in UTF-8. What bodies
/// take together is bounded apart ([`BODIES_PER_REPLICA`]), so a limit needn't be tight.
pub const BODY_LIMIT: usize = 128 * 1024;

/// The most bytes of a spend query's body (2 MiB), over the API or MCP. The largest valid one, whose
/// filter lists 100 values of 256 characters for each of 16 labels, is 1.7 MB in UTF-8.
pub const SPEND_BODY_LIMIT: usize = 2 * 1024 * 1024;

/// The most bytes of a GitHub webhook's body (25 MiB), which is the most GitHub sends. It never
/// sends a delivery again, so one refused is a job whose minutes are never counted.
pub const WEBHOOK_BODY_LIMIT: usize = 25 * 1024 * 1024;

/// How long a request's whole body has to arrive, from when its headers did. A body within its
/// limit takes a few round trips, on any network a service runs in.
pub const BODY_DEADLINE: Duration = Duration::from_secs(10);

/// The most bytes of bodies a replica holds at once (64 MiB), each from when it arrives until its
/// request is answered. Callers who have authenticated share half and strangers the other half
/// ([`strangers_share`]), which is room for one of the largest webhooks beside other bodies.
pub const BODIES_PER_REPLICA: usize = 64 * 1024 * 1024;

/// The largest body (8 KiB) that isn't counted against [`BODIES_PER_REPLICA`], and so is always
/// read, however full that is. It takes no more memory than its connection does to be read from,
/// and fits any reservation or settlement whose labels are ASCII.
pub const SMALL_BODY: usize = 8 * 1024;

/// The most bytes of finished answers a replica holds at once for clients that have yet to read
/// them (96 MiB), each counted whole until its last part is given to its connection. That is three of
/// the largest spend report ([`crate::rules::spend::MAX_REPORT_BYTES`]), so that two clients reading
/// theirs lose nothing as a third's is made.
pub const ANSWERS_PER_REPLICA: usize = 96 * 1024 * 1024;

/// The largest answer (64 KiB) that isn't counted against [`ANSWERS_PER_REPLICA`] over HTTP/1.1,
/// where a connection carries one answer at a time and is given this much at once: about what its own
/// buffer takes. Over HTTP/2, which carries many, every answer is counted.
pub const SMALL_ANSWER: usize = 64 * 1024;

/// How much of an answer that is counted its connection is given at once (8 KiB). It is little, since
/// an HTTP/2 connection keeps that much of each answer whose client asks for none of it, for as long
/// as it lasts.
pub const ANSWER_PART: usize = 8 * 1024;

/// How long a client has to take each [`ANSWER_PART`] of an answer before the answer is cut off. On
/// Linux, a client has as long to take anything at all of an answer of any size.
///
/// It closes on a client that has stopped, not a slow one, unless it is very slow: a client's system
/// takes more only once it has room for a good deal of it, so a client may read for a while and seem
/// to take nothing. The larger the client's buffer, the faster it has to read.
pub const ANSWER_DEADLINE: Duration = Duration::from_secs(60);

/// How long a client leaves an answer before its taking more shows that it reads, and, until it has,
/// before the answer is among the first to be cut off to make room for others (250 ms). The network
/// alone usually takes less, and once the connection's buffers are full, only the client's reading
/// makes room in them.
pub const ANSWER_PAUSE: Duration = Duration::from_millis(250);

/// How much of an answer its client takes before that shows that it reads (1 MiB), however quickly it
/// took it: more than a client's system usually takes for one that isn't.
pub const ANSWER_BUFFERED: usize = 1024 * 1024;

/// How often agents may register from one address, on each replica: one a second, or 30 at once
/// after half a minute without. Hosted agents register for everyone who uses them from a few
/// addresses, so it is far more than one person's agents need.
pub const REGISTRATIONS_PER_ADDRESS: Rate = Rate {
    every: Duration::from_secs(1),
    burst: 30,
};

/// How often agents may register with a replica from every address together: 20 a second, or 100
/// at once after five seconds without.
pub const REGISTRATIONS_PER_REPLICA: Rate = Rate {
    every: Duration::from_millis(50),
    burst: 100,
};

/// How often something may happen: a bucket of `burst` turns, each happening taking one, and one
/// coming back `every` so often until it is full.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rate {
    /// How long one turn takes to come back.
    pub every: Duration,
    /// How many turns a full bucket holds.
    pub burst: u32,
}

impl Rate {
    /// Takes a turn from a bucket that will be full again `full_in` from now (zero for a full
    /// one): how long it then has until it is full, or, if it is empty, the whole seconds until it
    /// has a turn, at least 1.
    pub fn take(self, full_in: Duration) -> Result<Duration, u32> {
        let after = full_in.saturating_add(self.every);
        let short = after.saturating_sub(self.every.saturating_mul(self.burst));
        if short.is_zero() {
            Ok(after)
        } else {
            Err(whole_seconds(short))
        }
    }
}

/// `wait` as a `Retry-After`: in whole seconds, rounded up, and at least 1.
fn whole_seconds(wait: Duration) -> u32 {
    let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    u32::try_from(seconds).unwrap_or(u32::MAX).max(1)
}

/// How much of `size`, which a replica's callers share, the callers told apart by address
/// ([`CallerKey::is_stranger`]) take together: half, and at least 1. However many addresses
/// calls come from, the rest is there for callers who have authenticated.
pub const fn strangers_share(size: usize) -> usize {
    if size < 2 { 1 } else { size / 2 }
}

/// Which line a request waits in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// Every call that uses the database but a spend report: the caller's own slots, then the
    /// replica's.
    General,
    /// A spend report, which can take seconds of the database's time: the caller's one slot for
    /// them, then the replica's few, then the replica's slots that every call shares.
    Spend,
}

/// The lane a request waits in, by its method and path (and, for MCP, the `Mcp-Name` header,
/// which names the tool a `tools/call` runs, and which the MCP endpoint refuses unless it matches
/// the body): every route that uses the database, which is the tenant and account APIs, MCP,
/// OAuth's token and registration endpoints, the sign-in and Slack callbacks, confirming an alert
/// address, and the GitHub App's webhook. `None` for everything else, which passes untouched:
/// liveness and readiness, the OpenAPI document, the features the deployment offers, the web app's
/// files, the guide's old addresses, OAuth's metadata and preflights, and starting a sign-in, none
/// of which reads the database (`/ready` does, one check at a time, but must answer while the
/// replica is busy, so the load balancer keeps it in rotation).
pub fn lane(method: &Method, path: &str, mcp_name: Option<&str>) -> Option<Lane> {
    let post = method == Method::POST;
    if path.starts_with("/tenants/") {
        return Some(if post && is_spend_path(path) {
            Lane::Spend
        } else {
            Lane::General
        });
    }
    match path {
        "/mcp" if post => Some(
            if mcp_name
                .and_then(|raw| mcp_routing_header(raw.as_bytes()))
                .as_deref()
                == Some("spend_report")
            {
                Lane::Spend
            } else {
                Lane::General
            },
        ),
        "/oauth/token" | "/oauth/register" | "/alert-address-confirmations" | "/github/webhook"
            if post =>
        {
            Some(Lane::General)
        }
        "/tenants"
        | "/account"
        | "/auth/callback"
        | "/auth/github/callback"
        | "/auth/slack/callback" => Some(Lane::General),
        _ if path.starts_with("/account/") => Some(Lane::General),
        _ => None,
    }
}

/// The value a routing header (`Mcp-Name`) carries: its text, or, for a value written as
/// `=?base64?…?=`, the UTF-8 that the base64 between the markers decodes to. `None` for a value
/// that is neither.
pub fn mcp_routing_header(raw: &[u8]) -> Option<String> {
    if let Some(encoded) = raw
        .strip_prefix(b"=?base64?")
        .and_then(|rest| rest.strip_suffix(b"?="))
    {
        let bytes = STANDARD.decode(encoded).ok()?;
        return String::from_utf8(bytes).ok();
    }
    let text = std::str::from_utf8(raw).ok()?;
    text.bytes()
        .all(|b| b == b'\t' || (b' '..=b'~').contains(&b))
        .then(|| text.to_owned())
}

/// The most bytes of a body the gate reads for one of the server's own routes: [`BODY_LIMIT`], but
/// [`SPEND_BODY_LIMIT`] where a spend query is sent, and [`WEBHOOK_BODY_LIMIT`] for GitHub's
/// webhook.
pub fn body_limit(path: &str) -> usize {
    match path {
        "/github/webhook" => WEBHOOK_BODY_LIMIT,
        "/mcp" => SPEND_BODY_LIMIT,
        _ if is_spend_path(path) => SPEND_BODY_LIMIT,
        _ => BODY_LIMIT,
    }
}

/// Whether `path` is an organization's spend report: `/tenants/{tenant}/spend`.
fn is_spend_path(path: &str) -> bool {
    path.strip_prefix("/tenants/")
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(tenant, after)| !tenant.is_empty() && after == "spend")
}

/// Who a request's caller is, to the gate, which gives each its own slots.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CallerKey {
    /// The SHA-256 of the bearer token it presented, once this replica has seen it authenticate:
    /// an API key (its hash is the key's own), a person's session, or an agent's access token.
    Token(String),
    /// The client's address, for a request without a token, such as a sign-in's callback, or
    /// with one this replica hasn't seen authenticate, which identifies no one yet. An IPv6 address
    /// is the first of its /64, since one client commonly holds a whole /64.
    Address(IpAddr),
    /// Neither: a request with no proven token whose address the server wasn't given, as in a test
    /// that sends requests straight to the router. Every such request shares one caller's slots.
    Unknown,
}

impl CallerKey {
    /// The caller at `address`.
    fn at(address: IpAddr) -> Self {
        Self::Address(match address {
            IpAddr::V4(_) => address,
            IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => v4.into(),
                None => Ipv6Addr::from_bits(v6.to_bits() & !u128::from(u64::MAX)).into(),
            },
        })
    }

    /// Whether the caller has yet to authenticate here, so that with every other such caller it
    /// takes only a share of what the replica has ([`strangers_share`]).
    pub fn is_stranger(&self) -> bool {
        match self {
            Self::Token(_) => false,
            Self::Address(_) | Self::Unknown => true,
        }
    }
}

/// Who sent a request: the hash of its bearer token, if it carries one this replica has seen
/// authenticate (`proven`), or else its client's address ([`client_address`]).
pub fn caller<'a>(
    proven: Option<&str>,
    forwarded_for: impl IntoIterator<Item = &'a str>,
    peer: Option<IpAddr>,
    proxy_hops: u32,
) -> CallerKey {
    if let Some(hash) = proven {
        return CallerKey::Token(hash.to_owned());
    }
    client_address(forwarded_for, peer, proxy_hops).map_or(CallerKey::Unknown, CallerKey::at)
}

/// The address of the client that sent a request, behind `proxy_hops` proxies the deployment
/// trusts, each of which appends the address it received the request from to
/// `X-Forwarded-For`: with none, the address the connection came from (`peer`); with some, the
/// entry that many from the right of the header's values, taken together in order, which the
/// farthest trusted proxy appended. Entries to its left are the client's to write, so none is
/// ever trusted. A header with fewer entries than that, or an entry that isn't an address, means a
/// proxy didn't append what the deployment says it does, so the connection's own address stands.
pub fn client_address<'a>(
    forwarded_for: impl IntoIterator<Item = &'a str>,
    peer: Option<IpAddr>,
    proxy_hops: u32,
) -> Option<IpAddr> {
    let Ok(hops) = usize::try_from(proxy_hops) else {
        return peer;
    };
    if hops == 0 {
        return peer;
    }
    let entries: Vec<&str> = forwarded_for
        .into_iter()
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .collect();
    entries
        .len()
        .checked_sub(hops)
        .and_then(|index| entries.get(index))
        .and_then(|entry| entry.parse().ok())
        .or(peer)
}

/// How long a call waits for a slot, by estimate: with `ahead` calls queued before it, it needs
/// `ahead + 1` of the `slots` to come free, and each comes free after `held` on average, so they
/// come free `slots` at a time.
pub fn expected_wait(ahead: usize, slots: usize, held: Duration) -> Duration {
    let rounds = u32::try_from(ahead.saturating_add(1)).unwrap_or(u32::MAX);
    let slots = u32::try_from(slots.max(1)).unwrap_or(u32::MAX);
    held.saturating_mul(rounds) / slots
}

/// Whether a call can't be served in time, so the gate refuses it now rather than at its
/// deadline: when waiting for its turn and then doing its work, each by estimate, would take
/// longer than the budget it has left. Without an estimate (`held` is `None`, before any call
/// has finished), it is never clear, and the call waits until its deadline.
pub fn hopeless(ahead: usize, slots: usize, held: Option<Duration>, left: Duration) -> bool {
    held.is_some_and(|held| expected_wait(ahead, slots, held).saturating_add(held) > left)
}

/// The `Retry-After` a refusal answers, in whole seconds: how long the line it was refused at
/// takes to drain of the `ahead` calls queued before it, and the ones holding its slots, by
/// estimate: rounded up, and at least 1.
pub fn retry_after(ahead: usize, slots: usize, held: Option<Duration>) -> u32 {
    whole_seconds(held.map_or(Duration::ZERO, |held| expected_wait(ahead, slots, held)))
}
