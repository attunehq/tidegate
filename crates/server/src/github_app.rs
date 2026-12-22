//! The GitHub App's I/O half (DESIGN.md, "GitHub Actions"): its calls to GitHub's API as the App
//! and as an installation, the webhook GitHub delivers to, the worker that reserves each job,
//! cancels the runs of those denied, and counts what each ran, and the cleaner. What each call and
//! step decides is the domain's (`tidegate_domain::github_app`), and the rows the store's
//! (`tidegate_store::github_app`).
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
    API_VERSION, Cancellation, Delivery, GitHubApp, JobForPlan, JobState, Next, Outcome, RunFacts,
    Skip, Standing, Step, app_token, at_minutes, counted_minutes, estimate, minutes, next_step,
    own_reservation_id, read_delivery, read_installation, read_installation_token, read_login,
    read_membership, read_run, reservation, retry_after_ms, runner_meter, signature_matches,
};
use tidegate_domain::ids::ReservationId;
use tidegate_domain::model::{
    GitHubAccount, GitHubAccountKind, Reservation, ReserveRequest, SettleRequest, Settlement,
};
use tidegate_domain::num::{GitHubId, Timestamp};
use tidegate_store::github_app::{
    self as rows, Claimed, Context, GitHubStoreError, Progress, Recorded,
};
use tidegate_store::ledger::RecordError;
use tidegate_store::tenants::{Called, StoreError};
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
/// has no such installation, or has one no one can connect ([`read_installation`]).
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
    answer(name, answered, read_installation)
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

/// Where the GitHub account `person` stands in `account`, the installation's (DESIGN.md,
/// "GitHub Actions"): the account itself, for a person's own; for an organization, its
/// membership, as the installation asks GitHub (organization Members read).
pub async fn standing(
    state: &AppState,
    app: &GitHubApp,
    installation: GitHubId,
    account: &GitHubAccount,
    person: GitHubId,
) -> Result<Standing, GitHubCallError> {
    if account.kind == GitHubAccountKind::User {
        return Ok(if account.id == person {
            Standing::Owner
        } else {
            Standing::Stranger
        });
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
        return Ok(Standing::Stranger);
    }
    answer(name, answered, read_membership)
}

/// Checks that `person`'s GitHub account owns `installation`'s, and answers the account, for
/// connecting it. Someone outside that account gets the answer an id of no installation gets,
/// which says neither that it exists nor whose it is, and so does everyone while it is suspended,
/// when GitHub delivers nothing and doesn't say who owns an organization. A member who isn't an
/// owner is told to ask one.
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
    let not_found =
        || ConnectGitHubError::InstallationNotFound(InstallationNotFound { installation });
    let account = installation_account(state, app, installation)
        .await
        .map_err(unavailable)?
        .ok_or_else(not_found)?;
    match standing(state, app, installation, &account, person)
        .await
        .map_err(unavailable)?
    {
        Standing::Owner => Ok(account),
        Standing::Member => Err(ConnectGitHubError::NotGitHubOwner(NotGitHubOwner {
            account: account.login,
        })),
        Standing::Stranger => Err(not_found()),
    }
}

/// A workflow run's facts, as an installation reads them from GitHub, for a job whose run's
/// delivery hasn't come, or `None` if GitHub has no such run (deleted, say).
async fn fetch_run(
    state: &AppState,
    app: &GitHubApp,
    token: &str,
    repository: &str,
    run: GitHubId,
) -> Result<Option<RunFacts>, GitHubCallError> {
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
    if answered.0 == 404 {
        return Ok(None);
    }
    answer(name, answered, read_run).map(Some)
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

/// Why a job's step failed: it is tried again, until it has had [`MAX_TRIES`].
///
/// [`MAX_TRIES`]: tidegate_domain::github_app::MAX_TRIES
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
    /// GitHub has no workflow run a job that is still going says it is in, which passes: it
    /// answers for a run a moment after it delivers the run's first job.
    #[snafu(display("GitHub has no workflow run {run}, which the job is in"))]
    RunMissing {
        /// The run.
        run: GitHubId,
    },
    /// The job's reservation was settled by another caller as this step settled it, so what it
    /// counts isn't what the step read.
    #[snafu(display("the job's reservation was settled while its minutes were being counted"))]
    SettledMeanwhile,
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
        cancelled_at: job.cancelled_at,
        force_cancelled: job.force_cancelled,
        settled: job.settled,
    };
    let mut progress = match next_step(before, state.clock.now()) {
        Next::Now(Step::Plan) => plan(state, app, job, context).await?,
        Next::Now(Step::Reserve) => reserve(state, job, &context).await?,
        Next::Now(Step::Cancel) => {
            cancel(state, app, job, Cancellation::Plain).await?;
            Progress {
                cancelled_at: Some(state.clock.now()),
                ..Progress::default()
            }
        }
        Next::Now(Step::ForceCancel) => {
            cancel(state, app, job, Cancellation::Forced).await?;
            Progress {
                force_cancelled: true,
                ..Progress::default()
            }
        }
        Next::Now(Step::Count) => count(state, job, &context).await?,
        Next::At(_) | Next::Nothing => Progress::default(),
    };
    let after = JobState {
        planned: before.planned || progress.plan.is_some(),
        outcome: progress
            .outcome
            .map(|(outcome, _)| outcome)
            .or(before.outcome),
        completed: before.completed,
        cancelled_at: progress.cancelled_at.or(before.cancelled_at),
        force_cancelled: before.force_cancelled || progress.force_cancelled,
        settled: before.settled || progress.settled,
    };
    let now = state.clock.now();
    progress.due = match next_step(after, now) {
        Next::Now(_) => Some(now),
        Next::At(then) => Some(then),
        Next::Nothing => None,
    };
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
        if let Some(run) = fetch_run(state, app, &token, &job.repository, job.run).await? {
            rows::record_run(&state.pool, job.installation, &run, state.clock.now()).await?;
            run
        } else if job.completion.is_some() {
            // The run was deleted once it was over. Its job's minutes still count, without the
            // labels only its run could tell.
            RunFacts {
                run: job.run,
                workflow: String::new(),
                event: String::new(),
                actor: String::new(),
            }
        } else {
            return RunMissingSnafu { run: job.run }.fail();
        }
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

/// A ledger call's answer, or why the step fails: the ledger did, or it refused the key.
fn ledger<T>(called: Called<T>) -> Result<T, StepError> {
    called
        .context(LedgerSnafu)?
        .map_err(|refused| StepError::KeyRefused { refused })
}

/// Reserves `request` as the job's connection's key.
async fn reserve_as_connection(
    state: &AppState,
    job: &Claimed,
    context: &Context,
    request: &ReserveRequest,
) -> Result<Result<Reservation, ReserveError>, StepError> {
    ledger(
        state
            .tenants
            .get(job.tenant.clone())
            .reserve(&Caller::Key(context.key.clone()), request)
            .await,
    )
}

/// Settles `id` at `minutes` on the plan's meter, as the job's connection's key.
async fn settle_as_connection(
    state: &AppState,
    job: &Claimed,
    context: &Context,
    plan: &ReserveRequest,
    id: ReservationId,
    minutes: u64,
) -> Result<Result<Settlement, SettleError>, StepError> {
    let request = SettleRequest {
        id,
        quantities: at_minutes(plan, minutes).context(UnplannableSnafu)?,
    };
    ledger(
        state
            .tenants
            .get(job.tenant.clone())
            .settle(&Caller::Key(context.key.clone()), &request)
            .await,
    )
}

/// The reservation the ledger holds under the job's shared id that covers it, if one does: how
/// many of the job's minutes it counts, and whether it is settled.
async fn covering(
    state: &AppState,
    job: &Claimed,
    context: &Context,
    plan: &ReserveRequest,
) -> Result<Option<(u64, bool)>, StepError> {
    let held = ledger(
        state
            .tenants
            .get(job.tenant.clone())
            .stored_reservation(&context.key, &plan.id)
            .await,
    )?;
    Ok(held.and_then(|held| {
        counted_minutes(
            plan,
            job.default_branch.as_deref(),
            context.app.as_ref(),
            &context.environment,
            &held,
        )
        .map(|minutes| (minutes, held.settled_at.is_some()))
    }))
}

/// The request for `minutes` of the job under the App's own id ([`own_reservation_id`]).
fn own_request(
    job: &Claimed,
    context: &Context,
    plan: &ReserveRequest,
    minutes: u64,
) -> Result<ReserveRequest, StepError> {
    Ok(ReserveRequest {
        id: own_reservation_id(job.job, &context.key).context(UnplannableSnafu)?,
        quantities: at_minutes(plan, minutes).context(UnplannableSnafu)?,
        labels: plan.labels.clone(),
    })
}

/// Reserves what a job planned, as its connection's key. If another caller reserved the job
/// first, as the action does, that reservation covers it as far as it goes, and the App reserves
/// the rest under its own id, so the job's budgets decide on all of the job's minutes.
async fn reserve(
    state: &AppState,
    job: &Claimed,
    context: &Context,
) -> Result<Progress, StepError> {
    let plan = job.plan.as_ref().context(UnplannableSnafu)?;
    let mut decided = reserve_as_connection(state, job, context, plan).await?;
    let mut taken = Outcome::Granted;
    if let Err(ReserveError::ReservationConflict(_)) = decided {
        let planned: u64 = plan
            .quantities
            .iter()
            .map(|(_, minutes)| minutes.get())
            .sum();
        let counted = covering(state, job, context, plan)
            .await?
            .map_or(0, |(minutes, _)| minutes);
        let rest = planned.saturating_sub(counted);
        if rest == 0 {
            taken = Outcome::Covered;
        } else {
            let rest = own_request(job, context, plan, rest)?;
            decided = reserve_as_connection(state, job, context, &rest).await?;
        }
    }
    let outcome = match decided {
        // A conflict here is the reservation that covers the job, or one under the App's own id,
        // which only an earlier try of this step can have made, its outcome lost.
        Ok(_) | Err(ReserveError::ReservationConflict(_)) => (taken, None),
        Err(ReserveError::Denied(_)) => (Outcome::Denied, None),
        Err(ReserveError::UnknownMeter(_)) => (Outcome::Skipped, Some(Skip::MeterMissing)),
        Err(ReserveError::UnpricedMeter(_)) => (Outcome::Skipped, Some(Skip::Unpriceable)),
    };
    Ok(Progress {
        outcome: Some(outcome),
        ..Progress::default()
    })
}

/// Asks GitHub to cancel the workflow run of a job a budget denied.
async fn cancel(
    state: &AppState,
    app: &GitHubApp,
    job: &Claimed,
    how: Cancellation,
) -> Result<(), StepError> {
    let name = "cancel a workflow run";
    let token = installation_token(state, app, job.installation).await?;
    let (status, _) = call(
        state,
        app,
        Method::POST,
        &format!(
            "repos/{}/actions/runs/{}/{}",
            job.repository,
            job.run,
            how.endpoint()
        ),
        &token,
        name,
    )
    .await?;
    if how.taken(status) {
        Ok(())
    } else {
        Err(GitHubCallError::Status { call: name, status }.into())
    }
}

/// Counts the minutes a completed job ran, once, whatever came of its reservation: the App is
/// what says how long a job took, and any spender key may have reserved it, or settled it, at
/// something else.
///
/// A reservation under the shared id that covers the job is settled at its minutes, unless it is
/// settled already. Any minutes that leaves out go under the App's own id: settled there, if the
/// App reserved some, or else recorded, past any limit, since they are spent. Each part finds
/// what an earlier try of it did, so a step taken twice counts once.
async fn count(state: &AppState, job: &Claimed, context: &Context) -> Result<Progress, StepError> {
    let plan = job.plan.as_ref().context(UnplannableSnafu)?;
    let completion = job.completion.context(UnplannableSnafu)?;
    let ran = minutes(completion);
    let covered = covering(state, job, context, plan).await?;
    let counted = match covered {
        None => 0,
        Some((minutes, true)) => minutes,
        Some((_, false)) => {
            settle_as_connection(state, job, context, plan, plan.id.clone(), ran)
                .await?
                .ok()
                .context(SettledMeanwhileSnafu)?;
            ran
        }
    };
    let rest = own_request(job, context, plan, ran.saturating_sub(counted))?;
    let settled = settle_as_connection(
        state,
        job,
        context,
        plan,
        rest.id.clone(),
        ran.saturating_sub(counted),
    )
    .await?;
    let recorded = match settled {
        Err(SettleError::ReservationNotFound(_)) if ran > counted => ledger(
            state
                .tenants
                .get(job.tenant.clone())
                .record_spent(&context.key, &rest)
                .await,
        )?,
        // The App reserved some of the job, or an earlier try counted this, or nothing is left.
        Ok(_)
        | Err(
            SettleError::ReservationNotFound(_)
            | SettleError::AlreadySettled(_)
            | SettleError::MetersMismatch(_),
        ) => Ok(()),
    };
    let uncounted = match recorded {
        // Only the App can name this id, so a conflict is its own record from an earlier try.
        Ok(()) | Err(RecordError::ReservationConflict(_)) => None,
        Err(RecordError::UnknownMeter(_)) => Some(Skip::MeterMissing),
        Err(RecordError::UnpricedMeter(_)) => Some(Skip::Unpriceable),
    };
    // What came of a job that completed before it was reserved, which nothing had decided.
    let outcome = match (job.outcome, uncounted) {
        (Some(_), _) => None,
        (None, Some(why)) => Some((Outcome::Skipped, Some(why))),
        (None, None) if ran == 0 => Some((Outcome::Skipped, Some(Skip::NeverRan))),
        (None, None) if covered.is_some() => Some((Outcome::Covered, None)),
        (None, None) => Some((Outcome::Granted, None)),
    };
    Ok(Progress {
        outcome,
        settled: true,
        note: uncounted
            .filter(|_| job.outcome.is_some())
            .map(|why| format!("the job's minutes couldn't be counted: {}", why.as_str())),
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
