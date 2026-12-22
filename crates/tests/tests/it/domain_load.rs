//! The load gate's pure half: which requests wait and in which lane, who their caller is, how much
//! of a request is read, and the arithmetic of waiting.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::time::Duration;

use axum::http::Method;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tidegate_domain::credentials::{hash_key, parse_bearer};
use tidegate_domain::load::{
    CallerKey, Lane, Rate, SMALL_BODY, body_limit, caller, client_address, expected_wait, hopeless,
    lane, mcp_routing_header, retry_after, strangers_share,
};
use tidegate_domain::maps::{MAX_LABELS, MAX_QUANTITIES};
use tidegate_domain::model::{
    AuthorizationDecision, ChannelPosts, GitHubSettings, MAX_BUDGET_METERS, MAX_CHANNEL_CHOICES,
    MAX_PERIODS, MAX_RUNNER_METERS, MAX_TIER_METERS, MAX_TIER_STEPS, NewBudget, Price,
    ReserveRequest, SpendQuery,
};
use tidegate_domain::oauth::{
    MAX_NAME_BYTES, MAX_REDIRECT_URIS, MAX_URIS_BYTES, TokenRequest, check_registration,
};
use tidegate_domain::site::Origin;

use crate::support::{accept, largest_spend_filter, wide};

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
fn a_caller_is_its_proven_tokens_hash_or_else_its_address() {
    // A key's caller is the key's own hash.
    let secret = format!("tg_{}", "a".repeat(43));
    let bearer = parse_bearer(&format!("Bearer {secret}")).unwrap();
    let peer = Some(ip("192.0.2.7"));
    let proven = caller(Some(bearer.hash()), ["203.0.113.9"], peer, 1);
    assert_eq!(
        proven,
        CallerKey::Token(hash_key(&secret).as_str().to_owned())
    );
    assert!(!proven.is_stranger());

    let unproven = caller(None, ["203.0.113.9"], peer, 1);
    assert_eq!(unproven, CallerKey::Address(ip("203.0.113.9")));
    assert!(unproven.is_stranger());
    assert_eq!(caller(None, [], None, 0), CallerKey::Unknown);
    assert!(CallerKey::Unknown.is_stranger());
}

#[test]
fn an_ipv6_caller_is_its_64_and_a_mapped_ipv4_one_is_its_ipv4_address() {
    let at = |address: &str| caller(None, [address], None, 1);
    assert_eq!(
        at("2001:db8:1:2::1"),
        at("2001:db8:1:2:ffff:ffff:ffff:ffff")
    );
    assert_ne!(at("2001:db8:1:2::1"), at("2001:db8:1:3::1"));
    assert_eq!(at("::ffff:192.0.2.7"), at("192.0.2.7"));
    assert_ne!(at("192.0.2.7"), at("192.0.2.8"));
}

#[test]
fn strangers_share_half_of_what_a_replica_has_and_at_least_one() {
    assert_eq!([1, 2, 3, 10].map(strangers_share), [1, 1, 1, 5]);
}

/// `body`, as a client sends it, once `T` takes it.
fn valid<T: DeserializeOwned>(body: &Value) -> Vec<u8> {
    let body = body.to_string();
    accept::<T>(&body);
    body.into_bytes()
}

/// As many labels as a reservation carries, each as long as it may be.
fn labels(value: fn(usize) -> String) -> BTreeMap<String, String> {
    (0..MAX_LABELS)
        .map(|n| (format!("{n:k>64}"), value(n)))
        .collect()
}

/// As many quantities as a reservation charges, each as long as it may be.
fn quantities() -> BTreeMap<String, u64> {
    (0..MAX_QUANTITIES)
        .map(|n| (format!("{n:m>128}"), 9_007_199_254_740_991))
        .collect()
}

#[test]
fn every_route_reads_its_largest_valid_body() {
    let ids = |count: usize| (0..count).map(|n| format!("{n:i>128}")).collect::<Vec<_>>();
    let parameter = wide(0, 4096);
    let redirect_uris: Vec<_> = (0..MAX_REDIRECT_URIS)
        .map(|n| {
            format!(
                "app://x/{n:u>width$}",
                width = MAX_URIS_BYTES / MAX_REDIRECT_URIS - 8
            )
        })
        .collect();
    let registration = json!({
        "client_name": wide(0, MAX_NAME_BYTES),
        "redirect_uris": redirect_uris,
    })
    .to_string()
    .into_bytes();
    check_registration(&registration).unwrap();
    let mut form = url::form_urlencoded::Serializer::new(String::new());
    form.append_pair("grant_type", "authorization_code")
        .append_pair("client_id", &"c".repeat(64))
        .append_pair("code", &"c".repeat(64))
        .append_pair("code_verifier", &"v".repeat(128))
        .append_pair("redirect_uri", &parameter);
    let form = form.finish().into_bytes();
    let origin = Origin::parse("https://tidegate.example.com").unwrap();
    TokenRequest::parse(&form, None, &origin).unwrap();
    let boundaries: Vec<_> = (0..=MAX_PERIODS)
        .map(|n| 1_700_000_000_000 + n * 86_400_000)
        .collect();
    let facets: Vec<_> = labels(|_| String::new())
        .into_keys()
        .map(|key| json!({ "_tag": "Label", "key": key }))
        .collect();
    let runner_meters: BTreeMap<_, _> = (0..MAX_RUNNER_METERS)
        .map(|n| (wide(n, 128), format!("{n:m>128}")))
        .collect();
    let steps: Vec<_> = (1..=MAX_TIER_STEPS)
        .map(|n| json!({ "from": n, "microdollars": 1_000_000, "units": 1_000_000 }))
        .collect();

    for (path, body) in [
        (
            "/tenants/org_a/spend",
            valid::<SpendQuery>(&json!({
                "boundaries": boundaries,
                "filter": largest_spend_filter(),
                "groupBy": facets,
            })),
        ),
        (
            "/tenants/org_a/reservations",
            valid::<ReserveRequest>(&json!({
                "id": "r".repeat(128),
                "quantities": quantities(),
                "labels": labels(|n| wide(n, 256)),
            })),
        ),
        (
            "/tenants/org_a/budgets",
            valid::<NewBudget>(&json!({
                "id": "b".repeat(128),
                "name": wide(0, 128),
                "meters": ids(MAX_BUDGET_METERS),
                "unit": "microdollars",
                "limit": 9_007_199_254_740_991_u64,
                "app": "a".repeat(128),
                "environment": "e".repeat(32),
                "labels": labels(|n| wide(n, 256)),
                "splitBy": ["a".repeat(64), "b".repeat(64), "c".repeat(64), "d".repeat(64)],
                "window": { "length": { "_tag": "Months", "count": 1 }, "anchor": null },
            })),
        ),
        (
            "/tenants/org_a/prices",
            valid::<Price>(&json!({
                "meter": "m".repeat(128),
                "startsAt": 0,
                "microdollars": 1_000_000,
                "units": 1_000_000,
                "tiers": { "over": ids(MAX_TIER_METERS), "steps": steps },
            })),
        ),
        (
            "/tenants/org_a/slack-installs",
            valid::<ChannelPosts>(&json!({
                "alerts": {
                    "_tag": "Chosen",
                    "budgets": ids(MAX_CHANNEL_CHOICES),
                    "apps": ids(MAX_CHANNEL_CHOICES),
                },
                "accessChanges": true,
            })),
        ),
        (
            "/tenants/org_a/github/installations/1/settings",
            valid::<GitHubSettings>(&json!({
                "estimateMinutes": 1,
                "countFreeMinutes": true,
                "runnerMeters": runner_meters,
            })),
        ),
        (
            "/account/authorizations",
            valid::<AuthorizationDecision>(&json!({
                "request": {
                    "clientId": parameter,
                    "redirectUri": parameter,
                    "responseType": parameter,
                    "codeChallenge": parameter,
                    "codeChallengeMethod": parameter,
                    "state": parameter,
                    "resource": parameter,
                },
                "decision": { "_tag": "Allow", "organization": format!("org_{}", "a".repeat(60)) },
            })),
        ),
        ("/oauth/register", registration),
        ("/oauth/token", form),
        // The most GitHub sends: "payloads are capped at 25 MB".
        ("/github/webhook", vec![0; 25 * 1024 * 1024]),
    ] {
        let (bytes, limit) = (body.len(), body_limit(path));
        assert!(bytes <= limit, "{path}: {bytes} bytes, past its {limit}");
    }
    // An agent asks for the same report over MCP.
    assert_eq!(body_limit("/mcp"), body_limit("/tenants/org_a/spend"));
}

#[test]
fn a_reservation_or_settlement_whose_text_is_ascii_is_a_small_body() {
    let body = valid::<ReserveRequest>(&json!({
        "id": "r".repeat(128),
        "quantities": quantities(),
        "labels": labels(|_| "v".repeat(256)),
    }));
    assert!(body.len() <= SMALL_BODY, "{} bytes", body.len());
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

#[test]
fn a_rate_allows_its_burst_at_once_then_one_each_time_a_turn_comes_back() {
    let rate = Rate {
        every: Duration::from_secs(2),
        burst: 3,
    };
    let second = Duration::from_secs(1);
    // Three from a full bucket, each leaving it two seconds further from full.
    assert_eq!(rate.take(Duration::ZERO), Ok(2 * second));
    assert_eq!(rate.take(2 * second), Ok(4 * second));
    assert_eq!(rate.take(4 * second), Ok(6 * second));
    // Empty, until a turn has come back.
    assert_eq!(rate.take(6 * second), Err(2));
    assert_eq!(rate.take(5 * second), Err(1));
    assert_eq!(
        rate.take(4 * second + Duration::from_millis(1)),
        Err(1),
        "a wait is whole seconds, rounded up"
    );
    assert_eq!(rate.take(4 * second), Ok(6 * second));
}
