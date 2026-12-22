//! The `tidegate` binary's commands, run in-process over databases of the tests'
//! own: what each does, and what each refuses.

use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::routing::get;
use tidegate_domain::config::{DatabaseConfig, LoadConfig, ServerConfig};
use tidegate_domain::defaults::revisions;
use tidegate_domain::google::IdentityProvider;
use tidegate_domain::ids::{Email, OrganizationName, TenantId};
use tidegate_domain::num::Timestamp;
use tidegate_domain::site::Origin;
use tidegate_server::AppState;
use tidegate_server::cli::{
    self, CheckReadyError, Command, CreateOrganizationError, OrganizationSummary, Server,
    StartError,
};
use tidegate_server::deployment::{Additions, BoxError, BoxFuture, Deployment, Routes, Task};
use tidegate_server::retention::{self as cli_retention, OwnSetting};
use tidegate_store::accounts::find_or_make_person;
use tidegate_store::migrations::{Migrations, REQUIRED_VERSION, migrate_to};
use tidegate_store::organizations::Organization;
use tidegate_store::retention::Mode;
use tokio::sync::oneshot;

use crate::store_ledger_fixture::october;
use crate::store_migrations::EXTRA;
use crate::support::TestDatabase;

/// How to reach a test's database.
fn database_config(database: &TestDatabase) -> DatabaseConfig {
    DatabaseConfig {
        url: database.url(),
        pool_size: 2,
        timeout: Duration::from_secs(30),
    }
}

/// A database whose schema an older server left at version 4.
async fn old_database() -> TestDatabase {
    let database = TestDatabase::unmigrated().await;
    migrate_to(&database.pool, 4).await.unwrap();
    database
}

/// `serve`'s configuration over `database`, on a port the system picks, draining for `drain`.
fn server_config(database: &TestDatabase, drain: Duration) -> ServerConfig {
    ServerConfig {
        port: 0,
        database: database_config(database),
        load: LoadConfig::for_pool(2),
        origin: Origin::parse("http://127.0.0.1:8080").unwrap(),
        identity: IdentityProvider::google(
            "test.apps.googleusercontent.com".to_owned(),
            "x".to_owned(),
        ),
        github: None,
        github_app: None,
        mail: None,
        slack: None,
        shutdown_drain: drain,
        shutdown_timeout: Duration::from_secs(5),
        client_dir: None,
    }
}

/// The one organization the `tidegate` binary makes and acts on.
fn the_organization() -> TenantId {
    TenantId::default_organization()
}

/// `create-organization` as the binary runs it: the organization `name`, with its id, and its
/// admin by `admin`, at `now`.
async fn make(
    config: &DatabaseConfig,
    name: &str,
    admin: &str,
    now: Timestamp,
) -> Result<(), CreateOrganizationError> {
    cli::create_organization(config, &the_organization(), name, admin, None, now).await
}

fn now() -> Timestamp {
    Timestamp::try_from(october()).unwrap()
}

#[test]
fn parses_its_commands_and_refuses_anything_else() {
    let parse = |arguments: &[&str]| {
        let arguments: Vec<String> = arguments.iter().map(|&a| a.to_owned()).collect();
        Command::parse(&arguments)
    };
    assert_eq!(parse(&[]), Some(Command::Serve));
    assert_eq!(parse(&["serve"]), Some(Command::Serve));
    assert_eq!(parse(&["migrate"]), Some(Command::Migrate));
    assert_eq!(parse(&["check-ready"]), Some(Command::CheckReady));
    assert_eq!(
        parse(&["show-organization"]),
        Some(Command::ShowOrganization)
    );
    assert_eq!(parse(&["help"]), Some(Command::Help));
    assert_eq!(parse(&["--help"]), Some(Command::Help));
    assert_eq!(
        parse(&["create-organization", "Attune", "ada@example.test"]),
        Some(Command::CreateOrganization {
            name: "Attune".to_owned(),
            admin: "ada@example.test".to_owned(),
        })
    );
    assert_eq!(
        parse(&["set-retention", "30"]),
        Some(Command::SetRetention {
            keep: "30".to_owned(),
        })
    );
    assert_eq!(
        parse(&["purge-spend"]),
        Some(Command::PurgeSpend { dry_run: false })
    );
    assert_eq!(
        parse(&["purge-spend", "--dry-run"]),
        Some(Command::PurgeSpend { dry_run: true })
    );
    assert_eq!(
        parse(&["erase-person", "ada@example.test"]),
        Some(Command::ErasePerson {
            email: "ada@example.test".to_owned(),
            confirmed: false,
        })
    );
    assert_eq!(
        parse(&["erase-person", "--yes", "ada@example.test"]),
        Some(Command::ErasePerson {
            email: "ada@example.test".to_owned(),
            confirmed: true,
        })
    );
    for refused in [
        &["serve", "now"][..],
        &["erase-person", "--yes", "ada@example.test", "more"],
        &["migrate", "again"],
        &["create-organization", "Attune"],
        &["create-organization", "Attune", "ada@example.test", "more"],
        &["set-retention"],
        &["purge-spend", "--force"],
        &["Serve"],
    ] {
        assert_eq!(parse(refused), None, "{refused:?}");
    }
}

#[tokio::test]
async fn migrates_a_database_to_this_version_then_finds_it_current() {
    let database = TestDatabase::unmigrated().await;
    let config = database_config(&database);

    assert_eq!(
        cli::migrate(&config, &[], now()).await.unwrap(),
        [REQUIRED_VERSION]
    );
    assert_eq!(
        cli::migrate(&config, &[], now()).await.unwrap(),
        [REQUIRED_VERSION]
    );
    let versions: Vec<i32> =
        sqlx::query_scalar("SELECT version FROM schema_migrations ORDER BY version")
            .fetch_all(&database.pool)
            .await
            .unwrap();
    assert_eq!(versions, (1..=REQUIRED_VERSION).collect::<Vec<_>>());
}

#[tokio::test]
async fn makes_the_organization_with_its_admin_by_their_email_in_any_case() {
    let database = TestDatabase::new().await;
    let config = database_config(&database);

    make(&config, "Attune", "Ada@Example.TEST", now())
        .await
        .unwrap();
    let id = the_organization();
    assert_eq!(id.as_str(), "org_default");
    let (name,): (String,) = sqlx::query_as("SELECT name FROM tenants WHERE id = $1")
        .bind(id.as_str())
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(name, "Attune");
    let admins: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT p.email, m.role, p.created_at FROM memberships m
         JOIN people p ON p.id = m.person_id WHERE m.tenant_id = $1",
    )
    .bind(id.as_str())
    .fetch_all(&database.pool)
    .await
    .unwrap();
    assert_eq!(
        admins,
        [("ada@example.test".to_owned(), "admin".to_owned(), october())]
    );
    // It starts with every revision of the defaults, each meter recorded in its history, and
    // none of its own prices: the list prices are the deployment's.
    let defaults = revisions().unwrap();
    let meters = defaults
        .iter()
        .map(|revision| revision.meters.len())
        .sum::<usize>();
    let counted: (i64, i64, i64, i32) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM meters WHERE tenant_id = $1),
                (SELECT count(*) FROM prices WHERE tenant_id = $1),
                (SELECT count(*) FROM changes WHERE tenant_id = $1),
                (SELECT defaults FROM tenants WHERE id = $1)",
    )
    .bind(id.as_str())
    .fetch_one(&database.pool)
    .await
    .unwrap();
    let count = |n: usize| i64::try_from(n).unwrap();
    assert_eq!(
        counted,
        (
            count(meters),
            0,
            count(meters),
            i32::try_from(defaults.len()).unwrap()
        )
    );
}

#[tokio::test]
async fn refuses_a_second_organization_and_leaves_the_first_as_it_was() {
    let database = TestDatabase::new().await;
    let config = database_config(&database);
    make(&config, "Attune", "ada@example.test", now())
        .await
        .unwrap();
    let before: (String, i64, i64) = sqlx::query_as(
        "SELECT name, (SELECT count(*) FROM people), (SELECT count(*) FROM changes) FROM tenants",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();

    // Twice at once, as two operators might: the key on the organization's id lets neither
    // through, and neither leaves the admin it found or made.
    let (first, second) = tokio::join!(
        make(&config, "Beluga", "bea@example.test", now()),
        make(&config, "Attune", "ada@example.test", now()),
    );
    for refused in [first.unwrap_err(), second.unwrap_err()] {
        assert!(
            matches!(&refused, CreateOrganizationError::AlreadyMade { organization } if *organization == the_organization()),
            "{refused:?}"
        );
        assert_eq!(
            refused.to_string(),
            "this Tidegate already has the organization org_default, and holds one: show-organization shows it"
        );
    }
    let after: (String, i64, i64) = sqlx::query_as(
        "SELECT name, (SELECT count(*) FROM people), (SELECT count(*) FROM changes) FROM tenants",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(after, before);
}

#[tokio::test]
async fn makes_neither_the_organization_nor_its_admin_if_either_fails() {
    let database = TestDatabase::new().await;
    // A rule no organization named Doomed can pass, so the organization's insert fails after
    // its admin's person was made in the same transaction.
    sqlx::query("ALTER TABLE tenants ADD CONSTRAINT doomed CHECK (name <> 'Doomed')")
        .execute(&database.pool)
        .await
        .unwrap();

    let refused = make(
        &database_config(&database),
        "Doomed",
        "ada@example.test",
        now(),
    )
    .await
    .unwrap_err();

    assert!(
        matches!(refused, CreateOrganizationError::Making { .. }),
        "{refused:?}"
    );
    let people: i64 = sqlx::query_scalar("SELECT count(*) FROM people")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(people, 0);
}

#[tokio::test]
async fn makes_no_organization_on_an_old_schema_or_for_a_bad_name_or_email() {
    let old = old_database().await;
    let refused = make(&database_config(&old), "Attune", "ada@example.test", now())
        .await
        .unwrap_err();
    assert!(
        matches!(
            refused,
            CreateOrganizationError::OrganizationOldSchema { version: 4 }
        ),
        "{refused:?}"
    );
    assert_eq!(
        refused.to_string(),
        "The database's schema is version 4. Run `tidegate migrate` first."
    );

    let database = TestDatabase::new().await;
    let config = database_config(&database);
    let refused = make(&config, "", "ada@example.test", now())
        .await
        .unwrap_err();
    assert!(
        matches!(
            refused,
            CreateOrganizationError::OrganizationNameRefused { .. }
        ),
        "{refused:?}"
    );
    let refused = make(&config, "Attune", "not an email", now())
        .await
        .unwrap_err();
    assert!(
        matches!(refused, CreateOrganizationError::AdminEmailRefused { .. }),
        "{refused:?}"
    );
    let tenants: i64 = sqlx::query_scalar("SELECT count(*) FROM tenants")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(tenants, 0);
}

#[tokio::test]
async fn will_not_serve_a_schema_older_than_it_needs() {
    let old = old_database().await;
    let refused = Server::start(
        server_config(&old, Duration::ZERO),
        &(),
        std::future::pending(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(refused, StartError::StartOldSchema { version: 4, .. }),
        "{refused:?}"
    );
    assert_eq!(
        refused.to_string(),
        format!(
            "The database's schema is version 4, and this server needs {REQUIRED_VERSION}. Run `tidegate migrate` first."
        )
    );
}

#[tokio::test]
async fn serves_until_stopped_and_check_ready_says_whether_it_is_ready() {
    let database = TestDatabase::new().await;
    let (stop, stopped) = oneshot::channel::<()>();
    let server = Server::start(
        server_config(&database, Duration::from_secs(3)),
        &(),
        async move {
            match stopped.await {
                Ok(()) | Err(_) => {}
            }
        },
    )
    .await
    .unwrap();
    // It listens on every interface; check-ready asks over IPv4's loopback.
    let port = server.local_addr().unwrap().port();
    let served = tokio::spawn(server.serve());

    cli::check_ready(port).await.unwrap();

    // Asked to stop, it reports itself not ready while it drains.
    stop.send(()).unwrap();
    let draining = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match cli::check_ready(port).await {
                Ok(()) => tokio::task::yield_now().await,
                Err(error) => return error,
            }
        }
    })
    .await
    .expect("check-ready fails while the server drains");
    match &draining {
        CheckReadyError::NotReady { status, body, .. } => {
            assert_eq!((*status, body.as_str()), (503, "stopping"));
        }
        other @ (CheckReadyError::CheckClient { .. } | CheckReadyError::Unreachable { .. }) => {
            panic!("expected a 503 while draining, but got {other:?}")
        }
    }

    served.await.unwrap().unwrap();
    // Once it has stopped, nothing answers.
    let gone = cli::check_ready(port).await.unwrap_err();
    assert!(
        matches!(gone, CheckReadyError::Unreachable { .. }),
        "{gone:?}"
    );
}

/// A deployment that adds a sequence of migrations, a route, a task, and a command, and records
/// what of it ran.
#[derive(Default)]
struct Extra {
    /// Whether its task saw the server drain and finished.
    task_finished: Arc<AtomicBool>,
    /// Whether its command ran.
    command_ran: Arc<AtomicBool>,
    /// Whether its replacement for the server's `check-ready` ran.
    replacement_ran: Arc<AtomicBool>,
}

impl Deployment for Extra {
    fn migrations(&self) -> Vec<&'static Migrations> {
        vec![&EXTRA]
    }

    fn usage(&self) -> &'static str {
        "  hello                                   Say hello."
    }

    fn command<'a>(
        &'a self,
        arguments: &'a [String],
    ) -> Option<BoxFuture<'a, Result<(), BoxError>>> {
        match arguments {
            [command] if command == "hello" => Some(Box::pin(async {
                self.command_ran.store(true, Ordering::SeqCst);
                Ok(())
            })),
            // In place of the server's own `check-ready`, which would ask a server that isn't
            // running and fail.
            [command] if command == "check-ready" => Some(Box::pin(async {
                self.replacement_ran.store(true, Ordering::SeqCst);
                Ok(())
            })),
            [command] if command == "fail" => {
                Some(Box::pin(async { Err(BoxError::from("it failed")) }))
            }
            _ => None,
        }
    }

    fn serve<'a>(&'a self, state: &'a AppState) -> BoxFuture<'a, Result<Additions, BoxError>> {
        let draining = state.draining.clone();
        let finished = Arc::clone(&self.task_finished);
        Box::pin(async move {
            Ok(Additions {
                routes: Routes::new().route("/extra/hello", get(async || "hello")),
                tasks: vec![Task::new("the extra task", async move {
                    while !draining.is_draining() {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    finished.store(true, Ordering::SeqCst);
                })],
            })
        })
    }
}

#[tokio::test]
async fn migrates_a_deployments_own_sequence_after_tidegates() {
    let database = TestDatabase::unmigrated().await;
    let config = database_config(&database);

    assert_eq!(
        cli::migrate(&config, &[&EXTRA], now()).await.unwrap(),
        [REQUIRED_VERSION, 2]
    );
    assert_eq!(
        cli::migrate(&config, &[&EXTRA], now()).await.unwrap(),
        [REQUIRED_VERSION, 2]
    );
}

#[tokio::test]
async fn will_not_serve_a_deployments_schema_older_than_it_needs() {
    let database = TestDatabase::new().await;
    let refused = Server::start(
        server_config(&database, Duration::ZERO),
        &Extra::default(),
        std::future::pending(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        refused.to_string(),
        "The database's extra schema is version 0, and this server needs 2. Run `tidegate migrate` first."
    );
}

#[tokio::test]
async fn serves_a_deployments_routes_and_runs_its_tasks_until_it_stops() {
    let database = TestDatabase::new().await;
    EXTRA.migrate(&database.pool).await.unwrap();
    let deployment = Extra::default();
    let (stop, stopped) = oneshot::channel::<()>();
    let server = Server::start(
        server_config(&database, Duration::from_millis(50)),
        &deployment,
        async move {
            match stopped.await {
                Ok(()) | Err(_) => {}
            }
        },
    )
    .await
    .unwrap();
    let port = server.local_addr().unwrap().port();
    let served = tokio::spawn(server.serve());

    cli::check_ready(port).await.unwrap();
    let hello = reqwest::get(format!("http://127.0.0.1:{port}/extra/hello"))
        .await
        .unwrap();
    assert_eq!(hello.status().as_u16(), 200);
    assert_eq!(hello.text().await.unwrap(), "hello");
    assert!(!deployment.task_finished.load(Ordering::SeqCst));

    stop.send(()).unwrap();
    served.await.unwrap().unwrap();
    assert!(
        deployment.task_finished.load(Ordering::SeqCst),
        "the server waited for its task to finish"
    );
}

#[tokio::test]
async fn runs_a_deployments_own_commands_before_its_own_and_names_them_in_its_usage() {
    let deployment = Extra::default();
    let arguments =
        |given: &[&str]| -> Vec<String> { given.iter().map(|&a| a.to_owned()).collect() };

    assert_eq!(
        cli::main(&deployment, &arguments(&["hello"])).await,
        ExitCode::SUCCESS
    );
    assert!(deployment.command_ran.load(Ordering::SeqCst));
    assert_eq!(
        cli::main(&deployment, &arguments(&["fail"])).await,
        ExitCode::FAILURE
    );
    // It may replace one of the server's commands: its own runs, not the server's.
    assert_eq!(
        cli::main(&deployment, &arguments(&["check-ready"])).await,
        ExitCode::SUCCESS
    );
    assert!(deployment.replacement_ran.load(Ordering::SeqCst));
    // The server alone has no such command.
    assert_eq!(
        cli::main(&(), &arguments(&["hello"])).await,
        ExitCode::from(2)
    );
    assert_eq!(cli::usage(&()), cli::USAGE);
    let usage = cli::usage(&deployment);
    assert!(usage.starts_with(cli::USAGE), "{usage}");
    assert!(usage.ends_with("Say hello."), "{usage}");
}

#[tokio::test]
async fn shows_the_organization_with_its_admins_people_and_requests_this_month() {
    let database = TestDatabase::new().await;
    let config = database_config(&database);
    let made = Timestamp::try_from(october()).unwrap();
    let missing = cli::show_organization(&config, &the_organization(), made)
        .await
        .unwrap_err();
    assert_eq!(
        missing.to_string(),
        "there is no organization org_default: create-organization makes it"
    );
    make(&config, "Beluga\tWhales", "zoe@example.test", made)
        .await
        .unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "INSERT INTO people (id, email, name, created_at) VALUES ('user_bob', 'bob@example.test', NULL, 0);
         INSERT INTO memberships (tenant_id, person_id, role) VALUES ('{a}', 'user_bob', 'member');
         INSERT INTO reservations (tenant_id, id, app_id, environment, labels, reserved_at) VALUES
           ('{a}', 'september', NULL, 'production', '{{}}', {september}),
           ('{a}', 'first', NULL, 'production', '{{}}', {october}),
           ('{a}', 'second', NULL, 'production', '{{}}', {october} + 1000);
         INSERT INTO denials (tenant_id, denied_at) VALUES ('{a}', {september}), ('{a}', {october});",
        a = the_organization().as_str(),
        september = october() - 1,
        october = october(),
    )))
    .execute(&database.pool)
    .await
    .unwrap();

    let now = Timestamp::try_from(october() + 86_400_000).unwrap();
    let shown = cli::show_organization(&config, &the_organization(), now)
        .await
        .unwrap();

    assert_eq!(
        shown,
        OrganizationSummary {
            organization: Organization {
                id: the_organization(),
                name: OrganizationName::parse("Beluga\tWhales").unwrap(),
                purged_at: None,
            },
            admins: vec!["zoe@example.test".to_owned()],
            members: 2,
            requests_this_month: 3,
        }
    );
    assert_eq!(
        cli::organization_table(&shown),
        "field\tvalue\n\
         id\torg_default\n\
         name\tBeluga\\tWhales\n\
         admins\tzoe@example.test\n\
         people\t2\n\
         requests this month (UTC)\t3\n"
    );
}

#[tokio::test]
async fn shows_what_the_database_holds_with_its_control_characters_escaped() {
    let database = TestDatabase::new().await;
    let config = database_config(&database);
    let organization = the_organization();
    make(&config, "Beluga\u{9b}2K\u{202e}", "zoe@example.test", now())
        .await
        .unwrap();
    // An email from before the rule for one, which a new address would break.
    sqlx::query("UPDATE people SET email = $1")
        .bind("x\u{1b}[31m@a.b")
        .execute(&database.pool)
        .await
        .unwrap();

    let shown = cli::show_organization(&config, &organization, now())
        .await
        .unwrap();

    let table = cli::organization_table(&shown);
    assert!(
        table.contains("name\tBeluga\\u{9b}2K\\u{202e}\nadmins\tx\\u{1b}[31m@a.b\n"),
        "{table:?}"
    );
}

#[tokio::test]
async fn sets_the_organizations_retention_and_counts_then_purges_what_it_no_longer_keeps() {
    let database = TestDatabase::new().await;
    let config = database_config(&database);
    let made = Timestamp::try_from(october()).unwrap();
    let organization = the_organization();
    // Before the organization is made, there is nothing to set.
    let missing = cli::set_retention(&config, &organization, "30", made)
        .await
        .unwrap_err();
    assert_eq!(
        missing.to_string(),
        "there is no organization org_default: create-organization makes it"
    );
    make(&config, "Attune", "zoe@example.test", made)
        .await
        .unwrap();
    // Two reservations, one in October and one in December, charging no budget, and a denial
    // at each time.
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "INSERT INTO reservations (tenant_id, id, app_id, environment, labels, reserved_at) VALUES
           ('{t}', 'old', NULL, 'production', '{{}}', {october}),
           ('{t}', 'new', NULL, 'production', '{{}}', {december});
         INSERT INTO denials (tenant_id, denied_at) VALUES ('{t}', {october}), ('{t}', {december});",
        t = organization.as_str(),
        october = october(),
        december = october() + 61 * 86_400_000,
    )))
    .execute(&database.pool)
    .await
    .unwrap();
    // December 15: a 30-day window's cutoff is November 15, held to the start of last month in
    // every time zone, 14 hours before November 1.
    let now = Timestamp::try_from(october() + 75 * 86_400_000).unwrap();
    let policy = OwnSetting;

    // Until a retention is set, it keeps everything.
    let counted = cli::purge_spend(&config, &policy, now, Mode::DryRun)
        .await
        .unwrap();
    let table = cli_retention::purge_table(&counted);
    assert_eq!(
        table.lines().nth(1),
        Some("org_default\tforever\t-\t-\t-\t-\t-\t-")
    );

    cli::set_retention(&config, &organization, "30", now)
        .await
        .unwrap();
    for keep in ["0", "36526", "a month"] {
        assert!(
            cli::set_retention(&config, &organization, keep, now)
                .await
                .is_err(),
            "{keep}"
        );
    }

    let counted = cli::purge_spend(&config, &policy, now, Mode::DryRun)
        .await
        .unwrap();
    let november = october() + 31 * 86_400_000 - 14 * 3_600_000;
    let table = cli_retention::purge_table(&counted);
    assert_eq!(
        table.lines().collect::<Vec<_>>(),
        [
            "id\tcutoff\tkept since\treservations\tlines\tcharges\tspend rows\tdenials",
            &format!("org_default\t{november}\t-\t1\t0\t0\t0\t1"),
        ]
    );

    let purged = cli::purge_spend(&config, &policy, now, Mode::Delete)
        .await
        .unwrap();
    assert_eq!(purged.len(), 1);
    let left: Vec<String> = sqlx::query_scalar("SELECT id FROM reservations ORDER BY id")
        .fetch_all(&database.pool)
        .await
        .unwrap();
    assert_eq!(left, ["new"]);
    let denials: Vec<i64> = sqlx::query_scalar("SELECT denied_at FROM denials")
        .fetch_all(&database.pool)
        .await
        .unwrap();
    assert_eq!(denials, [october() + 61 * 86_400_000]);
}

#[tokio::test]
async fn erases_a_person_whose_email_on_file_is_older_than_the_rule_and_all_it_was_sent() {
    let database = TestDatabase::new().await;
    let config = database_config(&database);
    for statement in [
        "INSERT INTO people (id, email, created_at) VALUES ('user_old', 'b\u{f6}@example.test', 0)",
        "INSERT INTO outbox (recipient, subject, body, kind, created_at, due_at)
         VALUES ('b\u{f6}@example.test', 's', 'b', 'invitation', 0, 0)",
    ] {
        sqlx::query(statement)
            .execute(&database.pool)
            .await
            .unwrap();
    }
    assert!(Email::parse("b\u{f6}@example.test").is_err());

    let erased = cli::erase_person(&config, "B\u{d6}@example.test", true)
        .await
        .unwrap();

    assert_eq!(erased.mail, 1);
    let left: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM people WHERE email LIKE 'b%')
              + (SELECT count(*) FROM outbox)",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn erases_a_person_only_once_confirmed_and_only_outside_the_organization() {
    let database = TestDatabase::new().await;
    let config = database_config(&database);
    make(&config, "Attune\u{9b}2K", "zoe@example.test", now())
        .await
        .unwrap();
    // Someone the organization had, and removed: a person in no organization.
    let mut transaction = database.pool.begin().await.unwrap();
    find_or_make_person(
        &mut transaction,
        &Email::parse("max@example.test").unwrap(),
        now(),
    )
    .await
    .unwrap();
    transaction.commit().await.unwrap();

    // A member is refused, naming the organization; so is an email no one has, and one
    // without --yes.
    let member = cli::erase_person(&config, "Zoe@Example.test", true)
        .await
        .unwrap_err();
    assert!(
        member.to_string().contains("Attune\\u{9b}2K (org_default)"),
        "{member}"
    );
    assert!(
        cli::erase_person(&config, "nobody@example.test", true)
            .await
            .is_err()
    );
    let unconfirmed = cli::erase_person(&config, "max@example.test", false)
        .await
        .unwrap_err();
    assert!(unconfirmed.to_string().contains("--yes"), "{unconfirmed}");

    let erased = cli::erase_person(&config, "Max@example.test", true)
        .await
        .unwrap();

    assert!(erased.email.as_str().ends_with("@deleted.invalid"));
    assert_eq!(
        cli::erased_table(&erased),
        "changed\tcount\nsessions ended\t0\naccounts unlinked\t0\nmails deleted\t0\nSlack posts deleted\t0\nhistory changes\t0\n"
    );
    let people: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT email, name FROM people ORDER BY email")
            .fetch_all(&database.pool)
            .await
            .unwrap();
    assert_eq!(
        people,
        [
            (
                erased.email.as_str().to_owned(),
                Some("Deleted person".to_owned())
            ),
            ("zoe@example.test".to_owned(), None),
        ]
    );
    // His email is no one's now.
    assert!(
        cli::erase_person(&config, "max@example.test", true)
            .await
            .is_err()
    );
}
