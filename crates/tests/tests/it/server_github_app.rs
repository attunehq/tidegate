//! The GitHub App through the server: the webhook's signature check and what it records,
//! connecting an installation only for its GitHub owner, and the worker reserving, cancelling,
//! and settling each job, against a stand-in for GitHub's API on a free local port that answers
//! as an installation on `acme` would and records every request it was sent.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use sqlx::PgPool;
use tidegate_domain::github_app::{GitHubApp, MAX_TRIES, WebhookSecret, signature};
use tidegate_domain::google::IdentityProvider;
use tidegate_domain::model::SignInProvider;
use tidegate_domain::policy::ProviderAccount;
use tidegate_domain::site::Origin;
use tidegate_server::github_app::work_due;
use tidegate_server::outside::Outside;
use tidegate_server::{AppState, router};
use tidegate_store::accounts::SignIn;
use tidegate_store::clock::Clock;
use tokio::net::TcpListener;

use crate::domain_github_app::{WEBHOOK_SECRET, github_app, job_delivery};
use crate::server_support::{Answer, send};
use crate::store_ledger_fixture::{
    DAY, TestClock, admin_id, charges_off_their_lines, new_organization, october,
    spend_off_its_charges,
};
use crate::support::TestDatabase;

/// The admin's GitHub account's id, which their linked identity names.
const ADA: i64 = 583_231;

/// What the stand-in answers, and what it was asked.
struct Stub {
    /// The installation's account, or `None` for an installation the App doesn't have.
    account: Mutex<Option<Value>>,
    /// Whether the installation is suspended, when GitHub issues no token for it.
    suspended: Mutex<bool>,
    /// The admin's membership of `acme`, or `None` for none.
    membership: Mutex<Option<Value>>,
    /// What every call answers instead, such as a 500, when set.
    outage: Mutex<Option<StatusCode>>,
    /// What a cancellation answers.
    cancel: Mutex<StatusCode>,
    /// What a cancellation by force answers.
    force_cancel: Mutex<StatusCode>,
    /// Each request: its method, path, and authorization.
    asked: Mutex<Vec<(String, String, String)>>,
}

impl Stub {
    fn asked(&self) -> Vec<(String, String)> {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .map(|(method, path, _)| (method.clone(), path.clone()))
            .collect()
    }
}

async fn answer(
    State(stub): State<Arc<Stub>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let path = uri.path().to_owned();
    let authorization = headers
        .get("authorization")
        .map_or_else(String::new, |value| value.to_str().unwrap().to_owned());
    stub.asked
        .lock()
        .unwrap()
        .push((method.to_string(), path.clone(), authorization));
    if let Some(status) = *stub.outage.lock().unwrap() {
        return status.into_response();
    }
    let found = |value: Option<Value>| {
        value.map_or_else(
            || StatusCode::NOT_FOUND.into_response(),
            |value| axum::Json(value).into_response(),
        )
    };
    let suspended = *stub.suspended.lock().unwrap();
    match (method.as_str(), path.as_str()) {
        ("GET", "/app/installations/7") => {
            found(stub.account.lock().unwrap().clone().map(|account| {
                let at = suspended.then_some("2026-09-30T00:00:00Z");
                json!({ "id": 7, "account": account, "suspended_at": at })
            }))
        }
        ("POST", "/app/installations/7/access_tokens") if suspended => {
            StatusCode::FORBIDDEN.into_response()
        }
        ("POST", "/app/installations/7/access_tokens") => (
            StatusCode::CREATED,
            axum::Json(json!({ "token": "ghs_installation" })),
        )
            .into_response(),
        ("GET", "/user/583231") => axum::Json(json!({ "id": ADA, "login": "ada" })).into_response(),
        ("GET", "/orgs/acme/memberships/ada") => found(stub.membership.lock().unwrap().clone()),
        ("GET", "/repos/acme/web/actions/runs/7000") => axum::Json(json!({
            "id": 7000,
            "path": ".github/workflows/ci.yml",
            "event": "pull_request",
            "actor": { "login": "octocat" },
        }))
        .into_response(),
        ("POST", "/repos/acme/web/actions/runs/7000/cancel") => {
            (*stub.cancel.lock().unwrap()).into_response()
        }
        ("POST", "/repos/acme/web/actions/runs/7000/force-cancel") => {
            (*stub.force_cancel.lock().unwrap()).into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A stand-in for GitHub's API, as the installation on `acme`, of which the admin is an owner.
async fn stand_in() -> (Arc<Stub>, String) {
    let stub = Arc::new(Stub {
        account: Mutex::new(Some(
            json!({ "id": 70, "login": "acme", "type": "Organization" }),
        )),
        suspended: Mutex::new(false),
        membership: Mutex::new(Some(json!({ "state": "active", "role": "admin" }))),
        outage: Mutex::new(None),
        cancel: Mutex::new(StatusCode::ACCEPTED),
        force_cancel: Mutex::new(StatusCode::ACCEPTED),
        asked: Mutex::new(Vec::new()),
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}/", listener.local_addr().unwrap());
    let app = Router::new().fallback(answer).with_state(stub.clone());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (stub, origin)
}

/// The server with the App, pointed at the stand-in, and an organization whose admin signed in.
struct Hub {
    database: TestDatabase,
    clock: TestClock,
    state: AppState,
    app: Arc<GitHubApp>,
    router: Router,
    tenant: String,
    stub: Arc<Stub>,
    admin: String,
    member: String,
}

impl Hub {
    async fn new() -> Self {
        let (stub, api) = stand_in().await;
        let database = TestDatabase::new().await;
        let clock = TestClock::default();
        clock.set(october());
        let state = state(&database.pool, &clock).with_github_app(Some(github_app(&api)));
        let tenant = new_organization(&database.pool).await.as_str().to_owned();
        let mut hub = Self {
            app: state.github_app.clone().unwrap(),
            router: router(state.clone()),
            database,
            clock,
            state,
            tenant,
            stub,
            admin: String::new(),
            member: String::new(),
        };
        hub.admin = hub.sign_in("admin@example.test").await;
        hub.member = hub.sign_in("member@example.test").await;
        hub
    }

    fn pool(&self) -> &PgPool {
        &self.database.pool
    }

    async fn sign_in(&self, email: &str) -> String {
        let account = ProviderAccount {
            provider: SignInProvider::Google,
            subject: format!("google-{email}"),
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
            | SignIn::NotAdmitted { .. }) => panic!("not let in: {refused:?}"),
        }
    }

    /// Links the admin's GitHub account, as finishing a link of GitHub does.
    async fn link_github(&self) {
        sqlx::query(
            "INSERT INTO person_identities (provider, subject, person_id, created_at)
             VALUES ('github', $1, $2, 0)",
        )
        .bind(ADA.to_string())
        .bind(admin_id().as_str())
        .execute(self.pool())
        .await
        .unwrap();
    }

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
        send(&self.router, method, &uri, &headers, body).await
    }

    /// Connects installation 7, as the admin, whose GitHub account owns it.
    async fn connect(&self) -> Value {
        self.link_github().await;
        let answer = self
            .call(
                "POST",
                "/github/installations",
                &self.admin,
                Some(json!({ "installation": 7 })),
            )
            .await;
        assert_eq!(answer.status.as_u16(), 201, "{answer:?}");
        answer.json()
    }

    /// Defines the Linux minutes' meter and a daily budget of `limit` minutes on it.
    async fn budget(&self, limit: u64) {
        let meter = self
            .call(
                "POST",
                "/meters",
                &self.admin,
                Some(json!({
                    "id": "github.actions-linux.minutes",
                    "vendor": "github",
                    "vendorMeter": "actions_linux",
                })),
            )
            .await;
        assert_eq!(meter.status.as_u16(), 200, "{meter:?}");
        let budget = self
            .call(
                "POST",
                "/budgets",
                &self.admin,
                Some(json!({
                    "id": "ci",
                    "meters": ["github.actions-linux.minutes"],
                    "unit": "units",
                    "limit": limit,
                    "app": null,
                    "environment": null,
                    "labels": {},
                    "splitBy": [],
                    "window": {
                        "length": { "_tag": "Duration", "milliseconds": DAY },
                        "anchor": october(),
                    },
                })),
            )
            .await;
        assert_eq!(budget.status.as_u16(), 200, "{budget:?}");
    }

    /// Delivers `body` as `event`, signed as GitHub signs it.
    async fn deliver(&self, event: &str, body: &Value) -> Answer {
        self.deliver_text(event, body.to_string()).await
    }

    /// Delivers `body`, JSON as text, as `event`, signed as GitHub signs it.
    async fn deliver_text(&self, event: &str, body: String) -> Answer {
        let secret = WebhookSecret::new(WEBHOOK_SECRET.to_owned());
        let signed = signature(&secret, body.as_bytes());
        send(
            &self.router,
            "POST",
            "/github/webhook",
            &[
                ("x-github-event", event),
                ("x-hub-signature-256", &signed),
                ("content-type", "application/json"),
            ],
            body,
        )
        .await
    }

    /// The run's delivery, of a push.
    async fn deliver_run(&self) {
        self.deliver_run_of("push").await;
    }

    /// The run's delivery: its workflow, `event`, and actor.
    async fn deliver_run_of(&self, event: &str) {
        let run = json!({
            "action": "requested",
            "installation": { "id": 7 },
            "workflow_run": {
                "id": 7000,
                "path": ".github/workflows/ci.yml",
                "event": event,
                "actor": { "login": "octocat" },
            },
        });
        assert_eq!(
            self.deliver("workflow_run", &run).await.status.as_u16(),
            202
        );
    }

    async fn work(&self) {
        work_due(&self.state, &self.app).await;
    }

    /// Creates a spender key in `environment`, as an admin would for the action, and answers its
    /// secret.
    async fn spender(&self, environment: &str) -> String {
        let created = self
            .call(
                "POST",
                "/keys",
                &self.admin,
                Some(json!({
                    "name": environment, "role": "spender", "app": null,
                    "environment": environment,
                })),
            )
            .await;
        assert_eq!(created.status.as_u16(), 201, "{created:?}");
        created.json()["secret"].as_str().unwrap().to_owned()
    }

    /// Reserves `minutes` for `job` under the id the action uses, with the action's labels, as
    /// the key `secret`.
    async fn action_reserves(&self, secret: &str, job: i64, minutes: u64) -> Answer {
        self.reserves(secret, job, minutes, &job_labels()).await
    }

    /// Reserves `minutes` for `job` under the id the action uses, with `labels`, as the key
    /// `secret`.
    async fn reserves(&self, secret: &str, job: i64, minutes: u64, labels: &Value) -> Answer {
        self.call(
            "POST",
            "/reservations",
            secret,
            Some(json!({
                "id": format!("github-actions:{job}"),
                "quantities": { "github.actions-linux.minutes": minutes },
                "labels": labels,
            })),
        )
        .await
    }

    /// Settles `job` at `minutes` under the id the action uses, as the key `secret`.
    async fn action_settles(&self, secret: &str, job: i64, minutes: u64) -> Answer {
        self.call(
            "POST",
            "/settlements",
            secret,
            Some(json!({
                "id": format!("github-actions:{job}"),
                "quantities": { "github.actions-linux.minutes": minutes },
            })),
        )
        .await
    }

    /// What the organization's budget has counted, having checked that every spend row is the sum
    /// of its charges and every charge what its line comes to.
    async fn spent(&self) -> i64 {
        assert_eq!(
            spend_off_its_charges(self.pool()).await,
            Vec::<String>::new()
        );
        assert_eq!(
            charges_off_their_lines(self.pool()).await,
            Vec::<String>::new()
        );
        sqlx::query_scalar("SELECT coalesce(sum(quantity), 0)::bigint FROM spend")
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    /// How many times the run was asked to be cancelled, and to be cancelled by force.
    fn cancellations(&self) -> (usize, usize) {
        let asked = self.stub.asked();
        let count = |end: &str| asked.iter().filter(|(_, path)| path.ends_with(end)).count();
        (count("/cancel"), count("/force-cancel"))
    }

    /// The job's reservation: its estimate and actual minutes, and its labels.
    async fn reservation(&self, job: i64) -> Option<(i64, Option<i64>, Value)> {
        sqlx::query_as(
            "SELECT l.estimate, l.actual, r.labels FROM reservations r
             JOIN reservation_lines l ON l.tenant_id = r.tenant_id AND l.reservation_id = r.id
             WHERE r.id = $1",
        )
        .bind(format!("github-actions:{job}"))
        .fetch_optional(self.pool())
        .await
        .unwrap()
    }

    /// The job's row: its outcome, why it was skipped, whether its run's cancellation and its
    /// settlement are over, and its last error.
    async fn job(&self, job: i64) -> (Option<String>, Option<String>, bool, bool, Option<String>) {
        sqlx::query_as(
            "SELECT outcome, reason, cancelled, settled, last_error FROM github_jobs WHERE id = $1",
        )
        .bind(job)
        .fetch_one(self.pool())
        .await
        .unwrap()
    }
}

fn state(pool: &PgPool, clock: &TestClock) -> AppState {
    AppState::new(
        pool.clone(),
        Duration::from_secs(30),
        Clock::new(clock.clone()),
        Origin::parse("http://127.0.0.1:8080").unwrap(),
        IdentityProvider::google("test.apps.googleusercontent.com".to_owned(), "x".to_owned()),
        Outside::new(reqwest::Client::builder().build().unwrap()),
        None,
    )
}

/// The labels both the App and the action put on job 700's reservation, given its run's delivery.
fn job_labels() -> Value {
    json!({
        "github.repository": "acme/web",
        "github.workflow": ".github/workflows/ci.yml",
        "github.job": "test (ubuntu, 22)",
        "github.actor": "octocat",
        "github.event": "push",
        "github.branch": "main",
    })
}

fn queued() -> Value {
    job_delivery("queued", &json!({}))
}

fn completed(minutes: i64) -> Value {
    job_delivery("completed", &ran(minutes))
}

/// A completed job's fields: that a runner ran it, for `minutes`.
fn ran(minutes: i64) -> Value {
    json!({
        "runner_id": 12,
        "started_at": "2026-10-01T00:00:00Z",
        "completed_at": format!("2026-10-01T00:{minutes:02}:00Z"),
    })
}

#[tokio::test]
async fn a_deployment_without_the_app_has_no_webhook_and_says_so() {
    let database = TestDatabase::new().await;
    let router = router(state(&database.pool, &TestClock::default()));

    let answer = send(&router, "POST", "/github/webhook", &[], "{}").await;

    assert_eq!(answer.status.as_u16(), 404);
    let features = send(&router, "GET", "/features", &[], Body::empty()).await;
    assert_eq!(
        features.json(),
        json!({ "mail": false, "slack": false, "githubApp": null })
    );
}

#[tokio::test]
async fn the_webhook_takes_only_githubs_signature_and_answers_a_ping() {
    let hub = Hub::new().await;
    let body = json!({ "zen": "Design for failure." }).to_string();

    let unsigned = send(
        &hub.router,
        "POST",
        "/github/webhook",
        &[("x-github-event", "ping")],
        body.clone(),
    )
    .await;
    let forged = send(
        &hub.router,
        "POST",
        "/github/webhook",
        &[
            ("x-github-event", "ping"),
            (
                "x-hub-signature-256",
                &signature(&WebhookSecret::new("guess".to_owned()), body.as_bytes()),
            ),
        ],
        body.clone(),
    )
    .await;

    unsigned.envelope(401, "Unauthorized");
    forged.envelope(401, "Unauthorized");
    assert_eq!(
        hub.deliver("ping", &json!({ "zen": "x" }))
            .await
            .status
            .as_u16(),
        204
    );
    // A body that isn't the event it says is refused, signed or not.
    hub.deliver("workflow_job", &json!({}))
        .await
        .envelope(400, "BadRequest");
    let features = send(&hub.router, "GET", "/features", &[], Body::empty()).await;
    assert_eq!(
        features.json(),
        json!({ "mail": false, "slack": false, "githubApp": "tidegate-test" })
    );
}

#[tokio::test]
async fn a_job_of_an_installation_not_connected_is_accepted_and_forgotten() {
    let hub = Hub::new().await;

    let answer = hub
        .deliver("workflow_job", &job_delivery("queued", &json!({})))
        .await;

    assert_eq!(answer.status.as_u16(), 202);
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM github_jobs")
        .fetch_one(hub.pool())
        .await
        .unwrap();
    assert_eq!(jobs, 0);
}

#[tokio::test]
async fn connecting_takes_an_admin_whose_linked_github_account_owns_the_installation() {
    let hub = Hub::new().await;
    let request = json!({ "installation": 7 });

    // A member can't, and GitHub isn't asked.
    let member = hub
        .call(
            "POST",
            "/github/installations",
            &hub.member,
            Some(request.clone()),
        )
        .await;
    member.envelope(403, "Forbidden");
    assert_eq!(hub.stub.asked(), Vec::<(String, String)>::new());

    // An admin who hasn't linked GitHub is told to.
    hub.call(
        "POST",
        "/github/installations",
        &hub.admin,
        Some(request.clone()),
    )
    .await
    .envelope(409, "GitHubNotLinked");
    assert_eq!(hub.stub.asked(), Vec::<(String, String)>::new());

    hub.link_github().await;
    // A member of the GitHub organization who isn't an owner can't.
    *hub.stub.membership.lock().unwrap() = Some(json!({ "state": "active", "role": "member" }));
    let body = hub
        .call(
            "POST",
            "/github/installations",
            &hub.admin,
            Some(request.clone()),
        )
        .await
        .envelope(403, "NotGitHubOwner");
    assert!(body.contains("acme"), "{body}");
    // Someone outside it gets the answer an installation the App doesn't have gets, whether the
    // installation is on an organization or on another person's account.
    let refused = async || {
        hub.call(
            "POST",
            "/github/installations",
            &hub.admin,
            Some(request.clone()),
        )
        .await
        .envelope(404, "InstallationNotFound")
    };
    *hub.stub.membership.lock().unwrap() = None;
    let outside = refused().await;
    *hub.stub.membership.lock().unwrap() = Some(json!({ "state": "pending", "role": "admin" }));
    let invited = refused().await;
    *hub.stub.account.lock().unwrap() =
        Some(json!({ "id": 71, "login": "someone", "type": "User" }));
    let another = refused().await;
    // So does everyone while it is suspended, an owner included, since GitHub doesn't then say
    // who that is.
    *hub.stub.suspended.lock().unwrap() = true;
    let suspended_person = refused().await;
    *hub.stub.account.lock().unwrap() =
        Some(json!({ "id": 70, "login": "acme", "type": "Organization" }));
    *hub.stub.membership.lock().unwrap() = Some(json!({ "state": "active", "role": "admin" }));
    let suspended = refused().await;
    *hub.stub.suspended.lock().unwrap() = false;
    *hub.stub.account.lock().unwrap() = None;
    let missing = refused().await;
    assert_eq!(
        [&outside, &invited, &another, &suspended_person, &suspended],
        [&missing; 5]
    );
    // GitHub down is a 502.
    *hub.stub.outage.lock().unwrap() = Some(StatusCode::INTERNAL_SERVER_ERROR);
    hub.call(
        "POST",
        "/github/installations",
        &hub.admin,
        Some(request.clone()),
    )
    .await
    .envelope(502, "GitHubUnavailable");
    let keys: i64 = sqlx::query_scalar("SELECT count(*) FROM api_keys")
        .fetch_one(hub.pool())
        .await
        .unwrap();
    assert_eq!(keys, 0);

    // The owner can: the App asks for the installation as itself, then the membership as the
    // installation.
    *hub.stub.outage.lock().unwrap() = None;
    *hub.stub.account.lock().unwrap() =
        Some(json!({ "id": 70, "login": "acme", "type": "Organization" }));
    *hub.stub.membership.lock().unwrap() = Some(json!({ "state": "active", "role": "admin" }));
    hub.stub.asked.lock().unwrap().clear();
    let connected = hub
        .call(
            "POST",
            "/github/installations",
            &hub.admin,
            Some(request.clone()),
        )
        .await;
    assert_eq!(connected.status.as_u16(), 201, "{connected:?}");
    assert_eq!(connected.json()["account"]["login"], json!("acme"));
    let asked = hub.stub.asked.lock().unwrap().clone();
    let paths: Vec<&str> = asked.iter().map(|(_, path, _)| path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "/app/installations/7",
            "/app/installations/7/access_tokens",
            "/user/583231",
            "/orgs/acme/memberships/ada",
        ]
    );
    assert!(
        asked[0].2.starts_with("Bearer ey"),
        "the App's token: {:?}",
        asked[0].2
    );
    assert_eq!(asked[3].2, "Bearer ghs_installation");
    hub.call("POST", "/github/installations", &hub.admin, Some(request))
        .await
        .envelope(409, "InstallationConnected");
}

#[tokio::test]
async fn connections_are_listed_changed_and_disconnected_through_the_api() {
    let hub = Hub::new().await;
    hub.connect().await;

    // Every member reads them (audit); changing them takes define, which a member lacks.
    hub.call(
        "PUT",
        "/github/installations/7",
        &hub.member,
        Some(json!({ "estimateMinutes": 25 })),
    )
    .await
    .envelope(403, "Forbidden");
    let listed = hub.call("GET", "/github", &hub.member, None).await.json();
    assert_eq!(listed["connections"][0]["installation"], json!(7));
    assert_eq!(
        listed["connections"][0]["settings"],
        json!({ "estimateMinutes": 10, "countFreeMinutes": false, "runnerMeters": {} })
    );

    let changed = hub
        .call(
            "PUT",
            "/github/installations/7",
            &hub.admin,
            Some(json!({ "estimateMinutes": 25 })),
        )
        .await;
    assert_eq!(
        changed.json(),
        json!({ "estimateMinutes": 25, "countFreeMinutes": false, "runnerMeters": {} })
    );
    hub.call(
        "PUT",
        "/github/installations/7",
        &hub.admin,
        Some(json!({ "runnerMeters": { "ubuntu-8core": "nope.minutes" } })),
    )
    .await
    .envelope(422, "UnknownMeter");

    let gone = hub
        .call("DELETE", "/github/installations/7", &hub.admin, None)
        .await;
    assert_eq!(gone.status.as_u16(), 204, "{gone:?}");
    hub.call("DELETE", "/github/installations/7", &hub.admin, None)
        .await
        .envelope(404, "GitHubConnectionNotFound");
}

#[tokio::test]
async fn a_job_reserves_its_estimate_while_it_runs_and_settles_its_minutes_once_done() {
    let hub = Hub::new().await;
    hub.connect().await;
    hub.budget(1_000).await;
    hub.deliver_run().await;

    assert_eq!(
        hub.deliver("workflow_job", &job_delivery("queued", &json!({})))
            .await
            .status
            .as_u16(),
        202
    );
    hub.work().await;

    let (estimate, actual, labels) = hub.reservation(700).await.unwrap();
    assert_eq!((estimate, actual), (10, None));
    assert_eq!(
        labels,
        json!({
            "github.repository": "acme/web",
            "github.workflow": ".github/workflows/ci.yml",
            "github.job": "test (ubuntu, 22)",
            "github.actor": "octocat",
            "github.event": "push",
            "github.branch": "main",
        })
    );
    assert_eq!(hub.job(700).await.0.as_deref(), Some("granted"));
    // The run's facts came by delivery, so GitHub wasn't asked for them.
    assert!(
        !hub.stub
            .asked()
            .iter()
            .any(|(_, path)| path.contains("/runs/"))
    );

    hub.deliver("workflow_job", &completed(3)).await;
    hub.work().await;

    assert_eq!(hub.reservation(700).await.unwrap().1, Some(3));
    let (outcome, _, cancelled, settled, error) = hub.job(700).await;
    assert_eq!(outcome.as_deref(), Some("granted"));
    assert!(!cancelled);
    assert!(settled);
    assert_eq!(error, None);

    // The next run of the same job reserves what it took last time.
    let next = job_delivery("queued", &json!({ "id": 701 }));
    hub.deliver("workflow_job", &next).await;
    hub.work().await;
    assert_eq!(hub.reservation(701).await.unwrap().0, 3);
}

#[tokio::test]
async fn a_reservation_whose_outcome_was_lost_is_reserved_again_as_the_same_grant() {
    let hub = Hub::new().await;
    hub.connect().await;
    hub.budget(1_000).await;
    hub.deliver_run().await;
    hub.deliver("workflow_job", &job_delivery("queued", &json!({})))
        .await;
    hub.work().await;
    assert_eq!(hub.job(700).await.0.as_deref(), Some("granted"));

    // The ledger took the reservation, but the replica stopped before writing what came of it,
    // so the job is due to reserve again. The same plan again is the same grant, not the
    // action's reservation, so the App still settles it.
    sqlx::query("UPDATE github_jobs SET outcome = NULL, due_at = 0 WHERE id = 700")
        .execute(hub.pool())
        .await
        .unwrap();
    hub.work().await;
    assert_eq!(hub.job(700).await.0.as_deref(), Some("granted"));

    hub.deliver("workflow_job", &completed(2)).await;
    hub.work().await;
    let (_, _, _, settled, error) = hub.job(700).await;
    assert!(settled);
    assert_eq!(error, None);
    assert_eq!(hub.reservation(700).await.unwrap().1, Some(2));
}

#[tokio::test]
async fn a_denied_job_cancels_its_run() {
    let hub = Hub::new().await;
    hub.connect().await;
    hub.budget(5).await;
    hub.deliver_run().await;

    hub.deliver("workflow_job", &job_delivery("queued", &json!({})))
        .await;
    hub.work().await;

    let (outcome, _, cancelled, settled, error) = hub.job(700).await;
    assert_eq!(outcome.as_deref(), Some("denied"));
    assert!(cancelled);
    assert!(!settled);
    assert_eq!(error, None);
    assert!(hub.reservation(700).await.is_none());
    assert!(hub.stub.asked().contains(&(
        "POST".to_owned(),
        "/repos/acme/web/actions/runs/7000/cancel".to_owned()
    )));

    // Its completion counts the minute it ran before it stopped, and cancels nothing more.
    assert_eq!(hub.spent().await, 0);
    hub.stub.asked.lock().unwrap().clear();
    hub.deliver("workflow_job", &completed(1)).await;
    hub.work().await;
    assert_eq!(hub.stub.asked(), Vec::<(String, String)>::new());
    assert_eq!(hub.spent().await, 1);
}

#[tokio::test]
async fn a_cancellation_github_refuses_is_tried_again_until_it_takes_it() {
    let hub = Hub::new().await;
    hub.connect().await;
    hub.budget(5).await;
    hub.deliver_run().await;

    // GitHub down, and then its rate limit, which it answers with a 403.
    *hub.stub.cancel.lock().unwrap() = StatusCode::SERVICE_UNAVAILABLE;
    hub.deliver("workflow_job", &queued()).await;
    hub.work().await;
    let (_, _, cancelled, _, error) = hub.job(700).await;
    assert!(!cancelled);
    assert!(error.unwrap().contains("503"));
    *hub.stub.cancel.lock().unwrap() = StatusCode::FORBIDDEN;
    hub.clock.advance(5_000);
    hub.work().await;
    let (_, _, cancelled, _, error) = hub.job(700).await;
    assert!(!cancelled);
    assert!(error.unwrap().contains("403"));

    *hub.stub.cancel.lock().unwrap() = StatusCode::ACCEPTED;
    hub.clock.advance(10_000);
    hub.work().await;
    let (_, _, cancelled, _, error) = hub.job(700).await;
    assert!(cancelled);
    assert_eq!(error, None);
    assert_eq!(hub.cancellations(), (3, 0));

    // The run's five minutes are from the cancellation GitHub accepted.
    hub.clock.advance(GRACE - 1);
    hub.work().await;
    assert_eq!(hub.cancellations(), (3, 0));
    hub.clock.advance(1);
    hub.work().await;
    assert_eq!(hub.cancellations(), (3, 1));
}

#[tokio::test]
async fn a_job_whose_run_wasnt_delivered_reads_it_from_github_and_one_seen_only_done_counts_its_minutes()
 {
    let hub = Hub::new().await;
    hub.connect().await;
    hub.budget(1_000).await;

    hub.deliver("workflow_job", &completed(7)).await;
    hub.work().await;

    let (id, labels): (String, Value) = sqlx::query_as("SELECT id, labels FROM reservations")
        .fetch_one(hub.pool())
        .await
        .unwrap();
    // Nothing held the job under the id the action uses, so its minutes are under the App's own.
    assert!(id.starts_with("github-actions:700:"), "{id}");
    assert_eq!(labels["github.event"], json!("pull_request"));
    assert_eq!(hub.spent().await, 7);
    assert!(hub.stub.asked().contains(&(
        "GET".to_owned(),
        "/repos/acme/web/actions/runs/7000".to_owned()
    )));
}

#[tokio::test]
async fn a_job_whose_run_github_no_longer_has_counts_its_minutes_without_the_runs_labels() {
    let hub = Hub::new().await;
    hub.connect().await;
    hub.budget(1_000).await;
    let deleted = json!({ "run_id": 7001 });

    // While it is going, GitHub is asked again: it may not know of a run just begun.
    hub.deliver("workflow_job", &job_delivery("queued", &deleted))
        .await;
    hub.work().await;
    let (outcome, .., error) = hub.job(700).await;
    assert_eq!(outcome, None);
    assert!(error.unwrap().contains("7001"));

    let mut done = ran(7);
    done["run_id"] = json!(7001);
    hub.deliver("workflow_job", &job_delivery("completed", &done))
        .await;
    hub.work().await;

    assert_eq!(hub.spent().await, 7);
    let labels: Value = sqlx::query_scalar("SELECT labels FROM reservations")
        .fetch_one(hub.pool())
        .await
        .unwrap();
    assert_eq!(
        labels,
        json!({
            "github.repository": "acme/web",
            "github.job": "test (ubuntu, 22)",
            "github.branch": "main",
        })
    );
}

#[tokio::test]
async fn a_job_with_nothing_to_meter_is_skipped_with_why() {
    let hub = Hub::new().await;
    hub.connect().await;
    hub.budget(1_000).await;
    hub.deliver_run().await;

    let self_hosted = job_delivery(
        "queued",
        &json!({ "id": 701, "labels": ["self-hosted", "linux"] }),
    );
    hub.deliver("workflow_job", &self_hosted).await;
    let larger = job_delivery("queued", &json!({ "id": 702, "labels": ["ubuntu-8core"] }));
    hub.deliver("workflow_job", &larger).await;
    let never = job_delivery(
        "completed",
        &json!({ "id": 703, "runner_id": 0, "completed_at": "2026-10-01T00:01:00Z" }),
    );
    hub.deliver("workflow_job", &never).await;
    let windows = job_delivery(
        "queued",
        &json!({ "id": 704, "labels": ["windows-latest"] }),
    );
    hub.deliver("workflow_job", &windows).await;
    hub.work().await;

    for (job, reason) in [
        (701, "self-hosted"),
        (702, "unpriced"),
        (703, "never-ran"),
        // Its meter isn't one the organization has.
        (704, "unknown-meter"),
    ] {
        let (outcome, why, ..) = hub.job(job).await;
        assert_eq!(outcome.as_deref(), Some("skipped"), "{job}");
        let expected = if reason == "unknown-meter" {
            "meter-missing"
        } else {
            reason
        };
        assert_eq!(why.as_deref(), Some(expected), "{job}");
    }
    let listed = hub.call("GET", "/github", &hub.admin, None).await.json();
    assert_eq!(
        listed["connections"][0]["unpriced"],
        json!([{ "label": "ubuntu-8core", "jobs": 1 }])
    );
}

#[tokio::test]
async fn an_uninstallation_marks_the_connection() {
    let hub = Hub::new().await;
    hub.connect().await;

    let answer = hub
        .deliver(
            "installation",
            &json!({ "action": "deleted", "installation": { "id": 7 } }),
        )
        .await;

    assert_eq!(answer.status.as_u16(), 202);
    let listed = hub.call("GET", "/github", &hub.admin, None).await.json();
    assert_eq!(listed["connections"][0]["uninstalledAt"], json!(october()));
}

/// Five minutes, which GitHub gives a cancelled run to clean up.
const GRACE: i64 = 5 * 60_000;

#[tokio::test]
async fn a_denied_run_still_going_after_five_minutes_is_cancelled_by_force_once() {
    let hub = Hub::new().await;
    hub.connect().await;
    hub.budget(5).await;
    hub.deliver_run().await;
    hub.deliver("workflow_job", &queued()).await;
    hub.work().await;
    assert_eq!(hub.cancellations(), (1, 0));

    hub.clock.advance(GRACE - 1);
    hub.work().await;
    assert_eq!(hub.cancellations(), (1, 0));

    hub.clock.advance(1);
    hub.work().await;
    assert_eq!(hub.cancellations(), (1, 1));

    hub.clock.advance(DAY);
    hub.work().await;
    assert_eq!(hub.cancellations(), (1, 1));
}

#[tokio::test]
async fn a_run_github_cant_cancel_by_force_yet_is_tried_again_until_it_does_or_the_job_completes() {
    let denied = async || {
        let hub = Hub::new().await;
        hub.connect().await;
        hub.budget(5).await;
        hub.deliver_run().await;
        *hub.stub.cancel.lock().unwrap() = StatusCode::CONFLICT;
        *hub.stub.force_cancel.lock().unwrap() = StatusCode::CONFLICT;
        hub.deliver("workflow_job", &queued()).await;
        hub.work().await;
        // The plain cancellation isn't asked for again: the forced one follows it.
        hub.clock.advance(GRACE - 1);
        hub.work().await;
        assert_eq!(hub.cancellations(), (1, 0));
        hub.clock.advance(1);
        hub.work().await;
        assert_eq!(hub.cancellations(), (1, 1));
        assert!(hub.job(700).await.4.unwrap().contains("409"));
        hub
    };

    // GitHub accepts it on the next try, which is the last.
    let hub = denied().await;
    *hub.stub.force_cancel.lock().unwrap() = StatusCode::ACCEPTED;
    hub.clock.advance(5_000);
    hub.work().await;
    assert_eq!(hub.cancellations(), (1, 2));
    assert_eq!(hub.job(700).await.4, None);
    hub.clock.advance(DAY);
    hub.work().await;
    assert_eq!(hub.cancellations(), (1, 2));

    // The job completes, which was why GitHub refused.
    let hub = denied().await;
    hub.deliver("workflow_job", &completed(6)).await;
    hub.work().await;
    hub.clock.advance(DAY);
    hub.work().await;
    assert_eq!(hub.cancellations(), (1, 1));
    assert_eq!(hub.spent().await, 6);

    // Neither: the tries run out.
    let hub = denied().await;
    let most = usize::try_from(MAX_TRIES).unwrap();
    for _ in 0..most + 5 {
        hub.clock.advance(5 * 60_000);
        hub.work().await;
    }
    assert_eq!(hub.cancellations(), (1, most));
}

#[tokio::test]
async fn a_denied_run_over_within_five_minutes_is_not_cancelled_by_force() {
    let hub = Hub::new().await;
    hub.connect().await;
    hub.budget(5).await;
    hub.deliver_run().await;
    hub.deliver("workflow_job", &queued()).await;
    hub.work().await;

    hub.clock.advance(GRACE - 1);
    hub.deliver("workflow_job", &completed(4)).await;
    hub.work().await;
    hub.clock.advance(DAY);
    hub.work().await;

    assert_eq!(hub.cancellations(), (1, 0));
}

#[tokio::test]
async fn a_denied_jobs_minutes_count_past_the_limit_once() {
    let hub = Hub::new().await;
    hub.connect().await;
    hub.budget(5).await;
    hub.deliver_run().await;
    hub.deliver("workflow_job", &queued()).await;
    hub.work().await;
    assert_eq!(hub.job(700).await.0.as_deref(), Some("denied"));
    assert_eq!(hub.spent().await, 0);

    hub.deliver("workflow_job", &completed(40)).await;
    hub.work().await;
    assert_eq!(hub.spent().await, 40);

    // The replica stopped before writing that it had counted them, so it counts them again.
    sqlx::query("UPDATE github_jobs SET settled = false, due_at = 0 WHERE id = 700")
        .execute(hub.pool())
        .await
        .unwrap();
    hub.work().await;
    assert_eq!(hub.spent().await, 40);
}

#[tokio::test]
async fn a_jobs_minutes_count_whatever_its_reservation_was_settled_at() {
    let hub = Hub::new().await;
    hub.connect().await;
    hub.budget(1_000).await;
    let staging = hub.spender("staging").await;
    hub.deliver_run().await;
    hub.deliver("workflow_job", &queued()).await;
    hub.work().await;
    assert_eq!(hub.spent().await, 10);

    let settled = hub.action_settles(&staging, 700, 0).await;
    assert_eq!(settled.status.as_u16(), 200, "{settled:?}");
    assert_eq!(hub.spent().await, 0);
    hub.deliver("workflow_job", &completed(40)).await;
    hub.work().await;

    assert_eq!(hub.spent().await, 40);
}

#[tokio::test]
async fn a_reservation_of_too_few_minutes_leaves_the_rest_to_the_budget() {
    let hub = Hub::new().await;
    hub.connect().await;
    hub.budget(9).await;
    let key = hub.spender("production").await;
    hub.deliver_run().await;
    // The job's estimate is 10 minutes, of which the action reserves 1, so 9 more don't fit.
    let reserved = hub.action_reserves(&key, 700, 1).await;
    assert_eq!(reserved.status.as_u16(), 200, "{reserved:?}");

    hub.deliver("workflow_job", &queued()).await;
    hub.work().await;

    assert_eq!(hub.job(700).await.0.as_deref(), Some("denied"));
    assert_eq!(hub.cancellations(), (1, 0));
    assert_eq!(hub.spent().await, 1);
    hub.deliver("workflow_job", &completed(3)).await;
    hub.work().await;
    assert_eq!(hub.spent().await, 3);
}

#[tokio::test]
async fn a_job_the_action_reserves_and_settles_counts_exactly_once() {
    // The action's minutes, and what it settles at (a little before GitHub's own completion), or
    // nothing if its last step never ran.
    for (reserved, settled) in [
        (30, Some(6)),
        (30, Some(7)),
        (30, None),
        (5, Some(6)),
        (5, None),
    ] {
        let hub = Hub::new().await;
        hub.connect().await;
        hub.budget(1_000).await;
        let key = hub.spender("production").await;
        hub.deliver_run().await;
        let answer = hub.action_reserves(&key, 700, reserved).await;
        assert_eq!(answer.status.as_u16(), 200, "{answer:?}");
        hub.deliver("workflow_job", &queued()).await;
        hub.work().await;
        let outcome = if reserved >= 10 { "covered" } else { "granted" };
        assert_eq!(hub.job(700).await.0.as_deref(), Some(outcome));
        // The App holds the job at its own estimate, 10, if the action's is less.
        assert_eq!(hub.spent().await, i64::try_from(reserved.max(10)).unwrap());

        if let Some(minutes) = settled {
            let answer = hub.action_settles(&key, 700, minutes).await;
            assert_eq!(answer.status.as_u16(), 200, "{answer:?}");
        }
        hub.deliver("workflow_job", &completed(7)).await;
        hub.work().await;

        assert_eq!(
            hub.spent().await,
            7,
            "{reserved} reserved, {settled:?} settled"
        );
        assert!(hub.job(700).await.3);
    }
}

#[tokio::test]
async fn a_job_whose_action_sees_another_ref_than_its_branch_counts_exactly_once() {
    // A review's merge ref, the branch a merged pull request went into, and a deployment of a
    // commit, which has none.
    for (event, action_branch) in [
        ("pull_request_review", Some("12/merge")),
        ("pull_request_review_comment", Some("main")),
        ("deployment_status", None),
    ] {
        let hub = Hub::new().await;
        hub.connect().await;
        hub.budget(1_000).await;
        let key = hub.spender("production").await;
        hub.deliver_run_of(event).await;
        let mut labels = job_labels();
        labels["github.event"] = json!(event);
        labels.as_object_mut().unwrap().remove("github.branch");
        if let Some(branch) = action_branch {
            labels["github.branch"] = json!(branch);
        }
        let answer = hub.reserves(&key, 700, 30, &labels).await;
        assert_eq!(answer.status.as_u16(), 200, "{answer:?}");

        let branch = json!({ "head_branch": "feature" });
        hub.deliver("workflow_job", &job_delivery("queued", &branch))
            .await;
        hub.work().await;
        assert_eq!(hub.job(700).await.0.as_deref(), Some("covered"), "{event}");
        hub.deliver("workflow_job", &completed(7)).await;
        hub.work().await;

        assert_eq!(hub.spent().await, 7, "{event}");
    }
}

#[tokio::test]
async fn a_reservation_in_another_environment_or_of_other_labels_does_not_cover_the_job() {
    let mut another_branch = job_labels();
    another_branch["github.branch"] = json!("feature");
    let mut no_branch = job_labels();
    no_branch.as_object_mut().unwrap().remove("github.branch");
    for (environment, labels) in [
        ("staging", job_labels()),
        ("production", json!({ "github.actor": "someone-else" })),
        ("production", another_branch),
        ("production", no_branch),
    ] {
        let hub = Hub::new().await;
        hub.connect().await;
        hub.budget(1_000).await;
        let key = hub.spender(environment).await;
        hub.deliver_run().await;
        let answer = hub.reserves(&key, 700, 20, &labels).await;
        assert_eq!(answer.status.as_u16(), 200, "{answer:?}");

        hub.deliver("workflow_job", &queued()).await;
        hub.work().await;
        assert_eq!(hub.job(700).await.0.as_deref(), Some("granted"));
        assert_eq!(hub.spent().await, 30);
        hub.deliver("workflow_job", &completed(7)).await;
        hub.work().await;

        // The other reservation keeps its 20 minutes, and the job counts its own 7.
        assert_eq!(hub.spent().await, 27, "{environment} {labels}");
    }
}

#[tokio::test]
async fn a_job_first_seen_done_counts_its_minutes_though_its_budget_has_no_room() {
    let hub = Hub::new().await;
    hub.connect().await;
    hub.budget(5).await;
    hub.deliver_run().await;

    hub.deliver("workflow_job", &completed(40)).await;
    hub.work().await;

    let (outcome, _, _, settled, error) = hub.job(700).await;
    assert_eq!(outcome.as_deref(), Some("granted"));
    assert!(settled);
    assert_eq!(error, None);
    assert_eq!(hub.spent().await, 40);
    assert_eq!(hub.cancellations(), (0, 0));

    // As do those of a job denied by a budget frozen since.
    let frozen = hub
        .call(
            "PUT",
            "/budgets/ci/status",
            &hub.admin,
            Some(json!({ "status": "frozen" })),
        )
        .await;
    assert!(frozen.status.is_success(), "{frozen:?}");
    let other = json!({ "id": 701 });
    hub.deliver("workflow_job", &job_delivery("queued", &other))
        .await;
    hub.work().await;
    assert_eq!(hub.job(701).await.0.as_deref(), Some("denied"));
    let mut done = ran(3);
    done["id"] = json!(701);
    hub.deliver("workflow_job", &job_delivery("completed", &done))
        .await;
    hub.work().await;
    assert_eq!(hub.spent().await, 43);
}

#[tokio::test]
async fn a_job_whose_steps_were_given_up_counts_its_minutes_once_it_completes() {
    let hub = Hub::new().await;
    hub.connect().await;
    hub.budget(1_000).await;
    hub.deliver_run().await;
    hub.deliver("workflow_job", &queued()).await;
    hub.work().await;
    // Given up: every try spent, and nothing due.
    sqlx::query("UPDATE github_jobs SET tries = 100000, due_at = NULL, last_error = 'x'")
        .execute(hub.pool())
        .await
        .unwrap();

    // Its completion comes while the ledger can't take it, and is tried again.
    sqlx::query("ALTER TABLE charges RENAME TO away")
        .execute(hub.pool())
        .await
        .unwrap();
    hub.deliver("workflow_job", &completed(4)).await;
    hub.work().await;
    sqlx::query("ALTER TABLE away RENAME TO charges")
        .execute(hub.pool())
        .await
        .unwrap();
    hub.clock.advance(5_000);
    hub.work().await;

    assert_eq!(hub.spent().await, 4);
}

#[tokio::test]
async fn text_postgres_or_unicode_cant_hold_does_not_keep_a_job_from_being_metered() {
    let hub = Hub::new().await;
    hub.connect().await;
    hub.budget(1_000).await;
    hub.deliver_run().await;
    // Long, and random, so an index can't compress it.
    let long: String = (0..3_000)
        .map(|_| char::from(rand::random_range(b'a'..=b'z')))
        .collect();
    for (job, name) in [
        (701, r"\u0000 test".to_owned()),
        (702, r"\ud800 test".to_owned()),
        (703, long),
    ] {
        for action in ["queued", "completed"] {
            let mut fields = ran(3);
            fields["id"] = json!(job);
            fields["name"] = json!("NAME");
            fields["workflow_name"] = json!("NAME");
            // As text, since a lone surrogate isn't a string Rust can hold.
            let body = job_delivery(action, &fields)
                .to_string()
                .replace("NAME", &name);
            let answer = hub.deliver_text("workflow_job", body).await;
            assert_eq!(answer.status.as_u16(), 202, "{action} {job}: {answer:?}");
            hub.work().await;
        }
        assert_eq!(hub.job(job).await.0.as_deref(), Some("granted"), "{job}");
        assert!(hub.job(job).await.3, "{job}");
    }
    assert_eq!(hub.spent().await, 9);
}
