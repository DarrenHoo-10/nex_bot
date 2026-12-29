use super::super::wire::{Failure, Result};
use super::types::{AccountSpec, BackoffPolicy, RateLimitConfig};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use uuid::Uuid;

pub(crate) struct RateLimiter {
    config: RateLimitConfig,
    dispatches: VecDeque<i64>,
    last_dispatch_ms: Option<i64>,
}

impl RateLimiter {
    pub(crate) fn new(config: RateLimitConfig) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            config,
            dispatches: VecDeque::new(),
            last_dispatch_ms: None,
        })
    }

    fn prune(&mut self, now_ms: i64) {
        let cutoff = now_ms.saturating_sub(self.config.window_ms);
        while let Some(&ts) = self.dispatches.front() {
            if ts <= cutoff {
                self.dispatches.pop_front();
            } else {
                break;
            }
        }
    }

    pub(crate) fn try_acquire(&mut self, now_ms: i64) -> bool {
        if now_ms <= 0 {
            return false;
        }
        self.prune(now_ms);
        if let Some(last) = self.last_dispatch_ms {
            if now_ms.saturating_sub(last) < self.config.min_interval_ms {
                return false;
            }
        }
        if self.dispatches.len() >= self.config.max_dispatches_per_window {
            return false;
        }
        self.dispatches.push_back(now_ms);
        self.last_dispatch_ms = Some(now_ms);
        true
    }
}

#[derive(Clone)]
pub(crate) struct AccountSlot {
    pub(crate) spec: AccountSpec,
    pub(crate) consecutive_failures: u32,
    pub(crate) backoff_until_ms: Option<i64>,
}

impl AccountSlot {
    fn new(spec: AccountSpec) -> Self {
        Self {
            spec,
            consecutive_failures: 0,
            backoff_until_ms: None,
        }
    }

    pub(crate) fn record_success(&mut self) {
        self.consecutive_failures = 0;
        self.backoff_until_ms = None;
    }

    pub(crate) fn schedule_backoff(&mut self, policy: BackoffPolicy, now_ms: i64) -> i64 {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let delay = policy.delay_ms(self.consecutive_failures);
        let until = now_ms.saturating_add(delay);
        self.backoff_until_ms = Some(until);
        until
    }

    pub(crate) fn active_backoff(&self, now_ms: i64) -> Option<i64> {
        self.backoff_until_ms.filter(|&until| now_ms < until)
    }
}

/// Independent per-account queue with binding deduplication, conflict
/// rejection, and fair round-robin ordering across arbitrary account counts.
pub(crate) struct AccountQueue {
    slots: Vec<AccountSlot>,
    by_workspace: BTreeMap<String, usize>,
    target_wids: BTreeSet<Uuid>,
    cursor: usize,
}

impl AccountQueue {
    pub(crate) fn new() -> Self {
        Self {
            slots: Vec::new(),
            by_workspace: BTreeMap::new(),
            target_wids: BTreeSet::new(),
            cursor: 0,
        }
    }

    /// Registers an account binding. Identical duplicate `(workspace_key, binding)`
    /// entries are deduplicated (merging `ack_enabled` only if identical); any
    /// conflicting binding for the same `workspace_key` or duplicate `target_wid`
    /// across distinct `workspace_key`s is rejected with `Failure::Binding`.
    pub(crate) fn register(&mut self, spec: AccountSpec) -> Result<bool> {
        if !spec.binding.valid() {
            return Err(Failure::Binding);
        }
        if let Some(&idx) = self.by_workspace.get(&spec.binding.workspace_key) {
            let existing = &self.slots[idx].spec;
            if existing.binding != spec.binding || existing.ack_enabled != spec.ack_enabled {
                return Err(Failure::Binding);
            }
            return Ok(false);
        }
        if !self.target_wids.insert(spec.binding.target_wid) {
            return Err(Failure::Binding);
        }
        let idx = self.slots.len();
        self.by_workspace
            .insert(spec.binding.workspace_key.clone(), idx);
        self.slots.push(AccountSlot::new(spec));
        Ok(true)
    }

    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub(crate) fn get(&self, workspace_key: &str) -> Option<&AccountSlot> {
        self.by_workspace
            .get(workspace_key)
            .map(|&idx| &self.slots[idx])
    }

    pub(crate) fn get_mut(&mut self, workspace_key: &str) -> Option<&mut AccountSlot> {
        self.by_workspace
            .get(workspace_key)
            .copied()
            .map(|idx| &mut self.slots[idx])
    }

    pub(crate) fn slot(&self, idx: usize) -> &AccountSlot {
        &self.slots[idx]
    }

    pub(crate) fn slot_mut(&mut self, idx: usize) -> &mut AccountSlot {
        &mut self.slots[idx]
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &AccountSlot> {
        self.slots.iter()
    }

    /// Produces a fair round-robin order starting from `self.cursor`.
    pub(crate) fn round_order(&self) -> Vec<usize> {
        let len = self.slots.len();
        if len == 0 {
            return Vec::new();
        }
        let start = self.cursor % len;
        let mut order = Vec::with_capacity(len);
        for offset in 0..len {
            order.push((start + offset) % len);
        }
        order
    }

    /// Advances the round-robin cursor to the slot immediately after `last_idx`.
    pub(crate) fn advance_after(&mut self, last_idx: usize) {
        if !self.slots.is_empty() {
            self.cursor = (last_idx + 1) % self.slots.len();
        }
    }
}
