use serde::{Deserialize, Serialize};
pub use uuid::Uuid;

pub const ROUTE_VERSION: u16 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Target {
    #[serde(rename = "W")]
    Workspace,
    #[serde(rename = "N")]
    Legacy,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RouteTarget {
    pub target: Target,
    pub wid: Uuid,
}

/// Signed over the original bytes by the edge. No host or directory key is routable.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteEnvelope {
    pub version: u16,
    pub target: Target,
    pub wid: Uuid,
    /// Method and route template are bound to the authorization.
    pub route: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_version: Option<u64>,
    pub cut_epoch: u64,
    pub request_id: Uuid,
    /// Unix milliseconds.
    pub deadline: i64,
    pub nonce: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    Accepted,
    Sent,
    Rejected,
    Unknown,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryAck {
    pub source_key: String,
    pub receipt_id: String,
    pub state: DeliveryState,
}
