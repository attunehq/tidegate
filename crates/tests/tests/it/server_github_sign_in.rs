//! Signing in with GitHub, and linking it, over HTTP, through a stand-in for GitHub. The
//! exchange's transport is `server_github`'s and the cookie's rules `domain_sign_in`'s; this is
//! the flow: a link started from the account API and finished at the callback, a sign-in that
//! admits only the person who linked the account or whom an admin added by it, adding a person by
//! their GitHub login, and the refusals.
//!
//! The stand-in hands out codes for the account the test chooses, and trades each once, for the
//! client, secret, redirect URI, and PKCE verifier it was issued for. Like GitHub, it answers
//! 200 to a code it won't trade, naming the error in the body.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::json;
use tidegate_domain::credentials::{pkce_challenge, sha256_hex};
use tidegate_domain::github::GitHubProvider;
use tidegate_domain::ids::{PersonId, TenantId};
use tidegate_domain::model::SignInProvider;
use tidegate_domain::policy::{
    Admission, Closed, Joining, ProviderAccount, SignInPolicy, Unmatched,
};
use tidegate_domain::sign_in::CallbackRefusal;
use tidegate_domain::site::Origin;
use tidegate_server::router;
use tokio::net::TcpListener;
use url::Url;

use crate::server_sign_in::{Fixture as SignInFixture, ORIGIN};
use crate::server_support::{Answer, send};

const CLIENT: &str = "Ov23liTidegate";
const SECRET: &str = "the-github-secret";

/// A GitHub account the test signs in as.
#[derive(Clone, Copy)]
struct Account {
    id: u64,
    login: &'static str,
    name: &'static str,
}

const ADA: Account = Account {
    id: 583_231,
    login: "Ada",
    name: "Ada Lovelace",
};
const SAM: Account = Account {
    id: 9_001,
    login: "sam",
    name: "Sam",
};

/// A code the stand-in handed out, with what it was issued for.
struct Issued {
    account: Account,
    redirect_uri: String,
    code_challenge: String,
}

/// An organization's account at GitHub, which the users endpoint answers with `type`
/// `Organization`, and no one signs in as.
const ATTUNEHQ: Account = Account {
    id: 77_000,
    login: "attunehq",
    name: "Attune",
};

/// The stand-in for GitHub: codes it handed out, until each is traded, the tokens it traded
/// them for, the logins the users endpoint was asked for, and whether that endpoint is down.
#[derive(Default)]
struct GitHub {
    codes: Mutex<HashMap<String, Issued>>,
    tokens: Mutex<HashMap<String, Account>>,
    looked_up: Mutex<Vec<String>>,
    users_down: Mutex<bool>,
}

async fn token_endpoint(State(github): State<Arc<GitHub>>, body: Bytes) -> Response {
    let form: HashMap<String, String> = url::form_urlencoded::parse(&body).into_owned().collect();
    let field = |name: &str| form.get(name).map_or("", String::as_str);
    let issued = github.codes.lock().unwrap().remove(field("code"));
    let Some(issued) = issued.filter(|issued| {
        field("client_id") == CLIENT
            && field("client_secret") == SECRET
            && field("redirect_uri") == issued.redirect_uri
            && pkce_challenge(field("code_verifier")) == issued.code_challenge
    }) else {
        return axum::Json(json!({
            "error": "bad_verification_code",
            "error_description": "The code passed is incorrect or expired.",
        }))
        .into_response();
    };
    let token = format!("gho_{}", issued.account.id);
    github
        .tokens
        .lock()
        .unwrap()
        .insert(token.clone(), issued.account);
    axum::Json(json!({ "access_token": token, "token_type": "bearer", "scope": "" }))
        .into_response()
}

fn holder(github: &GitHub, headers: &HeaderMap) -> Option<Account> {
    let bearer = headers.get("authorization")?.to_str().ok()?;
    let token = bearer.strip_prefix("Bearer ")?;
    github.tokens.lock().unwrap().get(token).copied()
}

async fn user_endpoint(State(github): State<Arc<GitHub>>, headers: HeaderMap) -> Response {
    match holder(&github, &headers) {
        Some(account) => {
            axum::Json(json!({ "id": account.id, "login": account.login, "name": account.name }))
                .into_response()
        }
        None => StatusCode::UNAUTHORIZED.into_response(),
    }
}

/// The users endpoint: the account with the login, in any case, for a request with Tidegate's
/// client id and secret as Basic authentication, as GitHub answers it: 404 for no account, and
/// 401 without the credentials. 503 while the test says it's down.
async fn users_endpoint(
    State(github): State<Arc<GitHub>>,
    axum::extract::Path(login): axum::extract::Path<String>,
    headers: HeaderMap,
) -> Response {
    github.looked_up.lock().unwrap().push(login.clone());
    if *github.users_down.lock().unwrap() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let basic = format!(
        "Basic {}",
        base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            format!("{CLIENT}:{SECRET}")
        )
    );
    if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some(basic.as_str()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match [ADA, SAM, ATTUNEHQ]
        .into_iter()
        .find(|account| account.login.eq_ignore_ascii_case(&login))
    {
        Some(account) => axum::Json(json!({
            "id": account.id,
            "login": account.login,
            "name": account.name,
            "type": if account.id == ATTUNEHQ.id { "Organization" } else { "User" },
        }))
        .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The Google sign-in fixture, with GitHub configured against the stand-in.
struct Fixture {
    inner: SignInFixture,
    app: Router,
    github: Arc<GitHub>,
    provider: GitHubProvider,
    next_code: Mutex<u32>,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_policy(Arc::new(Closed)).await
    }

    /// The fixture, under `policy`.
    async fn with_policy(policy: Arc<dyn SignInPolicy>) -> Self {
        let github = Arc::new(GitHub::default());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let stand_in = Router::new()
            .route("/login/oauth/access_token", post(token_endpoint))
            .route("/user", get(user_endpoint))
            .route("/users/{login}", get(users_endpoint))
            .with_state(Arc::clone(&github));
        tokio::spawn(async move { axum::serve(listener, stand_in).await });
        let provider = GitHubProvider::stand_in(
            &Origin::parse(&origin).unwrap(),
            CLIENT.to_owned(),
            SECRET.to_owned(),
        )
        .unwrap();
        let inner = SignInFixture::new().await;
        let app = router(
            inner
                .state
                .clone()
                .with_github(Some(provider.clone()))
                .with_sign_in_policy(policy),
        );
        Self {
            inner,
            app,
            github,
            provider,
            next_code: Mutex::new(0),
        }
    }

    /// An organization whose admin is `email`, signed in with Google: the admin, and a session.
    async fn signed_in_admin(&self, email: &str) -> (PersonId, String) {
        let (_, admin) = self.inner.organization(email).await;
        let session = self.inner.session("google-admin", email).await;
        (admin, session)
    }

    /// The person chooses `account` at GitHub, which sends them back to the callback with a
    /// code issued for what the authorization URL asked: the path and query to visit.
    fn choose(&self, at_github: &Url, account: Account) -> String {
        let param = |name: &str| {
            at_github
                .query_pairs()
                .find(|(key, _)| key == name)
                .map_or_else(
                    || panic!("no {name} was sent to GitHub: {at_github}"),
                    |(_, value)| value.into_owned(),
                )
        };
        let code = {
            let mut next = self.next_code.lock().unwrap();
            *next += 1;
            format!("code-{next}")
        };
        self.github.codes.lock().unwrap().insert(
            code.clone(),
            Issued {
                account,
                redirect_uri: param("redirect_uri"),
                code_challenge: param("code_challenge"),
            },
        );
        format!("/auth/github/callback?code={code}&state={}", param("state"))
    }

    /// Starts a link from the account API with `session`: GitHub's URL and the cookie it set.
    async fn start_link(&self, session: &str) -> (Url, String) {
        let bearer = format!("Bearer {session}");
        let started = send(
            &self.app,
            "POST",
            "/account/links/github",
            &[("authorization", &bearer)],
            Body::empty(),
        )
        .await;
        assert_eq!(started.status, StatusCode::OK, "{started:?}");
        assert_eq!(started.header("cache-control"), "no-store");
        let body: serde_json::Value = serde_json::from_str(&started.body).unwrap();
        let url = Url::parse(body["url"].as_str().unwrap()).unwrap();
        (url, cookie_of(&started))
    }

    /// Links `account` to the person `session` signs in, as a browser would: what the callback
    /// answered.
    async fn link(&self, session: &str, account: Account) -> Answer {
        let (at_github, cookie) = self.start_link(session).await;
        let callback = self.choose(&at_github, account);
        self.visit(&callback, Some(&cookie)).await
    }

    /// Signs in with `account` from `/auth/github/sign-in?return_to=/keys`: what the callback
    /// answered.
    async fn sign_in(&self, account: Account) -> Answer {
        let started = self
            .visit("/auth/github/sign-in?return_to=%2Fkeys", None)
            .await;
        assert_eq!(started.status, StatusCode::FOUND, "{started:?}");
        let at_github = Url::parse(started.header("location")).unwrap();
        let callback = self.choose(&at_github, account);
        self.visit(&callback, Some(&cookie_of(&started))).await
    }

    async fn visit(&self, path: &str, cookie: Option<&str>) -> Answer {
        let headers: Vec<(&str, &str)> = cookie
            .map(|cookie| ("cookie", cookie))
            .into_iter()
            .collect();
        send(&self.app, "GET", path, &headers, Body::empty()).await
    }

    /// Adds a person to `tenant` with `body`, as the person `session` signs in.
    async fn add(&self, session: &str, tenant: &TenantId, body: serde_json::Value) -> Answer {
        let bearer = format!("Bearer {session}");
        send(
            &self.app,
            "POST",
            &format!("/tenants/{tenant}/members"),
            &[
                ("authorization", &bearer),
                ("content-type", "application/json"),
            ],
            Body::from(body.to_string()),
        )
        .await
    }

    async fn person_of(&self, token: &str) -> Option<PersonId> {
        self.inner
            .state
            .accounts
            .session(token)
            .await
            .unwrap()
            .map(|session| session.person)
    }

    async fn sessions(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM sessions")
            .fetch_one(&self.inner.database.pool)
            .await
            .unwrap()
    }
}

fn cookie_of(answer: &Answer) -> String {
    answer
        .header("set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

/// The session token a sign-in's page keeps, and where it sends the person.
fn kept_by_page(page: &Answer) -> (String, String) {
    assert_eq!(page.status, StatusCode::OK, "{page:?}");
    assert_eq!(cookie_of(page), "tidegate-sign-in=");
    let between = |before: &str, after: &str| {
        let start = page.body.find(before).unwrap() + before.len();
        let end = start + page.body[start..].find(after).unwrap();
        page.body[start..end].to_owned()
    };
    (
        between(r#"localStorage.setItem("tidegate:session", ""#, "\""),
        between(r#"location.replace(""#, "\""),
    )
}

#[track_caller]
fn assert_refused(page: &Answer, status: u16, title: &str) {
    assert_eq!(page.status.as_u16(), status, "{page:?}");
    assert_eq!(page.header("cache-control"), "no-store");
    assert_eq!(cookie_of(page), "tidegate-sign-in=");
    assert!(
        page.body.contains(&format!("<h1>{title}</h1>")),
        "expected the page {title:?}, got {}",
        page.body
    );
}

#[tokio::test]
async fn links_github_from_the_account_then_signs_that_person_in_with_it() {
    let fixture = Fixture::new().await;
    let (admin, session) = fixture.signed_in_admin("admin@example.test").await;

    let (at_github, cookie) = fixture.start_link(&session).await;
    let query: HashMap<_, _> = at_github.query_pairs().into_owned().collect();
    assert_eq!(at_github.path(), "/login/oauth/authorize");
    assert_eq!(query["client_id"], CLIENT);
    assert_eq!(
        query["redirect_uri"],
        format!("{ORIGIN}/auth/github/callback")
    );
    assert!(!query.contains_key("scope"), "{at_github}");
    assert_eq!(query["code_challenge_method"], "S256");
    // The cookie names the state, and that it is a link, but not whose.
    let value = cookie.strip_prefix("tidegate-sign-in=").unwrap();
    assert!(
        value.starts_with(&format!("{}.", query["state"])),
        "{value}"
    );
    assert!(value.ends_with(".github.link"), "{value}");
    assert!(!value.contains(admin.as_str()), "{value}");

    let linked = fixture
        .visit(&fixture.choose(&at_github, ADA), Some(&cookie))
        .await;
    assert_eq!(linked.status, StatusCode::SEE_OTHER, "{linked:?}");
    assert_eq!(linked.header("location"), "/settings/account");
    assert_eq!(cookie_of(&linked), "tidegate-sign-in=");
    // Linking signs no one in: the person already has their session.
    assert_eq!(fixture.sessions().await, 1);
    let account = fixture.inner.state.accounts.account(&admin).await.unwrap();
    assert_eq!(
        account.person.providers,
        [SignInProvider::Google, SignInProvider::GitHub]
    );

    let page = fixture.sign_in(ADA).await;
    let (token, next) = kept_by_page(&page);
    assert_eq!(next, "/keys");
    assert_eq!(fixture.person_of(&token).await, Some(admin.clone()));
    // The name GitHub gave is the person's now; their email is still the one they were added by,
    // not GitHub's no-reply address.
    let account = fixture.inner.state.accounts.account(&admin).await.unwrap();
    assert_eq!(account.person.name.as_deref(), Some("Ada Lovelace"));
    assert_eq!(account.person.email.as_str(), "admin@example.test");
    // The session records what vouched for it: GitHub, and the account's no-reply address.
    let (provider, email): (Option<String>, Option<String>) =
        sqlx::query_as("SELECT provider, email FROM sessions WHERE hash = $1")
            .bind(sha256_hex(&token))
            .fetch_one(&fixture.inner.database.pool)
            .await
            .unwrap();
    assert_eq!(provider.as_deref(), Some("github"));
    assert_eq!(
        email.as_deref(),
        Some(format!("{}+ada@users.noreply.github.com", ADA.id).as_str())
    );
}

#[tokio::test]
async fn links_only_from_a_sign_in_in_the_last_ten_minutes() {
    let fixture = Fixture::new().await;
    let (_, session) = fixture.signed_in_admin("admin@example.test").await;
    // Made more than ten minutes ago, as a session someone kept since would be.
    sqlx::query("UPDATE sessions SET created_at = created_at - 600001 WHERE hash = $1")
        .bind(sha256_hex(&session))
        .execute(&fixture.inner.database.pool)
        .await
        .unwrap();

    let bearer = format!("Bearer {session}");
    let refused = send(
        &fixture.app,
        "POST",
        "/account/links/github",
        &[("authorization", &bearer)],
        Body::empty(),
    )
    .await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{refused:?}");
    let body: serde_json::Value = serde_json::from_str(&refused.body).unwrap();
    assert_eq!(body["_tag"], "SignInAgain");
    assert!(refused.headers.get("set-cookie").is_none(), "{refused:?}");
    let links: i64 = sqlx::query_scalar("SELECT count(*) FROM identity_links")
        .fetch_one(&fixture.inner.database.pool)
        .await
        .unwrap();
    assert_eq!(links, 0);

    // Signed in again, the person links.
    let again = fixture
        .inner
        .session("google-admin", "admin@example.test")
        .await;
    fixture.start_link(&again).await;
}

#[tokio::test]
async fn turns_away_a_github_account_no_one_linked_and_makes_no_one() {
    let fixture = Fixture::new().await;
    fixture.inner.organization("ada@example.test").await;

    let page = fixture.sign_in(ADA).await;

    assert_refused(&page, 403, "GitHub isn&#39;t linked");
    assert!(
        page.body
            .contains("Ask an admin to\n        add your GitHub username"),
        "{}",
        page.body
    );
    assert_eq!(fixture.sessions().await, 0);
    let identities: i64 =
        sqlx::query_scalar("SELECT count(*) FROM person_identities WHERE provider = 'github'")
            .fetch_one(&fixture.inner.database.pool)
            .await
            .unwrap();
    assert_eq!(identities, 0);
    let people: i64 = sqlx::query_scalar("SELECT count(*) FROM people")
        .fetch_one(&fixture.inner.database.pool)
        .await
        .unwrap();
    assert_eq!(people, 1);
}

#[tokio::test]
async fn refuses_to_link_an_account_someone_else_linked() {
    let fixture = Fixture::new().await;
    let (tenant, admin) = fixture.inner.organization("admin@example.test").await;
    let admin_session = fixture
        .inner
        .session("google-admin", "admin@example.test")
        .await;
    fixture
        .inner
        .add_member(&tenant, &admin, "sam@example.test")
        .await;
    let sam_session = fixture
        .inner
        .session("google-sam", "sam@example.test")
        .await;
    assert_eq!(
        fixture.link(&admin_session, ADA).await.status,
        StatusCode::SEE_OTHER
    );

    let page = fixture.link(&sam_session, ADA).await;

    assert_refused(&page, 409, "Linked to someone else");
    // Ada's account still signs in only the admin.
    let (token, _) = kept_by_page(&fixture.sign_in(ADA).await);
    assert_eq!(fixture.person_of(&token).await, Some(admin));
    // And Sam may link their own.
    assert_eq!(
        fixture.link(&sam_session, SAM).await.status,
        StatusCode::SEE_OTHER
    );
}

#[tokio::test]
async fn a_link_finishes_only_in_the_browser_that_started_it_and_only_once() {
    let fixture = Fixture::new().await;
    let (_, session) = fixture.signed_in_admin("admin@example.test").await;
    let (at_github, cookie) = fixture.start_link(&session).await;
    let callback = fixture.choose(&at_github, ADA);

    // Without its cookie, the link is no link.
    assert_refused(
        &fixture.visit(&callback, None).await,
        400,
        "Sign-in expired",
    );
    // A link's cookie, rewritten as a sign-in's, signs no one in.
    let as_sign_in = cookie.strip_suffix(".link").unwrap().to_owned();
    let callback = fixture.choose(&at_github, ADA);
    assert_refused(
        &fixture.visit(&callback, Some(&as_sign_in)).await,
        403,
        "GitHub isn&#39;t linked",
    );
    // The state's link was not spent by that: the cookie as set still links, once.
    let callback = fixture.choose(&at_github, ADA);
    assert_eq!(
        fixture.visit(&callback, Some(&cookie)).await.status,
        StatusCode::SEE_OTHER
    );
    let callback = fixture.choose(&at_github, SAM);
    assert_refused(
        &fixture.visit(&callback, Some(&cookie)).await,
        400,
        "Sign-in expired",
    );
}

#[tokio::test]
async fn a_cookie_from_a_google_sign_in_finishes_no_github_one() {
    let fixture = Fixture::new().await;
    let google = fixture.visit("/auth/sign-in", None).await;
    let started = fixture.visit("/auth/github/sign-in", None).await;
    let at_github = Url::parse(started.header("location")).unwrap();
    let callback = fixture.choose(&at_github, ADA);

    let page = fixture.visit(&callback, Some(&cookie_of(&google))).await;

    assert_refused(&page, 400, "Sign-in expired");
}

#[tokio::test]
async fn answers_502_and_logs_why_when_github_answers_200_naming_an_error() {
    let fixture = Fixture::new().await;
    let started = fixture.visit("/auth/github/sign-in", None).await;
    let at_github = Url::parse(started.header("location")).unwrap();
    let state = at_github
        .query_pairs()
        .find(|(key, _)| key == "state")
        .unwrap()
        .1
        .into_owned();

    // The stand-in never issued this code, and answers 200 with `bad_verification_code`.
    let page = fixture
        .visit(
            &format!("/auth/github/callback?code=forged&state={state}"),
            Some(&cookie_of(&started)),
        )
        .await;

    assert_refused(&page, 502, "Not signed in");
    let errors: Vec<_> = fixture
        .inner
        .lines
        .all()
        .into_iter()
        .filter(|line| line["level"] == "ERROR")
        .collect();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0]["path"], "/auth/github/callback");
    assert_eq!(
        errors[0]["cause"],
        "A sign-in failed: GitHub refused the code: bad_verification_code"
    );
}

#[tokio::test]
async fn a_tidegate_without_github_says_so_everywhere() {
    let fixture = SignInFixture::new().await;
    fixture.organization("admin@example.test").await;
    let session = fixture.session("google-admin", "admin@example.test").await;
    let app = &fixture.app;

    let start = send(app, "GET", "/auth/github/sign-in", &[], Body::empty()).await;
    assert_eq!(start.status, StatusCode::NOT_FOUND);
    assert!(
        start.body.contains("<h1>GitHub sign-in is off</h1>"),
        "{}",
        start.body
    );
    let callback = send(
        app,
        "GET",
        "/auth/github/callback?code=a&state=b",
        &[],
        Body::empty(),
    )
    .await;
    assert_eq!(callback.status, StatusCode::NOT_FOUND);
    let bearer = format!("Bearer {session}");
    let link = send(
        app,
        "POST",
        "/account/links/github",
        &[("authorization", &bearer)],
        Body::empty(),
    )
    .await;
    assert_eq!(link.status, StatusCode::NOT_FOUND, "{link:?}");
    let body: serde_json::Value = serde_json::from_str(&link.body).unwrap();
    assert_eq!(body["provider"], "github", "{body}");
    let providers = send(app, "GET", "/auth/providers", &[], Body::empty()).await;
    assert_eq!(providers.body, r#"{"providers":["google"]}"#);
}

#[tokio::test]
async fn lists_github_among_the_ways_to_sign_in_when_it_is_configured() {
    let fixture = Fixture::new().await;

    let providers = fixture.visit("/auth/providers", None).await;

    assert_eq!(providers.status, StatusCode::OK);
    assert_eq!(providers.body, r#"{"providers":["google","github"]}"#);
}

/// A deployment's policy: closed, refusing any GitHub account named `banned`, and wording the
/// not-linked page its own way.
#[derive(Debug)]
struct Worded;

impl SignInPolicy for Worded {
    fn admit(&self, account: &ProviderAccount) -> Admission {
        if account.name.as_deref() == Some("banned") {
            Admission::Refuse {
                reason: "This account can't use Tidegate <here>.".to_owned(),
            }
        } else {
            Admission::Admit
        }
    }

    fn unmatched(&self, _account: &ProviderAccount) -> Unmatched {
        Unmatched::NotInvited
    }

    fn refusal_message(&self, refusal: &CallbackRefusal) -> Option<String> {
        match refusal {
            CallbackRefusal::NotLinked { .. } => Some("Write to us & we'll <help>.".to_owned()),
            CallbackRefusal::Expired
            | CallbackRefusal::Off { .. }
            | CallbackRefusal::NotSignedIn { .. }
            | CallbackRefusal::ProviderFailed { .. }
            | CallbackRefusal::NotInvited { .. }
            | CallbackRefusal::EmailNotProven { .. }
            | CallbackRefusal::EmailHeld { .. }
            | CallbackRefusal::NotAdmitted { .. }
            | CallbackRefusal::LinkedElsewhere { .. } => None,
        }
    }

    fn joining(&self) -> Joining {
        Joining::WhenAdded
    }
}

#[tokio::test]
async fn a_deployments_policy_may_refuse_an_account_and_word_a_refusal_its_own_way() {
    let fixture = Fixture::with_policy(Arc::new(Worded)).await;

    let page = fixture.sign_in(ADA).await;
    assert_refused(&page, 403, "GitHub isn&#39;t linked");
    assert!(
        page.body
            .contains("<p>Write to us &amp; we&#39;ll &lt;help&gt;.</p>"),
        "{}",
        page.body
    );
    assert!(!page.body.contains("Sign in with Google"), "{}", page.body);

    let banned = Account {
        id: 1,
        login: "banned",
        name: "banned",
    };
    let page = fixture.sign_in(banned).await;
    assert_refused(&page, 403, "Not signed in");
    assert!(
        page.body
            .contains("<p>This account can&#39;t use Tidegate &lt;here&gt;.</p>"),
        "{}",
        page.body
    );
}

/// The body of an answer, as JSON.
fn body_of(answer: &Answer) -> serde_json::Value {
    serde_json::from_str(&answer.body).unwrap_or_else(|_| panic!("not JSON: {answer:?}"))
}

#[tokio::test]
async fn an_admin_adds_a_person_by_github_login_and_their_first_sign_in_is_with_it() {
    let fixture = Fixture::new().await;
    let (tenant, _) = fixture.inner.organization("admin@example.test").await;
    let session = fixture
        .inner
        .session("google-admin", "admin@example.test")
        .await;

    let added = fixture
        .add(
            &session,
            &tenant,
            json!({ "github": "ada", "role": "member" }),
        )
        .await;

    assert_eq!(added.status, StatusCode::OK, "{added:?}");
    let added = body_of(&added);
    // Their email is the account's no-reply address, which no one else can hold; and with no
    // address of theirs to trust, Tidegate mails no one.
    assert_eq!(
        added["email"],
        format!("{}+ada@users.noreply.github.com", ADA.id)
    );
    assert_eq!(added["name"], "Ada Lovelace");
    assert_eq!(added["role"], "member");
    assert_eq!(added["mailed"], false);
    assert_eq!(*fixture.github.looked_up.lock().unwrap(), ["ada"]);

    // Ada has never signed in to Tidegate, and has no Google account: GitHub alone signs her in,
    // as the person the admin added, a member of the organization.
    let (token, _) = kept_by_page(&fixture.sign_in(ADA).await);
    let person = fixture.person_of(&token).await.unwrap();
    assert_eq!(person.as_str(), added["person"]);
    let account = fixture.inner.state.accounts.account(&person).await.unwrap();
    assert_eq!(account.person.providers, [SignInProvider::GitHub]);
    assert_eq!(account.organizations.len(), 1);
    assert_eq!(account.organizations[0].id, tenant);

    // Sam's account, which no one added, still signs no one in.
    assert_refused(&fixture.sign_in(SAM).await, 403, "GitHub isn&#39;t linked");
}

#[tokio::test]
async fn adding_by_github_login_finds_the_person_who_signs_in_with_that_account() {
    let fixture = Fixture::new().await;
    let (_, session) = fixture.signed_in_admin("admin@example.test").await;
    // The first organization's admin linked Ada's account to their Google one.
    assert_eq!(
        fixture.link(&session, ADA).await.status,
        StatusCode::SEE_OTHER
    );
    let (other, _) = fixture.inner.organization("zoe@example.test").await;
    let zoe = fixture
        .inner
        .session("google-zoe", "zoe@example.test")
        .await;

    let added = body_of(
        &fixture
            .add(&zoe, &other, json!({ "github": "ada", "role": "admin" }))
            .await,
    );

    // The same person, by the email they were added by, now in both organizations.
    let (token, _) = kept_by_page(&fixture.sign_in(ADA).await);
    let person = fixture.person_of(&token).await.unwrap();
    assert_eq!(added["person"], person.as_str());
    assert_eq!(added["email"], "admin@example.test");
    let account = fixture.inner.state.accounts.account(&person).await.unwrap();
    assert_eq!(account.organizations.len(), 2);

    // Adding them again with another role is a conflict, named by that email.
    let again = fixture
        .add(&zoe, &other, json!({ "github": "ada", "role": "member" }))
        .await;
    assert_eq!(again.status, StatusCode::CONFLICT, "{again:?}");
    assert_eq!(body_of(&again)["email"], "admin@example.test");
}

#[tokio::test]
async fn a_person_added_by_the_accounts_no_reply_address_is_the_one_its_login_adds() {
    let fixture = Fixture::new().await;
    let (tenant, _) = fixture.inner.organization("admin@example.test").await;
    let session = fixture
        .inner
        .session("google-admin", "admin@example.test")
        .await;
    let noreply = format!("{}+ada@users.noreply.github.com", ADA.id);
    let by_email = body_of(
        &fixture
            .add(
                &session,
                &tenant,
                json!({ "email": noreply, "role": "member", "mail": false }),
            )
            .await,
    );

    let by_login = body_of(
        &fixture
            .add(
                &session,
                &tenant,
                json!({ "github": "ada", "role": "member" }),
            )
            .await,
    );

    assert_eq!(by_login["person"], by_email["person"]);
    let (token, _) = kept_by_page(&fixture.sign_in(ADA).await);
    assert_eq!(
        fixture.person_of(&token).await.unwrap().as_str(),
        by_email["person"]
    );
}

#[tokio::test]
async fn adding_by_github_login_refuses_what_github_cant_vouch_for() {
    let fixture = Fixture::new().await;
    let (tenant, _) = fixture.inner.organization("admin@example.test").await;
    let session = fixture
        .inner
        .session("google-admin", "admin@example.test")
        .await;
    let refused = |answer: &Answer, status: u16, tag: &str| {
        assert_eq!(answer.status.as_u16(), status, "{answer:?}");
        assert_eq!(body_of(answer)["_tag"], tag, "{answer:?}");
    };

    let nobody = fixture
        .add(
            &session,
            &tenant,
            json!({ "github": "nobody", "role": "member" }),
        )
        .await;
    refused(&nobody, 422, "GitHubAccountNotFound");
    assert_eq!(body_of(&nobody)["login"], "nobody");
    // An organization's account is no one's to sign in as.
    let organization = fixture
        .add(
            &session,
            &tenant,
            json!({ "github": "attunehq", "role": "member" }),
        )
        .await;
    refused(&organization, 422, "GitHubAccountNotFound");
    // Not a login, or both ways of naming someone: refused before GitHub is asked.
    for body in [
        json!({ "github": "Ada", "role": "member" }),
        json!({ "github": "a_b", "role": "member" }),
        json!({ "github": "ada", "email": "ada@example.test", "role": "member" }),
        json!({ "role": "member" }),
    ] {
        refused(
            &fixture.add(&session, &tenant, body).await,
            400,
            "BadRequest",
        );
    }
    assert_eq!(
        *fixture.github.looked_up.lock().unwrap(),
        ["nobody", "attunehq"]
    );

    *fixture.github.users_down.lock().unwrap() = true;
    let down = fixture
        .add(
            &session,
            &tenant,
            json!({ "github": "ada", "role": "member" }),
        )
        .await;
    refused(&down, 502, "GitHubUnavailable");
    let errors: Vec<_> = fixture
        .inner
        .lines
        .all()
        .into_iter()
        .filter(|line| {
            line["path"] == format!("/tenants/{tenant}/members") && line["cause"].is_string()
        })
        .collect();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(
        errors[0]["cause"],
        "Finding a GitHub account failed: GitHub's users endpoint answered 503"
    );

    // Nothing was added by any of it.
    let people: i64 = sqlx::query_scalar("SELECT count(*) FROM people")
        .fetch_one(&fixture.inner.database.pool)
        .await
        .unwrap();
    assert_eq!(people, 1);
}

#[tokio::test]
async fn only_an_admin_gets_github_asked_whose_a_login_is() {
    let fixture = Fixture::new().await;
    let (tenant, admin) = fixture.inner.organization("admin@example.test").await;
    fixture
        .inner
        .add_member(&tenant, &admin, "sam@example.test")
        .await;
    let member = fixture
        .inner
        .session("google-sam", "sam@example.test")
        .await;
    let (_, outsider) = fixture.signed_in_admin("zoe@example.test").await;

    for session in [&member, &outsider] {
        let refused = fixture
            .add(
                session,
                &tenant,
                json!({ "github": "ada", "role": "member" }),
            )
            .await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{refused:?}");
    }

    assert!(fixture.github.looked_up.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_tidegate_without_github_adds_no_one_by_github_login() {
    let fixture = SignInFixture::new().await;
    let (tenant, _) = fixture.organization("admin@example.test").await;
    let session = fixture.session("google-admin", "admin@example.test").await;
    let bearer = format!("Bearer {session}");

    let refused = send(
        &fixture.app,
        "POST",
        &format!("/tenants/{tenant}/members"),
        &[
            ("authorization", &bearer),
            ("content-type", "application/json"),
        ],
        Body::from(json!({ "github": "ada", "role": "member" }).to_string()),
    )
    .await;

    assert_eq!(refused.status, StatusCode::NOT_FOUND, "{refused:?}");
    let body = body_of(&refused);
    assert_eq!(body["_tag"], "ProviderOff");
    assert_eq!(body["provider"], "github");
}

#[tokio::test]
async fn create_organization_makes_its_admin_from_a_github_login() {
    let fixture = Fixture::new().await;
    let github = fixture.provider.clone();
    let config = tidegate_domain::config::DatabaseConfig {
        url: fixture.inner.database.url(),
        pool_size: 2,
        timeout: std::time::Duration::from_secs(5),
    };
    let now = tidegate_domain::num::Timestamp::new(1_796_083_200_000).unwrap();
    let http = tidegate_server::google::http_client().unwrap();
    let tenant = TenantId::default_organization();

    let off =
        tidegate_server::cli::create_organization(&config, &tenant, "Attune", "@ada", None, now)
            .await
            .unwrap_err();
    assert!(
        off.to_string()
            .contains("doesn't sign people in with GitHub"),
        "{off}"
    );
    let nobody = tidegate_server::cli::create_organization(
        &config,
        &tenant,
        "Attune",
        "@nobody",
        Some((&http, &github)),
        now,
    )
    .await
    .unwrap_err();
    assert_eq!(
        nobody.to_string(),
        "GitHub has no person's account named @nobody"
    );

    tidegate_server::cli::create_organization(
        &config,
        &tenant,
        "Attune",
        "@Ada",
        Some((&http, &github)),
        now,
    )
    .await
    .unwrap();

    let (token, _) = kept_by_page(&fixture.sign_in(ADA).await);
    let person = fixture.person_of(&token).await.unwrap();
    let account = fixture.inner.state.accounts.account(&person).await.unwrap();
    assert_eq!(account.organizations.len(), 1);
    assert_eq!(account.organizations[0].id, tenant);
    assert_eq!(
        account.organizations[0].role,
        tidegate_domain::model::PersonRole::Admin
    );
}

/// A deployment's policy under which a person joins only once they accept.
#[derive(Debug)]
struct Accepting;

impl SignInPolicy for Accepting {
    fn unmatched(&self, _account: &ProviderAccount) -> Unmatched {
        Unmatched::NotInvited
    }

    fn joining(&self) -> Joining {
        Joining::WhenAccepted
    }

    fn add_member_refusal(&self) -> String {
        "Invite them instead.".to_owned()
    }
}

#[tokio::test]
async fn a_policy_that_needs_acceptance_refuses_a_github_login_before_github_is_asked() {
    let fixture = Fixture::with_policy(Arc::new(Accepting)).await;
    let (tenant, _) = fixture.inner.organization("admin@example.test").await;
    let session = fixture
        .inner
        .session("google-admin", "admin@example.test")
        .await;

    let refused = fixture
        .add(
            &session,
            &tenant,
            json!({ "github": "ada", "role": "member" }),
        )
        .await;

    assert_eq!(refused.status, StatusCode::CONFLICT, "{refused:?}");
    let body = body_of(&refused);
    assert_eq!(body["_tag"], "MembershipNeedsAcceptance");
    assert_eq!(body["message"], "Invite them instead.");
    assert!(fixture.github.looked_up.lock().unwrap().is_empty());
}
