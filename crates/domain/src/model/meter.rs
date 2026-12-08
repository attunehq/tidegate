//! Meters: what a vendor charges for, counted in the vendor's own units.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::ids::{MeterId, Vendor, VendorMeter};

/// A meter's definition: the request to define one, and the response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", rename_all = "camelCase", deny_unknown_fields)]
pub struct MeterDefinition {
    /// The meter's id.
    pub id: MeterId,
    /// The vendor that charges for this meter, such as `openai`.
    pub vendor: Vendor,
    /// The vendor's own name for what this meter counts, used to match the vendor's usage
    /// reports.
    pub vendor_meter: VendorMeter,
}

crate::object_only!(MeterDefinition);
