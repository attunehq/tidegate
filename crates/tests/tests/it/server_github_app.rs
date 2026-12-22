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
use tidegate_domain::github_app::{GitHubApp, WebhookSecret, signature};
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
use crate::store_ledger_fixture::{DAY, TestClock, admin_id, new_organization, october};
use crate::support::TestDatabase;

/// The admin's GitHub account's id, which their linked identity names.
const ADA: i64 = 583_231;

/// What the stand-in answers, and what it was asked.
struct Stub {
    /// The installation's account, or `None` for an installation the App doesn't have.
    account: Mutex<Option<Value>>,
    /// The admin's membership of `acme`, or `None` for none.
    membership: Mutex<Option<Value>>,
    /// What every call answers instead, such as a 500, when set.
    outage: Mutex<Option<StatusCode>>,
    /// What a cancellation answers.
    cancel: Mutex<StatusCode>,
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
    match (method.as_str(), path.as_str()) {
        ("GET", "/app/installations/7") => found(
            stub.account
                .lock()
                .unwrap()
                .clone()
                .map(|account| json!({ "id": 7, "account": account })),
        ),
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
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// A stand-in for GitHub's API, as the installation on `acme`, of which the admin is an owner.
async fn stand_in() -> (Arc<Stub>, String) {
    let stub = Arc::new(Stub {
        account: Mutex::new(Some(
            json!({ "id": 70, "login": "acme", "type": "Organization" }),
        )),
        membership: Mutex::new(Some(json!({ "state": "active", "role": "admin" }))),
        outage: Mutex::new(None),
        cancel: Mutex::new(StatusCode::ACCEPTED),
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
        let body = body.to_string();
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

    /// The run's delivery: its workflow, event, and actor.
    async fn deliver_run(&self) {
        let run = json!({
            "action": "requested",
            "installation": { "id": 7 },
            "workflow_run": {
                "id": 7000,
                "path": ".github/workflows/ci.yml",
                "event": "push",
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

fn completed(minutes: i64) -> Value {
    job_delivery(
        "completed",
        &json!({
            "runner_id": 12,
            "started_at": "2026-10-01T00:00:00Z",
            "completed_at": format!("2026-10-01T00:{minutes:02}:00Z"),
        }),
    )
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
    // Nor can someone outside it.
    *hub.stub.membership.lock().unwrap() = None;
    hub.call(
        "POST",
        "/github/installations",
        &hub.admin,
        Some(request.clone()),
    )
    .await
    .envelope(403, "NotGitHubOwner");
    // An installation the App doesn't have is not found; GitHub down is a 502.
    *hub.stub.account.lock().unwrap() = None;
    hub.call(
        "POST",
        "/github/installations",
        &hub.admin,
        Some(request.clone()),
    )
    .await
    .envelope(404, "InstallationNotFound");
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

    // Its completion, cancelled, settles nothing and cancels nothing more.
    hub.stub.asked.lock().unwrap().clear();
    hub.deliver("workflow_job", &completed(1)).await;
    hub.work().await;
    assert_eq!(hub.stub.asked(), Vec::<(String, String)>::new());
}

#[tokio::test]
async fn a_cancellation_github_refuses_for_good_ends_with_why_and_one_it_cant_take_now_is_retried()
{
    let hub = Hub::new().await;
    hub.connect().await;
    hub.budget(5).await;
    hub.deliver_run().await;
    *hub.stub.cancel.lock().unwrap() = StatusCode::SERVICE_UNAVAILABLE;

    hub.deliver("workflow_job", &job_delivery("queued", &json!({})))
        .await;
    hub.work().await;

    let (_, _, cancelled, _, error) = hub.job(700).await;
    assert!(!cancelled);
    assert!(error.unwrap().contains("503"));
    let tries: i32 = sqlx::query_scalar("SELECT tries FROM github_jobs WHERE id = 700")
        .fetch_one(hub.pool())
        .await
        .unwrap();
    assert_eq!(tries, 1);

    // Tried again once it is due, and GitHub refuses it for good.
    sqlx::query("UPDATE github_jobs SET due_at = 0 WHERE id = 700")
        .execute(hub.pool())
        .await
        .unwrap();
    *hub.stub.cancel.lock().unwrap() = StatusCode::FORBIDDEN;
    hub.work().await;
    let (_, _, cancelled, _, error) = hub.job(700).await;
    assert!(cancelled);
    assert_eq!(
        error.as_deref(),
        Some("GitHub refused to cancel the run: 403")
    );
}

#[tokio::test]
async fn a_job_the_action_reserved_first_is_covered_and_never_settled() {
    let hub = Hub::new().await;
    hub.connect().await;
    hub.budget(1_000).await;
    hub.deliver_run().await;
    // The action, in the job, reserves it first with a key of its own.
    let key = hub
        .call(
            "POST",
            "/keys",
            &hub.admin,
            Some(json!({ "name": "action", "role": "spender", "app": null, "environment": "production" })),
        )
        .await
        .json();
    let secret = key["secret"].as_str().unwrap().to_owned();
    let reserved = hub
        .call(
            "POST",
            "/reservations",
            &secret,
            Some(json!({
                "id": "github-actions:700",
                "quantities": { "github.actions-linux.minutes": 10 },
                "labels": {},
            })),
        )
        .await;
    assert_eq!(reserved.status.as_u16(), 200, "{reserved:?}");

    hub.deliver("workflow_job", &job_delivery("queued", &json!({})))
        .await;
    hub.work().await;
    hub.deliver("workflow_job", &completed(4)).await;
    hub.work().await;

    let (outcome, _, _, settled, _) = hub.job(700).await;
    assert_eq!(outcome.as_deref(), Some("covered"));
    assert!(!settled);
    // The action's reservation is the action's to settle.
    assert_eq!(hub.reservation(700).await.unwrap().1, None);
}

#[tokio::test]
async fn a_job_whose_run_wasnt_delivered_reads_it_from_github_and_one_seen_only_done_counts_its_minutes()
 {
    let hub = Hub::new().await;
    hub.connect().await;
    hub.budget(1_000).await;

    hub.deliver("workflow_job", &completed(7)).await;
    hub.work().await;

    let (estimate, actual, labels) = hub.reservation(700).await.unwrap();
    assert_eq!((estimate, actual), (7, Some(7)));
    assert_eq!(labels["github.event"], json!("pull_request"));
    assert!(hub.stub.asked().contains(&(
        "GET".to_owned(),
        "/repos/acme/web/actions/runs/7000".to_owned()
    )));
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
