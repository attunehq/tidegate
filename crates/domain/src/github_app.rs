//! The GitHub App's pure half (DESIGN.md, "GitHub Actions"): the App's configuration, its
//! webhooks' signatures and what they say, the token it calls GitHub with, which meter a job's
//! runner counts on, a job's minutes and estimate, the reservation it makes, and the worker's next
//! step for a job. The HTTP calls and the worker are the server's
//! (`crates/server/src/github_app.rs`), and the rows the store's (`crates/store/src/github_app.rs`).
//!
//! The reservation's id, labels, meters, and minutes are shared with the action
//! (`attunehq/tidegate-action`), which reserves the same jobs from inside them, so a job either
//! reserves is counted once. What a reservation under that id counts toward its job
//! ([`counted_minutes`]) is judged by what it says, since any spender key may make or settle it;
//! what it leaves out goes under an id only the App can name ([`own_reservation_id`]).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use aws_lc_rs::hmac;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde::de::{Deserializer, Visitor};
use url::Url;

use crate::credentials::sha256_hex;
use crate::ids::{AppId, EnvironmentId, KeyHash, LabelKey, LabelValue, MeterId, ReservationId};
use crate::maps::{Labels, Quantities};
use crate::model::{
    GitHubAccount, GitHubAccountKind, GitHubSettings, ReserveRequest, StoredReservation,
};
use crate::num::{EstimateMinutes, GitHubId, Quantity, Timestamp};

/// The label of a self-hosted runner, which GitHub puts on every one.
pub const SELF_HOSTED: &str = "self-hosted";

/// How many of a job's runs its estimate reads: its last ten.
pub const RECENT_RUNS: usize = 10;

/// The most tries a job's step gets before it is given up: about six hours of them
/// ([`retry_after_ms`]), the longest a job runs on GitHub's runners, so a denied job doesn't
/// outlast the tries to cancel it while GitHub's API is down.
pub const MAX_TRIES: i32 = 80;

/// How many tries a job's step has had when the page counts the job as failing, though it is still
/// being tried: about twenty minutes of them.
pub const FAILING_TRIES: i32 = 10;

/// How long a cancelled run has to finish before it is cancelled by force: five minutes, in
/// milliseconds, which is what GitHub itself gives the steps that clean up after a cancellation.
/// GitHub's ordinary cancellation leaves a job marked `if: always()` running for as long as it
/// likes.
pub const CLEANUP_MS: i64 = 5 * 60 * 1000;

/// The most characters of a job's or workflow's name that are kept, as many as a label's value
/// holds. The two and the repository key the job's durations, and an index entry holds at most
/// 2,704 bytes.
const NAME_LENGTH: usize = 256;

/// The version of GitHub's REST API the App's calls are written against.
pub const API_VERSION: &str = "2022-11-28";

/// The deployment's GitHub App: `GITHUB_APP_ID`, `GITHUB_APP_SLUG`, `GITHUB_APP_PRIVATE_KEY`,
/// and `GITHUB_APP_WEBHOOK_SECRET`, and where GitHub's API is. A plain struct, so tests can
/// point it at a stand-in.
#[derive(Clone)]
pub struct GitHubApp {
    /// The App's id, which its tokens name as their issuer.
    pub id: GitHubId,
    /// The App's slug, as its address on GitHub names it (`github.com/apps/{slug}`).
    pub slug: String,
    /// The private key GitHub issued it, which signs its tokens.
    pub key: AppKey,
    /// The secret GitHub signs its webhooks with.
    pub webhook_secret: WebhookSecret,
    /// GitHub's API, with a trailing slash: `https://api.github.com/`.
    pub api: Url,
}

impl fmt::Debug for GitHubApp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubApp")
            .field("id", &self.id)
            .field("slug", &self.slug)
            .field("key", &"<redacted>")
            .field("webhook_secret", &"<redacted>")
            .field("api", &self.api.as_str())
            .finish()
    }
}

/// GitHub's API, which the App calls unless it is pointed at a stand-in.
pub const GITHUB_API: &str = "https://api.github.com/";

/// The App's private key, parsed once, at start.
#[derive(Clone)]
pub struct AppKey(Arc<RsaKeyPair>);

/// Why a private key wasn't one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyProblem {
    /// It isn't PEM: no `-----BEGIN … PRIVATE KEY-----` block, or one that isn't base64.
    NotPem,
    /// The block isn't an RSA private key GitHub would issue.
    NotRsa,
}

impl AppKey {
    /// The key a PEM block holds: `RSA PRIVATE KEY` (PKCS #1, as GitHub issues it) or `PRIVATE
    /// KEY` (PKCS #8). A `\n` written as two characters, as some secret stores flatten a file to
    /// one line, is read as a line break.
    pub fn from_pem(text: &str) -> Result<Self, KeyProblem> {
        let text = text.replace("\\n", "\n");
        let mut kind = None;
        let mut body = String::new();
        for line in text.lines().map(str::trim) {
            if let Some(label) = line
                .strip_prefix("-----BEGIN ")
                .and_then(|rest| rest.strip_suffix("-----"))
            {
                kind = Some(label.to_owned());
            } else if line.starts_with("-----END ") {
                break;
            } else if kind.is_some() {
                body.push_str(line);
            }
        }
        let der = STANDARD
            .decode(body)
            .map_err(|_decode| KeyProblem::NotPem)?;
        let pair = match kind.as_deref() {
            Some("RSA PRIVATE KEY") => RsaKeyPair::from_der(&der),
            Some("PRIVATE KEY") => RsaKeyPair::from_pkcs8(&der),
            Some(_) => return Err(KeyProblem::NotRsa),
            None => return Err(KeyProblem::NotPem),
        };
        pair.map(|pair| Self(Arc::new(pair)))
            .map_err(|_rejected| KeyProblem::NotRsa)
    }
}

/// The secret GitHub signs the App's webhooks with. `Debug` hides it.
#[derive(Clone)]
pub struct WebhookSecret(String);

impl WebhookSecret {
    /// The secret.
    pub fn new(secret: String) -> Self {
        Self(secret)
    }
}

/// Whether `header`, a delivery's `X-Hub-Signature-256`, is `sha256=` and the hex HMAC-SHA256
/// of `body` under the App's webhook secret, compared in constant time.
pub fn signature_matches(secret: &WebhookSecret, body: &[u8], header: Option<&str>) -> bool {
    let Some(tag) = header
        .and_then(|header| header.strip_prefix("sha256="))
        .and_then(decode_hex)
    else {
        return false;
    };
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.0.as_bytes());
    hmac::verify(&key, body, &tag).is_ok()
}

/// Lowercase hex digits, by value.
const HEX: &[u8; 16] = b"0123456789abcdef";

/// The HMAC-SHA256 signature header of `body`, as GitHub sends it: for tests and the stand-in.
pub fn signature(secret: &WebhookSecret, body: &[u8]) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.0.as_bytes());
    let tag = hmac::sign(&key, body);
    let mut header = String::from("sha256=");
    for byte in tag.as_ref() {
        header.push(char::from(HEX[usize::from(byte >> 4)]));
        header.push(char::from(HEX[usize::from(byte & 0xf)]));
    }
    header
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect()
}

/// The App's token to GitHub at `now`: a JSON Web Token naming the App as its issuer, signed
/// RS256 with its private key, issued a minute early (for a clock behind GitHub's) and expiring
/// nine minutes on, inside the ten GitHub allows. `None` only if signing fails, which a key that
/// parsed doesn't.
pub fn app_token(app: &GitHubApp, now: Timestamp) -> Option<String> {
    let seconds = now.get() / 1000;
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = URL_SAFE_NO_PAD.encode(format!(
        r#"{{"iat":{},"exp":{},"iss":"{}"}}"#,
        seconds - 60,
        seconds + 540,
        app.id
    ));
    let message = format!("{header}.{claims}");
    let mut signed = vec![0; app.key.0.public_modulus_len()];
    app.key
        .0
        .sign(
            &RSA_PKCS1_SHA256,
            &SystemRandom::new(),
            message.as_bytes(),
            &mut signed,
        )
        .ok()?;
    Some(format!("{message}.{}", URL_SAFE_NO_PAD.encode(signed)))
}

/// What a webhook delivery says, as far as Tidegate reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// A job was queued, waited, started, or completed.
    Job(JobFacts),
    /// A workflow run was requested, started, or completed: its facts the jobs' labels need.
    Run {
        /// The installation it came through.
        installation: GitHubId,
        /// The run's facts.
        facts: RunFacts,
    },
    /// The App was uninstalled from an account.
    Uninstalled(GitHubId),
    /// GitHub checking the webhook works.
    Ping,
    /// Anything else, which Tidegate ignores.
    Other,
}

/// A job's facts, from one of its deliveries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobFacts {
    /// The installation it came through.
    pub installation: GitHubId,
    /// The job's id.
    pub job: GitHubId,
    /// Its workflow run.
    pub run: GitHubId,
    /// The run's attempt, 1 unless it was re-run.
    pub attempt: i64,
    /// Its repository, `owner/repo`.
    pub repository: String,
    /// Whether the repository is public. Internal repositories are not.
    pub public: bool,
    /// Its workflow's name, which keys its runs' durations with the repository and its own name.
    pub workflow_name: String,
    /// Its name, with its matrix values.
    pub name: String,
    /// The run's head branch, if it has one.
    pub branch: Option<String>,
    /// Its repository's default branch.
    pub default_branch: Option<String>,
    /// Its runner labels, as `runs-on` named them.
    pub labels: Vec<String>,
    /// How it ended, once it has.
    pub completion: Option<Completion>,
}

/// How a job ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Completion {
    /// When its runner started it.
    pub started_at: Timestamp,
    /// When it completed.
    pub completed_at: Timestamp,
    /// Whether it got a runner at all: a job cancelled or skipped before one picked it up
    /// didn't, and GitHub bills it nothing.
    pub ran: bool,
}

/// A workflow run's facts that its jobs' labels need, which `workflow_job` doesn't carry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunFacts {
    /// The run's id.
    pub run: GitHubId,
    /// The workflow file's path, `.github/workflows/ci.yml`.
    pub workflow: String,
    /// The event that triggered it, such as `push`.
    pub event: String,
    /// Who triggered its first attempt, by login.
    pub actor: String,
}

/// A delivery's body that isn't the event its header says, or not one Tidegate can read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadableDelivery(pub String);

impl fmt::Display for UnreadableDelivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the delivery isn't one Tidegate can read: {}", self.0)
    }
}

/// Text from GitHub, as Postgres and Rust can hold it. A job's name is whatever its workflow
/// says, and JSON can spell two things neither takes: a null character, which Postgres refuses,
/// and half of a surrogate pair, which isn't Unicode. Each is read as U+FFFD, so no name keeps a
/// job from being recorded.
struct Text(String);

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TextVisitor;
        impl Visitor<'_> for TextVisitor {
            type Value = Text;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string")
            }

            fn visit_bytes<E: serde::de::Error>(self, bytes: &[u8]) -> Result<Text, E> {
                Ok(Text(
                    String::from_utf8_lossy(bytes).replace('\0', "\u{fffd}"),
                ))
            }
        }
        // As bytes, since `serde_json` refuses half a surrogate pair in a string but not there.
        deserializer.deserialize_bytes(TextVisitor)
    }
}

/// The first [`NAME_LENGTH`] characters of a name.
fn name(text: &Text) -> String {
    text.0.chars().take(NAME_LENGTH).collect()
}

#[derive(Deserialize)]
struct WireInstallation {
    id: i64,
}

#[derive(Deserialize)]
struct WireRepository {
    full_name: String,
    private: bool,
    #[serde(default)]
    default_branch: Option<Text>,
}

#[derive(Deserialize)]
struct WireJob {
    id: i64,
    run_id: i64,
    #[serde(default = "first_attempt")]
    run_attempt: i64,
    name: Text,
    #[serde(default)]
    workflow_name: Option<Text>,
    #[serde(default)]
    head_branch: Option<Text>,
    #[serde(default)]
    labels: Vec<Text>,
    #[serde(default)]
    runner_id: Option<i64>,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    completed_at: Option<String>,
}

fn first_attempt() -> i64 {
    1
}

#[derive(Deserialize)]
struct WireJobEvent {
    action: String,
    #[serde(default)]
    installation: Option<WireInstallation>,
    repository: WireRepository,
    workflow_job: WireJob,
}

#[derive(Deserialize)]
struct WireActor {
    login: String,
}

#[derive(Deserialize)]
struct WireRun {
    id: i64,
    path: Text,
    event: Text,
    #[serde(default)]
    actor: Option<WireActor>,
}

#[derive(Deserialize)]
struct WireRunEvent {
    #[serde(default)]
    installation: Option<WireInstallation>,
    workflow_run: WireRun,
}

#[derive(Deserialize)]
struct WireInstallationEvent {
    action: String,
    installation: WireInstallation,
}

/// What a delivery says: `event` is its `X-GitHub-Event` header, `body` its JSON. A job or run
/// that didn't come through an installation of the App is [`Delivery::Other`].
pub fn read_delivery(event: &str, body: &[u8]) -> Result<Delivery, UnreadableDelivery> {
    match event {
        "ping" => Ok(Delivery::Ping),
        "workflow_job" => {
            let wire: WireJobEvent = read_json(body)?;
            let Some(installation) = wire.installation else {
                return Ok(Delivery::Other);
            };
            read_job(
                installation.id,
                &wire.action,
                wire.repository,
                wire.workflow_job,
            )
            .map(Delivery::Job)
        }
        "workflow_run" => {
            let wire: WireRunEvent = read_json(body)?;
            let Some(installation) = wire.installation else {
                return Ok(Delivery::Other);
            };
            Ok(Delivery::Run {
                installation: github_id(installation.id)?,
                facts: read_wire_run(wire.workflow_run)?,
            })
        }
        "installation" => {
            let wire: WireInstallationEvent = read_json(body)?;
            if wire.action == "deleted" {
                Ok(Delivery::Uninstalled(github_id(wire.installation.id)?))
            } else {
                Ok(Delivery::Other)
            }
        }
        _ => Ok(Delivery::Other),
    }
}

/// A workflow run as GitHub's API answers it (`GET /repos/{repo}/actions/runs/{run}`).
pub fn read_run(body: &[u8]) -> Result<RunFacts, UnreadableDelivery> {
    read_wire_run(read_json(body)?)
}

fn read_json<'a, T: Deserialize<'a>>(body: &'a [u8]) -> Result<T, UnreadableDelivery> {
    serde_json::from_slice(body).map_err(|error| UnreadableDelivery(error.to_string()))
}

fn github_id(id: i64) -> Result<GitHubId, UnreadableDelivery> {
    GitHubId::try_from(id).map_err(|error| UnreadableDelivery(error.to_string()))
}

fn read_job(
    installation: i64,
    action: &str,
    repository: WireRepository,
    job: WireJob,
) -> Result<JobFacts, UnreadableDelivery> {
    // A queued job's `started_at` is when it was queued; only its completion says when its
    // runner started it, which is what GitHub bills from.
    let completion = if action == "completed" {
        let completed_at = job
            .completed_at
            .as_deref()
            .map(read_time)
            .transpose()?
            .ok_or_else(|| UnreadableDelivery("a completed job has no completed_at".to_owned()))?;
        let started_at = job
            .started_at
            .as_deref()
            .map(read_time)
            .transpose()?
            .unwrap_or(completed_at);
        Some(Completion {
            started_at,
            completed_at,
            ran: job.runner_id.is_some_and(|id| id > 0),
        })
    } else {
        None
    };
    Ok(JobFacts {
        installation: github_id(installation)?,
        job: github_id(job.id)?,
        run: github_id(job.run_id)?,
        attempt: job.run_attempt,
        repository: repository.full_name,
        public: !repository.private,
        workflow_name: job.workflow_name.as_ref().map_or_default(name),
        name: name(&job.name),
        branch: job
            .head_branch
            .map(|branch| branch.0)
            .filter(|branch| !branch.is_empty()),
        default_branch: repository.default_branch.map(|branch| branch.0),
        labels: job.labels.into_iter().map(|label| label.0).collect(),
        completion,
    })
}

fn read_wire_run(run: WireRun) -> Result<RunFacts, UnreadableDelivery> {
    Ok(RunFacts {
        run: github_id(run.id)?,
        workflow: workflow_file(&run.path.0).to_owned(),
        event: run.event.0,
        actor: run.actor.map_or_else(String::new, |actor| actor.login),
    })
}

/// A workflow's path without the ref it may carry (`ci.yml@refs/heads/main`), as the action reads
/// it: a file's name may hold `@` too, so the path ends at its `.yml` or `.yaml`.
fn workflow_file(path: &str) -> &str {
    [".yml@", ".yaml@"]
        .iter()
        .filter_map(|end| path.find(end).map(|at| at + end.len() - 1))
        .min()
        .and_then(|end| path.get(..end))
        .unwrap_or(path)
}

/// An ISO 8601 time GitHub wrote, such as `2026-12-04T10:00:00Z`, in epoch milliseconds.
fn read_time(text: &str) -> Result<Timestamp, UnreadableDelivery> {
    let time: jiff::Timestamp = text
        .parse()
        .map_err(|error: jiff::Error| UnreadableDelivery(error.to_string()))?;
    Timestamp::try_from(time.as_millisecond())
        .map_err(|error| UnreadableDelivery(error.to_string()))
}

/// The account of an installation a GitHub App's API answers (`GET /app/installations/{id}`), or
/// `None` for one no one can connect: suspended, when GitHub delivers nothing and answers nothing
/// about an organization's members, or on an enterprise, which has no jobs of its own.
pub fn read_installation(body: &[u8]) -> Result<Option<GitHubAccount>, UnreadableDelivery> {
    #[derive(Deserialize)]
    struct Account {
        id: i64,
        #[serde(default)]
        login: String,
        #[serde(rename = "type", default)]
        kind: String,
    }
    #[derive(Deserialize)]
    struct Installation {
        account: Account,
        #[serde(default)]
        suspended_at: Option<String>,
    }
    let wire: Installation = read_json(body)?;
    let kind = match wire.account.kind.as_str() {
        _ if wire.suspended_at.is_some() => return Ok(None),
        "Organization" => GitHubAccountKind::Organization,
        "User" => GitHubAccountKind::User,
        _ => return Ok(None),
    };
    Ok(Some(GitHubAccount {
        id: github_id(wire.account.id)?,
        login: wire.account.login,
        kind,
    }))
}

/// An installation's access token (`POST /app/installations/{id}/access_tokens`).
pub fn read_installation_token(body: &[u8]) -> Result<String, UnreadableDelivery> {
    #[derive(Deserialize)]
    struct Token {
        token: String,
    }
    read_json::<Token>(body).map(|wire| wire.token)
}

/// A user's login (`GET /user/{id}`).
pub fn read_login(body: &[u8]) -> Result<String, UnreadableDelivery> {
    #[derive(Deserialize)]
    struct User {
        login: String,
    }
    read_json::<User>(body).map(|wire| wire.login)
}

/// Where a person stands in the GitHub account an installation is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// They own it: an active owner of the organization, or the account itself.
    Owner,
    /// An active member of the organization who isn't an owner.
    Member,
    /// Neither, as far as GitHub says: someone who may not know the installation exists.
    Stranger,
}

/// Where an organization membership (`GET /orgs/{org}/memberships/{login}`) puts a person. One
/// invited who hasn't accepted isn't a member yet.
pub fn read_membership(body: &[u8]) -> Result<Standing, UnreadableDelivery> {
    #[derive(Deserialize)]
    struct Membership {
        state: String,
        role: String,
    }
    read_json::<Membership>(body).map(|wire| match (wire.state.as_str(), wire.role.as_str()) {
        ("active", "admin") => Standing::Owner,
        ("active", _) => Standing::Member,
        _ => Standing::Stranger,
    })
}

/// A standard GitHub-hosted runner's SKU, by the label GitHub gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sku {
    /// GitHub's name for it, such as `actions_linux`.
    pub name: &'static str,
    /// Whether GitHub bills nothing for it in a public repository: the standard runners, not
    /// the larger.
    pub free_in_public: bool,
}

impl Sku {
    const fn standard(name: &'static str) -> Self {
        Self {
            name,
            free_in_public: true,
        }
    }

    const fn larger(name: &'static str) -> Self {
        Self {
            name,
            free_in_public: false,
        }
    }

    /// The meter its minutes count on: `github.` and the SKU with `_` as `-`, then `.minutes`.
    pub fn meter(self) -> Option<MeterId> {
        MeterId::parse(&format!("github.{}.minutes", self.name.replace('_', "-"))).ok()
    }
}

/// The SKU of one of GitHub's own runner labels, in whatever case the workflow wrote it, since
/// GitHub's labels ignore case: `ubuntu-latest` and `ubuntu-24.04` (`-arm` too), `ubuntu-slim`,
/// `windows-latest` and `windows-2025` (`-arm` too, and either with a Visual Studio's year, as in
/// `windows-2025-vs2026`), `macos-latest` and `macos-15` (`-intel`, `-large`, and `-xlarge` too),
/// and `xcode-27` (`-xlarge` too), which is macOS. Any other label, a larger runner's chosen name
/// such as `ubuntu-8core` included, has none.
pub fn standard_sku(label: &str) -> Option<Sku> {
    let label = label.to_ascii_lowercase();
    // A version: `latest`, or digits with at most one dot inside.
    let version = |text: &str, dotted: bool| {
        text == "latest"
            || match text.split_once('.') {
                Some((major, minor)) => dotted && is_digits(major) && is_digits(minor),
                None => is_digits(text),
            }
    };
    if label == "ubuntu-slim" {
        return Some(Sku::standard("actions_linux_slim"));
    }
    if let Some(rest) = label.strip_prefix("ubuntu-") {
        return match rest.strip_suffix("-arm") {
            Some(v) if v != "latest" && version(v, true) => {
                Some(Sku::standard("actions_linux_arm"))
            }
            None if version(rest, true) => Some(Sku::standard("actions_linux")),
            Some(_) | None => None,
        };
    }
    if let Some(rest) = label.strip_prefix("windows-") {
        let (rest, sku) = match rest.strip_suffix("-arm") {
            Some(rest) => (rest, "actions_windows_arm"),
            None => (rest, "actions_windows"),
        };
        let v = match rest.split_once("-vs") {
            Some((v, year)) if is_digits(year) => v,
            Some(_) | None => rest,
        };
        return version(v, false).then_some(Sku::standard(sku));
    }
    if let Some(rest) = label
        .strip_prefix("macos-")
        .or_else(|| label.strip_prefix("xcode-"))
    {
        let (v, size) = match rest.rsplit_once('-') {
            Some((v, size)) => (v, Some(size)),
            None => (rest, None),
        };
        if !version(v, false) {
            return None;
        }
        return match size {
            None | Some("intel") => Some(Sku::standard("actions_macos")),
            Some("large") => Some(Sku::larger("macos_l")),
            Some("xlarge") => Some(Sku::larger("macos_xl")),
            Some(_) => None,
        };
    }
    None
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// Why a job isn't metered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Skip {
    /// Its runner is self-hosted, which GitHub doesn't bill, and the connection names no meter
    /// for `self-hosted`.
    SelfHosted,
    /// A standard runner in a public repository, which GitHub doesn't bill, and the connection
    /// doesn't count those minutes.
    Free,
    /// No meter for its runner: a label neither GitHub's own nor one the connection names.
    Unpriced,
    /// It completed without a runner, so GitHub billed nothing.
    NeverRan,
    /// The meter its runner counts on isn't one the organization has.
    MeterMissing,
    /// A budget in micro-dollars counts its meter, which has no price.
    Unpriceable,
}

impl Skip {
    /// The reason as the tables spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SelfHosted => "self-hosted",
            Self::Free => "free",
            Self::Unpriced => "unpriced",
            Self::NeverRan => "never-ran",
            Self::MeterMissing => "meter-missing",
            Self::Unpriceable => "unpriceable",
        }
    }
}

/// The meter a job's minutes count on, or why it has none (DESIGN.md, "GitHub Actions"): the
/// first of its labels the connection names a meter for; else none for a self-hosted runner; else
/// its standard label's SKU's, unless it is free in a public repository; else none. Labels ignore
/// case, as GitHub's do.
pub fn runner_meter(
    labels: &[String],
    public: bool,
    settings: &GitHubSettings,
) -> Result<MeterId, Skip> {
    if let Some(meter) = labels
        .iter()
        .find_map(|label| settings.runner_meters.get(label))
    {
        return Ok(meter.clone());
    }
    if labels
        .iter()
        .any(|label| label.eq_ignore_ascii_case(SELF_HOSTED))
    {
        return Err(Skip::SelfHosted);
    }
    let Some(sku) = labels.iter().find_map(|label| standard_sku(label)) else {
        return Err(Skip::Unpriced);
    };
    if public && sku.free_in_public && !settings.count_free_minutes {
        return Err(Skip::Free);
    }
    sku.meter().ok_or(Skip::Unpriced)
}

/// A completed job's minutes, as GitHub bills them: `max(1, ⌈(completed − started) / 60 s⌉)`, or
/// 0 for a job that never got a runner.
pub fn minutes(completion: Completion) -> u64 {
    if !completion.ran {
        return 0;
    }
    let elapsed = completion
        .completed_at
        .get()
        .saturating_sub(completion.started_at.get());
    let minutes = u64::try_from(elapsed).unwrap_or(0).div_ceil(60_000);
    minutes.max(1)
}

/// The minutes a job reserves while it runs: the 90th percentile, by nearest rank, of its recent
/// runs' minutes (`recent`, its last [`RECENT_RUNS`]), which of ten is the second longest; or the
/// connection's estimate, for a job with none.
pub fn estimate(recent: &[i64], fallback: EstimateMinutes) -> u64 {
    let mut sorted: Vec<u64> = recent
        .iter()
        .take(RECENT_RUNS)
        .map(|&minutes| u64::try_from(minutes).unwrap_or(0))
        .collect();
    if sorted.is_empty() {
        return u64::from(fallback.get());
    }
    sorted.sort_unstable();
    let rank = (sorted.len() * 9).div_ceil(10);
    sorted
        .get(rank.saturating_sub(1))
        .copied()
        .unwrap_or(1)
        .max(1)
}

/// A job's reservation id, which the action uses too: `github-actions:{job}`.
pub fn reservation_id(job: GitHubId) -> Option<ReservationId> {
    ReservationId::parse(&format!("github-actions:{job}")).ok()
}

/// What a job's reservation names, from its facts and its run's.
#[derive(Clone, Debug)]
pub struct JobForPlan<'a> {
    /// The job's id.
    pub job: GitHubId,
    /// Its repository.
    pub repository: &'a str,
    /// Its name.
    pub name: &'a str,
    /// Its head branch, if any.
    pub branch: Option<&'a str>,
}

/// A job's reservation: its id, `minutes` on `meter`, and its labels (DESIGN.md, "What the App
/// and the action share"), each value cut to a label value's 256 characters, and any that would
/// be empty left out.
pub fn reservation(
    job: &JobForPlan<'_>,
    run: &RunFacts,
    meter: MeterId,
    minutes: u64,
) -> Option<ReserveRequest> {
    let pairs = [
        ("github.repository", Some(job.repository)),
        ("github.workflow", Some(run.workflow.as_str())),
        ("github.job", Some(job.name)),
        ("github.actor", Some(run.actor.as_str())),
        ("github.event", Some(run.event.as_str())),
        ("github.branch", job.branch),
    ];
    let mut labels = BTreeMap::new();
    for (key, value) in pairs {
        let Some(value) = value else { continue };
        let value: String = value.chars().take(256).collect();
        if value.is_empty() {
            continue;
        }
        labels.insert(LabelKey::parse(key).ok()?, LabelValue::parse(&value).ok()?);
    }
    let quantity = Quantity::new(minutes).ok()?;
    Some(ReserveRequest {
        id: reservation_id(job.job)?,
        quantities: Quantities::new(BTreeMap::from([(meter, quantity)])).ok()?,
        labels: Labels::new(labels).ok()?,
    })
}

/// The id of the reservation the App makes for what the shared one ([`reservation_id`]) leaves
/// out of a job: `github-actions:{job}:` and a SHA-256 of the job and its connection's key's hash.
/// Every try of a step finds the same id, and no one else can work it out, since the hash is never
/// shown, so no other key can take it first or settle it.
pub fn own_reservation_id(job: GitHubId, key: &KeyHash) -> Option<ReservationId> {
    let secret = sha256_hex(&format!("{job}:{}", key.as_str()));
    ReservationId::parse(&format!("github-actions:{job}:{secret}")).ok()
}

/// A plan's one meter, at `minutes`.
pub fn at_minutes(plan: &ReserveRequest, minutes: u64) -> Option<Quantities> {
    let (meter, _) = plan.quantities.iter().next()?;
    Quantities::new(BTreeMap::from([(
        meter.clone(),
        Quantity::new(minutes).ok()?,
    )]))
    .ok()
}

/// The labels a reservation must share with a job's plan to be the job's, besides the branch
/// ([`same_branch`]).
const IDENTIFYING: [&str; 5] = [
    "github.repository",
    "github.workflow",
    "github.job",
    "github.actor",
    "github.event",
];

/// Whether `held`'s branch is the one the action gives the job of `plan`. The action reads it
/// from the workflow run's own variables, and GitHub's webhook gives the run's head branch, which
/// are the same but for two kinds of event:
///
/// - A pull request's review or review comment runs on the pull request's merge ref
///   (`12/merge`), or on the branch it was merged into once it is merged. The webhook doesn't say
///   which branch that is, so only the repository's default branch is taken for it.
/// - A deployment made from a commit has no ref, so the action gives no branch.
fn same_branch(
    plan: &ReserveRequest,
    default_branch: Option<&str>,
    held: &StoredReservation,
) -> bool {
    let Some(branch) = plan.labels.get("github.branch").map(LabelValue::as_str) else {
        return true;
    };
    let held = held.labels.get("github.branch").map(LabelValue::as_str);
    if held == Some(branch) {
        return true;
    }
    match (
        plan.labels.get("github.event").map(LabelValue::as_str),
        held,
    ) {
        (Some("pull_request_review" | "pull_request_review_comment"), Some(held)) => {
            held.strip_suffix("/merge").is_some_and(is_digits) || default_branch == Some(held)
        }
        (Some("deployment" | "deployment_status"), None) => true,
        _ => false,
    }
}

/// How many of a job's minutes `held`, the reservation under the job's shared id, counts: its
/// estimate, or what it settled at. `None` if it doesn't cover the job, so counts none of them:
/// it covers the job only if the budgets that would count `plan`, in the connection's app and
/// environment, count it, which takes the plan's meter alone, that app and environment, and the
/// labels that say which job it is. `default_branch` is the job's repository's.
pub fn counted_minutes(
    plan: &ReserveRequest,
    default_branch: Option<&str>,
    app: Option<&AppId>,
    environment: &EnvironmentId,
    held: &StoredReservation,
) -> Option<u64> {
    let [line] = held.lines.as_slice() else {
        return None;
    };
    let labelled = IDENTIFYING.iter().all(|key| {
        plan.labels
            .get(key)
            .is_none_or(|value| held.labels.get(key) == Some(value))
    }) && same_branch(plan, default_branch, held);
    let covers = held.app.as_ref() == app
        && held.environment == *environment
        && plan.quantities.get(line.meter.as_str()).is_some()
        && labelled;
    covers.then(|| line.actual.unwrap_or(line.estimate).get())
}

/// What came of a job's reservation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Reserved, or its minutes counted without a reservation first, for one that completed
    /// before it was reserved.
    Granted,
    /// A budget refused it.
    Denied,
    /// Another caller, such as the action, had reserved it first, for as many minutes.
    Covered,
    /// Nothing to meter.
    Skipped,
}

impl Outcome {
    /// The outcome as the tables spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Denied => "denied",
            Self::Covered => "covered",
            Self::Skipped => "skipped",
        }
    }

    /// The outcome the tables spell `text`, if it is one.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "granted" => Some(Self::Granted),
            "denied" => Some(Self::Denied),
            "covered" => Some(Self::Covered),
            "skipped" => Some(Self::Skipped),
            _ => None,
        }
    }
}

/// Where a job stands, as its row says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is one column of the job's row, which the step reads as it stands"
)]
pub struct JobState {
    /// Whether its reservation is planned.
    pub planned: bool,
    /// What came of it, once decided.
    pub outcome: Option<Outcome>,
    /// Whether it has completed.
    pub completed: bool,
    /// When GitHub answered its run's cancellation ([`Cancellation::taken`]), once it has.
    pub cancelled_at: Option<Timestamp>,
    /// Whether GitHub has accepted its run's cancellation by force.
    pub force_cancelled: bool,
    /// Whether its minutes are counted.
    pub settled: bool,
}

/// One step of the worker's on a job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Choose its meter and quantity, and write its reservation down.
    Plan,
    /// Reserve what it planned.
    Reserve,
    /// Cancel its run, which a budget denied.
    Cancel,
    /// Cancel its run by force, since it is still going.
    ForceCancel,
    /// Count the minutes it ran.
    Count,
}

/// What a job's row asks for next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// A step, now.
    Now(Step),
    /// Another look, then, unless a delivery changes the job first.
    At(Timestamp),
    /// Nothing, unless a delivery changes the job.
    Nothing,
}

/// What a job's row asks for next, at `now` (DESIGN.md, "GitHub Actions"). A completed job's
/// minutes are counted whatever came of its reservation, and one that completed before it was
/// reserved isn't put to a budget, which can no longer stop it.
pub fn next_step(state: JobState, now: Timestamp) -> Next {
    match state.outcome {
        None if !state.planned => Next::Now(Step::Plan),
        None | Some(Outcome::Granted | Outcome::Denied | Outcome::Covered) if state.completed => {
            if state.settled {
                Next::Nothing
            } else {
                Next::Now(Step::Count)
            }
        }
        None => Next::Now(Step::Reserve),
        Some(Outcome::Skipped | Outcome::Granted | Outcome::Covered) => Next::Nothing,
        Some(Outcome::Denied) => match state.cancelled_at {
            None => Next::Now(Step::Cancel),
            Some(_) if state.force_cancelled => Next::Nothing,
            Some(cancelled_at) => {
                match Timestamp::try_from(cancelled_at.get().saturating_add(CLEANUP_MS)) {
                    Ok(over) if over > now => Next::At(over),
                    Ok(_) | Err(_) => Next::Now(Step::ForceCancel),
                }
            }
        },
    }
}

/// How long a step that failed for the `tries`th time waits to be tried again: five seconds,
/// doubling, at most five minutes; or `None` once it has had [`MAX_TRIES`], when it is given up.
pub fn retry_after_ms(tries: i32) -> Option<i64> {
    if tries >= MAX_TRIES {
        return None;
    }
    let doublings = u32::try_from(tries.saturating_sub(1).clamp(0, 16)).unwrap_or(0);
    Some((5_000_i64 << doublings).min(300_000))
}

/// How the App asks GitHub to cancel a workflow run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cancellation {
    /// As a person would: a job's `if: always()` steps still run.
    Plain,
    /// By force, which leaves nothing in it running.
    Forced,
}

impl Cancellation {
    /// The endpoint's last segment, after `POST …/actions/runs/{run}/`.
    pub fn endpoint(self) -> &'static str {
        match self {
            Self::Plain => "cancel",
            Self::Forced => "force-cancel",
        }
    }

    /// Whether `status` ends the asking; any other is tried again, a `403` included, since
    /// GitHub's rate limits answer it too. GitHub answers `409` for a run it can't cancel as it
    /// stands: usually one already over, but also one still going, such as one not queued yet. A
    /// plain cancellation leaves that to the forced one, which is due if the job hasn't completed
    /// in [`CLEANUP_MS`]. Nothing comes after the forced one, so it is asked for until GitHub
    /// accepts it or the job completes.
    pub fn taken(self, status: u16) -> bool {
        match status {
            200..=299 => true,
            409 => self == Self::Plain,
            _ => false,
        }
    }
}
