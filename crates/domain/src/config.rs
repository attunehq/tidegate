//! The server's configuration, parsed from the environment as pure functions of a lookup, so
//! every problem is named at once. `main` reads the
//! environment once and hands the lookup in.
//!
//! Whole numbers are plain decimal digits, around which spaces are ignored. The TypeScript server
//! read them with JavaScript's `Number`, which also took `1e3`, `0x10`, and `1000.0`; no deploy
//! sets those, and refusing them keeps each value's meaning plain.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use crate::github::GitHubProvider;
use crate::github_app::{AppKey, GITHUB_API, GitHubApp, KeyProblem, WebhookSecret};
use crate::google::IdentityProvider;
use crate::num::GitHubId;
use crate::site::{NotAnOrigin, Origin};
use crate::slack::SlackApp;
use crate::value::is_js_whitespace;
use url::Url;

/// How to reach Postgres: `DATABASE_URL`, `DATABASE_POOL_SIZE` (1 to 1000, default 10), and
/// `DATABASE_TIMEOUT_MS` (100 to 600000, default 5000), which bounds every lock wait,
/// statement, idle transaction, and pool acquire.
#[derive(Clone)]
pub struct DatabaseConfig {
    /// The connection URL (`postgres://` or `postgresql://`). It may hold a password, so
    /// `Debug` hides it.
    pub url: String,
    /// The most connections the pool opens.
    pub pool_size: u32,
    /// The bound on lock waits, statements, idle transactions, and pool acquires.
    pub timeout: Duration,
}

impl fmt::Debug for DatabaseConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DatabaseConfig")
            .field("url", &"<redacted>")
            .field("pool_size", &self.pool_size)
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// The load gate in front of the pool (DESIGN.md, "Load"): each replica takes at most the pool's
/// size of calls that use the database at once, each caller at most `per_caller` of them, and
/// each client IP at most `per_ip` of them; the rest wait their turn, for up to `budget`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadConfig {
    /// `LOAD_PER_CALLER`: 1 to 1000, default a third of `DATABASE_POOL_SIZE`, rounded up (4 of
    /// 10). How many of a replica's calls one caller has in flight at once.
    pub per_caller: u32,
    /// `LOAD_PER_IP`: 1 to 1000, default equal to `LOAD_PER_CALLER` (a third of
    /// `DATABASE_POOL_SIZE`, rounded up). How many of a replica's general-lane calls one client
    /// IP has in flight at once across all bearer tokens and unauthenticated requests, preventing
    /// a single IP from exhausting replica slots by rotating synthetic bearer tokens. Raise this
    /// for deployments where many legitimate tenants share one NAT egress IP.
    pub per_ip: u32,
    /// `LOAD_BUDGET_MS`: 100 to 600000, default 5000. How long a call may take, waiting for its
    /// turn included, before it is refused for want of a slot: refused as soon as it is clear
    /// that it can't be served in that time, and at the latest when the time is up.
    pub budget: Duration,
    /// `TRUSTED_PROXY_HOPS`: 0 to 10, default 0. How many proxies in front of the server append
    /// the address they received a request from to `X-Forwarded-For`, so the client's address
    /// is the entry that many from the right; 1 behind production's load balancer. With 0, the
    /// address is the connection's own, and the header is never read.
    pub proxy_hops: u32,
}

impl LoadConfig {
    /// The defaults for a pool of `pool_size` connections.
    pub fn for_pool(pool_size: u32) -> Self {
        let per_caller = default_per_caller(pool_size);
        Self {
            per_caller,
            per_ip: per_caller,
            budget: Duration::from_millis(DEFAULT_LOAD_BUDGET_MS),
            proxy_hops: 0,
        }
    }
}

/// `LOAD_PER_CALLER`'s default: a third of the pool, rounded up, so a caller can't take the whole
/// pool, and a few callers busy at once still can.
fn default_per_caller(pool_size: u32) -> u32 {
    pool_size.div_ceil(3).max(1)
}

/// `LOAD_BUDGET_MS`'s default.
const DEFAULT_LOAD_BUDGET_MS: u64 = 5_000;

/// How the server sends mail: through an SMTP server, from `SMTP_HOST`, `SMTP_PORT`,
/// `SMTP_TLS`, `SMTP_USERNAME` and `SMTP_PASSWORD`, and `MAIL_FROM`. With no `SMTP_HOST`, the
/// server sends no mail, and every other of these must be unset too. With `MAIL=off`, it sends
/// none either, though these are set.
#[derive(Clone, PartialEq, Eq)]
pub struct MailConfig {
    /// `SMTP_HOST`: the SMTP server's host name.
    pub host: String,
    /// `SMTP_PORT`: 1 to 65535; by default 587 for `starttls`, 465 for `tls`, and 25 for `none`.
    pub port: u16,
    /// `SMTP_TLS`: how the connection is secured.
    pub tls: MailTls,
    /// `SMTP_USERNAME` and `SMTP_PASSWORD`, set together or not at all. The password is a
    /// secret, so `Debug` hides it.
    pub credentials: Option<(String, String)>,
    /// `MAIL_FROM`: whom mail is from, such as `Tidegate <alerts@tidegate.attune.inc>`.
    pub from: MailFrom,
}

impl fmt::Debug for MailConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MailConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("tls", &self.tls)
            .field(
                "credentials",
                &self
                    .credentials
                    .as_ref()
                    .map(|(username, _)| (username, "<redacted>")),
            )
            .field("from", &self.from)
            .finish()
    }
}

/// How the connection to the SMTP server is secured (`SMTP_TLS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MailTls {
    /// `starttls`, the default: plain at first, then upgraded with STARTTLS, which the server
    /// must offer.
    StartTls,
    /// `tls`: TLS from the start.
    Tls,
    /// `none`: plain throughout, for a server on this machine or its private network, such as
    /// Mailpit in development.
    None,
}

impl MailTls {
    /// The port a server secured this way usually listens on.
    pub fn default_port(self) -> u16 {
        match self {
            Self::StartTls => 587,
            Self::Tls => 465,
            Self::None => 25,
        }
    }
}

/// Whom mail is from: an address, and a name to show for it, if any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MailFrom {
    /// The name, such as `Tidegate`.
    pub name: Option<String>,
    /// The part of the address before its `@`.
    pub user: String,
    /// The part after it.
    pub domain: String,
}

impl MailFrom {
    /// `name <user@domain>` or `user@domain`: an address with one `@`, something either side of
    /// it, and no spaces or angle brackets, then, with a name, one with no quotes, angle
    /// brackets, or control characters. Any other form is refused, rather than read some way
    /// the SMTP server might not.
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        let (name, address) = match value.strip_suffix('>') {
            Some(rest) => {
                let (name, address) = rest.split_once('<')?;
                (Some(name.trim()).filter(|name| !name.is_empty()), address)
            }
            None => (None, value),
        };
        if name.is_some_and(|name| {
            name.chars()
                .any(|c| c.is_control() || matches!(c, '"' | '<' | '>'))
        }) {
            return None;
        }
        let (user, domain) = address.split_once('@')?;
        let plain = |part: &str| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_graphic() && !matches!(c, '@' | '<' | '>' | '"'))
        };
        (plain(user) && plain(domain)).then(|| Self {
            name: name.map(str::to_owned),
            user: user.to_owned(),
            domain: domain.to_owned(),
        })
    }
}

/// Everything `tidegate serve` needs.
#[derive(Clone, Debug)]
pub struct ServerConfig {
    /// `PORT`: 1 to 65535, default 8080.
    pub port: u16,
    /// The database.
    pub database: DatabaseConfig,
    /// The load gate in front of the database's pool.
    pub load: LoadConfig,
    /// `PUBLIC_ORIGIN`: where people and agents reach Tidegate.
    pub origin: Origin,
    /// Google, from `GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SECRET`, or the dev stand-in when
    /// `IDENTITY_PROVIDER_ORIGIN` names a loopback origin, which it may only when
    /// `PUBLIC_ORIGIN` is one too.
    pub identity: IdentityProvider,
    /// GitHub, from `GITHUB_CLIENT_ID` and `GITHUB_CLIENT_SECRET`, set together or not at all,
    /// or the dev stand-in when `IDENTITY_PROVIDER_ORIGIN` names one, as for Google. `None`, when
    /// neither is set, turns signing in with GitHub off: its routes refuse, and the pages hide it.
    pub github: Option<GitHubProvider>,
    /// `SHUTDOWN_DRAIN_MS`: 0 to 600000, default 5000.
    pub shutdown_drain: Duration,
    /// `SHUTDOWN_TIMEOUT_MS`: 0 to 600000, default 20000.
    pub shutdown_timeout: Duration,
    /// `CLIENT_DIR`: the web app's build, or none to serve the server's routes only.
    pub client_dir: Option<PathBuf>,
    /// The SMTP server mail is sent through, or `None`, when `SMTP_HOST` is unset or `MAIL` is
    /// `off`, to send none: no budget alerts or invitations are mailed, and an organization can't
    /// set an alert address.
    pub mail: Option<MailConfig>,
    /// The Slack app budget alerts are posted through, from `SLACK_CLIENT_ID` and
    /// `SLACK_CLIENT_SECRET`, set together or not at all, or the dev stand-in when
    /// `IDENTITY_PROVIDER_ORIGIN` names one, as for Google. `None`, when neither is set, posts
    /// nothing to Slack: no channel can be added, and the pages hide them.
    pub slack: Option<SlackApp>,
    /// The GitHub App that meters GitHub Actions, from `GITHUB_APP_ID`, `GITHUB_APP_SLUG`,
    /// `GITHUB_APP_PRIVATE_KEY`, and `GITHUB_APP_WEBHOOK_SECRET`, all or none: `None`, when none
    /// is set, turns it off. It calls the dev stand-in when `IDENTITY_PROVIDER_ORIGIN` names one.
    pub github_app: Option<GitHubApp>,
}

/// The environment's problems, every one, in the order they were read. Its `Display` is
/// `The environment is not a valid configuration:` and a `- <problem>` line for each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigError {
    /// Each problem, such as `DATABASE_URL is not set`.
    pub problems: Vec<String>,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("The environment is not a valid configuration:")?;
        for problem in &self.problems {
            write!(f, "\n- {problem}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ConfigError {}

/// One environment variable, as the process holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Variable {
    /// Not set.
    Unset,
    /// Set to bytes that aren't Unicode. The parser reports it as `X is not valid Unicode`, not
    /// as unset, so the problem it names is the real one.
    NotUnicode,
    /// Set to this text. The parser treats an empty value as unset.
    Set(String),
}

/// The server's configuration, from `env`. The variables are read in the order
/// [`ServerConfig`]'s fields list them, then `CLIENT_DIR`, the mail's, Slack's, and
/// `IDENTITY_PROVIDER_ORIGIN`, and the
/// error names every problem in that order.
pub fn server_config(env: &dyn Fn(&str) -> Variable) -> Result<ServerConfig, ConfigError> {
    let mut read = Reader::new(env);
    let port = read.integer("PORT", 8080, 1, u64::from(u16::MAX));
    let database = read_database(&mut read);
    let load = read_load(
        &mut read,
        database.as_ref().map_or(10, |database| database.pool_size),
    );
    let origin = read.origin("PUBLIC_ORIGIN");
    let client_id = read.required(
        "GOOGLE_CLIENT_ID",
        is_google_client_id,
        "a Google OAuth client id, such as 1234-abc.apps.googleusercontent.com",
    );
    let client_secret = read.required(
        "GOOGLE_CLIENT_SECRET",
        |value| !value.chars().any(is_js_whitespace),
        "a single word, with no spaces",
    );
    let github = read_pair(&mut read, "GITHUB_CLIENT_ID", "GITHUB_CLIENT_SECRET");
    let shutdown_drain = read.integer("SHUTDOWN_DRAIN_MS", 5_000, 0, 600_000);
    let shutdown_timeout = read.integer("SHUTDOWN_TIMEOUT_MS", 20_000, 0, 600_000);
    let client_dir = read.optional("CLIENT_DIR").map(PathBuf::from);
    let mail = read_mail(&mut read);
    let slack = read_pair(&mut read, "SLACK_CLIENT_ID", "SLACK_CLIENT_SECRET");
    let github_app = read_github_app(&mut read);
    let stand_in = read.loopback_origin("IDENTITY_PROVIDER_ORIGIN");
    // The stand-in signs in anyone as anyone, so a deploy people reach from elsewhere must never
    // turn it on: it is only for a server reached on this machine.
    if stand_in.is_some() && origin.as_ref().is_some_and(|origin| !origin.is_loopback()) {
        read.problems.push(STAND_IN_PROBLEM.to_owned());
    }

    let (Some(database), Some(origin), Some(client_id), Some(client_secret), true) = (
        database,
        origin,
        client_id,
        client_secret,
        read.problems.is_empty(),
    ) else {
        return Err(read.into_error());
    };
    // A loopback origin always makes valid endpoint URLs; were one not to, the origin is the
    // problem.
    let loopback_problem = |_url_error| ConfigError {
        problems: vec![LOOPBACK_PROBLEM.to_owned()],
    };
    let identity = match &stand_in {
        None => IdentityProvider::google(client_id, client_secret),
        Some(stand_in) => IdentityProvider::stand_in(stand_in, client_id, client_secret)
            .map_err(loopback_problem)?,
    };
    let github = match (github, &stand_in) {
        (None, _) => None,
        (Some((id, secret)), None) => Some(GitHubProvider::github(id, secret)),
        (Some((id, secret)), Some(stand_in)) => {
            Some(GitHubProvider::stand_in(stand_in, id, secret).map_err(loopback_problem)?)
        }
    };
    let slack = match (slack, &stand_in) {
        (None, _) => None,
        (Some((id, secret)), None) => Some(SlackApp::slack(id, secret)),
        (Some((id, secret)), Some(stand_in)) => {
            Some(SlackApp::stand_in(stand_in, id, secret).map_err(loopback_problem)?)
        }
    };
    // The stand-in serves GitHub's API for the App under `/github-app/` of its origin.
    let api = match &stand_in {
        None => Url::parse(GITHUB_API),
        Some(stand_in) => Url::parse(&format!("{stand_in}/github-app/")),
    }
    .map_err(loopback_problem)?;
    let github_app = github_app.map(|(id, slug, key, webhook_secret)| GitHubApp {
        id,
        slug,
        key,
        webhook_secret,
        api: api.clone(),
    });
    Ok(ServerConfig {
        port: u16::try_from(port).unwrap_or(8080),
        database,
        load,
        origin,
        identity,
        github,
        shutdown_drain: Duration::from_millis(shutdown_drain),
        shutdown_timeout: Duration::from_millis(shutdown_timeout),
        client_dir,
        mail,
        slack,
        github_app,
    })
}

/// Only `PORT`, by the same rule as [`server_config`], for `check-ready`, which asks the server
/// on this machine and needs nothing else.
pub fn port_config(env: &dyn Fn(&str) -> Variable) -> Result<u16, ConfigError> {
    let mut read = Reader::new(env);
    let port = read.integer("PORT", 8080, 1, u64::from(u16::MAX));
    match u16::try_from(port) {
        Ok(port) if read.problems.is_empty() => Ok(port),
        Ok(_) | Err(_) => Err(read.into_error()),
    }
}

/// Only the database's configuration, for `migrate` and `create-organization`.
pub fn database_config(env: &dyn Fn(&str) -> Variable) -> Result<DatabaseConfig, ConfigError> {
    let mut read = Reader::new(env);
    match read_database(&mut read) {
        Some(database) if read.problems.is_empty() => Ok(database),
        Some(_) | None => Err(read.into_error()),
    }
}

/// `DATABASE_URL`, `DATABASE_POOL_SIZE`, and `DATABASE_TIMEOUT_MS`, or `None` when the URL is
/// missing or malformed (its problem is recorded).
fn read_database(read: &mut Reader<'_>) -> Option<DatabaseConfig> {
    let url = read.required(
        "DATABASE_URL",
        |value| value.starts_with("postgres://") || value.starts_with("postgresql://"),
        "a Postgres URL, such as postgres://tidegate@db.internal:5432/tidegate",
    );
    let pool_size = read.integer("DATABASE_POOL_SIZE", 10, 1, 1_000);
    let timeout = read.integer("DATABASE_TIMEOUT_MS", 5_000, 100, 600_000);
    Some(DatabaseConfig {
        url: url?,
        pool_size: u32::try_from(pool_size).unwrap_or(10),
        timeout: Duration::from_millis(timeout),
    })
}

/// `LOAD_PER_CALLER`, `LOAD_PER_IP`, `LOAD_BUDGET_MS`, and `TRUSTED_PROXY_HOPS`, for a pool of
/// `pool_size`.
fn read_load(read: &mut Reader<'_>, pool_size: u32) -> LoadConfig {
    let per_caller = read.integer(
        "LOAD_PER_CALLER",
        u64::from(default_per_caller(pool_size)),
        1,
        1_000,
    );
    let per_ip = read.integer("LOAD_PER_IP", per_caller, 1, 1_000);
    let budget = read.integer("LOAD_BUDGET_MS", DEFAULT_LOAD_BUDGET_MS, 100, 600_000);
    let proxy_hops = read.integer("TRUSTED_PROXY_HOPS", 0, 0, 10);
    LoadConfig {
        per_caller: u32::try_from(per_caller).unwrap_or(1),
        per_ip: u32::try_from(per_ip).unwrap_or(1),
        budget: Duration::from_millis(budget),
        proxy_hops: u32::try_from(proxy_hops).unwrap_or(0),
    }
}

/// A client id and secret, such as `GITHUB_CLIENT_ID` and `GITHUB_CLIENT_SECRET`, each a single
/// word: both, or `None` when neither is set. One without the other is a problem, since a
/// half-configured provider would otherwise turn itself off without a word.
fn read_pair(read: &mut Reader<'_>, id_name: &str, secret_name: &str) -> Option<(String, String)> {
    let before = read.problems.len();
    let id = read.optional(id_name);
    let secret = read.optional(secret_name);
    // A value that isn't Unicode is its own problem, already recorded, not a missing one.
    if read.problems.len() > before {
        return None;
    }
    let one_word = |value: &str| !value.chars().any(is_js_whitespace);
    match (id, secret) {
        (None, None) => None,
        (Some(_), None) => {
            read.problems
                .push(format!("{secret_name} is not set, though {id_name} is"));
            None
        }
        (None, Some(_)) => {
            read.problems
                .push(format!("{id_name} is not set, though {secret_name} is"));
            None
        }
        (Some(id), Some(secret)) => {
            for (name, value) in [(id_name, &id), (secret_name, &secret)] {
                if !one_word(value) {
                    read.problems
                        .push(format!("{name} is not a single word, with no spaces"));
                }
            }
            (read.problems.len() == before).then_some((id, secret))
        }
    }
}

/// The GitHub App's variables: `GITHUB_APP_ID`, a whole number; `GITHUB_APP_SLUG`, its address's
/// name; `GITHUB_APP_PRIVATE_KEY`, the PEM GitHub issued; and `GITHUB_APP_WEBHOOK_SECRET`. All
/// four, or `None` when none is set; some without the others is a problem, as is each malformed.
fn read_github_app(read: &mut Reader<'_>) -> Option<(GitHubId, String, AppKey, WebhookSecret)> {
    const NAMES: [&str; 4] = [
        "GITHUB_APP_ID",
        "GITHUB_APP_SLUG",
        "GITHUB_APP_PRIVATE_KEY",
        "GITHUB_APP_WEBHOOK_SECRET",
    ];
    let before = read.problems.len();
    let values = NAMES.map(|name| read.optional(name));
    if read.problems.len() > before {
        return None;
    }
    if values.iter().all(Option::is_none) {
        return None;
    }
    for (name, value) in NAMES.iter().zip(&values) {
        if value.is_none() {
            read.problems.push(format!(
                "{name} is not set, though another GITHUB_APP_ variable is"
            ));
        }
    }
    let [Some(id), Some(slug), Some(key), Some(secret)] = values else {
        return None;
    };
    let id = id
        .trim()
        .parse::<i64>()
        .ok()
        .and_then(|id| GitHubId::try_from(id).ok());
    if id.is_none() {
        read.problems
            .push("GITHUB_APP_ID is not a GitHub App's id, a whole number".to_owned());
    }
    let slug_ok = !slug.is_empty()
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !slug_ok {
        read.problems.push(
            "GITHUB_APP_SLUG is not a GitHub App's slug, such as tidegate: lowercase letters, digits, and '-'"
                .to_owned(),
        );
    }
    let key = match AppKey::from_pem(&key) {
        Ok(key) => Some(key),
        Err(KeyProblem::NotPem) => {
            read.problems.push(
                "GITHUB_APP_PRIVATE_KEY is not a PEM private key, as GitHub issues it".to_owned(),
            );
            None
        }
        Err(KeyProblem::NotRsa) => {
            read.problems
                .push("GITHUB_APP_PRIVATE_KEY is not an RSA private key".to_owned());
            None
        }
    };
    if secret.chars().any(is_js_whitespace) {
        read.problems
            .push("GITHUB_APP_WEBHOOK_SECRET is not a single word, with no spaces".to_owned());
    }
    match (id, key, read.problems.len() == before) {
        (Some(id), Some(key), true) => Some((id, slug, key, WebhookSecret::new(secret))),
        _ => None,
    }
}

/// The mail's variables: `MAIL`, then the SMTP server's ([`read_smtp`]). `MAIL` is the switch:
/// unset, mail is on when `SMTP_HOST` is set; `on` needs `SMTP_HOST`; `off` sends none, though
/// the SMTP server is still read and checked, so a deployment can turn mail off, such as while
/// its provider reviews it, and on again by this variable alone, its settings and credentials
/// left where they are.
fn read_mail(read: &mut Reader<'_>) -> Option<MailConfig> {
    let (on, needed) = match read.optional("MAIL").as_deref().map(str::trim) {
        None => (true, false),
        Some("on") => (true, true),
        Some("off") => (false, false),
        Some(_) => {
            read.problems.push("MAIL is not on or off".to_owned());
            (false, false)
        }
    };
    read_smtp(read, needed).filter(|_| on)
}

/// The SMTP server's variables: `None`, with no problem, when none is set (unless `needed`);
/// `None`, with each problem, when any is wrong. Every one but `SMTP_HOST` needs `SMTP_HOST`, so
/// a deploy that sets the rest and forgets the host learns it at once rather than sending nothing
/// without a word.
fn read_smtp(read: &mut Reader<'_>, needed: bool) -> Option<MailConfig> {
    let before = read.problems.len();
    let host = read.optional("SMTP_HOST");
    let port = read.optional("SMTP_PORT");
    let tls = read.optional("SMTP_TLS");
    let username = read.optional("SMTP_USERNAME");
    let password = read.optional("SMTP_PASSWORD");
    let from = read.optional("MAIL_FROM");
    if read.problems.len() > before {
        return None;
    }
    let Some(host) = host else {
        if needed {
            read.problems
                .push("SMTP_HOST is not set, though MAIL is on".to_owned());
        }
        for (name, value) in [
            ("SMTP_PORT", &port),
            ("SMTP_TLS", &tls),
            ("SMTP_USERNAME", &username),
            ("SMTP_PASSWORD", &password),
            ("MAIL_FROM", &from),
        ] {
            if value.is_some() {
                read.problems
                    .push(format!("{name} is set, though SMTP_HOST is not"));
            }
        }
        return None;
    };
    if host.chars().any(is_js_whitespace) {
        read.problems.push(
            "SMTP_HOST is not a host name, such as email-smtp.us-east-1.amazonaws.com".to_owned(),
        );
    }
    let tls = match tls.as_deref().map(str::trim) {
        None | Some("starttls") => MailTls::StartTls,
        Some("tls") => MailTls::Tls,
        Some("none") => MailTls::None,
        Some(_) => {
            read.problems
                .push("SMTP_TLS is not starttls, tls, or none".to_owned());
            MailTls::StartTls
        }
    };
    let port = read.integer(
        "SMTP_PORT",
        u64::from(tls.default_port()),
        1,
        u64::from(u16::MAX),
    );
    let credentials = match (username, password) {
        (None, None) => None,
        (Some(_), None) => {
            read.problems
                .push("SMTP_PASSWORD is not set, though SMTP_USERNAME is".to_owned());
            None
        }
        (None, Some(_)) => {
            read.problems
                .push("SMTP_USERNAME is not set, though SMTP_PASSWORD is".to_owned());
            None
        }
        // A plain connection would carry the password in the clear, to anyone on the path.
        (Some(_), Some(_)) if tls == MailTls::None => {
            read.problems.push(
                "SMTP_USERNAME and SMTP_PASSWORD are set, though SMTP_TLS is none, which would send them unencrypted: use starttls or tls, or no credentials".to_owned(),
            );
            None
        }
        (Some(username), Some(password)) => Some((username, password)),
    };
    let from = match from.as_deref().map(MailFrom::parse) {
        Some(Some(from)) => Some(from),
        Some(None) => {
            read.problems.push(
                "MAIL_FROM is not an address, such as Tidegate <alerts@tidegate.example.com>"
                    .to_owned(),
            );
            None
        }
        None => {
            read.problems
                .push("MAIL_FROM is not set, though SMTP_HOST is".to_owned());
            None
        }
    };
    let from = from.filter(|_| read.problems.len() == before)?;
    Some(MailConfig {
        host,
        port: u16::try_from(port).unwrap_or(tls.default_port()),
        tls,
        credentials,
        from,
    })
}

/// The problem with an `IDENTITY_PROVIDER_ORIGIN` that isn't an origin on this machine. Only a
/// loopback origin is taken, so no deploy can point sign-in at an issuer elsewhere.
const LOOPBACK_PROBLEM: &str =
    "IDENTITY_PROVIDER_ORIGIN is not a loopback origin, such as http://127.0.0.1:9000";

/// The problem with an `IDENTITY_PROVIDER_ORIGIN` set beside a `PUBLIC_ORIGIN` people reach from
/// other machines.
const STAND_IN_PROBLEM: &str =
    "IDENTITY_PROVIDER_ORIGIN is not allowed unless PUBLIC_ORIGIN is a loopback origin too";

/// Whether `value` is a Google OAuth client id: one word ending `.apps.googleusercontent.com`.
fn is_google_client_id(value: &str) -> bool {
    !value.chars().any(is_js_whitespace)
        && value
            .strip_suffix(".apps.googleusercontent.com")
            .is_some_and(|name| !name.is_empty())
}

/// Reads variables, collecting every problem, so one start reports them all.
struct Reader<'e> {
    env: &'e dyn Fn(&str) -> Variable,
    problems: Vec<String>,
}

impl<'e> Reader<'e> {
    fn new(env: &'e dyn Fn(&str) -> Variable) -> Self {
        Self {
            env,
            problems: Vec::new(),
        }
    }

    /// The variable's value, or `None` when it is unset or empty. A value that isn't Unicode is
    /// a problem.
    fn optional(&mut self, name: &str) -> Option<String> {
        match (self.env)(name) {
            Variable::Unset => None,
            Variable::NotUnicode => {
                self.problems.push(format!("{name} is not valid Unicode"));
                None
            }
            Variable::Set(value) => (!value.is_empty()).then_some(value),
        }
    }

    /// A required variable, whose absence is a problem.
    fn present(&mut self, name: &str) -> Option<String> {
        match (self.env)(name) {
            Variable::Set(value) if !value.is_empty() => Some(value),
            Variable::Unset | Variable::Set(_) => {
                self.problems.push(format!("{name} is not set"));
                None
            }
            Variable::NotUnicode => {
                self.problems.push(format!("{name} is not valid Unicode"));
                None
            }
        }
    }

    /// A required variable whose value passes `check`, which `form` describes.
    fn required(&mut self, name: &str, check: impl Fn(&str) -> bool, form: &str) -> Option<String> {
        let value = self.present(name)?;
        if check(&value) {
            Some(value)
        } else {
            self.problems.push(format!("{name} is not {form}"));
            None
        }
    }

    /// A whole number from `min` to `max`, or `fallback` when unset. A malformed one is a
    /// problem, and `fallback` stands in for it so later checks still run.
    fn integer(&mut self, name: &str, fallback: u64, min: u64, max: u64) -> u64 {
        let Some(text) = self.optional(name) else {
            return fallback;
        };
        let digits = text.trim();
        let value = digits
            .bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| digits.parse::<u64>().ok())
            .flatten()
            .filter(|value| (min..=max).contains(value));
        value.unwrap_or_else(|| {
            self.problems
                .push(format!("{name} is not a whole number from {min} to {max}"));
            fallback
        })
    }

    /// A required origin: a scheme, host, and port if any, with no path.
    fn origin(&mut self, name: &str) -> Option<Origin> {
        let value = self.present(name)?;
        let origin = Origin::parse(&value).ok();
        if origin.is_none() {
            self.problems.push(format!(
                "{name} is not an origin, such as https://tidegate.example.com"
            ));
        }
        origin
    }

    /// An optional origin on this machine.
    fn loopback_origin(&mut self, name: &str) -> Option<Origin> {
        let value = self.optional(name)?;
        match Origin::parse(&value) {
            Ok(origin) if origin.is_loopback() => Some(origin),
            Ok(_) | Err(NotAnOrigin) => {
                self.problems.push(LOOPBACK_PROBLEM.to_owned());
                None
            }
        }
    }

    /// The problems, as the error.
    fn into_error(self) -> ConfigError {
        ConfigError {
            problems: self.problems,
        }
    }
}
