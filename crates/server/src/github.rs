//! GitHub's token endpoint and API, over HTTP: the I/O half of the code exchange whose pure half
//! is `tidegate_domain::github`. It shares Google's client ([`crate::google::http_client`]): the
//! same timeout on each request, and no redirects followed, so neither the client secret nor the
//! access token is ever sent anywhere but where it was addressed. It also finds an account by its
//! login, for an admin adding a person by their GitHub account.

use axum::body::Bytes;
use reqwest::RequestBuilder;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderValue, USER_AGENT};
use snafu::{ResultExt as _, Snafu};
use tidegate_domain::github::{
    AccessToken, GitHubAccount, GitHubFailure, GitHubProvider, read_account, read_token_response,
    read_user, token_request_form,
};
use tidegate_domain::ids::GitHubLogin;
use tidegate_domain::site::Origin;
use url::Url;

use crate::outside::{Answer, Outside, OutsideError};

/// Why a code couldn't be exchanged for a GitHub account.
#[derive(Debug, Snafu)]
pub enum GitHubExchangeError {
    /// One of GitHub's endpoints couldn't be reached, or its answer couldn't be read. The sign-in
    /// page answers 502.
    #[snafu(display("GitHub's {endpoint} endpoint could not be reached"))]
    Unreachable {
        /// Which: `token` or `user`.
        endpoint: &'static str,
        /// The failure.
        source: OutsideError,
    },
    /// GitHub answered, but not with an account Tidegate can use.
    #[snafu(display("{failure}"))]
    Refused {
        /// Why.
        failure: GitHubFailure,
    },
}

/// The version of GitHub's REST API the reads are written against.
const API_VERSION: &str = "2022-11-28";

/// Exchanges a sign-in's code (with its PKCE verifier) at GitHub's token endpoint for an access
/// token, then reads the account it belongs to. The token is dropped when this returns.
pub async fn exchange(
    http: &Outside,
    provider: &GitHubProvider,
    origin: &Origin,
    code: &str,
    verifier: &str,
) -> Result<GitHubAccount, GitHubExchangeError> {
    let form = token_request_form(provider, code, &origin.github_callback_uri(), verifier);
    let answer = http
        .call(|client| {
            client
                .post(provider.token_endpoint.clone())
                .header(ACCEPT, HeaderValue::from_static("application/json"))
                .form(&form)
        })
        .await
        .context(UnreachableSnafu { endpoint: "token" })?;
    let status = answer.status.as_u16();
    // A refusal's body says nothing Tidegate uses, so it isn't looked at, as for Google.
    if !answer.status.is_success() {
        return Err(refused(GitHubFailure::TokenStatus(status)));
    }
    let body = answer
        .body
        .context(UnreachableSnafu { endpoint: "token" })?;
    let token = read_token_response(status, &body).map_err(refused)?;

    let (status, body) = read_user_endpoint(http, &provider.user_endpoint, &token).await?;
    read_user(status, &body).map_err(refused)
}

/// A GET of GitHub's user endpoint with the access token: its status, and its body if it
/// answered 2xx (an empty one otherwise, which the reader doesn't look at).
async fn read_user_endpoint(
    http: &Outside,
    endpoint: &Url,
    token: &AccessToken,
) -> Result<(u16, Bytes), GitHubExchangeError> {
    let name = "user";
    let mut bearer = HeaderValue::from_str(&format!("Bearer {}", token.expose()))
        // `read_token_response` takes only a visible-ASCII token, which always makes a header.
        .map_err(|_invalid| refused(GitHubFailure::NoAccessToken))?;
    // Kept out of any debug output of the request.
    bearer.set_sensitive(true);
    let answer = http
        .call(|client| api_headers(client.get(endpoint.clone())).header(AUTHORIZATION, bearer))
        .await
        .context(UnreachableSnafu { endpoint: name })?;
    read_success(name, answer)
}

/// `request` with the headers GitHub's API asks of every read; it refuses one without a user
/// agent.
fn api_headers(request: RequestBuilder) -> RequestBuilder {
    request
        .header(
            ACCEPT,
            HeaderValue::from_static("application/vnd.github+json"),
        )
        .header(USER_AGENT, HeaderValue::from_static("Tidegate"))
        .header(
            "x-github-api-version",
            HeaderValue::from_static(API_VERSION),
        )
}

/// An answer's status, and its body if it is a success: a refusal's says nothing Tidegate uses.
fn read_success(
    endpoint: &'static str,
    answer: Answer,
) -> Result<(u16, Bytes), GitHubExchangeError> {
    let status = answer.status.as_u16();
    if !answer.status.is_success() {
        return Ok((status, Bytes::new()));
    }
    let body = answer.body.context(UnreachableSnafu { endpoint })?;
    Ok((status, body))
}

/// The person's account GitHub has with `login`, `None` if it has none (or only an
/// organization's), read with Tidegate's client id and secret: GitHub gives an OAuth App 5,000
/// such reads an hour, where a read with no credentials gets 60 an hour from the server's address.
/// The secret goes only to GitHub's own API, as Basic authentication, over the client that
/// follows no redirects.
pub async fn find_account(
    http: &Outside,
    provider: &GitHubProvider,
    login: &GitHubLogin,
) -> Result<Option<GitHubAccount>, GitHubExchangeError> {
    let name = "users";
    let answer = http
        .call(|client| {
            api_headers(client.get(provider.account_url(login)))
                .basic_auth(&provider.client_id, Some(&provider.client_secret))
        })
        .await
        .context(UnreachableSnafu { endpoint: name })?;
    let (status, body) = read_success(name, answer)?;
    read_account(status, &body).map_err(refused)
}

fn refused(failure: GitHubFailure) -> GitHubExchangeError {
    GitHubExchangeError::Refused { failure }
}
