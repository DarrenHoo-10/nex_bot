//! B3 multi-account forward-migration scheduler and crash-recovery driver.
//!
//! Embeddable in the private operator CLI with coordinator-injected `SyncDriver`
//! callbacks for source snapshot/reader, target PG commit/receipt lookup,
//! independent shadow audit, and Node ACK signing.
//!
//! Minimal wiring example (illustrative; coordinator supplies real adapters):
//! ```ignore
//! let mut store = ProgressStore::open(&progress_db_path)?;
//! let mut scheduler = Scheduler::new(SchedulerConfig::default(), staging_root)?;
//! for spec in verified_accounts {
//!     scheduler.register_account(spec)?;
//! }
//! let report = scheduler.run_round(&mut store, &adapter, &SystemClock)?;
//! ```
use super::{
    progress::{ProgressStore, ProgressSummary, RecoveryReport},
    wire::{Failure, Result},
};
use std::{cell::RefCell, collections::BTreeMap, path::PathBuf, sync::Mutex};

mod driver;
mod limiter;
mod staging;
#[cfg(test)]
mod tests;
mod types;

pub(crate) use staging::{BatchStageDir, PendingStageDir, StageRoot};
pub(crate) use types::{
    AccountOutcome, AccountQueueSnapshot, AccountReport, AccountSpec, AckPermit, AuditPass, Clock,
    ObservedPair, PreparedBatch, RoundReport, SchedulerConfig, StepDeadline, SyncDriver,
    SystemClock, TargetReceipt,
};

use driver::{StoreAccess, drive_account_step, map_progress_error};
use limiter::{AccountQueue, AccountSlot, RateLimiter};
#[cfg(test)]
use types::{BackoffPolicy, MAX_BLOCKS_PER_BATCH, RateLimitConfig};

struct DirectStore<'a>(RefCell<&'a mut ProgressStore>);

impl StoreAccess for DirectStore<'_> {
    fn with_store<T>(&self, f: impl FnOnce(&mut ProgressStore) -> T) -> T {
        let mut guard = self.0.borrow_mut();
        f(&mut guard)
    }
}

struct LockedStore<'a>(Mutex<&'a mut ProgressStore>);

impl StoreAccess for LockedStore<'_> {
    fn with_store<T>(&self, f: impl FnOnce(&mut ProgressStore) -> T) -> T {
        let mut guard = self.0.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut guard)
    }
}

/// Multi-account scheduler with independent per-account queues, binding
/// deduplication, sliding-window rate limiting, capped exponential backoff,
/// fair round-robin rotation, and bounded concurrency.
pub(crate) struct Scheduler {
    config: SchedulerConfig,
    staging: StageRoot,
    queue: AccountQueue,
    limiter: RateLimiter,
}

impl Scheduler {
    pub(crate) fn new(config: SchedulerConfig, staging_root: PathBuf) -> Result<Self> {
        config.validate()?;
        let staging = StageRoot::open(staging_root)?;
        let limiter = RateLimiter::new(config.rate_limit)?;
        Ok(Self {
            config,
            staging,
            queue: AccountQueue::new(),
            limiter,
        })
    }

    pub(crate) fn config(&self) -> SchedulerConfig {
        self.config
    }

    pub(crate) fn account_count(&self) -> usize {
        self.queue.len()
    }

    /// Registers an account binding. Identical duplicates are deduplicated
    /// (`Ok(false)`); conflicting bindings for the same `workspace_key` or
    /// cross-account `target_wid` reuse fail with `Failure::Binding`.
    pub(crate) fn register_account(&mut self, spec: AccountSpec) -> Result<bool> {
        self.queue.register(spec)
    }

    /// Registers a batch of accounts atomically with respect to binding
    /// validation (validating all entries before mutating the queue).
    pub(crate) fn register_accounts(&mut self, specs: Vec<AccountSpec>) -> Result<usize> {
        let mut probe = AccountQueue::new();
        for existing in self.queue.iter() {
            probe.register(existing.spec.clone())?;
        }
        let mut added = 0usize;
        for spec in specs {
            if probe.register(spec)? {
                added += 1;
            }
        }
        let start = self.queue.len();
        for idx in start..probe.len() {
            let spec = probe.slot(idx).spec.clone();
            self.queue.register(spec)?;
        }
        Ok(added)
    }

    pub(crate) fn pause_account(
        &mut self,
        store: &mut ProgressStore,
        workspace_key: &str,
        now_ms: i64,
    ) -> Result<ProgressSummary> {
        let slot = self
            .queue
            .get(workspace_key)
            .ok_or(Failure::Invalid)?
            .spec
            .clone();
        let current = store
            .summary(&slot.binding.workspace_key, Some(&slot.binding.generation))
            .map_err(map_progress_error)?;
        store
            .pause(
                &slot.binding.workspace_key,
                &slot.binding.generation,
                current.state_version,
                now_ms,
            )
            .map_err(map_progress_error)
    }

    pub(crate) fn resume_account(
        &mut self,
        store: &mut ProgressStore,
        workspace_key: &str,
        now_ms: i64,
    ) -> Result<ProgressSummary> {
        let slot = self.queue.get_mut(workspace_key).ok_or(Failure::Invalid)?;
        let binding = slot.spec.binding.clone();
        let current = store
            .summary(&binding.workspace_key, Some(&binding.generation))
            .map_err(map_progress_error)?;
        let resumed = store
            .resume(
                &binding.workspace_key,
                &binding.generation,
                current.state_version,
                now_ms,
            )
            .map_err(map_progress_error)?;
        slot.backoff_until_ms = None;
        Ok(resumed)
    }

    /// Explicit crash-recovery sweep over all registered accounts that have an
    /// open in-flight batch in `ProgressStore`. Never advances confirmed
    /// watermarks; preserves immutable `batch_id`s for receipt lookup / retry.
    pub(crate) fn recover_all_inflight(
        &mut self,
        store: &mut ProgressStore,
        clock: &dyn Clock,
    ) -> Result<Vec<(String, RecoveryReport)>> {
        let now_ms = clock.now_ms();
        if now_ms <= 0 {
            return Err(Failure::Invalid);
        }
        let mut recovered = Vec::new();
        for slot in self.queue.iter() {
            let binding = &slot.spec.binding;
            let summary = match store.summary(&binding.workspace_key, Some(&binding.generation)) {
                Ok(s) => s,
                Err(_) => continue,
            };
            if summary.in_flight_batch.is_none() {
                continue;
            }
            if let Ok(report) = store.recover_inflight(
                &binding.workspace_key,
                &binding.generation,
                summary.state_version,
                now_ms,
            ) {
                recovered.push((binding.workspace_key.clone(), report));
            }
        }
        Ok(recovered)
    }

    /// Executes one bounded, fair round-robin scheduling pass sequentially.
    /// Respects `round_budget_ms`, `max_accounts_per_round`, `account_timeout_ms`,
    /// per-account pause/backoff, and `RateLimitConfig`. An error in one
    /// account never aborts or stalls other accounts.
    pub(crate) fn run_round(
        &mut self,
        store: &mut ProgressStore,
        driver: &dyn SyncDriver,
        clock: &dyn Clock,
    ) -> Result<RoundReport> {
        let started_at_ms = clock.now_ms();
        if started_at_ms <= 0 {
            return Err(Failure::Invalid);
        }
        let round_deadline_ms = started_at_ms.saturating_add(self.config.round_budget_ms);
        if self.queue.is_empty() {
            return Ok(RoundReport {
                started_at_ms,
                finished_at_ms: clock.now_ms(),
                dispatched: 0,
                rate_limited: false,
                budget_exhausted: false,
                accounts: Vec::new(),
            });
        }

        let order = self.queue.round_order();
        let max_accounts = self.config.max_accounts_per_round.unwrap_or(order.len());
        let access = DirectStore(RefCell::new(store));

        let mut accounts = Vec::new();
        let mut dispatched = 0usize;
        let mut rate_limited = false;
        let mut budget_exhausted = false;
        let mut last_served: Option<usize> = None;

        for idx in order {
            if dispatched >= max_accounts {
                break;
            }
            let now_ms = clock.now_ms();
            if now_ms >= round_deadline_ms {
                budget_exhausted = true;
                break;
            }

            let skip_outcome = self.quick_skip_check(&access, idx, now_ms);
            if let Some(skipped) = skip_outcome {
                accounts.push(skipped);
                last_served = Some(idx);
                continue;
            }

            if !self.limiter.try_acquire(now_ms) {
                rate_limited = true;
                break;
            }

            let acct_deadline_ms = now_ms
                .saturating_add(self.config.account_timeout_ms)
                .min(round_deadline_ms);
            let slot = self.queue.slot_mut(idx);
            let acct_report = drive_account_step(
                &access,
                &self.staging,
                driver,
                clock,
                self.config.backoff,
                slot,
                StepDeadline::new(acct_deadline_ms),
            );
            dispatched += 1;
            last_served = Some(idx);
            accounts.push(acct_report);
        }

        if let Some(idx) = last_served {
            self.queue.advance_after(idx);
        }

        Ok(RoundReport {
            started_at_ms,
            finished_at_ms: clock.now_ms(),
            dispatched,
            rate_limited,
            budget_exhausted,
            accounts,
        })
    }

    /// Executes one bounded scheduling round with at most `config.max_concurrency`
    /// accounts running concurrently via `std::thread::scope`. `ProgressStore`
    /// is locked only during brief local SQLite CAS transitions and never across
    /// source snapshot, PG I/O, audit, or ACK callbacks.
    pub(crate) fn run_round_concurrent(
        &mut self,
        store: &mut ProgressStore,
        driver: &(dyn SyncDriver + Sync),
        clock: &dyn Clock,
    ) -> Result<RoundReport> {
        if self.config.max_concurrency <= 1 {
            return self.run_round(store, driver, clock);
        }
        let started_at_ms = clock.now_ms();
        if started_at_ms <= 0 {
            return Err(Failure::Invalid);
        }
        let round_deadline_ms = started_at_ms.saturating_add(self.config.round_budget_ms);
        if self.queue.is_empty() {
            return Ok(RoundReport {
                started_at_ms,
                finished_at_ms: clock.now_ms(),
                dispatched: 0,
                rate_limited: false,
                budget_exhausted: false,
                accounts: Vec::new(),
            });
        }

        let order = self.queue.round_order();
        let max_accounts = self.config.max_accounts_per_round.unwrap_or(order.len());
        let access = LockedStore(Mutex::new(store));

        let mut skipped_reports = Vec::new();
        let mut selected: Vec<(usize, AccountSlot, StepDeadline)> = Vec::new();
        let mut rate_limited = false;
        let mut budget_exhausted = false;
        let mut last_served: Option<usize> = None;

        for idx in order {
            if selected.len() >= max_accounts {
                break;
            }
            let now_ms = clock.now_ms();
            if now_ms >= round_deadline_ms {
                budget_exhausted = true;
                break;
            }
            if let Some(skipped) = self.quick_skip_check(&access, idx, now_ms) {
                skipped_reports.push(skipped);
                last_served = Some(idx);
                continue;
            }
            if !self.limiter.try_acquire(now_ms) {
                rate_limited = true;
                break;
            }
            let acct_deadline_ms = now_ms
                .saturating_add(self.config.account_timeout_ms)
                .min(round_deadline_ms);
            selected.push((
                idx,
                self.queue.slot(idx).clone(),
                StepDeadline::new(acct_deadline_ms),
            ));
            last_served = Some(idx);
        }

        let dispatched = selected.len();
        let mut accounts = skipped_reports;
        let staging = &self.staging;
        let backoff = self.config.backoff;

        for chunk in selected.chunks(self.config.max_concurrency) {
            let chunk_results: Vec<(usize, AccountSlot, AccountReport)> =
                std::thread::scope(|scope| {
                    let mut handles = Vec::with_capacity(chunk.len());
                    for (idx, slot_clone, deadline) in chunk.iter() {
                        let idx = *idx;
                        let mut slot_owned = slot_clone.clone();
                        let deadline = *deadline;
                        let access_ref = &access;
                        handles.push(scope.spawn(move || {
                            let rep = drive_account_step(
                                access_ref,
                                staging,
                                driver,
                                clock,
                                backoff,
                                &mut slot_owned,
                                deadline,
                            );
                            (idx, slot_owned, rep)
                        }));
                    }
                    let mut out = Vec::with_capacity(handles.len());
                    for handle in handles {
                        if let Ok(item) = handle.join() {
                            out.push(item);
                        }
                    }
                    out
                });

            let mut by_idx: BTreeMap<usize, (AccountSlot, AccountReport)> = BTreeMap::new();
            for (idx, updated_slot, rep) in chunk_results {
                by_idx.insert(idx, (updated_slot, rep));
            }
            for (idx, _, _) in chunk.iter() {
                if let Some((updated_slot, rep)) = by_idx.remove(idx) {
                    *self.queue.slot_mut(*idx) = updated_slot;
                    accounts.push(rep);
                }
            }
        }

        if let Some(idx) = last_served {
            self.queue.advance_after(idx);
        }

        Ok(RoundReport {
            started_at_ms,
            finished_at_ms: clock.now_ms(),
            dispatched,
            rate_limited,
            budget_exhausted,
            accounts,
        })
    }

    pub(crate) fn snapshots(&self, store: &ProgressStore) -> Vec<AccountQueueSnapshot> {
        self.queue
            .iter()
            .map(|slot| {
                let summary = store
                    .summary(
                        &slot.spec.binding.workspace_key,
                        Some(&slot.spec.binding.generation),
                    )
                    .ok();
                AccountQueueSnapshot {
                    workspace_key: slot.spec.binding.workspace_key.clone(),
                    generation: slot.spec.binding.generation.clone(),
                    ack_enabled: slot.spec.ack_enabled,
                    consecutive_failures: slot.consecutive_failures,
                    backoff_until_ms: slot.backoff_until_ms,
                    summary,
                }
            })
            .collect()
    }

    fn quick_skip_check(
        &self,
        access: &impl StoreAccess,
        idx: usize,
        now_ms: i64,
    ) -> Option<AccountReport> {
        let slot = self.queue.slot(idx);
        let binding = &slot.spec.binding;
        if let Some(until_ms) = slot.active_backoff(now_ms) {
            let summary = access.with_store(|s| {
                s.summary(&binding.workspace_key, Some(&binding.generation))
                    .ok()
            });
            return Some(AccountReport {
                workspace_key: binding.workspace_key.clone(),
                generation: binding.generation.clone(),
                outcome: AccountOutcome::BackoffWaiting { until_ms },
                summary,
            });
        }
        let summary = access.with_store(|s| s.summary(&binding.workspace_key, None).ok())?;
        if summary.generation != binding.generation || summary.target_wid != binding.target_wid {
            return None;
        }
        match summary.status {
            super::progress::SyncStatus::Paused => Some(AccountReport {
                workspace_key: binding.workspace_key.clone(),
                generation: binding.generation.clone(),
                outcome: AccountOutcome::SkippedPaused,
                summary: Some(summary),
            }),
            super::progress::SyncStatus::NeedsRebuild => Some(AccountReport {
                workspace_key: binding.workspace_key.clone(),
                generation: binding.generation.clone(),
                outcome: AccountOutcome::NeedsRebuild {
                    failure: "rebuild".to_owned(),
                },
                summary: Some(summary),
            }),
            _ => {
                if let Some(until_ms) = summary.next_retry_at_ms.filter(|&t| now_ms < t) {
                    return Some(AccountReport {
                        workspace_key: binding.workspace_key.clone(),
                        generation: binding.generation.clone(),
                        outcome: AccountOutcome::BackoffWaiting { until_ms },
                        summary: Some(summary),
                    });
                }
                None
            }
        }
    }
}
