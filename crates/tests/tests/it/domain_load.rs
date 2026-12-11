//! The load gate's pure half: which requests wait and in which lane, who their caller is, and the
//! arithmetic of waiting.

use std::net::IpAddr;
use std::time::Duration;

use axum::http::Method;
use tidegate_domain::credentials::hash_key;
use tidegate_domain::load::{
    CallerKey, Lane, caller, client_address, expected_wait, hopeless, lane, mcp_routing_header,
    retry_after,
};

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

#[test]
fn every_route_that_uses_the_database_waits_and_nothing_else_does() {
    let general = Some(Lane::General);
    for (method, path) in [
        (Method::GET, "/tenants/org_a/meters"),
        (Method::POST, "/tenants/org_a/reservations"),
        (Method::GET, "/tenants/org_a/budgets/daily"),
        (Method::GET, "/tenants/org_a/spend"),
        (Method::POST, "/tenants/org_a/spend/more"),
        (Method::GET, "/tenants"),
        (Method::GET, "/account"),
        (Method::POST, "/account/sign-out"),
        (Method::POST, "/oauth/token"),
        (Method::POST, "/oauth/register"),
        (Method::POST, "/alert-address-confirmations"),
        (Method::PUT, "/tenants/org_a/budgets/daily/alerts"),
        (Method::PUT, "/tenants/org_a/alert-address"),
        (Method::GET, "/auth/callback"),
        (Method::GET, "/auth/github/callback"),
        (Method::GET, "/auth/slack/callback"),
        (Method::POST, "/github/webhook"),
        (Method::POST, "/mcp"),
    ] {
        assert_eq!(lane(&method, path, None), general, "{method} {path}");
    }
    for (method, path) in [
        (Method::GET, "/"),
        (Method::GET, "/health"),
        (Method::GET, "/ready"),
        (Method::GET, "/openapi.json"),
        (Method::GET, "/features"),
        (Method::GET, "/confirm-alert-address"),
        (Method::GET, "/guide/budgets"),
        (Method::GET, "/community"),
        (Method::GET, "/budgets"),
        (Method::GET, "/assets/index-abc123.js"),
        (Method::GET, "/auth/sign-in"),
        (Method::GET, "/auth/providers"),
        (Method::GET, "/.well-known/oauth-authorization-server"),
        (Method::OPTIONS, "/oauth/token"),
        (Method::GET, "/mcp"),
        (Method::GET, "/accounts"),
    ] {
        assert_eq!(lane(&method, path, None), None, "{method} {path}");
    }
}

#[test]
fn a_spend_report_waits_in_its_own_lane_from_the_api_or_mcp() {
    assert_eq!(
        lane(&Method::POST, "/tenants/org_a/spend", None),
        Some(Lane::Spend)
    );
    assert_eq!(
        lane(&Method::POST, "/mcp", Some("spend_report")),
        Some(Lane::Spend)
    );
    assert_eq!(
        lane(&Method::POST, "/mcp", Some("=?base64?c3BlbmRfcmVwb3J0?=")),
        Some(Lane::Spend)
    );
    assert_eq!(
        lane(&Method::POST, "/mcp", Some("list_budgets")),
        Some(Lane::General)
    );
    assert_eq!(
        lane(&Method::POST, "/mcp", Some("=?base64?bGlzdF9hcHBz?=")),
        Some(Lane::General)
    );
    assert_eq!(
        lane(&Method::POST, "/mcp", Some("=?base64?!!?=")),
        Some(Lane::General)
    );
    assert_eq!(
        lane(&Method::POST, "/mcp", Some("=?base64?/w==?=")),
        Some(Lane::General)
    );
    // An empty tenant isn't a tenant's report.
    assert_eq!(
        lane(&Method::POST, "/tenants//spend", None),
        Some(Lane::General)
    );
}

#[test]
fn mcp_routing_header_decodes_plain_ascii_and_base64_and_rejects_malformed() {
    assert_eq!(
        mcp_routing_header(b"spend_report").as_deref(),
        Some("spend_report")
    );
    assert_eq!(
        mcp_routing_header(b"=?base64?c3BlbmRfcmVwb3J0?=").as_deref(),
        Some("spend_report")
    );
    assert_eq!(
        mcp_routing_header(b"=?base64?bGlzdF9hcHBz?=").as_deref(),
        Some("list_apps")
    );
    assert_eq!(mcp_routing_header(b"=?base64?!!?="), None);
    assert_eq!(mcp_routing_header(b"=?base64?/w==?="), None);
    assert_eq!(mcp_routing_header(b"\xff"), None);
    assert_eq!(mcp_routing_header("caf\u{00e9}".as_bytes()), None);
}

#[test]
fn a_caller_is_its_tokens_hash_and_a_keys_is_the_keys_own_hash() {
    let secret = format!("tg_{}", "a".repeat(43));
    let key = caller(Some(&format!("Bearer {secret}")), [], None, 0);
    assert_eq!(key, CallerKey::Token(hash_key(&secret).as_str().to_owned()));

    let session = format!("tgs_{}", "b".repeat(43));
    let agent = format!("tga_{}", "c".repeat(43));
    let as_session = caller(Some(&format!("Bearer {session}")), [], None, 0);
    let as_agent = caller(Some(&format!("bearer   {agent}")), [], None, 0);
    assert!(matches!(&as_session, CallerKey::Token(hash) if !hash.contains("tgs_")));
    assert!(matches!(as_agent, CallerKey::Token(_)));
    assert_ne!(as_session, key);

    // Anything else that isn't one of Tidegate's tokens is told apart by its address.
    let peer = Some(ip("192.0.2.7"));
    for header in [
        None,
        Some("Bearer not-a-token"),
        Some("Basic dXNlcjpwYXNz"),
        Some(&*format!("Bearer tgr_{}", "d".repeat(43))),
    ] {
        assert_eq!(
            caller(header, [], peer, 0),
            CallerKey::Address(ip("192.0.2.7")),
            "{header:?}"
        );
    }
    assert_eq!(caller(None, [], None, 0), CallerKey::Unknown);
}

#[test]
fn the_clients_address_is_the_entry_the_farthest_trusted_proxy_appended() {
    let peer = Some(ip("10.0.0.1"));
    // No proxy trusted: the header is the client's to write, and never read.
    assert_eq!(client_address(["203.0.113.9"], peer, 0), peer);
    // One, as behind production's load balancer: the rightmost entry, which it appended.
    assert_eq!(
        client_address(["198.51.100.1, 203.0.113.9"], peer, 1),
        Some(ip("203.0.113.9"))
    );
    // Values of several headers are one list, in order.
    assert_eq!(
        client_address(["198.51.100.1", "203.0.113.9, 10.1.2.3"], peer, 2),
        Some(ip("203.0.113.9"))
    );
    assert_eq!(
        client_address(["2001:db8::1"], peer, 1),
        Some(ip("2001:db8::1"))
    );
    // Fewer entries than proxies, or one that isn't an address: a proxy didn't append what the
    // deployment says it does, so the connection's own address stands.
    assert_eq!(client_address(["203.0.113.9"], peer, 2), peer);
    assert_eq!(client_address([], peer, 1), peer);
    assert_eq!(client_address(["spoofed, junk"], peer, 1), peer);
}

#[test]
fn a_spoofed_leftmost_entry_never_changes_the_callers_address() {
    let peer = Some(ip("10.0.0.1"));
    let honest = caller(None, ["203.0.113.9"], peer, 1);
    let spoofing = caller(None, ["1.2.3.4, 5.6.7.8, 203.0.113.9"], peer, 1);
    assert_eq!(honest, spoofing);
}

#[test]
fn waiting_is_the_calls_ahead_and_this_one_over_the_slots() {
    let second = Duration::from_secs(1);
    assert_eq!(expected_wait(0, 1, second), second);
    assert_eq!(expected_wait(3, 1, second), 4 * second);
    assert_eq!(expected_wait(9, 10, second), second);
    assert_eq!(expected_wait(19, 10, second), 2 * second);
}

#[test]
fn a_call_is_hopeless_only_once_its_wait_and_work_pass_what_it_has_left() {
    let second = Duration::from_secs(1);
    let left = 5 * second;
    // Three ahead, one slot, a second each: four to wait and one to work, five in all.
    assert!(!hopeless(3, 1, Some(second), left));
    assert!(hopeless(4, 1, Some(second), left));
    // Without an estimate, nothing is clear yet: it waits until its deadline.
    assert!(!hopeless(1_000_000, 1, None, left));
}

#[test]
fn retry_after_is_the_lines_drain_in_whole_seconds_and_at_least_one() {
    let second = Duration::from_secs(1);
    assert_eq!(retry_after(4, 1, Some(second)), 5);
    assert_eq!(retry_after(0, 10, Some(Duration::from_millis(10))), 1);
    assert_eq!(retry_after(2, 2, Some(Duration::from_millis(1_400))), 3);
    assert_eq!(retry_after(100, 1, None), 1);
}
