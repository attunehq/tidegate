//! Tidegate as an OAuth 2.1 authorization server for agents: registration, the consent check,
//! the token endpoint's requests and answers, and the metadata.
//!
//! Agents sign in to Tidegate for the MCP endpoint, as MCP's authorization spec describes.
//! Tidegate is both the authorization server and the resource, so its tokens are opaque and
//! checked in Postgres (the store's accounts).
//!
//! - Agents register themselves (RFC 7591), with no credentials: every client is public, and
//!   proves itself with PKCE (S256 only) instead of a secret.
//! - The person signs in and lets the agent in on the web app's consent page, at
//!   `/oauth/authorize`, choosing the organization it acts in. The page checks the request with
//!   [`check_authorization`] (through the API, as the person), and the server issues the code.
//! - The token endpoint trades the code for an access token, for the MCP endpoint only, and a
//!   refresh token, which each refresh replaces.
//!
//! Errors here are OAuth's own (`{"error", "error_description"}`, RFC 6749 §5.2 and RFC 7591
//! §3.2.2), not the API's `_tag` envelope: agents read them by those names.

use base64::Engine as _;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use http::StatusCode;
use serde::{Deserialize, Deserializer, Serialize};
use url::{Url, form_urlencoded};

use crate::credentials::{Token, pkce_challenge};
use crate::ids::Param;
use crate::model::AuthorizationRequest;
use crate::site::Origin;

/// The most redirect URIs an agent may register.
pub const MAX_REDIRECT_URIS: usize = 10;

/// The longest redirect URI an agent may register, in bytes.
pub const MAX_URI_BYTES: usize = 2000;

/// The most bytes of redirect URIs one agent may register, all together. Agents register one or a
/// few, of under 100 bytes each. With [`MAX_NAME_BYTES`], it keeps a registration, which anyone may
/// make, under 4.5 KB.
pub const MAX_URIS_BYTES: usize = 4096;

/// The longest name an agent is kept under, in bytes; a longer one is cut short.
pub const MAX_NAME_BYTES: usize = 200;

/// The most characters of a refused redirect URI the error repeats.
const MAX_QUOTED_URI: usize = 100;

/// Schemes an agent may never be sent back to: they run or read something in the browser.
const BLOCKED_SCHEMES: [&str; 6] = ["javascript", "data", "file", "vbscript", "blob", "about"];

/// The cross-origin headers on the metadata, registration, and token endpoints and their
/// preflights. Any site's script may call these endpoints: they take no cookie, so there is
/// nothing to ride.
pub const CORS_HEADERS: [(&str, &str); 4] = [
    ("access-control-allow-origin", "*"),
    ("access-control-allow-methods", "GET, POST, OPTIONS"),
    (
        "access-control-allow-headers",
        "authorization, content-type, mcp-protocol-version",
    ),
    ("access-control-max-age", "86400"),
];

/// An agent registered with Tidegate (RFC 7591).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthClient {
    /// Its client id: `client_` and 32 hex digits.
    pub id: String,
    /// The name it registered with, or `An agent`.
    pub name: String,
    /// The redirect URIs it registered, as given.
    pub redirect_uris: Vec<String>,
}

/// Whether a WHATWG host name is this machine, where a native agent listens (RFC 8252).
fn is_loopback(host: Option<&str>) -> bool {
    matches!(host, Some("localhost" | "127.0.0.1" | "[::1]"))
}

/// Whether an agent may register this redirect URI: HTTPS, HTTP to a loopback address, or an
/// app's own scheme (such as `cursor://`); never a fragment, or a scheme that runs something in
/// the browser; nor a control character, which no URI has, and which the database can't all keep.
/// The URI is read as the WHATWG URL standard reads it, so `HTTP://LOCALHOST/` and
/// `http://0x7f.1/` are loopback, and `http://localhost./` is not.
pub fn registrable_redirect_uri(uri: &str) -> bool {
    if uri.len() > MAX_URI_BYTES || uri.contains('#') || uri.contains(char::is_control) {
        return false;
    }
    let Ok(url) = Url::parse(uri) else {
        return false;
    };
    match url.scheme() {
        "https" => url.host_str().is_some_and(|host| !host.is_empty()),
        "http" => is_loopback(url.host_str()),
        scheme => !BLOCKED_SCHEMES.contains(&scheme),
    }
}

/// Whether `given` matches one of the registered redirect URIs: exactly, or as a loopback HTTP
/// URI on another port, since a native agent listens on whichever is free (RFC 8252, 7.3).
pub fn redirect_uri_allowed(registered: &[String], given: &str) -> bool {
    let target = Url::parse(given).ok();
    registered.iter().any(|each| {
        each == given
            || (!given.contains('#')
                && target
                    .as_ref()
                    .zip(Url::parse(each).ok())
                    .is_some_and(|(target, known)| same_but_port(&known, target)))
    })
}

/// Whether two URLs are the same loopback HTTP address but for the port (and any user info).
fn same_but_port(known: &Url, target: &Url) -> bool {
    // WHATWG's `search` is empty for an absent query and for an empty one alike.
    let search = |url: &Url| {
        url.query()
            .filter(|query| !query.is_empty())
            .map(str::to_owned)
    };
    known.scheme() == "http"
        && target.scheme() == "http"
        && is_loopback(known.host_str())
        && known.host_str() == target.host_str()
        && known.path() == target.path()
        && search(known) == search(target)
}

/// A registration request's metadata, checked: the name to keep the agent under and its redirect
/// URIs, as given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registration {
    /// The agent's name, without control characters, trimmed, and cut to [`MAX_NAME_BYTES`], or
    /// `An agent`.
    pub name: String,
    /// The redirect URIs, each registrable.
    pub redirect_uris: Vec<String>,
}

/// What a registration request carries that Tidegate reads. Other metadata (such as
/// `token_endpoint_auth_method`) is ignored, as RFC 7591 asks.
#[derive(Deserialize)]
struct RegistrationRequest {
    redirect_uris: Vec<String>,
    #[serde(default, deserialize_with = "present_string")]
    client_name: Option<String>,
}

/// An optional field that, when present, must be a string: `null` is not one.
fn present_string<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

/// Why a registration was refused (RFC 7591 §3.2.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistrationError {
    /// The body isn't JSON naming 1 to 10 redirect URIs (and a name that, if given, is a
    /// string).
    InvalidClientMetadata,
    /// A redirect URI that may not be registered: the first one.
    InvalidRedirectUri {
        /// The URI, as given.
        uri: String,
    },
    /// The redirect URIs come to more than [`MAX_URIS_BYTES`] together.
    TooLong,
    /// More agents are registering than the replica takes
    /// ([`crate::load::REGISTRATIONS_PER_ADDRESS`], [`crate::load::REGISTRATIONS_PER_REPLICA`]).
    TooMany {
        /// How many seconds to wait before trying again, as the `Retry-After` header also says.
        retry_after: u32,
    },
}

impl RegistrationError {
    /// The status: 429 for too many, and else 400.
    pub fn status(&self) -> StatusCode {
        match self {
            Self::InvalidClientMetadata | Self::InvalidRedirectUri { .. } | Self::TooLong => {
                StatusCode::BAD_REQUEST
            }
            Self::TooMany { .. } => StatusCode::TOO_MANY_REQUESTS,
        }
    }

    /// The error's body.
    pub fn body(&self) -> OAuthErrorBody {
        match self {
            Self::InvalidClientMetadata => OAuthErrorBody::new(
                "invalid_client_metadata",
                format!("redirect_uris must list 1 to {MAX_REDIRECT_URIS} addresses."),
            ),
            Self::InvalidRedirectUri { uri } => OAuthErrorBody::new(
                "invalid_redirect_uri",
                format!(
                    "{} may not be a redirect URI: use HTTPS, HTTP to a loopback address, or an app's own scheme.",
                    uri.chars().take(MAX_QUOTED_URI).collect::<String>()
                ),
            ),
            Self::TooLong => OAuthErrorBody::new(
                "invalid_client_metadata",
                format!("redirect_uris may take at most {MAX_URIS_BYTES} bytes together."),
            ),
            // The name RFC 6749 gives an authorization server that can't serve for now.
            Self::TooMany { retry_after } => OAuthErrorBody::new(
                "temporarily_unavailable",
                format!(
                    "Too many agents are registering. Try again in {retry_after} second{}.",
                    if *retry_after == 1 { "" } else { "s" }
                ),
            ),
        }
    }
}

/// Reads a registration request's body (JSON, whatever its content type), or the error RFC 7591
/// answers it with.
pub fn check_registration(body: &[u8]) -> Result<Registration, RegistrationError> {
    // Read as an object first: serde would otherwise also take a struct from a JSON array.
    let Ok(request) = serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(body)
        .and_then(|object| {
            serde_json::from_value::<RegistrationRequest>(serde_json::Value::Object(object))
        })
    else {
        return Err(RegistrationError::InvalidClientMetadata);
    };
    if !(1..=MAX_REDIRECT_URIS).contains(&request.redirect_uris.len()) {
        return Err(RegistrationError::InvalidClientMetadata);
    }
    if let Some(refused) = request
        .redirect_uris
        .iter()
        .find(|uri| !registrable_redirect_uri(uri))
    {
        return Err(RegistrationError::InvalidRedirectUri {
            uri: refused.clone(),
        });
    }
    if request.redirect_uris.iter().map(String::len).sum::<usize>() > MAX_URIS_BYTES {
        return Err(RegistrationError::TooLong);
    }
    let printable = request
        .client_name
        .unwrap_or_default()
        .replace(char::is_control, "");
    let name = printable.trim();
    let name = &name[..name.floor_char_boundary(MAX_NAME_BYTES)];
    Ok(Registration {
        name: if name.is_empty() {
            "An agent".to_owned()
        } else {
            name.to_owned()
        },
        redirect_uris: request.redirect_uris,
    })
}

/// What `POST /oauth/register` answers a registration with (RFC 7591 §3.2.1), 201.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ClientInformation {
    /// The new client's id.
    pub client_id: String,
    /// When it was registered, in whole seconds since the epoch.
    pub client_id_issued_at: i64,
    /// The name it is kept under.
    pub client_name: String,
    /// Its redirect URIs, as given.
    pub redirect_uris: Vec<String>,
    /// Always `authorization_code` and `refresh_token`.
    pub grant_types: [&'static str; 2],
    /// Always `code`.
    pub response_types: [&'static str; 1],
    /// Always `none`: every client is public.
    pub token_endpoint_auth_method: &'static str,
}

impl ClientInformation {
    /// The answer for `client`, registered `issued_at` seconds after the epoch.
    pub fn new(client: OAuthClient, issued_at: i64) -> Self {
        Self {
            client_id: client.id,
            client_id_issued_at: issued_at,
            client_name: client.name,
            redirect_uris: client.redirect_uris,
            grant_types: ["authorization_code", "refresh_token"],
            response_types: ["code"],
            token_endpoint_auth_method: "none",
        }
    }
}

/// What [`check_authorization`] makes of an authorization request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checked {
    /// The request may go ahead.
    Valid {
        /// The agent.
        client: OAuthClient,
        /// Where to send the person back, as the request gave it.
        redirect_uri: String,
        /// The request's PKCE challenge.
        code_challenge: String,
        /// The agent's state, if it sent one.
        state: Option<String>,
    },
    /// The request can't go back to the agent; the message says why. The agent or its address is
    /// unknown, so the person is told on the page and never sent anywhere: an unknown address
    /// might be anyone's (RFC 6749, 4.1.2.1).
    Invalid {
        /// Why, for the person to read.
        message: &'static str,
    },
    /// The person goes back to the agent with an OAuth error.
    Redirect {
        /// The agent's address, with the error.
        to: String,
    },
}

/// What the consent page should do with an authorization request from `client` (none if the
/// request's client isn't registered).
pub fn check_authorization(
    request: &AuthorizationRequest,
    client: Option<&OAuthClient>,
    origin: &Origin,
) -> Checked {
    let Some(client) = client else {
        return Checked::Invalid {
            message: "This agent isn't registered with Tidegate. Start signing it in again from the agent.",
        };
    };
    let Some(redirect_uri) = request
        .redirect_uri
        .as_ref()
        .map(Param::as_str)
        .filter(|uri| redirect_uri_allowed(&client.redirect_uris, uri))
    else {
        return Checked::Invalid {
            message: "This agent asked to be sent back to an address it didn't register.",
        };
    };
    let state = request.state.as_ref().map(Param::as_str);
    let refuse = |error: &str, description: &str| {
        let params = [
            ("error", Some(error)),
            ("error_description", Some(description)),
            ("state", state),
            ("iss", Some(origin.as_str())),
        ];
        match redirect_with(redirect_uri, &params) {
            Ok(to) => Checked::Redirect { to },
            // The URI matched a registered one, so it parses; were it not to, the person is told
            // on the page rather than sent to an address that can't be read.
            Err(_unparseable) => Checked::Invalid {
                message: "This agent asked to be sent back to an address it didn't register.",
            },
        }
    };
    if request.response_type.as_ref().map(Param::as_str) != Some("code") {
        return refuse(
            "unsupported_response_type",
            "Only the authorization code flow is supported.",
        );
    }
    let code_challenge = request
        .code_challenge
        .as_ref()
        .map(Param::as_str)
        .filter(|challenge| is_code_challenge(challenge));
    let method = request.code_challenge_method.as_ref().map(Param::as_str);
    let (Some(code_challenge), Some("S256")) = (code_challenge, method) else {
        return refuse("invalid_request", "PKCE with the S256 method is required.");
    };
    let resource = origin.mcp_resource();
    if request
        .resource
        .as_ref()
        .is_some_and(|value| value.as_str() != resource)
    {
        return refuse(
            "invalid_target",
            &format!("Tidegate issues tokens only for {resource}."),
        );
    }
    Checked::Valid {
        client: client.clone(),
        redirect_uri: redirect_uri.to_owned(),
        code_challenge: code_challenge.to_owned(),
        state: state.map(str::to_owned),
    }
}

/// `redirect_uri` with each present parameter set, in order (`URLSearchParams.set` semantics).
///
/// Setting a parameter replaces its first value and drops any later ones, or appends it; the
/// whole query is then written again form-urlencoded (so an existing `a=b%20c` becomes `a=b+c`).
/// The URI comes back as the WHATWG URL standard serializes it.
pub fn redirect_with(
    redirect_uri: &str,
    params: &[(&str, Option<&str>)],
) -> Result<String, url::ParseError> {
    let mut url = Url::parse(redirect_uri)?;
    let present: Vec<(&str, &str)> = params
        .iter()
        .filter_map(|(name, value)| value.map(|value| (*name, value)))
        .collect();
    if present.is_empty() {
        return Ok(url.into());
    }
    let mut pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    for (name, value) in present {
        let mut set = false;
        pairs.retain_mut(|(key, existing)| {
            if key != name {
                true
            } else if set {
                false
            } else {
                value.clone_into(existing);
                set = true;
                true
            }
        });
        if !set {
            pairs.push((name.to_owned(), value.to_owned()));
        }
    }
    url.query_pairs_mut().clear().extend_pairs(&pairs);
    Ok(url.into())
}

/// Whether a PKCE challenge is well formed: 43 to 128 base64url characters.
fn is_code_challenge(text: &str) -> bool {
    (43..=128).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Whether a PKCE code verifier is well formed (RFC 7636 §4.1): 43 to 128 unreserved characters.
fn is_code_verifier(text: &str) -> bool {
    (43..=128).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

/// A request to the token endpoint, read from its form body and `Authorization` header, before
/// anything is looked up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenRequest {
    /// `grant_type=authorization_code`: trade a code for tokens.
    AuthorizationCode(CodeExchange),
    /// `grant_type=refresh_token`: trade a refresh token for new tokens.
    RefreshToken {
        /// The client the request names.
        client: String,
        /// The refresh token presented (possibly empty, which matches nothing).
        refresh_token: String,
    },
}

/// A code presented to the token endpoint, with what it must match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeExchange {
    /// The client the request names.
    pub client: String,
    /// The code presented (possibly empty, which matches nothing). Redeeming it uses it up,
    /// whether or not the rest of the request matches.
    pub code: String,
    /// The redirect URI the request names, if any.
    pub redirect_uri: Option<String>,
    /// The PKCE verifier, well formed.
    verifier: String,
}

/// A code as it was issued: what a redeemed code must match.
#[derive(Clone, Copy, Debug)]
pub struct IssuedCode<'a> {
    /// The client it was issued to.
    pub client: &'a str,
    /// The redirect URI it was issued for.
    pub redirect_uri: &'a str,
    /// The PKCE challenge it was issued with.
    pub code_challenge: &'a str,
}

impl CodeExchange {
    /// Whether this request may redeem `issued`: the same client, the same redirect URI, and a
    /// verifier whose S256 challenge is the one the code was issued with.
    pub fn redeems(&self, issued: IssuedCode<'_>) -> bool {
        issued.client == self.client
            && Some(issued.redirect_uri) == self.redirect_uri.as_deref()
            && issued.code_challenge == pkce_challenge(&self.verifier)
    }
}

impl TokenRequest {
    /// Reads a token request: its form body (whatever its content type; anything that isn't a
    /// form names nothing) and `Authorization` header, checked in order: a client is named, any
    /// resource is the MCP endpoint, the grant type is supported, and a code comes with a
    /// well-formed verifier.
    pub fn parse(
        form: &[u8],
        authorization: Option<&str>,
        origin: &Origin,
    ) -> Result<Self, TokenError> {
        let client = client_of(form, authorization).ok_or(TokenError::InvalidClient)?;
        let resource = origin.mcp_resource();
        if form_value(form, "resource").is_some_and(|value| value != resource) {
            return Err(TokenError::InvalidTarget { resource });
        }
        match form_value(form, "grant_type").as_deref() {
            Some("authorization_code") => {
                let verifier = form_value(form, "code_verifier").unwrap_or_default();
                if !is_code_verifier(&verifier) {
                    return Err(TokenError::InvalidRequest);
                }
                Ok(Self::AuthorizationCode(CodeExchange {
                    client,
                    code: form_value(form, "code").unwrap_or_default(),
                    redirect_uri: form_value(form, "redirect_uri"),
                    verifier,
                }))
            }
            Some("refresh_token") => Ok(Self::RefreshToken {
                client,
                refresh_token: form_value(form, "refresh_token").unwrap_or_default(),
            }),
            Some(_) | None => Err(TokenError::UnsupportedGrantType),
        }
    }
}

/// The first value of a form field, decoded as `URLSearchParams` decodes it (`+` is a space, and
/// bad UTF-8 becomes U+FFFD).
fn form_value(form: &[u8], name: &str) -> Option<String> {
    form_urlencoded::parse(form)
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// Standard base64, read leniently: padding optional, since some clients' encoders leave it out,
/// and stray bits in the last character ignored, as they change no byte.
const BASE64_LOOSE: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);

/// The client a token request names: its `client_id` field (even an empty one), or else HTTP
/// Basic's user, with no secret checked.
fn client_of(form: &[u8], authorization: Option<&str>) -> Option<String> {
    if let Some(named) = form_value(form, "client_id") {
        return Some(named);
    }
    let authorization = authorization?;
    let (scheme, credentials) = authorization.split_at_checked(6)?;
    if !scheme.eq_ignore_ascii_case("basic ")
        || credentials.is_empty()
        || credentials.chars().any(char::is_whitespace)
    {
        return None;
    }
    let decoded = BASE64_LOOSE.decode(credentials).ok()?;
    let decoded = String::from_utf8_lossy(&decoded);
    let user = decoded.split(':').next().unwrap_or_default();
    decode_uri_component(user)
}

/// JavaScript's `decodeURIComponent`: each `%XX` is a byte, and the bytes must be UTF-8. `None`
/// for a malformed escape or bad UTF-8.
fn decode_uri_component(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        if byte == b'%' {
            let hex = after.get(..2)?;
            let hex = std::str::from_utf8(hex).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            rest = &after[2..];
        } else {
            bytes.push(byte);
            rest = after;
        }
    }
    String::from_utf8(bytes).ok()
}

/// Why the token endpoint refused a request (RFC 6749 §5.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenError {
    /// No client named. 401 `invalid_client`.
    InvalidClient,
    /// A resource other than the MCP endpoint. 400 `invalid_target`.
    InvalidTarget {
        /// The one resource Tidegate issues tokens for: its MCP endpoint.
        resource: String,
    },
    /// A code without a well-formed PKCE verifier. 400 `invalid_request`.
    InvalidRequest,
    /// A code that is unknown, expired, used, or for another client, address, or verifier. 400
    /// `invalid_grant`.
    InvalidCode,
    /// The person who let the agent in has since left the organization. 400 `invalid_grant`.
    NoLongerMember,
    /// A refresh token that is unknown, expired, replaced, or another client's. 400
    /// `invalid_grant`.
    InvalidRefreshToken,
    /// A grant type other than `authorization_code` and `refresh_token`. 400
    /// `unsupported_grant_type`.
    UnsupportedGrantType,
}

impl TokenError {
    /// The status: 401 for no client, else 400.
    pub fn status(&self) -> StatusCode {
        match self {
            Self::InvalidClient => StatusCode::UNAUTHORIZED,
            Self::InvalidTarget { .. }
            | Self::InvalidRequest
            | Self::InvalidCode
            | Self::NoLongerMember
            | Self::InvalidRefreshToken
            | Self::UnsupportedGrantType => StatusCode::BAD_REQUEST,
        }
    }

    /// The error's body.
    pub fn body(&self) -> OAuthErrorBody {
        match self {
            Self::InvalidClient => OAuthErrorBody::new("invalid_client", "Name the client_id."),
            Self::InvalidTarget { resource } => {
                OAuthErrorBody::new("invalid_target", format!("Tokens are only for {resource}."))
            }
            Self::InvalidRequest => {
                OAuthErrorBody::new("invalid_request", "A PKCE code_verifier is required.")
            }
            Self::InvalidCode => {
                OAuthErrorBody::new("invalid_grant", "The code is not valid for this request.")
            }
            Self::NoLongerMember => OAuthErrorBody::new(
                "invalid_grant",
                "The person is no longer in the organization.",
            ),
            Self::InvalidRefreshToken => OAuthErrorBody::new(
                "invalid_grant",
                "The refresh token is not valid; sign in again.",
            ),
            Self::UnsupportedGrantType => OAuthErrorBody::new(
                "unsupported_grant_type",
                "Use authorization_code or refresh_token.",
            ),
        }
    }
}

/// An OAuth error's JSON body: `{"error": …, "error_description": …}`, in that order. The
/// server sends it with [`CORS_HEADERS`] and `cache-control: no-store`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OAuthErrorBody {
    /// The RFC's error code, such as `invalid_grant`.
    pub error: &'static str,
    /// One plain sentence saying what went wrong.
    pub error_description: String,
}

impl OAuthErrorBody {
    fn new(error: &'static str, description: impl Into<String>) -> Self {
        Self {
            error,
            error_description: description.into(),
        }
    }
}

/// The token endpoint's answer (RFC 6749 §5.1), 200. The server sends it with [`CORS_HEADERS`],
/// `cache-control: no-store`, and `pragma: no-cache`.
#[derive(Clone, Debug, Serialize)]
pub struct TokenResponse<'a> {
    /// The access token, for the MCP endpoint.
    pub access_token: &'a Token,
    /// Always `Bearer`.
    pub token_type: &'static str,
    /// The access token's lifetime, in seconds.
    pub expires_in: u32,
    /// The refresh token, which the next refresh replaces.
    pub refresh_token: &'a Token,
}

impl<'a> TokenResponse<'a> {
    /// The answer handing an agent these tokens.
    pub fn new(access_token: &'a Token, expires_in: u32, refresh_token: &'a Token) -> Self {
        Self {
            access_token,
            token_type: "Bearer",
            expires_in,
            refresh_token,
        }
    }
}

/// The authorization server's metadata (RFC 8414), at
/// `/.well-known/oauth-authorization-server`: where everything is, and what Tidegate supports.
/// The server sends it with [`CORS_HEADERS`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AuthorizationServerMetadata {
    /// The origin.
    pub issuer: String,
    /// The web app's consent page.
    pub authorization_endpoint: String,
    /// The token endpoint.
    pub token_endpoint: String,
    /// The registration endpoint.
    pub registration_endpoint: String,
    /// `code`.
    pub response_types_supported: [&'static str; 1],
    /// `authorization_code` and `refresh_token`.
    pub grant_types_supported: [&'static str; 2],
    /// `S256`.
    pub code_challenge_methods_supported: [&'static str; 1],
    /// `none`: every client is public.
    pub token_endpoint_auth_methods_supported: [&'static str; 1],
    /// Tidegate names itself in every authorization response (RFC 9207).
    pub authorization_response_iss_parameter_supported: bool,
}

impl AuthorizationServerMetadata {
    /// The metadata for Tidegate at `origin`.
    pub fn new(origin: &Origin) -> Self {
        Self {
            issuer: origin.as_str().to_owned(),
            authorization_endpoint: format!("{origin}/oauth/authorize"),
            token_endpoint: format!("{origin}/oauth/token"),
            registration_endpoint: format!("{origin}/oauth/register"),
            response_types_supported: ["code"],
            grant_types_supported: ["authorization_code", "refresh_token"],
            code_challenge_methods_supported: ["S256"],
            token_endpoint_auth_methods_supported: ["none"],
            authorization_response_iss_parameter_supported: true,
        }
    }
}

/// The MCP endpoint's metadata as a protected resource (RFC 9728), at
/// `/.well-known/oauth-protected-resource/mcp`. The server sends it with only
/// `access-control-allow-origin: *`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProtectedResourceMetadata {
    /// The MCP endpoint.
    pub resource: String,
    /// `Tidegate`.
    pub resource_name: &'static str,
    /// The origin: Tidegate is its own authorization server.
    pub authorization_servers: [String; 1],
    /// `header`: the token goes in `Authorization`.
    pub bearer_methods_supported: [&'static str; 1],
}

impl ProtectedResourceMetadata {
    /// The metadata for Tidegate's MCP endpoint at `origin`.
    pub fn new(origin: &Origin) -> Self {
        Self {
            resource: origin.mcp_resource(),
            resource_name: "Tidegate",
            authorization_servers: [origin.as_str().to_owned()],
            bearer_methods_supported: ["header"],
        }
    }
}
