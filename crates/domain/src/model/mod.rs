//! Every request and response the API carries, with the TypeScript model's names
//! and shapes.
//!
//! - Field order is the wire order: serde writes struct fields as declared, and tagged unions put
//!   `_tag` first.
//! - Responses always carry their nullable fields, as `null` when empty; no response field is
//!   skipped.
//! - Requests refuse unknown fields (`deny_unknown_fields`). A field that may be left out says what
//!   its absence means (`app` absent is no app; `environment` absent is production; a spend query's
//!   `filter` and `groupBy` absent are none), and `null` is accepted only where the TypeScript
//!   model accepted it.
//! - Every value inside is one of the checked types of [`crate::ids`], [`crate::num`], and
//!   [`crate::maps`], so a decoded request has kept every value rule.

pub mod access;
pub mod account;
pub mod alert;
pub mod app;
pub mod budget;
pub mod consent;
pub mod github;
pub mod groups;
pub mod history;
pub mod key;
pub mod member;
pub mod meter;
pub mod price;
pub mod reserve;
pub mod retention;
pub mod slack;
pub mod spend;

pub use access::Access;
pub use account::{
    Account, AccountOrganization, AccountPerson, AgentOrganization, ConnectedAgent, LinkStart,
    SignInProvider, SignInProviders,
};
pub use alert::{
    Alert, AlertAddress, AlertAddressConfirmation, AlertKind, AlertPreference, AlertSet,
    ConfirmedAlertAddress, Features, MAX_ALERTS, SetAlertAddress, SetAlertPreference, SetAlerts,
};
pub use app::AppDefinition;
pub use budget::{
    BudgetDefinition, BudgetFields, BudgetMeters, BudgetSpend, BudgetState, BudgetStatus,
    BudgetTotal, BudgetUnit, BudgetWindow, MAX_BUDGET_METERS, MeterSet, NewBudget, NewBudgetFields,
    RecordedBudget, SetLimit, SetName, SetStatus, Window, WindowLength,
};
pub use consent::{
    AuthorizationCheck, AuthorizationDecision, AuthorizationOutcome, AuthorizationRequest,
    ConsentClient, Decision,
};
pub use github::{
    ConnectGitHub, GitHubAccount, GitHubAccountKind, GitHubConnection, GitHubConnections,
    GitHubInstallation, GitHubJobCounts, GitHubSettings, MAX_RUNNER_METERS, RunnerMeters,
    UnpricedRunner,
};
pub use history::{
    Actor, Change, DeploymentEntry, HISTORY_PAGE, HistoryEntry, HistoryPage, SUBJECT, Through,
};
pub use key::{ApiKey, CreatedKey, KeyDescription, KeyRequest, KeyRole};
pub use member::{
    AddedMember, Addressee, Member, MemberDescription, MemberRequest, NewMember, Newcomer,
    PersonRole, SetRole,
};
pub use meter::MeterDefinition;
pub use price::{
    EffectivePrice, MAX_TIER_METERS, MAX_TIER_STEPS, Price, Rate, Step, Steps, TierMeters, Tiers,
};
pub use reserve::{
    Reservation, ReserveRequest, SettleRequest, Settlement, StoredLine, StoredReservation,
};
pub use retention::{Keep, Purged, Retention};
pub use slack::{
    ChannelAlerts, ChannelPosts, MAX_CHANNEL_CHOICES, NOTHING_POSTED, SlackChannel,
    SlackInstallStart, SlackProblem,
};
pub use spend::{
    Boundaries, GroupBy, MAX_PERIODS, SpendFilter, SpendGroupBy, SpendQuery, SpendReport, SpendRow,
};

/// Decodes a field that may be left out but may not be `null`: present means `Some`. With
/// `#[serde(default)]`, absence is `None`.
pub(crate) fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// Makes a request type decode only from a JSON object.
///
/// serde's derived `Deserialize` for a struct also accepts a sequence of its fields in order
/// (`["r1", {...}, {}]` for a reservation), and an internally tagged enum accepts one with its tag
/// first. A request object is never sent that way, and accepting it would let a typo through, so
/// each request type derives with `#[serde(remote = "Self")]`, which turns the derived
/// `deserialize` and `serialize` into inherent functions, and this macro implements the traits
/// over them: `Deserialize` reads only a map, then hands it to the derived decoding, which keeps
/// every field rule and `deny_unknown_fields`; `Serialize` is the derived one unchanged.
///
/// `object_only!(Type)` implements both traits; `object_only!(Type, deserialize)` only
/// `Deserialize`, for a type that derives no `Serialize`.
#[macro_export]
macro_rules! object_only {
    ($ty:ty) => {
        $crate::object_only!($ty, deserialize);

        impl ::serde::Serialize for $ty {
            fn serialize<S: ::serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                <$ty>::serialize(self, serializer)
            }
        }
    };
    ($ty:ty, deserialize) => {
        impl<'de> ::serde::Deserialize<'de> for $ty {
            fn deserialize<D: ::serde::Deserializer<'de>>(
                deserializer: D,
            ) -> Result<Self, D::Error> {
                struct Object;

                impl<'de> ::serde::de::Visitor<'de> for Object {
                    type Value = $ty;

                    fn expecting(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                        f.write_str("an object")
                    }

                    fn visit_map<A: ::serde::de::MapAccess<'de>>(
                        self,
                        map: A,
                    ) -> Result<$ty, A::Error> {
                        <$ty>::deserialize(::serde::de::value::MapAccessDeserializer::new(map))
                    }
                }

                deserializer.deserialize_map(Object)
            }
        }
    };
}
