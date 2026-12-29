//! Forward-only CDC reader for pinned two-database snapshots.
//!
//! Reads and verifies `__nex_cdc_meta` and `__nex_cdc_events` strictly inside
//! caller-pinned read-only SQLite transactions. Events are folded into
//! deduplicated, bounded dirty-table and rowid-hint summaries so downstream
//! local transformers reconcile final state from the same pinned snapshot
//! rather than replaying individual log rows as executable operations.
//!
//! No plaintext row data, primary keys, file paths, SQL fragments, or
//! credentials appear in errors or batch metadata. This module never writes to
//! source databases, never advances cursors prematurely, and never mocks
//! PostgreSQL commit receipts.

mod batch;
#[cfg(test)]
mod tests;
mod validate;

use super::{Checkpoint, Source, Watermark};
use rusqlite::Connection;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::Path,
};

pub const CDC_VERSION: i64 = 1;
pub const MIN_MAX_EVENTS: i64 = 1;
pub const MAX_MAX_EVENTS: i64 = 1_000_000;
pub const DEFAULT_PAGE_SIZE: usize = 1_000;
pub const MAX_PAGE_SIZE: usize = 10_000;
pub const DEFAULT_MAX_BATCH_EVENTS: usize = 100_000;
pub const MAX_BATCH_EVENTS: usize = 1_000_000;
pub const DEFAULT_MAX_ROW_HINTS_PER_TABLE: usize = 4_096;
pub const MAX_ROW_HINTS_PER_TABLE: usize = 65_536;
pub const DEFAULT_MAX_TOTAL_ROW_HINTS: usize = 32_768;
pub const MAX_TOTAL_ROW_HINTS: usize = 262_144;
pub const MAX_AT_MS: i64 = 9_007_199_254_740_991;

/// Reason a source cannot be incrementally consumed and requires a full baseline rebuild.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RebuildReason {
    NotInitialized,
    StateOverflow,
    StatePaused,
    InvalidState,
    GenerationMismatch,
    SchemaVersionChanged,
    CursorBelowFloor,
    CursorAheadOfHead,
    SequenceGap,
    SequenceDuplicate,
    InvalidEventMetadata,
    TriggerCoverageMismatch,
    TableSchemaMismatch,
    MetaCorrupt,
    SourceMismatch,
    WorkspaceMismatch,
}

/// Reason a read or consume call was rejected without advancing any cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectReason {
    InvalidWorkspaceKey,
    InvalidCheckpoint,
    InvalidConfig,
    TransactionRequired,
    UnsupportedVersion,
    WorkspaceMismatch,
    SnapshotInconsistent,
    SnapshotNotInvoked,
    BatchLimitExceeded,
    UnknownTable,
    SourceIo,
}

/// Domain error for CDC watermark verification and bounded incremental reading.
/// Deliberately carries no file paths, SQL text, row values, keys, or secrets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReaderError {
    /// Incremental sync cannot continue safely; caller must rebuild from a new baseline.
    Rebuild(RebuildReason),
    /// Transient SQLite lock contention (`SQLITE_BUSY` / `SQLITE_LOCKED`); safe to retry.
    Busy,
    /// Invalid input, policy rejection, unknown table, limit overflow, or source read error.
    Rejected(RejectReason),
}

impl ReaderError {
    #[must_use]
    pub fn needs_rebuild(self) -> bool {
        matches!(self, Self::Rebuild(_))
    }

    #[must_use]
    pub fn is_busy(self) -> bool {
        matches!(self, Self::Busy)
    }

    #[must_use]
    pub fn is_rejected(self) -> bool {
        matches!(self, Self::Rejected(_))
    }
}

impl fmt::Display for ReaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => f.write_str("CDC 源库繁忙，请稍后重试"),
            Self::Rebuild(reason) => write!(f, "CDC 增量需要重建基线（{reason:?}）"),
            Self::Rejected(reason) => write!(f, "CDC 读取已拒绝（{reason:?}）"),
        }
    }
}

impl std::error::Error for ReaderError {}

/// Combined error returned by [`consume_with_snapshot`] and [`consume_in_snapshot`].
#[derive(Debug)]
pub enum ConsumeError<E> {
    Reader(ReaderError),
    Snapshot(super::snapshot::SnapshotError),
    Consumer(E),
}

impl<E> From<ReaderError> for ConsumeError<E> {
    fn from(err: ReaderError) -> Self {
        Self::Reader(err)
    }
}

impl<E: fmt::Display> fmt::Display for ConsumeError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reader(err) => err.fmt(f),
            Self::Snapshot(_) => f.write_str("CDC 一致性快照读取失败"),
            Self::Consumer(err) => err.fmt(f),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> std::error::Error for ConsumeError<E> {}

/// Optional allowlist of known business tables per database.
/// When provided, any extra user table discovered in `PRAGMA main.table_list`
/// (or referenced by an event) rejects migration with [`RejectReason::UnknownTable`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownTables {
    pub core: BTreeSet<String>,
    pub runtime: BTreeSet<String>,
}

impl KnownTables {
    #[must_use]
    pub fn for_source(&self, source: Source) -> &BTreeSet<String> {
        match source {
            Source::Core => &self.core,
            Source::Runtime => &self.runtime,
        }
    }
}

/// Bounded paging and memory controls for consuming an atomic two-DB CDC range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsumeOptions {
    /// Maximum rows fetched per SQLite query page.
    pub page_size: usize,
    /// Hard cap on total events (`core + runtime`) covered by one atomic batch.
    /// Exceeding this cap rejects the batch rather than truncating at an intermediate seq.
    pub max_batch_events: usize,
    /// Per-table cap on deduplicated rowid hints before degrading that table to [`RowScope::FullTable`].
    pub max_row_hints_per_table: usize,
    /// Aggregate cap on deduplicated rowid hints across both databases before degrading hot tables.
    pub max_total_row_hints: usize,
    /// Optional catalog-derived allowlist of known business tables.
    pub known_tables: Option<KnownTables>,
}

impl Default for ConsumeOptions {
    fn default() -> Self {
        Self {
            page_size: DEFAULT_PAGE_SIZE,
            max_batch_events: DEFAULT_MAX_BATCH_EVENTS,
            max_row_hints_per_table: DEFAULT_MAX_ROW_HINTS_PER_TABLE,
            max_total_row_hints: DEFAULT_MAX_TOTAL_ROW_HINTS,
            known_tables: None,
        }
    }
}

impl ConsumeOptions {
    pub fn validate(&self) -> Result<(), ReaderError> {
        if self.page_size == 0
            || self.page_size > MAX_PAGE_SIZE
            || self.max_batch_events == 0
            || self.max_batch_events > MAX_BATCH_EVENTS
            || self.max_row_hints_per_table == 0
            || self.max_row_hints_per_table > MAX_ROW_HINTS_PER_TABLE
            || self.max_total_row_hints == 0
            || self.max_total_row_hints > MAX_TOTAL_ROW_HINTS
            || self.max_row_hints_per_table > self.max_total_row_hints
        {
            return Err(ReaderError::Rejected(RejectReason::InvalidConfig));
        }
        Ok(())
    }
}

/// Why a table requires conservative full-table reconciliation against the pinned snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FullTableReason {
    WithoutRowId,
    MissingRowIdHint,
    RowIdChanged,
    HintBudgetExceeded,
}

/// Deduplicated row scope for a single dirty table within a batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowScope {
    /// Deduplicated SQLite rowids observed for the table within this batch.
    /// Downstream consumers still reconcile final state from the pinned snapshot.
    RowIds(BTreeSet<i64>),
    /// Conservative full-table reconciliation required for this table.
    FullTable(FullTableReason),
}

impl RowScope {
    #[must_use]
    pub fn is_full_table(&self) -> bool {
        matches!(self, Self::FullTable(_))
    }

    #[must_use]
    pub fn row_ids(&self) -> Option<&BTreeSet<i64>> {
        match self {
            Self::RowIds(ids) => Some(ids),
            Self::FullTable(_) => None,
        }
    }
}

/// Operation counts observed for a dirty table (summary only, never executable replay steps).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TableOps {
    pub inserts: u64,
    pub updates: u64,
    pub deletes: u64,
}

impl TableOps {
    #[must_use]
    pub fn total(self) -> u64 {
        self.inserts
            .saturating_add(self.updates)
            .saturating_add(self.deletes)
    }
}

/// Deduplicated dirty-table summary and rowid hints for one table in one source database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableChange {
    pub ops: TableOps,
    pub min_seq: i64,
    pub max_seq: i64,
    pub scope: RowScope,
}

/// Verified, deduplicated changes folded across `(from_seq, to_seq]` for one source database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceBatch {
    pub source: Source,
    pub from_seq: i64,
    pub to_seq: i64,
    pub floor: i64,
    pub event_count: u64,
    pub min_at_ms: Option<i64>,
    pub max_at_ms: Option<i64>,
    pub tables: BTreeMap<String, TableChange>,
}

impl SourceBatch {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.event_count == 0
    }
}

/// Complete, atomic two-database CDC change batch covering `(from -> to]` up to exact high watermarks.
#[derive(Clone, PartialEq, Eq)]
pub struct ChangeBatch {
    /// Deterministic 64-char lowercase hex SHA-256 identity derived solely from checkpoint coordinates.
    pub batch_id: String,
    pub from: Checkpoint,
    pub to: Checkpoint,
    pub core: SourceBatch,
    pub runtime: SourceBatch,
}

impl ChangeBatch {
    #[must_use]
    pub fn total_events(&self) -> u64 {
        self.core
            .event_count
            .saturating_add(self.runtime.event_count)
    }

    #[must_use]
    pub fn source(&self, source: Source) -> &SourceBatch {
        match source {
            Source::Core => &self.core,
            Source::Runtime => &self.runtime,
        }
    }
}

impl fmt::Debug for ChangeBatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChangeBatch")
            .field("batch_id", &self.batch_id)
            .field("core_range", &(self.from.core.seq, self.to.core.seq))
            .field(
                "runtime_range",
                &(self.from.runtime.seq, self.to.runtime.seq),
            )
            .field("core_tables", &self.core.tables.len())
            .field("runtime_tables", &self.runtime.tables.len())
            .finish()
    }
}

/// Read-only view of the pinned two-database snapshot passed to a local consumer.
/// Cannot outlive the underlying `with_snapshot` read transactions.
pub struct SnapshotView<'a> {
    core: &'a Connection,
    runtime: &'a Connection,
    checkpoint: &'a Checkpoint,
}

impl<'a> SnapshotView<'a> {
    #[must_use]
    pub fn core(&self) -> &'a Connection {
        self.core
    }

    #[must_use]
    pub fn runtime(&self) -> &'a Connection {
        self.runtime
    }

    #[must_use]
    pub fn checkpoint(&self) -> &'a Checkpoint {
        self.checkpoint
    }
}

/// Outcome of reading and locally consuming one consistent two-database snapshot.
#[derive(Clone, PartialEq, Eq)]
pub enum ConsumeOutcome<T> {
    /// Both `core` and `runtime` are valid and unchanged (`head == prior.seq`); consumer not called.
    NoChange { checkpoint: Checkpoint },
    /// Full atomic range `(from -> to]` validated and handed to the local consumer.
    /// The caller must NOT advance durable progress until target commit succeeds.
    Applied { batch: ChangeBatch, output: T },
}

impl<T: fmt::Debug> fmt::Debug for ConsumeOutcome<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoChange { checkpoint } => f
                .debug_struct("NoChange")
                .field("core_seq", &checkpoint.core.seq)
                .field("runtime_seq", &checkpoint.runtime.seq)
                .finish(),
            Self::Applied { batch, .. } => f.debug_struct("Applied").field("batch", batch).finish(),
        }
    }
}

/// Shared contract API for `snapshot` and callers.
///
/// Validates `__nex_cdc_meta`, `__nex_cdc_events` structure, `source`,
/// `workspace_key`, `PRAGMA main.schema_version`, full trigger coverage, and
/// event sequence bounds inside the caller's already-pinned read-only
/// transaction. Never begins, commits, rolls back, or switches snapshots.
pub fn watermark(
    db: &Connection,
    source: Source,
    workspace_key: &str,
) -> Result<Watermark, ReaderError> {
    let validated = validate::validate_source(db, source, workspace_key, None)?;
    Ok(validated.watermark())
}

/// Deterministically derive a 64-character lowercase hex batch identity from
/// the exact `(from -> to]` two-database checkpoint range.
pub fn batch_id(from: &Checkpoint, to: &Checkpoint) -> Result<String, ReaderError> {
    if !from.valid() || !to.valid() || !to.advances(from) {
        return Err(ReaderError::Rejected(RejectReason::InvalidCheckpoint));
    }
    Ok(batch::compute_batch_id(from, to))
}

/// Consume incremental CDC changes from a workspace by opening a consistent
/// two-database read snapshot via `super::snapshot::with_snapshot`.
///
/// - Never waits on network or writes to source databases.
/// - Never advances any cursor; only returns the validated [`ChangeBatch`] and
///   local consumer output once the entire range up to both exact high
///   watermarks has been verified.
/// - Safe to re-read after interruption: re-consuming the same `(prior -> to]`
///   range produces the identical `batch_id`.
pub fn consume_with_snapshot<T, E>(
    workspace_dir: &Path,
    workspace_key: &str,
    prior: &Checkpoint,
    options: &ConsumeOptions,
    consumer: impl FnOnce(SnapshotView<'_>, &ChangeBatch) -> Result<T, E>,
) -> Result<ConsumeOutcome<T>, ConsumeError<E>> {
    validate::validate_workspace_key(workspace_key)?;
    options.validate()?;
    validate::validate_prior_checkpoint(prior, workspace_key)?;

    let mut outcome: Option<Result<ConsumeOutcome<T>, ConsumeError<E>>> = None;
    match super::snapshot::with_snapshot(
        workspace_dir,
        workspace_key,
        |core, runtime, checkpoint| {
            let res = consume_in_snapshot(core, runtime, checkpoint, prior, options, consumer);
            let ok = res.is_ok();
            outcome = Some(res);
            if ok {
                Ok(())
            } else {
                Err(super::snapshot::SnapshotError::Consumer)
            }
        },
    ) {
        Ok(()) => outcome.unwrap_or(Err(ConsumeError::Reader(ReaderError::Rejected(
            RejectReason::SnapshotNotInvoked,
        )))),
        Err(super::snapshot::SnapshotError::Consumer) => outcome.unwrap_or(Err(
            ConsumeError::Reader(ReaderError::Rejected(RejectReason::SnapshotNotInvoked)),
        )),
        Err(err) => Err(ConsumeError::Snapshot(err)),
    }
}

/// Consume incremental CDC changes inside an already-pinned two-database read
/// snapshot (for example, inside `snapshot::with_snapshot` or isolated tests).
///
/// Validates both databases against `checkpoint` and `prior`, paginates and
/// verifies every event up to both exact high watermarks, deduplicates dirty
/// tables and rowid hints within bounded memory, and invokes `consumer` once
/// with the same pinned connections for final-state reconciliation.
pub fn consume_in_snapshot<T, E>(
    core: &Connection,
    runtime: &Connection,
    checkpoint: &Checkpoint,
    prior: &Checkpoint,
    options: &ConsumeOptions,
    consumer: impl FnOnce(SnapshotView<'_>, &ChangeBatch) -> Result<T, E>,
) -> Result<ConsumeOutcome<T>, ConsumeError<E>> {
    let Some(batch) = read_batch_in_snapshot(core, runtime, checkpoint, prior, options)? else {
        return Ok(ConsumeOutcome::NoChange {
            checkpoint: checkpoint.clone(),
        });
    };
    let view = SnapshotView {
        core,
        runtime,
        checkpoint,
    };
    let output = consumer(view, &batch).map_err(ConsumeError::Consumer)?;
    Ok(ConsumeOutcome::Applied { batch, output })
}

/// Validate and read a complete atomic two-database [`ChangeBatch`] inside an
/// already-pinned snapshot without invoking a consumer.
///
/// Returns `Ok(None)` when both databases are valid and unchanged
/// (`head == prior.seq`).
pub fn read_batch_in_snapshot(
    core: &Connection,
    runtime: &Connection,
    checkpoint: &Checkpoint,
    prior: &Checkpoint,
    options: &ConsumeOptions,
) -> Result<Option<ChangeBatch>, ReaderError> {
    options.validate()?;
    if !prior.valid() {
        return Err(ReaderError::Rejected(RejectReason::InvalidCheckpoint));
    }
    if !checkpoint.valid() {
        return Err(ReaderError::Rejected(RejectReason::SnapshotInconsistent));
    }
    let workspace_key = checkpoint.core.workspace_key.as_str();
    validate::validate_workspace_key(workspace_key)?;
    if prior.core.workspace_key != workspace_key || prior.runtime.workspace_key != workspace_key {
        return Err(ReaderError::Rejected(RejectReason::WorkspaceMismatch));
    }

    let known_core = options
        .known_tables
        .as_ref()
        .map(|k| k.for_source(Source::Core));
    let known_runtime = options
        .known_tables
        .as_ref()
        .map(|k| k.for_source(Source::Runtime));

    let core_valid = validate::validate_source(core, Source::Core, workspace_key, known_core)?;
    let runtime_valid =
        validate::validate_source(runtime, Source::Runtime, workspace_key, known_runtime)?;

    if core_valid.meta.generation != runtime_valid.meta.generation {
        return Err(ReaderError::Rebuild(RebuildReason::GenerationMismatch));
    }
    if core_valid.watermark() != checkpoint.core || runtime_valid.watermark() != checkpoint.runtime
    {
        return Err(ReaderError::Rejected(RejectReason::SnapshotInconsistent));
    }

    validate::validate_stream_progression(&core_valid.meta, &prior.core)?;
    validate::validate_stream_progression(&runtime_valid.meta, &prior.runtime)?;

    let core_delta = core_valid
        .meta
        .head
        .checked_sub(prior.core.seq)
        .ok_or(ReaderError::Rebuild(RebuildReason::CursorAheadOfHead))?;
    let runtime_delta = runtime_valid
        .meta
        .head
        .checked_sub(prior.runtime.seq)
        .ok_or(ReaderError::Rebuild(RebuildReason::CursorAheadOfHead))?;

    if core_delta == 0 && runtime_delta == 0 {
        return Ok(None);
    }

    let total_delta = core_delta
        .checked_add(runtime_delta)
        .ok_or(ReaderError::Rejected(RejectReason::BatchLimitExceeded))?;
    let total_delta_usize = usize::try_from(total_delta)
        .map_err(|_| ReaderError::Rejected(RejectReason::BatchLimitExceeded))?;
    if total_delta_usize > options.max_batch_events {
        return Err(ReaderError::Rejected(RejectReason::BatchLimitExceeded));
    }

    let mut remaining_hint_budget = options.max_total_row_hints;
    let core_batch = batch::read_source_batch(
        core,
        &core_valid,
        prior.core.seq,
        options,
        known_core,
        &mut remaining_hint_budget,
    )?;
    let runtime_batch = batch::read_source_batch(
        runtime,
        &runtime_valid,
        prior.runtime.seq,
        options,
        known_runtime,
        &mut remaining_hint_budget,
    )?;

    if !checkpoint.advances(prior) {
        return Err(ReaderError::Rejected(RejectReason::SnapshotInconsistent));
    }

    let id = batch::compute_batch_id(prior, checkpoint);
    Ok(Some(ChangeBatch {
        batch_id: id,
        from: prior.clone(),
        to: checkpoint.clone(),
        core: core_batch,
        runtime: runtime_batch,
    }))
}
