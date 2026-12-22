//! The extractors API handlers take, in this order, so authentication runs before any input is
//! decoded: a credential ([`Credential`] or [`SignedInPerson`]), then path and query parameters
//! ([`Params`], [`QueryParams`]), then the body ([`Payload`]). Each refuses with the envelope:
//! 401 or 403 for the credential, 400 saying what and where for bad input, 415 for a body that
//! isn't declared JSON. A body past its limit, or too slow to arrive, never gets here: the load gate
//! refuses it ([`crate::load`]).
//!
//! A 400's message starts with where the bad value is: `path.tenant`, `query.before`, `body`, or
//! `body.` and the field's path (`body.labels`, `body.groupBy[0]`), then says what is wrong with
//! it, in the value rule's own words. serde's position suffix (` at line 1 column 42`) is kept only
//! for malformed JSON, which it places instead of a path; for a value that breaks a rule, the
//! path already says where, and the position would only be noise.
//!
//! A `POST` or `PUT` with no body at all, whatever its content type, is 400: the request lacks
//! its body, and sending one is the fix. A body sent without `content-type: application/json` (or
//! with another type) is 415, since it may be well formed but undeclared.

use std::borrow::Cow;
use std::collections::HashSet;
use std::hash::Hash;

use axum::RequestPartsExt;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{FromRequest, FromRequestParts, RawPathParams, Request};
use axum::http::StatusCode;
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::request::Parts;
use serde::de::value::{Error as DeValueError, StrDeserializer};
use serde::de::{DeserializeOwned, DeserializeSeed, Deserializer, MapAccess, Visitor};
use tidegate_domain::access::{Caller, SignedIn};
use tidegate_domain::credentials::{ApiBearer, Token, bearer_credential, classify_bearer};
use tidegate_domain::errors::{BadRequest, UnsupportedMediaType};
use tidegate_domain::ids::{KeyHash, PersonId};

use crate::AppState;
use crate::http::error::{ApiError, Rejection};
use crate::load::{token_proven, token_refused};

/// Bearer credential already parsed and hashed by [`crate::load::gate`], avoiding a second
/// SHA-256 pass in [`Credential::from_request_parts`].
#[derive(Clone, Debug)]
pub(crate) struct PreParsedBearer(pub(crate) Option<ApiBearer>);

/// The bearer credential a tenant call names: an API key, which only the tenant looks up, as
/// the call starts, or a person's session, looked up here, with when it was made and the
/// provider and email that signed them in. No credential, or an unknown or expired session, is
/// 401.
#[derive(Clone, Debug)]
pub enum Credential {
    /// An API key, by its hash.
    Key(KeyHash),
    /// A signed-in person.
    Person(SignedInPerson),
}

impl Credential {
    /// The caller the tenant identifies.
    pub fn caller(&self) -> Caller {
        match self {
            Self::Key(hash) => Caller::Key(hash.clone()),
            Self::Person(signed_in) => Caller::Person {
                person: signed_in.person.clone(),
                signed_in: signed_in.signed_in.clone(),
            },
        }
    }
}

impl FromRequestParts<AppState> for Credential {
    type Rejection = Rejection;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Rejection> {
        let token = match parts.extensions.remove::<PreParsedBearer>() {
            Some(PreParsedBearer(token)) => token,
            None => parts
                .headers
                .get(AUTHORIZATION)
                .and_then(|header| header.to_str().ok())
                .and_then(bearer_credential)
                .and_then(classify_bearer),
        };
        match token {
            None => Err(ApiError::Unauthorized),
            Some(ApiBearer::Key(hash)) => Ok(Self::Key(hash)),
            Some(ApiBearer::Session(session)) => {
                match state.accounts.session(session.expose()).await {
                    Ok(Some(found)) => {
                        token_proven();
                        Ok(Self::Person(SignedInPerson {
                            person: found.person,
                            signed_in: SignedIn::Session {
                                created_at: found.created_at,
                                provider: found.provider,
                                email: found.email,
                                hosted_domain: found.hosted_domain,
                            },
                            session,
                        }))
                    }
                    Ok(None) => {
                        token_refused();
                        Err(ApiError::Unauthorized)
                    }
                    Err(error) => Err(ApiError::failed(&error)),
                }
            }
        }
    }
}

/// A person signed in with a session, as the account routes need: a [`Credential`] that is an
/// API key is 403.
#[derive(Clone, Debug)]
pub struct SignedInPerson {
    /// The person.
    pub person: PersonId,
    /// How they signed in: when the session was made, and the provider and email that made it.
    pub signed_in: SignedIn,
    /// The session token the request carried, which signing out ends. A [`Token`], so `Debug`
    /// (and any log line built from it) hides it.
    pub session: Token,
}

impl FromRequestParts<AppState> for SignedInPerson {
    type Rejection = Rejection;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Rejection> {
        match Credential::from_request_parts(parts, state).await? {
            Credential::Person(signed_in) => Ok(signed_in),
            Credential::Key(_) => Err(ApiError::Forbidden),
        }
    }
}

/// Path parameters, decoded by their types' rules; a bad one is 400 naming it.
#[derive(Clone, Debug)]
pub struct Params<T>(pub T);

impl<T: DeserializeOwned + Send> FromRequestParts<AppState> for Params<T> {
    type Rejection = Rejection;

    async fn from_request_parts(parts: &mut Parts, _state: &AppState) -> Result<Self, Rejection> {
        // The router has percent-decoded each parameter; one that isn't UTF-8 once decoded is
        // the only way this fails for a matched route.
        let params = parts
            .extract::<RawPathParams>()
            .await
            .map_err(|rejection| {
                if rejection.status() == StatusCode::BAD_REQUEST {
                    ApiError::BadRequest(BadRequest::new(format!(
                        "path: {}",
                        rejection.body_text()
                    )))
                } else {
                    ApiError::failed(&rejection)
                }
            })?;
        let pairs = params
            .iter()
            .map(|(name, value)| (Cow::Borrowed(name), Cow::Borrowed(value)));
        decode_strings("path", pairs).map(Self)
    }
}

/// Query parameters, decoded by their types' rules; a bad, repeated, or unknown one is 400
/// naming it.
#[derive(Clone, Debug)]
pub struct QueryParams<T>(pub T);

impl<T: DeserializeOwned + Send> FromRequestParts<AppState> for QueryParams<T> {
    type Rejection = Rejection;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &AppState,
    ) -> impl Future<Output = Result<Self, Rejection>> + Send {
        // Reading the query needs no waiting.
        std::future::ready(decode_query(parts.uri.query().unwrap_or_default()).map(Self))
    }
}

/// `T` from a query string, refusing a parameter given more than once.
fn decode_query<T: DeserializeOwned>(query: &str) -> Result<T, Rejection> {
    let pairs = url::form_urlencoded::parse(query.as_bytes());
    if let Some(name) = first_repeated(pairs.map(|(name, _)| name)) {
        return Err(ApiError::BadRequest(BadRequest::new(format!(
            "query.{name}: given more than once"
        ))));
    }
    decode_strings("query", pairs)
}

/// The first of `names` that an earlier one equals, in time linear in how many there are: a query
/// string may be long, and is read before anyone knows who sent it.
pub fn first_repeated<T: Eq + Hash>(names: impl IntoIterator<Item = T>) -> Option<T> {
    let mut seen = HashSet::new();
    for name in names {
        if seen.contains(&name) {
            return Some(name);
        }
        seen.insert(name);
    }
    None
}

/// `T` from named strings, borrowing each entry without constructing an intermediate
/// `serde_json::Map`, so each type's string rules (and `deny_unknown_fields`) apply; a refusal
/// names `place` and the parameter.
fn decode_strings<'a, T: DeserializeOwned>(
    place: &str,
    pairs: impl Iterator<Item = (Cow<'a, str>, Cow<'a, str>)>,
) -> Result<T, Rejection> {
    serde_path_to_error::deserialize(StringMapDeserializer { pairs, value: None }).map_err(
        |error| {
            let location = located(place, error.path());
            ApiError::BadRequest(BadRequest::new(format!("{location}: {}", error.inner())))
        },
    )
}

/// A borrowing serde `Deserializer` over `(key, value)` string pairs.
struct StringMapDeserializer<'a, I> {
    pairs: I,
    value: Option<Cow<'a, str>>,
}

impl<'de, 'a, I> Deserializer<'de> for StringMapDeserializer<'a, I>
where
    I: Iterator<Item = (Cow<'a, str>, Cow<'a, str>)>,
{
    type Error = DeValueError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_map(self)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

impl<'de, 'a, I> MapAccess<'de> for StringMapDeserializer<'a, I>
where
    I: Iterator<Item = (Cow<'a, str>, Cow<'a, str>)>,
{
    type Error = DeValueError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        let Some((key, value)) = self.pairs.next() else {
            return Ok(None);
        };
        self.value = Some(value);
        seed.deserialize(StrDeserializer::<DeValueError>::new(key.as_ref()))
            .map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        let value = self.value.take().unwrap_or(Cow::Borrowed(""));
        seed.deserialize(StrDeserializer::<DeValueError>::new(value.as_ref()))
    }
}

/// A JSON request body, decoded by its type's rules (unknown fields refused). A body not sent as
/// `content-type: application/json` is 415; malformed JSON or a value that breaks a rule is 400
/// with the path to it, such as `body.labels: key "bad key" is not a label key: …`.
#[derive(Clone, Debug)]
pub struct Payload<T>(pub T);

impl<T: DeserializeOwned> FromRequest<AppState> for Payload<T> {
    type Rejection = Rejection;

    async fn from_request(request: Request, state: &AppState) -> Result<Self, Rejection> {
        let has_content_type = match request.headers().get(CONTENT_TYPE) {
            Some(header) => {
                let valid = header.to_str().is_ok_and(is_json);
                if !valid {
                    let given = String::from_utf8_lossy(header.as_bytes());
                    return Err(ApiError::UnsupportedMediaType(UnsupportedMediaType::new(
                        Some(&given),
                    )));
                }
                true
            }
            None => false,
        };
        let body = Bytes::from_request(request, state)
            .await
            .map_err(|rejection| body_rejection(&rejection))?;
        if body.is_empty() {
            return Err(ApiError::BadRequest(BadRequest::new(
                "body: the request has none; send a JSON value, with content-type: application/json",
            )));
        }
        if !has_content_type {
            return Err(ApiError::UnsupportedMediaType(UnsupportedMediaType::new(
                None,
            )));
        }
        decode_body(&body).map(Self)
    }
}

/// Why a body couldn't be read: 413 past the limit of a route the load gate lets pass, else 400,
/// saying what failed.
fn body_rejection(rejection: &BytesRejection) -> Rejection {
    if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
        ApiError::PayloadTooLarge
    } else {
        ApiError::BadRequest(BadRequest::new(format!(
            "body: it could not be read: {}",
            rejection.body_text()
        )))
    }
}

/// Whether a `content-type` declares JSON: `application/json`, in any case, with any parameters
/// such as `charset=utf-8`. The API's bodies and the MCP endpoint's both use it.
pub(crate) fn is_json(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .is_some_and(|essence| essence.trim().eq_ignore_ascii_case("application/json"))
}

/// `T` from a body's JSON, which must be one value with nothing after it.
fn decode_body<T: DeserializeOwned>(body: &[u8]) -> Result<T, Rejection> {
    // Fast path: deserialize directly without path tracking; only re-run with
    // `serde_path_to_error` when decoding fails so happy-path requests skip path-wrapper overhead.
    if let Ok(value) = serde_json::from_slice::<T>(body) {
        return Ok(value);
    }
    // A value that breaks a rule is placed by its path. Malformed or cut-short JSON is placed by
    // its line and column instead, since the field it broke off in may have no name yet.
    let refuse = |path: Option<&serde_path_to_error::Path>, error: &serde_json::Error| {
        let message = match path {
            Some(path) if error.is_data() => {
                format!("{}: {}", located("body", path), without_position(error))
            }
            Some(_) | None => format!("body: {error}"),
        };
        ApiError::BadRequest(BadRequest::new(message))
    };
    let mut deserializer = serde_json::Deserializer::from_slice(body);
    let value = serde_path_to_error::deserialize(&mut deserializer)
        .map_err(|error| refuse(Some(error.path()), error.inner()))?;
    deserializer.end().map_err(|error| refuse(None, &error))?;
    Ok(value)
}

/// Where a value is: `place` (`body`, `path`, `query`) and the path to it within, such as
/// `body.labels` or `body.groupBy[0]`.
fn located(place: &str, path: &serde_path_to_error::Path) -> String {
    let path = path.to_string();
    if path == "." {
        place.to_owned()
    } else if path.starts_with('[') {
        format!("{place}{path}")
    } else {
        format!("{place}.{path}")
    }
}

/// serde's message without its ` at line N column M` suffix.
fn without_position(error: &serde_json::Error) -> String {
    let message = error.to_string();
    if error.line() == 0 {
        return message;
    }
    let suffix = format!(" at line {} column {}", error.line(), error.column());
    message
        .strip_suffix(&suffix)
        .map_or_else(|| message.clone(), str::to_owned)
}
