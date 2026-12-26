//! Canonical blocks shared by independent session and runner versions.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub type Object = Map<String, Value>;

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    Prompt,
    Steer,
    Supplement,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Content {
    Text {
        text: String,
    },
    Media(Media),
    ToolRequest(ToolCall),
    ToolResult(ToolResult),
    /// Lineage only, never rendered. Valid exclusively inside a range summary.
    SummaryRef {
        event_id: String,
    },
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Media {
    pub attachment_ref: String,
    pub mime: String,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    /// Stable across attempts, independent of a provider reusing a proposal id.
    pub call_id: String,
    pub provider_id: String,
    pub name: String,
    pub arguments: Object,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolOutcome {
    Succeeded,
    Failed,
    Rejected,
    Cancelled,
    /// No dispatch took place. Only valid for a rejected proposal in the same checkpoint.
    ValidationFailed,
    /// Core sealed the external call as non-replayable and supplied an explanation.
    Interrupted,
    Unknown,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResult {
    pub call_id: String,
    pub result: Value,
    pub outcome: ToolOutcome,
    #[serde(default)]
    pub media: Vec<Media>,
}
