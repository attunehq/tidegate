//! Reserving the cost of a call before making it, and settling it after.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::ids::ReservationId;
use crate::maps::{Labels, Quantities};
use crate::num::Timestamp;

/// A request to reserve quantities of one or more meters against every budget that counts them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct ReserveRequest {
    /// Chosen by the caller, so a retried reserve finds the reservation it already made.
    pub id: ReservationId,
    /// The estimated quantity of each meter the call charges.
    pub quantities: Quantities,
    /// Labels budgets can match, such as `member` or `job`. Required, though it may be empty.
    pub labels: Labels,
}

/// A request to settle a reservation at the actual quantities.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct SettleRequest {
    /// The reservation's id.
    pub id: ReservationId,
    /// The actual quantities, for exactly the meters the reservation charged.
    pub quantities: Quantities,
}

/// A granted reservation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Reservation {
    /// The reservation's id.
    pub id: ReservationId,
    /// When it was made.
    pub reserved_at: Timestamp,
}

/// A settled reservation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Settlement {
    /// The reservation's id.
    pub id: ReservationId,
    /// When it was settled.
    pub settled_at: Timestamp,
}

crate::object_only!(ReserveRequest);
crate::object_only!(SettleRequest);
