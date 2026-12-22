//! Signing people in with Google and GitHub, and linking either to a signed-in person.
//!
//! `GET /auth/sign-in` (Google) and `GET /auth/github/sign-in` start the authorization code flow
//! with PKCE and a short-lived cookie holding its state; `GET /auth/callback` and
//! `GET /auth/github/callback` finish it, starting a session and handing the browser its token,
//! or rendering why they couldn't. A link starts from the account API instead
//! ([`start_link`]), which answers the provider's URL to the page that asked, and finishes at the
//! same callback, which attaches the account rather than signing anyone in.
//!
//! The rules (the cookie, the return path, the pages) are `tidegate_domain::sign_in`'s, the code
//! exchanges are [`crate::google`]'s and [`crate::github`]'s, who may sign in (and how a refusal
//! is worded) is the state's sign-in policy's, and the people, their accounts, links, and
//! sessions are the store's accounts.

use axum::extract::{RawQuery, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, COOKIE, LOCATION, REFERRER_POLICY, SET_COOKIE,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use tidegate_domain::errors::Never;
use tidegate_domain::ids::PersonId;
use tidegate_domain::model::{LinkStart, SignInProvider};
use tidegate_domain::policy::ProviderAccount;
use tidegate_domain::sign_in::{
    Callback, CallbackRefusal, PendingSignIn, Purpose, clear_cookie, cookie_name, cookie_value,
    read_callback, sign_in_cookie, signed_in_page,
};
use tidegate_store::accounts::{AccountsError, Link, SignIn};
use url::Url;

use crate::AppState;
use crate::http::error::{ApiError, internal};
use crate::log::ErrorCause;

/// `GET /auth/sign-in?return_to=<path>`: sets the sign-in cookie and redirects to Google. 302.
pub async fn start(State(state): State<AppState>, RawQuery(query): RawQuery) -> Response {
    start_sign_in(&state, SignInProvider::Google, query.as_deref())
}

/// `GET /auth/github/sign-in?return_to=<path>`: sets the sign-in cookie and redirects to GitHub,
/// 302, or answers 404 `GitHub sign-in is off` when it isn't configured.
pub async fn start_github(State(state): State<AppState>, RawQuery(query): RawQuery) -> Response {
    start_sign_in(&state, SignInProvider::GitHub, query.as_deref())
}

/// Starts a sign-in with `provider`: the 302 to it, or the page saying it is off.
fn start_sign_in(state: &AppState, provider: SignInProvider, query: Option<&str>) -> Response {
    let pending = PendingSignIn::start(provider, query, &state.origin, &mut rand::rng());
    let Some(location) = authorization_url(state, &pending) else {
        return refused(state, &CallbackRefusal::Off { provider });
    };
    redirect_to_provider(state, &pending, location.as_str())
}

/// Starts linking an account of `provider`'s to `person`, who is signed in: keeps them under the
/// new sign-in's state, and answers the provider's URL for the page to go to, with the
/// `Set-Cookie` value that ties the callback to this browser. `None` when the provider isn't
/// configured.
pub async fn start_link(
    state: &AppState,
    person: &PersonId,
    provider: SignInProvider,
) -> Result<Option<(LinkStart, String)>, AccountsError> {
    let pending = PendingSignIn::start_link(provider, &mut rand::rng());
    let Some(url) = authorization_url(state, &pending) else {
        return Ok(None);
    };
    state
        .accounts
        .begin_link(person, provider, &pending.state)
        .await?;
    Ok(Some((
        LinkStart {
            url: url.to_string(),
        },
        sign_in_cookie(&state.origin, &pending),
    )))
}

/// Where to send the person for `pending`: its provider's authorization URL, back to that
/// provider's callback. `None` when the provider isn't configured (Google always is).
fn authorization_url(state: &AppState, pending: &PendingSignIn) -> Option<Url> {
    let challenge = pending.code_challenge();
    match pending.provider {
        SignInProvider::Google => Some(state.identity.authorization_url(
            &state.origin.callback_uri(),
            &pending.state,
            &challenge,
        )),
        SignInProvider::GitHub => state.github.as_ref().map(|github| {
            github.authorization_url(
                &state.origin.github_callback_uri(),
                &pending.state,
                &challenge,
            )
        }),
    }
}

/// The 302 to a provider's authorization URL, setting the sign-in's cookie.
fn redirect_to_provider(state: &AppState, pending: &PendingSignIn, location: &str) -> Response {
    let headers = [
        (LOCATION, header_value(location)),
        (
            SET_COOKIE,
            header_value(&sign_in_cookie(&state.origin, pending)),
        ),
        (CACHE_CONTROL, Ok(HeaderValue::from_static("no-store"))),
    ];
    let mut response = StatusCode::FOUND.into_response();
    for (name, value) in headers {
        match value {
            Ok(value) => {
                response.headers_mut().insert(name, value);
            }
            Err(cause) => return internal(cause),
        }
    }
    response
}

/// `GET /auth/callback?code&state`: checks the cookie's state, exchanges the code with Google,
/// and then, for a sign-in, signs the person in, or, for a link, attaches the account to the
/// person who started it and sends them back to their account's page (303). Otherwise it answers
/// a refusal: not invited, the email held by someone else, a failed exchange, an expired attempt.
///
/// Every answer clears the sign-in cookie, however the sign-in ended, and none may be cached.
pub async fn callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let answer = finish(&state, &headers, SignInProvider::Google, query.as_deref()).await;
    ended(answer, &clear_cookie(&state.origin))
}

/// `GET /auth/github/callback?code&state`: as [`callback`], with GitHub, which signs in only the
/// person who linked the account (or one the policy made from it): an account no one linked is
/// refused, `GitHub isn't linked`, whatever its email.
pub async fn callback_github(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let answer = finish(&state, &headers, SignInProvider::GitHub, query.as_deref()).await;
    ended(answer, &clear_cookie(&state.origin))
}

/// A callback's answer, before the headers every one of them carries.
async fn finish(
    state: &AppState,
    headers: &HeaderMap,
    provider: SignInProvider,
    query: Option<&str>,
) -> Response {
    let off = match provider {
        SignInProvider::Google => false,
        SignInProvider::GitHub => state.github.is_none(),
    };
    if off {
        return refused(state, &CallbackRefusal::Off { provider });
    }
    let callback = match read(state, headers, provider, query) {
        Ok(callback) => callback,
        Err(refusal) => return refused(state, &refusal),
    };
    let account = match exchange(state, provider, &callback).await {
        Ok(account) => account,
        Err(response) => return response,
    };
    match callback.pending.purpose {
        Purpose::SignIn => sign_in(state, &account, &callback.pending.back).await,
        Purpose::Link => link(state, &account, &callback.pending).await,
    }
}

/// Trades the callback's code with `provider` for the account it signed in, or answers the 502
/// page, with why on the log line, when it fails (or the page saying the provider is off).
async fn exchange(
    state: &AppState,
    provider: SignInProvider,
    callback: &Callback,
) -> Result<ProviderAccount, Response> {
    let verifier = &callback.pending.verifier;
    match provider {
        SignInProvider::Google => crate::google::exchange(
            &state.http,
            &state.identity,
            &state.origin,
            &callback.code,
            verifier,
            state.clock.now(),
        )
        .await
        .map(ProviderAccount::from)
        .map_err(|error| provider_failed(state, provider, &error)),
        SignInProvider::GitHub => {
            let Some(github) = &state.github else {
                return Err(refused(state, &CallbackRefusal::Off { provider }));
            };
            crate::github::exchange(&state.http, github, &state.origin, &callback.code, verifier)
                .await
                .map(ProviderAccount::from)
                .map_err(|error| provider_failed(state, provider, &error))
        }
    }
}

/// Signs in the person `account` is, as the store and the policy find or make them, and sends
/// them on to `back`.
async fn sign_in(state: &AppState, account: &ProviderAccount, back: &str) -> Response {
    match state
        .accounts
        .sign_in(account, state.sign_in_policy.as_ref())
        .await
    {
        Ok(SignIn::SignedIn { token, .. }) => signed_in(&token, back),
        // GitHub is never linked by email, so no one has it until they link it.
        Ok(SignIn::NotInvited { email }) => match account.provider {
            SignInProvider::Google => refused(state, &CallbackRefusal::NotInvited { email }),
            SignInProvider::GitHub => refused(
                state,
                &CallbackRefusal::NotLinked {
                    provider: account.provider,
                },
            ),
        },
        Ok(SignIn::EmailNotProven { email }) => refused(
            state,
            &CallbackRefusal::EmailNotProven {
                email,
                github: state.github.is_some(),
            },
        ),
        Ok(SignIn::EmailHeld { email }) => refused(state, &CallbackRefusal::EmailHeld { email }),
        Ok(SignIn::NotAdmitted { reason }) => {
            refused(state, &CallbackRefusal::NotAdmitted { reason })
        }
        Err(error) => ApiError::<Never>::failed(&error).into_response(),
    }
}

/// Attaches `account` to the person whose link the sign-in's state names, and sends them back to
/// their account's page.
async fn link(state: &AppState, account: &ProviderAccount, pending: &PendingSignIn) -> Response {
    match state
        .accounts
        .finish_link(account, &pending.state, state.sign_in_policy.as_ref())
        .await
    {
        Ok(Link::Linked { .. }) => match header_value(&pending.back) {
            Ok(location) => {
                let mut response = StatusCode::SEE_OTHER.into_response();
                response.headers_mut().insert(LOCATION, location);
                response
            }
            Err(cause) => internal(cause),
        },
        Ok(Link::LinkedElsewhere) => refused(
            state,
            &CallbackRefusal::LinkedElsewhere {
                provider: account.provider,
            },
        ),
        Ok(Link::EmailHeld) => refused(
            state,
            &CallbackRefusal::EmailHeld {
                email: account.email.clone(),
            },
        ),
        Ok(Link::NotAdmitted { reason }) => {
            refused(state, &CallbackRefusal::NotAdmitted { reason })
        }
        Ok(Link::Expired) => refused(state, &CallbackRefusal::Expired),
        Err(error) => ApiError::<Never>::failed(&error).into_response(),
    }
}

/// The sign-in the request's cookie names, checked against the callback's query for `provider`.
fn read(
    state: &AppState,
    headers: &HeaderMap,
    provider: SignInProvider,
    query: Option<&str>,
) -> Result<Callback, CallbackRefusal> {
    let origin = &state.origin;
    // Read lossily: another cookie on the domain may hold UTF-8, which must not hide ours.
    let cookies: Vec<_> = headers
        .get_all(COOKIE)
        .iter()
        .map(|value| String::from_utf8_lossy(value.as_bytes()))
        .collect();
    let cookie = cookie_value(cookies.iter().map(AsRef::as_ref), cookie_name(origin));
    read_callback(PendingSignIn::parse(cookie, origin), provider, query)
}

/// The page a failed exchange answers, 502, with why on the request's log line, as
/// `docs/operating.md` searches for it: `A sign-in failed: <reason>`, with the whole chain of causes for an
/// unreachable provider.
fn provider_failed(
    state: &AppState,
    provider: SignInProvider,
    error: &(dyn std::error::Error + 'static),
) -> Response {
    let mut response = refused(state, &CallbackRefusal::ProviderFailed { provider });
    response.extensions_mut().insert(ErrorCause(format!(
        "A sign-in failed: {}",
        ErrorCause::of(error).0
    )));
    response
}

/// The page that hands a new session to the web app, and sends the person on to `back`.
fn signed_in(token: &tidegate_domain::credentials::Token, back: &str) -> Response {
    let mut response = html(StatusCode::OK, signed_in_page(token, back));
    response
        .headers_mut()
        .insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

/// The page a refused callback answers, with its status, worded as the policy says, if it does.
fn refused(state: &AppState, refusal: &CallbackRefusal) -> Response {
    let message = state.sign_in_policy.refusal_message(refusal);
    html(refusal.status(), refusal.page_with(message.as_deref()))
}

/// An HTML page.
fn html(status: StatusCode, page: String) -> Response {
    (
        status,
        [(
            CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        )],
        page,
    )
        .into_response()
}

/// `answer` with the headers every callback answer carries: the cookie cleared, and no caching.
fn ended(mut answer: Response, clear: &str) -> Response {
    match header_value(clear) {
        Ok(clear) => {
            let headers = answer.headers_mut();
            headers.insert(SET_COOKIE, clear);
            headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            answer
        }
        Err(cause) => internal(cause),
    }
}

/// A header value made at run time. Everything this module puts in a header is ASCII (a URL as
/// the WHATWG standard serializes it, hex, base64url, a return path as the URL standard reads
/// it, and fixed text), so this fails only on a bug, which is the server's 500.
fn header_value(text: &str) -> Result<HeaderValue, String> {
    HeaderValue::from_str(text)
        .map_err(|error| format!("a sign-in header could not be written: {error}"))
}
