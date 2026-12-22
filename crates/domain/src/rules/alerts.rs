//! Budget alerts: which budgets may have them, when one fires, whom it is mailed to, what the
//! mail says, and when a mail that failed is tried again.
//!
//! The job reads the budgets and their spend and writes the firings; everything it decides in
//! between is here, on plain values, so each rule is tested without a database or a clock.

use std::collections::BTreeSet;

use crate::ids::{Email, OrganizationName, TenantId};
use crate::maps::Split;
use crate::model::{
    Alert, AlertKind, BudgetDefinition, BudgetMeters, PersonRole, Window, WindowLength,
};
use crate::num::Quantity;
use crate::rules::civil::{DAY_MS, Moment};
use crate::rules::prose::{grouped, split};
use crate::rules::totals::Total;
use crate::site::Origin;

/// The shortest window a budget with alerts may have: a day. A shorter window resets before
/// anyone reads a mail about it, and would mail on every one.
pub const SHORTEST_ALERTED_WINDOW_MS: i64 = DAY_MS;

/// How much of a window must pass before a pace alert may fire: a tenth. Earlier, a burst of
/// spend in the window's first minutes would project to many times the limit.
const PACE_AFTER_TENTHS: i128 = 1;

/// The most split values one mail lists for one alert; past it, the mail says how many more.
pub const LISTED_SPLITS: usize = 20;

/// How many splits of a budget one alert fires for in a window, at one limit, before it fires for
/// no more there. A budget may split by a label with a value for every reservation, and each
/// firing is a row kept until the next window ends. A mail that says a thousand of them reached
/// the limit has said what a reader can use; the next thousand would only be more mail.
pub const FIRED_SPLITS: i64 = 1_000;

/// How long after a budget's alerts last fired its next may: a quarter of an hour. Alerts that
/// fire meanwhile wait, and fire together after it, in one mail, so spend climbing through a
/// budget's thresholds, or a split budget's splits crossing one after another, mails each
/// recipient at most four times an hour, not once a minute.
pub const ALERT_COOLDOWN_MS: i64 = 15 * 60 * 1000;

/// How many times a mail is tried before the outbox gives up on it.
pub const MAIL_ATTEMPTS: i32 = 8;

/// How long a sender holds a mail it claimed before another may claim it again: longer than
/// any send takes, so a mail is sent twice only when its sender died mid-send.
pub const MAIL_LEASE_MS: i64 = 5 * 60 * 1000;

/// How long a sent or failed mail is kept before it is deleted: a week, to read what went out.
pub const MAIL_KEPT_MS: i64 = 7 * DAY_MS;

/// How long the link that confirms an alert address works: a week.
pub const CONFIRMATION_LIFETIME_MS: i64 = 7 * DAY_MS;

/// How long after one confirmation of an address another may be mailed to it: a minute. Setting
/// the same address again mails a new link, but no faster, so the endpoint can't be made to mail
/// one address over and over.
pub const CONFIRMATION_RESEND_MS: i64 = 60_000;

/// The span over which confirmations are counted against the caps below: a day.
pub const CONFIRMATION_CAP_MS: i64 = DAY_MS;

/// How many confirmations may be mailed to one mailbox ([`Email::mailbox`]) in a day, from every
/// organization together. Changing an organization's address mails at once, so without this,
/// organizations could be made to mail one mailbox over and over by switching it back and forth.
pub const CONFIRMATIONS_PER_MAILBOX: i64 = 5;

/// How many confirmations one organization may mail in a day, to any addresses: enough for an
/// admin's typos, too few to make Tidegate a relay.
pub const CONFIRMATIONS_PER_ORGANIZATION: i64 = 10;

/// Whether a budget whose windows are `length` long may have alerts: a window of calendar
/// months, or one of a day or longer.
pub fn allows_alerts(length: WindowLength) -> bool {
    match length {
        WindowLength::Months { .. } => true,
        WindowLength::Duration { milliseconds } => milliseconds.get() >= SHORTEST_ALERTED_WINDOW_MS,
    }
}

/// What one alert found, checked against one split's spend in a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fired {
    /// Spend reached the alert's percent of the limit.
    Spent,
    /// At the window's pace so far, spend reaches the alert's percent of the limit around
    /// `reaches_at`, in epoch milliseconds, before the window ends.
    Pace {
        /// When, at that pace, spend reaches the threshold.
        reaches_at: i64,
    },
}

/// How much spend an alert fires for, in a budget's unit: from `least` up to, but not including,
/// `below`. Above 2^63, no spend reaches it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FiringRange {
    /// The least spend it fires for.
    pub least: i64,
    /// The least spend past that it no longer fires for, if any.
    pub below: Option<i64>,
}

/// The spend `alert` fires for in `window`, of `limit`, at `now`, or `None` if it fires for none
/// yet. The job finds a budget's splits to fire for by it, in SQL, so it is the one statement of
/// the rule. Exact: every product is in `u128`, where the largest (a limit's 2^53, times 1,000
/// percent, times a century's milliseconds) fits.
///
/// - A spent alert fires once there is spend and `spent × 100 ≥ percent × limit`.
/// - A pace alert fires once a tenth of the window has passed, while spend is still below the
///   threshold, if `spent × length ÷ elapsed` reaches it: spend at the same rate for the whole
///   window would.
pub fn firing_range(
    alert: Alert,
    window: Window,
    now: i64,
    limit: Quantity,
) -> Option<FiringRange> {
    // The threshold, times 100: `percent × limit`. No spend at all fires nothing.
    let threshold = u128::from(alert.percent.get()) * u128::from(limit.get());
    let least = |spent: u128| i64::try_from(spent.max(1)).unwrap_or(i64::MAX);
    let reached = least(threshold.div_ceil(100));
    match alert.kind {
        AlertKind::Spent => Some(FiringRange {
            least: reached,
            below: None,
        }),
        AlertKind::Pace => {
            let (length, elapsed) = pace_of(window, now)?;
            Some(FiringRange {
                least: least((threshold * elapsed).div_ceil(length * 100)),
                below: Some(reached),
            })
        }
    }
}

/// How long `window` is, and how much of it has passed by `now`, once enough has for a pace
/// alert ([`PACE_AFTER_TENTHS`]).
fn pace_of(window: Window, now: i64) -> Option<(u128, u128)> {
    let length = i128::from(window.end) - i128::from(window.start);
    let elapsed = i128::from(now) - i128::from(window.start);
    (elapsed > 0 && elapsed * 10 >= length * PACE_AFTER_TENTHS)
        .then(|| (length.unsigned_abs(), elapsed.unsigned_abs()))
}

/// Whether `alert` fires for `spent` in `window`, of `limit`, at `now` ([`firing_range`]). At the
/// window's pace so far, spend reaches a pace alert's threshold around
/// `start + threshold × elapsed ÷ spent`.
pub fn check(
    alert: Alert,
    window: Window,
    now: i64,
    spent: Total,
    limit: Quantity,
) -> Option<Fired> {
    let range = firing_range(alert, window, now, limit)?;
    let spent = spent.signed();
    if spent < i128::from(range.least)
        || range.below.is_some_and(|below| spent >= i128::from(below))
    {
        return None;
    }
    match alert.kind {
        AlertKind::Spent => Some(Fired::Spent),
        AlertKind::Pace => {
            let (_, elapsed) = pace_of(window, now)?;
            let threshold = u128::from(alert.percent.get()) * u128::from(limit.get());
            // Before the window's end, since the projection reached the threshold. `spent` is at
            // least 1.
            let after = threshold * elapsed / (spent.unsigned_abs() * 100);
            let reaches_at = i64::try_from(after)
                .ok()
                .and_then(|after| window.start.checked_add(after))
                .unwrap_or(window.end)
                .min(window.end);
            Some(Fired::Pace { reaches_at })
        }
    }
}

/// The organization's alert address, as recipients are worked out from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddressOnFile {
    /// The address.
    pub address: Email,
    /// Whether someone at it has confirmed it.
    pub confirmed: bool,
}

/// A member, as recipients are worked out from them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    /// Their email address.
    pub email: Email,
    /// Their role.
    pub role: PersonRole,
    /// Their own setting: true or false, or `None` for the default.
    pub setting: Option<bool>,
    /// Whether they have signed in at least once.
    pub signed_in: bool,
}

/// Whether a member wants budget alerts: their own setting, if they chose one; otherwise yes for
/// an admin, unless the organization has a confirmed alert address, and no for a member.
pub fn wants_alerts(role: PersonRole, setting: Option<bool>, address_confirmed: bool) -> bool {
    setting.unwrap_or(match role {
        PersonRole::Admin => !address_confirmed,
        PersonRole::Member => false,
    })
}

/// Why a recipient gets an alert, which its footer says, with how to stop it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// It is the organization's confirmed alert address.
    Address,
    /// They are a member who wants alerts.
    Member,
}

/// One recipient of an alert.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recipient {
    /// Where it is mailed.
    pub email: Email,
    /// Why.
    pub reason: Reason,
}

/// Whom an organization's alerts are mailed to: its alert address, if it is confirmed, then
/// every member who wants alerts ([`wants_alerts`]) and has signed in at least once, each address
/// once. Someone who has never signed in is never mailed, whatever their setting: an admin can
/// add any address as a member, and mail to it must not be how Tidegate is used to spam. The
/// address comes first, so a member whose email is the address is mailed as the address.
pub fn recipients(address: Option<&AddressOnFile>, members: &[Member]) -> Vec<Recipient> {
    let confirmed = address.filter(|address| address.confirmed);
    let mut seen = BTreeSet::new();
    let mut recipients = Vec::new();
    if let Some(address) = confirmed {
        seen.insert(address.address.clone());
        recipients.push(Recipient {
            email: address.address.clone(),
            reason: Reason::Address,
        });
    }
    for member in members {
        if member.signed_in
            && wants_alerts(member.role, member.setting, confirmed.is_some())
            && seen.insert(member.email.clone())
        {
            recipients.push(Recipient {
                email: member.email.clone(),
                reason: Reason::Member,
            });
        }
    }
    recipients
}

/// One split of a budget that an alert fired for, as its mail lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Firing {
    /// The split's values; empty for a budget that does not split.
    pub split: Split,
    /// The split's spend in the window, in the budget's unit.
    pub spent: Total,
    /// For a pace alert, when spend reaches its threshold at the pace so far.
    pub reaches_at: Option<i64>,
}

/// One alert that fired in one pass, with the splits it fired for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiredAlert {
    /// The alert.
    pub alert: Alert,
    /// How many splits it fired for.
    pub splits: usize,
    /// Those that spent the most, in any order: all of them, or at least [`LISTED_SPLITS`].
    pub firings: Vec<Firing>,
}

/// A budget's alerts that fired in one pass, to mail together.
#[derive(Clone, Debug)]
pub struct AlertMail<'a> {
    /// The organization, which its links name, so a person in several opens the right one.
    pub tenant: &'a TenantId,
    /// The organization's name.
    pub organization: &'a OrganizationName,
    /// The budget, with the limit the alerts were checked against.
    pub budget: &'a BudgetDefinition,
    /// The window they fired in.
    pub window: Window,
    /// What fired, in any order.
    pub fired: &'a [FiredAlert],
    /// Tidegate's public origin, for links.
    pub origin: &'a Origin,
}

/// A mail, written: its subject and its plain-text body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Letter {
    /// The subject line.
    pub subject: String,
    /// The body, in plain text.
    pub body: String,
}

/// Where the pages show a budget: the budgets page, in `tenant`, at the budget.
pub fn budget_link(origin: &Origin, tenant: &TenantId, budget: &BudgetDefinition) -> String {
    format!(
        "{origin}/budgets?organization={}#budget-{}",
        tenant.as_str(),
        budget.id
    )
}

/// Where a person turns their own alerts on or off, in `tenant`.
pub fn settings_link(origin: &Origin, tenant: &TenantId) -> String {
    format!("{origin}/settings/account?organization={}", tenant.as_str())
}

/// Where the link that confirms an alert address goes, with its token.
pub fn confirmation_link(origin: &Origin, token: &str) -> String {
    format!("{origin}/confirm-alert-address?token={token}")
}

/// The mail of a budget's alerts that fired in one pass, to one recipient. Its subject names the
/// most pressing alert: the highest spent alert if any fired, else the highest pace alert. Its
/// body lists every alert that fired, most pressing first, each with the splits it fired for
/// (the first [`LISTED_SPLITS`], then how many more), then a link to the budget, then why the
/// recipient gets it and how to stop.
pub fn alert_letter(mail: &AlertMail<'_>, reason: Reason) -> Letter {
    let budget = mail.budget;
    let alerts = by_alert(mail.fired);
    let subject = format!("[Tidegate] {}", headline(budget, &alerts));

    // The body's lines, joined with newlines; an empty one is a blank line.
    let mut lines = vec![summary(mail)];
    for (each, firings) in &alerts {
        lines.push(String::new());
        lines.push(format!("{}:", heading(each.alert)));
        for firing in firings.iter().take(LISTED_SPLITS) {
            let split = (!firing.split.as_map().is_empty()).then(|| split(&firing.split));
            lines.push(format!(
                "- {}",
                item(mail, each.alert, firing, split.as_deref())
            ));
        }
        if each.splits > LISTED_SPLITS {
            lines.push(format!("- and {} more.", each.splits - LISTED_SPLITS));
        }
    }
    lines.push(String::new());
    lines.push(format!(
        "See the budget: {}",
        budget_link(mail.origin, mail.tenant, budget)
    ));
    lines.push(String::new());
    lines.push("--".to_owned());
    lines.push(match reason {
        Reason::Address => format!(
            "You get this because this is {}'s alert address on Tidegate. An admin can change the \
             organization's alert address in its settings.",
            mail.organization
        ),
        Reason::Member => format!(
            "You get this because you're a member of {} on Tidegate with budget alerts on. To stop \
             them, turn budget alerts off in your settings: {}",
            mail.organization,
            settings_link(mail.origin, mail.tenant)
        ),
    });
    Letter {
        subject,
        body: text(&lines),
    }
}

/// What fired, by alert, most pressing first: spent alerts before pace ones, each kind from the
/// highest percent down; each alert's firings by spend, highest first, then by split.
pub(crate) fn by_alert(fired: &[FiredAlert]) -> Vec<(&FiredAlert, Vec<&Firing>)> {
    let mut alerts = fired
        .iter()
        .map(|fired| {
            let mut firings = fired.firings.iter().collect::<Vec<_>>();
            firings.sort_by(|a, b| b.spent.cmp(&a.spent).then(a.split.cmp(&b.split)));
            (fired, firings)
        })
        .collect::<Vec<_>>();
    alerts.sort_by(|(a, _), (b, _)| {
        a.alert
            .kind
            .cmp(&b.alert.kind)
            .then(b.alert.percent.cmp(&a.alert.percent))
    });
    alerts
}

/// What the most pressing alert says, as a mail's subject and a post's first line name it, by
/// the budget's name: `Search reached 100% of its limit`.
pub(crate) fn headline(
    budget: &BudgetDefinition,
    alerts: &[(&FiredAlert, Vec<&Firing>)],
) -> String {
    match alerts.first().map(|(fired, _)| fired.alert) {
        Some(Alert {
            kind: AlertKind::Spent,
            percent,
        }) => format!("{} reached {percent}% of its limit", budget.name),
        Some(Alert {
            kind: AlertKind::Pace,
            percent,
        }) => format!(
            "{} is on pace to reach {percent}% before it resets",
            budget.name
        ),
        None => format!("{} alert", budget.name),
    }
}

/// The sentence that says what the budget is, and whose.
pub(crate) fn summary(mail: &AlertMail<'_>) -> String {
    let budget = mail.budget;
    format!(
        "{} is a budget of {} on Tidegate. Its limit is {} a window; this window runs from {} to {}.",
        budget.name,
        mail.organization,
        amount(budget, Total::from(budget.limit)),
        moment(mail.window.start),
        moment(mail.window.end),
    )
}

/// The heading over an alert's firings, without its colon: `Reached 100% of its limit`.
pub(crate) fn heading(alert: Alert) -> String {
    match alert.kind {
        AlertKind::Spent => format!("Reached {}% of its limit", alert.percent),
        AlertKind::Pace => format!(
            "On pace to reach {}% of its limit before it resets",
            alert.percent
        ),
    }
}

/// One firing, as its list's item says it, after its split, written as `split`, if the budget
/// splits: `team=search: $120.00 spent, 120% of the limit.`
pub(crate) fn item(
    mail: &AlertMail<'_>,
    alert: Alert,
    firing: &Firing,
    split: Option<&str>,
) -> String {
    let budget = mail.budget;
    let named = split.map_or_else(String::new, |split| format!("{split}: "));
    let pace = firing.reaches_at.map_or_else(String::new, |reaches_at| {
        format!(
            ". At this pace, it reaches {}% around {}, {} before it resets",
            alert.percent,
            day(reaches_at),
            days(mail.window.end - reaches_at)
        )
    });
    format!(
        "{named}{} spent, {} of the limit{pace}.",
        amount(budget, firing.spent),
        percent_of(firing.spent, budget.limit)
    )
}

/// The mail that asks someone at an address to confirm it as an organization's alert address.
pub fn confirmation_letter(
    organization: &OrganizationName,
    address: &Email,
    origin: &Origin,
    token: &str,
) -> Letter {
    let lines = [
        format!(
            "An admin of {organization} on Tidegate asked for its budget alerts to be mailed to \
             {address}. To start receiving them, confirm this address:"
        ),
        String::new(),
        confirmation_link(origin, token),
        String::new(),
        "The link works for 7 days. If you didn't expect this, ignore it: nothing more is mailed \
         here unless the address is confirmed."
            .to_owned(),
    ];
    Letter {
        subject: format!("[Tidegate] Confirm {address} for {organization}'s budget alerts"),
        body: text(&lines),
    }
}

/// Lines as a mail's body: each ended with a newline.
pub(crate) fn text(lines: &[String]) -> String {
    let mut text = String::new();
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    text
}

/// How long to wait before trying a mail again after its `attempts`th try failed, in
/// milliseconds: a minute, doubling with each try, at most an hour. `None` once it has had
/// [`MAIL_ATTEMPTS`] tries, and the outbox gives up on it.
pub fn retry_after(attempts: i32) -> Option<i64> {
    if attempts >= MAIL_ATTEMPTS {
        return None;
    }
    let doublings = u32::try_from(attempts.saturating_sub(1))
        .unwrap_or(0)
        .min(6);
    Some((60_000_i64 << doublings).min(3_600_000))
}

/// An amount in a budget's unit: dollars and cents for a budget in micro-dollars, rounded half up,
/// or a count of its meter's units.
fn amount(budget: &BudgetDefinition, quantity: Total) -> String {
    let quantity = quantity.as_u128();
    match &budget.meters {
        BudgetMeters::Microdollars(_) => {
            let cents = (quantity + 5_000) / 10_000;
            format!("${}.{:02}", grouped(cents / 100), cents % 100)
        }
        BudgetMeters::Units(meter) => format!("{} {meter} units", grouped(quantity)),
    }
}

/// What percent of `limit` `spent` is, rounded down, as `112%`. Spend of a limit of 0 is
/// past it, whatever its amount.
fn percent_of(spent: Total, limit: Quantity) -> String {
    match u128::from(limit.get()) {
        0 => "past all".to_owned(),
        limit => format!("{}%", spent.as_u128().saturating_mul(100) / limit),
    }
}

/// A moment, to the minute, in UTC: `2026-12-01 00:00 UTC`.
fn moment(at: i64) -> String {
    let moment = Moment::of(at);
    let minutes = moment.time / 60_000;
    format!("{} {:02}:{:02} UTC", day(at), minutes / 60, minutes % 60)
}

/// The UTC day of a moment: `2026-12-01`.
fn day(at: i64) -> String {
    let date = Moment::of(at).date;
    format!("{:04}-{:02}-{:02}", date.year, date.month, date.day)
}

/// A length of time in whole days, rounded down, as `1 day` or `9 days`; under a day is `less
/// than a day`.
fn days(milliseconds: i64) -> String {
    match milliseconds / DAY_MS {
        0 => "less than a day".to_owned(),
        1 => "1 day".to_owned(),
        days => format!("{days} days"),
    }
}
