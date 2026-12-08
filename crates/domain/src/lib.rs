//! Tidegate's domain: the model and its value rules, the errors, the access rules, and the
//! credentials. Pure: no I/O, no database, no HTTP server.
//!
//! - [`ids`], [`num`], [`maps`]: checked values, each made only by parsing, so a value that
//!   breaks a rule can't be held.
//! - [`model`]: every request and response the API carries.
//! - [`errors`]: the error envelope, the domain error tags, and one error enum per operation.
//! - [`access`]: capabilities, grants, and who may do what.
//! - [`credentials`]: token formats, hashing, PKCE, and what a bearer token is.
//! - [`defaults`]: the meters and prices every organization has, revision by revision.
//! - [`ending`]: what a purged organization and an erased person keep in place of their own.
//! - [`rules`]: the ledger's pure rules: windows, prices and costs, splits, budget and spend
//!   report arithmetic, calendar periods, and history pages.
//! - [`config`], [`site`], [`paths`], [`google`], [`github`], [`slack`], [`oauth`], [`sign_in`],
//!   [`load`]: the pure parts of the server.
//! - [`github_app`]: the GitHub App's pure half: webhooks, its token, which meter a job's
//!   runner counts on, a job's minutes and estimate, and the worker's next step.
//! - [`policy`]: who may sign in, and how an added person joins the organization.

pub mod access;
pub mod config;
pub mod credentials;
pub mod defaults;
pub mod ending;
pub mod errors;
pub mod github;
pub mod github_app;
pub mod google;
pub mod ids;
pub mod load;
pub mod maps;
pub mod model;
pub mod num;
pub mod oauth;
pub mod paths;
pub mod policy;
pub mod rules;
pub mod sign_in;
pub mod site;
pub mod slack;
mod value;

pub use value::InvalidValue;
