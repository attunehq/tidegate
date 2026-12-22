//! The errors Tidegate answers with, each in one envelope:
//! `{"_tag": "<Tag>", "message": "<one plain sentence>", ...the tag's own fields}`.
//!
//! - The domain tags (`Denied`, `MeterConflict`, …) keep the TypeScript server's
//!   names, statuses, and fields, and gain `message`. The web client decodes by `_tag` and ignores
//!   the extra key.
//! - Each operation has its own error enum listing only its declared tags ([`ReserveError`],
//!   [`RemoveAppError`], …), so an endpoint can only answer with the tags its clients expect.
//! - The transport tags ([`BadRequest`], [`UnsupportedMediaType`], [`PayloadTooLarge`],
//!   [`RequestTimeout`], [`NotFound`], [`MethodNotAllowed`], [`Unauthorized`], [`Forbidden`],
//!   [`NotAdmitted`], [`TooManyRequests`], [`Unavailable`], [`Internal`]) cover what happens
//!   before or around an operation.
//!
//! Every error serializes as its whole envelope and implements [`ErrorEnvelope`], which gives its
//! status, so the server's response mapping is one generic function.

use http::StatusCode;
use serde::{Serialize, Serializer};
use utoipa::openapi::RefOr;
use utoipa::openapi::schema::{ObjectBuilder, OneOfBuilder, Schema, Type};
use utoipa::{PartialSchema, ToSchema};

use crate::ids::{
    AppId, BudgetId, BudgetName, GitHubLogin, GrantId, KeyId, MeterId, PersonId, ReservationId,
    SlackChannelId, SlackWorkspaceId,
};
use crate::maps::Split;
use crate::model::{BudgetUnit, SignInProvider, Window};
use crate::num::{GitHubId, Timestamp};
use crate::rules::prose;

/// An error body: an envelope that serializes as `{"_tag", "message", ...fields}`, with the
/// status it is answered with.
pub trait ErrorEnvelope: Serialize {
    /// The HTTP status this error is answered with.
    fn status(&self) -> StatusCode;

    /// The error's tag, such as `MeterConflict`.
    fn tag(&self) -> &'static str;

    /// One plain sentence saying what went wrong.
    fn message(&self) -> String;
}

/// The object schema of an envelope: `_tag` (exactly `tag`), `message`, and the fields.
fn envelope_schema(tag: &'static str, fields: Vec<(&'static str, RefOr<Schema>)>) -> RefOr<Schema> {
    let mut object = ObjectBuilder::new()
        .schema_type(Type::Object)
        .property(
            "_tag",
            ObjectBuilder::new()
                .schema_type(Type::String)
                .enum_values(Some([tag])),
        )
        .required("_tag")
        .property("message", ObjectBuilder::new().schema_type(Type::String))
        .required("message");
    for (name, schema) in fields {
        object = object.property(name, schema).required(name);
    }
    object.into()
}

/// Defines a tagged error: a struct of its fields, serialized as its envelope. Fields under
/// `message_only` are the struct's but not the envelope's: its message reads them, and no client
/// sees them as fields.
macro_rules! tagged_error {
    (
        $(#[$meta:meta])*
        $name:ident, $status:ident,
        { $( $(#[$field_meta:meta])* $field:ident ($wire:literal): $ty:ty ),* $(,)? },
        $( message_only { $( $(#[$own_meta:meta])* $own:ident: $own_ty:ty ),* $(,)? }, )?
        |$this:ident| $message:expr
    ) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub struct $name {
            $( $(#[$field_meta])* pub $field: $ty, )*
            $( $( $(#[$own_meta])* pub $own: $own_ty, )* )?
        }

        impl $name {
            /// The error's tag.
            pub const TAG: &'static str = stringify!($name);
            /// The HTTP status it is answered with.
            pub const STATUS: StatusCode = StatusCode::$status;
        }

        impl ErrorEnvelope for $name {
            fn status(&self) -> StatusCode {
                Self::STATUS
            }

            fn tag(&self) -> &'static str {
                Self::TAG
            }

            fn message(&self) -> String {
                let $this = self;
                $message
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                #[derive(Serialize)]
                struct Wire<'a> {
                    #[serde(rename = "_tag")]
                    tag: &'static str,
                    message: String,
                    $( #[serde(rename = $wire)] $field: &'a $ty, )*
                    #[serde(skip)]
                    borrows: std::marker::PhantomData<&'a ()>,
                }
                Wire {
                    tag: Self::TAG,
                    message: ErrorEnvelope::message(self),
                    $( $field: &self.$field, )*
                    borrows: std::marker::PhantomData,
                }
                .serialize(serializer)
            }
        }

        impl PartialSchema for $name {
            fn schema() -> RefOr<Schema> {
                envelope_schema(Self::TAG, vec![$( ($wire, <$ty as PartialSchema>::schema()) ),*])
            }
        }

        impl ToSchema for $name {}
    };
}

tagged_error! {
    /// A budget refused the reservation; it names the budget and what it held. Nothing was
    /// charged. 429.
    Denied, TOO_MANY_REQUESTS,
    {
        /// The budget that refused, by id.
        budget ("budget"): BudgetId,
        /// The budget's name, which the message names it by.
        budget_name ("budgetName"): BudgetName,
        /// The split of the budget the reservation fell in.
        split ("split"): Split,
        /// The budget's window that holds the reservation.
        window ("window"): Window,
        /// What `limit`, `spent`, and `requested` are counted in: the meter's units, or
        /// micro-dollars.
        unit ("unit"): BudgetUnit,
        /// The budget's limit.
        limit ("limit"): u64,
        /// What the window had spent already, capped at 2^53 − 1.
        spent ("spent"): u64,
        /// What the reservation asked for, capped at 2^53 − 1.
        requested ("requested"): u64,
        /// Whether the budget refused because it is frozen, whatever its spend, rather than full.
        frozen ("frozen"): bool,
    },
    message_only {
        /// The one meter of a budget in units, which the message counts them by name in. `None`
        /// for a budget in micro-dollars.
        meter: Option<MeterId>,
        /// Whether `window` is the budget's own. A budget never yet charged, with no anchor,
        /// would have started its first window with the reservation it refused, so it has none
        /// to reset.
        scheduled: bool,
    },
    |e| e.sentence()
}

impl Denied {
    /// The message: the budget's spend and limit and what it refused, in dollars or its meter's
    /// units, then when it resets. A frozen budget says only that it is frozen, since no reset
    /// frees it.
    fn sentence(&self) -> String {
        if self.frozen {
            return format!(
                "budget {} is frozen, so it refuses every reservation it counts",
                prose::quoted(self.budget_name.as_str())
            );
        }
        let whose = if self.split.as_map().is_empty() {
            String::new()
        } else {
            format!(" for {}", prose::split_quoted(&self.split))
        };
        let reset = if self.scheduled {
            format!(" It resets {}.", prose::date_time(self.window.end))
        } else {
            String::new()
        };
        match self.unit {
            BudgetUnit::Microdollars => format!(
                "budget {} has spent {} of its {} limit{whose} in this window, so it refused {} \
                 more.{reset}",
                prose::quoted(self.budget_name.as_str()),
                prose::dollars(self.spent),
                prose::dollars(self.limit),
                prose::dollars(self.requested),
            ),
            BudgetUnit::Units => format!(
                "budget {} has {} of its {} {} spent{whose} in this window, so it refused {} \
                 more.{reset}",
                prose::quoted(self.budget_name.as_str()),
                prose::grouped(u128::from(self.spent)),
                prose::grouped(u128::from(self.limit)),
                self.meter.as_ref().map_or("units", MeterId::as_str),
                prose::grouped(u128::from(self.requested)),
            ),
        }
    }
}

tagged_error! {
    /// No budget has this id. 404.
    BudgetNotFound, NOT_FOUND,
    {
        /// The id asked for.
        id ("id"): BudgetId,
    },
    |e| format!("there is no budget {}", e.id)
}

tagged_error! {
    /// No reservation has this id. 404.
    ReservationNotFound, NOT_FOUND,
    {
        /// The id asked for.
        id ("id"): ReservationId,
    },
    |e| format!("there is no reservation {}", e.id)
}

tagged_error! {
    /// No meter has this id. 404.
    MeterNotFound, NOT_FOUND,
    {
        /// The id asked for.
        id ("id"): MeterId,
    },
    |e| format!("there is no meter {}", e.id)
}

tagged_error! {
    /// The meter has no price starting at this moment. 404.
    PriceNotFound, NOT_FOUND,
    {
        /// The meter.
        meter ("meter"): MeterId,
        /// The moment asked for.
        starts_at ("startsAt"): Timestamp,
    },
    |e| format!("meter {} has no price starting at {}", e.meter, e.starts_at)
}

tagged_error! {
    /// No app has this id. 404.
    AppNotFound, NOT_FOUND,
    {
        /// The id asked for.
        id ("id"): AppId,
    },
    |e| format!("there is no app {}", e.id)
}

tagged_error! {
    /// No key has this id. 404.
    KeyNotFound, NOT_FOUND,
    {
        /// The id asked for.
        id ("id"): KeyId,
    },
    |e| format!("there is no key {}", e.id)
}

tagged_error! {
    /// No member of the organization is this person. 404.
    MemberNotFound, NOT_FOUND,
    {
        /// The person asked for.
        person ("person"): PersonId,
    },
    |e| format!("{} is not a member of this organization", e.person)
}

tagged_error! {
    /// The person has no connected agent with this id: it was never theirs, or it was
    /// disconnected or ran out already. 404.
    AgentNotFound, NOT_FOUND,
    {
        /// The id asked for.
        id ("id"): GrantId,
    },
    |e| format!("you have no connected agent {}", e.id)
}

tagged_error! {
    /// A meter with this id exists with another definition. 409.
    MeterConflict, CONFLICT,
    {
        /// The meter's id.
        id ("id"): MeterId,
    },
    |e| format!("meter {} is already defined differently", e.id)
}

tagged_error! {
    /// A reservation has charged the meter, so removing it would lose that spend. Nothing was
    /// removed. 409.
    MeterHasSpend, CONFLICT,
    {
        /// The meter's id.
        id ("id"): MeterId,
    },
    |e| format!(
        "meter {} has been charged by a reservation, so removing it would lose that spend",
        e.id
    )
}

tagged_error! {
    /// A reservation is the app's, so removing it would lose whose spend that was. Nothing was
    /// removed. 409.
    AppHasSpend, CONFLICT,
    {
        /// The app's id.
        id ("id"): AppId,
    },
    |e| format!(
        "app {} has made reservations, so removing it would lose whose spend they were",
        e.id
    )
}

tagged_error! {
    /// A key belongs to the app. Revoke its keys first. Nothing was removed. 409.
    AppHasKeys, CONFLICT,
    {
        /// The app's id.
        id ("id"): AppId,
    },
    |e| format!("app {} has keys; revoke them before removing it", e.id)
}

tagged_error! {
    /// The meter has a price starting at the same moment, with another cost. 409.
    PriceConflict, CONFLICT,
    {
        /// The meter.
        meter ("meter"): MeterId,
        /// When the price starts.
        starts_at ("startsAt"): Timestamp,
    },
    |e| format!(
        "meter {} already has a different price starting at {}",
        e.meter, e.starts_at
    )
}

tagged_error! {
    /// It is the meter's first price, and a budget in micro-dollars counts the meter, so the
    /// spend in its time would have no price. Nothing was removed. 409.
    PriceInUse, CONFLICT,
    {
        /// The meter.
        meter ("meter"): MeterId,
        /// When the price starts.
        starts_at ("startsAt"): Timestamp,
        /// A budget in micro-dollars that counts the meter: the first, by id.
        budget ("budget"): BudgetId,
    },
    |e| format!(
        "meter {}'s price starting at {} is its first, and budget {} counts the meter in micro-dollars, so removing it would leave spend without a price",
        e.meter, e.starts_at, e.budget
    )
}

tagged_error! {
    /// A budget with this id exists with another definition. 409.
    BudgetConflict, CONFLICT,
    {
        /// The budget's id.
        id ("id"): BudgetId,
    },
    |e| format!("budget {} is already defined differently", e.id)
}

tagged_error! {
    /// Another budget in effect (not archived) has this name, ignoring case. 409.
    BudgetNameTaken, CONFLICT,
    {
        /// The name, as the other budget has it, which may differ in case from the one asked for.
        name ("name"): BudgetName,
        /// The budget in effect that has it, by id.
        budget ("budget"): BudgetId,
    },
    |e| format!(
        "budget {} is already named {}; rename or archive it first",
        e.budget,
        prose::quoted(e.name.as_str())
    )
}

tagged_error! {
    /// A reservation with this id exists with other quantities or labels, or is another app's.
    /// 409.
    ReservationConflict, CONFLICT,
    {
        /// The reservation's id.
        id ("id"): ReservationId,
    },
    |e| format!(
        "reservation {} was already made with other quantities or labels, or by another app",
        e.id
    )
}

tagged_error! {
    /// The reservation was settled before, with other quantities. 409.
    AlreadySettled, CONFLICT,
    {
        /// The reservation's id.
        id ("id"): ReservationId,
    },
    |e| format!("reservation {} was already settled with other quantities", e.id)
}

tagged_error! {
    /// The person with this email is a member already, with another role. 409.
    MemberConflict, CONFLICT,
    {
        /// Their email address.
        email ("email"): String,
    },
    |e| format!("{} is already a member, with another role", e.email)
}

tagged_error! {
    /// GitHub has no person's account with this login: none at all, or an organization's, which
    /// no one signs in as. Nothing changed. 422.
    GitHubAccountNotFound, UNPROCESSABLE_ENTITY,
    {
        /// The login named.
        login ("login"): GitHubLogin,
    },
    |e| format!("GitHub has no person's account named {}", e.login)
}

tagged_error! {
    /// GitHub couldn't be asked whose account a login is, or who owns an installation of the
    /// GitHub App: it couldn't be reached, or refused, or answered with something Tidegate can't
    /// read. Nothing changed; trying again later may work. 502.
    GitHubUnavailable, BAD_GATEWAY,
    {},
    |_e| "GitHub couldn't be asked whose account this is; try again in a moment".to_owned()
}

tagged_error! {
    /// This Tidegate doesn't sign people in with the provider: its client isn't configured. 404.
    ProviderOff, NOT_FOUND,
    {
        /// The provider.
        provider ("provider"): SignInProvider,
    },
    |e| format!("This Tidegate doesn't sign people in with {}", e.provider.title())
}

tagged_error! {
    /// The call needs a sign-in from the last ten minutes
    /// ([`crate::access::RECENT_SIGN_IN_MS`]), and the session is older. The page sends the person
    /// to sign in again, then back. 409.
    SignInAgain, CONFLICT,
    {},
    |_refusal| "Sign in again first: this needs a sign-in from the last ten minutes.".to_owned()
}

tagged_error! {
    /// The change would leave the organization with no admin. Nothing changed. 409.
    LastAdmin, CONFLICT,
    {
        /// The admin the change would have demoted or removed.
        person ("person"): PersonId,
    },
    |e| format!(
        "{} is the organization's last admin, and it must keep one",
        e.person
    )
}

tagged_error! {
    /// The request names a meter the tenant has not defined. 422.
    UnknownMeter, UNPROCESSABLE_ENTITY,
    {
        /// The meter named.
        meter ("meter"): MeterId,
    },
    |e| format!("there is no meter {}", e.meter)
}

tagged_error! {
    /// A budget in micro-dollars counts the meter, which has no price for the spend it would
    /// count: none now, or none when the reservation was made. A budget being defined needs a
    /// price now on each meter; spend in its window from before a meter's first price is not
    /// counted. Nothing was reserved or defined. 422.
    UnpricedMeter, UNPROCESSABLE_ENTITY,
    {
        /// The meter without a price.
        meter ("meter"): MeterId,
        /// The budget in micro-dollars that counts it.
        budget ("budget"): BudgetId,
    },
    |e| format!(
        "budget {} counts meter {} in micro-dollars, and the meter has no price for the spend it would count",
        e.budget, e.meter
    )
}

tagged_error! {
    /// The request names an app the tenant has not defined. 422.
    UnknownApp, UNPROCESSABLE_ENTITY,
    {
        /// The app named.
        app ("app"): AppId,
    },
    |e| format!("there is no app {}", e.app)
}

tagged_error! {
    /// The quantities name other meters than the ones the reservation charged. 422.
    MetersMismatch, UNPROCESSABLE_ENTITY,
    {
        /// The reservation's id.
        id ("id"): ReservationId,
    },
    |e| format!(
        "reservation {} charged other meters than these quantities name",
        e.id
    )
}

tagged_error! {
    /// The budget's windows are shorter than a day, so it can't have alerts: a budget that short
    /// is a rate limit, whose window resets before an alert could be read. Nothing changed. 422.
    AlertsNeedDailyWindows, UNPROCESSABLE_ENTITY,
    {
        /// The budget.
        budget ("budget"): BudgetId,
    },
    |e| format!(
        "budget {}'s windows are shorter than a day, so it can't have alerts",
        e.budget
    )
}

tagged_error! {
    /// This Tidegate sends no mail: its deployment configures no SMTP server, so there is no
    /// alert address to confirm. Nothing changed. 409.
    MailOff, CONFLICT,
    {},
    |_e| "This Tidegate sends no mail, so it can't have an alert address".to_owned()
}

tagged_error! {
    /// Setting the alert address would mail a confirmation, but too many were mailed in the last
    /// day: five to this mailbox (an address and its `+tag`s), from every organization together, or
    /// ten from this organization. Nothing changed; the address before, if any, stands. 429.
    TooManyConfirmations, TOO_MANY_REQUESTS,
    {},
    |_e| "Too many confirmation links were mailed lately, to this mailbox or from this organization; try again tomorrow".to_owned()
}

tagged_error! {
    /// No alert address waits for this confirmation: the link is wrong, was used already, was
    /// replaced by a newer one, or is more than seven days old. 404.
    ConfirmationNotFound, NOT_FOUND,
    {},
    |_e| "This confirmation link is wrong, used, replaced, or expired; ask an admin to set the address again".to_owned()
}

tagged_error! {
    /// This Tidegate posts nothing to Slack: its deployment configures no Slack app. Nothing
    /// changed. 409.
    SlackOff, CONFLICT,
    {},
    |_e| "This Tidegate doesn't post to Slack, so it can't add a Slack channel".to_owned()
}

tagged_error! {
    /// The organization's alerts aren't posted to this Slack channel. 404.
    SlackChannelNotFound, NOT_FOUND,
    {
        /// The workspace asked for.
        workspace ("workspace"): SlackWorkspaceId,
        /// The channel asked for.
        channel ("channel"): SlackChannelId,
    },
    |e| format!(
        "this organization's alerts aren't posted to Slack channel {} of workspace {}",
        e.channel, e.workspace
    )
}

tagged_error! {
    /// This Tidegate has no GitHub App: its deployment configures none. Nothing changed. 409.
    GitHubAppOff, CONFLICT,
    {},
    |_e| "This Tidegate has no GitHub App, so it can't connect a GitHub installation".to_owned()
}

tagged_error! {
    /// The person connecting hasn't linked a GitHub account, which is how Tidegate learns they
    /// own the installation's account. Nothing changed. 409.
    GitHubNotLinked, CONFLICT,
    {},
    |_e| "link your GitHub account under Your account first: Tidegate checks that it owns the installation's GitHub account".to_owned()
}

tagged_error! {
    /// The person's linked GitHub account is an active member of the GitHub organization the
    /// installation is on, but not an owner of it. Someone outside that organization is answered
    /// `InstallationNotFound`, which doesn't say whose installation it is. Nothing changed. 403.
    NotGitHubOwner, FORBIDDEN,
    {
        /// The installation's account, by its login.
        account ("account"): String,
    },
    |e| format!(
        "your linked GitHub account isn't an owner of {}, so it can't connect its installation",
        e.account
    )
}

tagged_error! {
    /// The request names a budget the tenant has not defined. 422.
    UnknownBudget, UNPROCESSABLE_ENTITY,
    {
        /// The budget named.
        budget ("budget"): BudgetId,
    },
    |e| format!("there is no budget {}", e.budget)
}

tagged_error! {
    /// The person's linked GitHub account owns no such installation of the GitHub App: it was
    /// never installed, or was uninstalled, or is suspended, or is on an account they aren't in.
    /// This doesn't say which. Nothing changed. 404.
    InstallationNotFound, NOT_FOUND,
    {
        /// The installation's id.
        installation ("installation"): GitHubId,
    },
    |e| format!(
        "there is no installation {} of the GitHub App that your linked GitHub account owns: check that the App is installed there and not suspended, and that the account linked under Your account is an owner of it",
        e.installation
    )
}

tagged_error! {
    /// The installation is already connected to an organization, this one or another, and an
    /// installation is connected to one at most. Nothing changed. 409.
    InstallationConnected, CONFLICT,
    {
        /// The installation's id.
        installation ("installation"): GitHubId,
    },
    |e| format!(
        "GitHub installation {} is already connected to an organization; disconnect it there first",
        e.installation
    )
}

tagged_error! {
    /// The organization has no such GitHub installation connected. 404.
    GitHubConnectionNotFound, NOT_FOUND,
    {
        /// The installation's id.
        installation ("installation"): GitHubId,
    },
    |e| format!("GitHub installation {} isn't connected to this organization", e.installation)
}

tagged_error! {
    /// The spend report would take more than it may ([`crate::rules::spend::MAX_REPORT_BYTES`], or
    /// less over MCP). A narrower one can be answered. 422.
    SpendReportTooLarge, UNPROCESSABLE_ENTITY,
    {
        /// The most bytes it may take.
        max_bytes ("maxBytes"): usize,
    },
    |e| format!(
        "this report would take more than {} MiB; shorten its range, use longer periods, filter it, or group it by fewer labels",
        e.max_bytes / (1024 * 1024),
    )
}

tagged_error! {
    /// The request has no credential the server accepts: no API key or session token, or one
    /// that is unknown, expired, or not this tenant's. API responses carry
    /// `WWW-Authenticate: Bearer` with it. 401.
    Unauthorized, UNAUTHORIZED,
    {},
    |_e| "the request has no valid API key or session token".to_owned()
}

tagged_error! {
    /// The caller is not a member of the organization, or their role does not allow the call,
    /// or a key asked for a person's account. 403.
    Forbidden, FORBIDDEN,
    {},
    |_e| "the caller's role here does not allow this call".to_owned()
}

tagged_error! {
    /// No route answers this address. 404.
    NotFound, NOT_FOUND,
    {},
    |_e| "there is nothing at this address".to_owned()
}

tagged_error! {
    /// The route doesn't answer this method; the response's `Allow` header lists those it does.
    /// 405.
    MethodNotAllowed, METHOD_NOT_ALLOWED,
    {},
    |_e| "this address does not answer that method".to_owned()
}

tagged_error! {
    /// The request's body is larger than Tidegate reads. Its own tag rather than `BadRequest`,
    /// because the body may be well formed: the caller has to send less, not fix it. 413.
    PayloadTooLarge, PAYLOAD_TOO_LARGE,
    {},
    |_e| "the body is larger than Tidegate accepts".to_owned()
}

tagged_error! {
    /// The request's body didn't all arrive in the time Tidegate waits for one. Nothing of the
    /// request ran, so it may be sent again. 408.
    RequestTimeout, REQUEST_TIMEOUT,
    {},
    |_e| format!(
        "the body took longer than {} seconds to arrive",
        crate::load::BODY_DEADLINE.as_secs()
    )
}

tagged_error! {
    /// The server failed while answering. Nothing about the failure is told; the log has it.
    /// 500.
    Internal, INTERNAL_SERVER_ERROR,
    {},
    |_e| "Tidegate failed while answering this request".to_owned()
}

/// The request's input is malformed: bad JSON, a missing, mistyped, or unknown field, a value
/// that breaks its rule, or a bad path or query parameter. The message says what and where, such
/// as `body.labels: key "bad key" is not a label key: …`. 400.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadRequest {
    message: String,
}

impl BadRequest {
    /// The tag.
    pub const TAG: &'static str = "BadRequest";
    /// The HTTP status.
    pub const STATUS: StatusCode = StatusCode::BAD_REQUEST;

    /// A bad request, saying what and where.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// The request's body isn't declared as JSON: every body Tidegate reads is
/// `content-type: application/json`, and a body-bearing request without that is refused. 415.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsupportedMediaType {
    message: String,
}

impl UnsupportedMediaType {
    /// The tag.
    pub const TAG: &'static str = "UnsupportedMediaType";
    /// The HTTP status.
    pub const STATUS: StatusCode = StatusCode::UNSUPPORTED_MEDIA_TYPE;

    /// The refusal of a body sent with this content type, or with none.
    pub fn new(content_type: Option<&str>) -> Self {
        let message = match content_type {
            Some(given) => format!(
                "the body must be JSON, sent with content-type: application/json, not {}",
                crate::value::quote(given)
            ),
            None => "the body must be JSON, sent with content-type: application/json".to_owned(),
        };
        Self { message }
    }
}

/// A deployment's admission policy refused the call: it isn't allowed now, such as a change
/// while the deployment holds the organization read-only. The message is the policy's reason, for
/// a person to read, and `code` a short name for it the deployment chooses, for a client to act
/// on, or null. Tidegate's own policy admits every call. 403.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotAdmitted {
    reason: String,
    code: Option<String>,
}

impl NotAdmitted {
    /// The tag.
    pub const TAG: &'static str = "NotAdmitted";
    /// The HTTP status.
    pub const STATUS: StatusCode = StatusCode::FORBIDDEN;

    /// The refusal, with its reason, one plain sentence, and the deployment's code for it.
    pub fn new(reason: impl Into<String>, code: Option<String>) -> Self {
        Self {
            reason: reason.into(),
            code,
        }
    }

    /// The deployment's code for the reason, if it gave one.
    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }
}

/// Tidegate can't take the call now, and nothing changed: the replica has too many calls in
/// flight to serve it within the latency budget (`code` `busy`), the call couldn't reach the
/// database or lost its connection to it (`database_unavailable`), or a deployment's admission
/// policy turned it away, such as one over its limit of calls in flight, with its own reason and
/// `code`, as for [`NotAdmitted`]. The caller may try again, after `retryAfter` seconds if it is
/// given, which the `Retry-After` header also says. 503.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unavailable {
    reason: String,
    code: Option<String>,
    retry_after: Option<u32>,
}

impl Unavailable {
    /// The tag.
    pub const TAG: &'static str = "Unavailable";
    /// The HTTP status.
    pub const STATUS: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

    /// The refusal, with its reason, a short code for it, and how many seconds to wait before
    /// trying again, if known.
    pub fn new(reason: impl Into<String>, code: Option<String>, retry_after: Option<u32>) -> Self {
        Self {
            reason: reason.into(),
            code,
            retry_after,
        }
    }

    /// The code for the reason, if there is one.
    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }

    /// How many seconds to wait before trying again, if known.
    pub fn retry_after(&self) -> Option<u32> {
        self.retry_after
    }
}

tagged_error! {
    /// Too many of the caller's own calls are in flight on the replica, or waiting, to serve this
    /// one within the latency budget: the caller's volume, not Tidegate's (which is a 503
    /// [`Unavailable`]). The caller is told apart by its bearer token, or by its address without
    /// one. Nothing changed; it may try again after `retryAfter` seconds, which the `Retry-After`
    /// header also says. 429.
    TooManyRequests, TOO_MANY_REQUESTS,
    {
        /// How many seconds to wait before trying again: how long the caller's calls ahead of
        /// this one take to finish, by estimate, and at least 1.
        retry_after ("retryAfter"): u32,
    },
    |e| format!(
        "too many of this caller's calls are in flight to serve this one in time; try again in {} second{}",
        e.retry_after,
        if e.retry_after == 1 { "" } else { "s" }
    )
}

impl ErrorEnvelope for NotAdmitted {
    fn status(&self) -> StatusCode {
        Self::STATUS
    }

    fn tag(&self) -> &'static str {
        Self::TAG
    }

    fn message(&self) -> String {
        self.reason.clone()
    }
}

impl Serialize for NotAdmitted {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            #[serde(rename = "_tag")]
            tag: &'static str,
            message: &'a str,
            code: Option<&'a str>,
        }
        Wire {
            tag: Self::TAG,
            message: &self.reason,
            code: self.code.as_deref(),
        }
        .serialize(serializer)
    }
}

impl PartialSchema for NotAdmitted {
    fn schema() -> RefOr<Schema> {
        envelope_schema(
            Self::TAG,
            vec![("code", <Option<String> as PartialSchema>::schema())],
        )
    }
}

impl ToSchema for NotAdmitted {}

impl ErrorEnvelope for Unavailable {
    fn status(&self) -> StatusCode {
        Self::STATUS
    }

    fn tag(&self) -> &'static str {
        Self::TAG
    }

    fn message(&self) -> String {
        self.reason.clone()
    }
}

impl Serialize for Unavailable {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            #[serde(rename = "_tag")]
            tag: &'static str,
            message: &'a str,
            code: Option<&'a str>,
            #[serde(rename = "retryAfter")]
            retry_after: Option<u32>,
        }
        Wire {
            tag: Self::TAG,
            message: &self.reason,
            code: self.code.as_deref(),
            retry_after: self.retry_after,
        }
        .serialize(serializer)
    }
}

impl PartialSchema for Unavailable {
    fn schema() -> RefOr<Schema> {
        envelope_schema(
            Self::TAG,
            vec![
                ("code", <Option<String> as PartialSchema>::schema()),
                ("retryAfter", <Option<u32> as PartialSchema>::schema()),
            ],
        )
    }
}

impl ToSchema for Unavailable {}

/// Implements an envelope whose only content is its message.
macro_rules! message_only {
    ($name:ident) => {
        impl ErrorEnvelope for $name {
            fn status(&self) -> StatusCode {
                Self::STATUS
            }

            fn tag(&self) -> &'static str {
                Self::TAG
            }

            fn message(&self) -> String {
                self.message.clone()
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                #[derive(Serialize)]
                struct Wire<'a> {
                    #[serde(rename = "_tag")]
                    tag: &'static str,
                    message: &'a str,
                }
                Wire {
                    tag: Self::TAG,
                    message: &self.message,
                }
                .serialize(serializer)
            }
        }

        impl PartialSchema for $name {
            fn schema() -> RefOr<Schema> {
                envelope_schema(Self::TAG, Vec::new())
            }
        }

        impl ToSchema for $name {}
    };
}

/// Adding the person was refused: the deployment's policy makes a person a member only once they
/// accept ([`crate::policy::Joining::WhenAccepted`]). The message is the policy's own words.
/// Nothing changed. 409.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MembershipNeedsAcceptance {
    message: String,
}

impl MembershipNeedsAcceptance {
    /// The tag.
    pub const TAG: &'static str = "MembershipNeedsAcceptance";
    /// The HTTP status.
    pub const STATUS: StatusCode = StatusCode::CONFLICT;

    /// The refusal, saying `message`.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

message_only!(BadRequest);
message_only!(UnsupportedMediaType);
message_only!(MembershipNeedsAcceptance);

/// The errors of an operation that declares none: it can't be constructed, so an endpoint whose
/// error type is `Never` can answer only with its success or a transport error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Never {}

impl ErrorEnvelope for Never {
    fn status(&self) -> StatusCode {
        match *self {}
    }

    fn tag(&self) -> &'static str {
        match *self {}
    }

    fn message(&self) -> String {
        match *self {}
    }
}

/// The errors an operation declares, each with its status, tag, and envelope schema, so the
/// OpenAPI document lists exactly the responses the operation's error enum can produce.
pub trait DeclaredErrors {
    /// Each declared tag's status, tag, and envelope schema, in the enum's order.
    fn declared() -> Vec<(StatusCode, &'static str, RefOr<Schema>)>;
}

impl DeclaredErrors for Never {
    fn declared() -> Vec<(StatusCode, &'static str, RefOr<Schema>)> {
        Vec::new()
    }
}

impl Serialize for Never {
    fn serialize<S: Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
        match *self {}
    }
}

/// Defines an operation's error enum: one variant per declared tag, each holding that tag's
/// error, serialized as its envelope.
macro_rules! operation_error {
    ($(#[$meta:meta])* $name:ident { $($variant:ident),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub enum $name {
            $(
                #[doc = concat!("[`", stringify!($variant), "`].")]
                $variant($variant),
            )+
        }

        impl ErrorEnvelope for $name {
            fn status(&self) -> StatusCode {
                match self {
                    $( Self::$variant(error) => error.status(), )+
                }
            }

            fn tag(&self) -> &'static str {
                match self {
                    $( Self::$variant(error) => error.tag(), )+
                }
            }

            fn message(&self) -> String {
                match self {
                    $( Self::$variant(error) => ErrorEnvelope::message(error), )+
                }
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                match self {
                    $( Self::$variant(error) => error.serialize(serializer), )+
                }
            }
        }

        impl PartialSchema for $name {
            fn schema() -> RefOr<Schema> {
                OneOfBuilder::new()
                    $( .item(<$variant as PartialSchema>::schema()) )+
                    .into()
            }
        }

        impl ToSchema for $name {}

        impl DeclaredErrors for $name {
            fn declared() -> Vec<(StatusCode, &'static str, RefOr<Schema>)> {
                vec![$( ($variant::STATUS, $variant::TAG, <$variant as PartialSchema>::schema()) ),+]
            }
        }
    };
}

operation_error! {
    /// Why a reservation is refused.
    ReserveError { Denied, ReservationConflict, UnknownMeter, UnpricedMeter }
}

operation_error! {
    /// Why a settlement is refused.
    SettleError { ReservationNotFound, MetersMismatch, AlreadySettled }
}

operation_error! {
    /// Why an app isn't removed.
    RemoveAppError { AppNotFound, AppHasSpend, AppHasKeys }
}

operation_error! {
    /// Why a meter isn't defined.
    DefineMeterError { MeterConflict }
}

operation_error! {
    /// Why a meter isn't removed.
    RemoveMeterError { MeterNotFound, MeterHasSpend }
}

operation_error! {
    /// Why a price isn't set.
    SetPriceError { PriceConflict, UnknownMeter }
}

operation_error! {
    /// Why a price isn't removed.
    RemovePriceError { PriceNotFound, PriceInUse }
}

operation_error! {
    /// Why a budget isn't found.
    BudgetError { BudgetNotFound }
}

operation_error! {
    /// Why a budget isn't defined.
    DefineBudgetError { BudgetConflict, BudgetNameTaken, UnknownMeter, UnknownApp, UnpricedMeter }
}

operation_error! {
    /// Why a budget's limit isn't changed.
    SetBudgetLimitError { BudgetNotFound }
}

operation_error! {
    /// Why a budget's status isn't changed.
    SetBudgetStatusError { BudgetNotFound, BudgetNameTaken }
}

operation_error! {
    /// Why a budget isn't renamed.
    RenameBudgetError { BudgetNotFound, BudgetNameTaken }
}

operation_error! {
    /// Why a budget's alerts aren't changed.
    SetBudgetAlertsError { BudgetNotFound, AlertsNeedDailyWindows }
}

operation_error! {
    /// Why the organization's alert address isn't set.
    SetAlertAddressError { MailOff, TooManyConfirmations }
}

operation_error! {
    /// Why adding a Slack channel doesn't start.
    StartSlackInstallError { SlackOff, UnknownBudget, UnknownApp }
}

operation_error! {
    /// Why a Slack channel's alerts aren't changed.
    SetChannelAlertsError { SlackChannelNotFound, UnknownBudget, UnknownApp }
}

operation_error! {
    /// Why a Slack channel isn't removed.
    RemoveSlackChannelError { SlackChannelNotFound }
}

operation_error! {
    /// Why a GitHub installation isn't connected.
    ConnectGitHubError {
        GitHubAppOff, GitHubNotLinked, NotGitHubOwner, InstallationNotFound,
        InstallationConnected, GitHubUnavailable, UnknownApp
    }
}

operation_error! {
    /// Why a GitHub connection's settings aren't changed.
    SetGitHubSettingsError { GitHubConnectionNotFound, UnknownMeter }
}

operation_error! {
    /// Why a GitHub installation isn't disconnected.
    DisconnectGitHubError { GitHubConnectionNotFound }
}

operation_error! {
    /// Why a spend report isn't answered.
    SpendError { SpendReportTooLarge }
}

operation_error! {
    /// Why an alert address isn't confirmed.
    ConfirmAlertAddressError { ConfirmationNotFound }
}

operation_error! {
    /// Why a key isn't created.
    CreateKeyError { UnknownApp }
}

operation_error! {
    /// Why a key isn't revoked.
    RevokeKeyError { KeyNotFound }
}

operation_error! {
    /// Why linking a provider's account doesn't start.
    LinkError { ProviderOff, SignInAgain }
}

operation_error! {
    /// Why an agent isn't disconnected.
    DisconnectAgentError { AgentNotFound }
}

operation_error! {
    /// Why a member isn't added.
    AddMemberError {
        MemberConflict, MembershipNeedsAcceptance, ProviderOff, GitHubAccountNotFound,
        GitHubUnavailable
    }
}

operation_error! {
    /// Why a member's role isn't changed.
    SetMemberRoleError { MemberNotFound, LastAdmin }
}

operation_error! {
    /// Why a member isn't removed.
    RemoveMemberError { MemberNotFound, LastAdmin }
}
