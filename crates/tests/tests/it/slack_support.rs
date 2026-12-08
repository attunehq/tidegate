//! What the Slack tests share: a channel as Slack's exchange answers it, and an addition started
//! as a real session would start it.

use sqlx::PgPool;
use tidegate_domain::credentials::{Token, TokenKind, new_token};
use tidegate_domain::ids::{SlackChannelId, SlackWorkspaceId};
use tidegate_domain::model::{ChannelAlerts, ChannelPosts};
use tidegate_domain::site::Origin;
use tidegate_domain::slack::{Installed, SlackApp, Webhook};
use tidegate_store::tenants::Tenant;

use crate::store_ledger_fixture::{admin, admin_id, allowed};

/// The workspace every test's channels are in.
pub const WORKSPACE: &str = "T0ACME";

/// The webhook Slack answers for `channel`.
pub fn webhook(channel: &str) -> Webhook {
    Webhook::stored(format!(
        "https://hooks.slack.com/services/{WORKSPACE}/{channel}/secret"
    ))
}

/// The channel `channel` (an id, such as `C1`) of the test workspace, `#` and its id in lower case
/// as its name, as Slack's exchange answers it.
pub fn installed(channel: &str) -> Installed {
    Installed {
        workspace_id: SlackWorkspaceId::parse(WORKSPACE).unwrap(),
        workspace: "Acme".to_owned(),
        channel_id: SlackChannelId::parse(channel).unwrap(),
        channel: format!("#{}", channel.to_lowercase()),
        webhook: webhook(channel),
    }
}

/// A Slack app at Slack, with a test client.
pub fn app() -> SlackApp {
    SlackApp::slack("1234.5678".to_owned(), "secret".to_owned())
}

/// A live session of the admin's: its token.
pub async fn live_session(pool: &PgPool) -> Token {
    let session = new_token(TokenKind::Session, &mut rand::rng());
    sqlx::query(
        "INSERT INTO sessions (hash, person_id, created_at, expires_at)
         VALUES ($1, $2, 0, 9007199254740991)",
    )
    .bind(session.hash())
    .bind(admin_id().as_str())
    .execute(pool)
    .await
    .unwrap();
    session
}

/// Starts the admin's addition of a channel that is to get every budget's alerts, as a live
/// session of theirs: its `state`, and the session's token.
pub async fn start_install(pool: &PgPool, tenant: &Tenant<'_>, origin: &Origin) -> (Token, Token) {
    let session = live_session(pool).await;
    let state = new_token(TokenKind::SlackInstall, &mut rand::rng());
    allowed(
        tenant
            .start_slack_install(
                &admin(),
                Some(&session),
                &ChannelPosts::new(ChannelAlerts::All {}, false).unwrap(),
                &state,
                Some(&app()),
                origin,
            )
            .await,
    )
    .unwrap();
    (state, session)
}
