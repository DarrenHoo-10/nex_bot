//! HTTP DTOs preserve omitted fields and nullable receipts.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct History {
    pub bot: String,
    pub conversation: String,
    pub conversation_id: Option<String>,
    pub view: Option<String>,
    pub before: Option<String>,
    pub after: Option<String>,
    pub at: Option<String>,
    pub around: Option<String>,
    pub q: String,
}

#[derive(Deserialize, Serialize, Default, Clone)]
#[serde(default, rename_all = "camelCase")]
pub struct Topic {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub new_conversation: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_context: Option<serde_json::Map<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audience: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<Value>,
}
impl Topic {
    pub fn requested(&self) -> bool {
        self.new_conversation || self.conversation_id.as_ref().is_some_and(|s| !s.is_empty())
    }
}
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Sent {
    pub task_id: Option<String>,
    pub conversation_id: String,
    pub message_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued: Option<bool>,
}

#[derive(Clone, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Selection {
    pub bot_id: Option<String>,
    pub group_id: Option<String>,
    pub message_ids: Vec<String>,
    pub client_id: String,
    pub target_bot_id: Option<String>,
    pub target_group_id: Option<String>,
    pub target_conversation_id: Option<String>,
    pub mode: String,
}
