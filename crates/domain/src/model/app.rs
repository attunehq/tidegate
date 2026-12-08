//! Apps: the services or products whose spend is counted apart.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::ids::AppId;

/// One of the tenant's apps. A key may belong to one, and every reservation the key makes is
/// then that app's. The request to define one, and the response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct AppDefinition {
    /// The app's id.
    pub id: AppId,
}

crate::object_only!(AppDefinition);
