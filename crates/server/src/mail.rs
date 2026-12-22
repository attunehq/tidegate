//! Mail: the mailer capability, the SMTP mailer production uses, and the tasks that check budget
//! alerts, send what the outbox holds, and delete old mail and old Slack posts (DESIGN.md, "Alerts").
//!
//! The mailer is the server's fourth capability, beside the pool, the clock, and the log: a
//! [`Mailer`] in [`AppState`], `None` when the deployment configures no SMTP server, and then
//! nothing is mailed. Tests hand in a [`RawMailer`] of their own that records what it is given.
//!
//! No line this module logs holds a recipient's address or a mail's body: a mail is named by its
//! outbox id, its kind, and its organization, and a failure by what the SMTP server's reply was,
//! never its text, which may quote the address.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use lettre::message::header::{ContentType, Header, HeaderName, HeaderValue};
use lettre::message::{Mailbox, Message};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{Address, AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use snafu::Snafu;
use tidegate_domain::config::{MailConfig, MailTls};
use tidegate_store::ledger::{Deliveries, check_alerts};
use tidegate_store::outbox::{Claimed, Failed, Outbox, Retry};

use crate::AppState;
use crate::deployment::BoxFuture;
use crate::log::fields;

/// A mail to send: where, and what it says.
#[derive(Clone, Copy, Debug)]
pub struct Outgoing<'a> {
    /// The recipient's address.
    pub to: &'a str,
    /// The subject.
    pub subject: &'a str,
    /// The body, in plain text.
    pub body: &'a str,
}

/// Why a mail wasn't sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MailError {
    /// What happened, for the logs: the kind of failure and the SMTP server's reply code, never
    /// its text, which may quote the address.
    pub summary: String,
    /// Everything said of it, the server's reply included, for the outbox's `last_error`, which
    /// only the database holds.
    pub detail: String,
    /// Whether another try may deliver it: [`Retry::Never`] when the recipient was refused for
    /// good, or the mail can't be written to it at all.
    pub retry: Retry,
}

/// Sends mail. Tests implement it to record what the server sends.
pub trait RawMailer: Send + Sync + 'static {
    /// Sends one mail, once.
    fn send<'a>(&'a self, mail: Outgoing<'a>) -> BoxFuture<'a, Result<(), MailError>>;
}

/// The mailer capability: a cheap, shareable handle on a [`RawMailer`].
#[derive(Clone)]
pub struct Mailer(Arc<dyn RawMailer>);

impl fmt::Debug for Mailer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Mailer")
    }
}

impl Mailer {
    /// A mailer that sends with `raw`.
    pub fn new(raw: impl RawMailer) -> Self {
        Self(Arc::new(raw))
    }

    /// Sends one mail, once.
    pub async fn send(&self, mail: Outgoing<'_>) -> Result<(), MailError> {
        self.0.send(mail).await
    }
}

/// Why the SMTP mailer couldn't be made from its configuration.
#[derive(Debug, Snafu)]
pub enum SmtpError {
    /// `MAIL_FROM` isn't an address lettre takes.
    #[snafu(display("MAIL_FROM is not an address the mailer can send from"))]
    From {
        /// What lettre made of it.
        source: lettre::address::AddressError,
    },
    /// `SMTP_HOST` isn't a host lettre can connect to with TLS.
    #[snafu(display("SMTP_HOST is not a host the mailer can reach with TLS"))]
    Host {
        /// What lettre made of it.
        source: lettre::transport::smtp::Error,
    },
}

/// How long one send waits on the SMTP server, for each of its steps, before it fails, to be
/// tried again.
const SMTP_TIMEOUT: Duration = Duration::from_secs(30);

/// The mailer production uses: an SMTP server, over a pool of connections, secured as
/// `SMTP_TLS` says, from `MAIL_FROM`. Every mail is plain text and says it was sent
/// automatically (`Auto-Submitted: auto-generated`, RFC 3834), so a vacation responder doesn't
/// answer it.
pub struct Smtp {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
}

impl Smtp {
    /// The mailer `config` describes. Nothing connects until the first send.
    #[expect(
        clippy::disallowed_methods,
        reason = "the one place the mailer is built, from its configuration"
    )]
    pub fn new(config: &MailConfig) -> Result<Self, SmtpError> {
        let address = Address::new(&config.from.user, &config.from.domain)
            .map_err(|source| SmtpError::From { source })?;
        let builder = match config.tls {
            MailTls::StartTls => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&config.host)
                .map_err(|source| SmtpError::Host { source })?,
            MailTls::Tls => AsyncSmtpTransport::<Tokio1Executor>::relay(&config.host)
                .map_err(|source| SmtpError::Host { source })?,
            MailTls::None => AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&config.host),
        };
        let builder = builder.port(config.port).timeout(Some(SMTP_TIMEOUT));
        let builder = match &config.credentials {
            Some((username, password)) => {
                builder.credentials(Credentials::new(username.clone(), password.clone()))
            }
            None => builder,
        };
        Ok(Self {
            transport: builder.build(),
            from: Mailbox::new(config.from.name.clone(), address),
        })
    }
}

impl RawMailer for Smtp {
    fn send<'a>(&'a self, mail: Outgoing<'a>) -> BoxFuture<'a, Result<(), MailError>> {
        Box::pin(async move {
            // Read as an address alone, never as a mailbox, whose syntax can hold a name and
            // another address: the mail goes to exactly what the outbox holds, or nowhere.
            let to = mail.to.parse::<Address>().map_err(|error| MailError {
                summary: "the recipient is not an address the mailer can send to".to_owned(),
                detail: error.to_string(),
                retry: Retry::Never,
            })?;
            let message = Message::builder()
                .from(self.from.clone())
                .to(Mailbox::new(None, to))
                .subject(mail.subject)
                .header(ContentType::TEXT_PLAIN)
                .header(AutoSubmitted)
                .body(mail.body.to_owned())
                .map_err(|error| MailError {
                    summary: "the mail could not be written".to_owned(),
                    detail: error.to_string(),
                    retry: Retry::Never,
                })?;
            self.transport
                .send(message)
                .await
                .map(|_response| ())
                .map_err(|error| MailError {
                    summary: smtp_summary(&error),
                    detail: snafu::Report::from_error(&error).to_string(),
                    retry: smtp_retry(&error),
                })
        })
    }
}

/// What an SMTP failure was, without anything the server said: its kind, and its reply code.
fn smtp_summary(error: &lettre::transport::smtp::Error) -> String {
    let kind = if error.is_permanent() {
        "a permanent refusal"
    } else if error.is_transient() {
        "a temporary refusal"
    } else if error.is_timeout() {
        "a timeout"
    } else if error.is_tls() {
        "a TLS failure"
    } else if error.is_response() {
        "an unreadable reply"
    } else {
        "a connection failure"
    };
    match error.status() {
        Some(code) => format!("the SMTP server answered with {kind} ({code})"),
        None => format!("sending failed with {kind}"),
    }
}

/// Whether an SMTP failure may pass on another try. Only a permanent refusal of the recipient
/// can't: 550 (no such mailbox, or refused), 551 (not here), and 553 (not a name it takes). Every
/// other failure is tried again, permanent ones too, since those are mostly the deployment's own,
/// such as a login refused (535) or a sender not allowed (554, as SES says in its sandbox), and
/// a fix lets the mail through on a later try.
fn smtp_retry(error: &lettre::transport::smtp::Error) -> Retry {
    let refused = error.is_permanent()
        && error
            .status()
            .is_some_and(|code| matches!(code.to_string().as_str(), "550" | "551" | "553"));
    if refused { Retry::Never } else { Retry::Later }
}

/// `Auto-Submitted: auto-generated` (RFC 3834): the mail was sent by a program, not a person, so
/// no responder should answer it.
#[derive(Clone, Copy, Debug)]
struct AutoSubmitted;

impl Header for AutoSubmitted {
    fn name() -> HeaderName {
        HeaderName::new_from_ascii_str("Auto-Submitted")
    }

    fn parse(_value: &str) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        Ok(Self)
    }

    fn display(&self) -> HeaderValue {
        HeaderValue::new(Self::name(), "auto-generated".to_owned())
    }
}

/// How often each replica checks every budget's alerts.
pub const CHECK_ALERTS_EVERY: Duration = Duration::from_mins(1);

/// How often each replica's sender looks for mail that is due.
pub const SEND_EVERY: Duration = Duration::from_secs(5);

/// The longest one send may take, all its SMTP steps together, before it is given up as failed,
/// to be tried again: well inside the lease a claim holds
/// ([`MAIL_LEASE_MS`](tidegate_domain::rules::alerts::MAIL_LEASE_MS)), so no other sender
/// claims a mail while this one may still be sending it.
pub const SEND_DEADLINE: Duration = Duration::from_mins(2);

/// How often each replica deletes mail kept past its week.
pub const CLEAN_EVERY: Duration = Duration::from_hours(1);

/// Checks every budget's alerts once: records what fired, and queues its mail and its Slack
/// posts, as the replica sends mail and posts to Slack. Logs each budget it couldn't check, as an
/// error, and what it queued. Only a replica that sends mail or posts to Slack runs it.
pub async fn check_alerts_once(state: &AppState) {
    let deliveries = Deliveries {
        mail: state.mail.is_some(),
        slack: state.slack.is_some(),
    };
    match check_alerts(&state.pool, &state.clock, &state.origin, deliveries).await {
        Ok(checked) => {
            for (tenant, person) in &checked.skipped {
                state.log.warning(
                    "A member's email on file isn't an address, so budget alerts skipped them",
                    fields([
                        ("tenant", tenant.as_str().into()),
                        ("person", person.as_str().into()),
                    ]),
                );
            }
            for tenant in &checked.unusable {
                state.log.warning(
                    "An organization's alert address on file isn't an address, so its admins were mailed",
                    fields([("tenant", tenant.as_str().into())]),
                );
            }
            for (tenant, budget, error) in &checked.failures {
                state.log.error(
                    "Checking a budget's alerts failed",
                    fields([
                        ("tenant", tenant.as_str().into()),
                        ("budget", budget.as_str().into()),
                        ("error", snafu::Report::from_error(error).to_string().into()),
                    ]),
                );
            }
            if checked.fired > 0 {
                state.log.lifecycle(
                    "Budget alerts fired",
                    fields([
                        ("fired", checked.fired.into()),
                        ("mails", checked.mailed.into()),
                        ("posts", checked.posted.into()),
                    ]),
                );
            }
        }
        Err(error) => state.log.error(
            "Checking budget alerts failed",
            fields([(
                "error",
                snafu::Report::from_error(&error).to_string().into(),
            )]),
        ),
    }
}

/// Sends what the outbox holds that is due, one mail at a time, until a claim finds none, or the
/// server drains. Each claim is of one mail, so its lease starts as its send does, and a send's
/// deadline ends inside it. Logs each mail sent, each failure, and each mail given up on, by its id, kind,
/// and organization alone.
pub async fn send_due_mail(state: &AppState, mailer: &Mailer) {
    let outbox = Outbox::new(state.pool.clone(), state.clock.clone());
    while !state.draining.is_draining() {
        let claimed = match outbox.claim(1).await {
            Ok(claimed) => claimed,
            Err(error) => {
                state.log.error(
                    "Claiming mail to send failed",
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
        for mail in &claimed {
            send_one(state, &outbox, mailer, mail).await;
        }
    }
}

/// Sends one claimed mail, and records what came of it.
async fn send_one(state: &AppState, outbox: &Outbox, mailer: &Mailer, mail: &Claimed) {
    let named = || {
        fields([
            ("mail", mail.id.into()),
            ("kind", mail.kind.as_str().into()),
            ("tenant", mail.tenant.as_deref().unwrap_or_default().into()),
            ("attempt", mail.attempts.into()),
        ])
    };
    let outgoing = Outgoing {
        to: &mail.recipient,
        subject: &mail.subject,
        body: &mail.body,
    };
    let sent = tokio::time::timeout(SEND_DEADLINE, mailer.send(outgoing))
        .await
        .unwrap_or_else(|_elapsed| {
            let summary = "sending took longer than its deadline".to_owned();
            Err(MailError {
                detail: summary.clone(),
                summary,
                retry: Retry::Later,
            })
        });
    let recorded = match sent {
        Ok(()) => {
            state.log.lifecycle("Mail sent", named());
            outbox.sent(mail.id).await.map(|()| None)
        }
        Err(error) => outbox
            .failed(mail.id, mail.attempts, &error.detail, error.retry)
            .await
            .map(|failed| Some((failed, error.summary))),
    };
    match recorded {
        Ok(None) => {}
        Ok(Some((Failed::Retrying { at }, summary))) => {
            let mut line = named();
            line.insert("error".to_owned(), summary.into());
            line.insert("retry_at".to_owned(), at.into());
            state
                .log
                .warning("Sending mail failed; it will be tried again", line);
        }
        Ok(Some((Failed::GaveUp, summary))) => {
            let mut line = named();
            line.insert("error".to_owned(), summary.into());
            state
                .log
                .error("Sending mail failed, and it won't be tried again", line);
        }
        Err(error) => {
            let mut line = named();
            line.insert(
                "error".to_owned(),
                snafu::Report::from_error(&error).to_string().into(),
            );
            // Its lease runs out, and it is sent again: at least once, perhaps twice.
            state.log.error("Recording a mail's send failed", line);
        }
    }
}

/// Deletes the mail sent or given up on over a week ago, and logs how much.
pub async fn clean_mail_once(state: &AppState) {
    let outbox = Outbox::new(state.pool.clone(), state.clock.clone());
    match outbox.clean().await {
        Ok(0) => {}
        Ok(deleted) => state.log.lifecycle(
            "Deleted old mail from the outbox",
            fields([("deleted", deleted.into())]),
        ),
        Err(error) => state.log.error(
            "Deleting old mail failed",
            fields([(
                "error",
                snafu::Report::from_error(&error).to_string().into(),
            )]),
        ),
    }
}

/// The alerts task `serve` runs on each replica that sends mail or posts to Slack: every
/// [`CHECK_ALERTS_EVERY`], a check of every budget's alerts, until the server drains.
pub async fn alerts_task(state: AppState) {
    while sleep_unless_draining(&state, CHECK_ALERTS_EVERY).await {
        check_alerts_once(&state).await;
    }
}

/// The sender `serve` runs on each replica that sends mail: every [`SEND_EVERY`], everything due,
/// until the server drains.
pub async fn sender_task(state: AppState, mailer: Mailer) {
    while sleep_unless_draining(&state, SEND_EVERY).await {
        send_due_mail(&state, &mailer).await;
    }
}

/// The outboxes' cleaner `serve` runs on each replica: every [`CLEAN_EVERY`], the mail's and the
/// Slack posts', until the server drains.
pub async fn cleaner_task(state: AppState) {
    while sleep_unless_draining(&state, CLEAN_EVERY).await {
        clean_mail_once(&state).await;
        crate::slack::clean_posts_once(&state).await;
    }
}

/// Sleeps for `wait`, a second at a time, so a task ends promptly once the server drains.
/// `false` if it began draining.
pub(crate) async fn sleep_unless_draining(state: &AppState, wait: Duration) -> bool {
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
