//! Length-prefixed JSON. The pipe owner binds workspace, run and generation.
pub use crate::content::{Content, Object, ToolCall, ToolResult};
use serde::{Deserialize, Serialize};

pub const VERSION: u16 = 1;
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Frame {
    pub v: u16,
    pub run: String,
    pub generation: u64,
    pub seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(flatten)]
    pub message: Message,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all_fields = "camelCase")]
pub enum Message {
    Hello(Capabilities),
    Ready(Capabilities),
    StartRun(StartRun),
    AddInput(Input),
    ToolResult(ToolResult),
    Cancel {
        reason: CancelReason,
    },
    Ack {
        seq: u64,
        committed_through: u64,
    },
    ModelPermitRequest {
        model: String,
        max_tokens: u32,
    },
    ModelPermit {
        allowed: bool,
        permit_ref: Option<String>,
    },
    ToolIntent(ToolCall),
    TextDelta {
        offset: u64,
        text: String,
    },
    Checkpoint(Checkpoint),
    Usage {
        input_tokens: u64,
        output_tokens: u64,
    },
    Finish {
        output: Vec<Content>,
    },
    Failure {
        code: FailureCode,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelReason {
    User,
    Deadline,
    Shutdown,
    Revoked,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureCode {
    UnsupportedVersion,
    UnsupportedCapability,
    InvalidFrame,
    SequenceGap,
    LimitExceeded,
    Cancelled,
    ModelUnavailable,
    UnknownEffect,
    Internal,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub major: u16,
    pub minor: u16,
    pub engine: String,
    pub content_types: Vec<String>,
    pub tools: Vec<String>,
    pub context_tokens: u32,
    pub max_frame_bytes: u32,
    pub compression: bool,
    pub streaming: bool,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub required: Vec<String>,
}

impl Capabilities {
    pub fn check(&self, supported: &[&str]) -> Result<(), FailureCode> {
        if self.major != VERSION {
            return Err(FailureCode::UnsupportedVersion);
        }
        if self
            .required
            .iter()
            .any(|s| !supported.contains(&s.as_str()))
        {
            return Err(FailureCode::UnsupportedCapability);
        }
        if self.max_frame_bytes == 0 || self.max_frame_bytes as usize > MAX_FRAME_BYTES {
            return Err(FailureCode::LimitExceeded);
        }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartRun {
    pub history: Vec<Input>,
    pub tools: Vec<ToolDefinition>,
    pub policy_ref: String,
    pub model: String,
    pub committed_through: u64,
    pub deadline: i64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Input {
    pub event_id: String,
    pub role: Role,
    pub content: Vec<Content>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Object,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Checkpoint {
    pub checkpoint_id: String,
    pub through: u64,
    pub base_id: Option<String>,
    pub part: u32,
    pub parts: u32,
    pub total_bytes: u64,
    pub digest: String,
    pub messages: Vec<Input>,
    pub pending_call_ids: Vec<String>,
}
