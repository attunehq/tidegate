//! Signing in with Google, the pure half: the authorization URL, the token request's form, and
//! checking the token endpoint's answer. The HTTP half is in `server_google`.

use base64::Engine as _;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use serde_json::{Map, Value, json};
use tidegate_domain::google::{
    ExchangeFailure, GoogleAccount, IdentityProvider, is_authoritative, validate_token_response,
};
use tidegate_domain::num::Timestamp;

/// 2026-12-01T00:00Z.
const NOW: i64 = 1_796_083_200_000;
const CLIENT: &str = "client.apps.googleusercontent.com";

fn now() -> Timestamp {
    Timestamp::try_from(NOW).unwrap()
}

fn google() -> IdentityProvider {
    IdentityProvider::google(CLIENT.to_owned(), "secret".to_owned())
}

/// The claims of an ID token Tidegate accepts, for Ada, valid for an hour.
fn claims() -> Map<String, Value> {
    let Value::Object(claims) = json!({
        "iss": "https://accounts.google.com",
        "aud": CLIENT,
        "exp": NOW / 1000 + 3600,
        "sub": "1234567890",
        "email": "Ada@Example.com",
        "email_verified": true,
        "name": "Ada Lovelace",
    }) else {
        unreachable!()
    };
    claims
}

/// The token endpoint's answer: an ID token with `claims` as its payload, and an access token
/// Tidegate ignores.
fn answer(claims: &Map<String, Value>) -> Vec<u8> {
    let segment = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
    let id_token = format!(
        "{}.{}.signature",
        segment(&json!({ "alg": "RS256" })),
        segment(&Value::Object(claims.clone()))
    );
    json!({ "id_token": id_token, "access_token": "ya29" })
        .to_string()
        .into_bytes()
}

/// What a 200 answer with the default claims, edited by `edit`, comes to.
fn validate(edit: impl FnOnce(&mut Map<String, Value>)) -> Result<GoogleAccount, ExchangeFailure> {
    let mut claims = claims();
    edit(&mut claims);
    validate_token_response(200, &answer(&claims), &google(), now())
}

#[test]
fn a_provider_never_shows_its_secret_in_debug_output() {
    let provider = IdentityProvider::google(CLIENT.to_owned(), "hunter2".to_owned());
    assert!(!format!("{provider:?}").contains("hunter2"));
}

#[test]
fn the_authorization_url_asks_for_the_persons_identity_with_pkce_back_to_the_callback() {
    let url = google().authorization_url(
        "https://tidegate.example.com/auth/callback",
        "state",
        "challenge",
    );
    assert_eq!(
        url.as_str(),
        "https://accounts.google.com/o/oauth2/v2/auth?client_id=client.apps.googleusercontent.com\
         &redirect_uri=https%3A%2F%2Ftidegate.example.com%2Fauth%2Fcallback&response_type=code\
         &scope=openid+email+profile&state=state&code_challenge=challenge\
         &code_challenge_method=S256&prompt=select_account"
    );
}

#[test]
fn the_authorization_url_replaces_any_query_the_endpoint_has() {
    let mut provider = google();
    provider.authorization_endpoint = "http://127.0.0.1:4000/authorize?stale=1".parse().unwrap();
    let url = provider.authorization_url("http://127.0.0.1:3000/auth/callback", "s", "c");
    assert_eq!(
        url.as_str(),
        "http://127.0.0.1:4000/authorize?client_id=client.apps.googleusercontent.com\
         &redirect_uri=http%3A%2F%2F127.0.0.1%3A3000%2Fauth%2Fcallback&response_type=code\
         &scope=openid+email+profile&state=s&code_challenge=c&code_challenge_method=S256\
         &prompt=select_account"
    );
}

#[test]
fn an_id_token_names_the_account_with_its_email_in_lower_case() {
    assert_eq!(
        validate(|_| {}),
        Ok(GoogleAccount {
            subject: "1234567890".to_owned(),
            email: "ada@example.com".to_owned(),
            name: Some("Ada Lovelace".to_owned()),
            hosted_domain: None,
        })
    );
}

#[test]
fn either_issuer_spelling_is_google_and_a_name_is_optional() {
    let account = validate(|claims| {
        claims.insert("iss".to_owned(), json!("accounts.google.com"));
        claims.remove("name");
    })
    .unwrap();
    assert_eq!(account.name, None);
}

#[test]
fn a_workspace_accounts_hosted_domain_is_carried_in_lower_case_and_a_null_one_is_refused() {
    let account = validate(|claims| {
        claims.insert("hd".to_owned(), json!("Example.COM"));
    })
    .unwrap();
    assert_eq!(account.hosted_domain.as_deref(), Some("example.com"));
    // A consumer account has none.
    assert_eq!(validate(|_| {}).unwrap().hosted_domain, None);
    assert_eq!(
        validate(|claims| {
            claims.insert("hd".to_owned(), json!(null));
        }),
        Err(ExchangeFailure::MissingClaim)
    );
}

#[test]
fn an_id_token_for_another_client_from_another_issuer_expired_or_unverified_is_refused() {
    #[track_caller]
    fn check(edit: impl FnOnce(&mut Map<String, Value>), expected: ExchangeFailure) {
        assert_eq!(validate(edit), Err(expected));
    }
    check(
        |claims| {
            claims.insert("aud".to_owned(), json!("someone-else"));
        },
        ExchangeFailure::OtherClient,
    );
    check(
        |claims| {
            claims.insert("iss".to_owned(), json!("https://evil.example.com"));
        },
        ExchangeFailure::OtherIssuer,
    );
    // Expiring at this very second is expired; a millisecond later is not.
    check(
        |claims| {
            claims.insert("exp".to_owned(), json!(NOW / 1000));
        },
        ExchangeFailure::Expired,
    );
    assert!(
        validate(|claims| {
            claims.insert("exp".to_owned(), json!(1_796_083_200.001));
        })
        .is_ok()
    );
    check(
        |claims| {
            claims.insert("email_verified".to_owned(), json!(false));
        },
        ExchangeFailure::EmailNotVerified,
    );
}

#[test]
fn the_issuer_is_checked_before_the_audience_and_the_audience_before_expiry() {
    let failure = validate(|claims| {
        claims.insert("iss".to_owned(), json!("https://evil.example.com"));
        claims.insert("aud".to_owned(), json!("someone-else"));
        claims.insert("exp".to_owned(), json!(0));
    });
    assert_eq!(failure, Err(ExchangeFailure::OtherIssuer));
    let failure = validate(|claims| {
        claims.insert("aud".to_owned(), json!("someone-else"));
        claims.insert("exp".to_owned(), json!(0));
        claims.insert("email_verified".to_owned(), json!(false));
    });
    assert_eq!(failure, Err(ExchangeFailure::OtherClient));
}

#[test]
fn a_claim_missing_or_of_another_type_is_a_missing_claim() {
    for claim in ["iss", "aud", "exp", "sub", "email", "email_verified"] {
        let failure = validate(|claims| {
            claims.remove(claim);
        });
        assert_eq!(
            failure,
            Err(ExchangeFailure::MissingClaim),
            "without {claim}"
        );
    }
    for (label, claim, value) in [
        ("an audience list", "aud", json!([CLIENT])),
        ("a verified string", "email_verified", json!("true")),
        ("a null name", "name", json!(null)),
        ("a numeric subject", "sub", json!(1_234_567_890)),
        ("a string expiry", "exp", json!("1796086800")),
        ("an empty subject", "sub", json!("")),
        ("a 256-character subject", "sub", json!("é".repeat(256))),
    ] {
        let failure = validate(|claims| {
            claims.insert(claim.to_owned(), value);
        });
        assert_eq!(failure, Err(ExchangeFailure::MissingClaim), "for {label}");
    }
}

#[test]
fn a_subject_may_be_255_characters_counted_as_characters() {
    let account = validate(|claims| {
        claims.insert("sub".to_owned(), json!("é".repeat(255)));
    })
    .unwrap();
    assert_eq!(account.subject.chars().count(), 255);
}

#[test]
fn the_payload_may_be_padded_base64url() {
    let payload = URL_SAFE.encode(Value::Object(claims()).to_string());
    assert!(payload.ends_with('='), "the vector must carry padding");
    let body = json!({ "id_token": format!("e30.{payload}.sig") }).to_string();
    assert!(validate_token_response(200, body.as_bytes(), &google(), now()).is_ok());
}

#[test]
fn an_answer_that_is_not_a_jwt_is_refused_by_what_is_wrong() {
    #[track_caller]
    fn check(status: u16, body: &str, expected: ExchangeFailure) {
        assert_eq!(
            validate_token_response(status, body.as_bytes(), &google(), now()),
            Err(expected)
        );
    }
    check(
        400,
        r#"{"error":"invalid_grant"}"#,
        ExchangeFailure::Status(400),
    );
    check(302, "", ExchangeFailure::Status(302));
    check(200, "not json", ExchangeFailure::NoIdToken);
    check(
        200,
        r#"{"access_token":"ya29"}"#,
        ExchangeFailure::NoIdToken,
    );
    check(200, r#"{"id_token":7}"#, ExchangeFailure::NoIdToken);
    check(200, r#"{"id_token":"opaque"}"#, ExchangeFailure::NotAJwt);
    check(
        200,
        r#"{"id_token":"a.!!!.c"}"#,
        ExchangeFailure::MissingClaim,
    );
    // Standard base64's `+` and `/` are not base64url.
    check(
        200,
        r#"{"id_token":"a.e+/9.c"}"#,
        ExchangeFailure::MissingClaim,
    );
    check(
        200,
        r#"{"id_token":"a.bm90IGpzb24.c"}"#,
        ExchangeFailure::MissingClaim,
    );
}

#[test]
fn google_is_authoritative_for_gmail_addresses_and_workspace_accounts_alone() {
    for (email, hosted_domain, authoritative) in [
        ("ada@gmail.com", None, true),
        ("ada@example.com", Some("example.com"), true),
        // A Workspace names its primary domain, and may hold others.
        ("ada@example.net", Some("example.com"), true),
        ("ada@example.com", None, false),
        ("ada@example.com", Some(""), false),
        ("ada@notgmail.com", None, false),
        ("ada@gmail.com.example.com", None, false),
    ] {
        assert_eq!(
            is_authoritative(email, hosted_domain),
            authoritative,
            "{email}, {hosted_domain:?}"
        );
    }
}
