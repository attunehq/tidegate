//! Ending: purging an organization, and erasing a person (DESIGN.md, "Ending"). Each purge test
//! fills an organization with a row in every table that has a `tenant_id`, beside another
//! organization of the same people in the same database, so a table the purge forgets, or a row
//! of the other organization it touches, fails here. A test that needs a race to run one way
//! every time holds a row the other call must take, waits until Postgres shows that call waiting
//! on it, acts, then lets it go.

use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgPool, Postgres, Transaction};
use tidegate_domain::access::{CapabilitySet, Delegable, Grant, Read, Refused, SignedIn};
use tidegate_domain::credentials::new_organization_id;
use tidegate_domain::ending::{ERASED_NAME, PURGED_ORGANIZATION_NAME, erased_email};
use tidegate_domain::errors::ReserveError;
use tidegate_domain::github_app::{Completion, JobFacts, RunFacts};
use tidegate_domain::ids::{
    ActorLabel, Email, Kind, OrganizationName, PersonId, Summary, TenantId,
};
use tidegate_domain::model::{
    Actor, DeploymentEntry, GitHubAccount, GitHubAccountKind, Keep, KeyRole, Member, PersonRole,
    SignInProvider, Through,
};
use tidegate_domain::num::{GitHubId, KeepDays, Quantity, Timestamp};
use tidegate_domain::policy::{Closed, ProviderAccount};
use tidegate_domain::site::Origin;
use tidegate_store::accounts::{
    Accounts, AccountsError, CodeRequest, GrantRequest, Link, SignIn, create_organization,
    find_or_make_person,
};
use tidegate_store::ending::{self, Erasure, OrganizationPurge};
use tidegate_store::github_app;
use tidegate_store::ledger::{BudgetsPurged, Deliveries, check_alerts};
use tidegate_store::organizations;
use tidegate_store::pool::{self, DatabaseConfig};
use tidegate_store::retention;
use tidegate_store::tenants::{Called, Tenants};
use tokio::task::JoinSet;

use crate::store_ledger_fixture::{
    DAY, HOUR, admin, admin_id, allowed, create_key, decode, hash_of, hold_spend, new_member,
    new_organization, october, refusal, wait_for_a_lock_wait, wait_for_lock_waits,
};
use crate::store_reconcile::{Books, next_turn};

/// Carol, whom the admin adds, makes an admin, and removes, so the history records her email in
/// each kind of change that records one.
const CAROL: &str = "carol@example.test";

fn now() -> Timestamp {
    Timestamp::try_from(october() + 20 * DAY).unwrap()
}

fn email(email: &str) -> Email {
    Email::parse(email).unwrap()
}

fn google(subject: &str, email: &str) -> ProviderAccount {
    ProviderAccount {
        provider: SignInProvider::Google,
        subject: subject.to_owned(),
        email: email.to_owned(),
        name: Some("Carol".to_owned()),
        hosted_domain: Some("example.test".to_owned()),
    }
}

/// Every table with a `tenant_id`, which a purge must empty of the organization's rows.
async fn tenant_tables(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.columns
         WHERE table_schema = 'public' AND column_name = 'tenant_id' ORDER BY table_name",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

/// How many rows `tenant` has in each table with a `tenant_id`.
async fn rows_of(pool: &PgPool, tenant: &TenantId) -> Vec<(String, i64)> {
    let mut rows = Vec::new();
    for table in tenant_tables(pool).await {
        let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM {table} WHERE tenant_id = $1"
        )))
        .bind(tenant.as_str())
        .fetch_one(pool)
        .await
        .unwrap();
        rows.push((table, count));
    }
    rows
}

/// The tables in which `tenant` still has rows.
async fn left_of(pool: &PgPool, tenant: &TenantId) -> Vec<String> {
    rows_of(pool, tenant)
        .await
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .map(|(table, _)| table)
        .collect()
}

/// The organization's own row: its name, admin count, and last change.
async fn tombstone(pool: &PgPool, tenant: &TenantId) -> (String, i32, i64) {
    sqlx::query_as("SELECT name, admins, last_change FROM tenants WHERE id = $1")
        .bind(tenant.as_str())
        .fetch_one(pool)
        .await
        .unwrap()
}

/// When the organization's purge began, as the reads across organizations report it.
async fn purged_at(pool: &PgPool, tenant: &TenantId) -> Option<Timestamp> {
    organizations::organization(pool, tenant)
        .await
        .unwrap()
        .unwrap()
        .purged_at
}

/// Books of an organization with a row in every table that has a `tenant_id`: the reconciling
/// tests' meters, price, and manager key; an app with a key of its own; a GitHub installation's
/// connection, with its key, a completed job, its run, and its duration; a budget in units and one
/// in micro-dollars, each counting settled and unsettled reservations; the units budget's alerts
/// fired, posted to a Slack channel that gets its alerts and the app's, an addition of another
/// channel left unfinished, and an alert address waiting for the mail that confirms it; a
/// retention setting; an
/// agent's code and grant for the member; and history, including Carol's addition, promotion,
/// and removal. Beside it, `other`, an organization of the same admin and member, with spend of
/// its own.
struct Filled {
    books: Books,
    other: TenantId,
    client: String,
}

impl Filled {
    async fn new() -> Self {
        let books = Books::new().await;
        let tenant = books.tenant();
        allowed(
            tenant
                .define_app(&admin(), &decode(json!({ "id": "web" })))
                .await,
        );
        create_key(&tenant, "web-key", KeyRole::Spender, Some("web"), None).await;
        // A GitHub installation connected, with a completed job, its run, and its duration.
        let account = GitHubAccount {
            id: GitHubId::try_from(70).unwrap(),
            login: "acme".to_owned(),
            kind: GitHubAccountKind::Organization,
        };
        allowed(
            tenant
                .connect_github(
                    &admin(),
                    &decode(json!({ "installation": 7 })),
                    &account,
                    &decode(json!("github-key")),
                    &hash_of("github-key"),
                )
                .await,
        )
        .unwrap();
        let at = |offset: i64| Timestamp::try_from(october() + offset).unwrap();
        let job = JobFacts {
            installation: GitHubId::try_from(7).unwrap(),
            job: GitHubId::try_from(700).unwrap(),
            run: GitHubId::try_from(7000).unwrap(),
            attempt: 1,
            repository: "acme/web".to_owned(),
            public: false,
            workflow_name: "CI".to_owned(),
            name: "test".to_owned(),
            branch: Some("main".to_owned()),
            default_branch: None,
            labels: vec!["ubuntu-latest".to_owned()],
            completion: Some(Completion {
                started_at: at(0),
                completed_at: at(5 * 60_000),
                ran: true,
            }),
        };
        github_app::record_job(books.pool(), &job, at(5 * 60_000))
            .await
            .unwrap();
        let run = RunFacts {
            run: job.run,
            workflow: ".github/workflows/ci.yml".to_owned(),
            event: "push".to_owned(),
            actor: "octocat".to_owned(),
        };
        github_app::record_run(books.pool(), job.installation, &run, at(0))
            .await
            .unwrap();
        books.units("daily", "tokens").await;
        books.dollars("dollars", &["tokens"]).await;
        for day in 0..5 {
            books.org.clock.set(october() + day * DAY + 10 * HOUR);
            let id = format!("r{day}");
            books.reserve(&id, "tokens", 3).await;
            if day < 4 {
                books.settle(&id, "tokens", 2).await;
            }
        }
        // A Slack channel gets the units budget's alerts and the app's, so the alert below posts
        // to it as well as mailing; another addition is left unfinished.
        let origin = Origin::parse("https://tidegate.example.test").unwrap();
        let alerts = decode(json!({
            "alerts": { "_tag": "Chosen", "budgets": ["daily"], "apps": ["web"] },
            "accessChanges": true,
        }));
        allowed(
            tenant
                .add_slack_channel(
                    &admin(),
                    &crate::slack_support::installed("C1"),
                    &alerts,
                    &origin,
                )
                .await,
        );
        crate::slack_support::start_install(books.pool(), &tenant, &origin).await;
        // The last day's spend passes a limit lowered under it for a moment, so its spent alert
        // fires (its pace alert doesn't, with spend already there), and it denies a reservation,
        // which records the denial; the alert address waits for its confirmation, which is mail
        // in the outbox.
        allowed(
            tenant
                .set_budget_limit(&admin(), &decode(json!("daily")), Quantity::new(2).unwrap())
                .await,
        )
        .unwrap();
        let denied = allowed(
            tenant
                .reserve(&books.manager, &Books::request("denied", "tokens", 1))
                .await,
        );
        assert!(matches!(denied, Err(ReserveError::Denied(_))), "{denied:?}");
        let checked = check_alerts(
            books.pool(),
            &books.clock,
            &origin,
            Deliveries {
                mail: true,
                slack: true,
            },
        )
        .await
        .unwrap();
        assert_eq!((checked.fired, checked.posted), (1, 1), "{checked:?}");
        allowed(
            tenant
                .set_budget_limit(
                    &admin(),
                    &decode(json!("daily")),
                    Quantity::new(1_000_000_000).unwrap(),
                )
                .await,
        )
        .unwrap();
        allowed(
            tenant
                .set_alert_address(&admin(), &email("alerts@example.test"), Some(&origin))
                .await,
        )
        .unwrap();
        let keep = Keep::Days(KeepDays::new(400).unwrap());
        retention::set_keep(books.pool(), &books.org.id, keep, now())
            .await
            .unwrap();
        let carol = allowed(
            tenant
                .add_member(
                    &admin(),
                    &new_member(json!({ "email": CAROL, "role": "member" })),
                    &Closed,
                    None,
                )
                .await,
        )
        .unwrap();
        allowed(
            tenant
                .set_member_role(&admin(), &carol.member.person, PersonRole::Admin)
                .await,
        )
        .unwrap();
        allowed(tenant.remove_member(&admin(), &carol.member.person).await).unwrap();
        let accounts = books.accounts();
        let client = accounts
            .register_client("Claude Code", &["http://127.0.0.1/callback".to_owned()])
            .await
            .unwrap()
            .id;
        accounts
            .issue_code(&CodeRequest {
                client: client.clone(),
                tenant: books.org.id.clone(),
                person: decode(json!("user_member")),
                redirect_uri: "http://127.0.0.1/callback".to_owned(),
                code_challenge: "challenge".to_owned(),
            })
            .await
            .unwrap()
            .unwrap();
        accounts
            .grant(&GrantRequest {
                client: client.clone(),
                tenant: books.org.id.clone(),
                person: decode(json!("user_member")),
            })
            .await
            .unwrap()
            .unwrap();
        let other = new_organization(books.pool()).await;
        let elsewhere = books.org.tenants.get(other.clone());
        let key = create_key(&elsewhere, "other-key", KeyRole::Manager, None, None).await;
        let meter = decode(json!({ "id": "tokens", "vendor": "acme", "vendorMeter": "tokens" }));
        allowed(elsewhere.define_meter(&key, &meter).await).unwrap();
        let budget = decode(json!({
            "id": "daily", "meters": ["tokens"], "unit": "units", "limit": 1_000_000,
            "labels": {}, "splitBy": [],
            "window": { "length": { "_tag": "Duration", "milliseconds": DAY }, "anchor": october() },
        }));
        allowed(elsewhere.define_budget(&key, &budget).await).unwrap();
        let request = decode(json!({ "id": "o1", "quantities": { "tokens": 1 }, "labels": {} }));
        allowed(elsewhere.reserve(&key, &request).await).unwrap();
        books.org.clock.set(now().get());
        let filled = Self {
            books,
            other,
            client,
        };
        // Every table with a `tenant_id` holds a row of the organization's, so a purge that
        // misses one leaves it behind.
        let empty: Vec<String> = rows_of(filled.pool(), filled.id())
            .await
            .into_iter()
            .filter(|(_, count)| *count == 0)
            .map(|(table, _)| table)
            .collect();
        assert_eq!(empty, Vec::<String>::new(), "the fixture fills every table");
        filled
    }

    fn pool(&self) -> &PgPool {
        self.books.pool()
    }

    fn id(&self) -> &TenantId {
        &self.books.org.id
    }

    async fn purge(&self) -> Option<OrganizationPurge> {
        ending::purge_organization(self.pool(), self.id(), now())
            .await
            .unwrap()
    }
}

impl Books {
    /// The accounts in the books' database, on its clock.
    fn accounts(&self) -> Accounts {
        Accounts::new(self.pool().clone(), self.clock.clone())
    }
}

#[tokio::test]
async fn purging_leaves_only_the_renamed_organization_and_touches_no_other() {
    let filled = Filled::new().await;
    let pool = filled.pool();
    let other_before = rows_of(pool, &filled.other).await;
    let people_before: i64 = sqlx::query_scalar("SELECT count(*) FROM people")
        .fetch_one(pool)
        .await
        .unwrap();
    let (_, _, last_change) = tombstone(pool, filled.id()).await;

    let purged = filled.purge().await.unwrap();

    assert_eq!(left_of(pool, filled.id()).await, Vec::<String>::new());
    assert_eq!(
        tombstone(pool, filled.id()).await,
        (PURGED_ORGANIZATION_NAME.to_owned(), 0, last_change)
    );
    assert_eq!(
        (purged.keys, purged.members, purged.prices, purged.meters),
        (3, 2, 1, 2),
        "the keys are the manager's, the app's, and the GitHub connection's, whose rows go with it"
    );
    assert_eq!((purged.apps, purged.retention), (1, 1));
    assert_eq!((purged.alert_address, purged.mail), (1, 1));
    assert_eq!(purged.slack_channels, 1);
    assert_eq!(purged.budgets.budgets, 2);
    assert_eq!(
        (
            purged.spend.reservations,
            purged.spend.lines,
            purged.spend.charges,
            purged.spend.denials
        ),
        (5, 5, 0, 1)
    );
    assert_eq!(purged.history, u64::try_from(last_change).unwrap());
    // The other organization, and every person, is as it was.
    assert_eq!(rows_of(pool, &filled.other).await, other_before);
    let people_after: i64 = sqlx::query_scalar("SELECT count(*) FROM people")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(people_after, people_before);
    // The organization's key and its people are refused, and its agent signed out.
    let tenant = filled.books.tenant();
    let request = decode(json!({ "id": "late", "quantities": { "tokens": 1 }, "labels": {} }));
    assert_eq!(
        refusal(tenant.reserve(&filled.books.manager, &request).await),
        Err(Refused::Unauthenticated)
    );
    assert_eq!(
        refusal(tenant.members(&admin()).await),
        Err(Refused::Forbidden)
    );
    let agents: i64 = sqlx::query_scalar("SELECT count(*) FROM oauth_grants WHERE client_id = $1")
        .bind(&filled.client)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(agents, 0);
}

#[tokio::test]
async fn purging_again_deletes_nothing_and_an_unknown_organization_is_refused() {
    let filled = Filled::new().await;
    filled.purge().await.unwrap();

    let again = filled.purge().await.unwrap();

    assert!(again.is_empty(), "{again:?}");
    assert_eq!(again, OrganizationPurge::default());
    let unknown = ending::purge_organization(filled.pool(), &decode(json!("org_nobody")), now())
        .await
        .unwrap();
    assert_eq!(unknown, None);
}

#[tokio::test]
async fn a_purged_organization_reads_as_purged_and_a_live_one_of_the_same_name_does_not() {
    let filled = Filled::new().await;
    let pool = filled.pool();
    let live = new_organization(pool).await;
    sqlx::query("UPDATE tenants SET name = $2 WHERE id = $1")
        .bind(live.as_str())
        .bind(PURGED_ORGANIZATION_NAME)
        .execute(pool)
        .await
        .unwrap();
    assert!(!organizations::is_purged(pool, filled.id()).await.unwrap());

    filled.purge().await.unwrap();

    assert!(organizations::is_purged(pool, filled.id()).await.unwrap());
    assert!(!organizations::is_purged(pool, &live).await.unwrap());
    assert!(
        !organizations::is_purged(pool, &decode(json!("org_nobody")))
            .await
            .unwrap()
    );
    assert_eq!(purged_at(pool, filled.id()).await, Some(now()));
    // Listed, the two share a name, and only the mark tells them apart.
    let mut named: Vec<(TenantId, Option<Timestamp>)> = organizations::organizations(pool)
        .await
        .unwrap()
        .into_iter()
        .filter(|organization| organization.name.as_str() == PURGED_ORGANIZATION_NAME)
        .map(|organization| (organization.id, organization.purged_at))
        .collect();
    named.sort();
    let mut expected = vec![(filled.id().clone(), Some(now())), (live, None)];
    expected.sort();
    assert_eq!(named, expected);
}

#[tokio::test]
async fn deletes_a_budgets_charges_a_batch_at_a_time_keeping_its_spend_their_sum() {
    let books = Books::new().await;
    books.units("daily", "tokens").await;
    // More lines than two batches hold, in the budget's window, which its next pass charges.
    books
        .uncharged_lines("bulk", 2 * ending::PURGE_BATCH + 10, october() + HOUR)
        .await;
    books.as_if_its_own_pass_failed("daily").await;
    books.turn_of("daily").await;
    let charges: i64 = sqlx::query_scalar("SELECT count(*) FROM charges")
        .fetch_one(books.pool())
        .await
        .unwrap();
    assert_eq!(charges, 2 * ending::PURGE_BATCH + 10);

    let purged = ending::purge_organization(books.pool(), &books.org.id, now())
        .await
        .unwrap()
        .unwrap();

    assert_eq!(
        purged.budgets,
        BudgetsPurged {
            budgets: 1,
            charges: u64::try_from(charges).unwrap(),
            spend_rows: 1,
        }
    );
    assert_eq!(
        left_of(books.pool(), &books.org.id).await,
        Vec::<String>::new()
    );
}

/// Another pool on the books' database, as another replica's, whose statements and lock waits
/// give up after `timeout`.
fn pool_of(books: &Books, timeout: Duration) -> PgPool {
    pool::connect(&DatabaseConfig {
        url: books.org.database.url(),
        pool_size: 2,
        timeout,
    })
    .unwrap()
}

/// Another pool on the books' database, whose lock waits give up after a fifth of a second and
/// nothing else does: connecting and statements wait as long as a slow machine takes.
fn stopping_at_locks(books: &Books) -> PgPool {
    let options = PgConnectOptions::from_str(&books.org.database.url())
        .unwrap()
        .options([("lock_timeout", "200")]);
    PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(30))
        .connect_lazy_with(options)
}

/// Holds, until the transaction it answers ends, the rows `statement` locks.
async fn hold(
    pool: &PgPool,
    statement: &'static str,
    tenant: &TenantId,
) -> Transaction<'static, Postgres> {
    let mut holding = pool.begin().await.unwrap();
    let held = sqlx::query(statement)
        .bind(tenant.as_str())
        .fetch_all(&mut *holding)
        .await
        .unwrap();
    assert!(!held.is_empty(), "{statement} held nothing");
    holding
}

#[tokio::test]
async fn a_purge_stopped_at_any_step_finishes_when_run_again() {
    // Each step's blocker, and the tables the run that stopped there has already emptied.
    let steps: [(&str, &[&str]); 5] = [
        (
            "SELECT 1 FROM memberships WHERE tenant_id = $1 FOR SHARE",
            &["api_keys"],
        ),
        (
            "SELECT 1 FROM budgets WHERE tenant_id = $1 FOR KEY SHARE",
            &["api_keys", "memberships", "oauth_codes", "oauth_grants"],
        ),
        (
            "SELECT 1 FROM reservation_lines WHERE tenant_id = $1 FOR KEY SHARE",
            &["budgets", "budget_meters", "charges", "spend"],
        ),
        (
            "SELECT 1 FROM meters WHERE tenant_id = $1 FOR KEY SHARE",
            &["reservations", "reservation_lines", "prices"],
        ),
        (
            "SELECT 1 FROM changes WHERE tenant_id = $1 ORDER BY sequence LIMIT 1 FOR UPDATE",
            &["meters", "apps", "retention"],
        ),
    ];
    let mut emptied = Vec::new();
    for (blocker, before) in steps {
        let filled = Filled::new().await;
        let pool = filled.pool();
        emptied.extend_from_slice(before);
        let holding = hold(pool, blocker, filled.id()).await;

        // Only its lock waits give up, after a fifth of a second, so the purge stops at the lock
        // and nowhere else, however slow the machine.
        let stopped =
            ending::purge_organization(&stopping_at_locks(&filled.books), filled.id(), now()).await;

        assert!(stopped.is_err(), "{blocker}: the purge didn't stop");
        let left = left_of(pool, filled.id()).await;
        for table in &emptied {
            assert!(
                !left.contains(&(*table).to_owned()),
                "{blocker}: {table} was left"
            );
        }
        assert!(!left.is_empty(), "{blocker}: nothing was left");
        assert_eq!(tombstone(pool, filled.id()).await.0, "Test");
        // Marked purged in its first transaction, before any step it stopped at.
        assert_eq!(purged_at(pool, filled.id()).await, Some(now()));
        holding.rollback().await.unwrap();
        // Run again, later: it finishes, and keeps when the purge began.
        let later = Timestamp::try_from(now().get() + HOUR).unwrap();
        ending::purge_organization(pool, filled.id(), later)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(purged_at(pool, filled.id()).await, Some(now()));
        assert_eq!(left_of(pool, filled.id()).await, Vec::<String>::new());
        assert_eq!(
            tombstone(pool, filled.id()).await.0,
            PURGED_ORGANIZATION_NAME
        );
        assert_eq!(tombstone(pool, filled.id()).await.1, 0);
    }
}

#[tokio::test]
async fn a_purge_stopped_before_the_rename_renames_it_when_run_again() {
    let filled = Filled::new().await;
    filled.purge().await.unwrap();
    // As a purge that stopped after the history leaves it: everything gone, the name not.
    sqlx::query("UPDATE tenants SET name = 'Test' WHERE id = $1")
        .bind(filled.id().as_str())
        .execute(filled.pool())
        .await
        .unwrap();

    assert_eq!(filled.purge().await.unwrap(), OrganizationPurge::default());

    assert_eq!(
        tombstone(filled.pool(), filled.id()).await.0,
        PURGED_ORGANIZATION_NAME
    );
}

#[tokio::test]
async fn a_purge_among_reservations_and_the_job_stops_the_key_first_and_leaves_nothing() {
    let filled = Filled::new().await;
    let pool = filled.pool().clone();
    let stop = Arc::new(AtomicBool::new(false));
    let mut running = JoinSet::new();
    // Reservers, each on a pool of its own as a replica's would be, reserving with the manager
    // key until it is refused.
    for reserver in 0..4 {
        let tenants = Tenants::new(
            pool_of(&filled.books, Duration::from_secs(30)),
            filled.books.clock.clone(),
        );
        let tenant = filled.id().clone();
        let key = filled.books.manager.clone();
        running.spawn(async move {
            let mut granted = 0_u32;
            loop {
                let request = decode(json!({
                    "id": format!("live-{reserver}-{granted}"),
                    "quantities": { "tokens": 1 },
                    "labels": {},
                }));
                match tenants.get(tenant.clone()).reserve(&key, &request).await {
                    Ok(Ok(Ok(_))) => granted += 1,
                    Ok(Err(refused)) => return Ok::<_, String>((granted, Some(refused))),
                    other => return Err(format!("reserving: {other:?}")),
                }
            }
        });
    }
    // The reconciling job, as a replica runs it, until the test stops it.
    {
        let pool = pool_of(&filled.books, Duration::from_secs(30));
        let clock = filled.books.clock.clone();
        let stop = stop.clone();
        running.spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                if next_turn(&pool, &clock).await.is_none() {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }
            Ok((0, None))
        });
    }
    // Once every reserver is under way.
    for _ in 0..500 {
        let live: i64 =
            sqlx::query_scalar("SELECT count(*) FROM reservations WHERE id LIKE 'live-%'")
                .fetch_one(&pool)
                .await
                .unwrap();
        if live >= 20 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let purged = ending::purge_organization(&pool, filled.id(), now())
        .await
        .unwrap()
        .unwrap();

    stop.store(true, Ordering::Relaxed);
    let mut granted = 0;
    while let Some(ended) = running.join_next().await {
        let (count, refused) = ended.unwrap().unwrap();
        granted += count;
        assert!(
            matches!(refused, None | Some(Refused::Unauthenticated)),
            "{refused:?}"
        );
    }
    assert!(granted > 0, "no reservation ran alongside the purge");
    assert!(purged.spend.reservations >= u64::from(granted));
    assert_eq!(left_of(&pool, filled.id()).await, Vec::<String>::new());
    // Nothing landed after: a second purge finds nothing.
    assert_eq!(filled.purge().await.unwrap(), OrganizationPurge::default());
}

#[tokio::test]
async fn a_purge_waits_for_a_reservation_writing_with_its_key_and_then_deletes_it() {
    let filled = Filled::new().await;
    let pool = filled.pool().clone();
    // The reservation finds its key, then waits at the budget's spend, which the test holds: in
    // the last reservation's window, which has a spend row to hold.
    filled.books.org.clock.set(october() + 4 * DAY + 10 * HOUR);
    let holding = hold_spend(&pool, filled.id(), "daily").await;
    let reserving = {
        let tenants = Tenants::new(
            pool_of(&filled.books, Duration::from_secs(30)),
            filled.books.clock.clone(),
        );
        let tenant = filled.id().clone();
        let key = filled.books.manager.clone();
        tokio::spawn(async move {
            let request = decode(json!({
                "id": "in-flight",
                "quantities": { "tokens": 1 },
                "labels": {},
            }));
            tenants.get(tenant).reserve(&key, &request).await
        })
    };
    wait_for_a_lock_wait(&pool).await;

    let purging = {
        let pool = pool_of(&filled.books, Duration::from_secs(30));
        let tenant = filled.id().clone();
        tokio::spawn(async move { ending::purge_organization(&pool, &tenant, now()).await })
    };
    // The purge waits to delete the key the reservation holds a share of, rather than deleting
    // it and then the budget the reservation is about to post to.
    wait_for_lock_waits(&pool, 2).await;
    let keys: i64 = sqlx::query_scalar("SELECT count(*) FROM api_keys WHERE tenant_id = $1")
        .bind(filled.id().as_str())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(
        keys > 0,
        "the purge deleted the key of a reservation in flight"
    );
    holding.rollback().await.unwrap();

    assert!(
        matches!(reserving.await.unwrap(), Ok(Ok(Ok(_)))),
        "the reservation in flight wasn't granted"
    );
    let purged = purging.await.unwrap().unwrap().unwrap();
    assert!(purged.spend.reservations >= 6, "{purged:?}");
    assert_eq!(left_of(&pool, filled.id()).await, Vec::<String>::new());
}

/// Books in which Carol signed in with her Google account and then left: the admin added her,
/// made her an admin, and removed her, so she is in no organization, and the history records her
/// email three times. Answers her id and her session's token.
async fn carol_gone() -> (Books, PersonId, String) {
    let books = Books::new().await;
    let tenant = books.tenant();
    let carol = allowed(
        tenant
            .add_member(
                &admin(),
                &new_member(json!({ "email": CAROL, "role": "member" })),
                &Closed,
                None,
            )
            .await,
    )
    .unwrap();
    let SignIn::SignedIn { token, .. } = books
        .accounts()
        .sign_in(&google("google-carol", CAROL), &Closed)
        .await
        .unwrap()
    else {
        panic!("Carol couldn't sign in");
    };
    allowed(
        tenant
            .set_member_role(&admin(), &carol.member.person, PersonRole::Admin)
            .await,
    )
    .unwrap();
    allowed(tenant.remove_member(&admin(), &carol.member.person).await).unwrap();
    (books, carol.member.person, token.expose().to_owned())
}

/// The emails the history records for `person`, in order.
async fn recorded_emails(pool: &PgPool, person: &PersonId) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT coalesce(change->'member'->>'email', change->>'email') FROM changes
         WHERE coalesce(change->'member'->>'person', change->>'person') = $1
         ORDER BY tenant_id, sequence",
    )
    .bind(person.as_str())
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn erasing_leaves_placeholders_that_no_sign_in_finds() {
    let (books, carol, token) = carol_gone().await;
    let accounts = books.accounts();
    // The admin's own entries, which the erasure leaves.
    let admins_before = recorded_emails(books.pool(), &admin_id()).await;

    let Erasure::Erased(erased) = ending::erase_person(books.pool(), &carol).await.unwrap() else {
        panic!("Carol wasn't erased");
    };

    let placeholder = erased_email(&carol);
    assert_eq!(erased.email, placeholder);
    assert_eq!(
        (erased.sessions, erased.accounts, erased.history),
        (1, 1, 3)
    );
    let stored = accounts.person(&carol).await.unwrap().unwrap();
    assert_eq!(stored.name.as_deref(), Some(ERASED_NAME));
    assert_eq!(stored.email, placeholder);
    let subject: String = sqlx::query_scalar("SELECT google_subject FROM people WHERE id = $1")
        .bind(carol.as_str())
        .fetch_one(books.pool())
        .await
        .unwrap();
    assert_eq!(subject, format!("deleted:{}", carol.as_str()));
    // Her session ended; neither her account nor her email signs anyone in, or finds her.
    assert_eq!(accounts.session(&token).await.unwrap(), None);
    let again = accounts
        .sign_in(&google("google-carol", CAROL), &Closed)
        .await
        .unwrap();
    assert!(matches!(again, SignIn::NotInvited { .. }), "{again:?}");
    assert_eq!(accounts.person_by_email(CAROL).await.unwrap(), None);
    // The history holds the placeholder wherever it held her email, and the rest as it was.
    assert_eq!(
        recorded_emails(books.pool(), &carol).await,
        [placeholder.as_str(); 3]
    );
    assert_eq!(
        recorded_emails(books.pool(), &admin_id()).await,
        admins_before
    );
    let page = allowed(books.tenant().history(&admin(), None).await);
    assert!(!format!("{page:?}").contains(CAROL));
    // Erasing again changes nothing more.
    let Erasure::Erased(twice) = ending::erase_person(books.pool(), &carol).await.unwrap() else {
        panic!("Carol wasn't erased again");
    };
    assert_eq!((twice.sessions, twice.accounts, twice.history), (0, 0, 0));
}

#[tokio::test]
async fn erasing_refuses_a_member_naming_their_organizations_and_changes_nothing() {
    let books = Books::new().await;
    let member: PersonId = decode(json!("user_member"));

    let refused = ending::erase_person(books.pool(), &member).await.unwrap();

    let Erasure::Member(organizations) = refused else {
        panic!("a member was erased: {refused:?}");
    };
    assert_eq!(
        organizations
            .iter()
            .map(|organization| (
                organization.id.clone(),
                organization.name.as_str().to_owned()
            ))
            .collect::<Vec<_>>(),
        [(books.org.id.clone(), "Test".to_owned())]
    );
    let stored = books.accounts().person(&member).await.unwrap().unwrap();
    assert_eq!(stored.email.as_str(), "member@example.test");
    assert_eq!(
        ending::erase_person(books.pool(), &decode(json!("user_nobody")))
            .await
            .unwrap(),
        Erasure::NoSuchPerson
    );
}

/// Holds the row of the history the erasure of `person` rewrites first, so an erasure waits
/// there: after it has replaced their row and found them in no organization, before it commits.
async fn hold_history(pool: &PgPool, person: &PersonId) -> Transaction<'static, Postgres> {
    let mut holding = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM changes WHERE change->'member'->>'person' = $1 FOR UPDATE")
        .bind(person.as_str())
        .fetch_all(&mut *holding)
        .await
        .unwrap();
    holding
}

#[tokio::test]
async fn an_erasure_waits_for_a_membership_being_added_then_refuses() {
    let (books, carol, _) = carol_gone().await;
    // A membership being added, not yet committed.
    let mut adding = books.pool().begin().await.unwrap();
    sqlx::query("INSERT INTO memberships (tenant_id, person_id, role) VALUES ($1, $2, 'member')")
        .bind(books.org.id.as_str())
        .bind(carol.as_str())
        .execute(&mut *adding)
        .await
        .unwrap();
    let pool = books.pool().clone();
    let erasing = {
        let carol = carol.clone();
        tokio::spawn(async move { ending::erase_person(&pool, &carol).await.unwrap() })
    };
    wait_for_a_lock_wait(books.pool()).await;

    adding.commit().await.unwrap();

    let refused = erasing.await.unwrap();
    assert!(matches!(refused, Erasure::Member(_)), "{refused:?}");
    let stored = books.accounts().person(&carol).await.unwrap().unwrap();
    assert_eq!(stored.email.as_str(), CAROL);
}

#[tokio::test]
async fn a_member_added_while_an_erasure_commits_is_a_new_person() {
    let (books, carol, _) = carol_gone().await;
    let holding = hold_history(books.pool(), &carol).await;
    let pool = books.pool().clone();
    let erasing = {
        let carol = carol.clone();
        tokio::spawn(async move { ending::erase_person(&pool, &carol).await.unwrap() })
    };
    wait_for_a_lock_wait(books.pool()).await;
    // The addition finds Carol's email held by the erasure, and waits for it.
    let tenants = books.org.tenants.clone();
    let tenant = books.org.id.clone();
    let adding = tokio::spawn(async move {
        allowed(
            tenants
                .get(tenant)
                .add_member(
                    &admin(),
                    &new_member(json!({ "email": CAROL, "role": "member" })),
                    &Closed,
                    None,
                )
                .await,
        )
    });
    wait_for_lock_waits(books.pool(), 2).await;

    holding.rollback().await.unwrap();

    assert!(matches!(erasing.await.unwrap(), Erasure::Erased(_)));
    let added: Member = adding.await.unwrap().unwrap().member;
    assert_ne!(added.person, carol);
    assert_eq!(added.email.as_str(), CAROL);
    let carols: i64 = sqlx::query_scalar("SELECT count(*) FROM memberships WHERE person_id = $1")
        .bind(carol.as_str())
        .fetch_one(books.pool())
        .await
        .unwrap();
    assert_eq!(carols, 0);
}

#[tokio::test]
async fn an_organization_made_while_an_erasure_commits_never_has_the_erased_as_its_admin() {
    let (books, carol, _) = carol_gone().await;
    let holding = hold_history(books.pool(), &carol).await;
    let pool = books.pool().clone();
    let erasing = {
        let carol = carol.clone();
        tokio::spawn(async move { ending::erase_person(&pool, &carol).await.unwrap() })
    };
    wait_for_a_lock_wait(books.pool()).await;
    // Made with Carol's id, found before the erasure: its admin's membership waits for it.
    let pool = books.pool().clone();
    let making = {
        let carol = carol.clone();
        tokio::spawn(async move {
            let tenant = new_organization_id(&mut rand::rng());
            let mut transaction = pool.begin().await.unwrap();
            create_organization(
                &mut transaction,
                &tenant,
                &OrganizationName::parse("Acme").unwrap(),
                &carol,
                &[],
                Timestamp::new(0).unwrap(),
            )
            .await
        })
    };
    wait_for_lock_waits(books.pool(), 2).await;

    holding.rollback().await.unwrap();

    assert!(matches!(erasing.await.unwrap(), Erasure::Erased(_)));
    let refused = making.await.unwrap().unwrap_err();
    assert!(
        matches!(&refused, AccountsError::AdminErased { person } if *person == carol),
        "{refused:?}"
    );
    // By her old email, `create-organization` finds no one, and makes a new person.
    let mut transaction = books.pool().begin().await.unwrap();
    let made = find_or_make_person(&mut transaction, &email(CAROL), now())
        .await
        .unwrap();
    transaction.commit().await.unwrap();
    assert_ne!(made, carol);
}

/// Notes, in `tenant`'s history, an entry a deployment made as `actor` about `subject`, with
/// details of its own, which name no one.
async fn deployment_entry(books: &Books, tenant: &TenantId, actor: Actor, subject: Option<&str>) {
    let entry = DeploymentEntry::new(
        Kind::parse("access.granted").unwrap(),
        Summary::parse(if subject.is_some() {
            "granted {subject} access"
        } else {
            "opened the organization"
        })
        .unwrap(),
        subject.map(email),
        json!({ "ticket": "T-1" }),
    )
    .unwrap();
    let noted: Called<Result<(), ()>> = books
        .org
        .tenants
        .get(tenant.clone())
        .vouched(
            actor,
            CapabilitySet::of([Delegable::Read]),
            async |extension, _: &Grant<Read>| {
                extension.note(entry);
                Ok(Ok(()))
            },
        )
        .await;
    allowed(noted).unwrap();
}

/// Every organization's history, as stored: each change's organization, number, actor, and
/// change.
async fn stored_history(pool: &PgPool) -> Vec<(String, i64, Value, Value)> {
    sqlx::query_as(
        "SELECT tenant_id, sequence, actor, change FROM changes ORDER BY tenant_id, sequence",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn erasing_rewrites_their_label_and_their_email_as_a_subject_in_every_organization() {
    let (books, carol, _) = carol_gone().await;
    let other = new_organization(books.pool()).await;
    let label = |text: &str| ActorLabel::parse(text).unwrap();
    let staff = Through::Deployment {
        kind: Kind::parse("staff").unwrap(),
    };
    let dana = Actor::person("user_dana").labeled(label("Dana (Example staff)"));
    // In each organization: Carol standing in as staff, under her name; Carol, who isn't a
    // member, declining, under her email; Carol with no label; Dana's entry about Carol; and
    // Dana's about someone else.
    for tenant in [&books.org.id, &other] {
        deployment_entry(
            &books,
            tenant,
            Actor::person(carol.as_str())
                .through(staff.clone())
                .labeled(label("Carol (Example staff)")),
            None,
        )
        .await;
        deployment_entry(
            &books,
            tenant,
            Actor::person(carol.as_str()).labeled(label(CAROL)),
            Some(CAROL),
        )
        .await;
        deployment_entry(&books, tenant, Actor::person(carol.as_str()), None).await;
        deployment_entry(&books, tenant, dana.clone(), Some(CAROL)).await;
        deployment_entry(&books, tenant, dana.clone(), Some("dana@example.test")).await;
    }
    let before = stored_history(books.pool()).await;

    let Erasure::Erased(erased) = ending::erase_person(books.pool(), &carol).await.unwrap() else {
        panic!("Carol wasn't erased");
    };

    // Her three membership entries, then in each organization two labels and two subjects.
    assert_eq!(erased.history, 3 + 2 * (2 + 2));
    // What changed is exactly each place that held her, and nothing else: no other actor or
    // subject, no details, no label she didn't have.
    let placeholder = json!(erased_email(&carol).as_str());
    let expected: Vec<(String, i64, Value, Value)> = before
        .into_iter()
        .map(|(tenant, sequence, mut actor, mut change)| {
            if actor["user"] == carol.as_str() && actor.get("label").is_some() {
                actor["label"] = json!(ERASED_NAME);
            }
            match change["_tag"].as_str() {
                Some("MemberAdded" | "MemberRemoved")
                    if change["member"]["person"] == carol.as_str() =>
                {
                    change["member"]["email"] = placeholder.clone();
                }
                Some("MemberRoleChanged") if change["person"] == carol.as_str() => {
                    change["email"] = placeholder.clone();
                }
                Some("Deployment") if change["subject"] == CAROL => {
                    change["subject"] = placeholder.clone();
                }
                _ => {}
            }
            (tenant, sequence, actor, change)
        })
        .collect();
    let after = stored_history(books.pool()).await;
    assert_eq!(after, expected);
    assert!(!format!("{after:?}").contains(CAROL));
    // The history still reads, with her actor's agent or kind of access as it was.
    let page = allowed(books.tenant().history(&admin(), None).await);
    let staffed = Actor::person(carol.as_str())
        .through(staff)
        .labeled(label(ERASED_NAME));
    assert!(
        page.entries.iter().any(|entry| entry.actor == staffed),
        "{page:?}"
    );
    // Erasing again rewrites nothing.
    let Erasure::Erased(twice) = ending::erase_person(books.pool(), &carol).await.unwrap() else {
        panic!("Carol wasn't erased again");
    };
    assert_eq!(twice.history, 0);
    assert_eq!(stored_history(books.pool()).await, after);
}

#[tokio::test]
async fn a_person_joining_while_their_erasure_commits_never_becomes_a_member() {
    let (books, carol, _) = carol_gone().await;
    let holding = hold_history(books.pool(), &carol).await;
    let pool = books.pool().clone();
    let erasing = {
        let carol = carol.clone();
        tokio::spawn(async move { ending::erase_person(&pool, &carol).await.unwrap() })
    };
    wait_for_a_lock_wait(books.pool()).await;
    // A deployment's operation joins Carol, signed in before her erasure, to the organization:
    // its membership waits for the erasure.
    let join = |tenants: Tenants, tenant: TenantId, person: PersonId| async move {
        let signed_in = SignedIn::Session {
            created_at: now(),
            provider: Some(SignInProvider::Google),
            email: Some(CAROL.to_owned()),
            hosted_domain: None,
        };
        tenants
            .get(tenant)
            .for_person(&person, &signed_in, None, async |joining| {
                Ok(Ok::<_, ()>(joining.add_member(PersonRole::Member).await?))
            })
            .await
    };
    let joining = tokio::spawn(join(
        books.org.tenants.clone(),
        books.org.id.clone(),
        carol.clone(),
    ));
    wait_for_lock_waits(books.pool(), 2).await;

    holding.rollback().await.unwrap();

    assert!(matches!(erasing.await.unwrap(), Erasure::Erased(_)));
    let refused = joining.await.unwrap();
    assert!(refused.is_err(), "{refused:?}");
    // Joining after the erasure is refused the same way.
    let again = join(
        books.org.tenants.clone(),
        books.org.id.clone(),
        carol.clone(),
    )
    .await;
    assert!(again.is_err(), "{again:?}");
    let memberships: i64 =
        sqlx::query_scalar("SELECT count(*) FROM memberships WHERE person_id = $1")
            .bind(carol.as_str())
            .fetch_one(books.pool())
            .await
            .unwrap();
    assert_eq!(memberships, 0);
}

/// Carol's GitHub account, as its exchange reports it.
fn carols_github() -> ProviderAccount {
    ProviderAccount {
        provider: SignInProvider::GitHub,
        subject: "4242".to_owned(),
        email: "4242+carol@users.noreply.github.com".to_owned(),
        name: Some("Carol".to_owned()),
        hosted_domain: None,
    }
}

/// How many accounts `person` signs in with, and how many links of theirs are in progress.
async fn accounts_of(pool: &PgPool, person: &PersonId) -> (i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM person_identities WHERE person_id = $1),
                (SELECT count(*) FROM identity_links WHERE person_id = $1)",
    )
    .bind(person.as_str())
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Carol's name and how many sessions she has.
async fn carols_row(pool: &PgPool, carol: &PersonId) -> (Option<String>, i64) {
    sqlx::query_as(
        "SELECT name, (SELECT count(*) FROM sessions WHERE person_id = $1)
         FROM people WHERE id = $1",
    )
    .bind(carol.as_str())
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Holds Carol's sessions, so an erasure of hers waits there: after it has replaced her row and
/// found her in no organization, before it ends her sessions and unlinks her accounts.
async fn hold_sessions(pool: &PgPool, carol: &PersonId) -> Transaction<'static, Postgres> {
    let mut holding = pool.begin().await.unwrap();
    let held = sqlx::query("SELECT 1 FROM sessions WHERE person_id = $1 FOR UPDATE")
        .bind(carol.as_str())
        .fetch_all(&mut *holding)
        .await
        .unwrap();
    assert!(!held.is_empty(), "Carol has no session to hold");
    holding
}

#[tokio::test]
async fn erasing_unlinks_every_account_and_ends_the_links_in_progress() {
    let (books, carol, _) = carol_gone().await;
    let accounts = books.accounts();
    // Her Google account, from signing in; her GitHub account, linked; and a link she started
    // and never finished.
    accounts
        .begin_link(&carol, SignInProvider::GitHub, "state-linked")
        .await
        .unwrap();
    let linked = accounts
        .finish_link(&carols_github(), "state-linked", &Closed)
        .await
        .unwrap();
    assert!(matches!(linked, Link::Linked { .. }), "{linked:?}");
    accounts
        .begin_link(&carol, SignInProvider::GitHub, "state-pending")
        .await
        .unwrap();
    assert_eq!(accounts_of(books.pool(), &carol).await, (2, 1));

    let Erasure::Erased(erased) = ending::erase_person(books.pool(), &carol).await.unwrap() else {
        panic!("Carol wasn't erased");
    };

    assert_eq!(erased.accounts, 2);
    assert_eq!(accounts_of(books.pool(), &carol).await, (0, 0));
    // Neither account signs her in, the pending link is gone, and no new one starts.
    for account in [google("google-carol", CAROL), carols_github()] {
        let signed = accounts.sign_in(&account, &Closed).await.unwrap();
        assert!(matches!(signed, SignIn::NotInvited { .. }), "{signed:?}");
    }
    assert_eq!(
        accounts
            .finish_link(&carols_github(), "state-pending", &Closed)
            .await
            .unwrap(),
        Link::Expired
    );
    accounts
        .begin_link(&carol, SignInProvider::GitHub, "state-after")
        .await
        .unwrap();
    assert_eq!(accounts_of(books.pool(), &carol).await, (0, 0));
}

#[tokio::test]
async fn a_link_finished_while_an_erasure_commits_links_nothing() {
    let (books, carol, _) = carol_gone().await;
    let accounts = books.accounts();
    accounts
        .begin_link(&carol, SignInProvider::GitHub, "state")
        .await
        .unwrap();
    let holding = hold_sessions(books.pool(), &carol).await;
    let pool = books.pool().clone();
    let erasing = {
        let carol = carol.clone();
        tokio::spawn(async move { ending::erase_person(&pool, &carol).await.unwrap() })
    };
    wait_for_a_lock_wait(books.pool()).await;
    // The link takes its row before the erasure reaches it, then waits for the erasure to let
    // go of Carol's row.
    let linking = {
        let accounts = books.accounts();
        tokio::spawn(async move {
            accounts
                .finish_link(&carols_github(), "state", &Closed)
                .await
                .unwrap()
        })
    };
    wait_for_lock_waits(books.pool(), 2).await;

    holding.rollback().await.unwrap();

    assert!(matches!(erasing.await.unwrap(), Erasure::Erased(_)));
    assert_eq!(linking.await.unwrap(), Link::Expired);
    assert_eq!(accounts_of(books.pool(), &carol).await, (0, 0));
    let signed = accounts.sign_in(&carols_github(), &Closed).await.unwrap();
    assert!(matches!(signed, SignIn::NotInvited { .. }), "{signed:?}");
}

#[tokio::test]
async fn a_sign_in_by_account_while_an_erasure_commits_finds_no_one() {
    let (books, carol, _) = carol_gone().await;
    let holding = hold_sessions(books.pool(), &carol).await;
    let pool = books.pool().clone();
    let erasing = {
        let carol = carol.clone();
        tokio::spawn(async move { ending::erase_person(&pool, &carol).await.unwrap() })
    };
    wait_for_a_lock_wait(books.pool()).await;
    // The sign-in finds Carol's account, and waits to refresh her name on her row.
    let signing_in = {
        let accounts = books.accounts();
        tokio::spawn(async move {
            accounts
                .sign_in(&google("google-carol", CAROL), &Closed)
                .await
                .unwrap()
        })
    };
    wait_for_lock_waits(books.pool(), 2).await;

    holding.rollback().await.unwrap();

    assert!(matches!(erasing.await.unwrap(), Erasure::Erased(_)));
    let signed = signing_in.await.unwrap();
    assert!(matches!(signed, SignIn::NotInvited { .. }), "{signed:?}");
    // Her row keeps its placeholder name, and she has no session.
    assert_eq!(
        carols_row(books.pool(), &carol).await,
        (Some(ERASED_NAME.to_owned()), 0)
    );
}

#[tokio::test]
async fn a_session_for_a_person_erased_since_their_sign_in_found_them_is_refused() {
    let (books, carol, _) = carol_gone().await;
    // A trigger that makes the sign-in wait after it has found Carol, as it starts her session,
    // while the test holds the advisory lock.
    sqlx::raw_sql(
        "CREATE FUNCTION pause_insert() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           PERFORM pg_advisory_xact_lock(1);
           RETURN NULL;
         END $$;
         CREATE TRIGGER pause BEFORE INSERT ON sessions
           FOR EACH STATEMENT EXECUTE FUNCTION pause_insert();",
    )
    .execute(books.pool())
    .await
    .unwrap();
    let mut holding = books.pool().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(1)")
        .execute(&mut *holding)
        .await
        .unwrap();
    let signing_in = {
        let accounts = books.accounts();
        tokio::spawn(async move {
            accounts
                .sign_in(&google("google-carol", CAROL), &Closed)
                .await
                .unwrap()
        })
    };
    wait_for_a_lock_wait(books.pool()).await;

    // The whole erasure commits between the two.
    assert!(matches!(
        ending::erase_person(books.pool(), &carol).await.unwrap(),
        Erasure::Erased(_)
    ));
    holding.rollback().await.unwrap();

    let signed = signing_in.await.unwrap();
    assert!(matches!(signed, SignIn::NotInvited { .. }), "{signed:?}");
    assert_eq!(
        carols_row(books.pool(), &carol).await,
        (Some(ERASED_NAME.to_owned()), 0)
    );
}

#[tokio::test]
async fn erasing_deletes_the_mail_to_their_email_and_leaves_an_alert_address_that_is_theirs() {
    let (books, carol, _) = carol_gone().await;
    let origin = Origin::parse("https://tidegate.example.test").unwrap();
    // An alert address that happens to be hers is the organization's: its confirmation mail is
    // to her email, and so is deleted, but the address stays until an admin changes it.
    allowed(
        books
            .tenant()
            .set_alert_address(&admin(), &email(CAROL), Some(&origin))
            .await,
    )
    .unwrap();
    allowed(
        books
            .tenant()
            .set_alert_address(&admin(), &email("team@example.test"), Some(&origin))
            .await,
    )
    .unwrap();
    allowed(
        books
            .tenant()
            .set_alert_address(&admin(), &email(CAROL), Some(&origin))
            .await,
    )
    .unwrap();

    let Erasure::Erased(erased) = ending::erase_person(books.pool(), &carol).await.unwrap() else {
        panic!("Carol wasn't erased");
    };

    assert_eq!(erased.mail, 2);
    let left: Vec<String> = sqlx::query_scalar("SELECT recipient FROM outbox")
        .fetch_all(books.pool())
        .await
        .unwrap();
    assert_eq!(left, ["team@example.test"]);
    let address: String = sqlx::query_scalar("SELECT address FROM alert_addresses")
        .fetch_one(books.pool())
        .await
        .unwrap();
    assert_eq!(address, CAROL);
}
