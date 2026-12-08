//! What a caller may do in a tenant.

use serde::Serialize;
use utoipa::ToSchema;

use crate::access::CapabilityKind;

/// What the caller may do in the organization (`GET …/access`): each capability their role
/// there allows. A client shows each control by these, not by the name of the role.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct Access {
    /// The capabilities, each once, in a fixed order: read, spend, define, audit, keys, members,
    /// leave.
    pub capabilities: Vec<CapabilityKind>,
}
