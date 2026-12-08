//! Signing in with GitHub, the pure half: the authorization URL, the token request's form, and
//! reading the answers of GitHub's token endpoint and API. The HTTP half is in `server_github`.

use std::collections::HashMap;

use serde_json::json;
use tidegate_domain::github::{
    GitHubAccount, GitHubFailure, GitHubProvider, noreply_pattern, read_token_response, read_user,
    token_request_form,
};
use tidegate_domain::model::SignInProvider;
use tidegate_domain::policy::ProviderAccount;
use tidegate_domain::site::Origin;

const CLIENT: &str = "Ov23liClient";

fn github() -> GitHubProvider {
    GitHubProvider::github(CLIENT.to_owned(), "the-secret".to_owned())
}

fn body(value: &serde_json::Value) -> Vec<u8> {
    value.to_string().into_bytes()
}

#[test]
fn sends_the_person_to_github_with_pkce_and_no_scope() {
    let url = github().authorization_url(
        "https://tidegate.example.com/auth/github/callback",
        "the-state",
        "the-challenge",
    );

    assert_eq!(
        url.as_str().split('?').next(),
        Some("https://github.com/login/oauth/authorize")
    );
    let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(
        query,
        HashMap::from(
            [
                ("client_id", CLIENT),
                (
                    "redirect_uri",
                    "https://tidegate.example.com/auth/github/callback"
                ),
                ("state", "the-state"),
                ("code_challenge", "the-challenge"),
                ("code_challenge_method", "S256"),
            ]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
        )
    );
}

#[test]
fn the_stand_in_serves_githubs_paths_from_its_own_origin() {
    let origin = Origin::parse("http://127.0.0.1:9000").unwrap();
    let stand_in =
        GitHubProvider::stand_in(&origin, CLIENT.to_owned(), "the-secret".to_owned()).unwrap();
    assert_eq!(
        stand_in.authorization_endpoint.as_str(),
        "http://127.0.0.1:9000/login/oauth/authorize"
    );
    assert_eq!(
        stand_in.token_endpoint.as_str(),
        "http://127.0.0.1:9000/login/oauth/access_token"
    );
    assert_eq!(
        stand_in.user_endpoint.as_str(),
        "http://127.0.0.1:9000/user"
    );
}

#[test]
fn trades_the_code_with_the_secret_and_verifier() {
    let form = token_request_form(
        &github(),
        "the-code",
        "https://tidegate.example.com/auth/github/callback",
        "the-verifier",
    );
    assert_eq!(
        form,
        [
            ("client_id", CLIENT.to_owned()),
            ("client_secret", "the-secret".to_owned()),
            ("code", "the-code".to_owned()),
            (
                "redirect_uri",
                "https://tidegate.example.com/auth/github/callback".to_owned()
            ),
            ("code_verifier", "the-verifier".to_owned()),
        ]
    );
}

#[test]
fn reads_the_access_token_and_never_shows_it() {
    let token = read_token_response(
        200,
        &body(
            &json!({ "access_token": "gho_abc123", "token_type": "bearer", "scope": "user:email" }),
        ),
    )
    .unwrap();
    assert_eq!(token.expose(), "gho_abc123");
    assert!(!format!("{token:?}").contains("gho_abc123"));
}

#[test]
fn a_200_that_names_an_error_is_a_refusal() {
    // GitHub's answer to a code it won't trade: a 200, with the error in the body.
    let refusal = read_token_response(
        200,
        &body(&json!({
            "error": "bad_verification_code",
            "error_description": "The code passed is incorrect or expired.",
            "error_uri": "https://docs.github.com/apps/troubleshooting",
        })),
    )
    .unwrap_err();
    assert_eq!(
        refusal,
        GitHubFailure::TokenRefused("bad_verification_code".to_owned())
    );
    assert_eq!(
        refusal.to_string(),
        "GitHub refused the code: bad_verification_code"
    );
    // An error wins over a token beside it.
    assert_eq!(
        read_token_response(
            200,
            &body(&json!({ "error": "incorrect_client_credentials", "access_token": "gho_x" }))
        )
        .unwrap_err(),
        GitHubFailure::TokenRefused("incorrect_client_credentials".to_owned())
    );
    // Only the code's own characters reach the log.
    assert_eq!(
        read_token_response(200, &body(&json!({ "error": "bad code\n<script>" })))
            .unwrap_err()
            .to_string(),
        "GitHub refused the code: badcodescript"
    );
    assert_eq!(
        read_token_response(200, &body(&json!({ "error": "" })))
            .unwrap_err()
            .to_string(),
        "GitHub refused the code: an unnamed error"
    );
}

#[test]
fn an_answer_without_a_usable_token_is_refused() {
    for (status, answer, failure) in [
        (401, json!({}), GitHubFailure::TokenStatus(401)),
        (
            302,
            json!({ "access_token": "gho_x" }),
            GitHubFailure::TokenStatus(302),
        ),
        (200, json!({}), GitHubFailure::NoAccessToken),
        (
            200,
            json!({ "access_token": "" }),
            GitHubFailure::NoAccessToken,
        ),
        (
            200,
            json!({ "access_token": "gho x" }),
            GitHubFailure::NoAccessToken,
        ),
        (
            200,
            json!({ "access_token": 12 }),
            GitHubFailure::NoAccessToken,
        ),
        (200, json!("gho_x"), GitHubFailure::NoAccessToken),
    ] {
        assert_eq!(
            read_token_response(status, &body(&answer)).unwrap_err(),
            failure,
            "{status} {answer}"
        );
    }
    assert_eq!(
        read_token_response(200, b"access_token=gho_x&scope=user%3Aemail").unwrap_err(),
        GitHubFailure::NoAccessToken
    );
}

#[test]
fn the_account_is_its_numeric_id_never_its_login() {
    let user = read_user(
        200,
        &body(
            &json!({ "id": 583_231, "login": "OctoCat", "name": "The Octocat", "email": "x@y.z" }),
        ),
    )
    .unwrap();
    assert_eq!(
        user,
        GitHubAccount {
            subject: "583231".to_owned(),
            login: "octocat".to_owned(),
            name: Some("The Octocat".to_owned()),
        }
    );
    // An account with no name set has none, not its login.
    for name in [json!(null), json!(""), json!("  ")] {
        let user = read_user(
            200,
            &body(&json!({ "id": 1, "login": "octocat", "name": name })),
        )
        .unwrap();
        assert_eq!(user.name, None, "{name}");
    }
    assert_eq!(
        read_user(200, &body(&json!({ "id": 1, "login": "octocat" })))
            .unwrap()
            .name,
        None
    );
}

#[test]
fn a_user_answer_without_an_id_is_refused() {
    for (status, answer, failure) in [
        (401, json!({}), GitHubFailure::UserStatus(401)),
        (200, json!({ "login": "octocat" }), GitHubFailure::NoUser),
        (
            200,
            json!({ "id": "583231", "login": "octocat" }),
            GitHubFailure::NoUser,
        ),
        (
            200,
            json!({ "id": -1, "login": "a" }),
            GitHubFailure::NoUser,
        ),
        (200, json!({ "id": 0, "login": "a" }), GitHubFailure::NoUser),
        (
            200,
            json!({ "id": 1.5, "login": "a" }),
            GitHubFailure::NoUser,
        ),
        (
            200,
            json!({ "id": 1, "login": "a", "name": 7 }),
            GitHubFailure::NoUser,
        ),
        // A login not of GitHub's form: none, empty, too long, or with what GitHub never allows.
        (200, json!({ "id": 1 }), GitHubFailure::NoUser),
        (200, json!({ "id": 1, "login": "" }), GitHubFailure::NoUser),
        (
            200,
            json!({ "id": 1, "login": "a".repeat(40) }),
            GitHubFailure::NoUser,
        ),
        (
            200,
            json!({ "id": 1, "login": "a@b" }),
            GitHubFailure::NoUser,
        ),
        (
            200,
            json!({ "id": 1, "login": "a+b" }),
            GitHubFailure::NoUser,
        ),
    ] {
        assert_eq!(
            read_user(status, &body(&answer)).unwrap_err(),
            failure,
            "{status} {answer}"
        );
    }
}

#[test]
fn the_accounts_email_is_its_no_reply_address_for_its_login() {
    let account = GitHubAccount {
        subject: "583231".to_owned(),
        login: "ada-l".to_owned(),
        name: None,
    };
    assert_eq!(account.email(), "583231+ada-l@users.noreply.github.com");
    assert_eq!(
        noreply_pattern(&account.subject),
        "583231+%@users.noreply.github.com"
    );
    assert_eq!(
        ProviderAccount::from(account),
        ProviderAccount {
            provider: SignInProvider::GitHub,
            subject: "583231".to_owned(),
            email: "583231+ada-l@users.noreply.github.com".to_owned(),
            name: None,
            hosted_domain: None,
        }
    );
    // A login of the longest, and every character GitHub allows, still makes an address.
    let longest = GitHubAccount {
        subject: "1".to_owned(),
        login: "a-".repeat(19) + "z",
        name: None,
    };
    assert!(tidegate_domain::ids::Email::parse(&longest.email()).is_ok());
}

#[test]
fn every_failure_reads_as_the_operating_guide_quotes_it() {
    for (failure, text) in [
        (
            GitHubFailure::TokenStatus(500),
            "GitHub's token endpoint answered 500",
        ),
        (
            GitHubFailure::NoAccessToken,
            "GitHub's token endpoint returned no access token",
        ),
        (
            GitHubFailure::UserStatus(401),
            "GitHub's user endpoint answered 401",
        ),
        (
            GitHubFailure::NoUser,
            "GitHub's user endpoint returned no account id and login",
        ),
    ] {
        assert_eq!(failure.to_string(), text);
    }
}
