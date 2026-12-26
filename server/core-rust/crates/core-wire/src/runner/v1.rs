//! Length-prefixed JSON. The pipe owner binds workspace, run and generation.
pub use crate::content::{Content, Delivery, Media, Object, ToolCall, ToolOutcome, ToolResult};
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
    StartRun(Box<StartRun>),
    AddInput(Input),
    ToolResult(ToolResult),
    ToolPending {
        call_id: String,
        state: PendingState,
    },
    Cancel {
        reason: CancelReason,
    },
    Ack {
        seq: u64,
        committed_through: u64,
    },
    Ping {
        nonce: u64,
    },
    Pong {
        nonce: u64,
    },
    ModelPermitRequest {
        model: String,
        max_tokens: u32,
        purpose: Purpose,
    },
    ModelPermit {
        invoke_id: String,
        system_prompt: String,
        volatile_prompt: String,
        credential: String,
        expires_at: i64,
    },
    ToolIntent {
        entry_id: String,
        proposal: ToolCall,
        mapped_arguments: Option<Object>,
    },
    /// Never dispatch again on recovery. Only look up the existing receipt.
    ToolLookup {
        call_id: String,
    },
    ExtensionToolTrace(ExtensionToolTrace),
    MediaRead {
        attachment_ref: String,
        offset: u64,
        limit: u32,
    },
    MediaChunk {
        offset: u64,
        data: String,
        eof: bool,
    },
    HandoverContext {
        covered_ids: Vec<String>,
    },
    HandoverInfo(HandoverInfo),
    HandoverDiscard,
    Compact(Box<Compact>),
    Activated {
        summary: String,
        checkpoint: String,
        episode: Option<String>,
    },
    TextDelta {
        offset: u64,
        text: String,
    },
    Checkpoint(Checkpoint),
    Usage(Usage),
    Finish {
        output: Vec<Content>,
        consumed_input_ids: Vec<String>,
        progress_length: u64,
    },
    /// With requestId: an RPC was refused. Without it: terminal worker failure.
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
    Disconnected,
    HeartbeatTimeout,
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
    pub conversation_id: String,
    pub task_id: Option<String>,
    pub mode: Mode,
    pub maintain_reason: Option<MaintainReason>,
    pub task_input_ids: Vec<String>,
    pub inputs: Vec<Input>,
    pub tools: Vec<ToolDefinition>,
    pub broker_only: bool,
    pub policy_ref: String,
    pub provider: String,
    pub endpoint: String,
    pub model: String,
    pub system_prompt: String,
    pub volatile_prompt: String,
    pub context_window: u32,
    pub max_output_tokens: u32,
    pub reasoning: Option<Reasoning>,
    pub image_input: bool,
    pub context_budget: Option<u32>,
    pub calibration: Option<f64>,
    pub calibration_trusted: bool,
    pub blocked: Vec<String>,
    pub opening_gap: Option<OpeningGap>,
    pub prepared_handover: Option<PreparedHandover>,
    pub handover_idle_timeout_ms: Option<u64>,
    pub handover_total_timeout_ms: Option<u64>,
    pub handover_extended_timeout_ms: Option<u64>,
    pub restrict_private_network: bool,
    pub allowed_private_model_hosts: Vec<String>,
    /// The preceding full checkpoint carries history, branch and summary heads.
    pub committed_through: u64,
    pub deadline: i64,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Answer,
    Maintain,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaintainReason {
    Budget,
    Prepare,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reasoning {
    Off,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpeningGap {
    pub input_id: String,
    pub gap_ms: u64,
    pub topic: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Input {
    pub event_id: String,
    pub seq: u64,
    pub request_hash: String,
    pub delivery: Delivery,
    pub content: Vec<Content>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Object,
}

#[derive(Clone, Copy, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum PendingState {
    Approval,
    Executing,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(
    tag = "phase",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ExtensionToolTrace {
    Start {
        entry_id: String,
        proposal: ToolCall,
    },
    End {
        result: ToolResult,
    },
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    Answer,
    Compact,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelStatus {
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub invoke_id: String,
    pub purpose: Purpose,
    pub status: ModelStatus,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub estimated_tokens: Option<u64>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedHandover {
    pub first_entry: String,
    pub last_entry: String,
    pub started_at: i64,
    pub ended_at: i64,
    pub body: String,
    pub created_at: i64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobReport {
    #[serde(rename = "ref")]
    pub source: String,
    pub job_id: String,
    pub title: String,
    pub state: String,
    pub reported_at: i64,
    pub summary: String,
    pub detail: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoverInfo {
    pub working_note: Option<String>,
    pub job_reports: Vec<JobReport>,
    pub notes_snapshot: std::collections::BTreeMap<String, i64>,
    pub gathered_at: i64,
    pub entry_index: Vec<String>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactMode {
    Prepare,
    Activate,
    ActivatePrepared,
    RecordFailure,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Compact {
    pub compact_mode: CompactMode,
    pub first_entry: String,
    pub last_entry: String,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub gathered_at: Option<i64>,
    pub is_episode_boundary: Option<bool>,
    pub context_tokens: Option<u64>,
    pub original_tokens: Option<u64>,
    pub text: Option<String>,
    /// References Usage so the receipt cannot disagree with the handover.
    pub invoke_id: Option<String>,
    pub notes_snapshot: Option<std::collections::BTreeMap<String, i64>>,
    pub duration_ms: Option<u64>,
}

/// Ordered, zero-based parts. data is standard padded Base64 of a slice of
/// the original UTF-8 session/v1 Snapshot JSON. SHA-256 (lowercase hex) and
/// totalBytes cover the concatenated decoded bytes before any JSON parsing.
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
    pub data: String,
}
