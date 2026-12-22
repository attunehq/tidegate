//! The `tidegate` binary's commands: `serve` (the default), `migrate`,
//! `create-organization <name> <admin email>`, `show-organization`, `set-retention
//! <days|forever>`, `purge-spend [--dry-run]`, `erase-person [--yes] <email>`, `check-ready`, and
//! `help`.
//!
//! A Tidegate of this binary holds one organization, whose id is fixed
//! ([`TenantId::default_organization`]): `create-organization` makes it, and the commands that act
//! on an organization act on it, so none takes an organization's id. The functions they run take
//! the organization they act on, so another binary may run them on organizations of its own.
//!
//! Each command is a function of its configuration here, so the tests run it in-process. [`main`]
//! is the binary: it reads the environment, runs the command the arguments name, with whatever a
//! [`Deployment`] adds, and turns its outcome into an exit code. The `tidegate` binary (`main.rs`)
//! is [`main`] with nothing added; another binary is [`main`] with its own [`Deployment`].

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::time::Duration;

use axum::Router;
use snafu::{OptionExt, ResultExt, Snafu};
use tidegate_domain::InvalidValue;
use tidegate_domain::config::{ConfigError, DatabaseConfig, ServerConfig};
use tidegate_domain::defaults::{default_meters, default_prices, revisions};
use tidegate_domain::github::{GitHubAccount, GitHubProvider};
use tidegate_domain::ids::{Email, GitHubLogin, OrganizationName, TenantId};
use tidegate_domain::model::Keep;
use tidegate_domain::num::{KeepDays, Timestamp};
use tidegate_domain::rules::calendar::month_holding;
use tidegate_store::accounts::{self, AccountsError};
use tidegate_store::clock::Clock;
use tidegate_store::defaults::{self, DefaultsError};
use tidegate_store::ending::{self, EndingError, Erasure};
use tidegate_store::migrations::{MigrationError, Migrations, REQUIRED_VERSION, TIDEGATE};
use tidegate_store::organizations::{self, Organization};
use tidegate_store::pool::{self, ConnectError};
use tidegate_store::retention::{self, Mode, RetentionError};
use tokio::net::TcpListener;

use crate::deployment::{Additions, BoxError, Deployment, Task};
use crate::github::{self, GitHubExchangeError};
use crate::log::{ErrorCause, Log, fields, lifecycle};
use crate::mail::{self, Mailer, Smtp, SmtpError};
use crate::outside::Outside;
use crate::retention::{PurgeAllError, RetentionPolicy, TenantPurge, purge_table, purge_task};
use crate::shutdown::Stopping;
use crate::slack;
use crate::web::{WebApp, WebError};
use crate::{AppState, ServeError, bind, config, github_app, google, router_with, shutdown};

/// What the arguments ask for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Serve Tidegate on `PORT`.
    Serve,
    /// Apply the migrations this version needs, then exit.
    Migrate,
    /// Make the organization with its first admin, and print its id.
    CreateOrganization {
        /// The organization's name.
        name: String,
        /// The admin's email, or `@` and their GitHub login, as given.
        admin: String,
    },
    /// Print the organization, with its admins, its size, and its requests this month.
    ShowOrganization,
    /// Set how long the organization keeps its spend.
    SetRetention {
        /// A number of days, or `forever`, as given.
        keep: String,
    },
    /// Delete the spend the organization no longer keeps, or with `dry_run`, count it.
    PurgeSpend {
        /// Count, and delete nothing.
        dry_run: bool,
    },
    /// Erase a person who is not in the organization.
    ErasePerson {
        /// Their email, as given.
        email: String,
        /// Whether `--yes` confirmed it: without it, nothing changes.
        confirmed: bool,
    },
    /// Ask a running server's `/ready` whether it is ready, for a container's health check.
    CheckReady,
    /// Print the usage.
    Help,
}

/// The usage, as `help` prints it.
pub const USAGE: &str = "Usage: tidegate [command]

  serve                                   Serve Tidegate on PORT (the default).
  migrate                                 Apply the database migrations this version needs,
                                          then exit.
  create-organization <name> <admin email | @GitHub login>
                                          Make this Tidegate's organization, with the person with
                                          that email as its first admin, and print its id,
                                          org_default. They sign in with the Google account that
                                          holds the email. Given @ and a GitHub login instead,
                                          they sign in with that GitHub account, which GitHub is
                                          asked for by its login. A Tidegate holds one
                                          organization, so once it has it, this is refused.
  show-organization                       Print the organization, a field and its value a line,
                                          tab-separated: its id, name, admins' emails, how many
                                          people are in it, and how many requests it made this
                                          calendar month (UTC).
  set-retention <days|forever>            Set how many days of spend the organization keeps
                                          (1 to 36525), or keep it all (forever, the default).
                                          Shortening it deletes spend at the next purge, which
                                          can't be brought back.
  purge-spend [--dry-run]                 Delete the reservations and denials the organization no
                                          longer keeps, as `serve` does every hour, and print what
                                          went, tab-separated. With --dry-run, count them and
                                          delete nothing.
  erase-person [--yes] <email>
                                          Erase the person with that email, who must not be in
                                          the organization: replace their name, email, and
                                          sign-in accounts with placeholders, end their sessions,
                                          and replace their email in the organization's history.
                                          It can't be undone, so without --yes it changes nothing.
  check-ready                             Ask the server on PORT whether it is ready, and exit 0
                                          if it is.";

impl Command {
    /// The command the arguments (after the program's name) ask for, or `None` for an unknown
    /// command or wrong arguments. No arguments is `serve`.
    pub fn parse(arguments: &[String]) -> Option<Self> {
        match arguments {
            [] => Some(Self::Serve),
            [command] => match command.as_str() {
                "serve" => Some(Self::Serve),
                "migrate" => Some(Self::Migrate),
                "show-organization" => Some(Self::ShowOrganization),
                "check-ready" => Some(Self::CheckReady),
                "purge-spend" => Some(Self::PurgeSpend { dry_run: false }),
                "help" | "--help" => Some(Self::Help),
                _ => None,
            },
            [command, flag] if command == "purge-spend" && flag == "--dry-run" => {
                Some(Self::PurgeSpend { dry_run: true })
            }
            [command, rest @ ..] if command == "erase-person" => {
                confirmed(rest).map(|(email, confirmed)| Self::ErasePerson { email, confirmed })
            }
            [command, keep] if command == "set-retention" => {
                Some(Self::SetRetention { keep: keep.clone() })
            }
            [command, name, admin] if command == "create-organization" => {
                Some(Self::CreateOrganization {
                    name: name.clone(),
                    admin: admin.clone(),
                })
            }
            _ => None,
        }
    }
}

/// A command's one argument, and whether `--yes` came before it.
fn confirmed(arguments: &[String]) -> Option<(String, bool)> {
    match arguments {
        [flag, argument] if flag == "--yes" => Some((argument.clone(), true)),
        [argument] if !argument.starts_with('-') => Some((argument.clone(), false)),
        _ => None,
    }
}

/// The usage, with `deployment`'s commands after the server's.
pub fn usage(deployment: &dyn Deployment) -> String {
    match deployment.usage() {
        "" => USAGE.to_owned(),
        added => format!("{USAGE}\n{added}"),
    }
}

/// The binary: runs the command `arguments` (after the program's name) name, the server's own or
/// else `deployment`'s, and returns the exit code. A command that fails prints `ERROR: <message
/// and its causes>` on stderr and exits 1; an unknown command or wrong arguments print the usage
/// on stderr and exit 2.
pub async fn main(deployment: &dyn Deployment, arguments: &[String]) -> ExitCode {
    // The deployment's commands come first, so it can replace one of the server's: one that
    // must also delete or refuse by the deployment's own rows, say.
    let outcome: Result<(), BoxError> = if let Some(command) = deployment.command(arguments) {
        command.await
    } else if let Some(command) = Command::parse(arguments) {
        run(command, deployment).await.map_err(BoxError::from)
    } else {
        eprintln!("{}", usage(deployment));
        return ExitCode::from(2);
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // Plain text on stderr, which a script reading stdout (the JSON log lines, or
            // `create-organization`'s id alone) never sees: the whole cause chain, as a
            // request's log line gives it, not only the outermost message.
            eprintln!("ERROR: {}", ErrorCause::of(error.as_ref()).0);
            ExitCode::FAILURE
        }
    }
}

/// Why one of the server's commands failed. Each says only what its own error says.
#[derive(Debug, Snafu)]
pub enum RunError {
    /// The environment is missing a variable, or holds a malformed one.
    #[snafu(transparent)]
    Config {
        /// The failure.
        source: ConfigError,
    },
    /// The signal handlers couldn't be installed.
    #[snafu(display("could not listen for SIGTERM and SIGINT"))]
    Signals {
        /// The failure.
        source: io::Error,
    },
    /// `serve` couldn't start.
    #[snafu(transparent)]
    Start {
        /// The failure.
        source: StartError,
    },
    /// `serve` failed.
    #[snafu(transparent)]
    Serve {
        /// The failure.
        source: ServeError,
    },
    /// `migrate` failed.
    #[snafu(transparent)]
    Migrate {
        /// The failure.
        source: MigrateError,
    },
    /// The HTTP client a command reaches GitHub with couldn't be made.
    #[snafu(display("could not make the HTTP client"))]
    HttpClient {
        /// The failure.
        source: reqwest::Error,
    },
    /// `create-organization` failed.
    #[snafu(transparent)]
    CreateOrganization {
        /// The failure.
        source: CreateOrganizationError,
    },
    /// `show-organization` failed.
    #[snafu(transparent)]
    ShowOrganization {
        /// The failure.
        source: ShowOrganizationError,
    },
    /// `set-retention` or `purge-spend` failed.
    #[snafu(transparent)]
    Retention {
        /// The failure.
        source: RetentionCommandError,
    },
    /// `erase-person` failed.
    #[snafu(transparent)]
    Ending {
        /// The failure.
        source: EndingCommandError,
    },
    /// `check-ready` found the server not ready.
    #[snafu(transparent)]
    CheckReady {
        /// The failure.
        source: CheckReadyError,
    },
}

/// Runs one of the server's commands, with what `deployment` adds, reading its configuration
/// from the environment.
async fn run(command: Command, deployment: &dyn Deployment) -> Result<(), RunError> {
    match command {
        Command::Serve => {
            let config = config::server_config()?;
            let stop = shutdown::signals().context(SignalsSnafu)?;
            Server::start(config, deployment, stop)
                .await?
                .serve()
                .await?;
        }
        Command::Migrate => {
            migrate(
                &config::database_config()?,
                &deployment.migrations(),
                Clock::system().now(),
            )
            .await?;
        }
        Command::CreateOrganization { name, admin } => {
            // Only an admin named by GitHub login needs GitHub, which the server's configuration
            // says how to reach.
            let github = if admin.starts_with('@') {
                let config = config::server_config()?;
                let http = google::http_client().context(HttpClientSnafu)?;
                config.github.map(|github| (http, github))
            } else {
                None
            };
            let id = TenantId::default_organization();
            create_organization(
                &config::database_config()?,
                &id,
                &name,
                &admin,
                github.as_ref().map(|(http, github)| (http, github)),
                Clock::system().now(),
            )
            .await?;
            // The id alone on stdout, for a script to read; the log line saying more went to
            // stderr.
            println!("{}", id.as_str());
        }
        Command::ShowOrganization => {
            let shown = show_organization(
                &config::database_config()?,
                &TenantId::default_organization(),
                Clock::system().now(),
            )
            .await?;
            print!("{}", organization_table(&shown));
        }
        Command::SetRetention { keep } => {
            set_retention(
                &config::database_config()?,
                &TenantId::default_organization(),
                &keep,
                Clock::system().now(),
            )
            .await?;
        }
        Command::PurgeSpend { dry_run } => {
            let mode = if dry_run { Mode::DryRun } else { Mode::Delete };
            let purges = purge_spend(
                &config::database_config()?,
                deployment.retention().as_ref(),
                Clock::system().now(),
                mode,
            )
            .await?;
            print!("{}", purge_table(&purges));
        }
        Command::ErasePerson { email, confirmed } => {
            let erased = erase_person(&config::database_config()?, &email, confirmed).await?;
            print!("{}", erased_table(&erased));
        }
        Command::CheckReady => check_ready(config::port_config()?).await?,
        Command::Help => println!("{}", usage(deployment)),
    }
    Ok(())
}

/// Why `serve` couldn't start.
#[derive(Debug, Snafu)]
pub enum StartError {
    /// The pool couldn't be made.
    #[snafu(display("could not make the database pool"))]
    StartPool {
        /// The failure.
        source: ConnectError,
    },
    /// The schema's version couldn't be read.
    #[snafu(display("could not read the database's schema version"))]
    StartSchema {
        /// The failure.
        source: MigrationError,
    },
    /// A schema is older than this server needs.
    #[snafu(display(
        "The database's {label} is version {version}, and this server needs {required}. Run `tidegate migrate` first."
    ))]
    StartOldSchema {
        /// How messages name the schema: `schema` for Tidegate's.
        label: String,
        /// The schema's version.
        version: i32,
        /// The version this server needs.
        required: i32,
    },
    /// The web app's build couldn't be read.
    #[snafu(display("could not load the web app"))]
    StartWeb {
        /// The failure.
        source: WebError,
    },
    /// The identity provider's HTTP client couldn't be built.
    #[snafu(display("could not build the HTTP client for sign-in"))]
    StartHttpClient {
        /// The failure.
        source: reqwest::Error,
    },
    /// The mailer couldn't be made from `SMTP_HOST` and `MAIL_FROM`.
    #[snafu(display("could not make the mailer"))]
    StartMailer {
        /// The failure.
        source: SmtpError,
    },
    /// What the deployment adds to `serve` couldn't be made.
    #[snafu(display("could not start the deployment's routes and tasks"))]
    StartDeployment {
        /// The failure.
        source: BoxError,
    },
    /// The port couldn't be listened on.
    #[snafu(display("could not start serving"))]
    StartBind {
        /// The failure.
        source: ServeError,
    },
}

/// A server that has checked the schemas and is listening, but not yet serving, with its routes
/// and its deployment's, its deployment's tasks, and what will stop it.
pub struct Server<S> {
    listener: TcpListener,
    state: AppState,
    app: Router,
    tasks: Vec<Task>,
    stopping: Stopping,
    stop: S,
}

impl<S> std::fmt::Debug for Server<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("listener", &self.listener)
            .field("tasks", &self.tasks)
            .field("stopping", &self.stopping)
            .finish_non_exhaustive()
    }
}

impl<S: Future<Output = ()> + Send> Server<S> {
    /// Starts the server `config` describes, with what `deployment` adds, to serve until `stop`
    /// finishes: makes the pool, refuses a schema older than this version needs (Tidegate's, or
    /// any of the deployment's), loads the web app if one is configured, sets the load gate
    /// before the pool, holds the deployment's
    /// sign-in and admission policies, makes the deployment's routes and tasks and builds the
    /// router with them, and listens on the port on every interface.
    ///
    /// `stop` is taken here, not when serving, so whatever it listens for is listened for from
    /// before the server starts: the process's signal handlers ([`crate::shutdown::signals`])
    /// are installed by then, and a SIGTERM that arrives while the schema is checked stops the
    /// server as soon as it serves. Without a handler, the process is the container's first,
    /// which the kernel would let ignore SIGTERM until it was killed.
    pub async fn start(
        config: ServerConfig,
        deployment: &dyn Deployment,
        stop: S,
    ) -> Result<Self, StartError> {
        let pool = pool::connect(&config.database).context(StartPoolSnafu)?;
        let added = deployment.migrations();
        for migrations in std::iter::once(&TIDEGATE).chain(added.iter().copied()) {
            let version = migrations.version(&pool).await.context(StartSchemaSnafu)?;
            if version < migrations.required {
                return StartOldSchemaSnafu {
                    label: migrations.label(),
                    version,
                    required: migrations.required,
                }
                .fail();
            }
        }
        let web = config
            .client_dir
            .as_deref()
            .map(WebApp::load)
            .transpose()
            .context(StartWebSnafu)?;
        let http = google::http_client().context(StartHttpClientSnafu)?;
        let mailer = config
            .mail
            .as_ref()
            .map(Smtp::new)
            .transpose()
            .context(StartMailerSnafu)?
            .map(Mailer::new);
        let state = AppState::new(
            pool,
            config.database.timeout,
            Clock::system(),
            config.origin,
            config.identity,
            http,
            web,
        )
        .with_load(&config.load)
        .with_github(config.github)
        .with_github_app(config.github_app)
        .with_mail(mailer.clone())
        .with_slack(config.slack)
        .with_migrations(&added)
        .with_sign_in_policy(deployment.sign_in_policy())
        .with_admission(deployment.admission());
        let Additions { routes, mut tasks } = deployment
            .serve(&state)
            .await
            .context(StartDeploymentSnafu)?;
        tasks.push(Task::new(
            "the retention purge",
            purge_task(state.clone(), deployment.retention()),
        ));
        tasks.push(Task::new(
            "the outboxes' cleaner",
            mail::cleaner_task(state.clone()),
        ));
        if let Some(app) = state.github_app.clone() {
            tasks.push(Task::new(
                "the GitHub App's worker",
                github_app::worker_task(state.clone(), app),
            ));
            tasks.push(Task::new(
                "the GitHub App's cleaner",
                github_app::cleaner_task(state.clone()),
            ));
        }
        if state.mail.is_some() || state.slack.is_some() {
            tasks.push(Task::new(
                "the check of budget alerts",
                mail::alerts_task(state.clone()),
            ));
        }
        if let Some(mailer) = mailer {
            tasks.push(Task::new(
                "the mail sender",
                mail::sender_task(state.clone(), mailer),
            ));
        }
        if state.slack.is_some() {
            tasks.push(Task::new(
                "the Slack sender",
                slack::sender_task(state.clone()),
            ));
        }
        // Built before listening, so a route of the deployment's at an address and method one of
        // the server's answers stops the server here, as axum refuses it, before it takes a
        // connection.
        let app = router_with(state.clone(), routes);
        let listener = bind(config.port).await.context(StartBindSnafu)?;
        Ok(Self {
            listener,
            state,
            app,
            tasks,
            stopping: Stopping {
                drain: config.shutdown_drain,
                timeout: config.shutdown_timeout,
            },
            stop,
        })
    }

    /// Where the server listens.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Serves the server's routes and the deployment's, with the reconciling job and the
    /// deployment's tasks, until its `stop` finishes, then drains and stops ([`crate::serve`]).
    pub async fn serve(self) -> Result<(), ServeError> {
        crate::serve(
            self.listener,
            self.app,
            &self.state,
            self.tasks,
            self.stopping,
            self.stop,
        )
        .await
    }
}

/// Why `migrate` failed.
#[derive(Debug, Snafu)]
pub enum MigrateError {
    /// The pool couldn't be made.
    #[snafu(display("could not make the database pool"))]
    MigratePool {
        /// The failure.
        source: ConnectError,
    },
    /// Reading the version or applying a migration failed.
    #[snafu(display("could not migrate the database"))]
    Migrating {
        /// The failure.
        source: MigrationError,
    },
    /// A revision of the defaults breaks a meter's or price's value rules: a fault in this build.
    #[snafu(display("a revision of the defaults is refused"))]
    MigrateDefaultsRefused {
        /// The rule it broke.
        source: InvalidValue,
    },
    /// Giving organizations the defaults failed.
    #[snafu(display("could not give organizations the defaults"))]
    GivingDefaults {
        /// The failure.
        source: AccountsError,
    },
    /// Writing the default meters and list prices failed, or this build would remove one.
    #[snafu(display("could not write the list prices"))]
    WritingDefaults {
        /// The failure.
        source: DefaultsError,
    },
}

/// `migrate`: applies the migrations this version needs, Tidegate's and then each of a
/// deployment's `added` sequences, in order, logs what it did to each, then writes the default
/// meters and their list prices ([`defaults::write_defaults`]), then gives every organization each
/// revision of the default meters it hasn't had, at `now` ([`accounts::give_defaults`]), and logs
/// what each did. Returns each sequence's version after, Tidegate's first. A failure stops it
/// there, leaving the sequences after it as they were, and the defaults unwritten or ungiven.
pub async fn migrate(
    database: &DatabaseConfig,
    added: &[&'static Migrations],
    now: Timestamp,
) -> Result<Vec<i32>, MigrateError> {
    let defaults = revisions().context(MigrateDefaultsRefusedSnafu)?;
    let default_meters = default_meters().context(MigrateDefaultsRefusedSnafu)?;
    let list_prices = default_prices().context(MigrateDefaultsRefusedSnafu)?;
    let pool = pool::connect(database).context(MigratePoolSnafu)?;
    let mut versions = Vec::new();
    for migrations in std::iter::once(&TIDEGATE).chain(added.iter().copied()) {
        let before = migrations.version(&pool).await.context(MigratingSnafu)?;
        let after = migrations.migrate(&pool).await.context(MigratingSnafu)?;
        let label = migrations.label();
        let message = if before == after {
            format!("The database's {label} is already version {after}.")
        } else {
            format!("Migrated the database's {label} from version {before} to {after}.")
        };
        lifecycle(
            &message,
            fields([("from", before.into()), ("to", after.into())]),
        );
        versions.push(after);
    }
    let written = defaults::write_defaults(&pool, &default_meters, &list_prices, now)
        .await
        .context(WritingDefaultsSnafu)?;
    lifecycle(
        &format!(
            "Synced list prices: {} default meters and {} prices added or updated, {} budgets queued for reconciliation.",
            written.meters, written.prices, written.budgets
        ),
        fields([
            ("meters", written.meters.into()),
            ("prices", written.prices.into()),
            ("budgets", written.budgets.into()),
        ]),
    );
    let given = accounts::give_defaults(&pool, &defaults, now)
        .await
        .context(GivingDefaultsSnafu)?;
    let revision = defaults.len();
    let message = match given {
        0 => format!("Every organization has revision {revision} of the defaults."),
        1 => format!("Brought 1 organization up to revision {revision} of the defaults."),
        _ => format!("Brought {given} organizations up to revision {revision} of the defaults."),
    };
    lifecycle(
        &message,
        fields([
            ("organizations", given.into()),
            ("revision", revision.into()),
        ]),
    );
    pool.close().await;
    Ok(versions)
}

/// Why `create-organization` failed.
#[derive(Debug, Snafu)]
pub enum CreateOrganizationError {
    /// The name breaks the organization name's rule.
    #[snafu(display("the organization's name is refused"))]
    OrganizationNameRefused {
        /// The rule it broke.
        source: InvalidValue,
    },
    /// The email breaks the email's rule.
    #[snafu(display("the admin's email is refused"))]
    AdminEmailRefused {
        /// The rule it broke.
        source: InvalidValue,
    },
    /// The GitHub login, after its `@`, breaks the login's rule.
    #[snafu(display("the admin's GitHub login is refused"))]
    AdminLoginRefused {
        /// The rule it broke.
        source: InvalidValue,
    },
    /// The admin is named by GitHub login, and this deployment doesn't sign people in with
    /// GitHub.
    #[snafu(display(
        "this Tidegate doesn't sign people in with GitHub: set GITHUB_CLIENT_ID and GITHUB_CLIENT_SECRET, or name the admin by email"
    ))]
    AdminGitHubOff,
    /// GitHub couldn't say whose account the login is.
    #[snafu(display("GitHub couldn't say whose account @{login} is"))]
    AdminGitHubUnavailable {
        /// The login.
        login: GitHubLogin,
        /// The failure.
        source: GitHubExchangeError,
    },
    /// GitHub has no person's account with the login.
    #[snafu(display("GitHub has no person's account named @{login}"))]
    AdminGitHubNotFound {
        /// The login.
        login: GitHubLogin,
    },
    /// A revision of the defaults breaks a meter's or price's value rules: a fault in this
    /// build.
    #[snafu(display("a revision of the defaults is refused"))]
    DefaultsRefused {
        /// The rule it broke.
        source: InvalidValue,
    },
    /// The pool couldn't be made.
    #[snafu(display("could not make the database pool"))]
    OrganizationPool {
        /// The failure.
        source: ConnectError,
    },
    /// The schema's version couldn't be read.
    #[snafu(display("could not read the database's schema version"))]
    OrganizationSchema {
        /// The failure.
        source: MigrationError,
    },
    /// The schema is older than this version needs.
    #[snafu(display("The database's schema is version {version}. Run `tidegate migrate` first."))]
    OrganizationOldSchema {
        /// The schema's version.
        version: i32,
    },
    /// Its transaction couldn't begin or commit.
    #[snafu(display("could not make the organization while {doing}"))]
    OrganizationTransaction {
        /// What the command was doing: `beginning` or `committing`.
        doing: &'static str,
        /// The failure.
        source: sqlx::Error,
    },
    /// There is already an organization with the id: for the `tidegate` binary, this Tidegate
    /// already has its organization, and holds no other.
    #[snafu(display(
        "this Tidegate already has the organization {organization}, and holds one: show-organization shows it"
    ))]
    AlreadyMade {
        /// Its id.
        organization: TenantId,
    },
    /// Making the organization, or finding or making its admin, failed.
    #[snafu(display("could not make the organization"))]
    Making {
        /// The failure.
        source: AccountsError,
    },
}

/// The person an organization is made with as its admin, as `create-organization` names them.
enum Admin {
    /// By email.
    Email(Email),
    /// By the GitHub account GitHub found for the login given.
    GitHub(GitHubAccount),
}

/// `create-organization`: makes the organization `id`, named `name`, with its admin, made if no
/// person is them, and every revision of the defaults given ([`revisions`]), at `now`, in one
/// transaction, so a failure leaves none of them, and logs it on stderr. An organization that
/// already has `id` is left as it is, and the admin unmade
/// ([`CreateOrganizationError::AlreadyMade`]): the `tidegate` binary makes only
/// [`TenantId::default_organization`], so this is what keeps it to one. The admin is the person
/// whose email is `admin` (in any case), or, for `@` and a GitHub login, the person who signs in
/// with that GitHub account, which `github` is asked for first (`None` when the deployment
/// doesn't sign people in with GitHub, which refuses a login).
pub async fn create_organization(
    database: &DatabaseConfig,
    id: &TenantId,
    name: &str,
    admin: &str,
    github: Option<(&Outside, &GitHubProvider)>,
    now: Timestamp,
) -> Result<(), CreateOrganizationError> {
    // Each is checked before the database is touched. An email or a login holds no capitals, and
    // people type theirs with them, so each is lowercased first.
    let organization = OrganizationName::parse(name).context(OrganizationNameRefusedSnafu)?;
    let admin = match admin.strip_prefix('@') {
        None => Admin::Email(Email::parse(&admin.to_lowercase()).context(AdminEmailRefusedSnafu)?),
        Some(login) => {
            let login =
                GitHubLogin::parse(&login.to_lowercase()).context(AdminLoginRefusedSnafu)?;
            let Some((http, github)) = github else {
                return AdminGitHubOffSnafu.fail();
            };
            let account = github::find_account(http, github, &login).await.context(
                AdminGitHubUnavailableSnafu {
                    login: login.clone(),
                },
            )?;
            Admin::GitHub(account.context(AdminGitHubNotFoundSnafu { login })?)
        }
    };
    let defaults = revisions().context(DefaultsRefusedSnafu)?;
    let pool = pool::connect(database).context(OrganizationPoolSnafu)?;
    let version = TIDEGATE
        .version(&pool)
        .await
        .context(OrganizationSchemaSnafu)?;
    if version < REQUIRED_VERSION {
        return OrganizationOldSchemaSnafu { version }.fail();
    }
    // Dropping the transaction on an error rolls it back.
    let mut transaction = pool
        .begin()
        .await
        .context(OrganizationTransactionSnafu { doing: "beginning" })?;
    let person = match &admin {
        Admin::Email(email) => accounts::find_or_make_person(&mut transaction, email, now)
            .await
            .context(MakingSnafu)?,
        Admin::GitHub(account) => {
            accounts::find_or_make_github_person(&mut transaction, account, now)
                .await
                .context(MakingSnafu)?
                .id
        }
    };
    let named = match &admin {
        Admin::Email(email) => email.as_str().to_owned(),
        Admin::GitHub(account) => format!("@{}", account.login),
    };
    match accounts::create_organization(
        &mut transaction,
        id,
        &organization,
        &person,
        &defaults,
        now,
    )
    .await
    {
        Ok(()) => {}
        // Dropping the transaction rolls back the admin it made.
        Err(AccountsError::OrganizationExists { organization }) => {
            return AlreadyMadeSnafu { organization }.fail();
        }
        Err(error) => return Err(error).context(MakingSnafu),
    }
    transaction
        .commit()
        .await
        .context(OrganizationTransactionSnafu {
            doing: "committing",
        })?;
    // On stderr: stdout holds the id alone, for a script to read.
    Log::stderr().lifecycle(
        &format!(
            "Made the organization {name}, {}, with {named} as its admin.",
            id.as_str()
        ),
        fields([("organization", id.as_str().into())]),
    );
    pool.close().await;
    Ok(())
}

/// An organization as `show-organization` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrganizationSummary {
    /// Its id and name.
    pub organization: Organization,
    /// Its admins' emails, in order.
    pub admins: Vec<Email>,
    /// How many people are in it, admins and members together.
    pub members: u64,
    /// How many requests it made this calendar month, in UTC: reservations granted and
    /// denied ([`organizations::request_count`]).
    pub requests_this_month: u64,
}

/// Why `show-organization` failed.
#[derive(Debug, Snafu)]
pub enum ShowOrganizationError {
    /// The pool couldn't be made.
    #[snafu(display("could not make the database pool"))]
    ShowPool {
        /// The failure.
        source: ConnectError,
    },
    /// The schema's version couldn't be read.
    #[snafu(display("could not read the database's schema version"))]
    ShowSchema {
        /// The failure.
        source: MigrationError,
    },
    /// The schema is older than this version needs.
    #[snafu(display("The database's schema is version {version}. Run `tidegate migrate` first."))]
    ShowOldSchema {
        /// The schema's version.
        version: i32,
    },
    /// There is no such organization.
    #[snafu(display("there is no organization {organization}: create-organization makes it"))]
    ShowNoOrganization {
        /// Its id.
        organization: TenantId,
    },
    /// Reading the organization failed.
    #[snafu(display("could not read the organization"))]
    Showing {
        /// The failure.
        source: AccountsError,
    },
}

/// `show-organization`: the organization `id`, with its admins, how many people are in it, and
/// how many requests it made in the UTC calendar month that holds `now`.
pub async fn show_organization(
    database: &DatabaseConfig,
    id: &TenantId,
    now: Timestamp,
) -> Result<OrganizationSummary, ShowOrganizationError> {
    let pool = pool::connect(database).context(ShowPoolSnafu)?;
    let version = TIDEGATE.version(&pool).await.context(ShowSchemaSnafu)?;
    if version < REQUIRED_VERSION {
        return ShowOldSchemaSnafu { version }.fail();
    }
    let found = organizations::organization(&pool, id)
        .await
        .context(ShowingSnafu)?;
    let Some(organization) = found else {
        pool.close().await;
        return ShowNoOrganizationSnafu {
            organization: id.clone(),
        }
        .fail();
    };
    let summary = summarize(&pool, organization, now)
        .await
        .context(ShowingSnafu)?;
    pool.close().await;
    Ok(summary)
}

/// `organization`, with its admins, how many people are in it, and how many requests it made in
/// the UTC calendar month that holds `now`. Each is a statement of its own, so the summary is not
/// one moment's, which an operator's overview doesn't need.
pub async fn summarize(
    pool: &sqlx::PgPool,
    organization: Organization,
    now: Timestamp,
) -> Result<OrganizationSummary, AccountsError> {
    let (month, next_month) = month_holding(now);
    let id = &organization.id;
    let admins = organizations::admins(pool, id).await?;
    let members = organizations::member_count(pool, id).await?;
    let requests_this_month = organizations::request_count(pool, id, month, next_month).await?;
    Ok(OrganizationSummary {
        organization,
        admins: admins.into_iter().map(|admin| admin.email).collect(),
        members,
        requests_this_month,
    })
}

/// What `show-organization` prints: a header line, then a line for each of the organization's
/// fields, its name and its value apart by a tab: its id, its name, its admins' emails apart by
/// commas, how many people are in it, and how many requests it made this month. A name's control
/// characters, such as a tab, are printed escaped (`\t`), so each field stays one line of two.
pub fn organization_table(summary: &OrganizationSummary) -> String {
    let admins: Vec<&str> = summary.admins.iter().map(Email::as_str).collect();
    let mut table = String::new();
    for (field, value) in [
        ("field", "value".to_owned()),
        ("id", summary.organization.id.as_str().to_owned()),
        ("name", printable(summary.organization.name.as_str())),
        ("admins", admins.join(",")),
        ("people", summary.members.to_string()),
        (
            "requests this month (UTC)",
            summary.requests_this_month.to_string(),
        ),
    ] {
        table.push_str(field);
        table.push('\t');
        table.push_str(&value);
        table.push('\n');
    }
    table
}

/// `text` with its control characters, such as a tab, escaped (`\t`), so it prints on one line
/// as one field of a tab-separated one.
pub fn printable(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_default().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// Why `set-retention` or `purge-spend` failed.
#[derive(Debug, Snafu)]
pub enum RetentionCommandError {
    /// The retention is neither a number of days nor `forever`.
    #[snafu(display("{keep:?} is neither a number of days from 1 to 36525 nor `forever`"))]
    RetentionRefused {
        /// What was given.
        keep: String,
    },
    /// There is no such organization.
    #[snafu(display("there is no organization {organization}: create-organization makes it"))]
    RetentionNoOrganization {
        /// Its id.
        organization: TenantId,
    },
    /// The pool couldn't be made.
    #[snafu(display("could not make the database pool"))]
    RetentionPool {
        /// The failure.
        source: ConnectError,
    },
    /// The schema's version couldn't be read.
    #[snafu(display("could not read the database's schema version"))]
    RetentionSchema {
        /// The failure.
        source: MigrationError,
    },
    /// The schema is older than this version needs.
    #[snafu(display("The database's schema is version {version}. Run `tidegate migrate` first."))]
    RetentionOldSchema {
        /// The schema's version.
        version: i32,
    },
    /// Setting the retention failed.
    #[snafu(display("could not set the organization's retention"))]
    Setting {
        /// The failure.
        source: RetentionError,
    },
    /// The purge couldn't run.
    #[snafu(transparent)]
    Purging {
        /// The failure.
        source: PurgeAllError,
    },
}

/// The pool for a retention command, once the schema is new enough.
async fn retention_pool(database: &DatabaseConfig) -> Result<sqlx::PgPool, RetentionCommandError> {
    let pool = pool::connect(database).context(RetentionPoolSnafu)?;
    let version = TIDEGATE
        .version(&pool)
        .await
        .context(RetentionSchemaSnafu)?;
    if version < REQUIRED_VERSION {
        return RetentionOldSchemaSnafu { version }.fail();
    }
    Ok(pool)
}

/// What `set-retention`'s `keep` says: `forever`, or a number of days from 1 to 36,525.
pub fn parse_keep(keep: &str) -> Option<Keep> {
    if keep == "forever" {
        return Some(Keep::Forever);
    }
    let days = keep.parse::<u16>().ok()?;
    KeepDays::new(days).ok().map(Keep::Days)
}

/// `set-retention`: sets how long `organization` keeps its spend, at `now`, and logs it on
/// stderr. Under the community edition's policy the next purge applies it; a deployment with a
/// policy of its own may ignore it.
pub async fn set_retention(
    database: &DatabaseConfig,
    organization: &TenantId,
    keep: &str,
    now: Timestamp,
) -> Result<(), RetentionCommandError> {
    let keep = parse_keep(keep).ok_or_else(|| RetentionCommandError::RetentionRefused {
        keep: keep.to_owned(),
    })?;
    let pool = retention_pool(database).await?;
    let set = retention::set_keep(&pool, organization, keep, now)
        .await
        .context(SettingSnafu)?;
    pool.close().await;
    if !set {
        return RetentionNoOrganizationSnafu {
            organization: organization.clone(),
        }
        .fail();
    }
    let keeps = match keep {
        Keep::Forever => "all its spend".to_owned(),
        Keep::Days(days) => format!("{} days of spend", days.get()),
    };
    Log::stderr().lifecycle(
        &format!("The organization {organization} now keeps {keeps}."),
        fields([("organization", organization.as_str().into())]),
    );
    Ok(())
}

/// `purge-spend`: deletes the spend `policy` no longer keeps at `now`, each organization's in
/// turn, or counts it with [`Mode::DryRun`], and returns what each purge did. An organization
/// whose purge fails is in the list with its error; the rest still run.
pub async fn purge_spend(
    database: &DatabaseConfig,
    policy: &dyn RetentionPolicy,
    now: Timestamp,
    mode: Mode,
) -> Result<Vec<TenantPurge>, RetentionCommandError> {
    let pool = retention_pool(database).await?;
    let purges = crate::retention::purge_all(&pool, policy, now, mode, &|| false).await?;
    pool.close().await;
    Ok(purges)
}

/// Why `erase-person` failed, or changed nothing.
#[derive(Debug, Snafu)]
pub enum EndingCommandError {
    /// The email is malformed.
    #[snafu(display("{email:?} is not an email address"))]
    EndingEmailRefused {
        /// What was given.
        email: String,
        /// The rule it broke.
        source: InvalidValue,
    },
    /// The pool couldn't be made.
    #[snafu(display("could not make the database pool"))]
    EndingPool {
        /// The failure.
        source: ConnectError,
    },
    /// The schema's version couldn't be read.
    #[snafu(display("could not read the database's schema version"))]
    EndingSchema {
        /// The failure.
        source: MigrationError,
    },
    /// The schema is older than this version needs.
    #[snafu(display("The database's schema is version {version}. Run `tidegate migrate` first."))]
    EndingOldSchema {
        /// The schema's version.
        version: i32,
    },
    /// No person has the email.
    #[snafu(display("no person has the email {email}"))]
    EndingNoPerson {
        /// The email.
        email: String,
    },
    /// `--yes` didn't confirm it, so nothing changed.
    #[snafu(display(
        "{what} can't be undone, so nothing changed: run it again with --yes to go ahead"
    ))]
    Unconfirmed {
        /// What it would do, such as `erasing ada@example.test, user_1,`.
        what: String,
    },
    /// The person is in organizations, so nothing changed.
    #[snafu(display(
        "{email} is in {organizations}, so nothing changed: they leave, or an admin removes them, first"
    ))]
    StillMember {
        /// Their email.
        email: String,
        /// The organizations, each its name and id.
        organizations: String,
    },
    /// Finding the person failed.
    #[snafu(display("could not find the person"))]
    EndingFinding {
        /// The failure.
        source: AccountsError,
    },
    /// The purge or the erasure failed. What it finished stays done; running it again resumes.
    #[snafu(display("could not finish; what it did stays done, and running it again resumes"))]
    Ending {
        /// The failure.
        source: EndingError,
    },
}

/// The pool for an ending command, once the schema is new enough.
async fn ending_pool(database: &DatabaseConfig) -> Result<sqlx::PgPool, EndingCommandError> {
    let pool = pool::connect(database).context(EndingPoolSnafu)?;
    let version = TIDEGATE.version(&pool).await.context(EndingSchemaSnafu)?;
    if version < REQUIRED_VERSION {
        return EndingOldSchemaSnafu { version }.fail();
    }
    Ok(pool)
}

/// A header line, `what` and `count` apart by a tab, then a line for each count, the same way.
fn counts_table(what: &str, counts: &[(&str, u64)]) -> String {
    std::iter::once(format!("{what}\tcount\n"))
        .chain(
            counts
                .iter()
                .map(|(name, count)| format!("{name}\t{count}\n")),
        )
        .collect()
}

/// `erase-person`: erases the person with `email` (in any case), once `confirmed`, and logs it
/// on stderr by their id alone. Without it, for an email no one has, or for a person still in an
/// organization, changes nothing and fails, naming the organizations.
pub async fn erase_person(
    database: &DatabaseConfig,
    email: &str,
    confirmed: bool,
) -> Result<ending::Erased, EndingCommandError> {
    let parsed = Email::parse(&email.to_lowercase()).context(EndingEmailRefusedSnafu { email })?;
    let pool = ending_pool(database).await?;
    let person = accounts::Accounts::new(pool.clone(), Clock::system())
        .person_by_email(&parsed)
        .await
        .context(EndingFindingSnafu)?;
    let Some(person) = person else {
        pool.close().await;
        return EndingNoPersonSnafu { email }.fail();
    };
    if !confirmed {
        pool.close().await;
        return UnconfirmedSnafu {
            what: format!("erasing {email}, {},", person.id.as_str()),
        }
        .fail();
    }
    let erasure = ending::erase_person(&pool, &person.id)
        .await
        .context(EndingSnafu)?;
    pool.close().await;
    match erasure {
        Erasure::Erased(erased) => {
            // By id alone: the log keeps nothing the erasure took away.
            Log::stderr().lifecycle(
                &format!("Erased the person {}.", person.id.as_str()),
                fields([("person", person.id.as_str().into())]),
            );
            Ok(erased)
        }
        Erasure::NoSuchPerson => EndingNoPersonSnafu { email }.fail(),
        Erasure::Member(organizations) => StillMemberSnafu {
            email,
            organizations: organizations
                .iter()
                .map(|organization| {
                    format!(
                        "{} ({})",
                        organization.name.as_str(),
                        organization.id.as_str()
                    )
                })
                .collect::<Vec<_>>()
                .join(", "),
        }
        .fail(),
    }
}

/// What `erase-person` prints: a header line, then what it changed, a line each, its name and its
/// count apart by a tab.
pub fn erased_table(erased: &ending::Erased) -> String {
    counts_table(
        "changed",
        &[
            ("sessions ended", erased.sessions),
            ("accounts unlinked", erased.accounts),
            ("mails deleted", erased.mail),
            ("Slack posts deleted", erased.posts),
            ("history changes", erased.history),
        ],
    )
}

/// How long `check-ready` waits for the server's answer. `/ready` bounds its own check by
/// `DATABASE_TIMEOUT_MS`; a server slower than this to answer is not ready to take traffic.
const CHECK_READY_TIMEOUT: Duration = Duration::from_secs(10);

/// Why `check-ready` found the server not ready.
#[derive(Debug, Snafu)]
pub enum CheckReadyError {
    /// The HTTP client couldn't be built.
    #[snafu(display("could not build the HTTP client"))]
    CheckClient {
        /// The failure.
        source: reqwest::Error,
    },
    /// The server couldn't be reached, or didn't answer in time.
    #[snafu(display("could not reach {url}"))]
    Unreachable {
        /// What was asked.
        url: String,
        /// The failure.
        source: reqwest::Error,
    },
    /// The server answered, but not that it is ready.
    #[snafu(display("{url} answered {status}: {body}"))]
    NotReady {
        /// What was asked.
        url: String,
        /// The status it answered.
        status: u16,
        /// What it said, such as `stopping`.
        body: String,
    },
}

/// `check-ready`: asks `http://127.0.0.1:{port}/ready`, and fails unless it answers 200. The
/// image has no shell or `curl`, so its health check runs this.
pub async fn check_ready(port: u16) -> Result<(), CheckReadyError> {
    let url = format!("http://127.0.0.1:{port}/ready");
    // No proxy: the server is on this machine, and a proxy from the environment would answer for
    // it instead.
    let client = reqwest::Client::builder()
        .timeout(CHECK_READY_TIMEOUT)
        .no_proxy()
        .build()
        .context(CheckClientSnafu)?;
    let response = client
        .get(&url)
        .send()
        .await
        .context(UnreachableSnafu { url: url.clone() })?;
    let status = response.status();
    if status == reqwest::StatusCode::OK {
        return Ok(());
    }
    let body = response
        .text()
        .await
        .context(UnreachableSnafu { url: url.clone() })?;
    NotReadySnafu {
        url,
        status: status.as_u16(),
        body: body.trim().to_owned(),
    }
    .fail()
}
