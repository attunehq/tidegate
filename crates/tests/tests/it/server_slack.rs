//! Slack over HTTP, through a stand-in for Slack on a free local port: a channel added from the
//! API and finished at the callback, the browser cookie that ties the two together, the sender
//! that posts the outbox to each channel's webhook, and the endpoints that change and remove a
//! channel. What Slack's answers mean is `domain_slack`'s, and the store's half `store_slack`'s.
//!
//! The stand-in hands out codes for the channel the test chooses and trades each once, for the
//! client, secret, and redirect URI it was issued for, answering a webhook under its own
//! `/slack/hooks/`; each webhook records what it was posted and answers what the test sets.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::{Value, json};
use tidegate_domain::google::IdentityProvider;
use tidegate_domain::model::SignInProvider;
use tidegate_domain::policy::ProviderAccount;
use tidegate_domain::site::Origin;
use tidegate_domain::slack::{Posted, SlackApp, Webhook};
use tidegate_server::google::http_client;
use tidegate_server::log::Log;
use tidegate_server::slack::send_due_posts;
use tidegate_server::{AppState, router};
use tidegate_store::accounts::SignIn;
use tidegate_store::clock::Clock;
use tokio::net::TcpListener;
use url::Url;

use crate::server_support::{Answer, Lines, send};
use crate::store_ledger_fixture::{TestClock, new_organization, october};
use crate::support::TestDatabase;

const CLIENT: &str = "1234.5678";
const SECRET: &str = "the-slack-secret";
const ORIGIN: &str = "http://127.0.0.1:8080";

/// The stand-in for Slack: codes it handed out, until each is traded, what each webhook answers,
/// and what was posted to each.
#[derive(Default)]
struct Slack {
    codes: Mutex<HashMap<String, &'static str>>,
    answers: Mutex<HashMap<String, (StatusCode, &'static str)>>,
    posted: Mutex<Vec<(String, Value)>>,
    origin: Mutex<String>,
}

async fn token_endpoint(State(slack): State<Arc<Slack>>, body: Bytes) -> Response {
    let form: HashMap<String, String> = url::form_urlencoded::parse(&body).into_owned().collect();
    let field = |name: &str| form.get(name).map_or("", String::as_str);
    let channel = slack.codes.lock().unwrap().remove(field("code"));
    let Some(channel) = channel.filter(|_| {
        field("client_id") == CLIENT
            && field("client_secret") == SECRET
            && field("redirect_uri") == format!("{ORIGIN}/auth/slack/callback")
    }) else {
        return axum::Json(json!({ "ok": false, "error": "invalid_code" })).into_response();
    };
    let origin = slack.origin.lock().unwrap().clone();
    axum::Json(json!({
        "ok": true,
        "access_token": "xoxb-never-read",
        "team": { "id": "T0ACME", "name": "Acme" },
        "incoming_webhook": {
            "channel": format!("#{}", channel.to_lowercase()),
            "channel_id": channel,
            "url": format!("{origin}/slack/hooks/{channel}"),
        },
    }))
    .into_response()
}

async fn webhook(
    State(slack): State<Arc<Slack>>,
    Path(channel): Path<String>,
    body: Bytes,
) -> Response {
    let answer = slack.answers.lock().unwrap().get(&channel).copied();
    let (status, text) = answer.unwrap_or((StatusCode::OK, "ok"));
    if status.is_success() {
        let payload = serde_json::from_slice(&body).unwrap();
        slack.posted.lock().unwrap().push((channel, payload));
    }
    if status.is_redirection() {
        let origin = slack.origin.lock().unwrap().clone();
        return (
            status,
            [("location", format!("{origin}/slack/hooks/ELSEWHERE"))],
        )
            .into_response();
    }
    (status, text).into_response()
}

/// A stand-in for Slack on a free port, and Tidegate's Slack app pointed at it.
async fn stand_in() -> (Arc<Slack>, SlackApp) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let slack = Arc::new(Slack {
        origin: Mutex::new(origin.clone()),
        ..Slack::default()
    });
    let routes = Router::new()
        .route("/slack/api/oauth.v2.access", post(token_endpoint))
        .route("/slack/hooks/{channel}", post(webhook))
        .with_state(Arc::clone(&slack));
    tokio::spawn(async move { axum::serve(listener, routes).await });
    let app = SlackApp::stand_in(
        &Origin::parse(&origin).unwrap(),
        CLIENT.to_owned(),
        SECRET.to_owned(),
    )
    .unwrap();
    (slack, app)
}

/// The server over a database of its own, posting to the stand-in unless `off`, holding an
/// organization whose admin and member are signed in.
struct Fixture {
    _database: TestDatabase,
    state: AppState,
    app: Router,
    slack: Arc<Slack>,
    lines: Lines,
    tenant: String,
    admin: String,
    member: String,
}

impl Fixture {
    async fn new() -> Self {
        Self::build(true).await
    }

    async fn build(on: bool) -> Self {
        let database = TestDatabase::new().await;
        let clock = TestClock::default();
        clock.set(october());
        let (slack, slack_app) = stand_in().await;
        let lines = Lines::default();
        let state = AppState::new(
            database.pool.clone(),
            Duration::from_secs(30),
            Clock::new(clock.clone()),
            Origin::parse(ORIGIN).unwrap(),
            IdentityProvider::google("test.apps.googleusercontent.com".to_owned(), "x".to_owned()),
            http_client().unwrap(),
            None,
        )
        .with_slack(on.then_some(slack_app))
        .with_log(Log::new(lines.clone(), Clock::new(clock)));
        let tenant = new_organization(&database.pool).await.as_str().to_owned();
        let admin = sign_in(&state, "admin@example.test").await;
        let member = sign_in(&state, "member@example.test").await;
        Self {
            app: router(state.clone()),
            _database: database,
            state,
            slack,
            lines,
            tenant,
            admin,
            member,
        }
    }

    /// A request to the organization's `path`, bearing `token`, with `body` as JSON if given.
    async fn call(&self, method: &str, path: &str, token: &str, body: Option<Value>) -> Answer {
        let uri = format!("/tenants/{}{path}", self.tenant);
        let bearer = format!("Bearer {token}");
        let mut headers = vec![("authorization", bearer.as_str())];
        let body = match body {
            Some(body) => {
                headers.push(("content-type", "application/json"));
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        send(&self.app, method, &uri, &headers, body).await
    }

    /// Starts adding a channel that gets `alerts` and no access changes as the admin: Slack's
    /// URL, and the cookie the answer set, as `name=value`.
    async fn start(&self, alerts: Value) -> (Url, String) {
        self.start_posts(json!({ "alerts": alerts, "accessChanges": false }))
            .await
    }

    /// Starts adding a channel that gets `posts` (the request's body) as the admin: Slack's
    /// URL, and the cookie the answer set, as `name=value`.
    async fn start_posts(&self, posts: Value) -> (Url, String) {
        let answer = self
            .call("POST", "/slack-installs", &self.admin, Some(posts))
            .await;
        assert_eq!(answer.status.as_u16(), 200, "{answer:?}");
        let url = Url::parse(answer.json()["url"].as_str().unwrap()).unwrap();
        let cookie = answer
            .header("set-cookie")
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        (url, cookie)
    }

    /// The `state` in Slack's URL.
    fn state_of(url: &Url) -> String {
        url.query_pairs()
            .find(|(name, _)| name == "state")
            .unwrap()
            .1
            .into_owned()
    }

    /// Slack's callback with `query`, carrying `cookie` if given.
    async fn callback(&self, query: &str, cookie: Option<&str>) -> Answer {
        let uri = format!("/auth/slack/callback?{query}");
        let headers: Vec<(&str, &str)> = cookie.map(|c| ("cookie", c)).into_iter().collect();
        send(&self.app, "GET", &uri, &headers, Body::empty()).await
    }

    /// A code the stand-in will trade for `channel`.
    fn code_for(&self, channel: &'static str) -> String {
        let code = format!("code-{channel}");
        self.slack
            .codes
            .lock()
            .unwrap()
            .insert(code.clone(), channel);
        code
    }

    /// Adds `channel`, getting `alerts` and no access changes, as an admin does: start, choose
    /// at Slack, come back.
    async fn add(&self, channel: &'static str, alerts: Value) {
        self.add_posts(channel, json!({ "alerts": alerts, "accessChanges": false }))
            .await;
    }

    /// Adds `channel`, getting `posts` (the request's body), as an admin does.
    async fn add_posts(&self, channel: &'static str, posts: Value) {
        let (url, cookie) = self.start_posts(posts).await;
        let query = format!(
            "code={}&state={}",
            self.code_for(channel),
            Self::state_of(&url)
        );
        let answer = self.callback(&query, Some(&cookie)).await;
        assert_eq!(answer.status.as_u16(), 303, "{answer:?}");
    }

    async fn channels(&self) -> Value {
        let answer = self
            .call("GET", "/slack-channels", &self.member, None)
            .await;
        assert_eq!(answer.status.as_u16(), 200, "{answer:?}");
        answer.json()
    }

    fn posted(&self) -> Vec<(String, Value)> {
        self.slack.posted.lock().unwrap().clone()
    }
}

/// A session for the person with `email`, as signing in with Google starts one.
async fn sign_in(state: &AppState, email: &str) -> String {
    let account = ProviderAccount {
        provider: SignInProvider::Google,
        subject: format!("google-{email}"),
        email: email.to_owned(),
        name: None,
        hosted_domain: None,
    };
    match state
        .accounts
        .sign_in(&account, state.sign_in_policy.as_ref())
        .await
        .unwrap()
    {
        SignIn::SignedIn { token, .. } => token.expose().to_owned(),
        refused @ (SignIn::NotInvited { .. }
        | SignIn::EmailHeld { .. }
        | SignIn::NotAdmitted { .. }) => panic!("not let in: {refused:?}"),
    }
}

#[tokio::test]
async fn an_admin_adds_a_channel_through_slack_and_it_is_greeted() {
    let fixture = Fixture::new().await;

    let (url, cookie) = fixture.start(json!({ "_tag": "All" })).await;
    assert!(
        url.as_str()
            .contains("/slack/oauth/v2/authorize?client_id=1234.5678&scope=incoming-webhook")
    );
    assert!(cookie.starts_with("tidegate-slack="), "{cookie}");
    let state = Fixture::state_of(&url);
    let query = format!("code={}&state={state}", fixture.code_for("C0SRE"));
    let answer = fixture.callback(&query, Some(&cookie)).await;

    assert_eq!(answer.status.as_u16(), 303, "{answer:?}");
    assert_eq!(
        answer.header("location"),
        format!(
            "{ORIGIN}/settings/alerts?organization={}&slack=added",
            fixture.tenant
        )
    );
    assert!(answer.header("set-cookie").contains("Max-Age=0"));
    assert_eq!(answer.header("cache-control"), "no-store");
    assert_eq!(
        fixture.channels().await,
        json!([{
            "workspaceId": "T0ACME", "workspace": "Acme", "channelId": "C0SRE", "channel": "#c0sre",
            "alerts": { "_tag": "All" }, "accessChanges": false, "addedAt": october(),
            "problem": null,
        }])
    );

    send_due_posts(&fixture.state).await;

    let posted = fixture.posted();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].0, "C0SRE");
    let text = posted[0].1["text"].as_str().unwrap();
    assert!(
        text.contains("added this channel to Test's budget alerts"),
        "{text}"
    );
    // The same addition finishes once.
    let again = fixture.callback(&query, Some(&cookie)).await;
    assert!(
        again.header("location").ends_with("slack=expired"),
        "{again:?}"
    );
    // Nothing logged holds a webhook or a code.
    let logged = serde_json::to_string(&fixture.lines.all()).unwrap();
    assert!(!logged.contains("/slack/hooks/"), "{logged}");
    assert!(!logged.contains("code-C0SRE"), "{logged}");
}

#[tokio::test]
async fn a_callback_without_the_browsers_cookie_finishes_nothing() {
    let fixture = Fixture::new().await;
    let (url, cookie) = fixture.start(json!({ "_tag": "All" })).await;
    let query = format!(
        "code={}&state={}",
        fixture.code_for("C0SRE"),
        Fixture::state_of(&url)
    );

    // Someone else's browser, sent the link: no cookie, or another addition's.
    let none = fixture.callback(&query, None).await;
    let other = fixture
        .callback(&query, Some("tidegate-slack=another-state"))
        .await;

    for answer in [&none, &other] {
        assert_eq!(answer.status.as_u16(), 303, "{answer:?}");
        assert_eq!(
            answer.header("location"),
            format!("{ORIGIN}/settings/alerts?slack=expired")
        );
    }
    assert_eq!(fixture.channels().await, json!([]));
    // The admin's own browser still finishes it.
    let own = fixture.callback(&query, Some(&cookie)).await;
    assert!(own.header("location").ends_with("slack=added"), "{own:?}");
}

#[tokio::test]
async fn an_addition_cancelled_at_slack_ends_and_adds_nothing() {
    let fixture = Fixture::new().await;
    let (url, cookie) = fixture.start(json!({ "_tag": "All" })).await;
    let state = Fixture::state_of(&url);

    let cancelled = fixture
        .callback(&format!("error=access_denied&state={state}"), Some(&cookie))
        .await;
    let after = fixture
        .callback(
            &format!("code={}&state={state}", fixture.code_for("C0SRE")),
            Some(&cookie),
        )
        .await;

    assert_eq!(
        cancelled.header("location"),
        format!(
            "{ORIGIN}/settings/alerts?organization={}&slack=cancelled",
            fixture.tenant
        )
    );
    assert!(
        after.header("location").ends_with("slack=expired"),
        "{after:?}"
    );
    assert_eq!(fixture.channels().await, json!([]));
}

#[tokio::test]
async fn an_exchange_slack_refuses_answers_a_page_and_logs_why() {
    let fixture = Fixture::new().await;
    let (url, cookie) = fixture.start(json!({ "_tag": "All" })).await;

    let answer = fixture
        .callback(
            &format!("code=never-issued&state={}", Fixture::state_of(&url)),
            Some(&cookie),
        )
        .await;

    assert_eq!(answer.status.as_u16(), 502, "{answer:?}");
    assert!(
        answer.body.contains("Couldn't add Slack channel"),
        "{}",
        answer.body
    );
    assert!(answer.body.contains("slack=failed"), "{}", answer.body);
    assert!(answer.header("set-cookie").contains("Max-Age=0"));
    let request = fixture
        .lines
        .all()
        .into_iter()
        .find(|line| line["message"] == "request" && line["status"] == 502)
        .unwrap();
    assert!(
        request
            .to_string()
            .contains("Slack refused the code: invalid_code"),
        "{request}"
    );
    assert_eq!(fixture.channels().await, json!([]));
}

#[tokio::test]
async fn a_post_slack_refuses_for_its_channel_marks_it_and_one_that_failed_is_tried_again() {
    let fixture = Fixture::new().await;
    fixture.add("C0GONE", json!({ "_tag": "All" })).await;
    fixture.add("C0BUSY", json!({ "_tag": "All" })).await;
    fixture.add("C0FINE", json!({ "_tag": "All" })).await;
    {
        let mut answers = fixture.slack.answers.lock().unwrap();
        answers.insert(
            "C0GONE".to_owned(),
            (StatusCode::NOT_FOUND, "channel_not_found"),
        );
        answers.insert(
            "C0BUSY".to_owned(),
            (StatusCode::INTERNAL_SERVER_ERROR, "oops"),
        );
    }

    send_due_posts(&fixture.state).await;

    let posted: Vec<String> = fixture.posted().into_iter().map(|(c, _)| c).collect();
    assert_eq!(posted, ["C0FINE"]);
    let problems: Vec<(String, Value)> = fixture
        .channels()
        .await
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["channelId"].as_str().unwrap().to_owned(),
                c["problem"].clone(),
            )
        })
        .collect();
    assert_eq!(
        problems,
        [
            ("C0BUSY".to_owned(), Value::Null),
            ("C0FINE".to_owned(), Value::Null),
            ("C0GONE".to_owned(), json!("channel_not_found")),
        ]
    );
    let lifecycle = fixture.lines.lifecycle();
    assert!(
        lifecycle
            .iter()
            .any(|m| m.starts_with("Slack stopped taking a channel's posts")),
        "{lifecycle:?}"
    );
    assert!(
        lifecycle.contains(&"Posting to Slack failed; it will be tried again".to_owned()),
        "{lifecycle:?}"
    );
}

#[tokio::test]
async fn a_post_is_never_sent_on_to_where_a_webhook_redirects() {
    let fixture = Fixture::new().await;
    let origin = fixture.slack.origin.lock().unwrap().clone();
    fixture
        .slack
        .answers
        .lock()
        .unwrap()
        .insert("C0MOVED".to_owned(), (StatusCode::FOUND, ""));

    let posted = tidegate_server::slack::post(
        &http_client().unwrap(),
        &Webhook::stored(format!("{origin}/slack/hooks/C0MOVED")),
        &json!({ "text": "hello" }),
    )
    .await;
    let unreachable = tidegate_server::slack::post(
        &http_client().unwrap(),
        &Webhook::stored("http://127.0.0.1:9/slack/hooks/C0".to_owned()),
        &json!({ "text": "hello" }),
    )
    .await;

    assert!(matches!(posted, Posted::Later { .. }), "{posted:?}");
    assert_eq!(fixture.posted(), [], "nothing reached where it redirected");
    assert!(
        matches!(&unreachable, Posted::Later { summary } if summary.starts_with("Slack's webhook could not be reached")),
        "{unreachable:?}"
    );
}

#[tokio::test]
async fn an_admin_changes_and_removes_a_channel_and_a_member_may_only_look() {
    let fixture = Fixture::new().await;
    fixture.add("C0SRE", json!({ "_tag": "All" })).await;
    let path = "/slack-channels/T0ACME/C0SRE";
    let chosen = json!({
        "alerts": { "_tag": "Chosen", "budgets": [], "apps": [] }, "accessChanges": false,
    });

    let by_member = fixture
        .call("PUT", path, &fixture.member, Some(chosen.clone()))
        .await;
    let changed = fixture
        .call("PUT", path, &fixture.admin, Some(chosen.clone()))
        .await;
    let unknown_budget = fixture
        .call(
            "PUT",
            path,
            &fixture.admin,
            Some(json!({
                "alerts": { "_tag": "Chosen", "budgets": ["nightly"], "apps": [] },
                "accessChanges": false,
            })),
        )
        .await;
    let unknown_channel = fixture
        .call(
            "PUT",
            "/slack-channels/T0ACME/C0NONE",
            &fixture.admin,
            Some(chosen),
        )
        .await;
    let removed = fixture.call("DELETE", path, &fixture.admin, None).await;
    let removed_again = fixture.call("DELETE", path, &fixture.admin, None).await;

    by_member.envelope(403, "Forbidden");
    assert_eq!(changed.status.as_u16(), 200, "{changed:?}");
    assert_eq!(
        changed.json()["alerts"],
        json!({ "_tag": "Chosen", "budgets": [], "apps": [] })
    );
    unknown_budget.envelope(422, "UnknownBudget");
    unknown_channel.envelope(404, "SlackChannelNotFound");
    assert_eq!(removed.status.as_u16(), 204, "{removed:?}");
    removed_again.envelope(404, "SlackChannelNotFound");
    assert_eq!(fixture.channels().await, json!([]));
}

#[tokio::test]
async fn a_deployment_without_slack_says_so_and_refuses_to_start_an_addition() {
    let fixture = Fixture::build(false).await;

    let features = send(&fixture.app, "GET", "/features", &[], Body::empty()).await;
    let started = fixture
        .call(
            "POST",
            "/slack-installs",
            &fixture.admin,
            Some(json!({ "alerts": { "_tag": "All" }, "accessChanges": false })),
        )
        .await;
    let callback = fixture
        .callback("code=c&state=s", Some("tidegate-slack=s"))
        .await;

    assert_eq!(features.json()["slack"], false);
    started.envelope(409, "SlackOff");
    assert_eq!(
        callback.header("location"),
        format!("{ORIGIN}/settings/alerts?slack=off")
    );
    let on = Fixture::new().await;
    let features = send(&on.app, "GET", "/features", &[], Body::empty()).await;
    assert_eq!(features.json()["slack"], true);
}

#[tokio::test]
async fn a_channel_of_access_changes_alone_is_posted_each_as_it_is_made() {
    let fixture = Fixture::new().await;
    fixture
        .add_posts(
            "C0ACCESS",
            json!({ "alerts": { "_tag": "None" }, "accessChanges": true }),
        )
        .await;
    send_due_posts(&fixture.state).await;

    let created = fixture
        .call(
            "POST",
            "/keys",
            &fixture.admin,
            Some(json!({ "name": "ci", "role": "spender" })),
        )
        .await;
    assert_eq!(created.status.as_u16(), 201, "{created:?}");
    send_due_posts(&fixture.state).await;

    assert_eq!(
        fixture.channels().await,
        json!([{
            "workspaceId": "T0ACME", "workspace": "Acme", "channelId": "C0ACCESS",
            "channel": "#c0access", "alerts": { "_tag": "None" }, "accessChanges": true,
            "addedAt": october(), "problem": null,
        }])
    );
    let posted = fixture.posted();
    let texts = posted
        .iter()
        .map(|(channel, post)| (channel.as_str(), post["text"].as_str().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert!(
        texts[0].1.contains("It will get access changes"),
        "{texts:?}"
    );
    assert_eq!(texts[1].0, "C0ACCESS");
    let secret = created.json()["secret"].as_str().unwrap().to_owned();
    assert!(
        texts[1].1.starts_with(
            "Ada Admin (admin@example.test) created spender key ci for Test in `production`."
        ),
        "{texts:?}"
    );
    assert!(!texts[1].1.contains(&secret), "never the key's secret");
}

#[tokio::test]
async fn a_channel_that_would_get_nothing_is_refused() {
    let fixture = Fixture::new().await;
    fixture.add("C0SRE", json!({ "_tag": "All" })).await;
    let nothing = json!({ "alerts": { "_tag": "None" }, "accessChanges": false });

    let started = fixture
        .call(
            "POST",
            "/slack-installs",
            &fixture.admin,
            Some(nothing.clone()),
        )
        .await;
    let changed = fixture
        .call(
            "PUT",
            "/slack-channels/T0ACME/C0SRE",
            &fixture.admin,
            Some(nothing),
        )
        .await;

    for refused in [started, changed] {
        refused.envelope(400, "BadRequest");
        assert!(
            refused.json()["message"]
                .as_str()
                .unwrap()
                .contains("a channel gets budget alerts, access changes, or both"),
            "{refused:?}"
        );
    }
    assert_eq!(
        fixture.channels().await[0]["alerts"],
        json!({ "_tag": "All" })
    );
}
