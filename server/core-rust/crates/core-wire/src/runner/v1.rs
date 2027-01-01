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
    Initialized,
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
    },
    /// Never dispatch again on recovery. Only look up the existing receipt.
    ToolLookup {
        call_id: String,
    },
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        maintenance_outcome: Option<MaintenanceOutcome>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_estimate: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_window: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prepared_deferred_reason: Option<String>,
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
    ContextOverflow,
    CompactionFailed,
    ServiceBusy,
    EndpointNotFound,
    AuthFailed,
    RateLimited,
    NetworkBlocked,
    InvalidConfig,
    PermitDenied,
    ModelTimeout,
    DnsFailure,
    TlsFailure,
    ConnectionRefused,
    ConnectionReset,
    InvalidPort,
    ProviderError,
    InvalidRequest,
    Truncated,
    InvalidSummary,
    SummaryTooLong,
    MediaUnavailable,
    UnknownEffect,
    Internal,
    Disconnected,
    HandshakeTimeout,
    HeartbeatTimeout,
    WriteTimeout,
    ConsumerTimeout,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub session_versions: Vec<u16>,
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
        if self.major != VERSION || !self.session_versions.contains(&1) {
            return Err(FailureCode::UnsupportedVersion);
        }
        if self
            .required
            .iter()
            .any(|s| !supported.contains(&s.as_str()))
        {
            return Err(FailureCode::UnsupportedCapability);
        }
        if self.max_frame_bytes < 65536 || self.max_frame_bytes as usize > MAX_FRAME_BYTES {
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
    pub api_protocol: ApiProtocol,
    pub auth_scheme: AuthScheme,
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
    pub blocked_ranges: Vec<BlockedRange>,
    pub opening_gap: Option<OpeningGap>,
    pub prepared_handover: Option<PreparedHandover>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_state: Option<CompactionState>,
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
    pub prompt_snippet: Option<String>,
    #[serde(default)]
    pub prompt_guidelines: Vec<String>,
}

#[derive(Clone, Copy, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum PendingState {
    Approval,
    Executing,
    Settled,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_valid_text_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_prep_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty_heartbeat_count: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaintenanceOutcomeKind {
    Succeeded,
    LocalOnly,
    NotNeeded,
    Interrupted,
    RetryableFailure,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceOutcome {
    pub status: MaintenanceOutcomeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_class: Option<String>,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_tokens: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionCooldown {
    pub checkpoint_id: String,
    pub strategy: String,
    pub attempts: u32,
    pub max_attempts: u32,
    pub next_at: i64,
    pub batch_scale_pct: u32,
    pub exhausted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_class: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SummarySegment {
    pub id: String,
    pub index: u32,
    pub first_entry: String,
    pub last_entry: String,
    pub started_at: i64,
    pub ended_at: i64,
    pub original_tokens: u64,
    pub summary_tokens: u64,
    pub body: String,
    #[serde(default)]
    pub archived: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheTelemetry {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    pub known_samples: u32,
    pub cache_hit_samples: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_cache_read_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_cache_read_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_answer_at: Option<i64>,
    #[serde(default)]
    pub model_or_route_changed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checkpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared_first_entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared_last_entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared_body: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prepared_segments: Vec<SummarySegment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_revision: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_telemetry: Option<CacheTelemetry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown: Option<CompactionCooldown>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit_topic_boundary_entry: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedHandover {
    /// A preparation is a virtual child of the snapshot's selected tip.
    #[serde(default)]
    pub branch_head: String,
    #[serde(default)]
    pub history_through: u64,
    #[serde(default)]
    pub privacy_epoch: u64,
    pub first_entry: String,
    pub last_entry: String,
    pub started_at: i64,
    pub ended_at: i64,
    pub body: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<SummarySegment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_revision: Option<i64>,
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

/// Only structured timing and an allowlisted stage cross the runner boundary.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactStage {
    Stream,
    FirstTextTimeout,
    IdleTimeout,
    TotalTimeout,
    Finish,
    Segment,
    Merge,
    Coverage,
    Reduction,
}
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactTrace {
    pub stage: CompactStage,
    pub first_text_ms: Option<u64>,
    pub stream_ms: Option<u64>,
    pub elapsed_ms: u64,
    pub limit_ms: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Compact {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_trace: Option<CompactTrace>,
    // Only the supervisor can construct a proof. No field in an incoming
    // Compact frame participates in this decision.
    #[serde(skip)]
    pub branch_head: String,
    #[serde(skip)]
    pub history_through: u64,
    #[serde(skip)]
    pub privacy_epoch: u64,
    pub compact_mode: CompactMode,
    pub failure: Option<FailureCode>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_scale_pct: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<SummarySegment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_revision: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_reason: Option<String>,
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
    pub page: u32,
    pub last_page: bool,
    pub part: u32,
    pub parts: u32,
    pub total_bytes: u64,
    pub digest: String,
    pub data: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiProtocol {
    OpenaiCompletions,
    AnthropicMessages,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthScheme {
    Bearer,
    XApiKey,
    AnthropicOauth,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockedRange {
    pub first_entry: String,
    pub last_entry: String,
}

impl FailureCode {
    /// Only for retry planning after the Core has reconciled external effects.
    pub fn transient(self) -> bool {
        matches!(
            self,
            Self::ServiceBusy
                | Self::RateLimited
                | Self::ModelTimeout
                | Self::DnsFailure
                | Self::ConnectionRefused
                | Self::ConnectionReset
                | Self::ProviderError
                | Self::Disconnected
                | Self::HandshakeTimeout
                | Self::WriteTimeout
                | Self::ConsumerTimeout
                | Self::HeartbeatTimeout
                | Self::ModelUnavailable
        )
    }
}
