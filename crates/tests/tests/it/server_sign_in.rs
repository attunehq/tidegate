//! Signing people in with Google, over HTTP, through a stand-in for Google's token endpoint.
//! The cookie, return path, and page rules are
//! `domain_sign_in`'s and the ID token checks `domain_google`'s; this is the flow: the redirect,
//! the cookie that ties the callback to the browser that started it, the exchange, and how the
//! person is found, linked, or turned away.
//!
//! The stand-in keeps the codes the test hands out, and trades each once, for the client, redirect
//! URI, and PKCE verifier it was issued for, as Google does. So a sign-in that succeeds proves
//! the server sent what Google checks.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::json;
use tidegate_domain::credentials::{new_organization_id, pkce_challenge};
use tidegate_domain::github::GitHubProvider;
use tidegate_domain::google::IdentityProvider;
use tidegate_domain::ids::{Email, OrganizationName, PersonId, TenantId};
use tidegate_domain::model::{AccountOrganization, NewMember, PersonRole, SignInProvider};
use tidegate_domain::num::Timestamp;
use tidegate_domain::policy::{Joining, ProviderAccount, SignInPolicy, Unmatched};
use tidegate_domain::site::Origin;
use tidegate_server::log::Log;
use tidegate_server::{AppState, router};
use tidegate_store::accounts::{SignIn, create_organization, find_or_make_person};
use tidegate_store::clock::Clock;
use tokio::net::TcpListener;
use url::Url;

use crate::server_support::{Answer, Lines, send};
use crate::support::TestDatabase;

/// Where the server under test is served from. Nothing listens there: requests go through the
/// router in process.
pub const ORIGIN: &str = "http://127.0.0.1:8080";
const CLIENT: &str = "tidegate.apps.googleusercontent.com";
const SECRET: &str = "the-client-secret";

/// What a person chose at the stand-in: the Google account to sign in as.
#[derive(Clone, Debug)]
pub struct Choice {
    pub subject: &'static str,
    pub email: String,
    pub name: Option<&'static str>,
    /// The domain that manages the account (`hd`), if any.
    pub hosted_domain: Option<&'static str>,
}

/// A code the stand-in handed out, with what it was issued for.
struct Issued {
    choice: Choice,
    redirect_uri: String,
    code_challenge: String,
}

/// The stand-in for Google: codes it handed out, until each is traded.
#[derive(Default)]
struct Google {
    origin: Mutex<String>,
    codes: Mutex<HashMap<String, Issued>>,
}

/// The token endpoint: trades a code it issued, once, for an ID token naming the chosen account,
/// if the form is Tidegate's (client, secret, redirect URI, and a verifier for the challenge).
async fn token_endpoint(State(google): State<Arc<Google>>, body: Bytes) -> Response {
    let form: HashMap<String, String> = url::form_urlencoded::parse(&body).into_owned().collect();
    let field = |name: &str| form.get(name).map_or("", String::as_str);
    let issued = google.codes.lock().unwrap().remove(field("code"));
    let Some(issued) = issued.filter(|issued| {
        field("grant_type") == "authorization_code"
            && field("client_id") == CLIENT
            && field("client_secret") == SECRET
            && field("redirect_uri") == issued.redirect_uri
            && pkce_challenge(field("code_verifier")) == issued.code_challenge
    }) else {
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({ "error": "invalid_grant" })),
        )
            .into_response();
    };
    let mut claims = json!({
        "iss": *google.origin.lock().unwrap(),
        "aud": CLIENT,
        // 2100-01-01: the stand-in's tokens outlive any test.
        "exp": 4_102_444_800_i64,
        "sub": issued.choice.subject,
        "email": issued.choice.email,
        "email_verified": true,
    });
    if let Some(name) = issued.choice.name {
        claims["name"] = json!(name);
    }
    if let Some(domain) = issued.choice.hosted_domain {
        claims["hd"] = json!(domain);
    }
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    axum::Json(json!({ "id_token": format!("e30.{payload}.signature"), "token_type": "Bearer" }))
        .into_response()
}

/// A database of the test's own, the server over it signing people in through the stand-in, and
/// the server's log.
pub struct Fixture {
    pub database: TestDatabase,
    pub state: AppState,
    pub app: Router,
    pub lines: Lines,
    google: Arc<Google>,
    next_code: Mutex<u32>,
}

impl Fixture {
    pub async fn new() -> Self {
        let google = Arc::new(Google::default());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let google_origin = format!("http://{}", listener.local_addr().unwrap());
        google_origin.clone_into(&mut google.origin.lock().unwrap());
        let stand_in = Router::new()
            .route("/token", post(token_endpoint))
            .with_state(Arc::clone(&google));
        tokio::spawn(async move { axum::serve(listener, stand_in).await });
        let provider = IdentityProvider::stand_in(
            &Origin::parse(&google_origin).unwrap(),
            CLIENT.to_owned(),
            SECRET.to_owned(),
        )
        .unwrap();
        Self::with_provider(provider, google).await
    }

    /// The fixture with sign-in pointed at `provider` instead of the stand-in, which then
    /// receives nothing.
    pub async fn with_provider_only(provider: IdentityProvider) -> Self {
        Self::with_provider(provider, Arc::new(Google::default())).await
    }

    async fn with_provider(provider: IdentityProvider, google: Arc<Google>) -> Self {
        let database = TestDatabase::new().await;
        let lines = Lines::default();
        let http = tidegate_server::google::http_client().unwrap();
        let state = AppState::new(
            database.pool.clone(),
            Duration::from_secs(30),
            Clock::system(),
            Origin::parse(ORIGIN).unwrap(),
            provider,
            http,
            None,
        )
        .with_log(Log::new(lines.clone(), Clock::system()));
        Self {
            app: router(state.clone()),
            database,
            state,
            lines,
            google,
            next_code: Mutex::new(0),
        }
    }

    /// The same server, under `policy` instead of the closed one, as a deployment of its own
    /// gives it.
    pub fn with_sign_in_policy(mut self, policy: Arc<dyn SignInPolicy>) -> Self {
        self.state = self.state.with_sign_in_policy(policy);
        self.app = router(self.state.clone());
        self
    }

    /// An organization named `Test` whose admin is `admin_email`, and the admin's id.
    pub async fn organization(&self, admin_email: &str) -> (TenantId, PersonId) {
        let mut transaction = self.database.pool.begin().await.unwrap();
        let admin = find_or_make_person(
            &mut transaction,
            &Email::parse(admin_email).unwrap(),
            Timestamp::new(1_796_083_200_000).unwrap(),
        )
        .await
        .unwrap();
        let tenant = new_organization_id(&mut rand::rng());
        create_organization(
            &mut transaction,
            &tenant,
            &OrganizationName::parse("Test").unwrap(),
            &admin,
            &[],
            Timestamp::new(1_796_083_200_000).unwrap(),
        )
        .await
        .unwrap();
        transaction.commit().await.unwrap();
        (tenant, admin)
    }

    /// Adds the person with `email` to `tenant` as a member, as its admin does.
    pub async fn add_member(&self, tenant: &TenantId, admin: &PersonId, email: &str) -> PersonId {
        let request = NewMember::by_email(Email::parse(email).unwrap(), PersonRole::Member, false);
        self.state
            .tenants
            .get(tenant.clone())
            .add_member(
                &crate::support::session_caller(admin.clone()),
                &request,
                self.state.sign_in_policy.as_ref(),
                None,
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .member
            .person
    }

    /// A session for the person with `email`, signed in as the Google account `subject`.
    pub async fn session(&self, subject: &str, email: &str) -> String {
        let account = ProviderAccount {
            provider: SignInProvider::Google,
            subject: subject.to_owned(),
            email: email.to_owned(),
            name: None,
            hosted_domain: Some("example.test".to_owned()),
        };
        match self
            .state
            .accounts
            .sign_in(&account, self.state.sign_in_policy.as_ref())
            .await
            .unwrap()
        {
            SignIn::SignedIn { token, .. } => token.expose().to_owned(),
            refused @ (SignIn::NotInvited { .. }
            | SignIn::EmailHeld { .. }
            | SignIn::EmailNotProven { .. }
            | SignIn::NotAdmitted { .. }) => panic!("should have been let in: {refused:?}"),
        }
    }

    /// Signs in through the server and the stand-in, as a browser would: starts at
    /// `/auth/sign-in?return_to=<return_to>`, chooses `choice` at the stand-in, and comes back to
    /// the callback with the cookie the start set.
    async fn sign_in(&self, choice: Choice, return_to: &str) -> Flow {
        let query: String = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("return_to", return_to)
            .finish();
        let started = send(
            &self.app,
            "GET",
            &format!("/auth/sign-in?{query}"),
            &[],
            Body::empty(),
        )
        .await;
        assert_eq!(started.status, StatusCode::FOUND, "{started:?}");
        let cookie = cookie_of(&started);
        let at_google = Url::parse(started.header("location")).unwrap();
        let param = |name: &str| {
            at_google
                .query_pairs()
                .find(|(key, _)| key == name)
                .map_or_else(
                    || panic!("the sign-in sent no {name} to Google: {at_google}"),
                    |(_, value)| value.into_owned(),
                )
        };
        // The person chooses who to sign in as, and the stand-in sends them back with a code.
        let code = {
            let mut next = self.next_code.lock().unwrap();
            *next += 1;
            format!("code-{next}")
        };
        self.google.codes.lock().unwrap().insert(
            code.clone(),
            Issued {
                choice,
                redirect_uri: param("redirect_uri"),
                code_challenge: param("code_challenge"),
            },
        );
        let callback = format!("/auth/callback?code={code}&state={}", param("state"));
        let page = self.visit(&callback, Some(&cookie)).await;
        Flow {
            started,
            at_google,
            callback,
            cookie,
            page,
        }
    }

    /// Starts a sign-in, as a browser would, without going on to Google: the cookie it set, as
    /// the browser sends it back, and the state Google is to send back with the code.
    async fn start(&self) -> (String, String) {
        let started = self.visit("/auth/sign-in", None).await;
        let cookie = cookie_of(&started);
        let state = cookie
            .strip_prefix("tidegate-sign-in=")
            .and_then(|value| value.split('.').next())
            .unwrap()
            .to_owned();
        (cookie, state)
    }

    /// `GET path`, with `cookie` if given.
    async fn visit(&self, path: &str, cookie: Option<&str>) -> Answer {
        let headers: Vec<(&str, &str)> = cookie
            .map(|cookie| ("cookie", cookie))
            .into_iter()
            .collect();
        send(&self.app, "GET", path, &headers, Body::empty()).await
    }
}

/// A sign-in through the server and the stand-in.
struct Flow {
    /// What `/auth/sign-in` answered.
    started: Answer,
    /// Where it sent the browser.
    at_google: Url,
    /// The callback the stand-in sent the browser back to.
    callback: String,
    /// The cookie the start set, as the browser sends it back.
    cookie: String,
    /// What the callback answered.
    page: Answer,
}

/// A response's `set-cookie`, as the browser would send it back.
fn cookie_of(answer: &Answer) -> String {
    answer
        .header("set-cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

/// The session token a successful sign-in's page keeps, and where it sends the person.
fn kept_by_page(page: &Answer) -> (String, String) {
    assert_eq!(page.status, StatusCode::OK, "{page:?}");
    assert_eq!(page.header("cache-control"), "no-store");
    assert_eq!(page.header("referrer-policy"), "no-referrer");
    assert_eq!(page.header("content-type"), "text/html; charset=utf-8");
    assert_eq!(cookie_of(page), "tidegate-sign-in=");
    let between = |before: &str, after: &str| {
        let start = page
            .body
            .find(before)
            .unwrap_or_else(|| panic!("no {before:?} in {}", page.body))
            + before.len();
        let end = start + page.body[start..].find(after).unwrap();
        page.body[start..end].to_owned()
    };
    let token = between(r#"localStorage.setItem("tidegate:session", ""#, "\"");
    let next = between(r#"location.replace(""#, "\"");
    (token, next)
}

/// Asserts `page` is the sign-in page refusing with `status` and `title`, ending the sign-in.
#[track_caller]
fn assert_refused(page: &Answer, status: u16, title: &str) {
    assert_eq!(page.status.as_u16(), status, "{page:?}");
    assert_eq!(page.header("content-type"), "text/html; charset=utf-8");
    assert_eq!(page.header("cache-control"), "no-store");
    assert_eq!(cookie_of(page), "tidegate-sign-in=");
    assert!(
        page.body.contains(&format!("<h1>{title}</h1>")),
        "expected the page {title:?}, got {}",
        page.body
    );
}

/// Ada's Google Workspace account.
fn ada(email: &str) -> Choice {
    Choice {
        subject: "google-ada",
        email: email.to_owned(),
        name: Some("Ada Lovelace"),
        hosted_domain: Some("example.test"),
    }
}

#[tokio::test]
async fn starts_at_google_with_pkce_and_a_cookie_for_ten_minutes() {
    let fixture = Fixture::new().await;
    let (_, admin) = fixture.organization("ada@example.test").await;

    let flow = fixture.sign_in(ada("ada@example.test"), "/keys").await;

    assert_eq!(flow.started.header("cache-control"), "no-store");
    let set_cookie = flow.started.header("set-cookie");
    assert!(
        set_cookie.ends_with("; Path=/; HttpOnly; SameSite=Lax; Max-Age=600"),
        "{set_cookie}"
    );
    let (state, rest) = flow
        .cookie
        .strip_prefix("tidegate-sign-in=")
        .unwrap()
        .split_once('.')
        .unwrap();
    assert!(state.len() == 32 && state.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(rest.contains('.'), "{}", flow.cookie);
    let query: HashMap<_, _> = flow.at_google.query_pairs().into_owned().collect();
    assert_eq!(flow.at_google.path(), "/authorize");
    assert_eq!(query["client_id"], CLIENT);
    assert_eq!(query["redirect_uri"], format!("{ORIGIN}/auth/callback"));
    assert_eq!(query["response_type"], "code");
    assert_eq!(query["code_challenge_method"], "S256");
    assert_eq!(query["state"], state);
    // The stand-in traded the code only for the verifier the challenge was made from.
    let (token, next) = kept_by_page(&flow.page);
    assert_eq!(next, "/keys");
    assert_eq!(
        fixture
            .state
            .accounts
            .session(&token)
            .await
            .unwrap()
            .map(|session| session.person),
        Some(admin)
    );
}

#[tokio::test]
async fn signs_in_a_person_an_organization_added_and_sends_them_back_where_they_were() {
    let fixture = Fixture::new().await;
    let (tenant, admin) = fixture.organization("admin@example.test").await;
    let person = fixture
        .add_member(&tenant, &admin, "ada@example.test")
        .await;

    let flow = fixture
        .sign_in(ada("ada@example.test"), "/spend?range=7d")
        .await;

    let (token, next) = kept_by_page(&flow.page);
    assert_eq!(next, "/spend?range=7d");
    assert!(token.starts_with("tgs_") && token.len() == 47, "{token}");
    let signed_in = fixture.state.accounts.session(&token).await.unwrap();
    assert_eq!(
        signed_in.map(|session| session.person),
        Some(person.clone())
    );
    let account = fixture.state.accounts.account(&person).await.unwrap();
    assert_eq!(account.person.email.as_str(), "ada@example.test");
    // The name Google gave is kept from the first sign-in.
    assert_eq!(account.person.name.as_deref(), Some("Ada Lovelace"));
    assert_eq!(
        account.organizations,
        [AccountOrganization {
            id: tenant,
            name: OrganizationName::parse("Test").unwrap(),
            role: PersonRole::Member,
        }]
    );
}

#[tokio::test]
async fn turns_away_someone_no_organization_added() {
    let fixture = Fixture::new().await;
    fixture.organization("admin@example.test").await;

    let flow = fixture
        .sign_in(
            Choice {
                subject: "google-stranger",
                email: "stranger@example.test".to_owned(),
                name: None,
                hosted_domain: Some("example.test"),
            },
            "/keys",
        )
        .await;

    assert_refused(&flow.page, 403, "Not in Tidegate yet");
    assert!(
        flow.page
            .body
            .contains("<strong>stranger@example.test</strong>")
    );
    let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions")
        .fetch_one(&fixture.database.pool)
        .await
        .unwrap();
    assert_eq!(sessions, 0);
}

#[tokio::test]
async fn says_the_same_of_an_email_google_cannot_confirm_whether_or_not_someone_was_added_by_it() {
    let mut fixture = Fixture::new().await;
    fixture.organization("ada@example.test").await;

    let known = unproven(&fixture, "ada@example.test").await;

    assert_eq!(known, unproven(&fixture, "nobody@example.test").await);
    // GitHub is suggested only by a Tidegate that signs people in with it.
    assert!(!known.contains("GitHub"), "{known}");
    let github = GitHubProvider::github("client".to_owned(), "secret".to_owned());
    fixture.app = router(fixture.state.clone().with_github(Some(github)));
    let suggested = unproven(&fixture, "ada@example.test").await;
    assert!(suggested.contains("GitHub username"), "{suggested}");
}

/// The page a Google account no domain manages is refused with, for `email`, without the email.
async fn unproven(fixture: &Fixture, email: &str) -> String {
    let choice = Choice {
        hosted_domain: None,
        ..ada(email)
    };
    let page = fixture.sign_in(choice, "/keys").await.page;
    assert_refused(&page, 403, "Google can&#39;t confirm your email");
    assert!(
        page.body.contains(&format!("<strong>{email}</strong>")),
        "{}",
        page.body
    );
    page.body.replace(email, "")
}

#[tokio::test]
async fn links_a_person_by_email_then_finds_them_by_their_google_account() {
    let fixture = Fixture::new().await;
    let (_, admin) = fixture.organization("ada@example.test").await;

    let first = fixture.sign_in(ada("ada@example.test"), "/keys").await;
    kept_by_page(&first.page);
    // Google reports a new address for the same account: the account, not the email, finds them.
    let moved = Choice {
        subject: "google-ada",
        email: "ada@elsewhere.test".to_owned(),
        name: Some("Ada King"),
        hosted_domain: None,
    };
    let second = fixture.sign_in(moved, "/keys").await;

    let (token, _) = kept_by_page(&second.page);
    assert_eq!(
        fixture
            .state
            .accounts
            .session(&token)
            .await
            .unwrap()
            .map(|session| session.person),
        Some(admin.clone())
    );
    let account = fixture.state.accounts.account(&admin).await.unwrap();
    assert_eq!(account.person.email.as_str(), "ada@example.test");
    assert_eq!(account.person.name.as_deref(), Some("Ada King"));
}

#[tokio::test]
async fn refuses_an_email_whose_person_another_google_account_holds() {
    let fixture = Fixture::new().await;
    fixture.organization("ada@example.test").await;
    let first = fixture.sign_in(ada("ada@example.test"), "/keys").await;
    kept_by_page(&first.page);

    let impostor = Choice {
        subject: "google-someone-else",
        email: "ada@example.test".to_owned(),
        name: None,
        hosted_domain: Some("example.test"),
    };
    let flow = fixture.sign_in(impostor, "/keys").await;

    assert_refused(&flow.page, 403, "Email already in use");
    assert!(
        flow.page.body.contains("<strong>ada@example.test</strong>"),
        "{}",
        flow.page.body
    );
}

#[tokio::test]
async fn finishes_a_sign_in_only_in_the_browser_that_started_it() {
    let fixture = Fixture::new().await;
    fixture.organization("ada@example.test").await;
    let flow = fixture.sign_in(ada("ada@example.test"), "/keys").await;
    kept_by_page(&flow.page);

    // Without the cookie the sign-in set (which its end cleared), nothing signs in.
    let without = fixture.visit(&flow.callback, None).await;
    assert_refused(&without, 400, "Sign-in expired");
    // A cookie from one sign-in finishes no other.
    let other = fixture.visit("/auth/sign-in", None).await;
    let stale = fixture
        .visit(&flow.callback, Some(&cookie_of(&other)))
        .await;
    assert_refused(&stale, 400, "Sign-in expired");
    // A cookie that isn't one Tidegate set is no sign-in either.
    let planted = fixture
        .visit(&flow.callback, Some("tidegate-sign-in=not.a.sign-in"))
        .await;
    assert_refused(&planted, 400, "Sign-in expired");
}

#[tokio::test]
async fn sends_a_person_only_to_its_own_pages() {
    let fixture = Fixture::new().await;
    fixture.organization("ada@example.test").await;

    let flow = fixture
        .sign_in(ada("ada@example.test"), "https://evil.example.com/")
        .await;

    // The return path's rules are `domain_sign_in`'s; this is that the cookie carries their answer.
    assert_eq!(kept_by_page(&flow.page).1, "/spend");
}

#[tokio::test]
async fn says_google_did_not_sign_the_person_in_when_it_sends_no_code() {
    let fixture = Fixture::new().await;
    let (cookie, state) = fixture.start().await;

    let page = fixture
        .visit(
            &format!("/auth/callback?error=access_denied&state={state}"),
            Some(&cookie),
        )
        .await;

    assert_refused(&page, 400, "Not signed in");
}

#[tokio::test]
async fn answers_502_and_logs_why_when_google_refuses_the_code() {
    let fixture = Fixture::new().await;
    let (cookie, state) = fixture.start().await;

    // The stand-in never issued this code.
    let page = fixture
        .visit(
            &format!("/auth/callback?code=forged&state={state}"),
            Some(&cookie),
        )
        .await;

    assert_refused(&page, 502, "Not signed in");
    let failed = failed_callback(&fixture.lines);
    assert_eq!(
        failed["cause"],
        "A sign-in failed: the token endpoint answered 400"
    );
}

/// The callback's request line, which must be the log's only error, and its only line besides
/// the requests.
fn failed_callback(lines: &Lines) -> serde_json::Value {
    let all = lines.all();
    assert!(lines.lifecycle().is_empty(), "{all:?}");
    let errors: Vec<_> = all
        .into_iter()
        .filter(|line| line["level"] == "ERROR")
        .collect();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0]["path"], "/auth/callback");
    assert_eq!(errors[0]["status"], 502);
    errors[0].clone()
}

#[tokio::test]
async fn answers_502_when_google_cannot_be_reached() {
    // A port nothing listens on: bound, then let go.
    let unreachable = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap()
    };
    let provider = IdentityProvider::stand_in(
        &Origin::parse(&format!("http://{unreachable}")).unwrap(),
        CLIENT.to_owned(),
        SECRET.to_owned(),
    )
    .unwrap();
    let fixture = Fixture::with_provider_only(provider).await;
    let (cookie, state) = fixture.start().await;

    let page = fixture
        .visit(
            &format!("/auth/callback?code=any&state={state}"),
            Some(&cookie),
        )
        .await;

    assert_refused(&page, 502, "Not signed in");
    let failed = failed_callback(&fixture.lines);
    let cause = failed["cause"].as_str().unwrap();
    assert!(
        cause.starts_with("A sign-in failed: the token endpoint could not be reached: "),
        "{cause}"
    );
}

/// A deployment's policy that makes a person of anyone whose account `example.test` manages.
#[derive(Debug)]
struct ManagedByExample;

impl SignInPolicy for ManagedByExample {
    fn unmatched(&self, account: &ProviderAccount) -> Unmatched {
        if account.hosted_domain.as_deref() == Some("example.test") {
            Unmatched::NewPerson
        } else {
            Unmatched::NotInvited
        }
    }

    fn joining(&self) -> Joining {
        Joining::WhenAccepted
    }
}

#[tokio::test]
async fn signs_in_someone_no_organization_added_only_when_the_deployments_policy_says_to() {
    let fixture = Fixture::new()
        .await
        .with_sign_in_policy(Arc::new(ManagedByExample));
    let people = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM people")
            .fetch_one(&fixture.database.pool)
            .await
            .unwrap()
    };

    // Google's `hd` reaches the policy, which judges by it.
    let elsewhere = fixture
        .sign_in(
            Choice {
                subject: "google-max",
                email: "max@elsewhere.test".to_owned(),
                name: None,
                hosted_domain: Some("elsewhere.test"),
            },
            "/keys",
        )
        .await;
    assert_refused(&elsewhere.page, 403, "Not in Tidegate yet");
    assert_eq!(people().await, 0);

    let managed = fixture.sign_in(ada("ada@example.test"), "/keys").await;
    let (token, next) = kept_by_page(&managed.page);
    assert_eq!(next, "/keys");
    let person = fixture
        .state
        .accounts
        .session(&token)
        .await
        .unwrap()
        .unwrap()
        .person;
    let account = fixture.state.accounts.account(&person).await.unwrap();
    assert_eq!(account.person.email.as_str(), "ada@example.test");
    assert_eq!(account.person.name.as_deref(), Some("Ada Lovelace"));
    assert_eq!(account.organizations, vec![]);
    assert_eq!(people().await, 1);
}
