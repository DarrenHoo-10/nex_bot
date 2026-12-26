use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Removed {
    pub epoch: i64,
    pub ids: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Retention {
    pub since: i64,
    pub tasks: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub cursor: i64,
    pub privacy_epoch: i64,
    pub core_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_core_id: Option<String>,
    pub boot_id: Uuid,
    pub revision: i64,
    pub at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_retention: Option<Retention>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub removed: Vec<Removed>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset: Option<bool>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Delta {
    pub task_id: String,
    pub offset: u64,
    pub text: String,
}
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Query {
    pub bot: String,
    pub bot_id: String,
    pub conversation_id: String,
    pub incremental: String,
    pub view: String,
    pub page: String,
    pub resources: String,
    pub after: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Binding {
    pub target: Uuid,
    pub version: Uuid,
    pub hashes: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Apns,
    Activity,
    Android,
    Web,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct PushRef {
    pub channel: Channel,
    pub version: Uuid,
    pub digest: String,
    pub event: String,
    pub expires_ms: i64,
}
