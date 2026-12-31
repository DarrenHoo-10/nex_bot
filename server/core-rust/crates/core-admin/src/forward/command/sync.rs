use super::{Selection, private};
use crate::{
    forward::{
        Checkpoint, Source, audit, baseline, diag,
        peer::Peers,
        progress::{BatchKind, ProgressStore, ProgressSummary, TargetCommitProof},
        project, reader,
        schedule::{self, Clock, StageRoot, StepDeadline, SystemClock},
        snapshot, target,
        wire::{self, Batch, Binding, Failure, Image, Result},
    },
    import::Secrets,
    switch::files,
};
use serde::Deserialize;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::Read,
    path::{Path, PathBuf},
};
use tokio::runtime::Runtime;
use zeroize::Zeroizing;

#[derive(Deserialize)]
#[serde(transparent)]
struct Request(#[serde(deserialize_with = "files::named")] Config);

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Config {
    version: u8,
    state: PathBuf,
    data: PathBuf,
    accounts: Vec<Account>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Account {
    #[serde(deserialize_with = "files::named")]
    binding: Binding,
    primary: bool,
    #[serde(deserialize_with = "files::named")]
    peers: Peers,
    ack_dir: Option<PathBuf>,
    stickers: Option<PathBuf>,
}

struct Driver {
    rt: Runtime,
    data: PathBuf,
    state: PathBuf,
    staging: StageRoot,
    accounts: BTreeMap<String, Account>,
    audited: RefCell<Option<(Batch, TargetCommitProof, audit::AuditSummary)>>,
}

fn check_time(deadline: StepDeadline) -> Result<()> {
    if deadline.is_expired(SystemClock.now_ms()) {
        return Err(Failure::Busy);
    }
    Ok(())
}

pub(super) fn directory(path: &Path) -> Result<()> {
    baseline::validate_path_syntax(path)?;
    private(path, true).map_err(|_| Failure::Permission)?;
    if path.canonicalize().map_err(|_| Failure::Permission)? != path {
        return Err(Failure::Permission);
    }
    Ok(())
}

pub(super) fn open_key(path: &Path) -> Result<Zeroizing<[u8; 32]>> {
    private(path, false).map_err(|_| Failure::Permission)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = options.open(path).map_err(|_| Failure::Permission)?;
    let meta = file.metadata().map_err(|_| Failure::Permission)?;
    if !meta.is_file() || meta.len() != 32 {
        return Err(Failure::Permission);
    }
    let mut key = Zeroizing::new([0; 32]);
    file.read_exact(&mut *key)
        .map_err(|_| Failure::Permission)?;
    Ok(key)
}

impl Driver {
    fn account(&self, binding: &Binding) -> Result<&Account> {
        self.accounts
            .get(&binding.workspace_key)
            .filter(|a| a.binding == *binding)
            .ok_or(Failure::Binding)
    }

    fn source(&self, binding: &Binding) -> Result<(Selection, PathBuf)> {
        let selection = Selection {
            version: 1,
            data: self.data.clone(),
            primary: self.account(binding)?.primary,
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            destination: None,
        };
        let dir = selection
            .workspace()
            .map_err(baseline::map_snapshot_error)?;
        Ok((selection, dir))
    }

    fn keys(&self, binding: &Binding) -> Result<(Secrets, Zeroizing<[u8; 32]>)> {
        let account = self.account(binding)?;
        let dir = self.state.join("keys");
        directory(&dir)?;
        let key = open_key(&dir.join(format!("{}.shadow", binding.workspace_key)))?;
        let secrets = Secrets::load(
            &self.data,
            (!account.primary).then_some(binding.workspace_key.as_str()),
        )
        .map_err(|_| Failure::Permission)?;
        Ok((secrets, key))
    }

    fn project_snapshot(
        &self,
        dir: &Path,
        batch: &Batch,
        digest: Option<&str>,
    ) -> Result<Vec<wire::Block>> {
        let scope = if self.account(&batch.binding)?.primary {
            crate::forward::finalize::SourceScope::Root
        } else {
            crate::forward::finalize::SourceScope::SubAccount
        };
        let (secrets, key) = self.keys(&batch.binding)?;
        let verified = baseline::recover_for_scope(
            dir,
            batch.binding.clone(),
            &secrets,
            batch.kind(),
            batch.base.as_ref(),
            &batch.checkpoint,
            digest,
            scope,
            |core, _, _| baseline::verify_workspace_identity(core, &batch.binding.workspace_key),
        )?;
        let dirty = batch.base.as_ref().map(|_| {
            [Source::Core, Source::Runtime]
                .into_iter()
                .flat_map(|s| verified.changed_tables().tables(s))
                .map(str::to_owned)
                .collect::<BTreeSet<_>>()
        });
        let blocks = project::project(dir, batch, dirty.as_ref(), &secrets, &key)?;
        verified.reverify_unchanged()?;
        verified.close()?;
        Ok(blocks)
    }

    fn with_pg<T>(
        &self,
        binding: &Binding,
        deadline: StepDeadline,
        write: bool,
        work: impl AsyncFnOnce(&crate::forward::peer::Pools) -> Result<T>,
    ) -> Result<T> {
        let peers = &self.account(binding)?.peers;
        check_time(deadline)?;
        self.rt.block_on(async {
            let pools = peers.connect().await?;
            let result = tokio::time::timeout(
                deadline.remaining_duration(SystemClock.now_ms()),
                work(&pools),
            )
            .await;
            pools.close().await;
            result.map_err(|_| {
                if write {
                    Failure::UnknownCommit
                } else {
                    Failure::Busy
                }
            })?
        })
    }
}

fn map_observed_source_error(err: Failure) -> snapshot::SnapshotError {
    match err {
        Failure::Busy => snapshot::SnapshotError::Busy,
        Failure::Source => snapshot::SnapshotError::Database,
        Failure::Integrity => snapshot::SnapshotError::Integrity,
        _ => snapshot::SnapshotError::Watermark,
    }
}

/// Maps transient live-observe contention during pre-commit recheck to
/// retryable `Failure::Busy` so an already-staged batch is retried rather than
/// abandoned into `needs_rebuild`.
fn classify_precommit_observe_error(err: Failure, kind: BatchKind) -> Failure {
    match err {
        Failure::Conflict => {
            diag::emit(diag::Diagnostic {
                stage: "commit.live_observe",
                failure: Failure::Busy,
                anomaly: None,
                kind: Some(kind),
                op: Some("OBSERVE"),
                table: None,
                sqlstate: None,
                detail: Some("live_window_consistency"),
            });
            Failure::Busy
        }
        other => {
            diag::emit(diag::Diagnostic {
                stage: "commit.live_observe",
                failure: other,
                anomaly: None,
                kind: Some(kind),
                op: Some("OBSERVE"),
                table: None,
                sqlstate: None,
                detail: Some("live_observe_failed"),
            });
            other
        }
    }
}

impl schedule::SyncDriver for Driver {
    fn observe(&self, binding: &Binding, deadline: StepDeadline) -> Result<schedule::ObservedPair> {
        check_time(deadline)?;
        let (selection, dir) = self.source(binding)?;
        snapshot::with_snapshot(&dir, &binding.workspace_key, |core, runtime, cp| {
            selection.verify(core, runtime, cp)?;
            Ok(schedule::ObservedPair {
                core: baseline::read_observed_source(core, &cp.core)
                    .map_err(map_observed_source_error)?,
                runtime: baseline::read_observed_source(runtime, &cp.runtime)
                    .map_err(map_observed_source_error)?,
            })
        })
        .map_err(baseline::map_snapshot_error)
    }

    fn prepare_batch(
        &self,
        binding: &Binding,
        kind: BatchKind,
        base: Option<&Checkpoint>,
        stage: &schedule::PendingStageDir,
        deadline: StepDeadline,
    ) -> Result<schedule::PreparedBatch> {
        check_time(deadline)?;
        let (selection, workspace) = self.source(binding)?;
        let dir = stage.path().join("snapshot");
        let request = baseline::CaptureRequest {
            workspace_dir: &workspace,
            destination: &dir,
            binding: binding.clone(),
            prior: base,
            consume_options: reader::ConsumeOptions {
                max_batch_events: reader::MAX_BATCH_EVENTS,
                ..Default::default()
            },
            observed_at_ms: None,
        };
        let baseline::CaptureOutcome::Captured(snapshot) =
            baseline::capture(&request, |core, runtime, cp| {
                selection
                    .verify(core, runtime, cp)
                    .map_err(baseline::map_snapshot_error)
            })?
        else {
            return Err(Failure::Conflict);
        };
        if snapshot.kind != kind || snapshot.prior.as_ref() != base {
            return Err(Failure::Binding);
        }
        check_time(deadline)?;
        let mut batch = Batch {
            binding: binding.clone(),
            base: base.cloned(),
            checkpoint: snapshot.checkpoint,
            payload_digest: String::new(),
        };
        let blocks = self.project_snapshot(&dir, &batch, Some(&snapshot.plan.plan_digest))?;
        batch.payload_digest = wire::payload_digest(&blocks)?;
        let event_count =
            i64::try_from(snapshot.plan.event_count).map_err(|_| Failure::Capacity)?;
        let observed = schedule::ObservedPair {
            core: snapshot.observation.core,
            runtime: snapshot.observation.runtime,
        };
        Ok(schedule::PreparedBatch {
            batch,
            event_count,
            observed,
            block_count: blocks.len(),
            total_ciphertext_bytes: blocks.iter().map(|b| b.ciphertext.len()).sum(),
        })
    }

    fn commit_staged_batch(
        &self,
        binding: &Binding,
        batch: &Batch,
        id: &str,
        stage: &schedule::BatchStageDir,
        deadline: StepDeadline,
    ) -> Result<()> {
        if batch.binding != *binding
            || batch.id()? != id
            || stage.batch_id() != id
            || stage.payload_digest() != batch.payload_digest
        {
            return Err(Failure::Binding);
        }
        let dir = stage.path().join("snapshot");
        let blocks = self.project_snapshot(&dir, batch, None)?;
        if wire::payload_digest(&blocks)? != batch.payload_digest {
            diag::emit(diag::Diagnostic {
                stage: "commit.reproject",
                failure: Failure::Integrity,
                anomaly: None,
                kind: Some(batch.kind()),
                op: Some("PROJECT"),
                table: None,
                sqlstate: None,
                detail: Some("staged_payload_digest_mismatch"),
            });
            return Err(Failure::Integrity);
        }
        let image = Image {
            batch: batch.clone(),
            blocks,
        };
        // Recovery may outlive the capture generation or a pending account deletion.
        let live = self
            .observe(binding, deadline)
            .map_err(|err| classify_precommit_observe_error(err, batch.kind()))?;
        for (source, saved) in [
            (live.core, &batch.checkpoint.core),
            (live.runtime, &batch.checkpoint.runtime),
        ] {
            if source.schema_version != saved.schema_version
                || source.head < saved.seq
                || source.floor > saved.seq
            {
                diag::emit(diag::Diagnostic {
                    stage: "commit.live_check",
                    failure: Failure::Rebuild,
                    anomaly: None,
                    kind: Some(batch.kind()),
                    op: Some("VERIFY"),
                    table: None,
                    sqlstate: None,
                    detail: Some("live_watermark_incompatible"),
                });
                return Err(Failure::Rebuild);
            }
        }
        self.with_pg(binding, deadline, true, async |pools| {
            target::apply(&pools.importer, &image).await.map(drop)
        })
    }

    fn lookup_receipt(
        &self,
        binding: &Binding,
        batch: &Batch,
        id: &str,
        deadline: StepDeadline,
    ) -> Result<Option<schedule::TargetReceipt>> {
        if batch.binding != *binding || batch.id()? != id {
            return Err(Failure::Binding);
        }
        let proof = self.with_pg(binding, deadline, false, async |pools| {
            target::lookup(&pools.importer, batch).await
        })?;
        Ok(proof.map(|p| schedule::TargetReceipt {
            binding: binding.clone(),
            batch_id: p.batch_id,
            checkpoint: p.target_checkpoint,
            payload_digest: p.payload_digest,
            target_commit_receipt: p.target_commit_receipt,
            committed_at_ms: p.committed_at_ms,
        }))
    }

    fn audit_target(
        &self,
        binding: &Binding,
        batch: &Batch,
        receipt: &schedule::TargetReceipt,
        deadline: StepDeadline,
    ) -> Result<schedule::AuditPass> {
        self.audited.replace(None);
        receipt.verify_matches(binding, batch, &batch.id()?)?;
        let stage = self.staging.open_existing_owned(
            binding,
            &receipt.batch_id,
            &receipt.payload_digest,
        )?;
        let dir = stage.path().join("snapshot");
        let (secrets, key) = self.keys(binding)?;
        let proof = TargetCommitProof {
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            target_wid: binding.target_wid,
            batch_id: receipt.batch_id.clone(),
            target_checkpoint: receipt.checkpoint.clone(),
            payload_digest: receipt.payload_digest.clone(),
            target_commit_receipt: receipt.target_commit_receipt.clone(),
            committed_at_ms: receipt.committed_at_ms,
            expected_version: None,
        };
        let report = self.with_pg(binding, deadline, false, async |pools| {
            audit::verify(&pools.shadow, &dir, batch, &proof, &secrets, &key).await
        })?;
        self.audited.replace(Some((batch.clone(), proof, report)));
        Ok(schedule::AuditPass {
            binding: binding.clone(),
            batch_id: receipt.batch_id.clone(),
            checkpoint: receipt.checkpoint.clone(),
            payload_digest: receipt.payload_digest.clone(),
            target_commit_receipt: receipt.target_commit_receipt.clone(),
            audited_at_ms: SystemClock.now_ms(),
        })
    }

    fn issue_ack(
        &self,
        permit: &schedule::AckPermit,
        confirmed: &ProgressSummary,
        deadline: StepDeadline,
    ) -> Result<()> {
        check_time(deadline)?;
        let (batch, proof, report) = self.audited.take().ok_or(Failure::Integrity)?;
        if permit.binding() != &batch.binding
            || permit.batch_id() != proof.batch_id
            || permit.checkpoint() != &batch.checkpoint
            || permit.target_commit_receipt() != proof.target_commit_receipt
            || permit.confirmed_at_ms() != proof.committed_at_ms
            || permit.payload_digest() != proof.payload_digest
        {
            return Err(Failure::Binding);
        }
        let dir = self
            .account(permit.binding())?
            .ack_dir
            .as_deref()
            .ok_or(Failure::Permission)?;
        self.observe(permit.binding(), deadline)?;
        report.publish_ack(dir, &batch, &proof, confirmed)
    }
}

pub(super) fn once(path: &Path) -> Result<usize> {
    if !cfg!(unix) {
        return Err(Failure::Permission);
    }
    directory(path.parent().ok_or(Failure::Invalid)?)?;
    private(path, false).map_err(|_| Failure::Permission)?;
    let Request(config) = files::json(path).map_err(|_| Failure::Invalid)?;
    if config.version != 1 || config.accounts.is_empty() {
        return Err(Failure::Invalid);
    }
    directory(&config.data)?;
    directory(&config.state)?;
    if config.state.starts_with(&config.data) || config.data.starts_with(&config.state) {
        return Err(Failure::Permission);
    }
    let lock = File::open(&config.state).map_err(|_| Failure::Permission)?;
    lock.try_lock().map_err(|_| Failure::Busy)?;
    // The image mapper pins a single directory for the lifetime of this process.
    let stickers = config.accounts.iter().find_map(|a| a.stickers.as_deref());
    if stickers.is_some() && config.accounts.len() != 1 {
        return Err(Failure::Binding);
    }
    super::configure_projection(stickers)?;
    let mut accounts = BTreeMap::new();
    let mut specs = Vec::new();
    let mut primary = false;
    for account in config.accounts {
        if account.primary && primary {
            return Err(Failure::Binding);
        }
        primary |= account.primary;
        if let Some(dir) = &account.ack_dir {
            directory(dir)?;
            if dir.starts_with(&config.data) {
                return Err(Failure::Permission);
            }
        }
        specs.push(schedule::AccountSpec::new(
            account.binding.clone(),
            account.ack_dir.is_some(),
        )?);
        if accounts
            .insert(account.binding.workspace_key.clone(), account)
            .is_some()
        {
            return Err(Failure::Binding);
        }
    }
    let stage = config.state.join("staging");
    let mut scheduler = schedule::Scheduler::new(
        schedule::SchedulerConfig {
            account_timeout_ms: 300_000,
            round_budget_ms: 600_000,
            ..Default::default()
        },
        stage.clone(),
    )?;
    let mut store =
        ProgressStore::open(&config.state.join("progress.db")).map_err(|_| Failure::Storage)?;
    // Each CLI call is one round. Older observations take priority across calls.
    specs.sort_by_key(|s| {
        store
            .summary(&s.binding.workspace_key, None)
            .ok()
            .map(|p| p.updated_at_ms)
            .unwrap_or(0)
    });
    scheduler.register_accounts(specs)?;
    let driver = Driver {
        rt: tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| Failure::Storage)?,
        accounts,
        data: config.data,
        state: config.state,
        staging: StageRoot::open(stage)?,
        audited: RefCell::new(None),
    };
    let report = scheduler.run_round(&mut store, &driver, &SystemClock)?;
    let mut failed = false;
    for entry in &report.accounts {
        use schedule::AccountOutcome::*;
        match &entry.outcome {
            UpToDate => println!("shadow: up to date"),
            Confirmed { acked, .. } => println!("shadow: verified, ack_published={acked}"),
            AckCompleted { .. } => println!("shadow: ack published"),
            SkippedPaused => println!("shadow: paused"),
            BackoffWaiting { .. } => {
                failed = true;
                eprintln!("shadow: backoff");
            }
            Failed { failure }
            | RetryScheduled { failure, .. }
            | AckRetryScheduled { failure, .. }
            | NeedsRebuild { failure } => {
                failed = true;
                if let Some(anomaly) = entry.summary.as_ref().and_then(|s| s.last_anomaly) {
                    eprintln!("shadow: {failure} anomaly={}", anomaly.as_str());
                } else {
                    eprintln!("shadow: {failure}");
                }
            }
        }
    }
    if failed || report.accounts.len() != driver.accounts.len() {
        return Err(Failure::Conflict);
    }
    Ok(report.accounts.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observed_source_busy_is_preserved_not_turned_into_watermark_rebuild() {
        assert_eq!(
            map_observed_source_error(Failure::Busy),
            snapshot::SnapshotError::Busy
        );
        assert_eq!(
            map_observed_source_error(Failure::Source),
            snapshot::SnapshotError::Database
        );
        assert_eq!(
            map_observed_source_error(Failure::Rebuild),
            snapshot::SnapshotError::Watermark
        );
    }

    #[test]
    fn precommit_live_observe_consistency_contention_retries_as_busy() {
        assert_eq!(
            classify_precommit_observe_error(Failure::Conflict, BatchKind::Incremental),
            Failure::Busy
        );
        assert_eq!(
            classify_precommit_observe_error(Failure::Busy, BatchKind::Incremental),
            Failure::Busy
        );
        // Genuine rebuild / privacy / binding failures remain fatal.
        assert_eq!(
            classify_precommit_observe_error(Failure::Rebuild, BatchKind::Incremental),
            Failure::Rebuild
        );
        assert_eq!(
            classify_precommit_observe_error(Failure::Privacy, BatchKind::Incremental),
            Failure::Privacy
        );
        assert_eq!(
            classify_precommit_observe_error(Failure::Binding, BatchKind::Incremental),
            Failure::Binding
        );
    }
}
