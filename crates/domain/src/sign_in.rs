//! The pure parts of signing a person in: where to send them back, the pending sign-in cookie,
//! and the pages.
//!
//! `/auth/sign-in` sends the browser to Google, and `/auth/github/sign-in` to GitHub; each sends
//! it back to its callback (`/auth/callback`, `/auth/github/callback`), which signs the person in
//! and hands the page its session token, which the page keeps and sends as its bearer token from
//! then on. Between the two, a cookie holds the sign-in's provider, state, and PKCE verifier, so
//! only the browser that started a sign-in can finish it, at its own provider's callback:
//! someone else's code, slipped into a link, finds no matching state. The cookie authenticates
//! nothing, and is gone once the sign-in ends.
//!
//! Linking GitHub to a signed-in person is a sign-in too, started by an API call that carries the
//! person's session, so its cookie is marked as a link. Which person it links is never in the
//! cookie, which its browser could rewrite: the store keeps it, under the sign-in's state's hash.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::StatusCode;
use rand::CryptoRng;
use url::{Url, form_urlencoded};

use crate::credentials::{Token, pkce_challenge, random_hex};
use crate::google::BASE64URL_LOOSE;
use crate::model::SignInProvider;
use crate::site::Origin;

/// How long a sign-in may take, from `/auth/sign-in` to the callback: 10 minutes, in seconds.
pub const SIGN_IN_SECONDS: u32 = 600;

/// Where the pages keep their session token, in `localStorage` (`web/lib/session.ts` reads the
/// same key).
pub const SESSION_STORAGE_KEY: &str = "tidegate:session";

/// Where a person goes when nothing better is named: the pages' first.
const FIRST_PAGE: &str = "/spend";

/// Where a link sends the person back to, once it ends: their account's page.
pub const ACCOUNT_PAGE: &str = "/settings/account";

/// The web app's sign-in page, which offers each provider (`web/app/sign-in.tsx`): not a server
/// path, so the app draws it.
pub const SIGN_IN_PAGE: &str = "/sign-in";

/// Where to send a person once they are signed in: a path on Tidegate's own origin, `/spend`
/// unless `value` names a better one.
///
/// Anything else, such as another site's address, is ignored, so a link cannot use the sign-in to
/// send someone away. The path is read as the browser will read it (the WHATWG URL standard,
/// which drops tabs and line breaks and takes a backslash for a slash), and returned as read, so
/// what the browser goes to is what was checked. A path that reads as starting with `//`, as
/// `/.//evil.com` does once its dot segment is resolved, is ignored too: the browser would take
/// it as another site's address.
pub fn return_path(value: Option<&str>, origin: &Origin) -> String {
    if let Some(value) = value
        && value.starts_with('/')
        && let Ok(base) = Url::parse(origin.as_str())
        && let Ok(url) = base.join(value)
        && url.origin().ascii_serialization() == origin.as_str()
        && !url.path().starts_with("//")
    {
        // The WHATWG `pathname + search + hash`, where an empty query or fragment is no part.
        let mut path = url.path().to_owned();
        if let Some(query) = url.query().filter(|query| !query.is_empty()) {
            path.push('?');
            path.push_str(query);
        }
        if let Some(fragment) = url.fragment().filter(|fragment| !fragment.is_empty()) {
            path.push('#');
            path.push_str(fragment);
        }
        path
    } else {
        FIRST_PAGE.to_owned()
    }
}

/// What a pending sign-in is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// Signing a person in.
    SignIn,
    /// Linking the provider's account to the signed-in person who started it, whom the store
    /// keeps under the state's hash.
    Link,
}

/// A sign-in in progress, as its cookie carries it: the provider, the OAuth state, the PKCE
/// verifier, where to send the person back, and whether it signs in or links.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingSignIn {
    /// The provider it started at, whose callback alone may finish it.
    pub provider: SignInProvider,
    /// 32 lowercase hex digits.
    pub state: String,
    /// 64 lowercase hex digits.
    pub verifier: String,
    /// The return path.
    pub back: String,
    /// Signing in, or linking.
    pub purpose: Purpose,
}

impl PendingSignIn {
    /// A new sign-in at `provider`, started by its `GET /auth/…/sign-in` with this query: a
    /// fresh state and verifier from `rng` (which must be cryptographically secure; the server
    /// passes `rand::rng()`), and the return path its `return_to` parameter names.
    pub fn start(
        provider: SignInProvider,
        query: Option<&str>,
        origin: &Origin,
        rng: &mut impl CryptoRng,
    ) -> Self {
        Self {
            provider,
            state: random_hex(16, rng),
            verifier: random_hex(32, rng),
            back: return_path(query_value(query, "return_to").as_deref(), origin),
            purpose: Purpose::SignIn,
        }
    }

    /// A new link of `provider`'s account to the signed-in person, which sends them back to
    /// their account's page when it ends.
    pub fn start_link(provider: SignInProvider, rng: &mut impl CryptoRng) -> Self {
        Self {
            provider,
            state: random_hex(16, rng),
            verifier: random_hex(32, rng),
            back: ACCOUNT_PAGE.to_owned(),
            purpose: Purpose::Link,
        }
    }

    /// The PKCE S256 challenge for this sign-in's verifier, which the authorization URL carries.
    pub fn code_challenge(&self) -> String {
        pkce_challenge(&self.verifier)
    }

    /// The cookie's value: `state.verifier.base64url(back).provider`, and `.link` for a link.
    ///
    /// The first three parts are the whole cookie the build before this one wrote and reads,
    /// which ignores the rest, so a Google sign-in that starts on one build finishes on either.
    pub fn encode(&self) -> String {
        let link = match self.purpose {
            Purpose::SignIn => "",
            Purpose::Link => ".link",
        };
        format!(
            "{}.{}.{}.{}{link}",
            self.state,
            self.verifier,
            URL_SAFE_NO_PAD.encode(self.back.as_bytes()),
            self.provider.as_str(),
        )
    }

    /// The pending sign-in a cookie's value names, if it is well formed. A cookie of only the
    /// first three parts, as the build before this one wrote it, is a Google sign-in. Its return
    /// path is read again, so a planted cookie can't send the person elsewhere either.
    pub fn parse(value: Option<&str>, origin: &Origin) -> Option<Self> {
        let mut parts = value?.split('.');
        let (state, verifier, back) = (parts.next()?, parts.next()?, parts.next()?);
        if !is_lower_hex(state, 32) || !is_lower_hex(verifier, 64) {
            return None;
        }
        let provider = match parts.next() {
            None => SignInProvider::Google,
            Some(name) => SignInProvider::parse(name)?,
        };
        let purpose = match parts.next() {
            None => Purpose::SignIn,
            Some("link") => Purpose::Link,
            Some(_) => return None,
        };
        if parts.next().is_some() {
            return None;
        }
        let back = BASE64URL_LOOSE.decode(back).ok()?;
        Some(Self {
            provider,
            state: state.to_owned(),
            verifier: verifier.to_owned(),
            back: return_path(Some(&String::from_utf8_lossy(&back)), origin),
            purpose,
        })
    }
}

/// The value of the first cookie named `name` across a request's `Cookie` headers, in order (a
/// browser may send several over HTTP/2). Pairs are separated by `;`, and names and values are
/// trimmed.
pub fn cookie_value<'a>(headers: impl IntoIterator<Item = &'a str>, name: &str) -> Option<&'a str> {
    headers
        .into_iter()
        .flat_map(|header| header.split(';'))
        .find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key.trim() == name).then(|| value.trim())
        })
}

/// The sign-in cookie's name: `__Host-` over HTTPS, which a browser sets only from this origin,
/// over HTTPS, for every path, so no other site or subdomain can plant one. Plain HTTP, as in
/// development, can't have that prefix.
pub fn cookie_name(origin: &Origin) -> &'static str {
    if origin.is_https() {
        "__Host-tidegate-sign-in"
    } else {
        "tidegate-sign-in"
    }
}

/// The `Set-Cookie` value that starts a sign-in: the pending sign-in, for [`SIGN_IN_SECONDS`].
pub fn sign_in_cookie(origin: &Origin, pending: &PendingSignIn) -> String {
    set_cookie(origin, &pending.encode(), SIGN_IN_SECONDS)
}

/// The `Set-Cookie` value that ends a sign-in, however it ended: every callback answer carries it.
pub fn clear_cookie(origin: &Origin) -> String {
    set_cookie(origin, "", 0)
}

fn set_cookie(origin: &Origin, value: &str, max_age: u32) -> String {
    let secure = if origin.is_https() { "; Secure" } else { "" };
    // Lax, since Google sends the browser back with a top-level navigation from its own site.
    format!(
        "{}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}",
        cookie_name(origin)
    )
}

/// A callback that may go on to trade its code: the code the provider sent back, and the sign-in
/// it finishes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Callback {
    /// The authorization code (possibly empty, which the provider then refuses).
    pub code: String,
    /// The sign-in the cookie carried, whose state the callback matched.
    pub pending: PendingSignIn,
}

/// The first checks `provider`'s callback makes, on the sign-in its cookie names (if any) and
/// its query: the sign-in must have started at `provider`, the query's `state` must be the
/// cookie's, and the query must carry a `code` (the provider sends an `error` instead when the
/// person declines, or it refuses).
pub fn read_callback(
    pending: Option<PendingSignIn>,
    provider: SignInProvider,
    query: Option<&str>,
) -> Result<Callback, CallbackRefusal> {
    let state = query_value(query, "state");
    let Some(pending) = pending
        .filter(|pending| pending.provider == provider && state.as_deref() == Some(&pending.state))
    else {
        return Err(CallbackRefusal::Expired);
    };
    let code = query_value(query, "code").ok_or(CallbackRefusal::NotSignedIn { provider })?;
    Ok(Callback { code, pending })
}

/// Why a callback didn't sign the person in, or link their account, each with its status and
/// page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallbackRefusal {
    /// No sign-in cookie, a malformed one, one from another sign-in or another provider, or a
    /// link the store no longer holds. 400 `Sign-in expired`.
    Expired,
    /// This Tidegate doesn't sign people in with the provider. 404 `GitHub sign-in is off`.
    Off {
        /// The provider.
        provider: SignInProvider,
    },
    /// The provider sent no code back. 400 `Not signed in`.
    NotSignedIn {
        /// The provider.
        provider: SignInProvider,
    },
    /// The provider couldn't be reached, or its answer couldn't be used. 502 `Not signed in`.
    ProviderFailed {
        /// The provider.
        provider: SignInProvider,
    },
    /// No organization has added the person's email. 403 `Not in Tidegate yet`.
    NotInvited {
        /// The email Google reported.
        email: String,
    },
    /// The Google account is no person's yet, and it doesn't prove its email
    /// ([`ProviderAccount::proves_email`](crate::policy::ProviderAccount::proves_email)), so
    /// it is neither matched to a person by the email nor made one. The same whether or not
    /// Tidegate knows the email. 403 `Google can't confirm your email`.
    EmailNotProven {
        /// The email Google reported.
        email: String,
        /// Whether this Tidegate signs people in with GitHub too, which the page then suggests.
        github: bool,
    },
    /// No person signs in with this account of the provider's: no admin added them by it, and no
    /// one linked it. 403 `GitHub isn't linked`.
    NotLinked {
        /// The provider.
        provider: SignInProvider,
    },
    /// The account matches no person, and another person, with an account of their own, has its
    /// email, so it can be neither linked to them nor made a person of its own. 403
    /// `Email already in use`.
    EmailHeld {
        /// The email the provider reported.
        email: String,
    },
    /// The deployment's policy refused the account before looking anyone up. 403 `Not signed in`.
    NotAdmitted {
        /// Why, as the policy said it.
        reason: String,
    },
    /// Someone else has linked this account of the provider's already. 409
    /// `Linked to someone else`.
    LinkedElsewhere {
        /// The provider.
        provider: SignInProvider,
    },
}

impl CallbackRefusal {
    /// The page's status.
    pub fn status(&self) -> StatusCode {
        match self {
            Self::Expired | Self::NotSignedIn { .. } => StatusCode::BAD_REQUEST,
            Self::Off { .. } => StatusCode::NOT_FOUND,
            Self::ProviderFailed { .. } => StatusCode::BAD_GATEWAY,
            Self::NotInvited { .. }
            | Self::EmailNotProven { .. }
            | Self::NotLinked { .. }
            | Self::EmailHeld { .. }
            | Self::NotAdmitted { .. } => StatusCode::FORBIDDEN,
            Self::LinkedElsewhere { .. } => StatusCode::CONFLICT,
        }
    }

    /// The page's title.
    pub fn title(&self) -> String {
        match self {
            Self::Expired => "Sign-in expired".to_owned(),
            Self::Off { provider } => format!("{} sign-in is off", provider.title()),
            Self::NotSignedIn { .. } | Self::ProviderFailed { .. } | Self::NotAdmitted { .. } => {
                "Not signed in".to_owned()
            }
            Self::NotInvited { .. } => "Not in Tidegate yet".to_owned(),
            Self::EmailNotProven { .. } => "Google can't confirm your email".to_owned(),
            Self::NotLinked { provider } => format!("{} isn't linked", provider.title()),
            Self::EmailHeld { .. } => "Email already in use".to_owned(),
            Self::LinkedElsewhere { .. } => "Linked to someone else".to_owned(),
        }
    }

    /// The page, as `text/html; charset=utf-8`.
    pub fn page(&self) -> String {
        self.page_with(None)
    }

    /// The page, with `message` (text, which is escaped) in place of its own explanation if
    /// given: a deployment's wording, from its policy's
    /// [`refusal_message`](crate::policy::SignInPolicy::refusal_message).
    pub fn page_with(&self, message: Option<&str>) -> String {
        if let Some(message) = message {
            return error_page(&self.title(), &format!("<p>{}</p>", escape_html(message)));
        }
        match self {
            Self::Expired => error_page(
                &self.title(),
                "<p>This sign-in session expired or couldn't be verified. Please try again.</p>",
            ),
            Self::Off { provider } => error_page(
                &self.title(),
                &format!(
                    "<p>{} sign-in isn't enabled on this server.</p>",
                    provider.title()
                ),
            ),
            Self::NotSignedIn { provider } => error_page(
                &self.title(),
                &format!("<p>{} didn't sign you in. Try again.</p>", provider.title()),
            ),
            Self::ProviderFailed { provider } => error_page(
                &self.title(),
                &format!(
                    "<p>Couldn't complete sign-in with {}. Please try again.</p>",
                    provider.title()
                ),
            ),
            Self::EmailNotProven { email, github } => error_page(
                &self.title(),
                &format!(
                    "<p>Google can't confirm that <strong>{}</strong> is yours, because this
        isn't a Gmail or Google Workspace account. Sign in with a Gmail or Google Workspace account
        that an admin has added to Tidegate, or ask an admin to add {} in Settings → People.</p>",
                    escape_html(email),
                    if *github {
                        "your GitHub username"
                    } else {
                        "yours"
                    }
                ),
            ),
            Self::NotLinked { provider } => error_page(
                &self.title(),
                &format!(
                    "<p>This {0} account isn't linked to anyone in Tidegate yet. Ask an admin to
        add your {0} username, or sign in with Google and link {0} in Settings → Your account.</p>",
                    provider.title()
                ),
            ),
            Self::EmailHeld { email } => error_page(
                &self.title(),
                &format!(
                    "<p><strong>{}</strong> is already associated with another sign-in account. Sign
        in with your existing account instead.</p>",
                    escape_html(email)
                ),
            ),
            Self::NotAdmitted { reason } => {
                error_page(&self.title(), &format!("<p>{}</p>", escape_html(reason)))
            }
            Self::LinkedElsewhere { provider } => error_page(
                &self.title(),
                &format!(
                    "<p>This {0} account is already linked to another user. Try a different {0}
        account.</p>",
                    provider.title()
                ),
            ),
            Self::NotInvited { email } => error_page(
                &self.title(),
                &format!(
                    "<p><strong>{}</strong> hasn't been added to any organization in Tidegate yet.
        Ask an admin to add you in Settings → People, then sign in again.</p>",
                    escape_html(email)
                ),
            ),
        }
    }
}

/// The page a successful sign-in answers, as `text/html; charset=utf-8`: it keeps the session
/// token where every tab of the pages finds it, then goes where the person was going.
pub fn signed_in_page(token: &Token, back: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Signing in · Tidegate</title></head><body><script>localStorage.setItem({}, {});\nlocation.replace({});</script></body></html>",
        script_json(SESSION_STORAGE_KEY),
        script_json(token.expose()),
        script_json(back)
    )
}

/// A page the server draws itself, when a sign-in ends somewhere other than the pages. `body` is
/// HTML already.
fn error_page(title: &str, body: &str) -> String {
    let title = escape_html(title);
    format!(
        r#"<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <title>{title} · Tidegate</title>
    <style>
      body {{ margin: 0; font: 15px/1.5 system-ui, sans-serif; color: #0b1d2c; background: #f6f4ef; }}
      main {{ max-width: 32rem; margin: 15vh auto 0; padding: 0 1rem; }}
      h1 {{ font: italic 2rem/1.2 Georgia, serif; margin: 0 0 1rem; }}
      a {{ color: inherit; }}
      @media (prefers-color-scheme: dark) {{ body {{ color: #e8eef3; background: #0b1520; }} }}
    </style>
  </head>
  <body>
    <main>
      <h1>{title}</h1>
      {body}
      <p><a href="/sign-in">Sign in again</a> · <a href="/">Tidegate</a></p>
    </main>
  </body>
</html>
"#
    )
}

/// A JSON string that is safe inside a `<script>`: no `<` can close it.
fn script_json(value: &str) -> String {
    serde_json::Value::from(value)
        .to_string()
        .replace('<', "\\u003c")
}

/// Text made safe to place in HTML, between tags or in a quoted attribute.
fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// The first value of a query parameter, decoded as `URLSearchParams` decodes it (`+` is a
/// space, and bad UTF-8 becomes U+FFFD).
fn query_value(query: Option<&str>, name: &str) -> Option<String> {
    form_urlencoded::parse(query?.as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// Whether `text` is exactly `digits` lowercase hex digits.
fn is_lower_hex(text: &str, digits: usize) -> bool {
    text.len() == digits && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
