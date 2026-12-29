//! D19. Reply intents are local. Only SendPart crosses the G boundary.
use crate::domains::shared_feishu::Scope;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Serialize, Deserialize)]
pub struct Part {
    pub id: String,
    pub source_key: String,
    pub app_id: String,
    pub chat_id: String,
    pub conversation_id: String,
    pub root_id: Option<String>,
    pub job_id: Option<String>,
    pub content: String,
    pub part: i64,
    pub operation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    pub target_id: Option<String>,
    pub uuid: String,
    pub state: String,
    pub attempts: i64,
    pub subscription_id: Option<String>,
    pub subscription_version: Option<i64>,
    pub content_kind: Option<String>,
    pub scenario: String,
    pub actor_open_id: Option<String>,
    pub audience: String,
    pub inline: i64,
    pub msg_type: String,
    pub first_post_at: Option<i64>,
    pub binding: Option<Scope>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Reconcile {
    pub id: String,
    pub action: String,
    pub evidence: String,
    pub message_id: Option<String>,
    #[serde(default)]
    pub confirmed_not_delivered: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub instance_id: String,
    pub report_id: String,
    pub version: String,
    pub kind: String,
    pub scenario: Option<String>,
    pub trading_day: Option<String>,
    pub report_date: Option<String>,
    pub conversation_id: Option<String>,
    pub views: Vec<View>,
}
#[derive(Deserialize)]
pub struct View {
    pub audience: String,
    pub content: String,
    pub verified: bool,
}
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Query {
    pub id: String,
    pub chat: String,
    pub limit: Option<String>,
    pub v: Option<String>,
}
#[derive(Deserialize)]
pub struct Inbound {
    pub app_id: String,
    pub chat_id: String,
    pub chat_type: String,
    pub sender_open_id: String,
    pub message_id: String,
    pub payload: String,
    pub binding: Option<Scope>,
    pub attempts: i64,
}
pub struct Approval {
    pub id: String,
    pub digest: String,
    pub task: String,
    pub label: String,
    pub app_only: bool,
}
pub struct Flow {
    pub kind: String,
    pub owner: String,
    pub generation: uuid::Uuid,
    pub attempt: uuid::Uuid,
    pub payload: Option<Value>,
    pub expires: Option<i64>,
}
#[derive(Clone)]
pub enum Step {
    Wait {
        payload: Value,
        url: Option<String>,
        until: i64,
        delay: i64,
    },
    Registered {
        app: String,
        secret: String,
        brand: String,
        owner: Option<String>,
    },
    Authorized {
        actor: String,
        grant: Value,
    },
}
