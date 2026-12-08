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
use tidegate_domain::github_app::{
    AppKey, Cancelled, Completion, Delivery, GITHUB_API, GitHubApp, JobForPlan, JobState,
    KeyProblem, Outcome, RunFacts, Skip, Sku, Step, WebhookSecret, app_token, estimate, minutes,
    next_step, owns, read_cancel_status, read_delivery, read_installation, read_owner, read_run,
    reservation, reservation_id, retry_after_ms, runner_meter, signature, signature_matches,
    standard_sku,
};
use tidegate_domain::ids::{MeterId, RunnerLabel};
use tidegate_domain::model::{GitHubAccount, GitHubAccountKind, GitHubSettings, RunnerMeters};
use tidegate_domain::num::{EstimateMinutes, GitHubId, Timestamp};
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
        "repository": { "full_name": "acme/web", "private": true },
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
fn reads_an_installations_account_and_whether_a_membership_is_an_owners() {
    let installation =
        json!({ "id": 7, "account": { "id": 70, "login": "acme", "type": "Organization" } });
    assert_eq!(
        read_installation(installation.to_string().as_bytes()).unwrap(),
        GitHubAccount {
            id: id(70),
            login: "acme".to_owned(),
            kind: GitHubAccountKind::Organization,
        }
    );
    let user = json!({ "id": 8, "account": { "id": 80, "login": "ada", "type": "User" } });
    assert_eq!(
        read_installation(user.to_string().as_bytes()).unwrap().kind,
        GitHubAccountKind::User
    );
    let enterprise =
        json!({ "id": 9, "account": { "id": 90, "login": "e", "type": "Enterprise" } });
    assert!(read_installation(enterprise.to_string().as_bytes()).is_err());

    let membership = |state: &str, role: &str| {
        read_owner(
            json!({ "state": state, "role": role })
                .to_string()
                .as_bytes(),
        )
        .unwrap()
    };
    assert!(membership("active", "admin"));
    assert!(!membership("pending", "admin"));
    assert!(!membership("active", "member"));
}

#[test]
fn an_organization_is_owned_by_its_owners_and_a_persons_account_by_itself() {
    let org = GitHubAccount {
        id: id(70),
        login: "acme".to_owned(),
        kind: GitHubAccountKind::Organization,
    };
    assert!(owns(&org, id(1), true));
    assert!(!owns(&org, id(1), false));
    let own = GitHubAccount {
        id: id(80),
        login: "ada".to_owned(),
        kind: GitHubAccountKind::User,
    };
    assert!(owns(&own, id(80), false));
    assert!(!owns(&own, id(81), true));
}

#[test]
fn maps_each_of_githubs_standard_labels_to_its_sku_and_nothing_else() {
    let sku = |label: &str| standard_sku(label).map(|sku| (sku.name, sku.free_in_public));
    for label in ["ubuntu-latest", "ubuntu-24.04", "ubuntu-22.04"] {
        assert_eq!(sku(label), Some(("actions_linux", true)), "{label}");
    }
    for label in ["ubuntu-24.04-arm", "ubuntu-22.04-arm"] {
        assert_eq!(sku(label), Some(("actions_linux_arm", true)), "{label}");
    }
    assert_eq!(sku("ubuntu-slim"), Some(("actions_linux_slim", true)));
    for label in ["windows-latest", "windows-2025", "windows-2022"] {
        assert_eq!(sku(label), Some(("actions_windows", true)), "{label}");
    }
    assert_eq!(sku("windows-11-arm"), Some(("actions_windows_arm", true)));
    for label in ["macos-latest", "macos-15", "macos-14", "macos-15-intel"] {
        assert_eq!(sku(label), Some(("actions_macos", true)), "{label}");
    }
    for label in ["macos-15-large", "macos-latest-large"] {
        assert_eq!(sku(label), Some(("macos_l", false)), "{label}");
    }
    for label in ["macos-15-xlarge", "macos-latest-xlarge"] {
        assert_eq!(sku(label), Some(("macos_xl", false)), "{label}");
    }
    // A larger runner's chosen name, a self-hosted runner's labels, and near misses.
    for label in [
        "ubuntu-8core",
        "ubuntu-latest-arm",
        "ubuntu-24.04.1",
        "windows-2025.1",
        "macos-15.1",
        "macos-15-huge",
        "self-hosted",
        "linux",
        "x64",
        "Ubuntu-latest",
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

fn state(planned: bool, outcome: Option<Outcome>, completed: bool) -> JobState {
    JobState {
        planned,
        outcome,
        completed,
        cancelled: false,
        settled: false,
    }
}

#[test]
fn the_worker_plans_reserves_then_cancels_a_denial_or_settles_a_grant() {
    assert_eq!(next_step(state(false, None, false)), Step::Plan);
    assert_eq!(next_step(state(false, None, true)), Step::Plan);
    assert_eq!(next_step(state(true, None, false)), Step::Reserve);
    assert_eq!(next_step(state(true, None, true)), Step::Reserve);
    // A grant waits for its job to complete, then settles once.
    assert_eq!(
        next_step(state(true, Some(Outcome::Granted), false)),
        Step::Done
    );
    assert_eq!(
        next_step(state(true, Some(Outcome::Granted), true)),
        Step::Settle
    );
    let settled = JobState {
        settled: true,
        ..state(true, Some(Outcome::Granted), true)
    };
    assert_eq!(next_step(settled), Step::Done);
    // A denial cancels its run once, unless the job has completed.
    assert_eq!(
        next_step(state(true, Some(Outcome::Denied), false)),
        Step::Cancel
    );
    assert_eq!(
        next_step(state(true, Some(Outcome::Denied), true)),
        Step::Done
    );
    let cancelled = JobState {
        cancelled: true,
        ..state(true, Some(Outcome::Denied), false)
    };
    assert_eq!(next_step(cancelled), Step::Done);
    // Covered and skipped jobs are someone else's, or nothing.
    for outcome in [Outcome::Covered, Outcome::Skipped] {
        assert_eq!(next_step(state(true, Some(outcome), true)), Step::Done);
        assert_eq!(next_step(state(false, Some(outcome), false)), Step::Done);
    }
}

#[test]
fn a_failed_step_waits_longer_each_try_and_is_given_up_after_ten() {
    let waits: Vec<Option<i64>> = (1..=10).map(retry_after_ms).collect();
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
            Some(300_000),
            None,
        ]
    );
}

#[test]
fn a_cancellation_is_done_when_github_took_it_or_the_run_was_over() {
    assert_eq!(read_cancel_status(202), Cancelled::Done);
    assert_eq!(read_cancel_status(409), Cancelled::Done);
    assert_eq!(read_cancel_status(429), Cancelled::Retry);
    assert_eq!(read_cancel_status(502), Cancelled::Retry);
    assert_eq!(read_cancel_status(403), Cancelled::Refused);
    assert_eq!(read_cancel_status(404), Cancelled::Refused);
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
