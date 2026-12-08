//! The ledger's pure rules: how it finds windows, prices spend, splits budgets, adds up spend
//! reports, and cuts calendar periods. No I/O: the ledger runs the SQL and hands these the rows.
//!
//! - [`windows`]: the window of a budget that holds a moment.
//! - [`alerts`]: which budgets may have alerts, when one fires, whom it is mailed to, and the mail.
//! - [`invitations`]: the mail to a person an admin adds, and how many such mails may go out.
//! - [`slack`]: what a budget's alerts post to a Slack channel, and the post that greets one.
//! - [`prices`]: a meter's schedule of prices, the price in effect at a moment, a window cut where
//!   the price changes, and what a quantity costs, rounded half up.
//! - [`prose`]: amounts, splits, and moments as messages and mail write them.
//! - [`totals`]: exact sums of quantities and costs, and how they are reported (capped at
//!   2^53 − 1, since the web app reads them as JavaScript numbers).
//! - [`splits`]: which split of a budget, if any, a reservation counts in.
//! - [`budget`]: pricing a budget's spend in its current window.
//! - [`spend`]: where a spend report's periods are cut, and its running totals.
//! - [`calendar`]: UTC day, week, and month boundaries for a spend report.
//! - [`history`]: a page of the change history.
//! - [`retention`]: when an organization's spend may be deleted.
//!
//! All calendar arithmetic is proleptic Gregorian in UTC, on epoch milliseconds, with no
//! dependency: every function is total over the timestamps the model accepts.

pub mod alerts;
pub mod budget;
pub mod calendar;
mod civil;
pub mod history;
pub mod invitations;
pub mod prices;
pub mod prose;
pub mod retention;
pub mod slack;
pub mod spend;
pub mod splits;
pub mod totals;
pub mod windows;
