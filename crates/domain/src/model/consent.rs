//! The consent page's API: checking an agent's OAuth authorization request, and the person's
//! decision on it.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::ids::{Param, TenantId};

/// An agent's authorization request, as it sent it to `/oauth/authorize`, which the consent page
/// hands on unchecked for the server to check. Each optional parameter may be absent or null,
/// which mean the same.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthorizationRequest {
    /// The agent's client id.
    pub client_id: Param,
    /// Where to send the person back.
    #[serde(default)]
    pub redirect_uri: Option<Param>,
    /// Must be `code`.
    #[serde(default)]
    pub response_type: Option<Param>,
    /// The PKCE challenge.
    #[serde(default)]
    pub code_challenge: Option<Param>,
    /// Must be `S256`.
    #[serde(default)]
    pub code_challenge_method: Option<Param>,
    /// The agent's state, handed back as is.
    #[serde(default)]
    pub state: Option<Param>,
    /// The resource the agent wants tokens for: Tidegate's MCP endpoint, if given.
    #[serde(default)]
    pub resource: Option<Param>,
}

/// The agent, as the consent page shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct ConsentClient {
    /// The name it registered with.
    pub name: String,
}

/// What the server makes of an authorization request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "_tag", rename_all_fields = "camelCase")]
pub enum AuthorizationCheck {
    /// The request may go ahead: the page asks the person.
    Valid {
        /// The agent.
        client: ConsentClient,
        /// Where the person will be sent back.
        redirect_uri: String,
    },
    /// The request can't go back to the agent; the page says why.
    Invalid {
        /// Why, for the person to read.
        message: String,
    },
    /// The page sends the person to the agent's address, with an error.
    Redirect {
        /// The address.
        to: String,
    },
}

/// What the server answers a decision with: the page sends the person on, or says why it can't.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "_tag")]
pub enum AuthorizationOutcome {
    /// The request can't go back to the agent; the page says why.
    Invalid {
        /// Why, for the person to read.
        message: String,
    },
    /// The page sends the person to the agent's address, with a code or an error.
    Redirect {
        /// The address.
        to: String,
    },
}

/// The person's answer: let the agent in to one of their organizations, or not.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", tag = "_tag", deny_unknown_fields)]
pub enum Decision {
    /// Let the agent act as the person in this organization.
    Allow {
        /// The organization.
        organization: TenantId,
    },
    /// Turn the agent away.
    // An empty struct variant, not a unit one, so `deny_unknown_fields` refuses extra keys in it.
    Deny {},
}

/// The consent page's decision on an authorization request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct AuthorizationDecision {
    /// The request, as the agent sent it.
    pub request: AuthorizationRequest,
    /// The person's answer.
    pub decision: Decision,
}

crate::object_only!(AuthorizationRequest);
crate::object_only!(Decision);
crate::object_only!(AuthorizationDecision);
