//! D18. Packets use a separate D02 key per link and direction.
use crate::internal::RouteTarget;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const RECEIVE: &str = "/internal/feishu/receive";
pub const CHANNEL_READY: &str = "/internal/feishu/channel-ready";

/// G challenges only the primary W. No secret, lease or bearer crosses the link.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChannelReady {
    pub app: String,
    pub connector: String,
    pub bot: String,
    pub open_id: String,
    pub identity: String,
    pub instance: String,
    pub core: String,
    pub version: i64,
    pub generation: uuid::Uuid,
    pub challenge: uuid::Uuid,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChannelStatus {
    pub app: String,
    pub version: i64,
    pub generation: uuid::Uuid,
    pub challenge: uuid::Uuid,
    pub ready: bool,
    pub binding: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedDelivery {
    pub scope: ChannelReady,
    pub binding: String,
    pub delivery: Delivery,
}
pub const REGISTER_SCAN: &str = "/internal/feishu/scan";
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScanRoute {
    pub digest: String,
    pub expires: i64,
}
pub const COMMAND: &str = "/internal/feishu/command";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Packet {
    pub envelope: String,
    pub signature: String,
    /// Exact UTF-8 JSON string bound to the nonce. Do not reserialize before verification.
    pub body: String,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Scope {
    pub app_id: String,
    pub tenant_key: String,
    pub chat_id: String,
    pub actor_open_id: String,
    pub group: bool,
    pub binding_version: i64,
    pub identity_version: i64,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Delivery {
    pub source_key: String,
    pub destination: RouteTarget,
    pub scope: Scope,
    pub message_id: String,
    pub kind: String,
    pub event: Value,
    pub digest: String,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Receipt {
    pub source_key: String,
    pub digest: String,
    pub receipt_id: String,
    #[serde(default)]
    pub response: Option<Value>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SendPart {
    pub source_key: String,
    pub scope: Scope,
    pub part: i64,
    pub uuid: String,
    pub operation: String,
    pub msg_type: String,
    pub target_id: Option<String>,
    pub content: String,
    pub inline: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(
    tag = "action",
    content = "value",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Command {
    Check(Scope),
    Read {
        scope: Scope,
        message_id: String,
        resource: Resource,
    },
    Send(SendPart),
    Upload {
        send: SendPart,
        base64: String,
    },
    Lookup(SendPart),
    Reconcile {
        send: SendPart,
        evidence: String,
        message_id: Option<String>,
        decision: String,
    },
}
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub state: String,
    pub message_id: Option<String>,
    pub evidence: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Reconciled {
    #[serde(flatten)]
    pub outcome: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_uuid: Option<String>,
}

/// Resource reads never accept a caller-provided URL or parent message ID.
#[derive(Serialize, Deserialize, Clone)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Resource {
    Quote,
    Sticker { key: String },
    Image { key: String, quoted: bool },
    Members { page: Option<String> },
}
