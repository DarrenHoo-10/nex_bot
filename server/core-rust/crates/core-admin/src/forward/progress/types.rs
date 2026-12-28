//! Domain types, deterministic batch identity, sanitized errors, and
//! secret-free status summaries for the forward-migration progress book.
use super::super::{Checkpoint, Source, Watermark};
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

pub type Result<T> = std::result::Result<T, ProgressError>;

/// Closed domain error type. Static messages never expose filesystem paths,
/// SQL statements, primary keys, tokens, credentials, or user content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressError {
    InvalidInput,
    UnsafeStorage,
    StorageIo,
    NotFound,
    AlreadyInitialized,
    CasConflict,
    StaleGeneration,
    CrossAccountConflict,
    TargetMismatch,
    BaselineRequired,
    BaselineAlreadyConfirmed,
    BatchInFlight,
    DuplicateBatch,
    OutOfOrder,
    BehindFloor,
    AheadOfHead,
    ReceiptConflict,
    Paused,
    NeedsRebuildRequired,
}

impl fmt::Display for ProgressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::InvalidInput => "invalid forward progress input",
            Self::UnsafeStorage => "unsafe or incompatible progress database storage",
            Self::StorageIo => "progress database storage operation failed",
            Self::NotFound => "forward progress stream or batch not found",
            Self::AlreadyInitialized => "forward progress stream already initialized",
            Self::CasConflict => "forward progress state version mismatch",
            Self::StaleGeneration => "forward progress generation is stale or superseded",
            Self::CrossAccountConflict => "cross-account or cross-target binding conflict",
            Self::TargetMismatch => "target workspace id does not match bound stream",
            Self::BaselineRequired => "initial baseline must be target-confirmed first",
            Self::BaselineAlreadyConfirmed => "baseline already confirmed for this generation",
            Self::BatchInFlight => "another batch is already in flight for this stream",
            Self::DuplicateBatch => "batch has already been target-confirmed",
            Self::OutOfOrder => "batch checkpoint is out of order with confirmed position",
            Self::BehindFloor => "confirmed cursor fell behind source floor; rebuild required",
            Self::AheadOfHead => "confirmed cursor exceeds observed source head; rebuild required",
            Self::ReceiptConflict => "conflicting receipt for an already-confirmed batch",
            Self::Paused => "forward progress stream is paused",
            Self::NeedsRebuildRequired => {
                "forward progress stream requires rebuild with a new generation"
            }
        };
        f.write_str(msg)
    }
}

impl std::error::Error for ProgressError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncStatus {
    Initialized,
    Ready,
    BatchStaged,
    RetryWait,
    Paused,
    NeedsRebuild,
    Superseded,
}

impl SyncStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Initialized => "initialized",
            Self::Ready => "ready",
            Self::BatchStaged => "batch_staged",
            Self::RetryWait => "retry_wait",
            Self::Paused => "paused",
            Self::NeedsRebuild => "needs_rebuild",
            Self::Superseded => "superseded",
        }
    }

    pub(super) fn parse(raw: &str) -> Result<Self> {
        match raw {
            "initialized" => Ok(Self::Initialized),
            "ready" => Ok(Self::Ready),
            "batch_staged" => Ok(Self::BatchStaged),
            "retry_wait" => Ok(Self::RetryWait),
            "paused" => Ok(Self::Paused),
            "needs_rebuild" => Ok(Self::NeedsRebuild),
            "superseded" => Ok(Self::Superseded),
            _ => Err(ProgressError::UnsafeStorage),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceState {
    Active,
    Overflow,
    Paused,
}

impl SourceState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Overflow => "overflow",
            Self::Paused => "paused",
        }
    }

    pub(super) fn parse(raw: &str) -> Result<Self> {
        match raw {
            "active" => Ok(Self::Active),
            "overflow" => Ok(Self::Overflow),
            "paused" => Ok(Self::Paused),
            _ => Err(ProgressError::UnsafeStorage),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchKind {
    Baseline,
    Incremental,
}

impl BatchKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Incremental => "incremental",
        }
    }

    pub(super) fn parse(raw: &str) -> Result<Self> {
        match raw {
            "baseline" => Ok(Self::Baseline),
            "incremental" => Ok(Self::Incremental),
            _ => Err(ProgressError::UnsafeStorage),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchStatus {
    Staged,
    RetryWait,
    Recovering,
    Confirmed,
    Abandoned,
}

impl BatchStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Staged => "staged",
            Self::RetryWait => "retry_wait",
            Self::Recovering => "recovering",
            Self::Confirmed => "confirmed",
            Self::Abandoned => "abandoned",
        }
    }

    pub(super) fn parse(raw: &str) -> Result<Self> {
        match raw {
            "staged" => Ok(Self::Staged),
            "retry_wait" => Ok(Self::RetryWait),
            "recovering" => Ok(Self::Recovering),
            "confirmed" => Ok(Self::Confirmed),
            "abandoned" => Ok(Self::Abandoned),
            _ => Err(ProgressError::UnsafeStorage),
        }
    }

    pub fn is_open(self) -> bool {
        matches!(self, Self::Staged | Self::RetryWait | Self::Recovering)
    }
}

/// Closed anomaly classification stored in the progress book and exported in
/// CLI summaries. Never holds raw paths, SQL, primary keys, or business data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnomalyCode {
    SourceOverflow,
    SourcePaused,
    SchemaChanged,
    BehindFloor,
    AheadOfHead,
    SequenceDiscontinuity,
    SnapshotConflict,
    TargetTransientFailure,
    TargetRejectedBatch,
    CrashRecoveredInflight,
    OperatorRequestedRebuild,
}

impl AnomalyCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SourceOverflow => "source_overflow",
            Self::SourcePaused => "source_paused",
            Self::SchemaChanged => "schema_changed",
            Self::BehindFloor => "behind_floor",
            Self::AheadOfHead => "ahead_of_head",
            Self::SequenceDiscontinuity => "sequence_discontinuity",
            Self::SnapshotConflict => "snapshot_conflict",
            Self::TargetTransientFailure => "target_transient_failure",
            Self::TargetRejectedBatch => "target_rejected_batch",
            Self::CrashRecoveredInflight => "crash_recovered_inflight",
            Self::OperatorRequestedRebuild => "operator_requested_rebuild",
        }
    }

    pub(super) fn parse(raw: &str) -> Result<Self> {
        match raw {
            "source_overflow" => Ok(Self::SourceOverflow),
            "source_paused" => Ok(Self::SourcePaused),
            "schema_changed" => Ok(Self::SchemaChanged),
            "behind_floor" => Ok(Self::BehindFloor),
            "ahead_of_head" => Ok(Self::AheadOfHead),
            "sequence_discontinuity" => Ok(Self::SequenceDiscontinuity),
            "snapshot_conflict" => Ok(Self::SnapshotConflict),
            "target_transient_failure" => Ok(Self::TargetTransientFailure),
            "target_rejected_batch" => Ok(Self::TargetRejectedBatch),
            "crash_recovered_inflight" => Ok(Self::CrashRecoveredInflight),
            "operator_requested_rebuild" => Ok(Self::OperatorRequestedRebuild),
            _ => Err(ProgressError::UnsafeStorage),
        }
    }
}

/// Derives the canonical 64-char lowercase hex `workspace_key` from verified
/// `(issuer, subject)`, matching `sha256(UTF8(JSON.stringify([issuer, subject])))`.
pub fn derive_workspace_key(issuer: &str, subject: &str) -> Result<String> {
    if issuer.trim().is_empty()
        || subject.trim().is_empty()
        || issuer.chars().any(char::is_control)
        || subject.chars().any(char::is_control)
    {
        return Err(ProgressError::InvalidInput);
    }
    let encoded =
        serde_json::to_vec(&(issuer, subject)).map_err(|_| ProgressError::InvalidInput)?;
    Ok(sha256_hex(&encoded))
}

pub fn valid_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let raw = digest(&SHA256, bytes);
    let mut out = String::with_capacity(64);
    for b in raw.as_ref() {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Computes the deterministic, immutable 64-char lowercase hex `batch_id`
/// bound to the verified account, generation, target `wid`, batch kind,
/// base/target checkpoints, schema versions, and payload digest.
pub fn compute_batch_id(
    workspace_key: &str,
    generation: &str,
    target_wid: Uuid,
    kind: BatchKind,
    base_checkpoint: Option<&Checkpoint>,
    target_checkpoint: &Checkpoint,
    payload_digest: &str,
) -> Result<String> {
    if !valid_hex(workspace_key, 64)
        || !valid_hex(generation, 32)
        || target_wid.is_nil()
        || !target_checkpoint.valid()
        || target_checkpoint.core.workspace_key != workspace_key
        || target_checkpoint.core.generation != generation
        || !valid_hex(payload_digest, 64)
    {
        return Err(ProgressError::InvalidInput);
    }
    let base_pair = match (kind, base_checkpoint) {
        (BatchKind::Baseline, None) => None,
        (BatchKind::Incremental, Some(base)) => {
            if !base.valid()
                || base.core.workspace_key != workspace_key
                || base.core.generation != generation
            {
                return Err(ProgressError::InvalidInput);
            }
            Some((
                base.core.schema_version,
                base.core.seq,
                base.runtime.schema_version,
                base.runtime.seq,
            ))
        }
        _ => return Err(ProgressError::InvalidInput),
    };
    let canonical = serde_json::json!([
        1_u8,
        workspace_key,
        generation,
        target_wid.to_string(),
        kind.as_str(),
        base_pair,
        [
            target_checkpoint.core.schema_version,
            target_checkpoint.core.seq,
            target_checkpoint.runtime.schema_version,
            target_checkpoint.runtime.seq,
        ],
        payload_digest,
    ]);
    let bytes = serde_json::to_vec(&canonical).map_err(|_| ProgressError::InvalidInput)?;
    Ok(sha256_hex(&bytes))
}

#[derive(Clone, PartialEq, Eq)]
pub struct InitStreamRequest {
    pub workspace_key: String,
    pub generation: String,
    pub target_wid: Uuid,
    pub now_ms: i64,
}

impl InitStreamRequest {
    pub(super) fn validate(&self) -> Result<()> {
        if !valid_hex(&self.workspace_key, 64)
            || !valid_hex(&self.generation, 32)
            || self.target_wid.is_nil()
            || self.now_ms <= 0
        {
            return Err(ProgressError::InvalidInput);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedSource {
    pub schema_version: i64,
    pub floor: i64,
    pub head: i64,
    pub state: SourceState,
}

impl ObservedSource {
    pub(super) fn valid(&self) -> bool {
        self.schema_version >= 0 && self.floor >= 0 && self.head >= self.floor
    }
}

/// Source-side CDC metadata observation for both `core` and `runtime`.
/// Recording an observation NEVER advances confirmed target watermarks.
#[derive(Clone, PartialEq, Eq)]
pub struct SourceObservation {
    pub workspace_key: String,
    pub generation: String,
    pub core: ObservedSource,
    pub runtime: ObservedSource,
    pub observed_at_ms: i64,
    pub expected_version: Option<i64>,
}

impl SourceObservation {
    pub(super) fn validate(&self) -> Result<()> {
        if !valid_hex(&self.workspace_key, 64)
            || !valid_hex(&self.generation, 32)
            || !self.core.valid()
            || !self.runtime.valid()
            || self.observed_at_ms <= 0
            || self.expected_version.is_some_and(|v| v <= 0)
        {
            return Err(ProgressError::InvalidInput);
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct StageBatchRequest {
    pub workspace_key: String,
    pub generation: String,
    pub target_wid: Uuid,
    pub kind: BatchKind,
    pub base_checkpoint: Option<Checkpoint>,
    pub target_checkpoint: Checkpoint,
    pub payload_digest: String,
    pub event_count: i64,
    pub expected_version: i64,
    pub now_ms: i64,
}

impl StageBatchRequest {
    pub(super) fn validate(&self) -> Result<String> {
        if self.event_count < 0 || self.expected_version <= 0 || self.now_ms <= 0 {
            return Err(ProgressError::InvalidInput);
        }
        compute_batch_id(
            &self.workspace_key,
            &self.generation,
            self.target_wid,
            self.kind,
            self.base_checkpoint.as_ref(),
            &self.target_checkpoint,
            &self.payload_digest,
        )
    }
}

/// Verifiable target-side durable commit proof supplied only after the target
/// PG transaction has actually committed. Local staging or source reading
/// cannot construct or substitute for a confirmed target receipt.
#[derive(Clone, PartialEq, Eq)]
pub struct TargetCommitProof {
    pub workspace_key: String,
    pub generation: String,
    pub target_wid: Uuid,
    pub batch_id: String,
    pub target_checkpoint: Checkpoint,
    pub payload_digest: String,
    pub target_commit_receipt: String,
    pub committed_at_ms: i64,
    pub expected_version: Option<i64>,
}

impl TargetCommitProof {
    pub(super) fn validate(&self) -> Result<()> {
        if !valid_hex(&self.workspace_key, 64)
            || !valid_hex(&self.generation, 32)
            || self.target_wid.is_nil()
            || !valid_hex(&self.batch_id, 64)
            || !self.target_checkpoint.valid()
            || self.target_checkpoint.core.workspace_key != self.workspace_key
            || self.target_checkpoint.core.generation != self.generation
            || !valid_hex(&self.payload_digest, 64)
            || !valid_hex(&self.target_commit_receipt, 64)
            || self.committed_at_ms <= 0
            || self.expected_version.is_some_and(|v| v <= 0)
        {
            return Err(ProgressError::InvalidInput);
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct BatchFailureRequest {
    pub workspace_key: String,
    pub generation: String,
    pub batch_id: String,
    pub anomaly: AnomalyCode,
    pub fatal: bool,
    pub next_retry_at_ms: Option<i64>,
    pub expected_version: i64,
    pub now_ms: i64,
}

impl BatchFailureRequest {
    pub(super) fn validate(&self) -> Result<()> {
        if !valid_hex(&self.workspace_key, 64)
            || !valid_hex(&self.generation, 32)
            || !valid_hex(&self.batch_id, 64)
            || self.expected_version <= 0
            || self.now_ms <= 0
            || self.next_retry_at_ms.is_some_and(|t| t <= 0)
        {
            return Err(ProgressError::InvalidInput);
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct StagedBatch {
    pub batch_id: String,
    pub kind: BatchKind,
    pub status: BatchStatus,
    pub base_checkpoint: Option<Checkpoint>,
    pub target_checkpoint: Checkpoint,
    pub payload_digest: String,
    pub event_count: i64,
    pub attempts: i64,
    pub idempotent_reuse: bool,
    pub summary: ProgressSummary,
}

#[derive(Clone, PartialEq, Eq)]
pub enum ConfirmOutcome {
    Confirmed(ProgressSummary),
    AlreadyConfirmed(ProgressSummary),
}

impl ConfirmOutcome {
    pub fn summary(&self) -> &ProgressSummary {
        match self {
            Self::Confirmed(s) | Self::AlreadyConfirmed(s) => s,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct InFlightBatch {
    pub batch_id: String,
    pub kind: BatchKind,
    pub status: BatchStatus,
    pub target_wid: Uuid,
    pub base_checkpoint: Option<Checkpoint>,
    pub target_checkpoint: Checkpoint,
    pub payload_digest: String,
    pub event_count: i64,
    pub attempts: i64,
    pub staged_at_ms: i64,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ConfirmedBatchRecord {
    pub workspace_key: String,
    pub generation: String,
    pub target_wid: Uuid,
    pub batch_id: String,
    pub base_checkpoint: Option<Checkpoint>,
    pub target_checkpoint: Checkpoint,
    pub payload_digest: String,
    pub target_commit_receipt: String,
    pub confirmed_at_ms: i64,
    pub state_version: i64,
}

#[derive(Clone, PartialEq, Eq)]
pub struct RecoveryReport {
    pub recovered_batch: Option<InFlightBatch>,
    pub summary: ProgressSummary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointSummary {
    pub core_schema_version: i64,
    pub core_seq: i64,
    pub runtime_schema_version: i64,
    pub runtime_seq: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklogSummary {
    pub core_events: i64,
    pub runtime_events: i64,
    pub total_events: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchSummary {
    pub batch_id: String,
    pub kind: BatchKind,
    pub status: BatchStatus,
    pub target_core_seq: i64,
    pub target_runtime_seq: i64,
    pub event_count: i64,
    pub attempts: i64,
    pub staged_at_ms: i64,
}

/// Redacted, CLI-ready status summary. Contains only control metadata,
/// watermarks, lag/backlog, batch digests, and closed anomaly codes — never
/// credentials, filesystem paths, SQL, primary keys, or business text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressSummary {
    pub workspace_key: String,
    pub generation: String,
    pub target_wid: Uuid,
    pub status: SyncStatus,
    pub state_version: i64,
    pub baseline_confirmed: bool,
    pub baseline_checkpoint: Option<CheckpointSummary>,
    pub confirmed_checkpoint: Option<CheckpointSummary>,
    pub observed_core: Option<ObservedSource>,
    pub observed_runtime: Option<ObservedSource>,
    pub observed_at_ms: Option<i64>,
    pub backlog: Option<BacklogSummary>,
    pub lag_ms: Option<i64>,
    pub in_flight_batch: Option<BatchSummary>,
    pub last_confirmed_batch_id: Option<String>,
    pub last_confirmed_at_ms: Option<i64>,
    pub confirmed_batches: i64,
    pub retry_count: i64,
    pub next_retry_at_ms: Option<i64>,
    pub recovery_count: i64,
    pub last_anomaly: Option<AnomalyCode>,
    pub needs_rebuild: bool,
    pub updated_at_ms: i64,
}

pub(super) fn checkpoint_from_parts(
    workspace_key: &str,
    generation: &str,
    core_schema: i64,
    core_seq: i64,
    runtime_schema: i64,
    runtime_seq: i64,
) -> Checkpoint {
    Checkpoint {
        core: Watermark {
            source: Source::Core,
            workspace_key: workspace_key.to_owned(),
            generation: generation.to_owned(),
            schema_version: core_schema,
            seq: core_seq,
        },
        runtime: Watermark {
            source: Source::Runtime,
            workspace_key: workspace_key.to_owned(),
            generation: generation.to_owned(),
            schema_version: runtime_schema,
            seq: runtime_seq,
        },
    }
}
