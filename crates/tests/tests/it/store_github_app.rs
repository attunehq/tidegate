//! The GitHub App's rows: connecting an installation, its settings, and disconnecting it, each in
//! the history; what a delivery records of a job or run, merged so deliveries in any order, or
//! twice, leave the same row; the worker's claims, guarded by the lease and the job's version;
//! and the cleaner. The worker's steps against GitHub and the ledger are `server_github_app`'s.

use serde_json::{Value, json};
use sqlx::PgPool;
use tidegate_domain::errors::{ConnectGitHubError, DisconnectGitHubError, SetGitHubSettingsError};
use tidegate_domain::github_app::{Completion, FAILING_TRIES, JobFacts, Outcome, RunFacts, Skip};
use tidegate_domain::ids::EnvironmentId;
use tidegate_domain::model::{
    ApiKey, GitHubAccount, GitHubAccountKind, GitHubConnection, GitHubSettings, UnpricedRunner,
};
use tidegate_domain::num::{GitHubId, Timestamp};
use tidegate_store::github_app::{self as rows, Progress, Recorded};

use crate::store_ledger_fixture::{
    DAY, Org, admin, allowed, decode, hash_of, json_of, member, october, refusal,
};

fn id(value: i64) -> GitHubId {
    GitHubId::try_from(value).unwrap()
}

fn ts(offset: i64) -> Timestamp {
    Timestamp::try_from(october() + offset).unwrap()
}

/// GitHub's organization `acme`.
fn acme() -> GitHubAccount {
    GitHubAccount {
        id: id(70),
        login: "acme".to_owned(),
        kind: GitHubAccountKind::Organization,
    }
}

/// Connects installation 7 of `acme` to the organization, as the admin, with a key named for the
/// test.
async fn connect(org: &Org, request: Value) -> Result<GitHubConnection, ConnectGitHubError> {
    allowed(
        org.tenant()
            .connect_github(
                &admin(),
                &decode(request),
                &acme(),
                &decode(json!("github-key")),
                &hash_of("github-key"),
            )
            .await,
    )
}

async fn connected() -> Org {
    let org = Org::new(october()).await;
    connect(&org, json!({ "installation": 7 })).await.unwrap();
    org
}

/// A job of installation 7's, queued: `name` on `labels`.
fn job(job: i64, name: &str, labels: &[&str]) -> JobFacts {
    JobFacts {
        installation: id(7),
        job: id(job),
        run: id(7000),
        attempt: 1,
        repository: "acme/web".to_owned(),
        public: false,
        workflow_name: "CI".to_owned(),
        name: name.to_owned(),
        branch: Some("main".to_owned()),
        default_branch: Some("main".to_owned()),
        labels: labels.iter().map(|&label| label.to_owned()).collect(),
        completion: None,
    }
}

/// The same job, completed after `minutes` on a runner.
fn completed(mut facts: JobFacts, minutes: i64) -> JobFacts {
    facts.completion = Some(Completion {
        started_at: ts(0),
        completed_at: ts(minutes * 60_000),
        ran: true,
    });
    facts
}

async fn durations(pool: &PgPool, name: &str) -> Option<Vec<i64>> {
    sqlx::query_scalar("SELECT minutes FROM github_durations WHERE job = $1")
        .bind(name)
        .fetch_optional(pool)
        .await
        .unwrap()
}

async fn due_at(pool: &PgPool, job: i64) -> Option<i64> {
    sqlx::query_scalar("SELECT due_at FROM github_jobs WHERE id = $1")
        .bind(job)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn change_tags(org: &Org) -> Vec<String> {
    let page = allowed(org.tenant().history(&admin(), None).await);
    json_of(&page.entries)
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["change"]["_tag"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn connecting_makes_a_spender_key_for_the_installation_and_records_both() {
    let org = Org::new(october()).await;

    let connection = connect(&org, json!({ "installation": 7, "environment": "staging" }))
        .await
        .unwrap();

    assert_eq!(connection.installation, id(7));
    assert_eq!(connection.account, acme());
    assert_eq!(connection.key.as_str(), "github-key");
    assert_eq!(connection.app, None);
    assert_eq!(connection.environment.as_str(), "staging");
    assert_eq!(connection.settings, GitHubSettings::default());
    assert_eq!(connection.uninstalled_at, None);
    let keys = allowed(org.tenant().keys(&admin()).await);
    let key = json_of(&keys)
        .as_array()
        .unwrap()
        .iter()
        .find(|key| key["id"] == json!("github-key"))
        .cloned()
        .unwrap();
    assert_eq!(key["name"], json!("GitHub: acme"));
    assert_eq!(key["role"], json!("spender"));
    assert_eq!(key["environment"], json!("staging"));
    assert_eq!(
        change_tags(&org).await[..2],
        ["GitHubConnected".to_owned(), "KeyCreated".to_owned()]
    );
    let listed = allowed(org.tenant().github_connections(&admin()).await);
    assert_eq!(listed, vec![connection]);
}

#[tokio::test]
async fn an_installation_connects_to_one_organization_and_a_refusal_keeps_no_key() {
    let org = connected().await;
    let before = allowed(org.tenant().keys(&admin()).await).len();

    let again = allowed(
        org.tenant()
            .connect_github(
                &admin(),
                &decode(json!({ "installation": 7 })),
                &acme(),
                &decode(json!("second-key")),
                &hash_of("second-key"),
            )
            .await,
    );

    assert!(
        matches!(again, Err(ConnectGitHubError::InstallationConnected(_))),
        "{again:?}"
    );
    assert_eq!(allowed(org.tenant().keys(&admin()).await).len(), before);
    // Another organization in the same database can't take it either.
    let other = crate::store_ledger_fixture::new_organization(&org.database.pool).await;
    let elsewhere = allowed(
        org.tenants
            .get(other)
            .connect_github(
                &admin(),
                &decode(json!({ "installation": 7 })),
                &acme(),
                &decode(json!("other-key")),
                &hash_of("other-key"),
            )
            .await,
    );
    assert!(
        matches!(elsewhere, Err(ConnectGitHubError::InstallationConnected(_))),
        "{elsewhere:?}"
    );
}

#[tokio::test]
async fn connecting_takes_the_keys_capability_and_an_app_the_organization_has() {
    let org = Org::new(october()).await;
    let refused = refusal(
        org.tenant()
            .connect_github(
                &member(),
                &decode(json!({ "installation": 7 })),
                &acme(),
                &decode(json!("github-key")),
                &hash_of("github-key"),
            )
            .await,
    );
    assert!(refused.is_err(), "{refused:?}");

    let unknown = connect(&org, json!({ "installation": 7, "app": "web" })).await;
    assert!(
        matches!(unknown, Err(ConnectGitHubError::UnknownApp(_))),
        "{unknown:?}"
    );
    assert_eq!(
        allowed(org.tenant().keys(&admin()).await),
        Vec::<ApiKey>::new()
    );
}

#[tokio::test]
async fn settings_change_only_to_meters_the_organization_has_and_record_only_a_change() {
    let org = connected().await;
    let settings: GitHubSettings = decode(json!({
        "estimateMinutes": 20,
        "runnerMeters": { "ubuntu-8core": "ci.big.minutes" },
    }));

    let unknown = allowed(
        org.tenant()
            .set_github_settings(&admin(), id(7), &settings)
            .await,
    );
    assert!(
        matches!(unknown, Err(SetGitHubSettingsError::UnknownMeter(_))),
        "{unknown:?}"
    );

    allowed(
        org.tenant()
            .define_meter(
                &admin(),
                &decode(
                    json!({ "id": "ci.big.minutes", "vendor": "github", "vendorMeter": "big" }),
                ),
            )
            .await,
    )
    .unwrap();
    let set = allowed(
        org.tenant()
            .set_github_settings(&admin(), id(7), &settings)
            .await,
    )
    .unwrap();
    assert_eq!(set, settings);
    allowed(
        org.tenant()
            .set_github_settings(&admin(), id(7), &settings)
            .await,
    )
    .unwrap();
    let page = allowed(org.tenant().history(&admin(), None).await);
    let changes = json_of(&page.entries);
    let changed: Vec<&Value> = changes
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["change"]["_tag"] == json!("GitHubSettingsChanged"))
        .collect();
    assert_eq!(changed.len(), 1, "{changes:#}");
    assert_eq!(
        changed[0]["change"]["before"],
        json_of(&GitHubSettings::default())
    );
    assert_eq!(changed[0]["change"]["after"], json_of(&settings));
    let listed = allowed(org.tenant().github_connections(&admin()).await);
    assert_eq!(listed[0].settings, settings);

    let missing = allowed(
        org.tenant()
            .set_github_settings(&admin(), id(8), &settings)
            .await,
    );
    assert!(
        matches!(
            missing,
            Err(SetGitHubSettingsError::GitHubConnectionNotFound(_))
        ),
        "{missing:?}"
    );
    // Changing them takes define, which a member lacks.
    assert!(
        refusal(
            org.tenant()
                .set_github_settings(&member(), id(7), &settings)
                .await
        )
        .is_err()
    );
}

#[tokio::test]
async fn disconnecting_revokes_the_key_and_revoking_the_key_disconnects() {
    let org = connected().await;
    let pool = &org.database.pool;
    rows::record_job(pool, &job(700, "test", &["ubuntu-latest"]), ts(0))
        .await
        .unwrap();

    allowed(org.tenant().disconnect_github(&admin(), id(7)).await).unwrap();

    assert_eq!(
        allowed(org.tenant().keys(&admin()).await),
        Vec::<ApiKey>::new()
    );
    assert_eq!(
        allowed(org.tenant().github_connections(&admin()).await),
        Vec::<GitHubConnection>::new()
    );
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM github_jobs")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(jobs, 0);
    assert_eq!(
        change_tags(&org).await[..2],
        ["GitHubDisconnected".to_owned(), "KeyRevoked".to_owned()]
    );
    let again = allowed(org.tenant().disconnect_github(&admin(), id(7)).await);
    assert!(
        matches!(
            again,
            Err(DisconnectGitHubError::GitHubConnectionNotFound(_))
        ),
        "{again:?}"
    );

    connect(&org, json!({ "installation": 7 })).await.unwrap();
    allowed(
        org.tenant()
            .revoke_key(&admin(), &decode(json!("github-key")))
            .await,
    )
    .unwrap();
    assert_eq!(
        allowed(org.tenant().github_connections(&admin()).await),
        Vec::<GitHubConnection>::new()
    );
}

#[tokio::test]
async fn a_delivery_of_an_installation_not_connected_records_nothing() {
    let org = Org::new(october()).await;
    let pool = &org.database.pool;

    let recorded = rows::record_job(pool, &job(700, "test", &["ubuntu-latest"]), ts(0))
        .await
        .unwrap();

    assert_eq!(recorded, Recorded::NotConnected);
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM github_jobs")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(jobs, 0);
}

#[tokio::test]
async fn deliveries_in_any_order_or_twice_leave_one_row_and_one_duration() {
    let org = connected().await;
    let pool = &org.database.pool;
    let queued = job(700, "test", &["ubuntu-latest"]);
    let done = completed(queued.clone(), 4);

    assert_eq!(
        rows::record_job(pool, &queued, ts(0)).await.unwrap(),
        Recorded::Due
    );
    assert_eq!(
        rows::record_job(pool, &queued, ts(1)).await.unwrap(),
        Recorded::Unchanged
    );
    assert_eq!(
        rows::record_job(pool, &done, ts(2)).await.unwrap(),
        Recorded::Due
    );
    assert_eq!(
        rows::record_job(pool, &done, ts(3)).await.unwrap(),
        Recorded::Unchanged
    );
    // A late `in_progress` doesn't take the completion back.
    assert_eq!(
        rows::record_job(pool, &queued, ts(4)).await.unwrap(),
        Recorded::Unchanged
    );
    assert_eq!(durations(pool, "test").await, Some(vec![4]));

    // First seen completed: one row, and its duration.
    let late = completed(job(701, "lint", &["ubuntu-latest"]), 2);
    assert_eq!(
        rows::record_job(pool, &late, ts(5)).await.unwrap(),
        Recorded::Due
    );
    assert_eq!(
        rows::record_job(pool, &job(701, "lint", &["ubuntu-latest"]), ts(6))
            .await
            .unwrap(),
        Recorded::Unchanged
    );
    assert_eq!(durations(pool, "lint").await, Some(vec![2]));
}

#[tokio::test]
async fn a_jobs_durations_keep_its_last_ten_runs_newest_first_and_not_one_that_never_ran() {
    let org = connected().await;
    let pool = &org.database.pool;
    for n in 1..=12 {
        let facts = completed(job(700 + n, "test", &["ubuntu-latest"]), n);
        rows::record_job(pool, &facts, ts(n)).await.unwrap();
    }
    let mut never = completed(job(800, "test", &["ubuntu-latest"]), 5);
    never.completion = never.completion.map(|completion| Completion {
        ran: false,
        ..completion
    });
    rows::record_job(pool, &never, ts(13)).await.unwrap();

    assert_eq!(
        durations(pool, "test").await,
        Some(vec![12, 11, 10, 9, 8, 7, 6, 5, 4, 3])
    );
}

#[tokio::test]
async fn a_claim_leases_one_job_and_its_write_leaves_it_due_if_a_delivery_landed_meanwhile() {
    let org = connected().await;
    let pool = &org.database.pool;
    let queued = job(700, "test", &["ubuntu-latest"]);
    rows::record_job(pool, &queued, ts(0)).await.unwrap();

    let claimed = rows::claim(pool, ts(10), "lease-a").await.unwrap().unwrap();
    assert_eq!(claimed.job, id(700));
    assert_eq!(claimed.tenant, org.id);
    assert_eq!(claimed.completion, None);
    assert_eq!(claimed.plan, None);
    // Leased: no other replica takes it.
    assert!(
        rows::claim(pool, ts(11), "lease-b")
            .await
            .unwrap()
            .is_none()
    );

    // It completes while the step runs.
    rows::record_job(pool, &completed(queued, 3), ts(12))
        .await
        .unwrap();
    let progress = Progress {
        outcome: Some((Outcome::Skipped, Some(Skip::Unpriced))),
        ..Progress::default()
    };
    assert!(
        rows::finish(pool, &claimed, &progress, ts(13))
            .await
            .unwrap()
    );
    assert_eq!(due_at(pool, 700).await, Some(ts(13).get()));

    // Claimed again, with nothing new, its write makes it not due.
    let again = rows::claim(pool, ts(14), "lease-c").await.unwrap().unwrap();
    assert_eq!(again.outcome, Some(Outcome::Skipped));
    assert!(again.completion.is_some());
    assert!(
        rows::finish(pool, &again, &Progress::default(), ts(15))
            .await
            .unwrap()
    );
    assert_eq!(due_at(pool, 700).await, None);
    assert!(
        rows::claim(pool, ts(16), "lease-d")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_lease_that_ran_out_is_another_replicas_to_take_and_the_first_write_is_refused() {
    let org = connected().await;
    let pool = &org.database.pool;
    rows::record_job(pool, &job(700, "test", &["ubuntu-latest"]), ts(0))
        .await
        .unwrap();
    let first = rows::claim(pool, ts(0), "lease-a").await.unwrap().unwrap();

    let second = rows::claim(pool, ts(rows::LEASE_MS), "lease-b")
        .await
        .unwrap()
        .unwrap();

    assert!(
        !rows::finish(pool, &first, &Progress::default(), ts(1))
            .await
            .unwrap()
    );
    assert!(!rows::fail(pool, &first, "late", None, ts(1)).await.unwrap());
    assert!(
        rows::finish(pool, &second, &Progress::default(), ts(2))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn a_failed_step_is_due_again_when_it_says_and_counts_as_failed_after_ten_tries_or_given_up()
{
    let org = connected().await;
    let pool = &org.database.pool;
    rows::record_job(pool, &job(700, "test", &["ubuntu-latest"]), ts(0))
        .await
        .unwrap();
    let claimed = rows::claim(pool, ts(0), "lease-a").await.unwrap().unwrap();

    assert!(
        rows::fail(
            pool,
            &claimed,
            "GitHub answered 502",
            Some(ts(5_000)),
            ts(1)
        )
        .await
        .unwrap()
    );
    assert_eq!(due_at(pool, 700).await, Some(ts(5_000).get()));
    assert!(
        rows::claim(pool, ts(4_999), "lease-b")
            .await
            .unwrap()
            .is_none()
    );
    let retried = rows::claim(pool, ts(5_000), "lease-b")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(retried.tries, 1);
    let failed = async || {
        let listed = allowed(org.tenant().github_connections(&admin()).await);
        listed[0].week.failed.get()
    };
    assert_eq!(failed().await, 0);

    // Its tenth, and still due to be tried again.
    sqlx::query("UPDATE github_jobs SET tries = $1 - 1")
        .bind(FAILING_TRIES)
        .execute(pool)
        .await
        .unwrap();
    let message = "GitHub answered 502";
    rows::fail(pool, &retried, message, Some(ts(9_000)), ts(5_001))
        .await
        .unwrap();
    assert_eq!(failed().await, 1);

    let last = rows::claim(pool, ts(9_000), "lease-c")
        .await
        .unwrap()
        .unwrap();
    assert!(
        rows::fail(pool, &last, message, None, ts(9_001))
            .await
            .unwrap()
    );
    assert_eq!(due_at(pool, 700).await, None);
    assert_eq!(failed().await, 1);
}

#[tokio::test]
async fn a_claims_context_is_its_connections_settings_key_run_and_recent_minutes() {
    let org = connected().await;
    let pool = &org.database.pool;
    rows::record_job(
        pool,
        &completed(job(699, "test", &["ubuntu-latest"]), 6),
        ts(0),
    )
    .await
    .unwrap();
    let first = rows::claim(pool, ts(0), "lease-a").await.unwrap().unwrap();
    rows::finish(pool, &first, &Progress::default(), ts(0))
        .await
        .unwrap();
    rows::record_job(pool, &job(700, "test", &["ubuntu-latest"]), ts(1))
        .await
        .unwrap();
    let claimed = rows::claim(pool, ts(1), "lease-b").await.unwrap().unwrap();

    let context = rows::context(pool, &claimed).await.unwrap().unwrap();
    assert_eq!(context.settings, GitHubSettings::default());
    assert_eq!(context.key, hash_of("github-key"));
    assert_eq!(context.app, None);
    assert_eq!(context.environment, EnvironmentId::production());
    assert_eq!(context.run, None);
    assert_eq!(context.recent, vec![6]);

    let run = RunFacts {
        run: id(7000),
        workflow: ".github/workflows/ci.yml".to_owned(),
        event: "push".to_owned(),
        actor: "octocat".to_owned(),
    };
    assert_eq!(
        rows::record_run(pool, id(7), &run, ts(2)).await.unwrap(),
        Recorded::Unchanged
    );
    let context = rows::context(pool, &claimed).await.unwrap().unwrap();
    assert_eq!(context.run, Some(run.clone()));
    assert_eq!(
        rows::record_run(pool, id(8), &run, ts(2)).await.unwrap(),
        Recorded::NotConnected
    );
}

#[tokio::test]
async fn the_page_counts_the_weeks_outcomes_and_lists_unpriced_labels() {
    let org = connected().await;
    let pool = &org.database.pool;
    let outcomes = [
        (700, Outcome::Granted, None),
        (701, Outcome::Granted, None),
        (702, Outcome::Denied, None),
        (703, Outcome::Covered, None),
        (704, Outcome::Skipped, Some(Skip::Unpriced)),
        (705, Outcome::Skipped, Some(Skip::Unpriced)),
        (706, Outcome::Skipped, Some(Skip::SelfHosted)),
    ];
    for (n, outcome, skip) in outcomes {
        let labels: &[&str] = if skip == Some(Skip::Unpriced) {
            &["ubuntu-8core"]
        } else {
            &["ubuntu-latest"]
        };
        rows::record_job(pool, &job(n, "test", labels), ts(0))
            .await
            .unwrap();
        let claimed = rows::claim(pool, ts(0), "lease").await.unwrap().unwrap();
        let progress = Progress {
            outcome: Some((outcome, skip)),
            ..Progress::default()
        };
        rows::finish(pool, &claimed, &progress, ts(0))
            .await
            .unwrap();
    }

    let listed = allowed(org.tenant().github_connections(&admin()).await);

    assert_eq!(
        json_of(&listed[0].week),
        json!({ "granted": 2, "denied": 1, "covered": 1, "skipped": 3, "failed": 0 })
    );
    assert_eq!(
        json_of(&listed[0].unpriced),
        json!([{ "label": "ubuntu-8core", "jobs": 2 }])
    );
    // A week on, they've aged out of the page.
    org.clock.set(october() + 8 * DAY);
    let later = allowed(org.tenant().github_connections(&admin()).await);
    assert_eq!(later[0].week.granted.get(), 0);
    assert_eq!(later[0].unpriced, Vec::<UnpricedRunner>::new());
}

#[tokio::test]
async fn an_uninstallation_is_marked_once() {
    let org = connected().await;
    let pool = &org.database.pool;

    rows::record_uninstalled(pool, id(7), ts(5)).await.unwrap();
    rows::record_uninstalled(pool, id(7), ts(9)).await.unwrap();

    let listed = allowed(org.tenant().github_connections(&admin()).await);
    assert_eq!(listed[0].uninstalled_at, Some(ts(5)));
}

#[tokio::test]
async fn the_cleaner_deletes_what_nothing_needs_after_a_week_and_durations_after_ninety_days() {
    let org = connected().await;
    let pool = &org.database.pool;
    let run = RunFacts {
        run: id(7000),
        workflow: ".github/workflows/ci.yml".to_owned(),
        event: "push".to_owned(),
        actor: "octocat".to_owned(),
    };
    rows::record_run(pool, id(7), &run, ts(0)).await.unwrap();
    rows::record_job(
        pool,
        &completed(job(700, "test", &["ubuntu-latest"]), 3),
        ts(0),
    )
    .await
    .unwrap();
    let claimed = rows::claim(pool, ts(0), "lease").await.unwrap().unwrap();
    rows::finish(pool, &claimed, &Progress::default(), ts(0))
        .await
        .unwrap();
    // Still due a week on: kept.
    rows::record_job(pool, &job(701, "lint", &["ubuntu-latest"]), ts(0))
        .await
        .unwrap();

    let early = rows::clean(pool, ts(rows::KEPT_MS - 1)).await.unwrap();
    assert_eq!(early, rows::Cleaned::default());
    let week = rows::clean(pool, ts(rows::KEPT_MS + 1)).await.unwrap();
    assert_eq!(
        week,
        rows::Cleaned {
            jobs: 1,
            runs: 1,
            durations: 0
        }
    );
    assert_eq!(due_at(pool, 701).await, Some(ts(0).get()));
    let later = rows::clean(pool, ts(rows::DURATIONS_KEPT_MS + 1))
        .await
        .unwrap();
    assert_eq!(later.durations, 1);
    assert_eq!(durations(pool, "test").await, None);
}
