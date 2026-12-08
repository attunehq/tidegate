//! Signing people in with GitHub: its endpoints, the authorization URL, and reading the answers
//! of its token endpoint and API. The HTTP calls are the server's (`crates/server/src/github.rs`).
//!
//! GitHub is an OAuth 2.0 provider, not an `OpenID Connect` one: it issues no ID token. The server
//! trades the code (with its PKCE verifier and Tidegate's client secret) for an access token,
//! and asks GitHub's API whose token it is (`/user`). The account's numeric id is its subject,
//! never its login: a login can be renamed, and then claimed by someone else. The access token
//! serves that one read and is dropped; it is never stored or logged.
//!
//! The account's email is GitHub's own no-reply address for it, never an address its owner
//! added: GitHub checks an added address once, when it is added, and never again, so an address
//! someone has since lost stays verified on their account. A no-reply address is the one GitHub
//! can vouch for, and every account has one.

use std::fmt;

use serde::Deserialize;
use url::Url;

use crate::ids::GitHubLogin;
use crate::site::Origin;

/// GitHub, or the dev stand-in for it: where people sign in, where the code is traded, and the
/// API read that says who signed in. A plain struct, so tests and `pnpm dev` can point it at
/// their own.
#[derive(Clone)]
pub struct GitHubProvider {
    /// Where the person is sent to sign in.
    pub authorization_endpoint: Url,
    /// Where the server trades the code for an access token.
    pub token_endpoint: Url,
    /// The account the access token belongs to.
    pub user_endpoint: Url,
    /// Where an account is found by its login (`<this><login>`), with Tidegate's client id and
    /// secret, when an admin adds a person by their GitHub account. Ends in `/`.
    pub users_endpoint: Url,
    /// Tidegate's OAuth App client id at GitHub.
    pub client_id: String,
    /// Tidegate's OAuth App client secret at GitHub. `Debug` hides it.
    pub client_secret: String,
}

impl fmt::Debug for GitHubProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubProvider")
            .field(
                "authorization_endpoint",
                &self.authorization_endpoint.as_str(),
            )
            .field("token_endpoint", &self.token_endpoint.as_str())
            .field("user_endpoint", &self.user_endpoint.as_str())
            .field("users_endpoint", &self.users_endpoint.as_str())
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .finish()
    }
}

impl GitHubProvider {
    /// GitHub, with Tidegate's OAuth App client id and secret there.
    pub fn github(client_id: String, client_secret: String) -> Self {
        Self {
            authorization_endpoint: fixed_url("https://github.com/login/oauth/authorize"),
            token_endpoint: fixed_url("https://github.com/login/oauth/access_token"),
            user_endpoint: fixed_url("https://api.github.com/user"),
            users_endpoint: fixed_url("https://api.github.com/users/"),
            client_id,
            client_secret,
        }
    }

    /// The dev stand-in for GitHub (`tools/dev-identity.ts`) at `origin`, which serves GitHub's
    /// paths, its API's included, from that one origin.
    pub fn stand_in(
        origin: &Origin,
        client_id: String,
        client_secret: String,
    ) -> Result<Self, url::ParseError> {
        Ok(Self {
            authorization_endpoint: Url::parse(&format!("{origin}/login/oauth/authorize"))?,
            token_endpoint: Url::parse(&format!("{origin}/login/oauth/access_token"))?,
            user_endpoint: Url::parse(&format!("{origin}/user"))?,
            users_endpoint: Url::parse(&format!("{origin}/users/"))?,
            client_id,
            client_secret,
        })
    }

    /// Where to send a person to sign in: the authorization endpoint with Tidegate's client id,
    /// the callback URI, `state`, and the PKCE challenge, and no scope: the account's id, login,
    /// and name are public, so Tidegate asks for nothing more. The endpoint's own
    /// query, if it has one, is replaced.
    pub fn authorization_url(&self, redirect_uri: &str, state: &str, code_challenge: &str) -> Url {
        let mut url = self.authorization_endpoint.clone();
        url.query_pairs_mut()
            .clear()
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("state", state)
            .append_pair("code_challenge", code_challenge)
            .append_pair("code_challenge_method", "S256");
        url
    }
}

impl GitHubProvider {
    /// Where the account with `login` is found: the users endpoint with the login after it, which
    /// [`GitHubLogin`]'s rule keeps to one path segment.
    pub fn account_url(&self, login: &GitHubLogin) -> Url {
        let mut url = self.users_endpoint.clone();
        url.set_query(None);
        if let Ok(mut segments) = url.path_segments_mut() {
            segments.pop_if_empty().push(login.as_str());
        }
        url
    }
}

/// One of GitHub's fixed endpoints, written as a literal above.
fn fixed_url(text: &'static str) -> Url {
    match Url::parse(text) {
        Ok(url) => url,
        // Only the literal URLs above reach here, and they parse (a test builds `github`).
        Err(error) => unreachable!("{text} is not a URL: {error}"),
    }
}

/// The domain of GitHub's no-reply addresses.
pub const NOREPLY_DOMAIN: &str = "users.noreply.github.com";

/// Whether `text` has a GitHub login's form, in any case: 1 to 39 letters, digits, and hyphens.
pub(crate) fn is_login(text: &str) -> bool {
    (1..=39).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The GitHub account a person signed in with, as GitHub's API names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitHubAccount {
    /// The account's numeric id, in decimal: its stable id, which no rename changes.
    pub subject: String,
    /// Its login, in lower case: letters, digits, and hyphens. Its owner may rename it.
    pub login: String,
    /// The account's name, if it has set one.
    pub name: Option<String>,
}

impl GitHubAccount {
    /// Its email: GitHub's no-reply address for it, `<id>+<login>@users.noreply.github.com`.
    pub fn email(&self) -> String {
        format!("{}+{}@{NOREPLY_DOMAIN}", self.subject, self.login)
    }
}

/// The SQL `LIKE` pattern every no-reply address of the account whose id is `subject` matches,
/// whatever its login was then: `<id>+%@users.noreply.github.com`. A GitHub id is digits, so it
/// holds no wildcard.
pub fn noreply_pattern(subject: &str) -> String {
    format!("{subject}+%@{NOREPLY_DOMAIN}")
}

/// An access token GitHub issued: used for the API read, then dropped. `Debug` hides it,
/// and it has no `Display`, so it can't reach a log by accident.
pub struct AccessToken(String);

impl AccessToken {
    /// The token, for the `Authorization` header of the API read.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccessToken(<redacted>)")
    }
}

/// Why GitHub's answer couldn't be used. Its `Display` is the reason the log records
/// (`docs/operating.md` quotes them).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitHubFailure {
    /// `GitHub's token endpoint answered <status>`.
    TokenStatus(u16),
    /// `GitHub refused the code: <error>`: a 200 whose body names an OAuth error, as GitHub
    /// answers a code it won't trade (`bad_verification_code`, `incorrect_client_credentials`,
    /// `redirect_uri_mismatch`, ...). Only the error's code is kept, never its description.
    TokenRefused(String),
    /// `GitHub's token endpoint returned no access token`.
    NoAccessToken,
    /// `GitHub's user endpoint answered <status>`.
    UserStatus(u16),
    /// `GitHub's user endpoint returned no account id and login`.
    NoUser,
    /// `GitHub's users endpoint answered <status>`: finding an account by its login.
    UsersStatus(u16),
}

impl fmt::Display for GitHubFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TokenStatus(status) => write!(f, "GitHub's token endpoint answered {status}"),
            Self::TokenRefused(error) => write!(f, "GitHub refused the code: {error}"),
            Self::NoAccessToken => f.write_str("GitHub's token endpoint returned no access token"),
            Self::UserStatus(status) => write!(f, "GitHub's user endpoint answered {status}"),
            Self::NoUser => f.write_str("GitHub's user endpoint returned no account id and login"),
            Self::UsersStatus(status) => write!(f, "GitHub's users endpoint answered {status}"),
        }
    }
}

/// The form to POST to the token endpoint, in order: `client_id`, `client_secret`, `code`,
/// `redirect_uri`, `code_verifier`.
pub fn token_request_form(
    provider: &GitHubProvider,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Vec<(&'static str, String)> {
    vec![
        ("client_id", provider.client_id.clone()),
        ("client_secret", provider.client_secret.clone()),
        ("code", code.to_owned()),
        ("redirect_uri", redirect_uri.to_owned()),
        ("code_verifier", verifier.to_owned()),
    ]
}

/// The access token the token endpoint's answer carries, or why there is none.
///
/// GitHub answers a code it won't trade with a 200 whose body names the error, not with a 4xx, so
/// a body with an `error` is a refusal whatever else it holds. A token must be visible ASCII, as
/// a header carries it.
pub fn read_token_response(status: u16, body: &[u8]) -> Result<AccessToken, GitHubFailure> {
    if !(200..300).contains(&status) {
        return Err(GitHubFailure::TokenStatus(status));
    }
    let Ok(response) = serde_json::from_slice::<TokenResponse>(body) else {
        return Err(GitHubFailure::NoAccessToken);
    };
    if let Some(error) = response.error {
        return Err(GitHubFailure::TokenRefused(error_code(&error)));
    }
    match response.access_token {
        Some(token) if !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()) => {
            Ok(AccessToken(token))
        }
        Some(_) | None => Err(GitHubFailure::NoAccessToken),
    }
}

/// The user endpoint's answer: the account's id, login, and name. The id must be a whole number
/// above zero, and the login GitHub's form: 1 to 39 letters, digits, and hyphens.
pub fn read_user(status: u16, body: &[u8]) -> Result<GitHubAccount, GitHubFailure> {
    if !(200..300).contains(&status) {
        return Err(GitHubFailure::UserStatus(status));
    }
    let user: UserResponse = serde_json::from_slice(body).map_err(|_json| GitHubFailure::NoUser)?;
    account_of(user).ok_or(GitHubFailure::NoUser)
}

/// The users endpoint's answer for a login: the person's account it names, `None` if GitHub has
/// no account by that login (404) or the account isn't a person's (an organization's, which no
/// one signs in as), or why the answer can't be used.
pub fn read_account(status: u16, body: &[u8]) -> Result<Option<GitHubAccount>, GitHubFailure> {
    if status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(GitHubFailure::UsersStatus(status));
    }
    let user: UserResponse = serde_json::from_slice(body).map_err(|_json| GitHubFailure::NoUser)?;
    if user.kind.as_deref() != Some("User") {
        return Ok(None);
    }
    account_of(user).map(Some).ok_or(GitHubFailure::NoUser)
}

/// The account an answer names, if its id is above zero and its login has GitHub's form.
fn account_of(user: UserResponse) -> Option<GitHubAccount> {
    if user.id == 0 || !is_login(&user.login) {
        return None;
    }
    Some(GitHubAccount {
        subject: user.id.to_string(),
        login: user.login.to_ascii_lowercase(),
        name: user.name.filter(|name| !name.trim().is_empty()),
    })
}

/// The part of the token endpoint's answer Tidegate reads. Anything else in it is ignored.
#[derive(Deserialize)]
struct TokenResponse {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

/// The part of the user and users endpoints' answers Tidegate reads: `id` must be a whole number,
/// `login` a string, `name` a string or `null`, and `type`, which only the users endpoint is read
/// for, `User` for a person's account.
#[derive(Deserialize)]
struct UserResponse {
    id: u64,
    login: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, rename = "type")]
    kind: Option<String>,
}

/// An OAuth error's code as the log may record it: its letters, digits, and underscores, at most
/// 64 of them, since the code is GitHub's text, and a log line is no place for anything else.
fn error_code(error: &str) -> String {
    let code: String = error
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(64)
        .collect();
    if code.is_empty() {
        "an unnamed error".to_owned()
    } else {
        code
    }
}
