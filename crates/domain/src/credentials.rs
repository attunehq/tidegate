//! The bearer tokens Tidegate issues, and what a request's token proves.
//!
//! Every token is a prefix and 32 random bytes in unpadded base64url (43 characters), and
//! Tidegate keeps only its SHA-256 in lowercase hex, so a copy of the database signs no one in.
//! The prefixes and formats are unchanged from the TypeScript server, so existing keys and
//! sessions keep working:
//!
//! - `tg_`: a tenant's API key, which a service holds.
//! - `tgs_`: a person's session, which the pages hold.
//! - `tga_` and `tgr_`: an agent's OAuth access and refresh tokens, for the MCP endpoint only.
//! - `tgc_`: an OAuth authorization code, which an agent trades for those.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::CryptoRng;
use serde::{Serialize, Serializer};
use sha2::{Digest, Sha256};

use crate::ids::{GrantId, KeyHash, KeyId, PersonId, TenantId};

/// How long a person's session lasts: 30 days, in milliseconds.
pub const SESSION_LIFETIME_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// How long an agent's access token lasts: an hour, in milliseconds.
pub const ACCESS_LIFETIME_MS: i64 = 60 * 60 * 1000;

/// How long an agent's grant (and so its refresh token) lasts unrefreshed: 30 days, in
/// milliseconds. Each refresh starts it again.
pub const GRANT_LIFETIME_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// How long an authorization code lasts: two minutes, in milliseconds.
pub const CODE_LIFETIME_MS: i64 = 2 * 60 * 1000;

/// How long a registered agent is kept, at least, while no one has let it in, or no one has again: a
/// day, in milliseconds. It then goes once another agent registers. Until one does, it may come back
/// with the id it keeps.
pub const CLIENT_LIFETIME_MS: i64 = 24 * 60 * 60 * 1000;

/// The most registered agents kept that no one has let in, or no one has again, however recently:
/// those that have been so for the shortest time. A person lets an agent in within minutes of its
/// registering, if they do, and a replica takes minutes to register this many
/// ([`crate::load::REGISTRATIONS_PER_REPLICA`]).
pub const MAX_UNUSED_CLIENTS: i64 = 10_000;

/// The most grants a person has in one organization, and the most codes: a new one past it takes the
/// place of the one that would run out first, which for grants is the agent idle longest. It is far
/// more agents than anyone connects.
pub const MAX_GRANTS_PER_MEMBER: i64 = 100;

/// The most connected agents a person is shown, of every organization's: the newest.
pub const MAX_LISTED_AGENTS: i64 = 1_000;

/// The kinds of token Tidegate issues, each with its own prefix, so one is never mistaken for
/// another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    /// A tenant's API key secret: `tg_`.
    Key,
    /// A person's session: `tgs_`.
    Session,
    /// An agent's OAuth access token: `tga_`.
    Access,
    /// An agent's OAuth refresh token: `tgr_`.
    Refresh,
    /// An OAuth authorization code: `tgc_`.
    Code,
    /// The confirmation of an organization's alert address, mailed to it: `tgv_`. Never a
    /// bearer token: it is only ever posted to its own endpoint.
    Confirmation,
    /// The `state` of an admin's adding a Slack channel, which Slack hands back to Tidegate's
    /// callback: `tgi_`. Never a bearer token: it is only ever read by that callback.
    SlackInstall,
}

impl TokenKind {
    /// The prefix tokens of this kind start with.
    pub fn prefix(self) -> &'static str {
        match self {
            Self::Key => "tg_",
            Self::Session => "tgs_",
            Self::Access => "tga_",
            Self::Refresh => "tgr_",
            Self::Code => "tgc_",
            Self::Confirmation => "tgv_",
            Self::SlackInstall => "tgi_",
        }
    }
}

/// A token Tidegate issued, or one a caller presented: a secret. Its `Debug` hides it, so a log
/// line can't leak one; [`Token::expose`] is the one way to read it.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    /// The token's text, to hand to its holder.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// The SHA-256 of the token, in hex: what Tidegate stores and looks it up by.
    pub fn hash(&self) -> String {
        sha256_hex(&self.0)
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

impl Serialize for Token {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

/// A new token of this kind: its prefix and 32 random bytes in unpadded base64url. `rng` must be
/// cryptographically secure (the server passes `rand::rng()`); tests pass a seeded one.
pub fn new_token(kind: TokenKind, rng: &mut impl CryptoRng) -> Token {
    let mut bytes = [0u8; 32];
    rng.fill_bytes(&mut bytes);
    Token(format!(
        "{}{}",
        kind.prefix(),
        URL_SAFE_NO_PAD.encode(bytes)
    ))
}

/// `bytes` random bytes in lowercase hex, for the ids Tidegate makes.
pub fn random_hex(bytes: usize, rng: &mut impl CryptoRng) -> String {
    let mut buffer = vec![0u8; bytes];
    rng.fill_bytes(&mut buffer);
    hex(&buffer)
}

/// A new person's id: `user_` and 24 random hex digits.
pub fn new_person_id(rng: &mut impl CryptoRng) -> PersonId {
    PersonId::from_generated(format!("user_{}", random_hex(12, rng)))
}

/// A new organization's id: `org_` and 24 random hex digits, for a deployment that holds more than
/// the one organization the `tidegate` binary does ([`TenantId::default_organization`]).
pub fn new_organization_id(rng: &mut impl CryptoRng) -> TenantId {
    TenantId::from_generated(format!("org_{}", random_hex(12, rng)))
}

/// A new OAuth client's id: `client_` and 32 random hex digits.
pub fn new_client_id(rng: &mut impl CryptoRng) -> String {
    format!("client_{}", random_hex(16, rng))
}

/// A new OAuth grant's id: `grant_` and 32 random hex digits.
pub fn new_grant_id(rng: &mut impl CryptoRng) -> GrantId {
    GrantId::from_generated(format!("grant_{}", random_hex(16, rng)))
}

/// A new API key's id: a random (version 4) UUID in lowercase, with hyphens, as the TypeScript
/// server's `crypto.randomUUID()` made them.
pub fn new_key_id(rng: &mut impl CryptoRng) -> KeyId {
    let mut bytes = [0u8; 16];
    rng.fill_bytes(&mut bytes);
    // RFC 9562: the version (4) in the high nibble of byte 6, the variant (0b10) in the high bits
    // of byte 8.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let digits = hex(&bytes);
    KeyId::from_generated(format!(
        "{}-{}-{}-{}-{}",
        &digits[0..8],
        &digits[8..12],
        &digits[12..16],
        &digits[16..20],
        &digits[20..32]
    ))
}

/// The SHA-256 of a text's UTF-8 bytes, in lowercase hex. Every token is kept as the hash of its
/// whole text, prefix included.
pub fn sha256_hex(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

/// The hash a tenant keeps of a key's secret. A fast hash suffices: the secret is 256 random
/// bits, so it can't be found by guessing, however fast each guess.
pub fn hash_key(secret: &str) -> KeyHash {
    KeyHash::from_generated(sha256_hex(secret))
}

/// A new API key, as both the REST API and the MCP tool make one: its id, its secret, and the
/// hash of the secret. Only the id and hash reach the tenant; the secret goes to the caller once
/// and Tidegate keeps it nowhere.
pub struct NewKey {
    /// The key's id, which names it in lists and to revoke it.
    pub id: KeyId,
    /// The secret its holder sends, shown once.
    pub secret: Token,
    /// The secret's hash, which the tenant keeps.
    pub hash: KeyHash,
}

/// Makes a [`NewKey`]. `rng` must be cryptographically secure (the server passes `rand::rng()`).
pub fn new_key(rng: &mut impl CryptoRng) -> NewKey {
    let id = new_key_id(rng);
    let secret = new_token(TokenKind::Key, rng);
    let hash = hash_key(secret.expose());
    NewKey { id, secret, hash }
}

/// PKCE's S256 challenge for a verifier (RFC 7636): its SHA-256, in unpadded base64url.
pub fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// The credential in an `Authorization` header, as the REST API reads it: the header must start
/// with `Bearer` (in any case) and a space; any further spaces are skipped, and the rest is the
/// credential. Spaces and tabs around the header's value are ignored. `None` when there is no
/// credential.
pub fn bearer_credential(header: &str) -> Option<&str> {
    let header = header.trim_matches([' ', '\t']);
    let scheme = header.get(..6)?;
    let rest = header.get(6..)?;
    if !scheme.eq_ignore_ascii_case("bearer") || !rest.starts_with(' ') {
        return None;
    }
    let credential = rest.trim_start_matches(' ');
    (!credential.is_empty()).then_some(credential)
}

/// What a bearer token is, to the REST API, before anything is looked up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApiBearer {
    /// An API key, by its secret's hash. Whether it is one of a tenant's keys is decided by that
    /// tenant, as the call starts.
    Key(KeyHash),
    /// A person's session token, to look up in the sessions. A [`Token`], so `Debug` hides it.
    Session(Token),
}

/// What a bearer token is, to the REST API: an API key (`tg_` and 43 base64url characters), a
/// session (`tgs_` and 43), or neither, as an agent's access token is, since those are for the
/// MCP endpoint only. Nothing is looked up, so a malformed token costs nothing.
pub fn classify_bearer(token: &str) -> Option<ApiBearer> {
    if has_random_part(token, TokenKind::Key) {
        Some(ApiBearer::Key(hash_key(token)))
    } else if has_random_part(token, TokenKind::Session) {
        Some(ApiBearer::Session(Token(token.to_owned())))
    } else {
        None
    }
}

/// The agent's access token in an `Authorization` header, as the MCP endpoint reads it: exactly
/// `Bearer ` (in any case, one space) and a `tga_` token. `None` for anything else.
pub fn mcp_access_token(header: &str) -> Option<&str> {
    let header = header.trim_matches([' ', '\t']);
    let scheme = header.get(..7)?;
    let token = header.get(7..)?;
    (scheme.eq_ignore_ascii_case("bearer ") && has_random_part(token, TokenKind::Access))
        .then_some(token)
}

/// What a well-formed `Authorization: Bearer` header carries, with its SHA-256 computed once: an
/// API key (`tg_`), a person's session (`tgs_`), or an agent's access token (`tga_`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BearerToken {
    /// An API key, by its secret's hash.
    Key(KeyHash),
    /// A person's session token and its SHA-256 hex hash.
    Session {
        /// The session token.
        token: Token,
        /// The token's SHA-256 in lowercase hex.
        hash: String,
    },
    /// An agent's OAuth access token, by its SHA-256 in lowercase hex.
    Access(String),
}

impl BearerToken {
    /// The token's SHA-256 in lowercase hex, for identifying the caller in the load gate.
    pub fn hash(&self) -> &str {
        match self {
            Self::Key(hash) => hash.as_str(),
            Self::Session { hash, .. } | Self::Access(hash) => hash,
        }
    }

    /// The REST API credential this bearer carries, if any (`tga_` is MCP-only).
    pub fn into_api_bearer(self) -> Option<ApiBearer> {
        match self {
            Self::Key(hash) => Some(ApiBearer::Key(hash)),
            Self::Session { token, .. } => Some(ApiBearer::Session(token)),
            Self::Access(_) => None,
        }
    }
}

/// Parses a well-formed bearer token (`tg_`, `tgs_`, or `tga_`) from an `Authorization` header
/// and computes its SHA-256 once, so the load gate and credential extractor share the work.
pub fn parse_bearer(header: &str) -> Option<BearerToken> {
    let token = bearer_credential(header)?;
    if has_random_part(token, TokenKind::Key) {
        Some(BearerToken::Key(hash_key(token)))
    } else if has_random_part(token, TokenKind::Session) {
        Some(BearerToken::Session {
            hash: sha256_hex(token),
            token: Token(token.to_owned()),
        })
    } else if has_random_part(token, TokenKind::Access) {
        Some(BearerToken::Access(sha256_hex(token)))
    } else {
        None
    }
}

/// Whether `token` is the kind's prefix and then exactly 43 base64url characters.
fn has_random_part(token: &str, kind: TokenKind) -> bool {
    token.strip_prefix(kind.prefix()).is_some_and(|random| {
        random.len() == 43
            && random
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

/// Bytes in lowercase hex.
fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    text
}
