//! The identity provider's token endpoint, over HTTP: the I/O half of the code exchange whose
//! pure half is `tidegate_domain::google`.

use std::time::Duration;

use reqwest::header::{ACCEPT, HeaderValue};
use reqwest::redirect;
use snafu::{ResultExt as _, Snafu};
use tidegate_domain::google::{
    ExchangeFailure, GoogleAccount, IdentityProvider, token_request_form, validate_token_response,
};
use tidegate_domain::num::Timestamp;
use tidegate_domain::site::Origin;

use crate::outside::{Outside, OutsideError};

/// How long a whole exchange may take, from connecting to reading the answer.
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(10);

/// Why a code couldn't be exchanged for an account.
#[derive(Debug, Snafu)]
pub enum ExchangeError {
    /// The token endpoint couldn't be reached, or its answer couldn't be read. The sign-in page
    /// answers 502.
    #[snafu(display("the token endpoint could not be reached"))]
    Unreachable {
        /// The failure.
        source: OutsideError,
    },
    /// The token endpoint answered, but not with an account Tidegate can use.
    #[snafu(display("{failure}"))]
    Refused {
        /// Why.
        failure: ExchangeFailure,
    },
}

/// The way to the token endpoint and every other service, over an HTTP client with its timeouts.
/// The only place one is built: the server builds it once, at start, and every call shares it (and
/// its connections).
///
/// It follows no redirects: the token endpoint answers directly, and following a 307 or 308
/// would send the form, with Tidegate's client secret, wherever it pointed. A redirect is an
/// answer that isn't 2xx, so the sign-in fails.
pub fn http_client() -> Result<Outside, reqwest::Error> {
    reqwest::Client::builder()
        .timeout(EXCHANGE_TIMEOUT)
        .redirect(redirect::Policy::none())
        .build()
        .map(Outside::new)
}

/// Exchanges a sign-in's code (with its PKCE verifier) at the provider's token endpoint for the
/// Google account it signs in, at `now`.
pub async fn exchange(
    http: &Outside,
    provider: &IdentityProvider,
    origin: &Origin,
    code: &str,
    verifier: &str,
    now: Timestamp,
) -> Result<GoogleAccount, ExchangeError> {
    let form = token_request_form(provider, code, &origin.callback_uri(), verifier);
    let answer = http
        .call(|client| {
            client
                .post(provider.token_endpoint.clone())
                .header(ACCEPT, HeaderValue::from_static("application/json"))
                .form(&form)
        })
        .await
        .context(UnreachableSnafu)?;
    let status = answer.status.as_u16();
    // A refusal's body says nothing Tidegate uses, so it isn't looked at: a refusal whose body
    // then failed to arrive is still the refusal it was.
    if !answer.status.is_success() {
        return Err(ExchangeError::Refused {
            failure: ExchangeFailure::Status(status),
        });
    }
    let body = answer.body.context(UnreachableSnafu)?;
    validate_token_response(status, &body, provider, now)
        .map_err(|failure| ExchangeError::Refused { failure })
}
