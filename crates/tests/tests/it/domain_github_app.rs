//! The GitHub App's pure half: its webhooks' signatures and what they say, its token, which meter
//! a job's runner counts on, a job's minutes and estimate, its reservation, and the worker's next
//! step. The HTTP half, the rows, and the worker are `server_github_app`'s and
//! `store_github_app`'s.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::rsa::{KeyPair, KeySize};
use aws_lc_rs::signature::{RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use tidegate_domain::credentials::hash_key;
use tidegate_domain::github_app::{
    AppKey, Cancellation, Completion, Delivery, GITHUB_API, GitHubApp, JobForPlan, JobState,
    KeyProblem, MAX_TRIES, Next, Outcome, RunFacts, Skip, Sku, Standing, Step, WebhookSecret,
    app_token, counted_minutes, estimate, minutes, next_step, own_reservation_id, read_delivery,
    read_installation, read_membership, read_run, reservation, reservation_id, retry_after_ms,
    runner_meter, signature, signature_matches, standard_sku,
};
use tidegate_domain::ids::{AppId, EnvironmentId, LabelKey, LabelValue, MeterId, RunnerLabel};
use tidegate_domain::maps::Labels;
use tidegate_domain::model::{
    GitHubAccount, GitHubAccountKind, GitHubSettings, ReserveRequest, RunnerMeters, StoredLine,
    StoredReservation,
};
use tidegate_domain::num::{EstimateMinutes, GitHubId, Quantity, Timestamp};
use url::Url;

/// A throwaway RSA key, made once per test run so no key is committed: the PEM (PKCS #8) and
/// the public key's DER.
pub fn app_key() -> &'static (String, Vec<u8>) {
    static KEY: OnceLock<(String, Vec<u8>)> = OnceLock::new();
    KEY.get_or_init(|| {
        let pair = KeyPair::generate(KeySize::Rsa2048).unwrap();
        let der = pair.as_der().unwrap();
        let body = STANDARD.encode(der.as_ref());
        let lines: Vec<&str> = body
            .as_bytes()
            .chunks(64)
            .map(|chunk| std::str::from_utf8(chunk).unwrap())
            .collect();
        let pem = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            lines.join("\n")
        );
        let public = aws_lc_rs::signature::KeyPair::public_key(&pair)
            .as_ref()
            .to_vec();
        (pem, public)
    })
}

/// The webhook secret the tests' App signs with.
pub const WEBHOOK_SECRET: &str = "the-webhook-secret";

/// An App with the test key and secret, calling GitHub's API at `api`.
pub fn github_app(api: &str) -> GitHubApp {
    GitHubApp {
        id: GitHubId::try_from(1234).unwrap(),
        slug: "tidegate-test".to_owned(),
        key: AppKey::from_pem(&app_key().0).unwrap(),
        webhook_secret: WebhookSecret::new(WEBHOOK_SECRET.to_owned()),
        api: Url::parse(api).unwrap(),
    }
}

fn id(value: i64) -> GitHubId {
    GitHubId::try_from(value).unwrap()
}

fn at(text: &str) -> Timestamp {
    Timestamp::try_from(text.parse::<jiff::Timestamp>().unwrap().as_millisecond()).unwrap()
}

fn meter(text: &str) -> MeterId {
    MeterId::parse(text).unwrap()
}

fn labels(labels: &[&str]) -> Vec<String> {
    labels.iter().map(|&label| label.to_owned()).collect()
}

/// A `workflow_job` delivery's body, as GitHub sends it, with `action` and the job's fields
/// over the defaults.
pub fn job_delivery(action: &str, job: &Value) -> Value {
    let mut workflow_job = json!({
        "id": 700,
        "run_id": 7000,
        "run_attempt": 1,
        "name": "test (ubuntu, 22)",
        "workflow_name": "CI",
        "head_branch": "main",
        "labels": ["ubuntu-latest"],
        "runner_id": null,
        "started_at": "2026-12-01T10:00:00Z",
        "completed_at": null,
    });
    for (key, value) in job.as_object().unwrap() {
        workflow_job[key] = value.clone();
    }
    json!({
        "action": action,
        "installation": { "id": 7 },
        "repository": { "full_name": "acme/web", "private": true, "default_branch": "main" },
        "workflow_job": workflow_job,
    })
}

#[test]
fn a_signature_matches_only_the_body_and_secret_it_was_made_with() {
    let secret = WebhookSecret::new("s3cret".to_owned());
    let body = br#"{"zen":"Keep it logically awesome."}"#;
    let header = signature(&secret, body);

    assert!(header.starts_with("sha256="));
    assert_eq!(header.len(), "sha256=".len() + 64);
    assert!(signature_matches(&secret, body, Some(&header)));
    assert!(signature_matches(
        &secret,
        body,
        Some(&header.to_uppercase().replace("SHA256=", "sha256="))
    ));
    // Another body, another secret, no header, another scheme, or not hex: no match.
    assert!(!signature_matches(&secret, b"{}", Some(&header)));
    let other = WebhookSecret::new("other".to_owned());
    assert!(!signature_matches(&other, body, Some(&header)));
    assert!(!signature_matches(&secret, body, None));
    assert!(!signature_matches(
        &secret,
        body,
        Some(&header.replace("sha256=", "sha1="))
    ));
    assert!(!signature_matches(&secret, body, Some("sha256=zz")));
    assert!(!signature_matches(&secret, body, Some("sha256=abc")));
}

#[test]
fn the_apps_token_names_it_and_is_signed_with_its_key() {
    let app = github_app(GITHUB_API);
    let now = at("2026-12-01T10:00:00Z");

    let token = app_token(&app, now).unwrap();

    let parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 3);
    let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
    assert_eq!(header, json!({ "alg": "RS256", "typ": "JWT" }));
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
    let seconds = now.get() / 1000;
    // Issued a minute early, for a clock behind GitHub's, and good for nine minutes after now,
    // inside GitHub's ten.
    assert_eq!(
        claims,
        json!({ "iat": seconds - 60, "exp": seconds + 540, "iss": "1234" })
    );
    let signed = format!("{}.{}", parts[0], parts[1]);
    let signature = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
    UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, &app_key().1)
        .verify(signed.as_bytes(), &signature)
        .unwrap();
}

#[test]
fn reads_a_private_key_as_github_issues_it_or_flattened_to_one_line() {
    let pem = &app_key().0;
    assert!(AppKey::from_pem(pem).is_ok());
    // A secret store that flattens the file writes each line break as `\n`.
    assert!(AppKey::from_pem(&pem.replace('\n', "\\n")).is_ok());
    assert_eq!(
        AppKey::from_pem("not a key").err(),
        Some(KeyProblem::NotPem)
    );
    assert_eq!(
        AppKey::from_pem("-----BEGIN RSA PRIVATE KEY-----\n!!!\n-----END RSA PRIVATE KEY-----")
            .err(),
        Some(KeyProblem::NotPem)
    );
    assert_eq!(
        AppKey::from_pem("-----BEGIN EC PRIVATE KEY-----\nAAAA\n-----END EC PRIVATE KEY-----")
            .err(),
        Some(KeyProblem::NotRsa)
    );
    assert_eq!(
        AppKey::from_pem("-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----").err(),
        Some(KeyProblem::NotRsa)
    );
}

#[test]
fn a_queued_job_says_what_it_is_but_not_when_it_started() {
    let body = job_delivery("queued", &json!({}));

    let read = read_delivery("workflow_job", body.to_string().as_bytes()).unwrap();

    let Delivery::Job(job) = read else {
        panic!("{read:?}")
    };
    assert_eq!(job.installation, id(7));
    assert_eq!(job.job, id(700));
    assert_eq!(job.run, id(7000));
    assert_eq!(job.attempt, 1);
    assert_eq!(job.repository, "acme/web");
    assert!(!job.public);
    assert_eq!(job.workflow_name, "CI");
    assert_eq!(job.name, "test (ubuntu, 22)");
    assert_eq!(job.branch.as_deref(), Some("main"));
    assert_eq!(job.default_branch.as_deref(), Some("main"));
    assert_eq!(job.labels, labels(&["ubuntu-latest"]));
    // A queued job's `started_at` is when it was queued, which GitHub doesn't bill from.
    assert_eq!(job.completion, None);
}

#[test]
fn a_completed_job_says_when_its_runner_started_and_finished_it() {
    let body = job_delivery(
        "completed",
        &json!({
            "runner_id": 12,
            "started_at": "2026-12-01T10:00:30Z",
            "completed_at": "2026-12-01T10:04:31Z",
            "head_branch": "",
        }),
    );

    let Delivery::Job(job) = read_delivery("workflow_job", body.to_string().as_bytes()).unwrap()
    else {
        panic!("not a job")
    };

    assert_eq!(
        job.completion,
        Some(Completion {
            started_at: at("2026-12-01T10:00:30Z"),
            completed_at: at("2026-12-01T10:04:31Z"),
            ran: true,
        })
    );
    // An empty branch is none.
    assert_eq!(job.branch, None);

    // Cancelled before a runner took it: completed, and never ran.
    let body = job_delivery(
        "completed",
        &json!({ "runner_id": 0, "completed_at": "2026-12-01T10:01:00Z" }),
    );
    let Delivery::Job(job) = read_delivery("workflow_job", body.to_string().as_bytes()).unwrap()
    else {
        panic!("not a job")
    };
    assert!(!job.completion.unwrap().ran);
}

#[test]
fn reads_a_run_an_uninstallation_and_a_ping_and_ignores_the_rest() {
    let run = json!({
        "action": "requested",
        "installation": { "id": 7 },
        "workflow_run": {
            "id": 7000,
            "path": ".github/workflows/ci.yml@refs/heads/main",
            "event": "pull_request",
            "actor": { "login": "octocat" },
        },
    });
    assert_eq!(
        read_delivery("workflow_run", run.to_string().as_bytes()).unwrap(),
        Delivery::Run {
            installation: id(7),
            facts: RunFacts {
                run: id(7000),
                workflow: ".github/workflows/ci.yml".to_owned(),
                event: "pull_request".to_owned(),
                actor: "octocat".to_owned(),
            },
        }
    );
    // The API's answer for a run is the run itself, without the event's wrapper.
    assert_eq!(
        read_run(run["workflow_run"].to_string().as_bytes()).unwrap(),
        RunFacts {
            run: id(7000),
            workflow: ".github/workflows/ci.yml".to_owned(),
            event: "pull_request".to_owned(),
            actor: "octocat".to_owned(),
        }
    );
    let deleted = json!({ "action": "deleted", "installation": { "id": 7 } });
    assert_eq!(
        read_delivery("installation", deleted.to_string().as_bytes()).unwrap(),
        Delivery::Uninstalled(id(7))
    );
    let created = json!({ "action": "created", "installation": { "id": 7 } });
    assert_eq!(
        read_delivery("installation", created.to_string().as_bytes()).unwrap(),
        Delivery::Other
    );
    assert_eq!(read_delivery("ping", b"{}").unwrap(), Delivery::Ping);
    assert_eq!(read_delivery("push", b"{}").unwrap(), Delivery::Other);
    // A job that didn't come through an installation isn't the App's.
    let mut job = job_delivery("queued", &json!({}));
    job.as_object_mut().unwrap().remove("installation");
    assert_eq!(
        read_delivery("workflow_job", job.to_string().as_bytes()).unwrap(),
        Delivery::Other
    );
    // A body that isn't its event is unreadable.
    assert!(read_delivery("workflow_job", b"{}").is_err());
    assert!(read_delivery("workflow_job", b"not json").is_err());
}

#[test]
fn reads_an_installations_account_and_where_a_membership_puts_a_person() {
    let installation =
        json!({ "id": 7, "account": { "id": 70, "login": "acme", "type": "Organization" } });
    assert_eq!(
        read_installation(installation.to_string().as_bytes()).unwrap(),
        Some(GitHubAccount {
            id: id(70),
            login: "acme".to_owned(),
            kind: GitHubAccountKind::Organization,
        })
    );
    let user = json!({ "id": 8, "account": { "id": 80, "login": "ada", "type": "User" } });
    assert_eq!(
        read_installation(user.to_string().as_bytes())
            .unwrap()
            .map(|account| account.kind),
        Some(GitHubAccountKind::User)
    );
    // One no one can connect: suspended, or on an enterprise, whose account has no login or type.
    let mut suspended = installation;
    suspended["suspended_at"] = json!("2026-12-01T10:00:00Z");
    let enterprise = json!({ "id": 9, "account": { "id": 90, "slug": "e", "name": "E" } });
    for closed in [suspended, enterprise] {
        assert_eq!(
            read_installation(closed.to_string().as_bytes()).unwrap(),
            None,
            "{closed}"
        );
    }

    let membership = |state: &str, role: &str| {
        read_membership(
            json!({ "state": state, "role": role })
                .to_string()
                .as_bytes(),
        )
        .unwrap()
    };
    assert_eq!(membership("active", "admin"), Standing::Owner);
    assert_eq!(membership("active", "member"), Standing::Member);
    // Invited, and not yet a member.
    assert_eq!(membership("pending", "admin"), Standing::Stranger);
    assert_eq!(membership("pending", "member"), Standing::Stranger);
}

#[test]
fn maps_each_of_githubs_standard_labels_to_its_sku_and_nothing_else() {
    let sku = |label: &str| standard_sku(label).map(|sku| (sku.name, sku.free_in_public));
    for label in [
        "ubuntu-latest",
        "ubuntu-24.04",
        "ubuntu-22.04",
        "Ubuntu-Latest",
    ] {
        assert_eq!(sku(label), Some(("actions_linux", true)), "{label}");
    }
    for label in ["ubuntu-24.04-arm", "ubuntu-22.04-arm"] {
        assert_eq!(sku(label), Some(("actions_linux_arm", true)), "{label}");
    }
    assert_eq!(sku("ubuntu-slim"), Some(("actions_linux_slim", true)));
    for label in [
        "windows-latest",
        "windows-2025",
        "windows-2022",
        "windows-2025-vs2026",
    ] {
        assert_eq!(sku(label), Some(("actions_windows", true)), "{label}");
    }
    for label in ["windows-11-arm", "windows-11-vs2026-arm", "WINDOWS-11-ARM"] {
        assert_eq!(sku(label), Some(("actions_windows_arm", true)), "{label}");
    }
    for label in [
        "macos-latest",
        "macos-15",
        "macos-14",
        "macos-15-intel",
        "xcode-27",
    ] {
        assert_eq!(sku(label), Some(("actions_macos", true)), "{label}");
    }
    for label in ["macos-15-large", "macos-latest-large"] {
        assert_eq!(sku(label), Some(("macos_l", false)), "{label}");
    }
    for label in ["macos-15-xlarge", "macos-latest-xlarge", "xcode-27-xlarge"] {
        assert_eq!(sku(label), Some(("macos_xl", false)), "{label}");
    }
    // A larger runner's chosen name, a self-hosted runner's labels, and near misses.
    for label in [
        "ubuntu-8core",
        "ubuntu-latest-arm",
        "ubuntu-24.04.1",
        "windows-2025.1",
        "windows-2025-vsbig",
        "windows-2025-8core",
        "macos-15.1",
        "macos-15-huge",
        "self-hosted",
        "linux",
        "x64",
        "",
    ] {
        assert_eq!(sku(label), None, "{label}");
    }
    assert_eq!(
        Sku {
            name: "actions_linux_arm",
            free_in_public: true
        }
        .meter(),
        Some(meter("github.actions-linux-arm.minutes"))
    );
}

fn settings(meters: &[(&str, &str)], count_free_minutes: bool) -> GitHubSettings {
    GitHubSettings {
        estimate_minutes: EstimateMinutes::DEFAULT,
        count_free_minutes,
        runner_meters: RunnerMeters::new(
            meters
                .iter()
                .map(|&(label, id)| (RunnerLabel::parse(label).unwrap(), meter(id)))
                .collect::<BTreeMap<_, _>>(),
        )
        .unwrap(),
    }
}

#[test]
fn a_jobs_meter_is_the_connections_for_its_label_then_its_standard_skus() {
    let none = settings(&[], false);
    let linux = meter("github.actions-linux.minutes");

    assert_eq!(
        runner_meter(&labels(&["ubuntu-latest"]), false, &none),
        Ok(linux.clone())
    );
    // Free in a public repository, unless the connection counts those minutes.
    assert_eq!(
        runner_meter(&labels(&["ubuntu-latest"]), true, &none),
        Err(Skip::Free)
    );
    assert_eq!(
        runner_meter(&labels(&["ubuntu-latest"]), true, &settings(&[], true)),
        Ok(linux)
    );
    // A larger runner is billed in a public repository too.
    assert_eq!(
        runner_meter(&labels(&["macos-15-xlarge"]), true, &none),
        Ok(meter("github.macos-xl.minutes"))
    );
    // Self-hosted is skipped, unless the connection names a meter for it.
    let self_hosted = labels(&["self-hosted", "linux", "ubuntu-latest"]);
    assert_eq!(
        runner_meter(&self_hosted, false, &none),
        Err(Skip::SelfHosted)
    );
    assert_eq!(
        runner_meter(
            &self_hosted,
            false,
            &settings(&[("self-hosted", "ci.self-hosted.minutes")], false)
        ),
        Ok(meter("ci.self-hosted.minutes"))
    );
    // A larger runner's name is unpriced until the connection names its meter, which wins over
    // a standard label beside it.
    assert_eq!(
        runner_meter(&labels(&["ubuntu-8core"]), false, &none),
        Err(Skip::Unpriced)
    );
    let named = settings(
        &[("ubuntu-8core", "github.actions-linux-8-core.minutes")],
        false,
    );
    assert_eq!(
        runner_meter(&labels(&["ubuntu-latest", "ubuntu-8core"]), true, &named),
        Ok(meter("github.actions-linux-8-core.minutes"))
    );
    // GitHub's labels ignore case, and its deliveries give a label as the workflow wrote it.
    assert_eq!(
        runner_meter(&labels(&["Ubuntu-8Core"]), false, &named),
        Ok(meter("github.actions-linux-8-core.minutes"))
    );
    assert_eq!(
        runner_meter(&labels(&["Self-Hosted", "ubuntu-latest"]), false, &named),
        Err(Skip::SelfHosted)
    );
}

#[test]
fn a_jobs_minutes_round_up_and_count_at_least_one_if_it_ran() {
    let ran = |seconds: i64| {
        minutes(Completion {
            started_at: Timestamp::try_from(1_000_000).unwrap(),
            completed_at: Timestamp::try_from(1_000_000 + seconds * 1000).unwrap(),
            ran: true,
        })
    };
    assert_eq!(ran(0), 1);
    assert_eq!(ran(1), 1);
    assert_eq!(ran(60), 1);
    assert_eq!(ran(61), 2);
    assert_eq!(ran(3600), 60);
    assert_eq!(
        minutes(Completion {
            started_at: Timestamp::try_from(1_000_000).unwrap(),
            completed_at: Timestamp::try_from(2_000_000).unwrap(),
            ran: false,
        }),
        0
    );
    // A clock that ran backwards is no time, and still a minute.
    assert_eq!(ran(-5), 1);
}

#[test]
fn a_jobs_estimate_is_the_90th_percentile_of_its_recent_runs_or_the_default() {
    let fallback = EstimateMinutes::new(10).unwrap();
    assert_eq!(estimate(&[], fallback), 10);
    assert_eq!(estimate(&[4], fallback), 4);
    assert_eq!(estimate(&[4, 9, 2], fallback), 9);
    // Of ten, the second longest: one run that hung to its timeout doesn't set the estimate.
    assert_eq!(estimate(&[3, 3, 4, 3, 360, 5, 3, 4, 3, 3], fallback), 5);
    // Only the last ten count, newest first.
    assert_eq!(
        estimate(&[1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 500, 500], fallback),
        1
    );
}

fn run() -> RunFacts {
    RunFacts {
        run: id(7000),
        workflow: ".github/workflows/ci.yml".to_owned(),
        event: "push".to_owned(),
        actor: "octocat".to_owned(),
    }
}

#[test]
fn a_jobs_reservation_is_the_one_the_action_makes() {
    let job = JobForPlan {
        job: id(700),
        repository: "acme/web",
        name: "test (ubuntu, 22)",
        branch: Some("main"),
    };

    let request = reservation(&job, &run(), meter("github.actions-linux.minutes"), 7).unwrap();

    assert_eq!(
        serde_json::to_value(&request).unwrap(),
        json!({
            "id": "github-actions:700",
            "quantities": { "github.actions-linux.minutes": 7 },
            "labels": {
                "github.repository": "acme/web",
                "github.workflow": ".github/workflows/ci.yml",
                "github.job": "test (ubuntu, 22)",
                "github.actor": "octocat",
                "github.event": "push",
                "github.branch": "main",
            },
        })
    );
    assert_eq!(reservation_id(id(700)), Some(request.id));
}

#[test]
fn a_reservation_leaves_out_a_missing_branch_and_cuts_long_values() {
    let long = "x".repeat(300);
    let job = JobForPlan {
        job: id(700),
        repository: "acme/web",
        name: &long,
        branch: None,
    };
    let mut facts = run();
    facts.actor = String::new();

    let request = reservation(&job, &facts, meter("github.actions-linux.minutes"), 1).unwrap();

    let labels = serde_json::to_value(&request).unwrap()["labels"].clone();
    assert_eq!(labels["github.job"], json!("x".repeat(256)));
    assert!(labels.get("github.branch").is_none());
    assert!(labels.get("github.actor").is_none());
}

/// The connection's app and environment in these tests.
fn production() -> EnvironmentId {
    EnvironmentId::production()
}

/// A plan for job 700, of 10 Linux minutes.
fn planned() -> ReserveRequest {
    let job = JobForPlan {
        job: id(700),
        repository: "acme/web",
        name: "test",
        branch: Some("main"),
    };
    reservation(&job, &run(), meter("github.actions-linux.minutes"), 10).unwrap()
}

/// `plan` as the ledger holds it, at `estimate`, settled at `actual`.
fn held(plan: &ReserveRequest, estimate: u64, actual: Option<u64>) -> StoredReservation {
    StoredReservation {
        app: None,
        environment: production(),
        labels: plan.labels.clone(),
        reserved_at: at("2026-12-01T10:00:00Z"),
        settled_at: actual.map(|_| at("2026-12-01T10:05:00Z")),
        lines: vec![StoredLine {
            meter: meter("github.actions-linux.minutes"),
            estimate: Quantity::new(estimate).unwrap(),
            actual: actual.map(|minutes| Quantity::new(minutes).unwrap()),
        }],
    }
}

#[test]
fn a_reservation_counts_toward_a_job_only_where_the_jobs_own_would() {
    let plan = planned();
    let counted =
        |held: &StoredReservation| counted_minutes(&plan, Some("main"), None, &production(), held);

    // Its estimate, or what it settled at.
    assert_eq!(counted(&held(&plan, 30, None)), Some(30));
    assert_eq!(counted(&held(&plan, 30, Some(4))), Some(4));
    assert_eq!(counted(&held(&plan, 30, Some(0))), Some(0));

    // The action adds labels of its workflow's own.
    let mut labels = plan.labels.as_map().clone();
    labels.insert(LabelKey::parse("team").unwrap(), value("infra"));
    let added = StoredReservation {
        labels: Labels::new(labels.clone()).unwrap(),
        ..held(&plan, 30, None)
    };
    assert_eq!(counted(&added), Some(30));

    // Another person's, another job's, or no one's: other budgets count it.
    labels.insert(
        LabelKey::parse("github.actor").unwrap(),
        value("someone-else"),
    );
    let relabelled = StoredReservation {
        labels: Labels::new(labels).unwrap(),
        ..held(&plan, 30, None)
    };
    assert_eq!(counted(&relabelled), None);
    let unlabelled = StoredReservation {
        labels: Labels::new(BTreeMap::new()).unwrap(),
        ..held(&plan, 30, None)
    };
    assert_eq!(counted(&unlabelled), None);

    // Another app, environment, or meter, or another meter beside the job's.
    let app = StoredReservation {
        app: Some(AppId::parse("web").unwrap()),
        ..held(&plan, 30, None)
    };
    assert_eq!(counted(&app), None);
    let staging = StoredReservation {
        environment: EnvironmentId::parse("staging").unwrap(),
        ..held(&plan, 30, None)
    };
    assert_eq!(counted(&staging), None);
    let mut windows = held(&plan, 30, None);
    windows.lines[0].meter = meter("github.actions-windows.minutes");
    assert_eq!(counted(&windows), None);
    let mut both = held(&plan, 30, None);
    both.lines.extend(windows.lines);
    assert_eq!(counted(&both), None);
}

#[test]
fn a_reservations_branch_is_the_jobs_or_the_ref_the_action_sees_for_its_event() {
    let counts = |event: &str, held_branch: Option<&str>| {
        let job = JobForPlan {
            job: id(700),
            repository: "acme/web",
            name: "test",
            branch: Some("feature"),
        };
        let mut facts = run();
        event.clone_into(&mut facts.event);
        let plan = reservation(&job, &facts, meter("github.actions-linux.minutes"), 10).unwrap();
        let mut labels = plan.labels.as_map().clone();
        labels.remove("github.branch");
        if let Some(branch) = held_branch {
            labels.insert(LabelKey::parse("github.branch").unwrap(), value(branch));
        }
        let held = StoredReservation {
            labels: Labels::new(labels).unwrap(),
            ..held(&plan, 30, None)
        };
        counted_minutes(&plan, Some("main"), None, &production(), &held).is_some()
    };
    let refs = [
        Some("feature"),
        Some("12/merge"),
        Some("main"),
        Some("other"),
        Some("x/merge"),
        Some("/merge"),
        None,
    ];
    let accepted = |event: &str| -> Vec<Option<&str>> {
        refs.into_iter()
            .filter(|&branch| counts(event, branch))
            .collect()
    };

    for event in [
        "push",
        "pull_request",
        "pull_request_target",
        "workflow_run",
    ] {
        assert_eq!(accepted(event), [Some("feature")], "{event}");
    }
    // A review runs on the pull request's merge ref, or, once merged, on the branch it went into.
    for event in ["pull_request_review", "pull_request_review_comment"] {
        assert_eq!(
            accepted(event),
            [Some("feature"), Some("12/merge"), Some("main")],
            "{event}"
        );
    }
    // A deployment of a commit has no ref.
    for event in ["deployment", "deployment_status"] {
        assert_eq!(accepted(event), [Some("feature"), None], "{event}");
    }
}

fn value(text: &str) -> LabelValue {
    LabelValue::parse(text).unwrap()
}

#[test]
fn the_apps_own_id_is_the_same_for_each_try_and_differs_by_job_and_key() {
    let (key, other) = (hash_key("one"), hash_key("two"));
    let own = own_reservation_id(id(700), &key).unwrap();

    assert_eq!(own_reservation_id(id(700), &key), Some(own.clone()));
    assert_ne!(own_reservation_id(id(701), &key), Some(own.clone()));
    assert_ne!(own_reservation_id(id(700), &other), Some(own.clone()));
    assert!(own.as_str().starts_with("github-actions:700:"));
    assert!(!own.as_str().contains(key.as_str()));
    // The longest job id GitHub could give still makes one.
    assert!(own_reservation_id(id(9_007_199_254_740_991), &key).is_some());
}

#[test]
fn reads_text_that_isnt_unicode_or_postgres_cant_hold_and_cuts_names() {
    let named = |name: &str| {
        let body = job_delivery(
            "queued",
            &json!({ "name": "NAME", "workflow_name": "NAME" }),
        )
        .to_string()
        .replace("NAME", name);
        match read_delivery("workflow_job", body.as_bytes()).unwrap() {
            Delivery::Job(facts) => (facts.name, facts.workflow_name),
            other @ (Delivery::Run { .. }
            | Delivery::Uninstalled(_)
            | Delivery::Ping
            | Delivery::Other) => panic!("{other:?}"),
        }
    };
    let both = |name: &str| (name.to_owned(), name.to_owned());

    assert_eq!(named(r"t\u00e9st"), both("t\u{e9}st"));
    assert_eq!(named(r"a\u0000b"), both("a\u{fffd}b"));
    let (halved, _) = named(r"a\ud800b");
    assert!(
        halved.starts_with('a') && halved.ends_with('b'),
        "{halved:?}"
    );
    assert!(halved.contains('\u{fffd}'), "{halved:?}");
    assert_eq!(named(&"\u{e9}".repeat(300)), both(&"\u{e9}".repeat(256)));
}

#[test]
fn a_workflows_path_loses_its_ref_and_keeps_an_at_of_its_own() {
    let workflow = |path: &str| {
        let body = json!({ "id": 7000, "path": path, "event": "push" });
        read_run(body.to_string().as_bytes()).unwrap().workflow
    };
    assert_eq!(
        workflow(".github/workflows/ci.yml"),
        ".github/workflows/ci.yml"
    );
    assert_eq!(
        workflow(".github/workflows/ci.yml@refs/tags/v1@x"),
        ".github/workflows/ci.yml"
    );
    assert_eq!(
        workflow(".github/workflows/a@b.yaml@refs/heads/main"),
        ".github/workflows/a@b.yaml"
    );
    assert_eq!(
        workflow(".github/workflows/a@b.yaml"),
        ".github/workflows/a@b.yaml"
    );
}

fn state(planned: bool, outcome: Option<Outcome>, completed: bool) -> JobState {
    JobState {
        planned,
        outcome,
        completed,
        cancelled_at: None,
        force_cancelled: false,
        settled: false,
    }
}

#[test]
fn the_worker_plans_and_reserves_a_job_then_counts_it_once_done_whatever_came_of_it() {
    let now = at("2026-12-01T10:00:00Z");
    let next = |state| next_step(state, now);
    assert_eq!(next(state(false, None, false)), Next::Now(Step::Plan));
    assert_eq!(next(state(false, None, true)), Next::Now(Step::Plan));
    assert_eq!(next(state(true, None, false)), Next::Now(Step::Reserve));
    // Done before it was reserved: no budget can stop it, so it is only counted.
    assert_eq!(next(state(true, None, true)), Next::Now(Step::Count));

    for outcome in [Outcome::Granted, Outcome::Covered] {
        assert_eq!(next(state(true, Some(outcome), false)), Next::Nothing);
    }
    for outcome in [Outcome::Granted, Outcome::Covered, Outcome::Denied] {
        let done = state(true, Some(outcome), true);
        assert_eq!(next(done), Next::Now(Step::Count), "{outcome:?}");
        let counted = JobState {
            settled: true,
            ..done
        };
        assert_eq!(next(counted), Next::Nothing, "{outcome:?}");
    }
    for completed in [false, true] {
        assert_eq!(
            next(state(false, Some(Outcome::Skipped), completed)),
            Next::Nothing
        );
    }
}

#[test]
fn a_denied_jobs_run_is_cancelled_then_by_force_five_minutes_later() {
    let now = at("2026-12-01T10:00:00Z");
    let denied = state(true, Some(Outcome::Denied), false);
    assert_eq!(next_step(denied, now), Next::Now(Step::Cancel));

    let cancelled = JobState {
        cancelled_at: Some(now),
        ..denied
    };
    let over = at("2026-12-01T10:05:00Z");
    assert_eq!(next_step(cancelled, now), Next::At(over));
    assert_eq!(
        next_step(cancelled, at("2026-12-01T10:04:59Z")),
        Next::At(over)
    );
    assert_eq!(next_step(cancelled, over), Next::Now(Step::ForceCancel));
    let forced = JobState {
        force_cancelled: true,
        ..cancelled
    };
    assert_eq!(next_step(forced, over), Next::Nothing);
    // Once it is over, its minutes are all there is left to do.
    let done = JobState {
        completed: true,
        ..cancelled
    };
    assert_eq!(next_step(done, over), Next::Now(Step::Count));
}

#[test]
fn a_failed_step_waits_longer_each_try_and_is_given_up_after_six_hours() {
    let waits: Vec<Option<i64>> = (1..=8).map(retry_after_ms).collect();
    assert_eq!(
        waits,
        [
            Some(5_000),
            Some(10_000),
            Some(20_000),
            Some(40_000),
            Some(80_000),
            Some(160_000),
            Some(300_000),
            Some(300_000),
        ]
    );
    assert_eq!(retry_after_ms(MAX_TRIES), None);
    // As long as a job runs on GitHub's runners.
    let all: i64 = (1..MAX_TRIES).filter_map(retry_after_ms).sum();
    assert!(all >= 6 * 60 * 60 * 1000, "{all}");
}

#[test]
fn a_cancellation_is_taken_when_github_accepts_it_or_leaves_the_rest_to_the_forced_one() {
    for how in [Cancellation::Plain, Cancellation::Forced] {
        assert!(how.taken(202), "{how:?}");
        // GitHub's rate limits answer 403 as well as 429.
        for status in [403, 404, 422, 429, 502] {
            assert!(!how.taken(status), "{how:?} {status}");
        }
    }
    // GitHub couldn't cancel the run as it stood.
    assert!(Cancellation::Plain.taken(409));
    assert!(!Cancellation::Forced.taken(409));
}

#[test]
fn outcomes_read_back_as_they_are_written() {
    for outcome in [
        Outcome::Granted,
        Outcome::Denied,
        Outcome::Covered,
        Outcome::Skipped,
    ] {
        assert_eq!(Outcome::parse(outcome.as_str()), Some(outcome));
    }
    assert_eq!(Outcome::parse("pending"), None);
}

#[test]
fn settings_default_what_a_request_leaves_out_and_refuse_anything_else() {
    let read = |value: Value| serde_json::from_value::<GitHubSettings>(value);
    assert_eq!(read(json!({})).unwrap(), GitHubSettings::default());
    assert_eq!(GitHubSettings::default().estimate_minutes.get(), 10);
    let set = read(json!({
        "estimateMinutes": 30,
        "countFreeMinutes": true,
        "runnerMeters": { "ubuntu-8core": "github.actions-linux-8-core.minutes" },
    }))
    .unwrap();
    assert_eq!(set.estimate_minutes.get(), 30);
    assert!(set.count_free_minutes);
    assert_eq!(
        set.runner_meters.get("ubuntu-8core"),
        Some(&meter("github.actions-linux-8-core.minutes"))
    );
    assert!(read(json!({ "estimateMinutes": 0 })).is_err());
    assert!(read(json!({ "estimateMinutes": 4321 })).is_err());
    assert!(read(json!({ "runnerMeters": { "has space": "m" } })).is_err());
    assert!(read(json!({ "other": true })).is_err());
    assert!(read(json!([])).is_err());
    let many: serde_json::Map<String, Value> = (0..101)
        .map(|n| (format!("label-{n}"), json!("github.x.minutes")))
        .collect();
    assert!(read(json!({ "runnerMeters": many })).is_err());
}
