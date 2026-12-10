//! The load gate's pure half (the gate itself is the server's `load`): which requests wait in
//! it, and in which lane; who a request's caller is, read from the request alone, before anything
//! is looked up; and the arithmetic of waiting.
//!
//! The gate limits calls in flight, not requests a second: what runs out is the pool's
//! connections and the database's time, and a limit on calls in flight follows how long each
//! call takes, where a rate would have to guess it.

use std::net::IpAddr;
use std::time::Duration;

use http::Method;

use crate::credentials::bearer_token_hash;

/// The most spend reports one caller has in flight on a replica.
pub const SPEND_PER_CALLER: usize = 1;

/// The most spend reports one client IP has in flight on a replica, across all tokens.
pub const SPEND_PER_IP: usize = 1;

/// The most spend reports a replica has in flight, of every caller.
pub const SPEND_PER_REPLICA: usize = 2;

/// How many times as long as another call a spend report may take, to run and to wait: its
/// statements' timeout is this many times the database's (15 seconds by default), and its
/// latency budget this many times the gate's.
pub const SPEND_FACTOR: u32 = 3;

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

/// How the load gate classifies a route that uses the database: which lane it waits in and
/// whether it accepts bearer authentication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GatedRoute {
    /// The lane the request waits in.
    pub lane: Lane,
    /// Whether the route accepts `Authorization: Bearer` tokens. Unauthenticated routes ignore
    /// `Authorization` and always key by client address so rotating synthetic tokens cannot
    /// bypass their per-IP cap.
    pub accepts_bearer: bool,
}

/// How the gate handles a request, by its method and path (and, for MCP, the `Mcp-Name` header,
/// which names the tool a `tools/call` runs, and which the MCP endpoint refuses unless it matches
/// the body): every route that uses the database, which is the tenant and account APIs, MCP,
/// OAuth's token and registration endpoints, the sign-in callbacks, confirming an alert
/// address, and the GitHub App's webhook. `None` for everything else, which passes untouched:
/// liveness and readiness, the OpenAPI document, the features the deployment offers, the web
/// app's files, the guide's old addresses, OAuth's metadata and preflights, and starting a
/// sign-in, none of which reads the database (`/ready` does, but must answer while the replica is
/// busy, so the load balancer keeps it in rotation).
pub fn route(method: &Method, path: &str, mcp_name: Option<&str>) -> Option<GatedRoute> {
    let post = method == Method::POST;
    if let Some(rest) = path.strip_prefix("/tenants/") {
        // `/tenants/{tenant}/spend`: one segment, then the report.
        let spend = rest
            .split_once('/')
            .is_some_and(|(tenant, after)| !tenant.is_empty() && after == "spend");
        return Some(GatedRoute {
            lane: if post && spend {
                Lane::Spend
            } else {
                Lane::General
            },
            accepts_bearer: true,
        });
    }
    match path {
        "/mcp" if post => Some(GatedRoute {
            lane: if mcp_name == Some("spend_report") {
                Lane::Spend
            } else {
                Lane::General
            },
            accepts_bearer: true,
        }),
        "/oauth/token" | "/oauth/register" | "/alert-address-confirmations" | "/github/webhook"
            if post =>
        {
            Some(GatedRoute {
                lane: Lane::General,
                accepts_bearer: false,
            })
        }
        "/auth/callback" | "/auth/github/callback" => Some(GatedRoute {
            lane: Lane::General,
            accepts_bearer: false,
        }),
        "/tenants" | "/account" => Some(GatedRoute {
            lane: Lane::General,
            accepts_bearer: true,
        }),
        _ if path.starts_with("/account/") => Some(GatedRoute {
            lane: Lane::General,
            accepts_bearer: true,
        }),
        _ => None,
    }
}

/// The lane a request waits in, by its method and path (and, for MCP, the `Mcp-Name` header).
/// See [`route`] for the full route classification.
pub fn lane(method: &Method, path: &str, mcp_name: Option<&str>) -> Option<Lane> {
    route(method, path, mcp_name).map(|gated| gated.lane)
}

/// Who a request's caller is, to the gate, which gives each its own slots.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CallerKey {
    /// The SHA-256 of the bearer token it presented: an API key (its hash is the key's own), a
    /// person's session, or an agent's access token. A token no one holds gets its own slots too;
    /// the replica's slots bound them all.
    Token(String),
    /// The client's address, for a request without a token, such as a sign-in's callback.
    Address(IpAddr),
    /// Neither: a request with no token whose address the server wasn't given, as in a test that
    /// sends requests straight to the router. Every such request shares one caller's slots.
    Unknown,
}

/// Who sent a request: the hash of its bearer token ([`bearer_token_hash`]), if it carries one of
/// Tidegate's, or else its client's address ([`client_address`]).
pub fn caller<'a>(
    authorization: Option<&str>,
    forwarded_for: impl IntoIterator<Item = &'a str>,
    peer: Option<IpAddr>,
    proxy_hops: u32,
) -> CallerKey {
    if let Some(hash) = authorization.and_then(bearer_token_hash) {
        return CallerKey::Token(hash);
    }
    match client_address(forwarded_for, peer, proxy_hops) {
        Some(address) => CallerKey::Address(address),
        None => CallerKey::Unknown,
    }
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
    let drain = held.map_or(Duration::ZERO, |held| expected_wait(ahead, slots, held));
    let seconds = drain.as_secs() + u64::from(drain.subsec_nanos() > 0);
    u32::try_from(seconds).unwrap_or(u32::MAX).max(1)
}
