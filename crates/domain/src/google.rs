//! Signing people in with Google: the provider's endpoints, the authorization URL, and checking
//! the ID token its token endpoint returns. The HTTP call itself is
//! the server's.
//!
//! Tidegate is an `OpenID Connect` client using the authorization code flow with PKCE, from the
//! server: the browser carries only the code, and the server trades it for an ID token at the
//! provider's token endpoint, with the client's secret. The ID token comes straight from that
//! endpoint over TLS, so its issuer is the one Tidegate called, and `OpenID Connect` lets that
//! stand in for checking its signature (Core 1.0, 3.1.3.7): Tidegate fetches no signing keys.

use std::fmt;

use base64::Engine as _;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use serde::{Deserialize, Deserializer};
use url::Url;

use crate::num::Timestamp;
use crate::site::Origin;

/// An `OpenID Connect` provider people sign in with: Google, or the dev stand-in for it. A plain
/// struct, so tests and `pnpm dev` can point sign-in at their own.
#[derive(Clone)]
pub struct IdentityProvider {
    /// Where the person is sent to sign in.
    pub authorization_endpoint: Url,
    /// Where the server trades the code for an ID token.
    pub token_endpoint: Url,
    /// The issuers whose ID tokens are accepted.
    pub issuers: Vec<String>,
    /// Tidegate's OAuth client id at the provider.
    pub client_id: String,
    /// Tidegate's OAuth client secret at the provider. `Debug` hides it.
    pub client_secret: String,
}

impl fmt::Debug for IdentityProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IdentityProvider")
            .field(
                "authorization_endpoint",
                &self.authorization_endpoint.as_str(),
            )
            .field("token_endpoint", &self.token_endpoint.as_str())
            .field("issuers", &self.issuers)
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .finish()
    }
}

impl IdentityProvider {
    /// Google, with Tidegate's client id and secret there.
    pub fn google(client_id: String, client_secret: String) -> Self {
        Self {
            authorization_endpoint: fixed_url("https://accounts.google.com/o/oauth2/v2/auth"),
            token_endpoint: fixed_url("https://oauth2.googleapis.com/token"),
            issuers: vec![
                "https://accounts.google.com".to_owned(),
                "accounts.google.com".to_owned(),
            ],
            client_id,
            client_secret,
        }
    }

    /// The dev stand-in for Google (`tools/dev-identity.ts`) at `origin`: it signs people in at
    /// `/authorize`, issues ID tokens at `/token`, and is their issuer.
    pub fn stand_in(
        origin: &Origin,
        client_id: String,
        client_secret: String,
    ) -> Result<Self, url::ParseError> {
        Ok(Self {
            authorization_endpoint: Url::parse(&format!("{origin}/authorize"))?,
            token_endpoint: Url::parse(&format!("{origin}/token"))?,
            issuers: vec![origin.as_str().to_owned()],
            client_id,
            client_secret,
        })
    }

    /// Where to send a person to sign in: the authorization endpoint with Tidegate's client id,
    /// the callback URI, `state`, and the PKCE challenge. The endpoint's own query, if it has
    /// one, is replaced.
    pub fn authorization_url(&self, redirect_uri: &str, state: &str, code_challenge: &str) -> Url {
        let mut url = self.authorization_endpoint.clone();
        url.query_pairs_mut()
            .clear()
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", "openid email profile")
            .append_pair("state", state)
            .append_pair("code_challenge", code_challenge)
            .append_pair("code_challenge_method", "S256")
            // Someone signed in to several Google accounts chooses which, every time.
            .append_pair("prompt", "select_account");
        url
    }
}

/// One of Google's fixed endpoints, written as a literal above.
fn fixed_url(text: &'static str) -> Url {
    match Url::parse(text) {
        Ok(url) => url,
        // Only the literal URLs above reach here, and they parse (a test builds `google`).
        Err(error) => unreachable!("{text} is not a URL: {error}"),
    }
}

/// The Google account a person signed in with, as its ID token names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoogleAccount {
    /// The account's stable id at the provider (`sub`).
    pub subject: String,
    /// Its verified email address, in lower case.
    pub email: String,
    /// The person's name, if the provider gave one.
    pub name: Option<String>,
    /// The account's hosted domain (`hd`), in lower case: the Google Workspace domain the account
    /// belongs to, which Google names only for a Workspace account, so it is `None` for a
    /// consumer account, whatever its email. Naming one makes Google authoritative for the email
    /// ([`is_authoritative`]). It is the Workspace's primary domain, so the email may be at
    /// another domain the same Workspace holds.
    pub hosted_domain: Option<String>,
}

/// Whether Google is authoritative for the `email` it verified on an account with this
/// `hosted_domain`: whether the account is proof that its holder holds the address today. It is
/// for a Gmail address, which is Google's own, and for a Workspace account, whose administrator
/// manages it. A consumer account may also have an address elsewhere, which Google checked once,
/// when it was added; whoever has the address since is not asked.
///
/// The rule is Google's, as its guide to verifying an ID token gives it:
/// <https://developers.google.com/identity/gsi/web/guides/verify-google-id-token>.
pub fn is_authoritative(email: &str, hosted_domain: Option<&str>) -> bool {
    email.ends_with("@gmail.com") || hosted_domain.is_some_and(|domain| !domain.is_empty())
}

/// Why the provider's answer couldn't be used. Its `Display` is the reason the log records
/// (`docs/operating.md` quotes them).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExchangeFailure {
    /// `the token endpoint answered <status>`.
    Status(u16),
    /// `the token endpoint returned no ID token`.
    NoIdToken,
    /// `the ID token is not a JWT`.
    NotAJwt,
    /// `the ID token lacks a claim Tidegate needs`.
    MissingClaim,
    /// `the ID token is from another issuer`.
    OtherIssuer,
    /// `the ID token is for another client`.
    OtherClient,
    /// `the ID token has expired`.
    Expired,
    /// `the account's email is not verified`.
    EmailNotVerified,
}

impl fmt::Display for ExchangeFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Status(status) => write!(f, "the token endpoint answered {status}"),
            Self::NoIdToken => f.write_str("the token endpoint returned no ID token"),
            Self::NotAJwt => f.write_str("the ID token is not a JWT"),
            Self::MissingClaim => f.write_str("the ID token lacks a claim Tidegate needs"),
            Self::OtherIssuer => f.write_str("the ID token is from another issuer"),
            Self::OtherClient => f.write_str("the ID token is for another client"),
            Self::Expired => f.write_str("the ID token has expired"),
            Self::EmailNotVerified => f.write_str("the account's email is not verified"),
        }
    }
}

/// The form to POST to the token endpoint, in order: `grant_type`, `code`, `redirect_uri`,
/// `client_id`, `client_secret`, `code_verifier`.
pub fn token_request_form(
    provider: &IdentityProvider,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Vec<(&'static str, String)> {
    vec![
        ("grant_type", "authorization_code".to_owned()),
        ("code", code.to_owned()),
        ("redirect_uri", redirect_uri.to_owned()),
        ("client_id", provider.client_id.clone()),
        ("client_secret", provider.client_secret.clone()),
        ("code_verifier", verifier.to_owned()),
    ]
}

/// The account the token endpoint's answer names, checked in the order below, or why
/// it can't be used.
///
/// The ID token must be for this client, from the provider, unexpired at `now`, and name an email
/// the provider has verified. Its signature is not checked (see the module's documentation).
pub fn validate_token_response(
    status: u16,
    body: &[u8],
    provider: &IdentityProvider,
    now: Timestamp,
) -> Result<GoogleAccount, ExchangeFailure> {
    if !(200..300).contains(&status) {
        return Err(ExchangeFailure::Status(status));
    }
    let Ok(response) = serde_json::from_slice::<TokenResponse>(body) else {
        return Err(ExchangeFailure::NoIdToken);
    };
    let Some(payload) = response.id_token.split('.').nth(1) else {
        return Err(ExchangeFailure::NotAJwt);
    };
    let claims = claims_of(payload).ok_or(ExchangeFailure::MissingClaim)?;
    if !provider.issuers.contains(&claims.iss) {
        return Err(ExchangeFailure::OtherIssuer);
    }
    if claims.aud != provider.client_id {
        return Err(ExchangeFailure::OtherClient);
    }
    if claims.exp * 1000.0 <= millis(now) {
        return Err(ExchangeFailure::Expired);
    }
    if !claims.email_verified {
        return Err(ExchangeFailure::EmailNotVerified);
    }
    Ok(GoogleAccount {
        subject: claims.sub,
        email: claims.email.to_lowercase(),
        name: claims.name,
        hosted_domain: claims.hd.map(|domain| domain.to_lowercase()),
    })
}

/// The part of the token endpoint's answer Tidegate reads. Anything else in it is ignored.
#[derive(Deserialize)]
struct TokenResponse {
    id_token: String,
}

/// The ID token's claims Tidegate needs, each of exactly its type: an `aud` that is a list, an
/// `email_verified` of `"true"`, or a `name` or `hd` of `null` is refused. Other claims are
/// ignored.
#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: String,
    /// Seconds since the epoch: any JSON number, since a JWT's `NumericDate` may have a fraction
    /// (RFC 7519).
    exp: f64,
    sub: String,
    email: String,
    email_verified: bool,
    #[serde(default, deserialize_with = "present_string")]
    name: Option<String>,
    #[serde(default, deserialize_with = "present_string")]
    hd: Option<String>,
}

/// The claims in a JWT's payload segment (base64url of UTF-8 JSON), if they are all there and
/// the subject is 1 to 255 characters.
fn claims_of(payload: &str) -> Option<Claims> {
    let bytes = BASE64URL_LOOSE.decode(payload).ok()?;
    let claims: Claims = serde_json::from_str(&String::from_utf8_lossy(&bytes)).ok()?;
    (1..=255)
        .contains(&claims.sub.chars().count())
        .then_some(claims)
}

/// An optional claim that, when present, must be a string: `null` is not one.
fn present_string<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

/// `now` in milliseconds, as the float an `exp` claim (times 1000) is compared with.
#[expect(
    clippy::cast_precision_loss,
    reason = "a timestamp is at most 253402300799999, below 2^53, so a float holds it exactly"
)]
fn millis(now: Timestamp) -> f64 {
    now.get() as f64
}

/// Base64url, read leniently: padding optional, since a JWT leaves it out but some encoders add
/// it, and stray bits in the last character ignored, as they change no byte. `+` and `/` are
/// refused.
pub(crate) const BASE64URL_LOOSE: GeneralPurpose = GeneralPurpose::new(
    &alphabet::URL_SAFE,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);
