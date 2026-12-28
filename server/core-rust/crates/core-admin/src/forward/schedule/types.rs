use super::super::{
    Checkpoint,
    progress::{BatchKind, ObservedSource, ProgressSummary, valid_hex},
    wire::{Batch, Binding, Failure, Result},
};
use super::staging::{BatchStageDir, PendingStageDir};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(crate) const MAX_BLOCKS_PER_BATCH: usize = 65_536;
pub(crate) const MAX_CIPHERTEXT_BYTES_PER_BATCH: usize = super::super::wire::MAX_BATCH_BYTES;
const MAX_SAFE_JS_INT: i64 = 9_007_199_254_740_991;

pub(crate) trait Clock: Sync {
    fn now_ms(&self) -> i64;
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(1);
        let clamped = ms.clamp(1, i64::MAX as u128);
        clamped as i64
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StepDeadline {
    deadline_ms: i64,
}

impl StepDeadline {
    pub(crate) fn new(deadline_ms: i64) -> Self {
        Self { deadline_ms }
    }

    pub(crate) fn deadline_ms(self) -> i64 {
        self.deadline_ms
    }

    pub(crate) fn remaining_ms(self, now_ms: i64) -> i64 {
        self.deadline_ms.saturating_sub(now_ms).max(0)
    }

    pub(crate) fn is_expired(self, now_ms: i64) -> bool {
        now_ms >= self.deadline_ms
    }

    pub(crate) fn remaining_duration(self, now_ms: i64) -> Duration {
        Duration::from_millis(self.remaining_ms(now_ms) as u64)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RateLimitConfig {
    pub(crate) max_dispatches_per_window: usize,
    pub(crate) window_ms: i64,
    pub(crate) min_interval_ms: i64,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            max_dispatches_per_window: 16,
            window_ms: 60_000,
            min_interval_ms: 0,
        }
    }
}

impl RateLimitConfig {
    pub(crate) fn validate(self) -> Result<()> {
        if self.max_dispatches_per_window == 0 || self.window_ms <= 0 || self.min_interval_ms < 0 {
            return Err(Failure::Invalid);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BackoffPolicy {
    pub(crate) initial_ms: i64,
    pub(crate) max_ms: i64,
    pub(crate) multiplier: u32,
}

impl Default for BackoffPolicy {
    fn default() -> Self {
        Self {
            initial_ms: 1_000,
            max_ms: 300_000,
            multiplier: 2,
        }
    }
}

impl BackoffPolicy {
    pub(crate) fn validate(self) -> Result<()> {
        if self.initial_ms <= 0 || self.max_ms < self.initial_ms || self.multiplier == 0 {
            return Err(Failure::Invalid);
        }
        Ok(())
    }

    pub(crate) fn delay_ms(self, consecutive_failures: u32) -> i64 {
        let exponent = consecutive_failures.saturating_sub(1).min(30);
        let mut delay = self.initial_ms;
        for _ in 0..exponent {
            delay = delay.saturating_mul(self.multiplier as i64);
            if delay >= self.max_ms {
                return self.max_ms;
            }
        }
        delay.min(self.max_ms)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SchedulerConfig {
    pub(crate) max_concurrency: usize,
    pub(crate) max_accounts_per_round: Option<usize>,
    pub(crate) round_budget_ms: i64,
    pub(crate) account_timeout_ms: i64,
    pub(crate) rate_limit: RateLimitConfig,
    pub(crate) backoff: BackoffPolicy,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            max_concurrency: 1,
            max_accounts_per_round: None,
            round_budget_ms: 30_000,
            account_timeout_ms: 10_000,
            rate_limit: RateLimitConfig::default(),
            backoff: BackoffPolicy::default(),
        }
    }
}

impl SchedulerConfig {
    pub(crate) fn validate(self) -> Result<()> {
        if self.max_concurrency == 0
            || self.max_accounts_per_round == Some(0)
            || self.round_budget_ms <= 0
            || self.account_timeout_ms <= 0
        {
            return Err(Failure::Invalid);
        }
        self.rate_limit.validate()?;
        self.backoff.validate()?;
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct AccountSpec {
    pub(crate) binding: Binding,
    pub(crate) ack_enabled: bool,
}

impl AccountSpec {
    pub(crate) fn new(binding: Binding, ack_enabled: bool) -> Result<Self> {
        if !binding.valid() {
            return Err(Failure::Binding);
        }
        Ok(Self {
            binding,
            ack_enabled,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ObservedPair {
    pub(crate) core: ObservedSource,
    pub(crate) runtime: ObservedSource,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PreparedBatch {
    pub(crate) batch: Batch,
    pub(crate) observed: ObservedPair,
    pub(crate) event_count: i64,
    pub(crate) block_count: usize,
    pub(crate) total_ciphertext_bytes: usize,
}

impl PreparedBatch {
    pub(crate) fn validate(
        &self,
        expected_binding: &Binding,
        expected_kind: BatchKind,
    ) -> Result<String> {
        if self.batch.binding != *expected_binding || self.batch.kind() != expected_kind {
            return Err(Failure::Binding);
        }
        if self.observed.core.schema_version != self.batch.checkpoint.core.schema_version
            || self.observed.runtime.schema_version != self.batch.checkpoint.runtime.schema_version
            || self.observed.core.head != self.batch.checkpoint.core.seq
            || self.observed.runtime.head != self.batch.checkpoint.runtime.seq
        {
            return Err(Failure::Integrity);
        }
        if self.event_count < 0 {
            return Err(Failure::Invalid);
        }
        if self.block_count == 0
            || self.block_count > MAX_BLOCKS_PER_BATCH
            || self.total_ciphertext_bytes == 0
            || self.total_ciphertext_bytes > MAX_CIPHERTEXT_BYTES_PER_BATCH
        {
            return Err(Failure::Capacity);
        }
        self.batch.id()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TargetReceipt {
    pub(crate) binding: Binding,
    pub(crate) batch_id: String,
    pub(crate) checkpoint: Checkpoint,
    pub(crate) payload_digest: String,
    pub(crate) target_commit_receipt: String,
    pub(crate) committed_at_ms: i64,
}

impl fmt::Debug for TargetReceipt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TargetReceipt")
            .field("batch_id", &self.batch_id)
            .field("committed_at_ms", &self.committed_at_ms)
            .finish_non_exhaustive()
    }
}

impl TargetReceipt {
    pub(crate) fn verify_matches(
        &self,
        expected_binding: &Binding,
        expected_batch: &Batch,
        expected_batch_id: &str,
    ) -> Result<()> {
        if self.binding != *expected_binding
            || self.batch_id != expected_batch_id
            || self.checkpoint != expected_batch.checkpoint
            || self.payload_digest != expected_batch.payload_digest
            || !valid_hex(&self.target_commit_receipt, 64)
            || self.committed_at_ms <= 0
        {
            return Err(Failure::Integrity);
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct AuditPass {
    pub(crate) binding: Binding,
    pub(crate) batch_id: String,
    pub(crate) checkpoint: Checkpoint,
    pub(crate) payload_digest: String,
    pub(crate) target_commit_receipt: String,
    pub(crate) audited_at_ms: i64,
}

impl fmt::Debug for AuditPass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuditPass")
            .field("batch_id", &self.batch_id)
            .field("audited_at_ms", &self.audited_at_ms)
            .finish_non_exhaustive()
    }
}

impl AuditPass {
    pub(crate) fn verify_matches(&self, receipt: &TargetReceipt) -> Result<()> {
        if self.binding != receipt.binding
            || self.batch_id != receipt.batch_id
            || self.checkpoint != receipt.checkpoint
            || self.payload_digest != receipt.payload_digest
            || self.target_commit_receipt != receipt.target_commit_receipt
            || self.audited_at_ms <= 0
        {
            return Err(Failure::Integrity);
        }
        Ok(())
    }
}

/// Unforgeable boundary token minted exclusively by the scheduler after BOTH
/// independent target audit (`audit_target`) AND `ProgressStore::confirm_batch`
/// have succeeded. Coordinator ACK signers consume this token to issue Node
/// `<workspaceKey>.ack` files.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct AckPermit {
    binding: Binding,
    batch_id: String,
    checkpoint: Checkpoint,
    payload_digest: String,
    target_commit_receipt: String,
    confirmed_at_ms: i64,
}

impl fmt::Debug for AckPermit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AckPermit")
            .field("batch_id", &self.batch_id)
            .field("confirmed_at_ms", &self.confirmed_at_ms)
            .finish_non_exhaustive()
    }
}

impl AckPermit {
    pub(super) fn issue(
        binding: &Binding,
        batch_id: &str,
        checkpoint: &Checkpoint,
        payload_digest: &str,
        target_commit_receipt: &str,
        confirmed_at_ms: i64,
    ) -> Result<Self> {
        if !binding.matches(checkpoint)
            || !valid_hex(batch_id, 64)
            || !valid_hex(payload_digest, 64)
            || !valid_hex(target_commit_receipt, 64)
            || confirmed_at_ms <= 0
        {
            return Err(Failure::Integrity);
        }
        for value in [
            checkpoint.core.schema_version,
            checkpoint.core.seq,
            checkpoint.runtime.schema_version,
            checkpoint.runtime.seq,
        ] {
            if !(0..=MAX_SAFE_JS_INT).contains(&value) {
                return Err(Failure::Integrity);
            }
        }
        Ok(Self {
            binding: binding.clone(),
            batch_id: batch_id.to_owned(),
            checkpoint: checkpoint.clone(),
            payload_digest: payload_digest.to_owned(),
            target_commit_receipt: target_commit_receipt.to_owned(),
            confirmed_at_ms,
        })
    }

    pub(crate) fn binding(&self) -> &Binding {
        &self.binding
    }

    pub(crate) fn batch_id(&self) -> &str {
        &self.batch_id
    }

    pub(crate) fn checkpoint(&self) -> &Checkpoint {
        &self.checkpoint
    }

    pub(crate) fn payload_digest(&self) -> &str {
        &self.payload_digest
    }

    pub(crate) fn target_commit_receipt(&self) -> &str {
        &self.target_commit_receipt
    }

    pub(crate) fn confirmed_at_ms(&self) -> i64 {
        self.confirmed_at_ms
    }

    /// Formats Line 1 of the Node ACK contract (11 single-space-separated
    /// ASCII tokens terminated by LF). The coordinator computes HMAC-SHA256
    /// over these exact bytes using the per-account 32-byte `.key`.
    pub(crate) fn ack_payload_line(&self) -> Result<String> {
        let target_wid = self.binding.target_wid.hyphenated().to_string();
        let line = format!(
            "nex-cdc-ack-v1 {} {} {} {} {} {} {} {} {} {}\n",
            self.binding.workspace_key,
            self.binding.generation,
            target_wid,
            self.batch_id,
            self.payload_digest,
            self.target_commit_receipt,
            self.checkpoint.core.schema_version,
            self.checkpoint.core.seq,
            self.checkpoint.runtime.schema_version,
            self.checkpoint.runtime.seq,
        );
        if !line.is_ascii() {
            return Err(Failure::Integrity);
        }
        Ok(line)
    }
}

/// Coordinator-injected boundary connecting source snapshot/reader, target PG
/// writer/receipt lookup, independent shadow audit, and Node ACK signing.
///
/// Implementations must keep local source SQLite read transactions closed
/// before performing any PG network I/O, and must never fabricate receipts.
pub(crate) trait SyncDriver {
    fn observe(&self, binding: &Binding, deadline: StepDeadline) -> Result<ObservedPair>;

    fn prepare_batch(
        &self,
        binding: &Binding,
        kind: BatchKind,
        base: Option<&Checkpoint>,
        stage_dir: &PendingStageDir,
        deadline: StepDeadline,
    ) -> Result<PreparedBatch>;

    fn commit_staged_batch(
        &self,
        binding: &Binding,
        batch: &Batch,
        batch_id: &str,
        stage_dir: &BatchStageDir,
        deadline: StepDeadline,
    ) -> Result<()>;

    fn lookup_receipt(
        &self,
        binding: &Binding,
        batch: &Batch,
        batch_id: &str,
        deadline: StepDeadline,
    ) -> Result<Option<TargetReceipt>>;

    fn audit_target(
        &self,
        binding: &Binding,
        batch: &Batch,
        receipt: &TargetReceipt,
        deadline: StepDeadline,
    ) -> Result<AuditPass>;

    fn issue_ack(
        &self,
        permit: &AckPermit,
        confirmed: &ProgressSummary,
        deadline: StepDeadline,
    ) -> Result<()>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum AccountOutcome {
    UpToDate,
    Confirmed {
        batch_id: String,
        recovered: bool,
        acked: bool,
        staging_cleaned: bool,
    },
    AckCompleted {
        batch_id: String,
    },
    AckRetryScheduled {
        batch_id: String,
        failure: String,
        next_retry_at_ms: i64,
    },
    RetryScheduled {
        batch_id: Option<String>,
        failure: String,
        next_retry_at_ms: i64,
    },
    NeedsRebuild {
        failure: String,
    },
    SkippedPaused,
    BackoffWaiting {
        until_ms: i64,
    },
    Failed {
        failure: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AccountReport {
    pub(crate) workspace_key: String,
    pub(crate) generation: String,
    pub(crate) outcome: AccountOutcome,
    pub(crate) summary: Option<ProgressSummary>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RoundReport {
    pub(crate) started_at_ms: i64,
    pub(crate) finished_at_ms: i64,
    pub(crate) dispatched: usize,
    pub(crate) rate_limited: bool,
    pub(crate) budget_exhausted: bool,
    pub(crate) accounts: Vec<AccountReport>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AccountQueueSnapshot {
    pub(crate) workspace_key: String,
    pub(crate) generation: String,
    pub(crate) ack_enabled: bool,
    pub(crate) consecutive_failures: u32,
    pub(crate) backoff_until_ms: Option<i64>,
    pub(crate) summary: Option<ProgressSummary>,
}

pub(super) fn failure_code(failure: Failure) -> &'static str {
    match failure {
        Failure::Invalid => "invalid",
        Failure::Binding => "binding",
        Failure::Privacy => "privacy",
        Failure::Schema => "schema",
        Failure::Source => "source",
        Failure::Busy => "busy",
        Failure::Storage => "storage",
        Failure::Rebuild => "rebuild",
        Failure::Conflict => "conflict",
        Failure::Capacity => "capacity",
        Failure::Integrity => "integrity",
        Failure::UnknownCommit => "unknown_commit",
        Failure::Permission => "permission",
        Failure::Paused => "paused",
    }
}
