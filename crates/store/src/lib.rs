//! Tidegate's Postgres store: the pool, the schema's migrations, the tenant transaction and its
//! ledger, a deployment's admission policy and its own operations on a tenant, the accounts
//! (people, sessions, and agents' OAuth state) and clearing what they leave behind, the outboxes of mail and Slack posts, the reads
//! across organizations, and ending:
//! purging an organization and erasing a person.
//!
//! The store takes its capabilities explicitly: a [`sqlx::PgPool`], a [`clock::Clock`], and, in
//! the ledger, a `&mut PgConnection` and the call's one `now`.

pub mod accounts;
pub mod admission;
mod cache;
pub mod clearing;
pub mod clock;
pub mod defaults;
pub mod ending;
pub mod extension;
pub mod github_app;
pub mod ledger;
pub mod migrations;
pub mod organizations;
pub mod outbox;
pub mod pool;
pub mod retention;
pub mod slack;
pub mod tenants;
