//! Tidegate's public origin, and the server's own paths and the web app's files.

use tidegate_domain::paths::{
    GUIDE, ServerPath, app_file, is_server_path, moved_guide_page, percent_decode,
};
use tidegate_domain::site::Origin;

#[test]
fn an_origin_is_a_scheme_host_and_port_exactly_as_the_url_standard_writes_one() {
    for origin in [
        "https://tidegate.example.com",
        "http://127.0.0.1:8080",
        "http://localhost:3000",
        "http://[::1]:9000",
    ] {
        assert_eq!(
            Origin::parse(origin).map(|o| o.as_str().to_owned()),
            Ok(origin.to_owned())
        );
    }
    for not_one in [
        "https://tidegate.example.com/",
        "https://tidegate.example.com/app",
        "https://Tidegate.example.com",
        "https://tidegate.example.com:443",
        "https://tidegate.example.com?x=1",
        "https://user@tidegate.example.com",
        "tidegate.example.com",
        "file:///etc",
        "data:text/plain,hi",
        "",
    ] {
        assert!(
            Origin::parse(not_one).is_err(),
            "{not_one:?} is not an origin"
        );
    }
}

#[test]
fn an_origin_knows_its_https_its_loopback_and_its_addresses() {
    let origin = Origin::parse("https://tidegate.example.com").unwrap();
    assert!(origin.is_https());
    assert!(!origin.is_loopback());
    assert_eq!(origin.mcp_resource(), "https://tidegate.example.com/mcp");
    assert_eq!(
        origin.callback_uri(),
        "https://tidegate.example.com/auth/callback"
    );
    for loopback in ["http://127.0.0.1:1", "http://localhost:1", "http://[::1]:1"] {
        assert!(Origin::parse(loopback).unwrap().is_loopback(), "{loopback}");
    }
    assert!(
        !Origin::parse("http://localhost.example.com")
            .unwrap()
            .is_loopback()
    );
}

#[test]
fn a_route_claims_its_own_path_or_everything_under_the_part_before_its_first_parameter() {
    assert_eq!(
        ServerPath::of_route("/mcp"),
        ServerPath::Exact("/mcp".to_owned())
    );
    assert_eq!(
        ServerPath::of_route("/tenants/{tenant}/apps/{id}"),
        ServerPath::Prefix("/tenants/".to_owned())
    );
    assert_eq!(
        ServerPath::of_route("/files/{*rest}"),
        ServerPath::Prefix("/files/".to_owned())
    );
}

#[test]
fn a_path_is_the_servers_when_any_claim_claims_it() {
    let claims = [
        ServerPath::Exact("/mcp".to_owned()),
        ServerPath::Prefix("/auth/".to_owned()),
    ];
    for own in ["/mcp", "/auth/", "/auth/sign-in", "/auth/x/y"] {
        assert!(is_server_path(&claims, own), "{own} is the server's");
    }
    for app in ["/mcp/x", "/mcpx", "/auth", "/authx", "/"] {
        assert!(!is_server_path(&claims, app), "{app} is the web app's");
    }
    assert!(!is_server_path(&[], "/"), "no claims claim nothing");
}

#[test]
fn a_page_of_the_guide_moved_to_the_same_page_on_attunes_site() {
    let check = |page: &str, expected: Option<&str>| {
        assert_eq!(moved_guide_page(page).as_deref(), expected, "{page}");
    };
    check("budgets", Some("https://attune.inc/tidegate/docs/budgets"));
    check(
        "budgets.md",
        Some("https://attune.inc/tidegate/docs/budgets.md"),
    );
    check(
        "api-keys-2",
        Some("https://attune.inc/tidegate/docs/api-keys-2"),
    );
    // The first page is the guide's own address, whose markdown has a name of its own.
    check("introduction", Some(GUIDE));
    check(
        "introduction.md",
        Some("https://attune.inc/tidegate/docs/_index.md"),
    );
    // Nothing else is a page's name, so nothing else leads anywhere.
    for page in [
        "",
        ".md",
        "Budgets",
        "budgets.MD",
        "a.b",
        "%41",
        "_index",
        "a b",
        "..",
        "a/b",
    ] {
        check(page, None);
    }
}

#[test]
fn a_path_names_a_file_inside_the_build_or_none() {
    let check = |path: &str, expected: Option<&str>| {
        assert_eq!(app_file(path).as_deref(), expected, "{path}");
    };
    check("/robots.txt", Some("robots.txt"));
    check("/robots.txt/", Some("robots.txt"));
    check("/assets/x.js", Some("assets/x.js"));
    check("//assets//x.js", Some("assets/x.js"));
    check("/assets/a%20b.js", Some("assets/a b.js"));
    // Never the build's directory itself, nor its page, which is served with its own headers.
    check("/", None);
    check("/index.html", None);
    check("/%69ndex.html", None);
    // Never outside the build, however the way out is spelled.
    check("/%2e%2e/secret.txt", None);
    check("/..%2fsecret.txt", None);
    check("/assets/..%2f..%2fsecret.txt", None);
    check("/%2e%2e%2fsecret.txt", None);
    check("/..%5csecret.txt", None);
    check("/%2fsecret.txt", Some("secret.txt"));
    check("/a/%00", None);
    check("/%ZZ", None);
}

#[test]
fn percent_decoding_refuses_a_malformed_escape_or_bytes_that_are_not_utf8() {
    assert_eq!(percent_decode("/a%3Ab%2f").as_deref(), Some("/a:b/"));
    assert_eq!(percent_decode("/caf%C3%A9").as_deref(), Some("/café"));
    assert_eq!(percent_decode("/%ZZ"), None);
    assert_eq!(percent_decode("/%2"), None);
    assert_eq!(percent_decode("/%C3"), None);
}
