//! A5 private offline forward-migration progress book.
//!
//! Persists control-only migration progress in a dedicated local SQLite file
//! separate from `core.db` / `runtime.db` and never touches PG or the network.
//!
//! Core invariants:
//! - Verified `(workspace_key, generation)` binds immutably to one `target_wid`
//!   and at most one active generation per `workspace_key` (and per `target_wid`).
//! - Observed source watermarks (`core`/`runtime` floor, head, state, schema)
//!   are strictly separated from target-confirmed watermarks.
//! - Initialization (`init_stream` / `start_new_generation`) and local batch
//!   staging (`stage_batch`) NEVER mark baseline or incremental data imported.
//! - Only `confirm_batch` with a matching `TargetCommitProof` (immutable
//!   `batch_id`, `target_wid`, `target_checkpoint`, `payload_digest`, and
//!   64-hex `target_commit_receipt`) advances confirmed watermarks, with full
//!   transactional CAS (`state_version`) and idempotent receipt re-confirmation.
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use std::path::Path;
use uuid::Uuid;

mod schema;
mod types;

pub(crate) use types::ConfirmedBatchRecord;
pub use types::{
    AnomalyCode, BacklogSummary, BatchFailureRequest, BatchKind, BatchStatus, BatchSummary,
    CheckpointSummary, ConfirmOutcome, InFlightBatch, InitStreamRequest, ObservedSource,
    ProgressError, ProgressSummary, RecoveryReport, Result, SourceObservation, SourceState,
    StageBatchRequest, StagedBatch, SyncStatus, TargetCommitProof, compute_batch_id,
    derive_workspace_key, valid_hex,
};

pub struct ProgressStore {
    conn: Connection,
}

struct StreamRow {
    workspace_key: String,
    generation: String,
    target_wid: Uuid,
    is_active: bool,
    status: SyncStatus,
    state_version: i64,
    baseline_confirmed: bool,
    baseline_core_schema: Option<i64>,
    baseline_core_seq: Option<i64>,
    baseline_runtime_schema: Option<i64>,
    baseline_runtime_seq: Option<i64>,
    confirmed_core_schema: Option<i64>,
    confirmed_core_seq: Option<i64>,
    confirmed_runtime_schema: Option<i64>,
    confirmed_runtime_seq: Option<i64>,
    observed_core_schema: Option<i64>,
    observed_core_floor: Option<i64>,
    observed_core_head: Option<i64>,
    observed_core_state: Option<SourceState>,
    observed_runtime_schema: Option<i64>,
    observed_runtime_floor: Option<i64>,
    observed_runtime_head: Option<i64>,
    observed_runtime_state: Option<SourceState>,
    observed_at_ms: Option<i64>,
    active_batch_id: Option<String>,
    last_confirmed_batch_id: Option<String>,
    last_confirmed_at_ms: Option<i64>,
    last_acked_batch_id: Option<String>,
    confirmed_batches: i64,
    retry_count: i64,
    next_retry_at_ms: Option<i64>,
    recovery_count: i64,
    last_anomaly: Option<AnomalyCode>,
    created_at_ms: i64,
    updated_at_ms: i64,
}

struct BatchRow {
    batch_id: String,
    workspace_key: String,
    generation: String,
    target_wid: Uuid,
    kind: BatchKind,
    status: BatchStatus,
    base_core_schema: Option<i64>,
    base_core_seq: Option<i64>,
    base_runtime_schema: Option<i64>,
    base_runtime_seq: Option<i64>,
    target_core_schema: i64,
    target_core_seq: i64,
    target_runtime_schema: i64,
    target_runtime_seq: i64,
    payload_digest: String,
    event_count: i64,
    attempts: i64,
    target_commit_receipt: Option<String>,
    staged_at_ms: i64,
}

impl StreamRow {
    fn confirmed_checkpoint(&self) -> Option<super::Checkpoint> {
        Some(types::checkpoint_from_parts(
            &self.workspace_key,
            &self.generation,
            self.confirmed_core_schema?,
            self.confirmed_core_seq?,
            self.confirmed_runtime_schema?,
            self.confirmed_runtime_seq?,
        ))
    }

    fn baseline_summary(&self) -> Option<CheckpointSummary> {
        Some(CheckpointSummary {
            core_schema_version: self.baseline_core_schema?,
            core_seq: self.baseline_core_seq?,
            runtime_schema_version: self.baseline_runtime_schema?,
            runtime_seq: self.baseline_runtime_seq?,
        })
    }

    fn confirmed_summary(&self) -> Option<CheckpointSummary> {
        Some(CheckpointSummary {
            core_schema_version: self.confirmed_core_schema?,
            core_seq: self.confirmed_core_seq?,
            runtime_schema_version: self.confirmed_runtime_schema?,
            runtime_seq: self.confirmed_runtime_seq?,
        })
    }

    fn observed_core(&self) -> Option<ObservedSource> {
        Some(ObservedSource {
            schema_version: self.observed_core_schema?,
            floor: self.observed_core_floor?,
            head: self.observed_core_head?,
            state: self.observed_core_state?,
        })
    }

    fn observed_runtime(&self) -> Option<ObservedSource> {
        Some(ObservedSource {
            schema_version: self.observed_runtime_schema?,
            floor: self.observed_runtime_floor?,
            head: self.observed_runtime_head?,
            state: self.observed_runtime_state?,
        })
    }

    fn to_summary(&self, active_batch: Option<&BatchRow>) -> ProgressSummary {
        let observed_core = self.observed_core();
        let observed_runtime = self.observed_runtime();
        let backlog = match (
            self.confirmed_core_seq,
            self.confirmed_runtime_seq,
            observed_core,
            observed_runtime,
        ) {
            (Some(c_seq), Some(r_seq), Some(obs_c), Some(obs_r)) => {
                let core_events = (obs_c.head - c_seq).max(0);
                let runtime_events = (obs_r.head - r_seq).max(0);
                Some(BacklogSummary {
                    core_events,
                    runtime_events,
                    total_events: core_events.saturating_add(runtime_events),
                })
            }
            _ => None,
        };
        let lag_ms = self.observed_at_ms.map(|obs_ms| {
            let reference = self.last_confirmed_at_ms.unwrap_or(self.created_at_ms);
            (obs_ms - reference).max(0)
        });
        let in_flight_batch = active_batch.map(|b| BatchSummary {
            batch_id: b.batch_id.clone(),
            kind: b.kind,
            status: b.status,
            target_core_seq: b.target_core_seq,
            target_runtime_seq: b.target_runtime_seq,
            event_count: b.event_count,
            attempts: b.attempts,
            staged_at_ms: b.staged_at_ms,
        });
        ProgressSummary {
            workspace_key: self.workspace_key.clone(),
            generation: self.generation.clone(),
            target_wid: self.target_wid,
            status: self.status,
            state_version: self.state_version,
            baseline_confirmed: self.baseline_confirmed,
            baseline_checkpoint: self.baseline_summary(),
            confirmed_checkpoint: self.confirmed_summary(),
            observed_core,
            observed_runtime,
            observed_at_ms: self.observed_at_ms,
            backlog,
            lag_ms,
            in_flight_batch,
            last_confirmed_batch_id: self.last_confirmed_batch_id.clone(),
            last_confirmed_at_ms: self.last_confirmed_at_ms,
            confirmed_batches: self.confirmed_batches,
            retry_count: self.retry_count,
            next_retry_at_ms: self.next_retry_at_ms,
            recovery_count: self.recovery_count,
            last_anomaly: self.last_anomaly,
            needs_rebuild: self.status == SyncStatus::NeedsRebuild,
            updated_at_ms: self.updated_at_ms,
        }
    }
}

impl BatchRow {
    fn base_checkpoint(&self) -> Option<super::Checkpoint> {
        Some(types::checkpoint_from_parts(
            &self.workspace_key,
            &self.generation,
            self.base_core_schema?,
            self.base_core_seq?,
            self.base_runtime_schema?,
            self.base_runtime_seq?,
        ))
    }

    fn target_checkpoint(&self) -> super::Checkpoint {
        types::checkpoint_from_parts(
            &self.workspace_key,
            &self.generation,
            self.target_core_schema,
            self.target_core_seq,
            self.target_runtime_schema,
            self.target_runtime_seq,
        )
    }

    fn to_inflight(&self) -> InFlightBatch {
        InFlightBatch {
            batch_id: self.batch_id.clone(),
            kind: self.kind,
            status: self.status,
            target_wid: self.target_wid,
            base_checkpoint: self.base_checkpoint(),
            target_checkpoint: self.target_checkpoint(),
            payload_digest: self.payload_digest.clone(),
            event_count: self.event_count,
            attempts: self.attempts,
            staged_at_ms: self.staged_at_ms,
        }
    }
}

const SELECT_STREAM_COLS: &str = "
    workspace_key, generation, target_wid, is_active, status, state_version,
    baseline_confirmed,
    baseline_core_schema, baseline_core_seq, baseline_runtime_schema, baseline_runtime_seq,
    confirmed_core_schema, confirmed_core_seq, confirmed_runtime_schema, confirmed_runtime_seq,
    observed_core_schema, observed_core_floor, observed_core_head, observed_core_state,
    observed_runtime_schema, observed_runtime_floor, observed_runtime_head, observed_runtime_state,
    observed_at_ms, active_batch_id, last_confirmed_batch_id, last_confirmed_at_ms,
    confirmed_batches, retry_count, next_retry_at_ms, recovery_count, last_anomaly,
    created_at_ms, updated_at_ms, last_acked_batch_id
";

fn decode_stream(row: &Row<'_>) -> Result<StreamRow> {
    let target_raw: String = row.get(2).map_err(|_| ProgressError::UnsafeStorage)?;
    let target_wid = Uuid::parse_str(&target_raw).map_err(|_| ProgressError::UnsafeStorage)?;
    if target_wid.is_nil() {
        return Err(ProgressError::UnsafeStorage);
    }
    let is_active_int: i64 = row.get(3).map_err(|_| ProgressError::UnsafeStorage)?;
    let status_raw: String = row.get(4).map_err(|_| ProgressError::UnsafeStorage)?;
    let baseline_int: i64 = row.get(6).map_err(|_| ProgressError::UnsafeStorage)?;
    let obs_core_state_raw: Option<String> =
        row.get(18).map_err(|_| ProgressError::UnsafeStorage)?;
    let obs_rt_state_raw: Option<String> = row.get(22).map_err(|_| ProgressError::UnsafeStorage)?;
    let anomaly_raw: Option<String> = row.get(31).map_err(|_| ProgressError::UnsafeStorage)?;
    Ok(StreamRow {
        workspace_key: row.get(0).map_err(|_| ProgressError::UnsafeStorage)?,
        generation: row.get(1).map_err(|_| ProgressError::UnsafeStorage)?,
        target_wid,
        is_active: is_active_int == 1,
        status: SyncStatus::parse(&status_raw)?,
        state_version: row.get(5).map_err(|_| ProgressError::UnsafeStorage)?,
        baseline_confirmed: baseline_int == 1,
        baseline_core_schema: row.get(7).map_err(|_| ProgressError::UnsafeStorage)?,
        baseline_core_seq: row.get(8).map_err(|_| ProgressError::UnsafeStorage)?,
        baseline_runtime_schema: row.get(9).map_err(|_| ProgressError::UnsafeStorage)?,
        baseline_runtime_seq: row.get(10).map_err(|_| ProgressError::UnsafeStorage)?,
        confirmed_core_schema: row.get(11).map_err(|_| ProgressError::UnsafeStorage)?,
        confirmed_core_seq: row.get(12).map_err(|_| ProgressError::UnsafeStorage)?,
        confirmed_runtime_schema: row.get(13).map_err(|_| ProgressError::UnsafeStorage)?,
        confirmed_runtime_seq: row.get(14).map_err(|_| ProgressError::UnsafeStorage)?,
        observed_core_schema: row.get(15).map_err(|_| ProgressError::UnsafeStorage)?,
        observed_core_floor: row.get(16).map_err(|_| ProgressError::UnsafeStorage)?,
        observed_core_head: row.get(17).map_err(|_| ProgressError::UnsafeStorage)?,
        observed_core_state: obs_core_state_raw
            .as_deref()
            .map(SourceState::parse)
            .transpose()?,
        observed_runtime_schema: row.get(19).map_err(|_| ProgressError::UnsafeStorage)?,
        observed_runtime_floor: row.get(20).map_err(|_| ProgressError::UnsafeStorage)?,
        observed_runtime_head: row.get(21).map_err(|_| ProgressError::UnsafeStorage)?,
        observed_runtime_state: obs_rt_state_raw
            .as_deref()
            .map(SourceState::parse)
            .transpose()?,
        observed_at_ms: row.get(23).map_err(|_| ProgressError::UnsafeStorage)?,
        active_batch_id: row.get(24).map_err(|_| ProgressError::UnsafeStorage)?,
        last_confirmed_batch_id: row.get(25).map_err(|_| ProgressError::UnsafeStorage)?,
        last_confirmed_at_ms: row.get(26).map_err(|_| ProgressError::UnsafeStorage)?,
        confirmed_batches: row.get(27).map_err(|_| ProgressError::UnsafeStorage)?,
        retry_count: row.get(28).map_err(|_| ProgressError::UnsafeStorage)?,
        next_retry_at_ms: row.get(29).map_err(|_| ProgressError::UnsafeStorage)?,
        recovery_count: row.get(30).map_err(|_| ProgressError::UnsafeStorage)?,
        last_anomaly: anomaly_raw.as_deref().map(AnomalyCode::parse).transpose()?,
        created_at_ms: row.get(32).map_err(|_| ProgressError::UnsafeStorage)?,
        updated_at_ms: row.get(33).map_err(|_| ProgressError::UnsafeStorage)?,
        last_acked_batch_id: row.get(34).map_err(|_| ProgressError::UnsafeStorage)?,
    })
}

const SELECT_BATCH_COLS: &str = "
    batch_id, workspace_key, generation, target_wid, kind, status,
    base_core_schema, base_core_seq, base_runtime_schema, base_runtime_seq,
    target_core_schema, target_core_seq, target_runtime_schema, target_runtime_seq,
    payload_digest, event_count, attempts, target_commit_receipt, staged_at_ms
";

fn decode_batch(row: &Row<'_>) -> Result<BatchRow> {
    let target_raw: String = row.get(3).map_err(|_| ProgressError::UnsafeStorage)?;
    let target_wid = Uuid::parse_str(&target_raw).map_err(|_| ProgressError::UnsafeStorage)?;
    if target_wid.is_nil() {
        return Err(ProgressError::UnsafeStorage);
    }
    let kind_raw: String = row.get(4).map_err(|_| ProgressError::UnsafeStorage)?;
    let status_raw: String = row.get(5).map_err(|_| ProgressError::UnsafeStorage)?;
    Ok(BatchRow {
        batch_id: row.get(0).map_err(|_| ProgressError::UnsafeStorage)?,
        workspace_key: row.get(1).map_err(|_| ProgressError::UnsafeStorage)?,
        generation: row.get(2).map_err(|_| ProgressError::UnsafeStorage)?,
        target_wid,
        kind: BatchKind::parse(&kind_raw)?,
        status: BatchStatus::parse(&status_raw)?,
        base_core_schema: row.get(6).map_err(|_| ProgressError::UnsafeStorage)?,
        base_core_seq: row.get(7).map_err(|_| ProgressError::UnsafeStorage)?,
        base_runtime_schema: row.get(8).map_err(|_| ProgressError::UnsafeStorage)?,
        base_runtime_seq: row.get(9).map_err(|_| ProgressError::UnsafeStorage)?,
        target_core_schema: row.get(10).map_err(|_| ProgressError::UnsafeStorage)?,
        target_core_seq: row.get(11).map_err(|_| ProgressError::UnsafeStorage)?,
        target_runtime_schema: row.get(12).map_err(|_| ProgressError::UnsafeStorage)?,
        target_runtime_seq: row.get(13).map_err(|_| ProgressError::UnsafeStorage)?,
        payload_digest: row.get(14).map_err(|_| ProgressError::UnsafeStorage)?,
        event_count: row.get(15).map_err(|_| ProgressError::UnsafeStorage)?,
        attempts: row.get(16).map_err(|_| ProgressError::UnsafeStorage)?,
        target_commit_receipt: row.get(17).map_err(|_| ProgressError::UnsafeStorage)?,
        staged_at_ms: row.get(18).map_err(|_| ProgressError::UnsafeStorage)?,
    })
}

fn load_stream(
    conn: &Connection,
    workspace_key: &str,
    generation: &str,
) -> Result<Option<StreamRow>> {
    let sql = format!(
        "SELECT {SELECT_STREAM_COLS} FROM progress_streams WHERE workspace_key = ?1 AND generation = ?2"
    );
    let mut stmt = conn.prepare(&sql).map_err(|_| ProgressError::StorageIo)?;
    let mut rows = stmt
        .query(params![workspace_key, generation])
        .map_err(|_| ProgressError::StorageIo)?;
    match rows.next().map_err(|_| ProgressError::StorageIo)? {
        Some(row) => Ok(Some(decode_stream(row)?)),
        None => Ok(None),
    }
}

fn load_active_stream(conn: &Connection, workspace_key: &str) -> Result<Option<StreamRow>> {
    let sql = format!(
        "SELECT {SELECT_STREAM_COLS} FROM progress_streams WHERE workspace_key = ?1 AND is_active = 1"
    );
    let mut stmt = conn.prepare(&sql).map_err(|_| ProgressError::StorageIo)?;
    let mut rows = stmt
        .query(params![workspace_key])
        .map_err(|_| ProgressError::StorageIo)?;
    match rows.next().map_err(|_| ProgressError::StorageIo)? {
        Some(row) => Ok(Some(decode_stream(row)?)),
        None => Ok(None),
    }
}

fn load_batch(conn: &Connection, batch_id: &str) -> Result<Option<BatchRow>> {
    let sql = format!("SELECT {SELECT_BATCH_COLS} FROM progress_batches WHERE batch_id = ?1");
    let mut stmt = conn.prepare(&sql).map_err(|_| ProgressError::StorageIo)?;
    let mut rows = stmt
        .query(params![batch_id])
        .map_err(|_| ProgressError::StorageIo)?;
    match rows.next().map_err(|_| ProgressError::StorageIo)? {
        Some(row) => Ok(Some(decode_batch(row)?)),
        None => Ok(None),
    }
}

fn load_summary(conn: &Connection, stream: &StreamRow) -> Result<ProgressSummary> {
    let active_batch = match &stream.active_batch_id {
        Some(id) => load_batch(conn, id)?,
        None => None,
    };
    Ok(stream.to_summary(active_batch.as_ref()))
}

fn require_active_stream(
    tx: &Transaction<'_>,
    workspace_key: &str,
    generation: &str,
) -> Result<StreamRow> {
    let stream =
        load_stream(tx, workspace_key, generation)?.ok_or_else(|| {
            match load_active_stream(tx, workspace_key) {
                Ok(Some(_)) => ProgressError::StaleGeneration,
                _ => ProgressError::NotFound,
            }
        })?;
    if !stream.is_active || stream.status == SyncStatus::Superseded {
        return Err(ProgressError::StaleGeneration);
    }
    Ok(stream)
}

fn check_target_not_owned_by_other(
    tx: &Transaction<'_>,
    workspace_key: &str,
    target_wid: Uuid,
) -> Result<()> {
    let other: Option<String> = tx
        .query_row(
            "SELECT workspace_key FROM progress_streams WHERE target_wid = ?1 AND workspace_key <> ?2 LIMIT 1",
            params![target_wid.to_string(), workspace_key],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| ProgressError::StorageIo)?;
    if other.is_some() {
        return Err(ProgressError::CrossAccountConflict);
    }
    Ok(())
}

impl ProgressStore {
    /// Opens or creates a dedicated private offline SQLite progress book.
    /// Rejects symlinks, unsafe Unix permissions, and business DB filenames.
    pub fn open(path: &Path) -> Result<Self> {
        let conn = schema::open_private_db(path)?;
        Ok(Self { conn })
    }

    /// Opens an isolated in-memory progress book for unit/integration fixtures.
    pub fn open_in_memory() -> Result<Self> {
        let conn = schema::open_memory_db()?;
        Ok(Self { conn })
    }

    /// Initializes the first generation for a verified `workspace_key` bound to
    /// `target_wid`. Starts in `SyncStatus::Initialized` with `baseline_confirmed = false`
    /// and NO confirmed watermarks — initialization never claims imported.
    pub fn init_stream(&mut self, req: &InitStreamRequest) -> Result<ProgressSummary> {
        req.validate()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ProgressError::StorageIo)?;
        check_target_not_owned_by_other(&tx, &req.workspace_key, req.target_wid)?;
        if load_active_stream(&tx, &req.workspace_key)?.is_some()
            || load_stream(&tx, &req.workspace_key, &req.generation)?.is_some()
        {
            return Err(ProgressError::AlreadyInitialized);
        }
        tx.execute(
            "INSERT INTO progress_streams (
                workspace_key, generation, target_wid, is_active, status, state_version,
                baseline_confirmed, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, 1, 'initialized', 1, 0, ?4, ?4)",
            params![
                &req.workspace_key,
                &req.generation,
                req.target_wid.to_string(),
                req.now_ms,
            ],
        )
        .map_err(|_| ProgressError::StorageIo)?;
        let stream = load_stream(&tx, &req.workspace_key, &req.generation)?
            .ok_or(ProgressError::StorageIo)?;
        let summary = load_summary(&tx, &stream)?;
        tx.commit().map_err(|_| ProgressError::StorageIo)?;
        Ok(summary)
    }

    /// Explicitly starts a fresh generation (e.g. after `NeedsRebuild`),
    /// atomically superseding the prior active generation via CAS on
    /// `expected_prior_version` and abandoning any unconfirmed prior batch.
    /// The new generation starts clean (`Initialized`, `baseline_confirmed = false`).
    pub fn start_new_generation(
        &mut self,
        req: &InitStreamRequest,
        expected_prior_version: i64,
    ) -> Result<ProgressSummary> {
        req.validate()?;
        if expected_prior_version <= 0 {
            return Err(ProgressError::InvalidInput);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ProgressError::StorageIo)?;
        check_target_not_owned_by_other(&tx, &req.workspace_key, req.target_wid)?;
        let prior = load_active_stream(&tx, &req.workspace_key)?.ok_or(ProgressError::NotFound)?;
        if prior.state_version != expected_prior_version {
            return Err(ProgressError::CasConflict);
        }
        if prior.generation == req.generation
            || load_stream(&tx, &req.workspace_key, &req.generation)?.is_some()
        {
            return Err(ProgressError::AlreadyInitialized);
        }
        if let Some(batch_id) = &prior.active_batch_id {
            tx.execute(
                "UPDATE progress_batches SET status = 'abandoned', updated_at_ms = ?2
                 WHERE batch_id = ?1 AND status <> 'confirmed'",
                params![batch_id, req.now_ms],
            )
            .map_err(|_| ProgressError::StorageIo)?;
        }
        let updated = tx
            .execute(
                "UPDATE progress_streams
                 SET is_active = 0, status = 'superseded', active_batch_id = NULL,
                     state_version = state_version + 1, updated_at_ms = ?4
                 WHERE workspace_key = ?1 AND generation = ?2 AND state_version = ?3 AND is_active = 1",
                params![
                    &prior.workspace_key,
                    &prior.generation,
                    expected_prior_version,
                    req.now_ms,
                ],
            )
            .map_err(|_| ProgressError::StorageIo)?;
        if updated != 1 {
            return Err(ProgressError::CasConflict);
        }
        tx.execute(
            "INSERT INTO progress_streams (
                workspace_key, generation, target_wid, is_active, status, state_version,
                baseline_confirmed, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, 1, 'initialized', 1, 0, ?4, ?4)",
            params![
                &req.workspace_key,
                &req.generation,
                req.target_wid.to_string(),
                req.now_ms,
            ],
        )
        .map_err(|_| ProgressError::StorageIo)?;
        let stream = load_stream(&tx, &req.workspace_key, &req.generation)?
            .ok_or(ProgressError::StorageIo)?;
        let summary = load_summary(&tx, &stream)?;
        tx.commit().map_err(|_| ProgressError::StorageIo)?;
        Ok(summary)
    }

    /// Records source-side CDC metadata observations for `core` and `runtime`.
    /// Never advances confirmed target watermarks. Detects overflow, source pause,
    /// schema drift, cursor-behind-floor, cursor-ahead-of-head, and head regression,
    /// transitioning the stream to `NeedsRebuild` so incremental sync is refused.
    pub fn record_observation(&mut self, obs: &SourceObservation) -> Result<ProgressSummary> {
        obs.validate()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ProgressError::StorageIo)?;
        let stream = require_active_stream(&tx, &obs.workspace_key, &obs.generation)?;
        if let Some(expected) = obs.expected_version {
            if stream.state_version != expected {
                return Err(ProgressError::CasConflict);
            }
        }
        let anomaly = detect_observation_anomaly(&stream, obs);
        let (next_status, next_active_batch, next_retry_at) = if let Some(code) = anomaly {
            if let Some(batch_id) = &stream.active_batch_id {
                tx.execute(
                    "UPDATE progress_batches
                     SET status = 'abandoned', last_anomaly = ?2, updated_at_ms = ?3
                     WHERE batch_id = ?1 AND status <> 'confirmed'",
                    params![batch_id, code.as_str(), obs.observed_at_ms],
                )
                .map_err(|_| ProgressError::StorageIo)?;
            }
            (SyncStatus::NeedsRebuild, None, None)
        } else {
            (
                stream.status,
                stream.active_batch_id.clone(),
                stream.next_retry_at_ms,
            )
        };
        let next_anomaly = anomaly.or(stream.last_anomaly);
        let updated = tx
            .execute(
                "UPDATE progress_streams
                 SET observed_core_schema = ?4,
                     observed_core_floor = ?5,
                     observed_core_head = ?6,
                     observed_core_state = ?7,
                     observed_runtime_schema = ?8,
                     observed_runtime_floor = ?9,
                     observed_runtime_head = ?10,
                     observed_runtime_state = ?11,
                     observed_at_ms = ?12,
                     status = ?13,
                     active_batch_id = ?14,
                     next_retry_at_ms = ?15,
                     last_anomaly = ?16,
                     state_version = state_version + 1,
                     updated_at_ms = ?12
                 WHERE workspace_key = ?1 AND generation = ?2 AND state_version = ?3 AND is_active = 1",
                params![
                    &obs.workspace_key,
                    &obs.generation,
                    stream.state_version,
                    obs.core.schema_version,
                    obs.core.floor,
                    obs.core.head,
                    obs.core.state.as_str(),
                    obs.runtime.schema_version,
                    obs.runtime.floor,
                    obs.runtime.head,
                    obs.runtime.state.as_str(),
                    obs.observed_at_ms,
                    next_status.as_str(),
                    next_active_batch,
                    next_retry_at,
                    next_anomaly.map(AnomalyCode::as_str),
                ],
            )
            .map_err(|_| ProgressError::StorageIo)?;
        if updated != 1 {
            return Err(ProgressError::CasConflict);
        }
        let refreshed = load_stream(&tx, &obs.workspace_key, &obs.generation)?
            .ok_or(ProgressError::StorageIo)?;
        let summary = load_summary(&tx, &refreshed)?;
        tx.commit().map_err(|_| ProgressError::StorageIo)?;
        Ok(summary)
    }

    /// Locally stages a baseline or incremental batch with deterministic
    /// `batch_id` and CAS guard on `expected_version`. Staging NEVER marks the
    /// batch confirmed or advances confirmed target watermarks.
    pub fn stage_batch(&mut self, req: &StageBatchRequest) -> Result<StagedBatch> {
        let batch_id = req.validate()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ProgressError::StorageIo)?;
        let stream = require_active_stream(&tx, &req.workspace_key, &req.generation)?;
        if stream.target_wid != req.target_wid {
            return Err(ProgressError::TargetMismatch);
        }
        if stream.state_version != req.expected_version {
            return Err(ProgressError::CasConflict);
        }
        match stream.status {
            SyncStatus::Paused => return Err(ProgressError::Paused),
            SyncStatus::NeedsRebuild => return Err(ProgressError::NeedsRebuildRequired),
            SyncStatus::Superseded => return Err(ProgressError::StaleGeneration),
            SyncStatus::Initialized
            | SyncStatus::Ready
            | SyncStatus::BatchStaged
            | SyncStatus::RetryWait => {}
        }

        if let Some(existing) = load_batch(&tx, &batch_id)? {
            if existing.workspace_key != req.workspace_key
                || existing.generation != req.generation
                || existing.target_wid != req.target_wid
            {
                return Err(ProgressError::CrossAccountConflict);
            }
            if existing.status == BatchStatus::Confirmed {
                return Err(ProgressError::DuplicateBatch);
            }
            if existing.status.is_open()
                && stream.active_batch_id.as_deref() == Some(batch_id.as_str())
            {
                let summary = load_summary(&tx, &stream)?;
                tx.commit().map_err(|_| ProgressError::StorageIo)?;
                return Ok(StagedBatch {
                    batch_id: existing.batch_id.clone(),
                    kind: existing.kind,
                    status: existing.status,
                    base_checkpoint: existing.base_checkpoint(),
                    target_checkpoint: existing.target_checkpoint(),
                    payload_digest: existing.payload_digest.clone(),
                    event_count: existing.event_count,
                    attempts: existing.attempts,
                    idempotent_reuse: true,
                    summary,
                });
            }
            return Err(ProgressError::DuplicateBatch);
        }

        if stream.active_batch_id.is_some() {
            return Err(ProgressError::BatchInFlight);
        }

        match req.kind {
            BatchKind::Baseline => {
                if stream.baseline_confirmed || stream.confirmed_checkpoint().is_some() {
                    return Err(ProgressError::BaselineAlreadyConfirmed);
                }
                if req.base_checkpoint.is_some() {
                    return Err(ProgressError::InvalidInput);
                }
                validate_target_against_observation(&stream, &req.target_checkpoint)?;
            }
            BatchKind::Incremental => {
                let confirmed = stream
                    .confirmed_checkpoint()
                    .filter(|_| stream.baseline_confirmed)
                    .ok_or(ProgressError::BaselineRequired)?;
                let base = req
                    .base_checkpoint
                    .as_ref()
                    .ok_or(ProgressError::OutOfOrder)?;
                if *base != confirmed || !req.target_checkpoint.advances(&confirmed) {
                    return Err(ProgressError::OutOfOrder);
                }
                validate_confirmed_and_target_against_observation(
                    &stream,
                    &confirmed,
                    &req.target_checkpoint,
                )?;
            }
        }

        let (base_cs, base_cq, base_rs, base_rq) = match &req.base_checkpoint {
            Some(base) => (
                Some(base.core.schema_version),
                Some(base.core.seq),
                Some(base.runtime.schema_version),
                Some(base.runtime.seq),
            ),
            None => (None, None, None, None),
        };
        tx.execute(
            "INSERT INTO progress_batches (
                batch_id, workspace_key, generation, target_wid, kind, status,
                base_core_schema, base_core_seq, base_runtime_schema, base_runtime_seq,
                target_core_schema, target_core_seq, target_runtime_schema, target_runtime_seq,
                payload_digest, event_count, attempts, staged_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'staged', ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 1, ?16, ?16)",
            params![
                &batch_id,
                &req.workspace_key,
                &req.generation,
                req.target_wid.to_string(),
                req.kind.as_str(),
                base_cs,
                base_cq,
                base_rs,
                base_rq,
                req.target_checkpoint.core.schema_version,
                req.target_checkpoint.core.seq,
                req.target_checkpoint.runtime.schema_version,
                req.target_checkpoint.runtime.seq,
                &req.payload_digest,
                req.event_count,
                req.now_ms,
            ],
        )
        .map_err(|_| ProgressError::StorageIo)?;

        let updated = tx
            .execute(
                "UPDATE progress_streams
                 SET active_batch_id = ?4, status = 'batch_staged',
                     state_version = state_version + 1, updated_at_ms = ?5
                 WHERE workspace_key = ?1 AND generation = ?2 AND state_version = ?3
                   AND is_active = 1 AND active_batch_id IS NULL",
                params![
                    &req.workspace_key,
                    &req.generation,
                    req.expected_version,
                    &batch_id,
                    req.now_ms,
                ],
            )
            .map_err(|_| ProgressError::StorageIo)?;
        if updated != 1 {
            return Err(ProgressError::CasConflict);
        }
        let refreshed = load_stream(&tx, &req.workspace_key, &req.generation)?
            .ok_or(ProgressError::StorageIo)?;
        let summary = load_summary(&tx, &refreshed)?;
        tx.commit().map_err(|_| ProgressError::StorageIo)?;
        Ok(StagedBatch {
            batch_id,
            kind: req.kind,
            status: BatchStatus::Staged,
            base_checkpoint: req.base_checkpoint.clone(),
            target_checkpoint: req.target_checkpoint.clone(),
            payload_digest: req.payload_digest.clone(),
            event_count: req.event_count,
            attempts: 1,
            idempotent_reuse: false,
            summary,
        })
    }

    /// Confirms a staged/retrying/recovering batch ONLY upon verifiable
    /// target-side durable commit proof (`TargetCommitProof`).
    ///
    /// - Re-confirming the exact same already-confirmed batch & receipt is
    ///   strictly idempotent (`ConfirmOutcome::AlreadyConfirmed`).
    /// - Re-confirming an already-confirmed batch with a different receipt,
    ///   checkpoint, digest, or target is rejected (`ReceiptConflict` / `CrossAccountConflict`).
    pub fn confirm_batch(&mut self, proof: &TargetCommitProof) -> Result<ConfirmOutcome> {
        proof.validate()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ProgressError::StorageIo)?;
        let batch = load_batch(&tx, &proof.batch_id)?.ok_or(ProgressError::NotFound)?;
        if batch.workspace_key != proof.workspace_key || batch.generation != proof.generation {
            return Err(ProgressError::CrossAccountConflict);
        }
        if batch.target_wid != proof.target_wid {
            return Err(ProgressError::TargetMismatch);
        }
        let stream = load_stream(&tx, &proof.workspace_key, &proof.generation)?
            .ok_or(ProgressError::NotFound)?;
        if stream.target_wid != proof.target_wid {
            return Err(ProgressError::TargetMismatch);
        }

        if batch.status == BatchStatus::Confirmed {
            if batch.target_checkpoint() == proof.target_checkpoint
                && batch.payload_digest == proof.payload_digest
                && batch.target_commit_receipt.as_deref()
                    == Some(proof.target_commit_receipt.as_str())
            {
                let summary = load_summary(&tx, &stream)?;
                tx.commit().map_err(|_| ProgressError::StorageIo)?;
                return Ok(ConfirmOutcome::AlreadyConfirmed(summary));
            }
            return Err(ProgressError::ReceiptConflict);
        }

        if !stream.is_active || stream.status == SyncStatus::Superseded {
            return Err(ProgressError::StaleGeneration);
        }
        if stream.status == SyncStatus::NeedsRebuild {
            return Err(ProgressError::NeedsRebuildRequired);
        }
        if let Some(expected) = proof.expected_version {
            if stream.state_version != expected {
                return Err(ProgressError::CasConflict);
            }
        }
        if !batch.status.is_open()
            || stream.active_batch_id.as_deref() != Some(proof.batch_id.as_str())
        {
            return Err(ProgressError::OutOfOrder);
        }
        if batch.target_checkpoint() != proof.target_checkpoint
            || batch.payload_digest != proof.payload_digest
        {
            return Err(ProgressError::ReceiptConflict);
        }

        match batch.kind {
            BatchKind::Baseline => {
                if stream.baseline_confirmed || stream.confirmed_checkpoint().is_some() {
                    return Err(ProgressError::BaselineAlreadyConfirmed);
                }
            }
            BatchKind::Incremental => {
                let confirmed = stream
                    .confirmed_checkpoint()
                    .filter(|_| stream.baseline_confirmed)
                    .ok_or(ProgressError::BaselineRequired)?;
                if batch.base_checkpoint().as_ref() != Some(&confirmed)
                    || !proof.target_checkpoint.advances(&confirmed)
                {
                    return Err(ProgressError::OutOfOrder);
                }
            }
        }

        let batch_updated = tx
            .execute(
                "UPDATE progress_batches
                 SET status = 'confirmed',
                     target_commit_receipt = ?2,
                     last_anomaly = NULL,
                     confirmed_at_ms = ?3,
                     updated_at_ms = ?3
                 WHERE batch_id = ?1 AND status IN ('staged', 'retry_wait', 'recovering')",
                params![
                    &proof.batch_id,
                    &proof.target_commit_receipt,
                    proof.committed_at_ms,
                ],
            )
            .map_err(|_| ProgressError::StorageIo)?;
        if batch_updated != 1 {
            return Err(ProgressError::CasConflict);
        }

        let next_status = if stream.status == SyncStatus::Paused {
            SyncStatus::Paused
        } else {
            SyncStatus::Ready
        };
        let (b_cs, b_cq, b_rs, b_rq) = match batch.kind {
            BatchKind::Baseline => (
                proof.target_checkpoint.core.schema_version,
                proof.target_checkpoint.core.seq,
                proof.target_checkpoint.runtime.schema_version,
                proof.target_checkpoint.runtime.seq,
            ),
            BatchKind::Incremental => (
                stream
                    .baseline_core_schema
                    .ok_or(ProgressError::UnsafeStorage)?,
                stream
                    .baseline_core_seq
                    .ok_or(ProgressError::UnsafeStorage)?,
                stream
                    .baseline_runtime_schema
                    .ok_or(ProgressError::UnsafeStorage)?,
                stream
                    .baseline_runtime_seq
                    .ok_or(ProgressError::UnsafeStorage)?,
            ),
        };
        let stream_updated = tx
            .execute(
                "UPDATE progress_streams
                 SET status = ?4,
                     baseline_confirmed = 1,
                     baseline_core_schema = ?5,
                     baseline_core_seq = ?6,
                     baseline_runtime_schema = ?7,
                     baseline_runtime_seq = ?8,
                     confirmed_core_schema = ?9,
                     confirmed_core_seq = ?10,
                     confirmed_runtime_schema = ?11,
                     confirmed_runtime_seq = ?12,
                     active_batch_id = NULL,
                     last_confirmed_batch_id = ?13,
                     last_confirmed_receipt = ?14,
                     last_confirmed_at_ms = ?15,
                     confirmed_batches = confirmed_batches + 1,
                     retry_count = 0,
                     next_retry_at_ms = NULL,
                     last_anomaly = NULL,
                     state_version = state_version + 1,
                     updated_at_ms = ?15
                 WHERE workspace_key = ?1 AND generation = ?2 AND state_version = ?3
                   AND is_active = 1 AND active_batch_id = ?13",
                params![
                    &proof.workspace_key,
                    &proof.generation,
                    stream.state_version,
                    next_status.as_str(),
                    b_cs,
                    b_cq,
                    b_rs,
                    b_rq,
                    proof.target_checkpoint.core.schema_version,
                    proof.target_checkpoint.core.seq,
                    proof.target_checkpoint.runtime.schema_version,
                    proof.target_checkpoint.runtime.seq,
                    &proof.batch_id,
                    &proof.target_commit_receipt,
                    proof.committed_at_ms,
                ],
            )
            .map_err(|_| ProgressError::StorageIo)?;
        if stream_updated != 1 {
            return Err(ProgressError::CasConflict);
        }

        let refreshed = load_stream(&tx, &proof.workspace_key, &proof.generation)?
            .ok_or(ProgressError::StorageIo)?;
        let summary = load_summary(&tx, &refreshed)?;
        tx.commit().map_err(|_| ProgressError::StorageIo)?;
        Ok(ConfirmOutcome::Confirmed(summary))
    }

    /// Records a transient or fatal failure for the current in-flight batch
    /// without advancing confirmed watermarks. Transient failures keep the
    /// immutable `batch_id` open in `RetryWait`; fatal failures transition the
    /// stream to `NeedsRebuild` and mark the unconfirmed batch `Abandoned`.
    pub fn record_batch_failure(&mut self, req: &BatchFailureRequest) -> Result<ProgressSummary> {
        req.validate()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ProgressError::StorageIo)?;
        let stream = require_active_stream(&tx, &req.workspace_key, &req.generation)?;
        if stream.state_version != req.expected_version {
            return Err(ProgressError::CasConflict);
        }
        if stream.active_batch_id.as_deref() != Some(req.batch_id.as_str()) {
            return Err(ProgressError::NotFound);
        }
        let batch = load_batch(&tx, &req.batch_id)?.ok_or(ProgressError::NotFound)?;
        if !batch.status.is_open() {
            return Err(ProgressError::OutOfOrder);
        }

        if req.fatal {
            tx.execute(
                "UPDATE progress_batches
                 SET status = 'abandoned', last_anomaly = ?2, updated_at_ms = ?3
                 WHERE batch_id = ?1 AND status IN ('staged', 'retry_wait', 'recovering')",
                params![&req.batch_id, req.anomaly.as_str(), req.now_ms],
            )
            .map_err(|_| ProgressError::StorageIo)?;
            let updated = tx
                .execute(
                    "UPDATE progress_streams
                     SET status = 'needs_rebuild',
                         active_batch_id = NULL,
                         last_anomaly = ?4,
                         retry_count = retry_count + 1,
                         next_retry_at_ms = NULL,
                         state_version = state_version + 1,
                         updated_at_ms = ?5
                     WHERE workspace_key = ?1 AND generation = ?2 AND state_version = ?3 AND is_active = 1",
                    params![
                        &req.workspace_key,
                        &req.generation,
                        req.expected_version,
                        req.anomaly.as_str(),
                        req.now_ms,
                    ],
                )
                .map_err(|_| ProgressError::StorageIo)?;
            if updated != 1 {
                return Err(ProgressError::CasConflict);
            }
        } else {
            tx.execute(
                "UPDATE progress_batches
                 SET status = 'retry_wait', attempts = attempts + 1,
                     last_anomaly = ?2, updated_at_ms = ?3
                 WHERE batch_id = ?1 AND status IN ('staged', 'retry_wait', 'recovering')",
                params![&req.batch_id, req.anomaly.as_str(), req.now_ms],
            )
            .map_err(|_| ProgressError::StorageIo)?;
            let next_status = if stream.status == SyncStatus::Paused {
                SyncStatus::Paused
            } else {
                SyncStatus::RetryWait
            };
            let updated = tx
                .execute(
                    "UPDATE progress_streams
                     SET status = ?4,
                         last_anomaly = ?5,
                         retry_count = retry_count + 1,
                         next_retry_at_ms = ?6,
                         state_version = state_version + 1,
                         updated_at_ms = ?7
                     WHERE workspace_key = ?1 AND generation = ?2 AND state_version = ?3 AND is_active = 1",
                    params![
                        &req.workspace_key,
                        &req.generation,
                        req.expected_version,
                        next_status.as_str(),
                        req.anomaly.as_str(),
                        req.next_retry_at_ms,
                        req.now_ms,
                    ],
                )
                .map_err(|_| ProgressError::StorageIo)?;
            if updated != 1 {
                return Err(ProgressError::CasConflict);
            }
        }

        let refreshed = load_stream(&tx, &req.workspace_key, &req.generation)?
            .ok_or(ProgressError::StorageIo)?;
        let summary = load_summary(&tx, &refreshed)?;
        tx.commit().map_err(|_| ProgressError::StorageIo)?;
        Ok(summary)
    }

    /// Crash-recovery entrypoint for an interrupted worker. Preserves the
    /// exact immutable in-flight `batch_id` in `Recovering` / `RetryWait` state
    /// without advancing confirmed watermarks, so the caller can query target
    /// PG for an existing receipt (`confirm_batch`) or safely retry the exact
    /// same `batch_id`.
    pub fn recover_inflight(
        &mut self,
        workspace_key: &str,
        generation: &str,
        expected_version: i64,
        now_ms: i64,
    ) -> Result<RecoveryReport> {
        if !valid_hex(workspace_key, 64)
            || !valid_hex(generation, 32)
            || expected_version <= 0
            || now_ms <= 0
        {
            return Err(ProgressError::InvalidInput);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ProgressError::StorageIo)?;
        let stream = require_active_stream(&tx, workspace_key, generation)?;
        if stream.state_version != expected_version {
            return Err(ProgressError::CasConflict);
        }
        let Some(batch_id) = stream.active_batch_id.clone() else {
            let summary = load_summary(&tx, &stream)?;
            tx.commit().map_err(|_| ProgressError::StorageIo)?;
            return Ok(RecoveryReport {
                recovered_batch: None,
                summary,
            });
        };
        let batch = load_batch(&tx, &batch_id)?.ok_or(ProgressError::UnsafeStorage)?;
        if !batch.status.is_open() {
            return Err(ProgressError::UnsafeStorage);
        }
        tx.execute(
            "UPDATE progress_batches
             SET status = 'recovering', last_anomaly = ?2, updated_at_ms = ?3
             WHERE batch_id = ?1 AND status IN ('staged', 'retry_wait', 'recovering')",
            params![
                &batch_id,
                AnomalyCode::CrashRecoveredInflight.as_str(),
                now_ms
            ],
        )
        .map_err(|_| ProgressError::StorageIo)?;
        let next_status = match stream.status {
            SyncStatus::Paused => SyncStatus::Paused,
            SyncStatus::NeedsRebuild => SyncStatus::NeedsRebuild,
            _ => SyncStatus::RetryWait,
        };
        let updated = tx
            .execute(
                "UPDATE progress_streams
                 SET status = ?4,
                     last_anomaly = ?5,
                     recovery_count = recovery_count + 1,
                     state_version = state_version + 1,
                     updated_at_ms = ?6
                 WHERE workspace_key = ?1 AND generation = ?2 AND state_version = ?3 AND is_active = 1",
                params![
                    workspace_key,
                    generation,
                    expected_version,
                    next_status.as_str(),
                    AnomalyCode::CrashRecoveredInflight.as_str(),
                    now_ms,
                ],
            )
            .map_err(|_| ProgressError::StorageIo)?;
        if updated != 1 {
            return Err(ProgressError::CasConflict);
        }
        let refreshed_batch = load_batch(&tx, &batch_id)?.ok_or(ProgressError::StorageIo)?;
        let refreshed_stream =
            load_stream(&tx, workspace_key, generation)?.ok_or(ProgressError::StorageIo)?;
        let summary = load_summary(&tx, &refreshed_stream)?;
        tx.commit().map_err(|_| ProgressError::StorageIo)?;
        Ok(RecoveryReport {
            recovered_batch: Some(refreshed_batch.to_inflight()),
            summary,
        })
    }

    pub fn pause(
        &mut self,
        workspace_key: &str,
        generation: &str,
        expected_version: i64,
        now_ms: i64,
    ) -> Result<ProgressSummary> {
        if !valid_hex(workspace_key, 64)
            || !valid_hex(generation, 32)
            || expected_version <= 0
            || now_ms <= 0
        {
            return Err(ProgressError::InvalidInput);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ProgressError::StorageIo)?;
        let stream = require_active_stream(&tx, workspace_key, generation)?;
        if stream.state_version != expected_version {
            return Err(ProgressError::CasConflict);
        }
        if stream.status == SyncStatus::NeedsRebuild {
            return Err(ProgressError::NeedsRebuildRequired);
        }
        let updated = tx
            .execute(
                "UPDATE progress_streams
                 SET status = 'paused', state_version = state_version + 1, updated_at_ms = ?4
                 WHERE workspace_key = ?1 AND generation = ?2 AND state_version = ?3 AND is_active = 1",
                params![workspace_key, generation, expected_version, now_ms],
            )
            .map_err(|_| ProgressError::StorageIo)?;
        if updated != 1 {
            return Err(ProgressError::CasConflict);
        }
        let refreshed =
            load_stream(&tx, workspace_key, generation)?.ok_or(ProgressError::StorageIo)?;
        let summary = load_summary(&tx, &refreshed)?;
        tx.commit().map_err(|_| ProgressError::StorageIo)?;
        Ok(summary)
    }

    pub fn resume(
        &mut self,
        workspace_key: &str,
        generation: &str,
        expected_version: i64,
        now_ms: i64,
    ) -> Result<ProgressSummary> {
        if !valid_hex(workspace_key, 64)
            || !valid_hex(generation, 32)
            || expected_version <= 0
            || now_ms <= 0
        {
            return Err(ProgressError::InvalidInput);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ProgressError::StorageIo)?;
        let stream = require_active_stream(&tx, workspace_key, generation)?;
        if stream.state_version != expected_version {
            return Err(ProgressError::CasConflict);
        }
        if stream.status == SyncStatus::NeedsRebuild {
            return Err(ProgressError::NeedsRebuildRequired);
        }
        if stream.status != SyncStatus::Paused {
            let summary = load_summary(&tx, &stream)?;
            tx.commit().map_err(|_| ProgressError::StorageIo)?;
            return Ok(summary);
        }
        let next_status = if let Some(batch_id) = &stream.active_batch_id {
            let batch = load_batch(&tx, batch_id)?.ok_or(ProgressError::UnsafeStorage)?;
            if batch.status == BatchStatus::Staged {
                SyncStatus::BatchStaged
            } else {
                SyncStatus::RetryWait
            }
        } else if stream.baseline_confirmed {
            SyncStatus::Ready
        } else {
            SyncStatus::Initialized
        };
        let updated = tx
            .execute(
                "UPDATE progress_streams
                 SET status = ?4, state_version = state_version + 1, updated_at_ms = ?5
                 WHERE workspace_key = ?1 AND generation = ?2 AND state_version = ?3 AND is_active = 1",
                params![
                    workspace_key,
                    generation,
                    expected_version,
                    next_status.as_str(),
                    now_ms,
                ],
            )
            .map_err(|_| ProgressError::StorageIo)?;
        if updated != 1 {
            return Err(ProgressError::CasConflict);
        }
        let refreshed =
            load_stream(&tx, workspace_key, generation)?.ok_or(ProgressError::StorageIo)?;
        let summary = load_summary(&tx, &refreshed)?;
        tx.commit().map_err(|_| ProgressError::StorageIo)?;
        Ok(summary)
    }

    pub fn mark_needs_rebuild(
        &mut self,
        workspace_key: &str,
        generation: &str,
        anomaly: AnomalyCode,
        expected_version: i64,
        now_ms: i64,
    ) -> Result<ProgressSummary> {
        if !valid_hex(workspace_key, 64)
            || !valid_hex(generation, 32)
            || expected_version <= 0
            || now_ms <= 0
        {
            return Err(ProgressError::InvalidInput);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ProgressError::StorageIo)?;
        let stream = require_active_stream(&tx, workspace_key, generation)?;
        if stream.state_version != expected_version {
            return Err(ProgressError::CasConflict);
        }
        if let Some(batch_id) = &stream.active_batch_id {
            tx.execute(
                "UPDATE progress_batches
                 SET status = 'abandoned', last_anomaly = ?2, updated_at_ms = ?3
                 WHERE batch_id = ?1 AND status <> 'confirmed'",
                params![batch_id, anomaly.as_str(), now_ms],
            )
            .map_err(|_| ProgressError::StorageIo)?;
        }
        let updated = tx
            .execute(
                "UPDATE progress_streams
                 SET status = 'needs_rebuild',
                     active_batch_id = NULL,
                     last_anomaly = ?4,
                     next_retry_at_ms = NULL,
                     state_version = state_version + 1,
                     updated_at_ms = ?5
                 WHERE workspace_key = ?1 AND generation = ?2 AND state_version = ?3 AND is_active = 1",
                params![
                    workspace_key,
                    generation,
                    expected_version,
                    anomaly.as_str(),
                    now_ms,
                ],
            )
            .map_err(|_| ProgressError::StorageIo)?;
        if updated != 1 {
            return Err(ProgressError::CasConflict);
        }
        let refreshed =
            load_stream(&tx, workspace_key, generation)?.ok_or(ProgressError::StorageIo)?;
        let summary = load_summary(&tx, &refreshed)?;
        tx.commit().map_err(|_| ProgressError::StorageIo)?;
        Ok(summary)
    }

    /// Reads the sanitized status summary for a workspace's active generation
    /// (when `generation` is `None`) or a specific generation.
    pub fn summary(
        &self,
        workspace_key: &str,
        generation: Option<&str>,
    ) -> Result<ProgressSummary> {
        if !valid_hex(workspace_key, 64) || generation.is_some_and(|g| !valid_hex(g, 32)) {
            return Err(ProgressError::InvalidInput);
        }
        let stream = match generation {
            Some(gen_id) => load_stream(&self.conn, workspace_key, gen_id)?,
            None => load_active_stream(&self.conn, workspace_key)?,
        }
        .ok_or(ProgressError::NotFound)?;
        load_summary(&self.conn, &stream)
    }

    /// Lists sanitized status summaries for all active workspace streams,
    /// ordered deterministically by `workspace_key`.
    pub fn list_active_summaries(&self) -> Result<Vec<ProgressSummary>> {
        let sql = format!(
            "SELECT {SELECT_STREAM_COLS} FROM progress_streams WHERE is_active = 1 ORDER BY workspace_key ASC"
        );
        let mut stmt = self
            .conn
            .prepare(&sql)
            .map_err(|_| ProgressError::StorageIo)?;
        let mut rows = stmt.query([]).map_err(|_| ProgressError::StorageIo)?;
        let mut streams = Vec::new();
        while let Some(row) = rows.next().map_err(|_| ProgressError::StorageIo)? {
            streams.push(decode_stream(row)?);
        }
        drop(rows);
        drop(stmt);
        streams
            .iter()
            .map(|stream| load_summary(&self.conn, stream))
            .collect()
    }

    pub(crate) fn active_inflight(
        &self,
        workspace_key: &str,
        generation: &str,
    ) -> Result<Option<InFlightBatch>> {
        if !valid_hex(workspace_key, 64) || !valid_hex(generation, 32) {
            return Err(ProgressError::InvalidInput);
        }
        let Some(stream) = load_stream(&self.conn, workspace_key, generation)? else {
            return Err(ProgressError::NotFound);
        };
        if !stream.is_active || stream.status == SyncStatus::Superseded {
            return Err(ProgressError::StaleGeneration);
        }
        let Some(batch_id) = stream.active_batch_id.as_deref() else {
            return Ok(None);
        };
        let batch = load_batch(&self.conn, batch_id)?.ok_or(ProgressError::UnsafeStorage)?;
        if !batch.status.is_open() {
            return Err(ProgressError::UnsafeStorage);
        }
        Ok(Some(batch.to_inflight()))
    }

    pub(crate) fn pending_ack(
        &self,
        workspace_key: &str,
        generation: &str,
    ) -> Result<Option<ConfirmedBatchRecord>> {
        if !valid_hex(workspace_key, 64) || !valid_hex(generation, 32) {
            return Err(ProgressError::InvalidInput);
        }
        let Some(stream) = load_stream(&self.conn, workspace_key, generation)? else {
            return Err(ProgressError::NotFound);
        };
        if !stream.is_active || stream.status == SyncStatus::Superseded {
            return Err(ProgressError::StaleGeneration);
        }
        let Some(batch_id) = stream.last_confirmed_batch_id.as_deref() else {
            return Ok(None);
        };
        if !stream.baseline_confirmed || stream.last_acked_batch_id.as_deref() == Some(batch_id) {
            return Ok(None);
        }
        let batch = load_batch(&self.conn, batch_id)?.ok_or(ProgressError::UnsafeStorage)?;
        if batch.status != BatchStatus::Confirmed
            || batch.workspace_key != workspace_key
            || batch.generation != generation
            || batch.target_wid != stream.target_wid
        {
            return Err(ProgressError::UnsafeStorage);
        }
        let receipt = batch
            .target_commit_receipt
            .clone()
            .filter(|r| valid_hex(r, 64))
            .ok_or(ProgressError::UnsafeStorage)?;
        let confirmed_at_ms = stream
            .last_confirmed_at_ms
            .filter(|&t| t > 0)
            .ok_or(ProgressError::UnsafeStorage)?;
        Ok(Some(ConfirmedBatchRecord {
            workspace_key: batch.workspace_key.clone(),
            generation: batch.generation.clone(),
            target_wid: batch.target_wid,
            batch_id: batch.batch_id.clone(),
            base_checkpoint: batch.base_checkpoint(),
            target_checkpoint: batch.target_checkpoint(),
            payload_digest: batch.payload_digest.clone(),
            target_commit_receipt: receipt,
            confirmed_at_ms,
            state_version: stream.state_version,
        }))
    }

    pub(crate) fn mark_batch_acked(
        &mut self,
        workspace_key: &str,
        generation: &str,
        batch_id: &str,
        expected_version: i64,
        now_ms: i64,
    ) -> Result<ProgressSummary> {
        if !valid_hex(workspace_key, 64)
            || !valid_hex(generation, 32)
            || !valid_hex(batch_id, 64)
            || expected_version <= 0
            || now_ms <= 0
        {
            return Err(ProgressError::InvalidInput);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| ProgressError::StorageIo)?;
        let stream = require_active_stream(&tx, workspace_key, generation)?;
        if stream.state_version != expected_version {
            return Err(ProgressError::CasConflict);
        }
        if !stream.baseline_confirmed {
            return Err(ProgressError::BaselineRequired);
        }
        let batch = load_batch(&tx, batch_id)?.ok_or(ProgressError::NotFound)?;
        if batch.workspace_key != workspace_key
            || batch.generation != generation
            || batch.target_wid != stream.target_wid
        {
            return Err(ProgressError::CrossAccountConflict);
        }
        if batch.status != BatchStatus::Confirmed
            || stream.last_confirmed_batch_id.as_deref() != Some(batch_id)
        {
            return Err(ProgressError::OutOfOrder);
        }
        if stream.last_acked_batch_id.as_deref() == Some(batch_id) {
            let summary = load_summary(&tx, &stream)?;
            tx.commit().map_err(|_| ProgressError::StorageIo)?;
            return Ok(summary);
        }
        let updated = tx
            .execute(
                "UPDATE progress_streams
                 SET last_acked_batch_id = ?4,
                     last_acked_at_ms = ?5,
                     state_version = state_version + 1,
                     updated_at_ms = ?5
                 WHERE workspace_key = ?1 AND generation = ?2 AND state_version = ?3
                   AND is_active = 1 AND last_confirmed_batch_id = ?4",
                params![
                    workspace_key,
                    generation,
                    expected_version,
                    batch_id,
                    now_ms
                ],
            )
            .map_err(|_| ProgressError::StorageIo)?;
        if updated != 1 {
            return Err(ProgressError::CasConflict);
        }
        let refreshed =
            load_stream(&tx, workspace_key, generation)?.ok_or(ProgressError::StorageIo)?;
        let summary = load_summary(&tx, &refreshed)?;
        tx.commit().map_err(|_| ProgressError::StorageIo)?;
        Ok(summary)
    }
}

fn detect_observation_anomaly(stream: &StreamRow, obs: &SourceObservation) -> Option<AnomalyCode> {
    if obs.core.state == SourceState::Overflow || obs.runtime.state == SourceState::Overflow {
        return Some(AnomalyCode::SourceOverflow);
    }
    if obs.core.state == SourceState::Paused || obs.runtime.state == SourceState::Paused {
        return Some(AnomalyCode::SourcePaused);
    }
    if let (Some(prev_cs), Some(prev_rs)) =
        (stream.observed_core_schema, stream.observed_runtime_schema)
    {
        if obs.core.schema_version != prev_cs || obs.runtime.schema_version != prev_rs {
            return Some(AnomalyCode::SchemaChanged);
        }
    }
    if let (Some(prev_c), Some(prev_r)) = (stream.observed_core_head, stream.observed_runtime_head)
    {
        if obs.core.head < prev_c || obs.runtime.head < prev_r {
            return Some(AnomalyCode::SequenceDiscontinuity);
        }
    }
    if let (Some(c_schema), Some(c_seq), Some(r_schema), Some(r_seq)) = (
        stream.confirmed_core_schema,
        stream.confirmed_core_seq,
        stream.confirmed_runtime_schema,
        stream.confirmed_runtime_seq,
    ) {
        if obs.core.schema_version != c_schema || obs.runtime.schema_version != r_schema {
            return Some(AnomalyCode::SchemaChanged);
        }
        if c_seq < obs.core.floor || r_seq < obs.runtime.floor {
            return Some(AnomalyCode::BehindFloor);
        }
        if c_seq > obs.core.head || r_seq > obs.runtime.head {
            return Some(AnomalyCode::AheadOfHead);
        }
    }
    None
}

fn validate_target_against_observation(
    stream: &StreamRow,
    target: &super::Checkpoint,
) -> Result<()> {
    if let (Some(obs_c), Some(obs_r)) = (stream.observed_core(), stream.observed_runtime()) {
        if obs_c.state != SourceState::Active || obs_r.state != SourceState::Active {
            return Err(ProgressError::NeedsRebuildRequired);
        }
        if target.core.schema_version != obs_c.schema_version
            || target.runtime.schema_version != obs_r.schema_version
        {
            return Err(ProgressError::NeedsRebuildRequired);
        }
        if target.core.seq < obs_c.floor || target.runtime.seq < obs_r.floor {
            return Err(ProgressError::BehindFloor);
        }
        if target.core.seq > obs_c.head || target.runtime.seq > obs_r.head {
            return Err(ProgressError::AheadOfHead);
        }
    }
    Ok(())
}

fn validate_confirmed_and_target_against_observation(
    stream: &StreamRow,
    confirmed: &super::Checkpoint,
    target: &super::Checkpoint,
) -> Result<()> {
    if let (Some(obs_c), Some(obs_r)) = (stream.observed_core(), stream.observed_runtime()) {
        if obs_c.state != SourceState::Active || obs_r.state != SourceState::Active {
            return Err(ProgressError::NeedsRebuildRequired);
        }
        if confirmed.core.schema_version != obs_c.schema_version
            || confirmed.runtime.schema_version != obs_r.schema_version
        {
            return Err(ProgressError::NeedsRebuildRequired);
        }
        if confirmed.core.seq < obs_c.floor || confirmed.runtime.seq < obs_r.floor {
            return Err(ProgressError::BehindFloor);
        }
        if target.core.seq > obs_c.head || target.runtime.seq > obs_r.head {
            return Err(ProgressError::AheadOfHead);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{Checkpoint, Source, Watermark};
    use super::*;

    fn ck(workspace_key: &str, generation: &str, core_seq: i64, runtime_seq: i64) -> Checkpoint {
        Checkpoint {
            core: Watermark {
                source: Source::Core,
                workspace_key: workspace_key.into(),
                generation: generation.into(),
                schema_version: 12,
                seq: core_seq,
            },
            runtime: Watermark {
                source: Source::Runtime,
                workspace_key: workspace_key.into(),
                generation: generation.into(),
                schema_version: 7,
                seq: runtime_seq,
            },
        }
    }

    fn hex_byte(ch: char, len: usize) -> String {
        std::iter::repeat_n(ch, len).collect()
    }

    #[test]
    fn init_and_local_staging_never_claim_imported_until_target_commit_receipt() {
        let mut store = ProgressStore::open_in_memory().unwrap();
        let wk = derive_workspace_key("https://user.nexorai.com.cn", "sub-1").unwrap();
        let gen1 = hex_byte('a', 32);
        let wid = Uuid::new_v4();

        let init = store
            .init_stream(&InitStreamRequest {
                workspace_key: wk.clone(),
                generation: gen1.clone(),
                target_wid: wid,
                now_ms: 1_000,
            })
            .unwrap();
        assert_eq!(init.status, SyncStatus::Initialized);
        assert_eq!(init.state_version, 1);
        assert!(!init.baseline_confirmed);
        assert!(init.baseline_checkpoint.is_none());
        assert!(init.confirmed_checkpoint.is_none());
        assert_eq!(init.confirmed_batches, 0);

        // Observing source watermarks never advances confirmed watermarks.
        let obs = store
            .record_observation(&SourceObservation {
                workspace_key: wk.clone(),
                generation: gen1.clone(),
                core: ObservedSource {
                    schema_version: 12,
                    floor: 0,
                    head: 50,
                    state: SourceState::Active,
                },
                runtime: ObservedSource {
                    schema_version: 7,
                    floor: 0,
                    head: 30,
                    state: SourceState::Active,
                },
                observed_at_ms: 1_500,
                expected_version: Some(init.state_version),
            })
            .unwrap();
        assert!(!obs.baseline_confirmed);
        assert!(obs.confirmed_checkpoint.is_none());
        assert_eq!(obs.observed_core.unwrap().head, 50);
        assert_eq!(obs.lag_ms, Some(500));

        // Incremental batch before baseline confirmation is rejected.
        let inc_err = store
            .stage_batch(&StageBatchRequest {
                workspace_key: wk.clone(),
                generation: gen1.clone(),
                target_wid: wid,
                kind: BatchKind::Incremental,
                base_checkpoint: Some(ck(&wk, &gen1, 0, 0)),
                target_checkpoint: ck(&wk, &gen1, 10, 5),
                payload_digest: hex_byte('1', 64),
                event_count: 15,
                expected_version: obs.state_version,
                now_ms: 1_600,
            })
            .err()
            .expect("progress operation must be rejected");
        assert_eq!(inc_err, ProgressError::BaselineRequired);

        // Staging baseline still keeps baseline_confirmed == false and confirmed_checkpoint == None.
        let base_ck = ck(&wk, &gen1, 20, 10);
        let staged = store
            .stage_batch(&StageBatchRequest {
                workspace_key: wk.clone(),
                generation: gen1.clone(),
                target_wid: wid,
                kind: BatchKind::Baseline,
                base_checkpoint: None,
                target_checkpoint: base_ck.clone(),
                payload_digest: hex_byte('2', 64),
                event_count: 0,
                expected_version: obs.state_version,
                now_ms: 1_700,
            })
            .unwrap();
        assert!(!staged.idempotent_reuse);
        assert_eq!(staged.summary.status, SyncStatus::BatchStaged);
        assert!(!staged.summary.baseline_confirmed);
        assert!(staged.summary.confirmed_checkpoint.is_none());

        // Re-staging identical in-flight batch is idempotent.
        let restaged = store
            .stage_batch(&StageBatchRequest {
                workspace_key: wk.clone(),
                generation: gen1.clone(),
                target_wid: wid,
                kind: BatchKind::Baseline,
                base_checkpoint: None,
                target_checkpoint: base_ck.clone(),
                payload_digest: hex_byte('2', 64),
                event_count: 0,
                expected_version: staged.summary.state_version,
                now_ms: 1_750,
            })
            .unwrap();
        assert!(restaged.idempotent_reuse);
        assert_eq!(restaged.batch_id, staged.batch_id);

        // Only target-side durable commit proof advances confirmed watermarks.
        let proof = TargetCommitProof {
            workspace_key: wk.clone(),
            generation: gen1.clone(),
            target_wid: wid,
            batch_id: staged.batch_id.clone(),
            target_checkpoint: base_ck.clone(),
            payload_digest: hex_byte('2', 64),
            target_commit_receipt: hex_byte('f', 64),
            committed_at_ms: 2_000,
            expected_version: Some(staged.summary.state_version),
        };
        let ConfirmOutcome::Confirmed(confirmed) = store.confirm_batch(&proof).unwrap() else {
            panic!("expected Confirmed");
        };
        assert_eq!(confirmed.status, SyncStatus::Ready);
        assert!(confirmed.baseline_confirmed);
        assert_eq!(confirmed.confirmed_batches, 1);
        assert_eq!(confirmed.confirmed_checkpoint.unwrap().core_seq, 20);
        assert_eq!(confirmed.confirmed_checkpoint.unwrap().runtime_seq, 10);
        assert_eq!(confirmed.backlog.unwrap().core_events, 30);
        assert_eq!(confirmed.backlog.unwrap().runtime_events, 20);
        assert_eq!(confirmed.backlog.unwrap().total_events, 50);

        // Identical receipt re-confirmation is strictly idempotent.
        let ConfirmOutcome::AlreadyConfirmed(dup) = store.confirm_batch(&proof).unwrap() else {
            panic!("expected AlreadyConfirmed");
        };
        assert_eq!(dup.confirmed_batches, 1);

        // Conflicting receipt for same batch_id is rejected.
        let bad_proof = TargetCommitProof {
            target_commit_receipt: hex_byte('e', 64),
            ..proof
        };
        assert_eq!(
            store
                .confirm_batch(&bad_proof)
                .err()
                .expect("progress operation must be rejected"),
            ProgressError::ReceiptConflict
        );
    }

    #[test]
    fn enforces_cas_ordering_cross_account_stale_generation_floor_and_crash_recovery() {
        let mut store = ProgressStore::open_in_memory().unwrap();
        let wk1 = derive_workspace_key("https://user.nexorai.com.cn", "sub-a").unwrap();
        let wk2 = derive_workspace_key("https://user.nexorai.com.cn", "sub-b").unwrap();
        let gen1 = hex_byte('1', 32);
        let gen2 = hex_byte('2', 32);
        let wid1 = Uuid::new_v4();
        let wid2 = Uuid::new_v4();

        let s1 = store
            .init_stream(&InitStreamRequest {
                workspace_key: wk1.clone(),
                generation: gen1.clone(),
                target_wid: wid1,
                now_ms: 1_000,
            })
            .unwrap();
        // Cross-account target_wid reuse is rejected.
        assert_eq!(
            store
                .init_stream(&InitStreamRequest {
                    workspace_key: wk2.clone(),
                    generation: gen1.clone(),
                    target_wid: wid1,
                    now_ms: 1_001,
                })
                .err()
                .expect("progress operation must be rejected"),
            ProgressError::CrossAccountConflict
        );
        // Baseline confirm for wk1 at (10, 5).
        let b0 = store
            .stage_batch(&StageBatchRequest {
                workspace_key: wk1.clone(),
                generation: gen1.clone(),
                target_wid: wid1,
                kind: BatchKind::Baseline,
                base_checkpoint: None,
                target_checkpoint: ck(&wk1, &gen1, 10, 5),
                payload_digest: hex_byte('a', 64),
                event_count: 0,
                expected_version: s1.state_version,
                now_ms: 1_100,
            })
            .unwrap();
        let after_base = store
            .confirm_batch(&TargetCommitProof {
                workspace_key: wk1.clone(),
                generation: gen1.clone(),
                target_wid: wid1,
                batch_id: b0.batch_id.clone(),
                target_checkpoint: ck(&wk1, &gen1, 10, 5),
                payload_digest: hex_byte('a', 64),
                target_commit_receipt: hex_byte('b', 64),
                committed_at_ms: 1_200,
                expected_version: Some(b0.summary.state_version),
            })
            .unwrap()
            .summary()
            .clone();

        // Out-of-order incremental base (9, 5) != confirmed (10, 5) is rejected.
        assert_eq!(
            store
                .stage_batch(&StageBatchRequest {
                    workspace_key: wk1.clone(),
                    generation: gen1.clone(),
                    target_wid: wid1,
                    kind: BatchKind::Incremental,
                    base_checkpoint: Some(ck(&wk1, &gen1, 9, 5)),
                    target_checkpoint: ck(&wk1, &gen1, 15, 5),
                    payload_digest: hex_byte('c', 64),
                    event_count: 5,
                    expected_version: after_base.state_version,
                    now_ms: 1_300,
                })
                .err()
                .expect("progress operation must be rejected"),
            ProgressError::OutOfOrder
        );

        // Wrong target_wid and CAS mismatch are rejected.
        assert_eq!(
            store
                .stage_batch(&StageBatchRequest {
                    workspace_key: wk1.clone(),
                    generation: gen1.clone(),
                    target_wid: wid2,
                    kind: BatchKind::Incremental,
                    base_checkpoint: Some(ck(&wk1, &gen1, 10, 5)),
                    target_checkpoint: ck(&wk1, &gen1, 15, 5),
                    payload_digest: hex_byte('c', 64),
                    event_count: 5,
                    expected_version: after_base.state_version,
                    now_ms: 1_300,
                })
                .err()
                .expect("progress operation must be rejected"),
            ProgressError::TargetMismatch
        );
        assert_eq!(
            store
                .stage_batch(&StageBatchRequest {
                    workspace_key: wk1.clone(),
                    generation: gen1.clone(),
                    target_wid: wid1,
                    kind: BatchKind::Incremental,
                    base_checkpoint: Some(ck(&wk1, &gen1, 10, 5)),
                    target_checkpoint: ck(&wk1, &gen1, 15, 5),
                    payload_digest: hex_byte('c', 64),
                    event_count: 5,
                    expected_version: after_base.state_version - 1,
                    now_ms: 1_300,
                })
                .err()
                .expect("progress operation must be rejected"),
            ProgressError::CasConflict
        );

        // Stage incremental batch, simulate crash recovery, then confirm with original batch_id.
        let inc = store
            .stage_batch(&StageBatchRequest {
                workspace_key: wk1.clone(),
                generation: gen1.clone(),
                target_wid: wid1,
                kind: BatchKind::Incremental,
                base_checkpoint: Some(ck(&wk1, &gen1, 10, 5)),
                target_checkpoint: ck(&wk1, &gen1, 15, 8),
                payload_digest: hex_byte('c', 64),
                event_count: 8,
                expected_version: after_base.state_version,
                now_ms: 1_400,
            })
            .unwrap();
        let rec = store
            .recover_inflight(&wk1, &gen1, inc.summary.state_version, 1_500)
            .unwrap();
        assert_eq!(rec.recovered_batch.as_ref().unwrap().batch_id, inc.batch_id);
        assert_eq!(rec.summary.status, SyncStatus::RetryWait);
        assert_eq!(rec.summary.confirmed_checkpoint.unwrap().core_seq, 10);
        assert_eq!(rec.summary.recovery_count, 1);

        let after_inc = store
            .confirm_batch(&TargetCommitProof {
                workspace_key: wk1.clone(),
                generation: gen1.clone(),
                target_wid: wid1,
                batch_id: inc.batch_id.clone(),
                target_checkpoint: ck(&wk1, &gen1, 15, 8),
                payload_digest: hex_byte('c', 64),
                target_commit_receipt: hex_byte('d', 64),
                committed_at_ms: 1_600,
                expected_version: Some(rec.summary.state_version),
            })
            .unwrap()
            .summary()
            .clone();
        assert_eq!(after_inc.confirmed_checkpoint.unwrap().core_seq, 15);
        assert_eq!(after_inc.confirmed_checkpoint.unwrap().runtime_seq, 8);

        // Duplicate confirmed batch submission is rejected.
        assert_eq!(
            store
                .stage_batch(&StageBatchRequest {
                    workspace_key: wk1.clone(),
                    generation: gen1.clone(),
                    target_wid: wid1,
                    kind: BatchKind::Incremental,
                    base_checkpoint: Some(ck(&wk1, &gen1, 10, 5)),
                    target_checkpoint: ck(&wk1, &gen1, 15, 8),
                    payload_digest: hex_byte('c', 64),
                    event_count: 8,
                    expected_version: after_inc.state_version,
                    now_ms: 1_650,
                })
                .err()
                .expect("progress operation must be rejected"),
            ProgressError::DuplicateBatch
        );

        // Pause blocks staging; resume restores Ready.
        let paused = store
            .pause(&wk1, &gen1, after_inc.state_version, 1_700)
            .unwrap();
        assert_eq!(paused.status, SyncStatus::Paused);
        assert_eq!(
            store
                .stage_batch(&StageBatchRequest {
                    workspace_key: wk1.clone(),
                    generation: gen1.clone(),
                    target_wid: wid1,
                    kind: BatchKind::Incremental,
                    base_checkpoint: Some(ck(&wk1, &gen1, 15, 8)),
                    target_checkpoint: ck(&wk1, &gen1, 20, 8),
                    payload_digest: hex_byte('e', 64),
                    event_count: 5,
                    expected_version: paused.state_version,
                    now_ms: 1_750,
                })
                .err()
                .expect("progress operation must be rejected"),
            ProgressError::Paused
        );
        let resumed = store
            .resume(&wk1, &gen1, paused.state_version, 1_800)
            .unwrap();
        assert_eq!(resumed.status, SyncStatus::Ready);

        // Source floor advancing past confirmed cursor forces NeedsRebuild.
        let behind = store
            .record_observation(&SourceObservation {
                workspace_key: wk1.clone(),
                generation: gen1.clone(),
                core: ObservedSource {
                    schema_version: 12,
                    floor: 20,
                    head: 25,
                    state: SourceState::Active,
                },
                runtime: ObservedSource {
                    schema_version: 7,
                    floor: 0,
                    head: 10,
                    state: SourceState::Active,
                },
                observed_at_ms: 1_900,
                expected_version: Some(resumed.state_version),
            })
            .unwrap();
        assert_eq!(behind.status, SyncStatus::NeedsRebuild);
        assert!(behind.needs_rebuild);
        assert_eq!(behind.last_anomaly, Some(AnomalyCode::BehindFloor));

        // Start a fresh generation: old gen1 becomes Superseded & stale.
        let fresh = store
            .start_new_generation(
                &InitStreamRequest {
                    workspace_key: wk1.clone(),
                    generation: gen2.clone(),
                    target_wid: wid2,
                    now_ms: 2_000,
                },
                behind.state_version,
            )
            .unwrap();
        assert_eq!(fresh.generation, gen2);
        assert_eq!(fresh.status, SyncStatus::Initialized);
        assert!(!fresh.baseline_confirmed);
        assert!(fresh.confirmed_checkpoint.is_none());

        assert_eq!(
            store
                .pause(&wk1, &gen1, behind.state_version + 1, 2_100)
                .err()
                .expect("progress operation must be rejected"),
            ProgressError::StaleGeneration
        );
    }

    #[test]
    fn rejects_business_db_filenames_and_relative_paths() {
        assert_eq!(
            ProgressStore::open(Path::new("relative-progress.db")).err(),
            Some(ProgressError::UnsafeStorage)
        );
        let root = std::env::temp_dir().join(format!("r448-prog-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert_eq!(
            ProgressStore::open(&root.join("core.db")).err(),
            Some(ProgressError::UnsafeStorage)
        );
        assert_eq!(
            ProgressStore::open(&root.join("runtime.db")).err(),
            Some(ProgressError::UnsafeStorage)
        );
        let db_path = root.join("forward-progress.db");
        let mut store = ProgressStore::open(&db_path).unwrap();
        let wk = derive_workspace_key("https://user.nexorai.com.cn", "sub-file").unwrap();
        let init = store
            .init_stream(&InitStreamRequest {
                workspace_key: wk.clone(),
                generation: hex_byte('9', 32),
                target_wid: Uuid::new_v4(),
                now_ms: 5_000,
            })
            .unwrap();
        assert!(!init.baseline_confirmed);
        drop(store);

        // Re-opening persisted DB preserves state cleanly.
        let reopened = ProgressStore::open(&db_path).unwrap();
        let summary = reopened.summary(&wk, None).unwrap();
        assert_eq!(summary.status, SyncStatus::Initialized);
        assert!(!summary.baseline_confirmed);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn handles_retry_fatal_failure_source_anomalies_and_redacted_summary() {
        let mut store = ProgressStore::open_in_memory().unwrap();
        let wk = derive_workspace_key("https://user.nexorai.com.cn", "sub-retry").unwrap();
        let gen1 = hex_byte('4', 32);
        let wid = Uuid::new_v4();

        let init = store
            .init_stream(&InitStreamRequest {
                workspace_key: wk.clone(),
                generation: gen1.clone(),
                target_wid: wid,
                now_ms: 10_000,
            })
            .unwrap();
        let staged = store
            .stage_batch(&StageBatchRequest {
                workspace_key: wk.clone(),
                generation: gen1.clone(),
                target_wid: wid,
                kind: BatchKind::Baseline,
                base_checkpoint: None,
                target_checkpoint: ck(&wk, &gen1, 5, 2),
                payload_digest: hex_byte('5', 64),
                event_count: 0,
                expected_version: init.state_version,
                now_ms: 10_100,
            })
            .unwrap();

        // Transient failure moves to RetryWait, keeps immutable batch_id, never marks confirmed.
        let retry = store
            .record_batch_failure(&BatchFailureRequest {
                workspace_key: wk.clone(),
                generation: gen1.clone(),
                batch_id: staged.batch_id.clone(),
                anomaly: AnomalyCode::TargetTransientFailure,
                fatal: false,
                next_retry_at_ms: Some(15_000),
                expected_version: staged.summary.state_version,
                now_ms: 10_200,
            })
            .unwrap();
        assert_eq!(retry.status, SyncStatus::RetryWait);
        assert_eq!(retry.retry_count, 1);
        assert_eq!(retry.next_retry_at_ms, Some(15_000));
        assert!(!retry.baseline_confirmed);
        assert!(retry.confirmed_checkpoint.is_none());
        assert_eq!(retry.in_flight_batch.as_ref().unwrap().attempts, 2);

        // Confirming the retried batch clears retry state and advances confirmed checkpoint.
        let confirmed = store
            .confirm_batch(&TargetCommitProof {
                workspace_key: wk.clone(),
                generation: gen1.clone(),
                target_wid: wid,
                batch_id: staged.batch_id.clone(),
                target_checkpoint: ck(&wk, &gen1, 5, 2),
                payload_digest: hex_byte('5', 64),
                target_commit_receipt: hex_byte('6', 64),
                committed_at_ms: 16_000,
                expected_version: Some(retry.state_version),
            })
            .unwrap()
            .summary()
            .clone();
        assert_eq!(confirmed.status, SyncStatus::Ready);
        assert_eq!(confirmed.retry_count, 0);
        assert!(confirmed.next_retry_at_ms.is_none());
        assert!(confirmed.baseline_confirmed);

        // Fatal failure on an incremental batch abandons the batch and forces NeedsRebuild.
        let inc = store
            .stage_batch(&StageBatchRequest {
                workspace_key: wk.clone(),
                generation: gen1.clone(),
                target_wid: wid,
                kind: BatchKind::Incremental,
                base_checkpoint: Some(ck(&wk, &gen1, 5, 2)),
                target_checkpoint: ck(&wk, &gen1, 9, 4),
                payload_digest: hex_byte('7', 64),
                event_count: 6,
                expected_version: confirmed.state_version,
                now_ms: 16_500,
            })
            .unwrap();
        let fatal = store
            .record_batch_failure(&BatchFailureRequest {
                workspace_key: wk.clone(),
                generation: gen1.clone(),
                batch_id: inc.batch_id.clone(),
                anomaly: AnomalyCode::TargetRejectedBatch,
                fatal: true,
                next_retry_at_ms: None,
                expected_version: inc.summary.state_version,
                now_ms: 17_000,
            })
            .unwrap();
        assert_eq!(fatal.status, SyncStatus::NeedsRebuild);
        assert!(fatal.needs_rebuild);
        assert!(fatal.in_flight_batch.is_none());
        assert_eq!(fatal.confirmed_checkpoint.unwrap().core_seq, 5);

        // Summary JSON and list_active_summaries are clean and contain no receipts/secrets/SQL.
        let active = store.list_active_summaries().unwrap();
        assert_eq!(active.len(), 1);
        let serialized = serde_json::to_string(&active[0]).unwrap();
        assert!(!serialized.contains(&hex_byte('6', 64)));
        assert!(!serialized.contains("SELECT"));
        assert!(!ProgressError::StorageIo.to_string().contains("sqlite"));
    }
}
