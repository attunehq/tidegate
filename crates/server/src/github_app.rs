//! The GitHub App's I/O half (DESIGN.md, "GitHub Actions"): its calls to GitHub's API as the App
//! and as an installation, the webhook GitHub delivers to, the worker that reserves, cancels,
//! and settles each job, and the cleaner. What each call and step decides is the domain's
//! (`tidegate_domain::github_app`), and the rows the store's (`tidegate_store::github_app`).
//!
//! The webhook only records: it checks the delivery's signature, merges what it says into the
//! job's or run's row, and wakes this replica's worker. Every call to GitHub, and every
//! reservation, is the worker's, off the request path, so a slow GitHub or a busy ledger never
//! fails a delivery GitHub won't retry.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use reqwest::Method;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderValue, USER_AGENT};
use snafu::{OptionExt as _, ResultExt as _, Snafu};
use tidegate_domain::access::{Caller, Refused};
use tidegate_domain::errors::{
    BadRequest, ConnectGitHubError, GitHubUnavailable, InstallationNotFound, Never, NotGitHubOwner,
    ReserveError, SettleError,
};
use tidegate_domain::github_app::{
    API_VERSION, Cancelled, Delivery, GitHubApp, JobForPlan, JobState, Outcome, RunFacts, Skip,
    Step, app_token, estimate, minutes, next_step, owns, read_cancel_status, read_delivery,
    read_installation, read_installation_token, read_login, read_owner, read_run, reservation,
    retry_after_ms, runner_meter, signature_matches,
};
use tidegate_domain::maps::Quantities;
use tidegate_domain::model::{GitHubAccount, GitHubAccountKind, SettleRequest};
use tidegate_domain::num::{GitHubId, Quantity, Timestamp};
use tidegate_store::github_app::{
    self as rows, Claimed, Context, GitHubStoreError, Progress, Recorded,
};
use tidegate_store::tenants::StoreError;
use url::Url;

use crate::AppState;
use crate::http::error::ApiError;
use crate::log::fields;
use crate::outside::OutsideError;

/// How often each replica's worker looks for due jobs when nothing wakes it sooner.
pub const WORK_EVERY: Duration = Duration::from_secs(2);

/// How often each replica's cleaner deletes what the App no longer needs.
pub const CLEAN_EVERY: Duration = Duration::from_hours(1);

/// Why a call to GitHub's API failed.
#[derive(Debug, Snafu)]
pub enum GitHubCallError {
    /// GitHub couldn't be reached, or its answer couldn't be read off the wire.
    #[snafu(display("GitHub's API couldn't be reached to {call}"))]
    Unreachable {
        /// What the call was for, such as `cancel a run`.
        call: &'static str,
        /// The failure.
        source: OutsideError,
    },
    /// GitHub answered with a status the call doesn't take.
    #[snafu(display("GitHub answered {status} when asked to {call}"))]
    Status {
        /// What the call was for.
        call: &'static str,
        /// Its status.
        status: u16,
    },
    /// GitHub's answer wasn't what the call reads.
    #[snafu(display("GitHub's answer when asked to {call} couldn't be read: {message}"))]
    Unreadable {
        /// What the call was for.
        call: &'static str,
        /// What was wrong with it.
        message: String,
    },
    /// The App's token couldn't be signed, which a key that parsed at start doesn't do.
    #[snafu(display("the GitHub App's token couldn't be signed"))]
    Signing,
}

/// One call to GitHub's API: `path` under the App's API address, with `token` as its bearer.
/// Its status, and its body. Redirects aren't followed (the client follows none), so a token is
/// only ever sent to GitHub's API.
async fn call(
    state: &AppState,
    app: &GitHubApp,
    method: Method,
    path: &str,
    token: &str,
    call: &'static str,
) -> Result<(u16, Bytes), GitHubCallError> {
    let url: Url = app
        .api
        .join(path)
        .map_err(|error| GitHubCallError::Unreadable {
            call,
            message: format!("{path:?} isn't a path under GitHub's API: {error}"),
        })?;
    let mut bearer = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_invalid| GitHubCallError::Signing)?;
    bearer.set_sensitive(true);
    let answer = state
        .http
        .call(|client| {
            client
                .request(method, url)
                .header(AUTHORIZATION, bearer)
                .header(
                    ACCEPT,
                    HeaderValue::from_static("application/vnd.github+json"),
                )
                // GitHub's API refuses a request without one.
                .header(USER_AGENT, HeaderValue::from_static("Tidegate"))
                .header(
                    "x-github-api-version",
                    HeaderValue::from_static(API_VERSION),
                )
        })
        .await
        .context(UnreachableSnafu { call })?;
    let body = answer.body.context(UnreachableSnafu { call })?;
    Ok((answer.status.as_u16(), body))
}

/// The App's own token, now.
fn app_jwt(state: &AppState, app: &GitHubApp) -> Result<String, GitHubCallError> {
    app_token(app, state.clock.now()).context(SigningSnafu)
}

/// Reads a 2xx answer's body with `read`, or fails with its status.
fn answer<T>(
    call: &'static str,
    (status, body): (u16, Bytes),
    read: impl FnOnce(&[u8]) -> Result<T, tidegate_domain::github_app::UnreadableDelivery>,
) -> Result<T, GitHubCallError> {
    if !(200..300).contains(&status) {
        return StatusSnafu { call, status }.fail();
    }
    read(&body).map_err(|unreadable| GitHubCallError::Unreadable {
        call,
        message: unreadable.0,
    })
}

/// The account an installation of the App is on, as the App asks GitHub, or `None` if the App
/// has no such installation.
pub async fn installation_account(
    state: &AppState,
    app: &GitHubApp,
    installation: GitHubId,
) -> Result<Option<GitHubAccount>, GitHubCallError> {
    let name = "read an installation";
    let jwt = app_jwt(state, app)?;
    let answered = call(
        state,
        app,
        Method::GET,
        &format!("app/installations/{installation}"),
        &jwt,
        name,
    )
    .await?;
    if answered.0 == 404 {
        return Ok(None);
    }
    answer(name, answered, read_installation).map(Some)
}

/// A token to act as an installation, good for an hour. Never kept: each step that calls GitHub
/// asks for its own.
async fn installation_token(
    state: &AppState,
    app: &GitHubApp,
    installation: GitHubId,
) -> Result<String, GitHubCallError> {
    let name = "issue an installation's token";
    let jwt = app_jwt(state, app)?;
    let answered = call(
        state,
        app,
        Method::POST,
        &format!("app/installations/{installation}/access_tokens"),
        &jwt,
        name,
    )
    .await?;
    answer(name, answered, read_installation_token)
}

/// Whether the GitHub account `person` owns `account`, the installation's (DESIGN.md,
/// "Connecting an installation"): the account itself, for a person's own; for an organization,
/// an active owner, as the installation asks GitHub (organization Members read).
pub async fn owns_installation(
    state: &AppState,
    app: &GitHubApp,
    installation: GitHubId,
    account: &GitHubAccount,
    person: GitHubId,
) -> Result<bool, GitHubCallError> {
    if account.kind == GitHubAccountKind::User {
        return Ok(owns(account, person, false));
    }
    let token = installation_token(state, app, installation).await?;
    let name = "read a person's login";
    let answered = call(
        state,
        app,
        Method::GET,
        &format!("user/{person}"),
        &token,
        name,
    )
    .await?;
    let login = answer(name, answered, read_login)?;
    let name = "read an organization's membership";
    let answered = call(
        state,
        app,
        Method::GET,
        &format!("orgs/{}/memberships/{login}", account.login),
        &token,
        name,
    )
    .await?;
    // Not a member, or not one the installation may see.
    if answered.0 == 404 {
        return Ok(false);
    }
    let owner = answer(name, answered, read_owner)?;
    Ok(owns(account, person, owner))
}

/// Checks that `person`'s GitHub account owns `installation`'s, and answers the account, for
/// connecting it.
pub async fn check_owner(
    state: &AppState,
    app: &GitHubApp,
    installation: GitHubId,
    person: GitHubId,
) -> Result<GitHubAccount, ConnectGitHubError> {
    let unavailable = |error: GitHubCallError| {
        state.log.warning(
            "GitHub couldn't be asked who owns an installation",
            fields([
                ("installation", installation.as_i64().into()),
                (
                    "error",
                    snafu::Report::from_error(&error).to_string().into(),
                ),
            ]),
        );
        ConnectGitHubError::GitHubUnavailable(GitHubUnavailable {})
    };
    let account = installation_account(state, app, installation)
        .await
        .map_err(unavailable)?
        .ok_or(ConnectGitHubError::InstallationNotFound(
            InstallationNotFound { installation },
        ))?;
    let owner = owns_installation(state, app, installation, &account, person)
        .await
        .map_err(unavailable)?;
    if !owner {
        return Err(ConnectGitHubError::NotGitHubOwner(NotGitHubOwner {
            account: account.login,
        }));
    }
    Ok(account)
}

/// A workflow run's facts, as an installation reads them from GitHub, for a job whose run's
/// delivery hasn't come.
async fn fetch_run(
    state: &AppState,
    app: &GitHubApp,
    token: &str,
    repository: &str,
    run: GitHubId,
) -> Result<RunFacts, GitHubCallError> {
    let name = "read a workflow run";
    let answered = call(
        state,
        app,
        Method::GET,
        &format!("repos/{repository}/actions/runs/{run}"),
        token,
        name,
    )
    .await?;
    answer(name, answered, read_run)
}

/// `POST /github/webhook`: GitHub's delivery of an event of the App's. 401 unless its signature
/// is the App's; 404 on a deployment without the App. A job's or run's facts are recorded, and
/// the worker woken for a job that is now due: `202`. A ping, or an event Tidegate doesn't read,
/// is `204`.
pub async fn webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError<Never>> {
    let Some(app) = state.github_app.as_deref() else {
        return Ok(StatusCode::NOT_FOUND);
    };
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    if !signature_matches(&app.webhook_secret, &body, header("x-hub-signature-256")) {
        return Err(ApiError::Unauthorized);
    }
    let event = header("x-github-event").unwrap_or_default();
    let delivery = read_delivery(event, &body).map_err(|unreadable| {
        ApiError::BadRequest(BadRequest::new(format!(
            "the {event} delivery couldn't be read: {}",
            unreadable.0
        )))
    })?;
    let now = state.clock.now();
    let recorded = match delivery {
        Delivery::Job(facts) => rows::record_job(&state.pool, &facts, now).await,
        Delivery::Run {
            installation,
            facts,
        } => rows::record_run(&state.pool, installation, &facts, now).await,
        Delivery::Uninstalled(installation) => {
            rows::record_uninstalled(&state.pool, installation, now)
                .await
                .map(|()| Recorded::Unchanged)
        }
        Delivery::Ping | Delivery::Other => return Ok(StatusCode::NO_CONTENT),
    }
    .map_err(|error| ApiError::failed(&error))?;
    if recorded == Recorded::Due {
        state.github_jobs.notify_one();
    }
    Ok(StatusCode::ACCEPTED)
}

/// Why a job's step failed: it is tried again, and given up after its tenth try.
#[derive(Debug, Snafu)]
pub enum StepError {
    /// A call to GitHub failed.
    #[snafu(transparent)]
    GitHub {
        /// The failure.
        source: GitHubCallError,
    },
    /// The organization's ledger failed.
    #[snafu(display("the organization's ledger failed"))]
    Ledger {
        /// The failure.
        source: StoreError,
    },
    /// The organization refused the connection's key, such as its admission policy turning
    /// calls away for now.
    #[snafu(display("the organization refused the connection's key: {refused:?}"))]
    KeyRefused {
        /// Why.
        refused: Refused,
    },
    /// The App's rows failed.
    #[snafu(transparent)]
    Rows {
        /// The failure.
        source: GitHubStoreError,
    },
    /// The job's facts don't make a reservation, such as a label value a reservation can't
    /// hold, or a planned job without its plan.
    #[snafu(display("the job's reservation couldn't be made from its facts"))]
    Unplannable,
}

/// The task `serve` runs on each replica when the App is configured: the worker, which takes
/// every due job's step, then waits for its replica's webhook to wake it or [`WORK_EVERY`],
/// until the server drains.
pub async fn worker_task(state: AppState, app: Arc<GitHubApp>) {
    while !state.draining.is_draining() {
        work_due(&state, &app).await;
        tokio::select! {
            () = state.github_jobs.notified() => {}
            () = tokio::time::sleep(WORK_EVERY) => {}
        }
    }
}

/// Takes due jobs' steps until none is due, or the server drains.
pub async fn work_due(state: &AppState, app: &GitHubApp) {
    while !state.draining.is_draining() {
        match work_one(state, app).await {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                state.log.error(
                    "The GitHub App's worker couldn't claim or write a job",
                    fields([(
                        "error",
                        snafu::Report::from_error(&error).to_string().into(),
                    )]),
                );
                return;
            }
        }
    }
}

/// Claims one due job and takes its step, writing what came of it. Whether there was one.
pub async fn work_one(state: &AppState, app: &GitHubApp) -> Result<bool, GitHubStoreError> {
    let now = state.clock.now();
    let lease = format!("{:032x}", rand::random::<u128>());
    let Some(job) = rows::claim(&state.pool, now, &lease).await? else {
        return Ok(false);
    };
    match step(state, app, &job).await {
        Ok(progress) => {
            rows::finish(&state.pool, &job, &progress, state.clock.now()).await?;
        }
        Err(error) => {
            let message = snafu::Report::from_error(&error).to_string();
            let tries = job.tries.saturating_add(1);
            let now = state.clock.now();
            let retry = retry_after_ms(tries)
                .and_then(|wait| Timestamp::try_from(now.get().saturating_add(wait)).ok());
            rows::fail(&state.pool, &job, &message, retry, now).await?;
            let line = fields([
                ("tenant", job.tenant.as_str().into()),
                ("installation", job.installation.as_i64().into()),
                ("job", job.job.as_i64().into()),
                ("tries", tries.into()),
                ("error", message.into()),
            ]);
            if retry.is_some() {
                state.log.warning("A GitHub job's step failed", line);
            } else {
                state
                    .log
                    .error("A GitHub job's step failed for the last time", line);
            }
        }
    }
    Ok(true)
}

/// The one step a claimed job's row asks for, and what came of it.
async fn step(state: &AppState, app: &GitHubApp, job: &Claimed) -> Result<Progress, StepError> {
    // Gone while it was claimed: disconnecting deletes its rows, so there is nothing to write.
    let Some(context) = rows::context(&state.pool, job).await? else {
        return Ok(Progress::default());
    };
    let before = JobState {
        planned: job.plan.is_some(),
        outcome: job.outcome,
        completed: job.completion.is_some(),
        cancelled: job.cancelled,
        settled: job.settled,
    };
    let mut progress = match next_step(before) {
        Step::Plan => plan(state, app, job, context).await?,
        Step::Reserve => reserve(state, job, &context).await?,
        Step::Cancel => cancel(state, app, job).await?,
        Step::Settle => settle(state, job, &context).await?,
        Step::Done => return Ok(Progress::default()),
    };
    let after = JobState {
        planned: before.planned || progress.plan.is_some(),
        outcome: progress
            .outcome
            .map(|(outcome, _)| outcome)
            .or(before.outcome),
        completed: before.completed,
        cancelled: before.cancelled || progress.cancelled,
        settled: before.settled || progress.settled,
    };
    progress.more = next_step(after) != Step::Done;
    Ok(progress)
}

/// A job skipped, with why.
fn skipped(why: Skip) -> Progress {
    Progress {
        outcome: Some((Outcome::Skipped, Some(why))),
        ..Progress::default()
    }
}

/// Plans a job's reservation: its meter, its minutes (its estimate, or what it ran if it has
/// completed), and its labels, which need its run's facts, read from GitHub if no delivery
/// brought them.
async fn plan(
    state: &AppState,
    app: &GitHubApp,
    job: &Claimed,
    context: Context,
) -> Result<Progress, StepError> {
    if job.completion.is_some_and(|completion| !completion.ran) {
        return Ok(skipped(Skip::NeverRan));
    }
    let meter = match runner_meter(&job.labels, job.public, &context.settings) {
        Ok(meter) => meter,
        Err(why) => return Ok(skipped(why)),
    };
    let run = if let Some(run) = context.run {
        run
    } else {
        let token = installation_token(state, app, job.installation).await?;
        let run = fetch_run(state, app, &token, &job.repository, job.run).await?;
        rows::record_run(&state.pool, job.installation, &run, state.clock.now()).await?;
        run
    };
    let quantity = job.completion.map_or_else(
        || estimate(&context.recent, context.settings.estimate_minutes),
        minutes,
    );
    let request = reservation(
        &JobForPlan {
            job: job.job,
            repository: &job.repository,
            name: &job.name,
            branch: job.branch.as_deref(),
        },
        &run,
        meter.clone(),
        quantity,
    )
    .context(UnplannableSnafu)?;
    Ok(Progress {
        plan: Some((request, meter)),
        ..Progress::default()
    })
}

/// Reserves what a job planned, as its connection's key.
async fn reserve(
    state: &AppState,
    job: &Claimed,
    context: &Context,
) -> Result<Progress, StepError> {
    let plan = job.plan.as_ref().context(UnplannableSnafu)?;
    let called = state
        .tenants
        .get(job.tenant.clone())
        .reserve(&Caller::Key(context.key.clone()), plan)
        .await
        .context(LedgerSnafu)?;
    let decided = called.map_err(|refused| StepError::KeyRefused { refused })?;
    let outcome = match decided {
        Ok(_) => (Outcome::Granted, None),
        Err(ReserveError::Denied(_)) => (Outcome::Denied, None),
        Err(ReserveError::ReservationConflict(_)) => (Outcome::Covered, None),
        Err(ReserveError::UnknownMeter(_)) => (Outcome::Skipped, Some(Skip::MeterMissing)),
        Err(ReserveError::UnpricedMeter(_)) => (Outcome::Skipped, Some(Skip::Unpriceable)),
    };
    Ok(Progress {
        outcome: Some(outcome),
        ..Progress::default()
    })
}

/// Cancels the workflow run of a job a budget denied. GitHub refusing it for good (the App's
/// permission taken away, say) ends the step too, with why.
async fn cancel(state: &AppState, app: &GitHubApp, job: &Claimed) -> Result<Progress, StepError> {
    let name = "cancel a workflow run";
    let token = installation_token(state, app, job.installation).await?;
    let (status, _) = call(
        state,
        app,
        Method::POST,
        &format!("repos/{}/actions/runs/{}/cancel", job.repository, job.run),
        &token,
        name,
    )
    .await?;
    match read_cancel_status(status) {
        Cancelled::Done => Ok(Progress {
            cancelled: true,
            ..Progress::default()
        }),
        Cancelled::Retry => Err(GitHubCallError::Status { call: name, status }.into()),
        Cancelled::Refused => Ok(Progress {
            cancelled: true,
            note: Some(format!("GitHub refused to cancel the run: {status}")),
            ..Progress::default()
        }),
    }
}

/// Settles a granted job, once completed, with the minutes it ran. A reservation the ledger no
/// longer holds, or settled already, ends the step too, with why.
async fn settle(state: &AppState, job: &Claimed, context: &Context) -> Result<Progress, StepError> {
    let plan = job.plan.as_ref().context(UnplannableSnafu)?;
    let completion = job.completion.context(UnplannableSnafu)?;
    let meter = plan
        .quantities
        .iter()
        .next()
        .map(|(meter, _)| meter.clone())
        .context(UnplannableSnafu)?;
    let quantity = Quantity::new(minutes(completion))
        .ok()
        .context(UnplannableSnafu)?;
    let quantities = Quantities::new([(meter, quantity)].into())
        .ok()
        .context(UnplannableSnafu)?;
    let request = SettleRequest {
        id: plan.id.clone(),
        quantities,
    };
    let called = state
        .tenants
        .get(job.tenant.clone())
        .settle(&Caller::Key(context.key.clone()), &request)
        .await
        .context(LedgerSnafu)?;
    let decided = called.map_err(|refused| StepError::KeyRefused { refused })?;
    let note = match decided {
        Ok(_) | Err(SettleError::AlreadySettled(_)) => None,
        Err(SettleError::ReservationNotFound(_)) => {
            Some("the ledger no longer holds the job's reservation".to_owned())
        }
        Err(SettleError::MetersMismatch(_)) => {
            Some("the job's reservation was made on other meters".to_owned())
        }
    };
    Ok(Progress {
        settled: true,
        note,
        ..Progress::default()
    })
}

/// The task `serve` runs on each replica when the App is configured: the cleaner, every
/// [`CLEAN_EVERY`], until the server drains.
pub async fn cleaner_task(state: AppState) {
    while sleep_unless_draining(&state, CLEAN_EVERY).await {
        match rows::clean(&state.pool, state.clock.now()).await {
            Ok(cleaned) if cleaned != rows::Cleaned::default() => state.log.lifecycle(
                "The GitHub App's cleaner deleted rows",
                fields([
                    ("jobs", cleaned.jobs.into()),
                    ("runs", cleaned.runs.into()),
                    ("durations", cleaned.durations.into()),
                ]),
            ),
            Ok(_) => {}
            Err(error) => state.log.error(
                "The GitHub App's cleaner failed",
                fields([(
                    "error",
                    snafu::Report::from_error(&error).to_string().into(),
                )]),
            ),
        }
    }
}

/// Sleeps for `wait`, a second at a time, so a task ends promptly once the server drains.
/// `false` if it began draining.
async fn sleep_unless_draining(state: &AppState, wait: Duration) -> bool {
    let step = Duration::from_secs(1).min(wait);
    let mut slept = Duration::ZERO;
    while slept < wait {
        if state.draining.is_draining() {
            return false;
        }
        tokio::time::sleep(step).await;
        slept += step;
    }
    !state.draining.is_draining()
}
