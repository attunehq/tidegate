//! Slack, over HTTP: the callback that finishes adding a channel, the code exchange it makes, and
//! the sender that posts what the Slack outbox holds (DESIGN.md, "Slack"). The pure halves are
//! `tidegate_domain::slack` and `tidegate_domain::rules::slack`.
//!
//! Every call shares the sign-in's HTTP client ([`crate::google::http_client`]): a timeout on each
//! request, and no redirects followed, so neither the client secret nor a post goes anywhere but
//! where it was addressed. No line this module logs holds a webhook or a post's text: a post is
//! named by its outbox id, its kind, and its organization.

use std::time::Duration;

use axum::extract::{RawQuery, State};
use axum::http::header::{
    ACCEPT, CACHE_CONTROL, CONTENT_TYPE, COOKIE, LOCATION, REFERRER_POLICY, SET_COOKIE,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::Value;
use snafu::{ResultExt as _, Snafu};
use tidegate_domain::access::{Caller, Refused, SignedIn};
use tidegate_domain::sign_in::cookie_value;
use tidegate_domain::site::Origin;
use tidegate_domain::slack::{
    InstallOutcome, Installed, Posted, SlackApp, SlackFailure, Webhook, clear_install_cookie,
    install_cookie_name, read_install_callback, read_post_response, read_token_response,
    token_request_form,
};
use tidegate_store::ledger::take_slack_install;
use tidegate_store::outbox::{Failed, Retry};
use tidegate_store::slack::{ClaimedPost, SlackOutbox};

use crate::AppState;
use crate::log::{ErrorCause, fields};
use crate::outside::{Outside, OutsideError};

/// Why a code couldn't be traded for a channel.
#[derive(Debug, Snafu)]
pub enum SlackExchangeError {
    /// Slack's token endpoint couldn't be reached, or its answer couldn't be read.
    #[snafu(display("Slack's token endpoint could not be reached"))]
    Unreachable {
        /// The failure.
        source: OutsideError,
    },
    /// Slack answered, but not with a channel Tidegate can use.
    #[snafu(display("{failure}"))]
    Unusable {
        /// Why.
        failure: SlackFailure,
    },
}

/// Trades the code an admin's choice at Slack sent back for the channel they chose and its
/// webhook. The access token Slack also answers is never read.
pub async fn exchange(
    http: &Outside,
    app: &SlackApp,
    origin: &Origin,
    code: &str,
) -> Result<Installed, SlackExchangeError> {
    let form = token_request_form(app, code, &origin.slack_callback_uri());
    let answer = http
        .call(|client| {
            client
                .post(app.token_endpoint.clone())
                .header(ACCEPT, HeaderValue::from_static("application/json"))
                .form(&form)
        })
        .await
        .context(UnreachableSnafu)?;
    let status = answer.status.as_u16();
    if !answer.status.is_success() {
        return Err(SlackExchangeError::Unusable {
            failure: SlackFailure::TokenStatus(status),
        });
    }
    let body = answer.body.context(UnreachableSnafu)?;
    read_token_response(app, status, &body)
        .map_err(|failure| SlackExchangeError::Unusable { failure })
}

/// The most of a webhook's answer that is read: its error's code is a word.
const ANSWER_READ: usize = 256;

/// Posts `payload` to `webhook`, once: what came of it. A post that couldn't reach Slack, or whose
/// answer couldn't be read, may go through later.
pub async fn post(http: &Outside, webhook: &Webhook, payload: &Value) -> Posted {
    let answer = match http
        .call(|client| client.post(webhook.expose()).json(payload))
        .await
    {
        Ok(answer) => answer,
        Err(error) => {
            return Posted::Later {
                summary: format!("Slack's webhook could not be reached: {}", kind_of(&error)),
            };
        }
    };
    let status = answer.status.as_u16();
    match answer.body {
        Ok(body) => {
            let body = &body[..body.len().min(ANSWER_READ)];
            read_post_response(status, &String::from_utf8_lossy(body))
        }
        Err(error) => Posted::Later {
            summary: format!(
                "Slack's webhook answered {status}, unreadably: {}",
                kind_of(&error)
            ),
        },
    }
}

/// What kind of failure reaching Slack was, without its URL, which is the webhook.
fn kind_of(error: &OutsideError) -> &'static str {
    let error = match error {
        OutsideError::Failed { source } => source,
        OutsideError::Full => return "too many calls to other services at once",
    };
    if error.is_timeout() {
        "a timeout"
    } else if error.is_connect() {
        "a connection failure"
    } else if error.is_redirect() {
        "a redirect"
    } else {
        "a failed request"
    }
}

/// `GET /auth/slack/callback?code&state`: finishes adding the channel the admin chose at Slack.
/// The `state` must be the one the browser's cookie holds; the addition it names is taken (once,
/// within ten minutes) and finished as the session that started it, which must still be live
/// and its person still an admin, after the code is traded for the channel's webhook. Then it
/// sends the admin back to the alerts settings, saying how it ended (303), but for a failed
/// exchange, which answers a page (502) with why on the request's log line.
///
/// Every answer clears the cookie, and none may be cached.
pub async fn callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let (outcome, tenant, cause) = finish(&state, &headers, query.as_deref()).await;
    let location = outcome.location(&state.origin, tenant.as_ref());
    let mut response = match cause {
        None => {
            let mut response = StatusCode::SEE_OTHER.into_response();
            match HeaderValue::from_str(&location) {
                Ok(location) => {
                    response.headers_mut().insert(LOCATION, location);
                }
                Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }
            response
        }
        Some(cause) => {
            let mut response = (
                StatusCode::BAD_GATEWAY,
                [(
                    CONTENT_TYPE,
                    HeaderValue::from_static("text/html; charset=utf-8"),
                )],
                failed_page(&location),
            )
                .into_response();
            response.extensions_mut().insert(cause);
            response
        }
    };
    let headers = response.headers_mut();
    if let Ok(clear) = HeaderValue::from_str(&clear_install_cookie(&state.origin)) {
        headers.insert(SET_COOKIE, clear);
    }
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

/// How the callback ended, the organization if it knows it, and, for a failure, why.
async fn finish(
    state: &AppState,
    headers: &HeaderMap,
    query: Option<&str>,
) -> (
    InstallOutcome,
    Option<tidegate_domain::ids::TenantId>,
    Option<ErrorCause>,
) {
    let Some(app) = &state.slack else {
        return (InstallOutcome::Off, None, None);
    };
    // Read lossily: another cookie on the domain may hold UTF-8, which must not hide ours.
    let cookies: Vec<_> = headers
        .get_all(COOKIE)
        .iter()
        .map(|value| String::from_utf8_lossy(value.as_bytes()))
        .collect();
    let cookie = cookie_value(
        cookies.iter().map(AsRef::as_ref),
        install_cookie_name(&state.origin),
    );
    let failed = |error: &(dyn std::error::Error + 'static)| {
        Some(ErrorCause(format!(
            "Adding a Slack channel failed: {}",
            ErrorCause::of(error).0
        )))
    };
    let callback = match read_install_callback(cookie, query) {
        Ok(callback) => callback,
        Err((outcome, state_token)) => {
            // An addition cancelled at Slack still ends here, so its state can't be used again.
            let tenant = match state_token {
                Some(token) => take_slack_install(&state.pool, &state.clock, &token)
                    .await
                    .ok()
                    .flatten()
                    .map(|started| started.tenant),
                None => None,
            };
            return (outcome, tenant, None);
        }
    };
    let started = match take_slack_install(&state.pool, &state.clock, &callback.state).await {
        Ok(Some(started)) => started,
        Ok(None) => return (InstallOutcome::Expired, None, None),
        Err(error) => return (InstallOutcome::Failed, None, failed(&error)),
    };
    let tenant = Some(started.tenant.clone());
    let session = match state.accounts.session_by_hash(&started.session_hash).await {
        Ok(Some(session)) => session,
        Ok(None) => return (InstallOutcome::Expired, tenant, None),
        Err(error) => return (InstallOutcome::Failed, tenant, failed(&error)),
    };
    let caller = Caller::Person {
        person: session.person,
        signed_in: SignedIn::Session {
            created_at: session.created_at,
            provider: session.provider,
            email: session.email,
            hosted_domain: session.hosted_domain,
        },
    };
    let installed = match exchange(&state.http, app, &state.origin, &callback.code).await {
        Ok(installed) => installed,
        Err(error) => return (InstallOutcome::Failed, tenant, failed(&error)),
    };
    let added = state
        .tenants
        .get(started.tenant.clone())
        .add_slack_channel(&caller, &installed, &started.posts, &state.origin)
        .await;
    match added {
        Ok(Ok(_)) => (InstallOutcome::Added, tenant, None),
        Ok(Err(Refused::Unauthenticated | Refused::Forbidden | Refused::NotAdmitted(_))) => {
            (InstallOutcome::Forbidden, tenant, None)
        }
        Err(error) => (InstallOutcome::Failed, tenant, failed(&error)),
    }
}

/// The page a failed exchange answers, linking back to the settings.
fn failed_page(location: &str) -> String {
    let location = location
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;");
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" \
         content=\"width=device-width, initial-scale=1\"><title>Slack channel not added · \
         Tidegate</title></head><body style=\"font-family: system-ui, sans-serif; max-width: \
         32rem; margin: 4rem auto; padding: 0 1rem; line-height: 1.5\"><h1>Couldn't add Slack \
         channel</h1><p>Tidegate couldn't finish connecting the channel. Nothing was changed — \
         please try again in a moment.</p><p><a href=\"{location}\">Back to Alerts \
         settings</a></p></body></html>"
    )
}

/// How often each replica's Slack sender looks for posts that are due.
pub const SEND_EVERY: Duration = Duration::from_secs(5);

/// The longest one post may take before it is given up as failed, to be tried again: well
/// inside a claim's lease, as for mail ([`crate::mail::SEND_DEADLINE`]).
pub const SEND_DEADLINE: Duration = Duration::from_mins(2);

/// Posts what the Slack outbox holds that is due, one post at a time, until a claim finds none,
/// or the server drains. Logs each post sent, each failure, each post given up on, and each
/// channel Slack stopped taking posts for, by the post's id, kind, and organization alone.
pub async fn send_due_posts(state: &AppState) {
    let outbox = SlackOutbox::new(state.pool.clone(), state.clock.clone());
    while !state.draining.is_draining() {
        let claimed = match outbox.claim(1).await {
            Ok(claimed) => claimed,
            Err(error) => {
                state.log.error(
                    "Claiming Slack posts to send failed",
                    fields([(
                        "error",
                        snafu::Report::from_error(&error).to_string().into(),
                    )]),
                );
                return;
            }
        };
        if claimed.is_empty() {
            return;
        }
        for post in &claimed {
            send_one(state, &outbox, post).await;
        }
    }
}

/// Sends one claimed post, and records what came of it.
async fn send_one(state: &AppState, outbox: &SlackOutbox, claimed: &ClaimedPost) {
    let named = || {
        fields([
            ("post", claimed.id.into()),
            ("kind", claimed.kind.as_str().into()),
            ("tenant", claimed.tenant.as_str().into()),
            ("attempt", claimed.attempts.into()),
        ])
    };
    let posted = tokio::time::timeout(
        SEND_DEADLINE,
        post(&state.http, &claimed.webhook, &claimed.payload),
    )
    .await
    .unwrap_or_else(|_elapsed| Posted::Later {
        summary: "posting took longer than its deadline".to_owned(),
    });
    let with = |summary: &str| {
        let mut line = named();
        line.insert("error".to_owned(), summary.to_owned().into());
        line
    };
    let report = |error: &tidegate_store::outbox::OutboxError| {
        let mut line = named();
        line.insert(
            "error".to_owned(),
            snafu::Report::from_error(error).to_string().into(),
        );
        // Its lease runs out, and it is posted again: at least once, perhaps twice.
        state
            .log
            .error("Recording a Slack post's send failed", line);
    };
    match posted {
        Posted::Sent => {
            state.log.lifecycle("Slack post sent", named());
            if let Err(error) = outbox.sent(claimed.id).await {
                report(&error);
            }
        }
        Posted::Broken { problem, summary } => {
            match outbox
                .broken(claimed.id, &claimed.webhook, problem, &summary)
                .await
            {
                Ok(()) => {
                    let mut line = with(&summary);
                    line.insert("problem".to_owned(), problem.as_str().into());
                    state.log.warning(
                        "Slack stopped taking a channel's posts; none is posted there until it is added again",
                        line,
                    );
                }
                Err(error) => report(&error),
            }
        }
        Posted::Later { summary } => {
            give_up_or_retry(
                state,
                outbox,
                claimed,
                &summary,
                Retry::Later,
                &with,
                &report,
            )
            .await;
        }
        Posted::Never { summary } => {
            give_up_or_retry(
                state,
                outbox,
                claimed,
                &summary,
                Retry::Never,
                &with,
                &report,
            )
            .await;
        }
    }
}

/// Records a post that failed, to be tried again or given up on as `retry` and its tries allow,
/// and logs which.
async fn give_up_or_retry(
    state: &AppState,
    outbox: &SlackOutbox,
    claimed: &ClaimedPost,
    summary: &str,
    retry: Retry,
    with: &impl Fn(&str) -> serde_json::Map<String, Value>,
    report: &impl Fn(&tidegate_store::outbox::OutboxError),
) {
    match outbox
        .failed(claimed.id, claimed.attempts, summary, retry)
        .await
    {
        Ok(Failed::Retrying { at }) => {
            let mut line = with(summary);
            line.insert("retry_at".to_owned(), at.into());
            state
                .log
                .warning("Posting to Slack failed; it will be tried again", line);
        }
        Ok(Failed::GaveUp) => state.log.error(
            "Posting to Slack failed, and it won't be tried again",
            with(summary),
        ),
        Err(error) => report(&error),
    }
}

/// Deletes the Slack posts sent or given up on over a week ago, and channel additions left
/// unfinished past their ten minutes, and logs how many posts.
pub async fn clean_posts_once(state: &AppState) {
    let outbox = SlackOutbox::new(state.pool.clone(), state.clock.clone());
    match outbox.clean().await {
        Ok(0) => {}
        Ok(deleted) => state.log.lifecycle(
            "Deleted old Slack posts from the outbox",
            fields([("deleted", deleted.into())]),
        ),
        Err(error) => state.log.error(
            "Deleting old Slack posts failed",
            fields([(
                "error",
                snafu::Report::from_error(&error).to_string().into(),
            )]),
        ),
    }
}

/// The sender `serve` runs on each replica that posts to Slack: every [`SEND_EVERY`], everything
/// due, until the server drains.
pub async fn sender_task(state: AppState) {
    while crate::mail::sleep_unless_draining(&state, SEND_EVERY).await {
        send_due_posts(&state).await;
    }
}
