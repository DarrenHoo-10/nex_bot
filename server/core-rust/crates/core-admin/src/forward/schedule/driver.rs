use super::super::{
    Checkpoint, Source, Watermark, diag,
    progress::{
        AnomalyCode, BatchFailureRequest, BatchKind, BatchStatus, CheckpointSummary,
        ConfirmOutcome, ConfirmedBatchRecord, InFlightBatch, InitStreamRequest, ProgressError,
        ProgressStore, ProgressSummary, SourceObservation, StageBatchRequest, SyncStatus,
        TargetCommitProof,
    },
    wire::{Batch, Binding, Failure, Result},
};
use super::{
    limiter::AccountSlot,
    staging::StageRoot,
    types::{
        AccountOutcome, AccountReport, AckPermit, BackoffPolicy, Clock, StepDeadline, SyncDriver,
        TargetReceipt, failure_code,
    },
};

pub(super) trait StoreAccess {
    fn with_store<T>(&self, f: impl FnOnce(&mut ProgressStore) -> T) -> T;
}

pub(super) fn map_progress_error(err: ProgressError) -> Failure {
    match err {
        ProgressError::InvalidInput => Failure::Invalid,
        ProgressError::UnsafeStorage => Failure::Permission,
        ProgressError::StorageIo => Failure::Storage,
        ProgressError::NotFound => Failure::Invalid,
        ProgressError::AlreadyInitialized | ProgressError::CasConflict => Failure::Conflict,
        ProgressError::StaleGeneration
        | ProgressError::CrossAccountConflict
        | ProgressError::TargetMismatch => Failure::Binding,
        ProgressError::BaselineRequired
        | ProgressError::BaselineAlreadyConfirmed
        | ProgressError::BatchInFlight
        | ProgressError::DuplicateBatch
        | ProgressError::OutOfOrder => Failure::Conflict,
        ProgressError::BehindFloor
        | ProgressError::AheadOfHead
        | ProgressError::NeedsRebuildRequired => Failure::Rebuild,
        ProgressError::ReceiptConflict => Failure::Integrity,
        ProgressError::Paused => Failure::Paused,
    }
}

fn is_transient_failure(failure: Failure) -> bool {
    matches!(
        failure,
        Failure::Busy | Failure::UnknownCommit | Failure::Storage
    )
}

fn is_rebuild_failure(failure: Failure) -> bool {
    matches!(
        failure,
        Failure::Rebuild
            | Failure::Schema
            | Failure::Integrity
            | Failure::Binding
            | Failure::Privacy
    )
}

fn anomaly_for_failure(failure: Failure) -> AnomalyCode {
    match failure {
        Failure::Schema => AnomalyCode::SchemaChanged,
        Failure::Busy | Failure::UnknownCommit | Failure::Storage => {
            AnomalyCode::TargetTransientFailure
        }
        Failure::Source | Failure::Privacy => AnomalyCode::SnapshotConflict,
        _ => AnomalyCode::TargetRejectedBatch,
    }
}

fn checkpoint_from_summary(binding: &Binding, cp: CheckpointSummary) -> Checkpoint {
    Checkpoint {
        core: Watermark {
            source: Source::Core,
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            schema_version: cp.core_schema_version,
            seq: cp.core_seq,
        },
        runtime: Watermark {
            source: Source::Runtime,
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            schema_version: cp.runtime_schema_version,
            seq: cp.runtime_seq,
        },
    }
}

fn report(
    binding: &Binding,
    outcome: AccountOutcome,
    summary: Option<ProgressSummary>,
) -> AccountReport {
    AccountReport {
        workspace_key: binding.workspace_key.clone(),
        generation: binding.generation.clone(),
        outcome,
        summary,
    }
}

fn batch_from_inflight(binding: &Binding, inflight: &InFlightBatch) -> Result<Batch> {
    if inflight.target_wid != binding.target_wid {
        return Err(Failure::Binding);
    }
    let batch = Batch {
        binding: binding.clone(),
        base: inflight.base_checkpoint.clone(),
        checkpoint: inflight.target_checkpoint.clone(),
        payload_digest: inflight.payload_digest.clone(),
    };
    let expected = batch.id()?;
    if expected != inflight.batch_id {
        return Err(Failure::Integrity);
    }
    Ok(batch)
}

fn record_inflight_failure(
    store: &impl StoreAccess,
    staging: &StageRoot,
    slot: &mut AccountSlot,
    backoff_policy: BackoffPolicy,
    batch_id: &str,
    payload_digest: &str,
    expected_version: i64,
    failure: Failure,
    now_ms: i64,
) -> AccountReport {
    let binding = slot.spec.binding.clone();
    let transient = is_transient_failure(failure);
    let fatal = !transient;
    let next_retry = if transient {
        Some(slot.schedule_backoff(backoff_policy, now_ms))
    } else {
        None
    };
    let anomaly = anomaly_for_failure(failure);
    diag::emit(diag::Diagnostic {
        stage: "schedule.inflight_failure",
        failure,
        anomaly: Some(anomaly),
        kind: None,
        op: None,
        table: None,
        sqlstate: None,
        detail: Some(if fatal {
            "fatal_needs_rebuild"
        } else {
            "transient_retry_wait"
        }),
    });
    let updated = store.with_store(|s| {
        s.record_batch_failure(&BatchFailureRequest {
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            batch_id: batch_id.to_owned(),
            anomaly,
            fatal,
            next_retry_at_ms: next_retry,
            expected_version,
            now_ms,
        })
    });
    match updated {
        Ok(summary) => {
            if fatal {
                let _ = staging.cleanup_completed(&binding, batch_id, payload_digest);
                report(
                    &binding,
                    AccountOutcome::NeedsRebuild {
                        failure: failure_code(failure).to_owned(),
                    },
                    Some(summary),
                )
            } else {
                report(
                    &binding,
                    AccountOutcome::RetryScheduled {
                        batch_id: Some(batch_id.to_owned()),
                        failure: failure_code(failure).to_owned(),
                        next_retry_at_ms: next_retry.unwrap_or(now_ms),
                    },
                    Some(summary),
                )
            }
        }
        Err(err) => {
            let mapped = map_progress_error(err);
            let until = slot.schedule_backoff(backoff_policy, now_ms);
            report(
                &binding,
                AccountOutcome::RetryScheduled {
                    batch_id: Some(batch_id.to_owned()),
                    failure: failure_code(mapped).to_owned(),
                    next_retry_at_ms: until,
                },
                None,
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn verify_audit_confirm_and_ack(
    store: &impl StoreAccess,
    staging: &StageRoot,
    driver: &dyn SyncDriver,
    clock: &dyn Clock,
    backoff_policy: BackoffPolicy,
    slot: &mut AccountSlot,
    batch: &Batch,
    batch_id: &str,
    receipt: &TargetReceipt,
    expected_version: i64,
    recovered: bool,
    deadline: StepDeadline,
) -> AccountReport {
    let binding = slot.spec.binding.clone();
    if let Err(err) = receipt.verify_matches(&binding, batch, batch_id) {
        return record_inflight_failure(
            store,
            staging,
            slot,
            backoff_policy,
            batch_id,
            &batch.payload_digest,
            expected_version,
            err,
            clock.now_ms(),
        );
    }
    if deadline.is_expired(clock.now_ms()) {
        return record_inflight_failure(
            store,
            staging,
            slot,
            backoff_policy,
            batch_id,
            &batch.payload_digest,
            expected_version,
            Failure::Busy,
            clock.now_ms(),
        );
    }
    let audit = match driver.audit_target(&binding, batch, receipt, deadline) {
        Ok(pass) => pass,
        Err(err) => {
            return record_inflight_failure(
                store,
                staging,
                slot,
                backoff_policy,
                batch_id,
                &batch.payload_digest,
                expected_version,
                err,
                clock.now_ms(),
            );
        }
    };
    if let Err(err) = audit.verify_matches(receipt) {
        return record_inflight_failure(
            store,
            staging,
            slot,
            backoff_policy,
            batch_id,
            &batch.payload_digest,
            expected_version,
            err,
            clock.now_ms(),
        );
    }

    let proof = TargetCommitProof {
        workspace_key: binding.workspace_key.clone(),
        generation: binding.generation.clone(),
        target_wid: binding.target_wid,
        batch_id: batch_id.to_owned(),
        target_checkpoint: batch.checkpoint.clone(),
        payload_digest: batch.payload_digest.clone(),
        target_commit_receipt: receipt.target_commit_receipt.clone(),
        committed_at_ms: receipt.committed_at_ms,
        expected_version: Some(expected_version),
    };
    let confirmed_summary = match store.with_store(|s| s.confirm_batch(&proof)) {
        Ok(ConfirmOutcome::Confirmed(summary) | ConfirmOutcome::AlreadyConfirmed(summary)) => {
            summary
        }
        Err(err) => {
            let mapped = map_progress_error(err);
            return record_inflight_failure(
                store,
                staging,
                slot,
                backoff_policy,
                batch_id,
                &batch.payload_digest,
                expected_version,
                mapped,
                clock.now_ms(),
            );
        }
    };

    if !slot.spec.ack_enabled {
        let staging_cleaned = staging
            .cleanup_completed(&binding, batch_id, &batch.payload_digest)
            .unwrap_or(false);
        slot.record_success();
        return report(
            &binding,
            AccountOutcome::Confirmed {
                batch_id: batch_id.to_owned(),
                recovered,
                acked: false,
                staging_cleaned,
            },
            Some(confirmed_summary),
        );
    }

    let permit = match AckPermit::issue(
        &binding,
        batch_id,
        &batch.checkpoint,
        &batch.payload_digest,
        &receipt.target_commit_receipt,
        receipt.committed_at_ms,
    ) {
        Ok(p) => p,
        Err(err) => {
            let until = slot.schedule_backoff(backoff_policy, clock.now_ms());
            return report(
                &binding,
                AccountOutcome::AckRetryScheduled {
                    batch_id: batch_id.to_owned(),
                    failure: failure_code(err).to_owned(),
                    next_retry_at_ms: until,
                },
                Some(confirmed_summary),
            );
        }
    };

    if deadline.is_expired(clock.now_ms()) {
        let until = slot.schedule_backoff(backoff_policy, clock.now_ms());
        return report(
            &binding,
            AccountOutcome::AckRetryScheduled {
                batch_id: batch_id.to_owned(),
                failure: failure_code(Failure::Busy).to_owned(),
                next_retry_at_ms: until,
            },
            Some(confirmed_summary),
        );
    }

    match driver.issue_ack(&permit, &confirmed_summary, deadline) {
        Ok(()) => {
            let acked_summary = match store.with_store(|s| {
                s.mark_batch_acked(
                    &binding.workspace_key,
                    &binding.generation,
                    batch_id,
                    confirmed_summary.state_version,
                    clock.now_ms(),
                )
            }) {
                Ok(acked) => acked,
                Err(err) => {
                    return report(
                        &binding,
                        AccountOutcome::AckRetryScheduled {
                            batch_id: permit.batch_id().to_owned(),
                            failure: failure_code(map_progress_error(err)).to_owned(),
                            next_retry_at_ms: slot.schedule_backoff(backoff_policy, clock.now_ms()),
                        },
                        Some(confirmed_summary),
                    );
                }
            };
            let staging_cleaned = staging
                .cleanup_completed(&binding, batch_id, &batch.payload_digest)
                .unwrap_or(false);
            slot.record_success();
            report(
                &binding,
                AccountOutcome::Confirmed {
                    batch_id: batch_id.to_owned(),
                    recovered,
                    acked: true,
                    staging_cleaned,
                },
                Some(acked_summary),
            )
        }
        Err(err) => {
            let until = slot.schedule_backoff(backoff_policy, clock.now_ms());
            report(
                &binding,
                AccountOutcome::AckRetryScheduled {
                    batch_id: batch_id.to_owned(),
                    failure: failure_code(err).to_owned(),
                    next_retry_at_ms: until,
                },
                Some(confirmed_summary),
            )
        }
    }
}

fn drive_pending_ack(
    store: &impl StoreAccess,
    staging: &StageRoot,
    driver: &dyn SyncDriver,
    clock: &dyn Clock,
    backoff_policy: BackoffPolicy,
    slot: &mut AccountSlot,
    record: &ConfirmedBatchRecord,
    summary: ProgressSummary,
    deadline: StepDeadline,
) -> AccountReport {
    let binding = slot.spec.binding.clone();
    if record.target_wid != binding.target_wid
        || record.workspace_key != binding.workspace_key
        || record.generation != binding.generation
    {
        return report(
            &binding,
            AccountOutcome::Failed {
                failure: failure_code(Failure::Binding).to_owned(),
            },
            Some(summary),
        );
    }
    if deadline.is_expired(clock.now_ms()) {
        let until = slot.schedule_backoff(backoff_policy, clock.now_ms());
        return report(
            &binding,
            AccountOutcome::AckRetryScheduled {
                batch_id: record.batch_id.clone(),
                failure: failure_code(Failure::Busy).to_owned(),
                next_retry_at_ms: until,
            },
            Some(summary),
        );
    }
    let wire_batch = Batch {
        binding: binding.clone(),
        base: record.base_checkpoint.clone(),
        checkpoint: record.target_checkpoint.clone(),
        payload_digest: record.payload_digest.clone(),
    };
    let receipt = TargetReceipt {
        binding: binding.clone(),
        batch_id: record.batch_id.clone(),
        checkpoint: record.target_checkpoint.clone(),
        payload_digest: record.payload_digest.clone(),
        target_commit_receipt: record.target_commit_receipt.clone(),
        committed_at_ms: record.confirmed_at_ms,
    };
    let audit = match driver.audit_target(&binding, &wire_batch, &receipt, deadline) {
        Ok(pass) => pass,
        Err(err) => {
            if is_rebuild_failure(err) {
                let updated = store
                    .with_store(|s| {
                        s.mark_needs_rebuild(
                            &binding.workspace_key,
                            &binding.generation,
                            anomaly_for_failure(err),
                            summary.state_version,
                            clock.now_ms(),
                        )
                    })
                    .ok();
                return report(
                    &binding,
                    AccountOutcome::NeedsRebuild {
                        failure: failure_code(err).to_owned(),
                    },
                    updated.or(Some(summary)),
                );
            }
            let until = slot.schedule_backoff(backoff_policy, clock.now_ms());
            return report(
                &binding,
                AccountOutcome::AckRetryScheduled {
                    batch_id: record.batch_id.clone(),
                    failure: failure_code(err).to_owned(),
                    next_retry_at_ms: until,
                },
                Some(summary),
            );
        }
    };
    if let Err(err) = audit.verify_matches(&receipt) {
        let updated = store
            .with_store(|s| {
                s.mark_needs_rebuild(
                    &binding.workspace_key,
                    &binding.generation,
                    AnomalyCode::TargetRejectedBatch,
                    summary.state_version,
                    clock.now_ms(),
                )
            })
            .ok();
        return report(
            &binding,
            AccountOutcome::NeedsRebuild {
                failure: failure_code(err).to_owned(),
            },
            updated.or(Some(summary)),
        );
    }
    let permit = match AckPermit::issue(
        &binding,
        &record.batch_id,
        &record.target_checkpoint,
        &record.payload_digest,
        &record.target_commit_receipt,
        record.confirmed_at_ms,
    ) {
        Ok(p) => p,
        Err(err) => {
            return report(
                &binding,
                AccountOutcome::Failed {
                    failure: failure_code(err).to_owned(),
                },
                Some(summary),
            );
        }
    };
    match driver.issue_ack(&permit, &summary, deadline) {
        Ok(()) => {
            let acked_summary = match store.with_store(|s| {
                s.mark_batch_acked(
                    &binding.workspace_key,
                    &binding.generation,
                    &record.batch_id,
                    summary.state_version,
                    clock.now_ms(),
                )
            }) {
                Ok(acked) => acked,
                Err(err) => {
                    return report(
                        &binding,
                        AccountOutcome::AckRetryScheduled {
                            batch_id: permit.batch_id().to_owned(),
                            failure: failure_code(map_progress_error(err)).to_owned(),
                            next_retry_at_ms: slot.schedule_backoff(backoff_policy, clock.now_ms()),
                        },
                        Some(summary),
                    );
                }
            };
            let _ = staging
                .cleanup_completed(&binding, &record.batch_id, &record.payload_digest)
                .unwrap_or(false);
            slot.record_success();
            report(
                &binding,
                AccountOutcome::AckCompleted {
                    batch_id: record.batch_id.clone(),
                },
                Some(acked_summary),
            )
        }
        Err(err) => {
            let until = slot.schedule_backoff(backoff_policy, clock.now_ms());
            report(
                &binding,
                AccountOutcome::AckRetryScheduled {
                    batch_id: record.batch_id.clone(),
                    failure: failure_code(err).to_owned(),
                    next_retry_at_ms: until,
                },
                Some(summary),
            )
        }
    }
}

fn drive_inflight_recovery(
    store: &impl StoreAccess,
    staging: &StageRoot,
    driver: &dyn SyncDriver,
    clock: &dyn Clock,
    backoff_policy: BackoffPolicy,
    slot: &mut AccountSlot,
    inflight: InFlightBatch,
    mut summary: ProgressSummary,
    deadline: StepDeadline,
) -> AccountReport {
    let binding = slot.spec.binding.clone();
    if inflight.status == BatchStatus::Staged {
        match store.with_store(|s| {
            s.recover_inflight(
                &binding.workspace_key,
                &binding.generation,
                summary.state_version,
                clock.now_ms(),
            )
        }) {
            Ok(rec) => summary = rec.summary,
            Err(err) => {
                let mapped = map_progress_error(err);
                let until = slot.schedule_backoff(backoff_policy, clock.now_ms());
                return report(
                    &binding,
                    AccountOutcome::RetryScheduled {
                        batch_id: Some(inflight.batch_id),
                        failure: failure_code(mapped).to_owned(),
                        next_retry_at_ms: until,
                    },
                    Some(summary),
                );
            }
        }
    }

    let wire_batch = match batch_from_inflight(&binding, &inflight) {
        Ok(b) => b,
        Err(err) => {
            return record_inflight_failure(
                store,
                staging,
                slot,
                backoff_policy,
                &inflight.batch_id,
                &inflight.payload_digest,
                summary.state_version,
                err,
                clock.now_ms(),
            );
        }
    };

    if deadline.is_expired(clock.now_ms()) {
        return record_inflight_failure(
            store,
            staging,
            slot,
            backoff_policy,
            &inflight.batch_id,
            &inflight.payload_digest,
            summary.state_version,
            Failure::Busy,
            clock.now_ms(),
        );
    }

    // Always query PG receipt FIRST on crash/unknown-commit recovery.
    match driver.lookup_receipt(&binding, &wire_batch, &inflight.batch_id, deadline) {
        Ok(Some(receipt)) => verify_audit_confirm_and_ack(
            store,
            staging,
            driver,
            clock,
            backoff_policy,
            slot,
            &wire_batch,
            &inflight.batch_id,
            &receipt,
            summary.state_version,
            true,
            deadline,
        ),
        Ok(None) => {
            // No PG receipt exists yet: may ONLY retry the exact persisted complete batch.
            let stage_dir = match staging.open_existing_owned(
                &binding,
                &inflight.batch_id,
                &inflight.payload_digest,
            ) {
                Ok(dir) => dir,
                Err(_) => {
                    return record_inflight_failure(
                        store,
                        staging,
                        slot,
                        backoff_policy,
                        &inflight.batch_id,
                        &inflight.payload_digest,
                        summary.state_version,
                        Failure::Integrity,
                        clock.now_ms(),
                    );
                }
            };
            if deadline.is_expired(clock.now_ms()) {
                return record_inflight_failure(
                    store,
                    staging,
                    slot,
                    backoff_policy,
                    &inflight.batch_id,
                    &inflight.payload_digest,
                    summary.state_version,
                    Failure::Busy,
                    clock.now_ms(),
                );
            }
            if let Err(err) = driver.commit_staged_batch(
                &binding,
                &wire_batch,
                &inflight.batch_id,
                &stage_dir,
                deadline,
            ) {
                return record_inflight_failure(
                    store,
                    staging,
                    slot,
                    backoff_policy,
                    &inflight.batch_id,
                    &inflight.payload_digest,
                    summary.state_version,
                    err,
                    clock.now_ms(),
                );
            }
            if deadline.is_expired(clock.now_ms()) {
                return record_inflight_failure(
                    store,
                    staging,
                    slot,
                    backoff_policy,
                    &inflight.batch_id,
                    &inflight.payload_digest,
                    summary.state_version,
                    Failure::UnknownCommit,
                    clock.now_ms(),
                );
            }
            match driver.lookup_receipt(&binding, &wire_batch, &inflight.batch_id, deadline) {
                Ok(Some(receipt)) => verify_audit_confirm_and_ack(
                    store,
                    staging,
                    driver,
                    clock,
                    backoff_policy,
                    slot,
                    &wire_batch,
                    &inflight.batch_id,
                    &receipt,
                    summary.state_version,
                    true,
                    deadline,
                ),
                Ok(None) => record_inflight_failure(
                    store,
                    staging,
                    slot,
                    backoff_policy,
                    &inflight.batch_id,
                    &inflight.payload_digest,
                    summary.state_version,
                    Failure::UnknownCommit,
                    clock.now_ms(),
                ),
                Err(err) => record_inflight_failure(
                    store,
                    staging,
                    slot,
                    backoff_policy,
                    &inflight.batch_id,
                    &inflight.payload_digest,
                    summary.state_version,
                    err,
                    clock.now_ms(),
                ),
            }
        }
        Err(err) => record_inflight_failure(
            store,
            staging,
            slot,
            backoff_policy,
            &inflight.batch_id,
            &inflight.payload_digest,
            summary.state_version,
            err,
            clock.now_ms(),
        ),
    }
}

pub(super) fn drive_account_step(
    store: &impl StoreAccess,
    staging: &StageRoot,
    driver: &dyn SyncDriver,
    clock: &dyn Clock,
    backoff_policy: BackoffPolicy,
    slot: &mut AccountSlot,
    deadline: StepDeadline,
) -> AccountReport {
    let binding = slot.spec.binding.clone();
    let now_ms = clock.now_ms();
    if !binding.valid() || now_ms <= 0 {
        return report(
            &binding,
            AccountOutcome::Failed {
                failure: failure_code(Failure::Invalid).to_owned(),
            },
            None,
        );
    }

    let load_result: Result<(
        ProgressSummary,
        Option<InFlightBatch>,
        Option<ConfirmedBatchRecord>,
    )> = store.with_store(|s| {
        let summary = match s.summary(&binding.workspace_key, None) {
            Ok(existing) => {
                if existing.generation != binding.generation
                    || existing.target_wid != binding.target_wid
                {
                    return Err(Failure::Binding);
                }
                existing
            }
            Err(ProgressError::NotFound) => s
                .init_stream(&InitStreamRequest {
                    workspace_key: binding.workspace_key.clone(),
                    generation: binding.generation.clone(),
                    target_wid: binding.target_wid,
                    now_ms,
                })
                .map_err(map_progress_error)?,
            Err(err) => return Err(map_progress_error(err)),
        };
        let inflight = s
            .active_inflight(&binding.workspace_key, &binding.generation)
            .map_err(map_progress_error)?;
        let pending_ack = if slot.spec.ack_enabled {
            s.pending_ack(&binding.workspace_key, &binding.generation)
                .map_err(map_progress_error)?
        } else {
            None
        };
        Ok((summary, inflight, pending_ack))
    });

    let (summary, inflight, pending_ack) = match load_result {
        Ok(loaded) => loaded,
        Err(err) => {
            return report(
                &binding,
                AccountOutcome::Failed {
                    failure: failure_code(err).to_owned(),
                },
                None,
            );
        }
    };

    match summary.status {
        SyncStatus::Paused => {
            return report(&binding, AccountOutcome::SkippedPaused, Some(summary));
        }
        SyncStatus::NeedsRebuild => {
            return report(
                &binding,
                AccountOutcome::NeedsRebuild {
                    failure: failure_code(Failure::Rebuild).to_owned(),
                },
                Some(summary),
            );
        }
        SyncStatus::Superseded => {
            return report(
                &binding,
                AccountOutcome::Failed {
                    failure: failure_code(Failure::Binding).to_owned(),
                },
                Some(summary),
            );
        }
        SyncStatus::Initialized
        | SyncStatus::Ready
        | SyncStatus::BatchStaged
        | SyncStatus::RetryWait => {}
    }

    let wait_until = match (
        slot.active_backoff(now_ms),
        summary.next_retry_at_ms.filter(|&t| now_ms < t),
    ) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    if let Some(until_ms) = wait_until {
        return report(
            &binding,
            AccountOutcome::BackoffWaiting { until_ms },
            Some(summary),
        );
    }

    if let Some(in_flight) = inflight {
        return drive_inflight_recovery(
            store,
            staging,
            driver,
            clock,
            backoff_policy,
            slot,
            in_flight,
            summary,
            deadline,
        );
    }

    if let Some(ack_record) = pending_ack {
        return drive_pending_ack(
            store,
            staging,
            driver,
            clock,
            backoff_policy,
            slot,
            &ack_record,
            summary,
            deadline,
        );
    }

    if deadline.is_expired(clock.now_ms()) {
        let until = slot.schedule_backoff(backoff_policy, clock.now_ms());
        return report(
            &binding,
            AccountOutcome::RetryScheduled {
                batch_id: None,
                failure: failure_code(Failure::Busy).to_owned(),
                next_retry_at_ms: until,
            },
            Some(summary),
        );
    }

    let observed = match driver.observe(&binding, deadline) {
        Ok(obs) => obs,
        Err(err) => {
            if is_rebuild_failure(err) {
                let updated = store
                    .with_store(|s| {
                        s.mark_needs_rebuild(
                            &binding.workspace_key,
                            &binding.generation,
                            anomaly_for_failure(err),
                            summary.state_version,
                            clock.now_ms(),
                        )
                    })
                    .ok();
                return report(
                    &binding,
                    AccountOutcome::NeedsRebuild {
                        failure: failure_code(err).to_owned(),
                    },
                    updated.or(Some(summary)),
                );
            }
            let until = slot.schedule_backoff(backoff_policy, clock.now_ms());
            return report(
                &binding,
                AccountOutcome::RetryScheduled {
                    batch_id: None,
                    failure: failure_code(err).to_owned(),
                    next_retry_at_ms: until,
                },
                Some(summary),
            );
        }
    };

    let obs_summary = match store.with_store(|s| {
        s.record_observation(&SourceObservation {
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            core: observed.core,
            runtime: observed.runtime,
            observed_at_ms: clock.now_ms(),
            expected_version: Some(summary.state_version),
        })
    }) {
        Ok(s) => s,
        Err(err) => {
            let mapped = map_progress_error(err);
            let until = slot.schedule_backoff(backoff_policy, clock.now_ms());
            return report(
                &binding,
                AccountOutcome::RetryScheduled {
                    batch_id: None,
                    failure: failure_code(mapped).to_owned(),
                    next_retry_at_ms: until,
                },
                Some(summary),
            );
        }
    };

    if obs_summary.needs_rebuild {
        return report(
            &binding,
            AccountOutcome::NeedsRebuild {
                failure: failure_code(Failure::Rebuild).to_owned(),
            },
            Some(obs_summary),
        );
    }

    let (kind, base_checkpoint) = if obs_summary.baseline_confirmed {
        let Some(confirmed) = obs_summary.confirmed_checkpoint else {
            return report(
                &binding,
                AccountOutcome::NeedsRebuild {
                    failure: failure_code(Failure::Integrity).to_owned(),
                },
                Some(obs_summary),
            );
        };
        if observed.core.head <= confirmed.core_seq
            && observed.runtime.head <= confirmed.runtime_seq
        {
            slot.record_success();
            return report(&binding, AccountOutcome::UpToDate, Some(obs_summary));
        }
        (
            BatchKind::Incremental,
            Some(checkpoint_from_summary(&binding, confirmed)),
        )
    } else {
        (BatchKind::Baseline, None)
    };

    if deadline.is_expired(clock.now_ms()) {
        let until = slot.schedule_backoff(backoff_policy, clock.now_ms());
        return report(
            &binding,
            AccountOutcome::RetryScheduled {
                batch_id: None,
                failure: failure_code(Failure::Busy).to_owned(),
                next_retry_at_ms: until,
            },
            Some(obs_summary),
        );
    }

    let pending_dir = match staging.begin_pending(&binding) {
        Ok(dir) => dir,
        Err(err) => {
            let until = slot.schedule_backoff(backoff_policy, clock.now_ms());
            return report(
                &binding,
                AccountOutcome::RetryScheduled {
                    batch_id: None,
                    failure: failure_code(err).to_owned(),
                    next_retry_at_ms: until,
                },
                Some(obs_summary),
            );
        }
    };

    let prepared = match driver.prepare_batch(
        &binding,
        kind,
        base_checkpoint.as_ref(),
        &pending_dir,
        deadline,
    ) {
        Ok(p) => p,
        Err(err) => {
            drop(pending_dir);
            if is_rebuild_failure(err) {
                let updated = store
                    .with_store(|s| {
                        s.mark_needs_rebuild(
                            &binding.workspace_key,
                            &binding.generation,
                            anomaly_for_failure(err),
                            obs_summary.state_version,
                            clock.now_ms(),
                        )
                    })
                    .ok();
                return report(
                    &binding,
                    AccountOutcome::NeedsRebuild {
                        failure: failure_code(err).to_owned(),
                    },
                    updated.or(Some(obs_summary)),
                );
            }
            if err == Failure::Capacity {
                let _ = slot.schedule_backoff(backoff_policy, clock.now_ms());
                return report(
                    &binding,
                    AccountOutcome::Failed {
                        failure: failure_code(Failure::Capacity).to_owned(),
                    },
                    Some(obs_summary),
                );
            }
            let until = slot.schedule_backoff(backoff_policy, clock.now_ms());
            return report(
                &binding,
                AccountOutcome::RetryScheduled {
                    batch_id: None,
                    failure: failure_code(err).to_owned(),
                    next_retry_at_ms: until,
                },
                Some(obs_summary),
            );
        }
    };

    let batch_id = match prepared.validate(&binding, kind) {
        Ok(id) => id,
        Err(err) => {
            drop(pending_dir);
            let _ = slot.schedule_backoff(backoff_policy, clock.now_ms());
            return report(
                &binding,
                AccountOutcome::Failed {
                    failure: failure_code(err).to_owned(),
                },
                Some(obs_summary),
            );
        }
    };

    // A writer can commit between the initial poll and the pinned backup.
    // Only the observation made inside that exact backup can authorize staging.
    let obs_summary = if prepared.observed != observed {
        match store.with_store(|s| {
            s.record_observation(&SourceObservation {
                workspace_key: binding.workspace_key.clone(),
                generation: binding.generation.clone(),
                core: prepared.observed.core,
                runtime: prepared.observed.runtime,
                expected_version: Some(obs_summary.state_version),
                observed_at_ms: clock.now_ms(),
            })
        }) {
            Ok(next) if !next.needs_rebuild => next,
            Ok(next) => {
                return report(
                    &binding,
                    AccountOutcome::NeedsRebuild {
                        failure: failure_code(Failure::Rebuild).to_owned(),
                    },
                    Some(next),
                );
            }
            Err(err) => {
                return report(
                    &binding,
                    AccountOutcome::RetryScheduled {
                        batch_id: None,
                        failure: failure_code(map_progress_error(err)).to_owned(),
                        next_retry_at_ms: slot.schedule_backoff(backoff_policy, clock.now_ms()),
                    },
                    Some(obs_summary),
                );
            }
        }
    } else {
        obs_summary
    };

    let stage_dir = match staging.publish_batch(
        pending_dir,
        &binding,
        &batch_id,
        &prepared.batch.payload_digest,
    ) {
        Ok(dir) => dir,
        Err(err) => {
            let until = slot.schedule_backoff(backoff_policy, clock.now_ms());
            return report(
                &binding,
                AccountOutcome::RetryScheduled {
                    batch_id: Some(batch_id),
                    failure: failure_code(err).to_owned(),
                    next_retry_at_ms: until,
                },
                Some(obs_summary),
            );
        }
    };

    let staged = match store.with_store(|s| {
        s.stage_batch(&StageBatchRequest {
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            target_wid: binding.target_wid,
            kind,
            base_checkpoint: prepared.batch.base.clone(),
            target_checkpoint: prepared.batch.checkpoint.clone(),
            payload_digest: prepared.batch.payload_digest.clone(),
            event_count: prepared.event_count,
            expected_version: obs_summary.state_version,
            now_ms: clock.now_ms(),
        })
    }) {
        Ok(staged) => staged,
        Err(err) => {
            if err != ProgressError::BatchInFlight {
                let _ =
                    staging.cleanup_completed(&binding, &batch_id, &prepared.batch.payload_digest);
            }
            let mapped = map_progress_error(err);
            if is_rebuild_failure(mapped) {
                let updated = store
                    .with_store(|s| {
                        s.mark_needs_rebuild(
                            &binding.workspace_key,
                            &binding.generation,
                            anomaly_for_failure(mapped),
                            obs_summary.state_version,
                            clock.now_ms(),
                        )
                    })
                    .ok();
                return report(
                    &binding,
                    AccountOutcome::NeedsRebuild {
                        failure: failure_code(mapped).to_owned(),
                    },
                    updated.or(Some(obs_summary)),
                );
            }
            let until = slot.schedule_backoff(backoff_policy, clock.now_ms());
            return report(
                &binding,
                AccountOutcome::RetryScheduled {
                    batch_id: None,
                    failure: failure_code(mapped).to_owned(),
                    next_retry_at_ms: until,
                },
                Some(obs_summary),
            );
        }
    };

    if deadline.is_expired(clock.now_ms()) {
        return record_inflight_failure(
            store,
            staging,
            slot,
            backoff_policy,
            &batch_id,
            &prepared.batch.payload_digest,
            staged.summary.state_version,
            Failure::Busy,
            clock.now_ms(),
        );
    }

    if let Err(err) =
        driver.commit_staged_batch(&binding, &prepared.batch, &batch_id, &stage_dir, deadline)
    {
        return record_inflight_failure(
            store,
            staging,
            slot,
            backoff_policy,
            &batch_id,
            &prepared.batch.payload_digest,
            staged.summary.state_version,
            err,
            clock.now_ms(),
        );
    }

    if deadline.is_expired(clock.now_ms()) {
        return record_inflight_failure(
            store,
            staging,
            slot,
            backoff_policy,
            &batch_id,
            &prepared.batch.payload_digest,
            staged.summary.state_version,
            Failure::UnknownCommit,
            clock.now_ms(),
        );
    }

    // Always verify exact PG commit receipt in an independent read transaction
    // before running audit_target and ProgressStore::confirm_batch.
    match driver.lookup_receipt(&binding, &prepared.batch, &batch_id, deadline) {
        Ok(Some(receipt)) => verify_audit_confirm_and_ack(
            store,
            staging,
            driver,
            clock,
            backoff_policy,
            slot,
            &prepared.batch,
            &batch_id,
            &receipt,
            staged.summary.state_version,
            false,
            deadline,
        ),
        Ok(None) => record_inflight_failure(
            store,
            staging,
            slot,
            backoff_policy,
            &batch_id,
            &prepared.batch.payload_digest,
            staged.summary.state_version,
            Failure::UnknownCommit,
            clock.now_ms(),
        ),
        Err(err) => record_inflight_failure(
            store,
            staging,
            slot,
            backoff_policy,
            &batch_id,
            &prepared.batch.payload_digest,
            staged.summary.state_version,
            err,
            clock.now_ms(),
        ),
    }
}
