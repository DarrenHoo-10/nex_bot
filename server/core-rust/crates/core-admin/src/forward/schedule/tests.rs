use super::super::{
    Checkpoint, Source, Watermark,
    progress::{
        BatchKind, ObservedSource, ProgressStore, SourceState, SyncStatus, derive_workspace_key,
    },
    wire::{Batch, Binding, Failure, Result},
};
use super::*;
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicI64, Ordering},
    },
};
use uuid::Uuid;

struct FakeClock(AtomicI64);

impl FakeClock {
    fn new(ms: i64) -> Self {
        Self(AtomicI64::new(ms))
    }

    fn advance(&self, delta_ms: i64) {
        self.0.fetch_add(delta_ms, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir());
        let dir = base.join(format!("r449-sched-{tag}-{}", Uuid::new_v4()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        }
        #[cfg(not(unix))]
        {
            fs::create_dir(&dir).unwrap();
        }
        Self(dir)
    }

    fn path(&self) -> PathBuf {
        self.0.clone()
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn hex_repeat(ch: char, len: usize) -> String {
    std::iter::repeat_n(ch, len).collect()
}

fn make_binding(subject: &str, gen_char: char) -> Binding {
    Binding {
        workspace_key: derive_workspace_key("https://user.nexorai.com.cn", subject).unwrap(),
        generation: hex_repeat(gen_char, 32),
        target_wid: Uuid::new_v4(),
        cut_id: Uuid::new_v4(),
        cut_epoch: 1,
    }
}

fn make_checkpoint(binding: &Binding, core_seq: i64, runtime_seq: i64) -> Checkpoint {
    Checkpoint {
        core: Watermark {
            source: Source::Core,
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            schema_version: 10,
            seq: core_seq,
        },
        runtime: Watermark {
            source: Source::Runtime,
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            schema_version: 5,
            seq: runtime_seq,
        },
    }
}

#[derive(Default)]
struct MockAccountBehavior {
    observed: Option<ObservedPair>,
    fail_observe: Option<Failure>,
    fail_prepare: Option<Failure>,
    fail_commit: Option<Failure>,
    commit_stores_receipt_despite_err: bool,
    fail_lookup: Option<Failure>,
    fail_audit: Option<Failure>,
    fail_ack: Option<Failure>,
    oversize_blocks: bool,
    receipts: BTreeMap<String, TargetReceipt>,
    commits_attempted: Vec<String>,
    lookups_called: Vec<String>,
    audits_called: Vec<String>,
    acks_issued: Vec<String>,
}

struct MockDriver {
    clock: FakeClock,
    accounts: Mutex<BTreeMap<String, MockAccountBehavior>>,
}

impl MockDriver {
    fn new(start_ms: i64) -> Self {
        Self {
            clock: FakeClock::new(start_ms),
            accounts: Mutex::new(BTreeMap::new()),
        }
    }

    fn set_observed(&self, wk: &str, core_head: i64, runtime_head: i64) {
        let mut map = self.accounts.lock().unwrap();
        let entry = map.entry(wk.to_owned()).or_default();
        entry.observed = Some(ObservedPair {
            core: ObservedSource {
                schema_version: 10,
                floor: 0,
                head: core_head,
                state: SourceState::Active,
            },
            runtime: ObservedSource {
                schema_version: 5,
                floor: 0,
                head: runtime_head,
                state: SourceState::Active,
            },
        });
    }

    fn with_account<T>(&self, wk: &str, f: impl FnOnce(&mut MockAccountBehavior) -> T) -> T {
        let mut map = self.accounts.lock().unwrap();
        let entry = map.entry(wk.to_owned()).or_default();
        f(entry)
    }
}

impl SyncDriver for MockDriver {
    fn observe(&self, binding: &Binding, _deadline: StepDeadline) -> Result<ObservedPair> {
        let mut map = self.accounts.lock().unwrap();
        let acct = map.entry(binding.workspace_key.clone()).or_default();
        if let Some(err) = acct.fail_observe.take() {
            return Err(err);
        }
        acct.observed.ok_or(Failure::Source)
    }

    fn prepare_batch(
        &self,
        binding: &Binding,
        _kind: BatchKind,
        base: Option<&Checkpoint>,
        stage_dir: &PendingStageDir,
        _deadline: StepDeadline,
    ) -> Result<PreparedBatch> {
        let mut map = self.accounts.lock().unwrap();
        let acct = map.entry(binding.workspace_key.clone()).or_default();
        if let Some(err) = acct.fail_prepare.take() {
            return Err(err);
        }
        let obs = acct.observed.ok_or(Failure::Source)?;
        let cp = make_checkpoint(binding, obs.core.head, obs.runtime.head);
        let payload_digest = hex_repeat('d', 64);
        let batch = Batch {
            binding: binding.clone(),
            base: base.cloned(),
            checkpoint: cp,
            payload_digest,
        };
        let _ = batch.id()?;
        let payload_file = stage_dir.path().join("batch.json");
        let serialized = serde_json::to_vec(&batch).map_err(|_| Failure::Storage)?;
        fs::write(&payload_file, serialized).map_err(|_| Failure::Storage)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&payload_file, fs::Permissions::from_mode(0o600))
                .map_err(|_| Failure::Permission)?;
        }
        let block_count = if acct.oversize_blocks {
            MAX_BLOCKS_PER_BATCH + 1
        } else {
            2
        };
        Ok(PreparedBatch {
            observed: obs,
            batch,
            event_count: obs.core.head + obs.runtime.head,
            block_count,
            total_ciphertext_bytes: 512,
        })
    }

    fn commit_staged_batch(
        &self,
        binding: &Binding,
        batch: &Batch,
        batch_id: &str,
        stage_dir: &BatchStageDir,
        _deadline: StepDeadline,
    ) -> Result<()> {
        let payload_file = stage_dir.path().join("batch.json");
        let raw = fs::read(&payload_file).map_err(|_| Failure::Integrity)?;
        let persisted: Batch = serde_json::from_slice(&raw).map_err(|_| Failure::Integrity)?;
        if persisted != *batch || persisted.id()? != batch_id {
            return Err(Failure::Integrity);
        }
        let mut map = self.accounts.lock().unwrap();
        let acct = map.entry(binding.workspace_key.clone()).or_default();
        acct.commits_attempted.push(batch_id.to_owned());

        let receipt = TargetReceipt {
            binding: binding.clone(),
            batch_id: batch_id.to_owned(),
            checkpoint: batch.checkpoint.clone(),
            payload_digest: batch.payload_digest.clone(),
            target_commit_receipt: hex_repeat('9', 64),
            committed_at_ms: self.clock.now_ms(),
        };
        if let Some(err) = acct.fail_commit.take() {
            if acct.commit_stores_receipt_despite_err {
                acct.receipts.insert(batch_id.to_owned(), receipt);
            }
            return Err(err);
        }
        acct.receipts.insert(batch_id.to_owned(), receipt);
        Ok(())
    }

    fn lookup_receipt(
        &self,
        binding: &Binding,
        _batch: &Batch,
        batch_id: &str,
        _deadline: StepDeadline,
    ) -> Result<Option<TargetReceipt>> {
        let mut map = self.accounts.lock().unwrap();
        let acct = map.entry(binding.workspace_key.clone()).or_default();
        acct.lookups_called.push(batch_id.to_owned());
        if let Some(err) = acct.fail_lookup.take() {
            return Err(err);
        }
        Ok(acct.receipts.get(batch_id).cloned())
    }

    fn audit_target(
        &self,
        binding: &Binding,
        _batch: &Batch,
        receipt: &TargetReceipt,
        _deadline: StepDeadline,
    ) -> Result<AuditPass> {
        let mut map = self.accounts.lock().unwrap();
        let acct = map.entry(binding.workspace_key.clone()).or_default();
        acct.audits_called.push(receipt.batch_id.clone());
        if let Some(err) = acct.fail_audit.take() {
            return Err(err);
        }
        Ok(AuditPass {
            binding: receipt.binding.clone(),
            batch_id: receipt.batch_id.clone(),
            checkpoint: receipt.checkpoint.clone(),
            payload_digest: receipt.payload_digest.clone(),
            target_commit_receipt: receipt.target_commit_receipt.clone(),
            audited_at_ms: self.clock.now_ms(),
        })
    }

    fn issue_ack(
        &self,
        permit: &AckPermit,
        _confirmed: &super::super::progress::ProgressSummary,
        _deadline: StepDeadline,
    ) -> Result<()> {
        let line = permit.ack_payload_line()?;
        assert!(line.starts_with("nex-cdc-ack-v1 "));
        assert!(line.ends_with('\n'));
        assert_eq!(line.trim_end_matches('\n').split(' ').count(), 11);
        let mut map = self.accounts.lock().unwrap();
        let acct = map
            .entry(permit.binding().workspace_key.clone())
            .or_default();
        if let Some(err) = acct.fail_ack.take() {
            return Err(err);
        }
        acct.acks_issued.push(line);
        Ok(())
    }
}

#[test]
fn drives_full_pipeline_cleanup_and_retryable_ack_boundary() {
    let stage_root = TempDirGuard::new("full");
    let mut store = ProgressStore::open_in_memory().unwrap();
    let mut sched = Scheduler::new(SchedulerConfig::default(), stage_root.path()).unwrap();
    let binding = make_binding("acct-full", 'a');
    sched
        .register_account(AccountSpec::new(binding.clone(), true).unwrap())
        .unwrap();

    let driver = MockDriver::new(10_000);
    driver.set_observed(&binding.workspace_key, 12, 4);
    // Simulate transient ACK failure on first attempt; confirm must persist and ACK must retry.
    driver.with_account(&binding.workspace_key, |a| {
        a.fail_ack = Some(Failure::Busy);
    });

    let round1 = sched.run_round(&mut store, &driver, &driver.clock).unwrap();
    assert_eq!(round1.dispatched, 1);
    let batch_id = match &round1.accounts[0].outcome {
        AccountOutcome::AckRetryScheduled { batch_id, .. } => batch_id.clone(),
        other => panic!("expected AckRetryScheduled, got {other:?}"),
    };
    // ACK recovery must be able to re-audit the exact confirmed snapshot.
    let batch_dir = stage_root
        .path()
        .join(&binding.workspace_key)
        .join(&binding.generation)
        .join(&batch_id);
    assert!(batch_dir.exists());
    // Baseline is confirmed, ACK is still pending in ProgressStore.
    assert!(
        store
            .pending_ack(&binding.workspace_key, &binding.generation)
            .unwrap()
            .is_some()
    );

    // Before backoff expires, account waits without dispatching.
    driver.clock.advance(500);
    let round2 = sched.run_round(&mut store, &driver, &driver.clock).unwrap();
    assert_eq!(round2.dispatched, 0);
    assert!(matches!(
        round2.accounts[0].outcome,
        AccountOutcome::BackoffWaiting { .. }
    ));

    // After backoff expires, pending ACK re-audits and succeeds.
    driver.clock.advance(1_000);
    let round3 = sched.run_round(&mut store, &driver, &driver.clock).unwrap();
    assert_eq!(round3.dispatched, 1);
    assert!(!batch_dir.exists());
    assert_eq!(
        round3.accounts[0].outcome,
        AccountOutcome::AckCompleted {
            batch_id: batch_id.clone()
        }
    );
    assert!(
        store
            .pending_ack(&binding.workspace_key, &binding.generation)
            .unwrap()
            .is_none()
    );
    driver.with_account(&binding.workspace_key, |a| {
        assert_eq!(a.acks_issued.len(), 1);
        assert_eq!(a.audits_called.len(), 2);
    });

    // Next round with unchanged heads reports UpToDate.
    driver.clock.advance(1_000);
    let round4 = sched.run_round(&mut store, &driver, &driver.clock).unwrap();
    assert_eq!(round4.accounts[0].outcome, AccountOutcome::UpToDate);

    // Advance source heads -> incremental batch runs end-to-end with ACK.
    driver.set_observed(&binding.workspace_key, 20, 9);
    driver.clock.advance(1_000);
    let round5 = sched.run_round(&mut store, &driver, &driver.clock).unwrap();
    assert!(matches!(
        round5.accounts[0].outcome,
        AccountOutcome::Confirmed {
            recovered: false,
            acked: true,
            staging_cleaned: true,
            ..
        }
    ));
}

#[test]
fn unknown_commit_and_crash_recovery_lookup_receipt_first_before_retrying() {
    let stage_root = TempDirGuard::new("recover");
    let mut store = ProgressStore::open_in_memory().unwrap();
    let mut sched = Scheduler::new(SchedulerConfig::default(), stage_root.path()).unwrap();
    let binding = make_binding("acct-rec", 'b');
    sched
        .register_account(AccountSpec::new(binding.clone(), false).unwrap())
        .unwrap();

    // Case 1: PG actually committed, but client saw UnknownCommit.
    let driver = MockDriver::new(20_000);
    driver.set_observed(&binding.workspace_key, 8, 3);
    driver.with_account(&binding.workspace_key, |a| {
        a.fail_commit = Some(Failure::UnknownCommit);
        a.commit_stores_receipt_despite_err = true;
    });

    let r1 = sched.run_round(&mut store, &driver, &driver.clock).unwrap();
    let batch_id = match &r1.accounts[0].outcome {
        AccountOutcome::RetryScheduled {
            batch_id: Some(id), ..
        } => id.clone(),
        other => panic!("expected RetryScheduled, got {other:?}"),
    };
    // Confirmed checkpoint MUST remain None after UnknownCommit.
    let mid = store.summary(&binding.workspace_key, None).unwrap();
    assert!(!mid.baseline_confirmed);
    assert!(mid.confirmed_checkpoint.is_none());

    // Next round after backoff: lookup_receipt finds existing PG receipt and
    // confirms WITHOUT re-submitting commit_staged_batch!
    driver.clock.advance(2_000);
    let r2 = sched.run_round(&mut store, &driver, &driver.clock).unwrap();
    assert_eq!(
        r2.accounts[0].outcome,
        AccountOutcome::Confirmed {
            batch_id: batch_id.clone(),
            recovered: true,
            acked: false,
            staging_cleaned: true,
        }
    );
    driver.with_account(&binding.workspace_key, |a| {
        assert_eq!(a.commits_attempted.len(), 1);
        assert_eq!(a.lookups_called.len(), 1);
        assert_eq!(a.acks_issued.len(), 0);
    });

    // Case 2: PG did NOT commit on first attempt -> lookup_receipt returns None
    // -> scheduler retries the exact original staged batch from StageRoot.
    driver.set_observed(&binding.workspace_key, 15, 6);
    driver.with_account(&binding.workspace_key, |a| {
        a.fail_commit = Some(Failure::UnknownCommit);
        a.commit_stores_receipt_despite_err = false;
    });
    driver.clock.advance(2_000);
    let r3 = sched.run_round(&mut store, &driver, &driver.clock).unwrap();
    assert!(matches!(
        r3.accounts[0].outcome,
        AccountOutcome::RetryScheduled {
            batch_id: Some(_),
            ..
        }
    ));

    driver.clock.advance(2_000);
    let r4 = sched.run_round(&mut store, &driver, &driver.clock).unwrap();
    assert!(matches!(
        r4.accounts[0].outcome,
        AccountOutcome::Confirmed {
            recovered: true,
            acked: false,
            staging_cleaned: true,
            ..
        }
    ));
    driver.with_account(&binding.workspace_key, |a| {
        assert_eq!(a.commits_attempted.len(), 3);
    });
}

#[test]
fn missing_persisted_stage_after_crash_refuses_fabrication_and_audit_blocks_confirm() {
    let stage_root = TempDirGuard::new("integrity");
    let mut store = ProgressStore::open_in_memory().unwrap();
    let mut sched = Scheduler::new(SchedulerConfig::default(), stage_root.path()).unwrap();
    let b1 = make_binding("acct-missing-stage", 'c');
    let b2 = make_binding("acct-audit-fail", 'd');
    sched
        .register_accounts(vec![
            AccountSpec::new(b1.clone(), true).unwrap(),
            AccountSpec::new(b2.clone(), true).unwrap(),
        ])
        .unwrap();

    let driver = MockDriver::new(30_000);
    driver.set_observed(&b1.workspace_key, 5, 1);
    driver.set_observed(&b2.workspace_key, 7, 2);
    driver.with_account(&b1.workspace_key, |a| {
        a.fail_commit = Some(Failure::Busy);
    });
    driver.with_account(&b2.workspace_key, |a| {
        a.fail_audit = Some(Failure::Integrity);
    });

    let r1 = sched.run_round(&mut store, &driver, &driver.clock).unwrap();
    assert_eq!(r1.dispatched, 2);
    // b2 failed audit with Integrity -> NeedsRebuild, NEVER confirmed, NEVER acked.
    assert!(matches!(
        r1.accounts[1].outcome,
        AccountOutcome::NeedsRebuild { .. }
    ));
    let s2 = store.summary(&b2.workspace_key, None).unwrap();
    assert_eq!(s2.status, SyncStatus::NeedsRebuild);
    assert!(!s2.baseline_confirmed);
    driver.with_account(&b2.workspace_key, |a| {
        assert!(a.acks_issued.is_empty());
    });

    // Delete b1's staged directory before recovery -> must NOT fabricate replacement!
    let b1_batch_id = match &r1.accounts[0].outcome {
        AccountOutcome::RetryScheduled {
            batch_id: Some(id), ..
        } => id.clone(),
        other => panic!("expected RetryScheduled for b1, got {other:?}"),
    };
    let b1_dir = stage_root
        .path()
        .join(&b1.workspace_key)
        .join(&b1.generation)
        .join(&b1_batch_id);
    fs::remove_dir_all(&b1_dir).unwrap();

    driver.clock.advance(2_000);
    let r2 = sched.run_round(&mut store, &driver, &driver.clock).unwrap();
    assert!(matches!(
        r2.accounts[0].outcome,
        AccountOutcome::NeedsRebuild { .. }
    ));
    let s1 = store.summary(&b1.workspace_key, None).unwrap();
    assert_eq!(s1.status, SyncStatus::NeedsRebuild);
    assert!(!s1.baseline_confirmed);
}

#[test]
fn isolates_multi_account_failures_dedupes_bindings_and_enforces_rate_limit_and_round_robin() {
    let stage_root = TempDirGuard::new("multi");
    let mut store = ProgressStore::open_in_memory().unwrap();
    let cfg = SchedulerConfig {
        max_concurrency: 2,
        max_accounts_per_round: Some(2),
        round_budget_ms: 10_000,
        account_timeout_ms: 5_000,
        rate_limit: RateLimitConfig {
            max_dispatches_per_window: 2,
            window_ms: 5_000,
            min_interval_ms: 0,
        },
        backoff: BackoffPolicy::default(),
    };
    let mut sched = Scheduler::new(cfg, stage_root.path()).unwrap();

    let b1 = make_binding("acct-1", '1');
    let b2 = make_binding("acct-2", '2');
    let b3 = make_binding("acct-3", '3');

    // Exact duplicate deduplicates cleanly.
    assert!(
        sched
            .register_account(AccountSpec::new(b1.clone(), false).unwrap())
            .unwrap()
    );
    assert!(
        !sched
            .register_account(AccountSpec::new(b1.clone(), false).unwrap())
            .unwrap()
    );
    // Conflicting generation for same workspace_key is rejected.
    let mut conflict_gen = b1.clone();
    conflict_gen.generation = hex_repeat('9', 32);
    assert_eq!(
        sched.register_account(AccountSpec::new(conflict_gen, false).unwrap()),
        Err(Failure::Binding)
    );
    // Cross-account target_wid reuse is rejected.
    let mut conflict_wid = make_binding("acct-other", '4');
    conflict_wid.target_wid = b1.target_wid;
    assert_eq!(
        sched.register_account(AccountSpec::new(conflict_wid, false).unwrap()),
        Err(Failure::Binding)
    );

    sched
        .register_accounts(vec![
            AccountSpec::new(b2.clone(), false).unwrap(),
            AccountSpec::new(b3.clone(), false).unwrap(),
        ])
        .unwrap();
    assert_eq!(sched.account_count(), 3);

    let driver = MockDriver::new(50_000);
    driver.set_observed(&b1.workspace_key, 4, 1);
    driver.set_observed(&b2.workspace_key, 6, 2);
    driver.set_observed(&b3.workspace_key, 9, 3);
    // b1 fails observe transiently; b2 must still succeed in the same concurrent round!
    driver.with_account(&b1.workspace_key, |a| {
        a.fail_observe = Some(Failure::Busy);
    });

    let r1 = sched
        .run_round_concurrent(&mut store, &driver, &driver.clock)
        .unwrap();
    assert_eq!(r1.dispatched, 2);
    assert_eq!(r1.accounts[0].workspace_key, b1.workspace_key);
    assert!(matches!(
        r1.accounts[0].outcome,
        AccountOutcome::RetryScheduled { .. }
    ));
    assert_eq!(r1.accounts[1].workspace_key, b2.workspace_key);
    assert!(matches!(
        r1.accounts[1].outcome,
        AccountOutcome::Confirmed { .. }
    ));

    // Immediate next round hits sliding-window rate limit before advancing time.
    let r_limited = sched.run_round(&mut store, &driver, &driver.clock).unwrap();
    assert!(r_limited.rate_limited);
    assert_eq!(r_limited.dispatched, 0);

    // Advance past rate-limit window -> fair round-robin starts at b3!
    driver.clock.advance(6_000);
    let r2 = sched.run_round(&mut store, &driver, &driver.clock).unwrap();
    assert_eq!(r2.accounts[0].workspace_key, b3.workspace_key);
    assert!(matches!(
        r2.accounts[0].outcome,
        AccountOutcome::Confirmed { .. }
    ));

    // Pause b3 -> skipped on next round; resume restores eligibility.
    sched
        .pause_account(&mut store, &b3.workspace_key, driver.clock.now_ms())
        .unwrap();
    driver.clock.advance(6_000);
    let r3 = sched.run_round(&mut store, &driver, &driver.clock).unwrap();
    assert!(r3.accounts.iter().any(|a| {
        a.workspace_key == b3.workspace_key && a.outcome == AccountOutcome::SkippedPaused
    }));
    sched
        .resume_account(&mut store, &b3.workspace_key, driver.clock.now_ms())
        .unwrap();
}

#[test]
fn rejects_unsafe_staging_roots_unowned_cleanup_and_oversize_batches() {
    assert_eq!(
        StageRoot::open(PathBuf::from("relative-stage")).err(),
        Some(Failure::Permission)
    );
    let live_like = TempDirGuard::new("live-like");
    fs::write(live_like.path().join("core.db"), b"stub").unwrap();
    assert_eq!(
        StageRoot::open(live_like.path()).err(),
        Some(Failure::Permission)
    );

    let stage_root = TempDirGuard::new("unowned");
    let root = StageRoot::open(stage_root.path()).unwrap();
    let binding = make_binding("acct-stage", 'e');
    let fake_batch_id = hex_repeat('7', 64);
    let fake_digest = hex_repeat('8', 64);
    let unowned_dir = root.batch_dir_path(&binding, &fake_batch_id).unwrap();
    fs::create_dir_all(&unowned_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for dir in [
            stage_root.path().join(&binding.workspace_key),
            stage_root
                .path()
                .join(&binding.workspace_key)
                .join(&binding.generation),
            unowned_dir.clone(),
        ] {
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    // Cleanup MUST refuse to delete an unowned directory lacking verified marker.
    assert!(
        root.cleanup_completed(&binding, &fake_batch_id, &fake_digest)
            .is_err()
    );
    assert!(unowned_dir.exists());

    // Oversize prepared batch (>65536 blocks) is rejected and NEVER staged or acked.
    let cap_root = TempDirGuard::new("cap");
    let mut store = ProgressStore::open_in_memory().unwrap();
    let mut sched = Scheduler::new(SchedulerConfig::default(), cap_root.path()).unwrap();
    sched
        .register_account(AccountSpec::new(binding.clone(), true).unwrap())
        .unwrap();
    let driver = MockDriver::new(60_000);
    driver.set_observed(&binding.workspace_key, 3, 1);
    driver.with_account(&binding.workspace_key, |a| {
        a.oversize_blocks = true;
    });
    let r = sched.run_round(&mut store, &driver, &driver.clock).unwrap();
    assert_eq!(
        r.accounts[0].outcome,
        AccountOutcome::Failed {
            failure: "capacity".to_owned()
        }
    );
    let s = store.summary(&binding.workspace_key, None).unwrap();
    assert!(!s.baseline_confirmed);
    assert!(s.in_flight_batch.is_none());
}
