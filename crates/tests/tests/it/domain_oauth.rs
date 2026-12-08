//! The OAuth authorization server, the pure parts: which redirect URIs an agent may register and
//! be sent to, registration, the consent check, redirects, token requests, and what each endpoint
//! answers.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use tidegate_domain::credentials::{TokenKind, new_token, pkce_challenge};
use tidegate_domain::model::AuthorizationRequest;
use tidegate_domain::oauth::{
    AuthorizationServerMetadata, CORS_HEADERS, Checked, ClientInformation, CodeExchange,
    IssuedCode, OAuthClient, ProtectedResourceMetadata, Registration, RegistrationError,
    TokenError, TokenRequest, TokenResponse, check_authorization, check_registration,
    redirect_uri_allowed, redirect_with, registrable_redirect_uri,
};
use tidegate_domain::site::Origin;

use crate::support::accept;

const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

fn origin() -> Origin {
    Origin::parse("https://tidegate.example.com").unwrap()
}

fn client() -> OAuthClient {
    OAuthClient {
        id: "client_x".to_owned(),
        name: "Claude Code".to_owned(),
        redirect_uris: vec![
            "http://localhost:4567/callback".to_owned(),
            "https://claude.ai/api/mcp/auth_callback".to_owned(),
        ],
    }
}

/// A valid authorization request, with `edit` applied to its JSON (as the consent page sends
/// it); a null removes a parameter.
fn request(edit: Value) -> AuthorizationRequest {
    let mut request = json!({
        "clientId": "client_x",
        "redirectUri": "http://localhost:4567/callback",
        "responseType": "code",
        "codeChallenge": CHALLENGE,
        "codeChallengeMethod": "S256",
        "state": "xyz",
        "resource": "https://tidegate.example.com/mcp",
    });
    let Value::Object(edit) = edit else {
        panic!("an edit is an object")
    };
    for (key, value) in edit {
        request[key] = value;
    }
    accept(&request.to_string())
}

#[test]
fn https_http_to_this_machine_and_an_apps_own_scheme_may_be_registered() {
    let at_most = format!("https://example.com/{}", "a".repeat(1980));
    assert_eq!(at_most.chars().count(), 2000);
    for uri in [
        "https://claude.ai/api/mcp/auth_callback",
        "http://localhost:33418/callback",
        "http://127.0.0.1/callback",
        "http://[::1]:8080/",
        "cursor://anysphere.cursor-retrieval/oauth/callback",
        "com.example.app:/oauth",
        // As the WHATWG URL standard reads them: an upper case scheme and host, and an IPv4
        // address in another notation.
        "HTTP://LOCALHOST/",
        "http://0x7f.1/",
        &at_most,
    ] {
        assert!(registrable_redirect_uri(uri), "{uri} should be registrable");
    }
}

#[test]
fn http_elsewhere_fragments_and_schemes_that_run_in_the_browser_may_not_be_registered() {
    let too_long = format!("https://example.com/{}", "a".repeat(2000));
    for uri in [
        "http://evil.example.com/callback",
        "http://localhost.evil.example.com/",
        "http://localhost./",
        "https://claude.ai/callback#fragment",
        "https://claude.ai/callback#",
        "javascript:alert(1)",
        "JavaScript:alert(1)",
        "data:text/html,hi",
        "file:///etc/passwd",
        "vbscript:msgbox",
        "blob:https://claude.ai/x",
        "about:blank",
        "not a url",
        "",
        &too_long,
    ] {
        assert!(
            !registrable_redirect_uri(uri),
            "{uri} should not be registrable"
        );
    }
}

#[test]
fn a_registered_address_matches_exactly() {
    let registered = client().redirect_uris;
    assert!(redirect_uri_allowed(
        &registered,
        "https://claude.ai/api/mcp/auth_callback"
    ));
    assert!(!redirect_uri_allowed(
        &registered,
        "https://claude.ai/api/mcp/other"
    ));
    assert!(!redirect_uri_allowed(
        &registered,
        "https://claude.ai/api/mcp/auth_callback?x=1"
    ));
    assert!(!redirect_uri_allowed(&registered, "not a url"));
    assert!(!redirect_uri_allowed(
        &[],
        "https://claude.ai/api/mcp/auth_callback"
    ));
}

#[test]
fn a_loopback_address_may_change_only_its_port() {
    #[track_caller]
    fn check(registered: &[String], given: &str, expected: bool) {
        assert_eq!(
            redirect_uri_allowed(registered, given),
            expected,
            "{given} against {registered:?}"
        );
    }
    let registered = vec!["http://localhost:4567/callback".to_owned()];
    check(&registered, "http://localhost:9999/callback", true);
    check(&registered, "http://localhost/callback", true);
    check(&registered, "http://localhost:9999/callback?", true);
    check(
        &registered,
        "http://user:pass@localhost:9999/callback",
        true,
    );
    check(&registered, "http://127.0.0.1:4567/callback", false);
    check(&registered, "http://localhost:9999/other", false);
    check(&registered, "http://localhost:9999/callback?x=1", false);
    check(&registered, "http://localhost:9999/callback#x", false);
    check(&registered, "https://localhost:4567/callback", false);
    check(
        &["http://[::1]:1/cb?a=1".to_owned()],
        "http://[::1]:2/cb?a=1",
        true,
    );
    check(
        &["https://example.com:443/cb".to_owned()],
        "https://example.com:8443/cb",
        false,
    );
    check(
        &["http://evil.example.com:1/cb".to_owned()],
        "http://evil.example.com:2/cb",
        false,
    );
}

#[test]
fn a_client_is_named_after_itself_trimmed_or_as_an_agent() {
    #[track_caller]
    fn name_of(body: &Value) -> String {
        check_registration(body.to_string().as_bytes())
            .unwrap()
            .name
    }
    let uris = json!(["http://localhost/cb"]);
    assert_eq!(
        check_registration(
            json!({ "redirect_uris": uris, "client_name": " Claude Code " })
                .to_string()
                .as_bytes()
        ),
        Ok(Registration {
            name: "Claude Code".to_owned(),
            redirect_uris: vec!["http://localhost/cb".to_owned()],
        })
    );
    assert_eq!(name_of(&json!({ "redirect_uris": uris })), "An agent");
    assert_eq!(
        name_of(&json!({ "redirect_uris": uris, "client_name": " \n " })),
        "An agent"
    );
    // A long name is cut to 200 characters, never mid-character.
    let long = "é".repeat(250);
    assert_eq!(
        name_of(&json!({ "redirect_uris": uris, "client_name": long })),
        "é".repeat(200)
    );
    // Other metadata, which agents send, is ignored.
    assert_eq!(
        name_of(&json!({
            "redirect_uris": uris,
            "client_name": "Cursor",
            "token_endpoint_auth_method": "client_secret_basic",
            "grant_types": ["authorization_code"],
        })),
        "Cursor"
    );
}

#[test]
fn a_client_with_no_addresses_too_many_or_malformed_metadata_is_refused() {
    let ten: Vec<String> = (0..10).map(|n| format!("http://localhost:{n}/")).collect();
    let eleven: Vec<String> = (0..11).map(|n| format!("http://localhost:{n}/")).collect();
    assert!(check_registration(json!({ "redirect_uris": ten }).to_string().as_bytes()).is_ok());
    for body in [
        json!({}).to_string(),
        json!({ "redirect_uris": [] }).to_string(),
        json!({ "redirect_uris": eleven }).to_string(),
        json!({ "redirect_uris": "http://localhost/" }).to_string(),
        json!({ "redirect_uris": [7] }).to_string(),
        json!({ "redirect_uris": ["http://localhost/"], "client_name": null }).to_string(),
        json!({ "redirect_uris": ["http://localhost/"], "client_name": 7 }).to_string(),
        json!([["http://localhost/"]]).to_string(),
        "redirect_uris=http://localhost/".to_owned(),
        String::new(),
    ] {
        assert_eq!(
            check_registration(body.as_bytes()),
            Err(RegistrationError::InvalidClientMetadata),
            "for {body}"
        );
    }
}

#[test]
fn a_client_is_refused_the_first_address_it_may_not_have() {
    let body = json!({
        "redirect_uris": ["http://localhost/", "http://evil.example.com/", "javascript:x"],
    });
    assert_eq!(
        check_registration(body.to_string().as_bytes()),
        Err(RegistrationError::InvalidRedirectUri {
            uri: "http://evil.example.com/".to_owned(),
        })
    );
}

#[test]
fn a_refused_registration_answers_rfc_7591s_error_quoting_at_most_100_characters() {
    let metadata = RegistrationError::InvalidClientMetadata;
    assert_eq!(metadata.status().as_u16(), 400);
    assert_eq!(
        serde_json::to_string(&metadata.body()).unwrap(),
        r#"{"error":"invalid_client_metadata","error_description":"redirect_uris must list 1 to 10 addresses."}"#
    );
    let long = format!("http://evil.example.com/{}", "é".repeat(200));
    let uri = RegistrationError::InvalidRedirectUri { uri: long.clone() };
    assert_eq!(uri.status().as_u16(), 400);
    let quoted: String = long.chars().take(100).collect();
    assert_eq!(
        uri.body().error_description,
        format!(
            "{quoted} may not be a redirect URI: use HTTPS, HTTP to a loopback address, or an app's own scheme."
        )
    );
    assert_eq!(uri.body().error, "invalid_redirect_uri");
}

#[test]
fn a_registered_client_is_answered_with_its_metadata_in_order() {
    let information = ClientInformation::new(client(), 1_796_245_374);
    assert_eq!(
        serde_json::to_string(&information).unwrap(),
        r#"{"client_id":"client_x","client_id_issued_at":1796245374,"client_name":"Claude Code","redirect_uris":["http://localhost:4567/callback","https://claude.ai/api/mcp/auth_callback"],"grant_types":["authorization_code","refresh_token"],"response_types":["code"],"token_endpoint_auth_method":"none"}"#
    );
}

#[test]
fn a_request_with_pkce_for_the_mcp_endpoint_or_no_resource_is_valid() {
    assert_eq!(
        check_authorization(&request(json!({})), Some(&client()), &origin()),
        Checked::Valid {
            client: client(),
            redirect_uri: "http://localhost:4567/callback".to_owned(),
            code_challenge: CHALLENGE.to_owned(),
            state: Some("xyz".to_owned()),
        }
    );
    let checked = check_authorization(
        &request(
            json!({ "resource": null, "state": null, "redirectUri": "http://localhost:1/callback" }),
        ),
        Some(&client()),
        &origin(),
    );
    assert!(
        matches!(&checked, Checked::Valid { state: None, redirect_uri, .. } if redirect_uri == "http://localhost:1/callback"),
        "{checked:?}"
    );
}

#[test]
fn the_person_is_never_sent_to_an_agent_or_address_it_doesnt_know() {
    assert_eq!(
        check_authorization(&request(json!({})), None, &origin()),
        Checked::Invalid {
            message: "This agent isn't registered with Tidegate. Start signing it in again from the agent.",
        }
    );
    let unknown_address = Checked::Invalid {
        message: "This agent asked to be sent back to an address it didn't register.",
    };
    for edit in [
        json!({ "redirectUri": "https://evil.example.com/" }),
        json!({ "redirectUri": null }),
        // Even when everything else is wrong too: the address is checked first.
        json!({ "redirectUri": "https://evil.example.com/", "responseType": "token" }),
    ] {
        assert_eq!(
            check_authorization(&request(edit.clone()), Some(&client()), &origin()),
            unknown_address,
            "for {edit}"
        );
    }
}

#[test]
fn the_agent_is_told_at_its_own_address_what_else_is_wrong() {
    #[track_caller]
    fn check(edit: &Value, expected: &str) {
        let checked = check_authorization(&request(edit.clone()), Some(&client()), &origin());
        let Checked::Redirect { to } = &checked else {
            panic!("for {edit}: expected a redirect, got {checked:?}")
        };
        assert_eq!(to, expected, "for {edit}");
    }
    let at = "http://localhost:4567/callback?error=";
    let tail = "&state=xyz&iss=https%3A%2F%2Ftidegate.example.com";
    check(
        &json!({ "responseType": "token" }),
        &format!(
            "{at}unsupported_response_type&error_description=Only+the+authorization+code+flow+is+supported.{tail}"
        ),
    );
    let pkce = format!(
        "{at}invalid_request&error_description=PKCE+with+the+S256+method+is+required.{tail}"
    );
    check(&json!({ "codeChallengeMethod": "plain" }), &pkce);
    check(&json!({ "codeChallengeMethod": null }), &pkce);
    check(&json!({ "codeChallenge": null }), &pkce);
    check(&json!({ "codeChallenge": "short" }), &pkce);
    check(&json!({ "codeChallenge": format!("{CHALLENGE}=") }), &pkce);
    let target = format!(
        "{at}invalid_target&error_description=Tidegate+issues+tokens+only+for+https%3A%2F%2Ftidegate.example.com%2Fmcp.{tail}"
    );
    check(
        &json!({ "resource": "https://elsewhere.example.com/mcp" }),
        &target,
    );
    check(&json!({ "resource": "" }), &target);
    // With no state, none is sent back; an empty one is sent back empty.
    check(
        &json!({ "responseType": "token", "state": null }),
        "http://localhost:4567/callback?error=unsupported_response_type&error_description=Only+the+authorization+code+flow+is+supported.&iss=https%3A%2F%2Ftidegate.example.com",
    );
    check(
        &json!({ "responseType": "token", "state": "" }),
        "http://localhost:4567/callback?error=unsupported_response_type&error_description=Only+the+authorization+code+flow+is+supported.&state=&iss=https%3A%2F%2Ftidegate.example.com",
    );
}

#[test]
fn redirecting_sets_each_parameter_as_url_search_params_does() {
    #[track_caller]
    fn check(uri: &str, params: &[(&str, Option<&str>)], expected: &str) {
        assert_eq!(redirect_with(uri, params).unwrap(), expected, "for {uri}");
    }
    check(
        "https://claude.ai/cb",
        &[
            ("code", Some("tgc_x")),
            ("state", None),
            ("iss", Some("https://t.example")),
        ],
        "https://claude.ai/cb?code=tgc_x&iss=https%3A%2F%2Ft.example",
    );
    // A set parameter replaces its first value and drops the rest; the whole query is written
    // again, form-urlencoded.
    check(
        "http://localhost:1/cb?state=old&a=b%20c&state=again&flag",
        &[("state", Some("new")), ("code", Some("a b/~*"))],
        "http://localhost:1/cb?state=new&a=b+c&flag=&code=a+b%2F%7E*",
    );
    // The URI comes back as WHATWG serializes it.
    check(
        "HTTPS://Claude.AI:443",
        &[("error", Some("access_denied"))],
        "https://claude.ai/?error=access_denied",
    );
    check(
        "com.example.app:/oauth",
        &[("code", Some("c"))],
        "com.example.app:/oauth?code=c",
    );
    check(
        "cursor://anysphere.cursor-retrieval/oauth/callback?x=1",
        &[("code", Some("c"))],
        "cursor://anysphere.cursor-retrieval/oauth/callback?x=1&code=c",
    );
    // Nothing to set leaves the query as it was.
    check(
        "https://claude.ai/cb?a=%20",
        &[("state", None)],
        "https://claude.ai/cb?a=%20",
    );
    assert!(redirect_with("not a url", &[("code", Some("c"))]).is_err());
}

/// A form body from its pairs.
fn form(pairs: &[(&str, &str)]) -> Vec<u8> {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer.extend_pairs(pairs);
    serializer.finish().into_bytes()
}

fn parse(pairs: &[(&str, &str)], authorization: Option<&str>) -> Result<TokenRequest, TokenError> {
    TokenRequest::parse(&form(pairs), authorization, &origin())
}

fn client_named(pairs: &[(&str, &str)], authorization: Option<&str>) -> Option<String> {
    let mut pairs = pairs.to_vec();
    pairs.push(("grant_type", "refresh_token"));
    match parse(&pairs, authorization) {
        Ok(TokenRequest::RefreshToken { client, .. }) => Some(client),
        Err(TokenError::InvalidClient) => None,
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn a_token_request_names_its_client_in_the_form_or_as_basics_user() {
    let basic = |credentials: &str| format!("Basic {}", STANDARD.encode(credentials));
    assert_eq!(
        client_named(&[("client_id", "client_x")], None),
        Some("client_x".to_owned())
    );
    // The form wins, even an empty client_id.
    assert_eq!(
        client_named(&[("client_id", "")], Some(&basic("client_y:"))),
        Some(String::new())
    );
    assert_eq!(
        client_named(&[], Some(&basic("client_y:secret"))),
        Some("client_y".to_owned())
    );
    assert_eq!(
        client_named(&[], Some(&basic("client_y"))),
        Some("client_y".to_owned())
    );
    assert_eq!(
        client_named(&[], Some(&basic("client%5Fy:x"))),
        Some("client_y".to_owned())
    );
    // The scheme in any case, the credentials with or without padding.
    assert_eq!(
        client_named(&[], Some("bAsIc Y2xpZW50X3k6")),
        Some("client_y".to_owned())
    );
    assert_eq!(client_named(&[], Some("Basic Y2xpZW50X3k6==")), None);
    assert_eq!(
        client_named(&[], Some("Basic Y2xpZW50X3k")),
        Some("client_y".to_owned())
    );
    for authorization in [
        None,
        Some("Bearer Y2xpZW50X3k6".to_owned()),
        Some("Basic".to_owned()),
        Some("Basic ".to_owned()),
        Some("Basic  Y2xpZW50X3k6".to_owned()),
        Some("Basic Y2xp ZW50X3k6".to_owned()),
        Some("Basic !!!!".to_owned()),
        Some(basic("client%ZZ:x")),
        Some(basic("client%FF:x")),
    ] {
        assert_eq!(
            client_named(&[], authorization.as_deref()),
            None,
            "for {authorization:?}"
        );
    }
}

#[test]
fn a_token_request_is_checked_client_then_resource_then_grant_type() {
    assert_eq!(
        parse(
            &[
                ("resource", "https://elsewhere.example.com/mcp"),
                ("grant_type", "password")
            ],
            None
        ),
        Err(TokenError::InvalidClient)
    );
    assert_eq!(
        parse(
            &[
                ("client_id", "client_x"),
                ("resource", "https://elsewhere.example.com/mcp"),
                ("grant_type", "password")
            ],
            None
        ),
        Err(TokenError::InvalidTarget {
            resource: "https://tidegate.example.com/mcp".to_owned(),
        })
    );
    assert_eq!(
        parse(
            &[
                ("client_id", "client_x"),
                ("resource", ""),
                ("grant_type", "refresh_token")
            ],
            None
        ),
        Err(TokenError::InvalidTarget {
            resource: "https://tidegate.example.com/mcp".to_owned(),
        })
    );
    for grant_type in [Some("password"), Some(""), Some("AUTHORIZATION_CODE"), None] {
        let mut pairs = vec![("client_id", "client_x")];
        pairs.extend(grant_type.map(|grant_type| ("grant_type", grant_type)));
        assert_eq!(
            parse(&pairs, None),
            Err(TokenError::UnsupportedGrantType),
            "for {grant_type:?}"
        );
    }
    assert_eq!(
        parse(
            &[
                ("client_id", "client_x"),
                ("resource", "https://tidegate.example.com/mcp"),
                ("grant_type", "refresh_token"),
                ("refresh_token", "tgr_x")
            ],
            None
        ),
        Ok(TokenRequest::RefreshToken {
            client: "client_x".to_owned(),
            refresh_token: "tgr_x".to_owned(),
        })
    );
    assert_eq!(
        parse(
            &[("client_id", "client_x"), ("grant_type", "refresh_token")],
            None
        ),
        Ok(TokenRequest::RefreshToken {
            client: "client_x".to_owned(),
            refresh_token: String::new(),
        })
    );
}

#[test]
fn a_code_comes_with_a_well_formed_verifier() {
    let exchange = |verifier: Option<&str>| {
        let mut pairs = vec![
            ("client_id", "client_x"),
            ("grant_type", "authorization_code"),
            ("code", "tgc_x"),
        ];
        pairs.extend(verifier.map(|verifier| ("code_verifier", verifier)));
        parse(&pairs, None)
    };
    let longest = "~".repeat(128);
    for verifier in [
        VERIFIER,
        "a.b_c~d-".repeat(6).as_str(),
        &"a".repeat(43),
        &longest,
    ] {
        assert!(
            matches!(
                exchange(Some(verifier)),
                Ok(TokenRequest::AuthorizationCode(_))
            ),
            "for {verifier}"
        );
    }
    let too_long = "a".repeat(129);
    for verifier in [
        None,
        Some(""),
        Some(&"a".repeat(42)),
        Some(too_long.as_str()),
        Some(&format!("{}+", "a".repeat(43))),
    ] {
        assert_eq!(
            exchange(verifier),
            Err(TokenError::InvalidRequest),
            "for {verifier:?}"
        );
    }
}

/// A code exchange as the token endpoint reads it.
fn code_exchange(pairs: &[(&str, &str)]) -> CodeExchange {
    match parse(pairs, None) {
        Ok(TokenRequest::AuthorizationCode(exchange)) => exchange,
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn a_code_is_redeemed_only_by_its_client_address_and_verifier() {
    let exchange = code_exchange(&[
        ("client_id", "client_x"),
        ("grant_type", "authorization_code"),
        ("code", "tgc_the_code"),
        ("redirect_uri", "http://localhost:9999/callback"),
        ("code_verifier", VERIFIER),
    ]);
    assert_eq!(exchange.code, "tgc_the_code");
    let issued = IssuedCode {
        client: "client_x",
        redirect_uri: "http://localhost:9999/callback",
        code_challenge: CHALLENGE,
    };
    assert!(exchange.redeems(issued));
    assert!(!exchange.redeems(IssuedCode {
        client: "client_y",
        ..issued
    }));
    assert!(!exchange.redeems(IssuedCode {
        redirect_uri: "http://localhost:4567/callback",
        ..issued
    }));
    let other_challenge = pkce_challenge(&"a".repeat(43));
    assert!(!exchange.redeems(IssuedCode {
        code_challenge: &other_challenge,
        ..issued
    }));

    // No redirect URI in the request matches none, and no code is an empty one.
    let bare = code_exchange(&[
        ("client_id", "client_x"),
        ("grant_type", "authorization_code"),
        ("code_verifier", VERIFIER),
    ]);
    assert_eq!(bare.code, "");
    assert_eq!(bare.redirect_uri, None);
    assert!(!bare.redeems(issued));
}

#[test]
fn a_refused_token_request_answers_rfc_6749s_error() {
    for (error, status, body) in [
        (
            TokenError::InvalidClient,
            401,
            r#"{"error":"invalid_client","error_description":"Name the client_id."}"#,
        ),
        (
            TokenError::InvalidTarget {
                resource: "https://tidegate.example.com/mcp".to_owned(),
            },
            400,
            r#"{"error":"invalid_target","error_description":"Tokens are only for https://tidegate.example.com/mcp."}"#,
        ),
        (
            TokenError::InvalidRequest,
            400,
            r#"{"error":"invalid_request","error_description":"A PKCE code_verifier is required."}"#,
        ),
        (
            TokenError::InvalidCode,
            400,
            r#"{"error":"invalid_grant","error_description":"The code is not valid for this request."}"#,
        ),
        (
            TokenError::NoLongerMember,
            400,
            r#"{"error":"invalid_grant","error_description":"The person is no longer in the organization."}"#,
        ),
        (
            TokenError::InvalidRefreshToken,
            400,
            r#"{"error":"invalid_grant","error_description":"The refresh token is not valid; sign in again."}"#,
        ),
        (
            TokenError::UnsupportedGrantType,
            400,
            r#"{"error":"unsupported_grant_type","error_description":"Use authorization_code or refresh_token."}"#,
        ),
    ] {
        assert_eq!(error.status().as_u16(), status, "for {error:?}");
        assert_eq!(serde_json::to_string(&error.body()).unwrap(), body);
    }
}

#[test]
fn tokens_are_answered_as_a_bearer_pair_in_order() {
    let access = new_token(TokenKind::Access, &mut rand::rng());
    let refresh = new_token(TokenKind::Refresh, &mut rand::rng());
    assert_eq!(
        serde_json::to_string(&TokenResponse::new(&access, 3600, &refresh)).unwrap(),
        format!(
            r#"{{"access_token":"{}","token_type":"Bearer","expires_in":3600,"refresh_token":"{}"}}"#,
            access.expose(),
            refresh.expose()
        )
    );
}

#[test]
fn the_metadata_says_where_everything_is_in_order() {
    assert_eq!(
        serde_json::to_string(&AuthorizationServerMetadata::new(&origin())).unwrap(),
        r#"{"issuer":"https://tidegate.example.com","authorization_endpoint":"https://tidegate.example.com/oauth/authorize","token_endpoint":"https://tidegate.example.com/oauth/token","registration_endpoint":"https://tidegate.example.com/oauth/register","response_types_supported":["code"],"grant_types_supported":["authorization_code","refresh_token"],"code_challenge_methods_supported":["S256"],"token_endpoint_auth_methods_supported":["none"],"authorization_response_iss_parameter_supported":true}"#
    );
    assert_eq!(
        serde_json::to_string(&ProtectedResourceMetadata::new(&origin())).unwrap(),
        r#"{"resource":"https://tidegate.example.com/mcp","resource_name":"Tidegate","authorization_servers":["https://tidegate.example.com"],"bearer_methods_supported":["header"]}"#
    );
}

#[test]
fn any_sites_script_may_call_the_oauth_endpoints() {
    assert_eq!(
        CORS_HEADERS,
        [
            ("access-control-allow-origin", "*"),
            ("access-control-allow-methods", "GET, POST, OPTIONS"),
            (
                "access-control-allow-headers",
                "authorization, content-type, mcp-protocol-version"
            ),
            ("access-control-max-age", "86400"),
        ]
    );
}
