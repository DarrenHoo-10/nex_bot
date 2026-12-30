//! Online same-watermark baseline and incremental private snapshot capture.
//!
//! All `SourceObservation` reads (`floor`/`head`/`state`) and incremental
//! `reader::read_batch_in_snapshot` planning execute exclusively inside the
//! first pinned read transaction of `snapshot::capture_checked_with_artifact`
//! — the exact watermark copied by SQLite's Backup API. The second callback
//! (pre-publish recheck, where live watermarks may have advanced) re-verifies
//! authorization, binding, stream continuity, and catalog schema without
//! altering the captured plan.

use super::{
    super::{
        Checkpoint, Source, Watermark,
        catalog::{Catalog, CdcTablesPolicy},
        diag,
        progress::{BatchKind, ObservedSource, SourceObservation, SourceState},
        reader::{self, ChangeBatch, ConsumeOptions},
        snapshot::{self, SnapshotError, SnapshotManifest},
        wire::{self, Binding, Failure},
    },
    BASELINE_PLAN_FILENAME, BaselinePlan, ChangePlan, check_private_path,
    known_tables_from_catalog, map_catalog_error, map_reader_error, map_snapshot_error,
    validate_path_syntax, verify_workspace_identity,
};
use rusqlite::{Connection, ErrorCode};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) struct CaptureRequest<'a> {
    pub workspace_dir: &'a Path,
    pub destination: &'a Path,
    pub binding: Binding,
    /// `None` for initial baseline capture; `Some(&confirmed)` for incremental capture.
    pub prior: Option<&'a Checkpoint>,
    /// Bounded CDC paging/event/hint options for incremental reads.
    /// `known_tables` is always derived from `Catalog::production()`.
    pub consume_options: ConsumeOptions,
    /// Optional wall-clock timestamp (ms since Unix epoch) for `SourceObservation`.
    pub observed_at_ms: Option<i64>,
}

pub(crate) struct NoChangeObservation {
    pub binding: Binding,
    pub checkpoint: Checkpoint,
    pub observation: SourceObservation,
}

pub(crate) struct CapturedBaseline {
    pub dir: PathBuf,
    pub binding: Binding,
    pub kind: BatchKind,
    pub prior: Option<Checkpoint>,
    pub checkpoint: Checkpoint,
    pub observation: SourceObservation,
    pub manifest: SnapshotManifest,
    pub plan: BaselinePlan,
    /// Present for `BatchKind::Incremental`, `None` for `BatchKind::Baseline`.
    pub batch: Option<ChangeBatch>,
}

pub(crate) enum CaptureOutcome {
    /// Incremental capture observed zero new CDC events (`head == prior.seq`).
    /// No destination directory or batch artifact was created.
    NoChange(NoChangeObservation),
    /// Private snapshot package (`core.db`, `runtime.db`, `manifest.json`,
    /// `baseline.json`, and optional `forget-journal.json`) was captured and
    /// published at the exact first-callback pinned watermark.
    Captured(CapturedBaseline),
}

struct FirstCallbackPlan {
    kind: BatchKind,
    checkpoint: Checkpoint,
    observation: SourceObservation,
    batch: Option<ChangeBatch>,
    changed_tables: ChangePlan,
}

enum CaptureSlot {
    Empty,
    NoChange(NoChangeObservation),
    Planned(FirstCallbackPlan),
}

struct CaptureState {
    callbacks: u8,
    slot: CaptureSlot,
    plan: Option<BaselinePlan>,
    failure: Option<Failure>,
}

/// Captures a private, offline-verifiable baseline or incremental snapshot at a
/// single proven watermark.
///
/// The caller supplies `check` (reusing `command::Selection::verify` logic for
/// identity, secrets, `forget-journal.json`, and deletion checks). `check` is
/// invoked on both snapshot callbacks; change planning and observation collection
/// occur strictly on the first callback only.
pub(crate) fn capture(
    req: &CaptureRequest<'_>,
    check: impl Fn(&Connection, &Connection, &Checkpoint) -> wire::Result<()>,
) -> wire::Result<CaptureOutcome> {
    if !req.binding.valid() {
        return Err(Failure::Binding);
    }
    req.consume_options.validate().map_err(map_reader_error)?;
    let observed_at_ms = match req.observed_at_ms {
        Some(ts) if ts > 0 => ts,
        Some(_) => return Err(Failure::Invalid),
        None => current_epoch_ms()?,
    };
    if let Some(prior) = req.prior {
        if !prior.valid() {
            return Err(Failure::Invalid);
        }
        if !req.binding.matches(prior) {
            return Err(Failure::Binding);
        }
    }
    validate_path_syntax(req.workspace_dir)?;
    validate_path_syntax(req.destination)?;
    let dest_parent = req.destination.parent().ok_or(Failure::Invalid)?;
    check_private_path(dest_parent, true)?;

    let catalog = Catalog::production().map_err(|e| map_catalog_error(&e))?;
    let mut consume_options = req.consume_options.clone();
    consume_options.known_tables = Some(known_tables_from_catalog(&catalog));

    let state = RefCell::new(CaptureState {
        callbacks: 0,
        slot: CaptureSlot::Empty,
        plan: None,
        failure: None,
    });

    let fail = |st: &mut CaptureState, failure: Failure| -> SnapshotError {
        if st.failure.is_none() {
            st.failure = Some(failure);
        }
        SnapshotError::Consumer
    };

    let check_cb = |core: &Connection,
                    runtime: &Connection,
                    cp: &Checkpoint|
     -> Result<(), SnapshotError> {
        let mut st = state
            .try_borrow_mut()
            .map_err(|_| SnapshotError::Consistency)?;
        st.callbacks = st.callbacks.saturating_add(1);
        match st.callbacks {
            1 => {
                if !req.binding.matches(cp) {
                    return Err(fail(&mut st, Failure::Binding));
                }
                if let Err(err) = check(core, runtime, cp) {
                    return Err(fail(&mut st, err));
                }
                if let Err(err) = catalog.verify_live_core(
                    core,
                    req.workspace_dir.ends_with(
                        std::path::Path::new("account-workspaces").join(&req.binding.workspace_key),
                    ),
                ) {
                    return Err(fail(&mut st, map_catalog_error(&err)));
                }
                if let Err(err) =
                    catalog.verify_connection(runtime, Source::Runtime, CdcTablesPolicy::Required)
                {
                    return Err(fail(&mut st, map_catalog_error(&err)));
                }
                if let Err(err) = verify_workspace_identity(core, &req.binding.workspace_key) {
                    return Err(fail(&mut st, err));
                }
                if let Err(err) = check_no_fresh_running_usage(core) {
                    return Err(fail(&mut st, err));
                }

                let core_obs = match read_observed_source(core, &cp.core) {
                    Ok(obs) => obs,
                    Err(err) => return Err(fail(&mut st, err)),
                };
                let runtime_obs = match read_observed_source(runtime, &cp.runtime) {
                    Ok(obs) => obs,
                    Err(err) => return Err(fail(&mut st, err)),
                };
                let observation = SourceObservation {
                    workspace_key: req.binding.workspace_key.clone(),
                    generation: req.binding.generation.clone(),
                    core: core_obs,
                    runtime: runtime_obs,
                    observed_at_ms,
                    expected_version: None,
                };

                if let Some(prior) = req.prior {
                    match reader::read_batch_in_snapshot(core, runtime, cp, prior, &consume_options)
                    {
                        Err(err) => return Err(fail(&mut st, map_reader_error(err))),
                        Ok(None) => {
                            st.slot = CaptureSlot::NoChange(NoChangeObservation {
                                binding: req.binding.clone(),
                                checkpoint: cp.clone(),
                                observation,
                            });
                            return Err(SnapshotError::Consumer);
                        }
                        Ok(Some(batch)) => {
                            let changed_tables = match ChangePlan::from_batch(&batch, &catalog) {
                                Ok(plan) => plan,
                                Err(err) => return Err(fail(&mut st, err)),
                            };
                            st.slot = CaptureSlot::Planned(FirstCallbackPlan {
                                kind: BatchKind::Incremental,
                                checkpoint: cp.clone(),
                                observation,
                                batch: Some(batch),
                                changed_tables,
                            });
                        }
                    }
                } else {
                    st.slot = CaptureSlot::Planned(FirstCallbackPlan {
                        kind: BatchKind::Baseline,
                        checkpoint: cp.clone(),
                        observation,
                        batch: None,
                        changed_tables: ChangePlan::full_baseline(&catalog),
                    });
                }
                Ok(())
            }
            2 => {
                let first_cp = match &st.slot {
                    CaptureSlot::Planned(first) => first.checkpoint.clone(),
                    _ => return Err(fail(&mut st, Failure::Conflict)),
                };
                if !req.binding.matches(cp) {
                    return Err(fail(&mut st, Failure::Binding));
                }
                if !cp.core.same_stream(&first_cp.core)
                    || !cp.runtime.same_stream(&first_cp.runtime)
                    || cp.core.seq < first_cp.core.seq
                    || cp.runtime.seq < first_cp.runtime.seq
                {
                    return Err(fail(&mut st, Failure::Conflict));
                }
                if let Err(err) = catalog.verify_live_core(
                    core,
                    req.workspace_dir.ends_with(
                        std::path::Path::new("account-workspaces").join(&req.binding.workspace_key),
                    ),
                ) {
                    return Err(fail(&mut st, map_catalog_error(&err)));
                }
                if let Err(err) =
                    catalog.verify_connection(runtime, Source::Runtime, CdcTablesPolicy::Required)
                {
                    return Err(fail(&mut st, map_catalog_error(&err)));
                }
                if let Err(err) = verify_workspace_identity(core, &req.binding.workspace_key) {
                    return Err(fail(&mut st, err));
                }
                if let Err(err) = check_no_fresh_running_usage(core) {
                    return Err(fail(&mut st, err));
                }
                if let Err(err) = check(core, runtime, cp) {
                    return Err(fail(&mut st, err));
                }
                Ok(())
            }
            _ => Err(fail(&mut st, Failure::Conflict)),
        }
    };

    let artifact_cb = |manifest: &SnapshotManifest,
                       manifest_sha256: &str|
     -> Result<Option<(&'static str, Vec<u8>)>, SnapshotError> {
        let mut st = state
            .try_borrow_mut()
            .map_err(|_| SnapshotError::Consistency)?;
        if st.callbacks != 1 {
            return Err(fail(&mut st, Failure::Integrity));
        }
        let built = match &st.slot {
            CaptureSlot::Planned(first) => {
                if manifest.checkpoint != first.checkpoint
                    || manifest.workspace_key != req.binding.workspace_key
                    || manifest.generation != req.binding.generation
                {
                    return Err(fail(&mut st, Failure::Integrity));
                }
                let (reader_batch_id, event_count) = match &first.batch {
                    Some(batch) => (Some(batch.batch_id.clone()), batch.total_events()),
                    None => (None, 0),
                };
                BaselinePlan::build(
                    req.binding.clone(),
                    first.kind,
                    req.prior.cloned(),
                    first.checkpoint.clone(),
                    manifest,
                    manifest_sha256.to_owned(),
                    &first.observation,
                    reader_batch_id,
                    event_count,
                    first.changed_tables.clone(),
                )
            }
            _ => Err(Failure::Integrity),
        };
        let plan = match built {
            Ok(p) => p,
            Err(err) => return Err(fail(&mut st, err)),
        };
        if let Err(err) = plan.verify(&req.binding, manifest, manifest_sha256, &catalog) {
            return Err(fail(&mut st, err));
        }
        let mut bytes = match serde_json::to_vec_pretty(&plan) {
            Ok(b) => b,
            Err(_) => return Err(fail(&mut st, Failure::Storage)),
        };
        bytes.push(b'\n');
        st.plan = Some(plan);
        Ok(Some((BASELINE_PLAN_FILENAME, bytes)))
    };

    match snapshot::capture_checked_with_artifact(
        req.workspace_dir,
        req.destination,
        &req.binding.workspace_key,
        check_cb,
        artifact_cb,
    ) {
        Err(SnapshotError::Consumer) => {
            let st = state.into_inner();
            if let Some(failure) = st.failure {
                return Err(failure);
            }
            match st.slot {
                CaptureSlot::NoChange(obs) => Ok(CaptureOutcome::NoChange(obs)),
                _ => Err(Failure::Integrity),
            }
        }
        Err(err) => Err(map_snapshot_error(err)),
        Ok((checkpoint, manifest)) => {
            let st = state.into_inner();
            if st.callbacks != 2 {
                return Err(Failure::Integrity);
            }
            let (CaptureSlot::Planned(first), Some(plan)) = (st.slot, st.plan) else {
                return Err(Failure::Integrity);
            };
            if checkpoint != first.checkpoint
                || manifest.checkpoint != first.checkpoint
                || plan.checkpoint != checkpoint
            {
                return Err(Failure::Integrity);
            }
            Ok(CaptureOutcome::Captured(CapturedBaseline {
                dir: req.destination.to_path_buf(),
                binding: req.binding.clone(),
                kind: first.kind,
                prior: req.prior.cloned(),
                checkpoint,
                observation: first.observation,
                manifest,
                plan,
                batch: first.batch,
            }))
        }
    }
}

fn current_epoch_ms() -> wire::Result<i64> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Failure::Invalid)?
        .as_millis();
    let ts = i64::try_from(millis).map_err(|_| Failure::Invalid)?;
    if ts <= 0 {
        return Err(Failure::Invalid);
    }
    Ok(ts)
}

fn map_sqlite_failure(err: rusqlite::Error) -> Failure {
    match err.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => Failure::Busy,
        _ => Failure::Source,
    }
}

/// Live Node workspaces may temporarily hold an in-flight `status = 'running'`
/// reservation (< 24h old) in usage tables while a model request is executing.
/// Defer capture with retryable `Failure::Busy` instead of staging a snapshot
/// whose full audit projection would fail as fatal `Failure::Integrity`.
fn check_no_fresh_running_usage(core: &Connection) -> wire::Result<()> {
    let now_ms = current_epoch_ms()?;
    let stale_cutoff = now_ms.saturating_sub(86_400_000);
    for table in [
        "assistant_usage",
        "auto_approval_usage",
        "cli_next_step_usage",
    ] {
        let active: bool = core
            .query_row(
                &format!(
                    "SELECT EXISTS(
                        SELECT 1 FROM main.\"{table}\"
                        WHERE status = 'running'
                          AND typeof(created_at) = 'integer'
                          AND created_at > 0
                          AND created_at > ?1
                     )"
                ),
                [stale_cutoff],
                |r| r.get(0),
            )
            .map_err(map_sqlite_failure)?;
        if active {
            diag::emit(diag::Diagnostic {
                stage: "capture.live_usage",
                failure: Failure::Busy,
                anomaly: None,
                kind: None,
                op: Some("SELECT"),
                table: Some(table),
                sqlstate: None,
                detail: Some("running_usage_in_flight"),
            });
            return Err(Failure::Busy);
        }
    }
    Ok(())
}

pub(crate) fn read_observed_source(
    conn: &Connection,
    expected: &Watermark,
) -> wire::Result<ObservedSource> {
    if conn.is_autocommit() {
        return Err(Failure::Integrity);
    }
    let schema_version: i64 = conn
        .query_row("PRAGMA main.schema_version", [], |r| r.get(0))
        .map_err(map_sqlite_failure)?;
    if schema_version != expected.schema_version || schema_version < 0 {
        return Err(Failure::Schema);
    }
    let mut stmt = conn
        .prepare(
            "SELECT id, version, source, workspace_key, generation, schema_version, \
             head, floor, state FROM main.__nex_cdc_meta LIMIT 2",
        )
        .map_err(map_sqlite_failure)?;
    let mut rows = stmt.query([]).map_err(map_sqlite_failure)?;
    let Some(row) = rows.next().map_err(map_sqlite_failure)? else {
        return Err(Failure::Rebuild);
    };
    let id: i64 = row.get(0).map_err(map_sqlite_failure)?;
    let version: i64 = row.get(1).map_err(map_sqlite_failure)?;
    let source_name: String = row.get(2).map_err(map_sqlite_failure)?;
    let workspace_key: String = row.get(3).map_err(map_sqlite_failure)?;
    let generation: String = row.get(4).map_err(map_sqlite_failure)?;
    let meta_schema: i64 = row.get(5).map_err(map_sqlite_failure)?;
    let head: i64 = row.get(6).map_err(map_sqlite_failure)?;
    let floor: i64 = row.get(7).map_err(map_sqlite_failure)?;
    let state_raw: String = row.get(8).map_err(map_sqlite_failure)?;
    if rows.next().map_err(map_sqlite_failure)?.is_some() {
        return Err(Failure::Rebuild);
    }
    if id != 1
        || version != reader::CDC_VERSION
        || source_name != expected.source.name()
        || workspace_key != expected.workspace_key
        || generation != expected.generation
        || meta_schema != expected.schema_version
        || head != expected.seq
        || floor < 0
        || head < floor
    {
        return Err(Failure::Integrity);
    }
    let state = match state_raw.as_str() {
        "active" => SourceState::Active,
        "overflow" => return Err(Failure::Rebuild),
        "paused" => return Err(Failure::Paused),
        _ => return Err(Failure::Rebuild),
    };
    Ok(ObservedSource {
        schema_version,
        floor,
        head,
        state,
    })
}
