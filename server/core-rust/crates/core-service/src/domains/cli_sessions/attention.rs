//! Debounced, single-flight CLI attention broadcaster and `needsYou` cache.
//!
//! Coalesces dirty notifications over 300ms (max wait 1.5s), rate-limits per
//! workspace to at most 1 recompute per second, skips view computation when no
//! `sub.list` subscriber is attached, and suppresses identical broadcasts.
use super::*;
use core_store::postgres::{PgRead, PgTx};
use std::{
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicUsize, Ordering},
};

const ATTENTION_DEBOUNCE: Duration = Duration::from_millis(300);
const ATTENTION_MAX_WAIT: Duration = Duration::from_millis(1_500);
const ATTENTION_MIN_INTERVAL: Duration = Duration::from_millis(1_000);
const ATTENTION_RETRY_MAX_SECS: u64 = 30;

pub(super) fn next_attention_retry_secs(prev: u64) -> u64 {
    if prev == 0 {
        1
    } else {
        prev.saturating_mul(2).min(ATTENTION_RETRY_MAX_SECS)
    }
}

#[derive(Default)]
struct AttentionCache {
    dirty: bool,
    first_dirty_at: Option<Instant>,
    last_compute_at: Option<Instant>,
    grace_at_ms: Option<i64>,
    in_flight: bool,
    retry_backoff_secs: u64,
    retry_after: Option<Instant>,
    last_published_json: Option<String>,
    last_needs_you: Option<i64>,
    timer_gen: u64,
    timer_abort: Option<tokio::task::AbortHandle>,
}

impl Drop for AttentionCache {
    fn drop(&mut self) {
        if let Some(handle) = self.timer_abort.take() {
            handle.abort();
        }
    }
}

#[derive(Default)]
pub(super) struct AttentionState {
    cache: Mutex<AttentionCache>,
    listing_subscribers: AtomicUsize,
    #[cfg(test)]
    pub(super) fail_broadcasts: AtomicUsize,
    #[cfg(test)]
    pub(super) backoff_unit_ms: std::sync::atomic::AtomicU64,
}

impl Hub {
    pub(super) fn listing_subscribed(&self) {
        self.0
            .attention
            .listing_subscribers
            .fetch_add(1, Ordering::AcqRel);
    }

    pub(super) fn listing_unsubscribed(&self) {
        let prev = self
            .0
            .attention
            .listing_subscribers
            .fetch_sub(1, Ordering::AcqRel);
        if prev == 1
            && let Ok(mut cache) = self.0.attention.cache.lock()
            && let Some(handle) = cache.timer_abort.take()
        {
            handle.abort();
            cache.timer_gen = cache.timer_gen.wrapping_add(1);
        }
    }

    pub(super) fn has_listing_subscribers(&self) -> bool {
        self.0
            .attention
            .listing_subscribers
            .load(Ordering::Acquire)
            > 0
    }

    fn live_attention_facts(&self) -> Result<(HashSet<String>, HashMap<String, LiveSessionFact>)> {
        let links = self.links()?;
        let mut online = HashSet::with_capacity(links.len());
        let mut live = HashMap::new();
        for (device, link) in links.iter() {
            online.insert(device.clone());
            for (key, s) in &link.sessions {
                let archived = s["archived"] == true;
                let fork_of = s.get("forkOf").is_some_and(|v| !v.is_null());
                let side_of = s.get("sideOf").is_some_and(|v| !v.is_null());
                if archived || fork_of || side_of {
                    live.insert(
                        key.clone(),
                        LiveSessionFact {
                            archived,
                            fork_of,
                            side_of,
                        },
                    );
                }
            }
        }
        Ok((online, live))
    }

    fn watched_session_keys(&self) -> Result<HashSet<String>> {
        let streams = self.0.streams.lock().map_err(|_| CoreError::Internal)?;
        Ok(streams.watchers.keys().cloned().collect())
    }

    pub(super) async fn compute_attention_in_tx<M: Send>(
        &self,
        tx: &mut PgTx<M>,
    ) -> Result<AttentionOutput> {
        let (online, live) = self.live_attention_facts()?;
        let watched = self.watched_session_keys()?;
        let masks = self.vault_masks(tx).await?;
        tx.compute_cli_attention(&AttentionInput {
            now_ms: now_ms(),
            boot_ms: self.0.boot_ms,
            online_devices: Some(&online),
            live_sessions: &live,
            watched_keys: Some(&watched),
            cipher: Some(&self.0.cipher),
            masks: Some(&masks),
        })
        .await
    }

    /// Reads the current attention frame using `tx`, records the latest
    /// `needsYou` / `grace_at_ms`, and seeds the deduplication baseline when
    /// `sub.list` subscribes.
    pub(super) async fn attention_snapshot_tx<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        seed_published: bool,
    ) -> Result<Value> {
        let out = self.compute_attention_in_tx(tx).await?;
        self.record_attention_result(&out, seed_published, false);
        Ok(out.frame)
    }

    /// Returns the authoritative `needsYou` count matching `attention.needsYou`
    /// for `/api/state` (`cliAgents.needsYou`). Uses the warm cache when clean
    /// and before any grace deadline; otherwise computes on the caller's `PgRead`.
    pub(super) async fn attention_needs_you(&self, tx: &mut PgRead) -> Result<i64> {
        let now = now_ms();
        if let Ok(cache) = self.0.attention.cache.lock()
            && !cache.dirty
            && cache.grace_at_ms.is_none_or(|due| now < due)
            && let Some(n) = cache.last_needs_you
        {
            return Ok(n);
        }
        let out = self.compute_attention_in_tx(tx).await?;
        self.record_attention_result(&out, false, false);
        Ok(out.needs_you)
    }

    /// Marks the workspace attention view dirty and schedules a coalesced,
    /// rate-limited broadcast when at least one `sub.list` viewer is attached.
    pub(crate) fn mark_attention_dirty(&self) {
        let now = Instant::now();
        let should_arm = {
            let Ok(mut cache) = self.0.attention.cache.lock() else {
                return;
            };
            cache.dirty = true;
            cache.first_dirty_at.get_or_insert(now);
            !cache.in_flight && self.has_listing_subscribers()
        };
        if should_arm {
            self.arm_attention_timer(now);
        }
    }

    /// Immediately recomputes and broadcasts attention (e.g. after explicit `seen`).
    pub(super) async fn flush_attention_now(&self, ctx: &WorkspaceContext) -> Result<()> {
        if !self.has_listing_subscribers() {
            if let Ok(mut cache) = self.0.attention.cache.lock() {
                cache.dirty = true;
                cache.last_needs_you = None;
            }
            return Ok(());
        }
        let mut read = self.0.store.read(ctx).await?;
        let out = self.compute_attention_in_tx(&mut read).await?;
        drop(read);
        let (emit_frame, notify_sse) = self.record_attention_result(&out, true, true);
        if emit_frame {
            self.emit(out.frame);
        }
        if notify_sse {
            self.notify_attention_sse();
        }
        Ok(())
    }

    /// Publishes an attention frame computed by a background `cli.attention` task,
    /// suppressing duplicate broadcasts when the frame matches the last published
    /// snapshot (unless `mobileCompletions` is attached).
    pub(super) fn publish_attention_frame(&self, frame: Value, has_mobile_completions: bool) {
        let needs_you = frame["needsYou"].as_i64().unwrap_or(0);
        let json_str = frame.to_string();
        let (should_emit, notify_sse) = {
            let Ok(mut cache) = self.0.attention.cache.lock() else {
                return;
            };
            let changed = cache.last_published_json.as_deref() != Some(json_str.as_str());
            let needs_changed = cache.last_needs_you.is_some_and(|prev| prev != needs_you);
            cache.last_needs_you = Some(needs_you);
            if !has_mobile_completions {
                cache.last_published_json = Some(json_str);
            }
            (changed || has_mobile_completions, needs_changed)
        };
        if should_emit {
            self.emit(frame);
        }
        if notify_sse {
            self.notify_attention_sse();
        }
    }

    fn record_attention_result(
        &self,
        out: &AttentionOutput,
        update_published: bool,
        clear_dirty: bool,
    ) -> (bool, bool) {
        let now_inst = Instant::now();
        let json_str = update_published.then(|| out.frame.to_string());
        let (changed, needs_changed, rearm) = {
            let Ok(mut cache) = self.0.attention.cache.lock() else {
                return (false, false);
            };
            let prev_needs = cache.last_needs_you;
            cache.last_needs_you = Some(out.needs_you);
            cache.grace_at_ms = out.next_grace_at;
            if clear_dirty {
                cache.dirty = false;
                cache.first_dirty_at = None;
                cache.last_compute_at = Some(now_inst);
                cache.retry_backoff_secs = 0;
                cache.retry_after = None;
            }
            let changed = if let Some(next_json) = json_str {
                let diff = cache.last_published_json.as_deref() != Some(next_json.as_str());
                cache.last_published_json = Some(next_json);
                diff
            } else {
                false
            };
            let needs_changed = prev_needs.is_some_and(|prev| prev != out.needs_you);
            let rearm = !cache.in_flight
                && self.has_listing_subscribers()
                && (cache.dirty || cache.grace_at_ms.is_some());
            (changed, needs_changed, rearm)
        };
        if rearm {
            self.arm_attention_timer(now_inst);
        }
        (changed, needs_changed)
    }

    fn notify_attention_sse(&self) {
        if let Some(sync) = self.0.sync.get().and_then(Weak::upgrade) {
            sync.streams.notify_change(self.0.job.wid());
        }
    }

    fn arm_attention_timer(&self, now: Instant) {
        let Ok(mut cache) = self.0.attention.cache.lock() else {
            return;
        };
        if cache.in_flight || !self.has_listing_subscribers() {
            return;
        }
        let mut due: Option<Instant> = None;
        if cache.dirty {
            let first = cache.first_dirty_at.unwrap_or(now);
            let target = (now + ATTENTION_DEBOUNCE).min(first + ATTENTION_MAX_WAIT);
            let mut floored = match cache.last_compute_at {
                Some(last) => target.max(last + ATTENTION_MIN_INTERVAL),
                None => target,
            };
            if let Some(retry_after) = cache.retry_after {
                floored = floored.max(retry_after);
            }
            due = Some(floored);
        }
        if let Some(grace_ms) = cache.grace_at_ms {
            let wall = now_ms();
            let delta = grace_ms.saturating_sub(wall).max(0) as u64;
            let grace_inst = now + Duration::from_millis(delta);
            let mut floored = match cache.last_compute_at {
                Some(last) => grace_inst.max(last + ATTENTION_MIN_INTERVAL),
                None => grace_inst,
            };
            if let Some(retry_after) = cache.retry_after {
                floored = floored.max(retry_after);
            }
            due = Some(due.map_or(floored, |d| d.min(floored)));
        }
        let Some(due) = due else {
            if let Some(handle) = cache.timer_abort.take() {
                handle.abort();
            }
            return;
        };
        if let Some(handle) = cache.timer_abort.take() {
            handle.abort();
        }
        cache.timer_gen = cache.timer_gen.wrapping_add(1);
        let expected_gen = cache.timer_gen;
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let delay = due.saturating_duration_since(now);
        let weak = Arc::downgrade(&self.0);
        let handle = rt.spawn(async move {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let revoked = inner.store.revoked();
            drop(inner);
            tokio::select! {
                _ = revoked.cancelled() => return,
                _ = tokio::time::sleep(delay) => {}
            }
            let Some(inner) = weak.upgrade() else {
                return;
            };
            Hub(inner).run_attention_broadcast(expected_gen).await;
        });
        cache.timer_abort = Some(handle.abort_handle());
    }

    async fn run_attention_broadcast(&self, expected_gen: u64) {
        {
            let Ok(mut cache) = self.0.attention.cache.lock() else {
                return;
            };
            if cache.timer_gen != expected_gen || cache.in_flight {
                return;
            }
            cache.timer_abort = None;
            if !self.has_listing_subscribers() {
                return;
            }
            cache.in_flight = true;
            cache.dirty = false;
            cache.first_dirty_at = None;
        }

        #[cfg(test)]
        let injected_fail = self
            .0
            .attention
            .fail_broadcasts
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
            .is_ok();
        #[cfg(not(test))]
        let injected_fail = false;

        let computed = if injected_fail {
            None
        } else {
            match self.0.store.read(&self.0.job).await {
                Ok(mut read) => self.compute_attention_in_tx(&mut read).await.ok(),
                Err(_) => None,
            }
        };

        let now_inst = Instant::now();
        let (emit_frame, notify_sse, rearm) = {
            let Ok(mut cache) = self.0.attention.cache.lock() else {
                return;
            };
            cache.in_flight = false;
            if let Some(out) = &computed {
                cache.last_compute_at = Some(now_inst);
                cache.retry_backoff_secs = 0;
                cache.retry_after = None;
                let prev_needs = cache.last_needs_you;
                cache.last_needs_you = Some(out.needs_you);
                cache.grace_at_ms = out.next_grace_at;
                let next_json = out.frame.to_string();
                let changed = cache.last_published_json.as_deref() != Some(next_json.as_str());
                cache.last_published_json = Some(next_json);
                let needs_changed = prev_needs.is_some_and(|prev| prev != out.needs_you);
                let rearm = self.has_listing_subscribers()
                    && (cache.dirty || cache.grace_at_ms.is_some());
                (changed, needs_changed, rearm)
            } else {
                // DB read failed: restore dirty and schedule exponential backoff
                // retry (1, 2, 4, ... up to 30s) so updates are never lost.
                cache.dirty = true;
                cache.first_dirty_at.get_or_insert(now_inst);
                let next_secs = next_attention_retry_secs(cache.retry_backoff_secs);
                cache.retry_backoff_secs = next_secs;
                #[cfg(test)]
                let unit_ms = match self.0.attention.backoff_unit_ms.load(Ordering::Acquire) {
                    0 => 1_000,
                    ms => ms,
                };
                #[cfg(not(test))]
                let unit_ms = 1_000_u64;
                cache.retry_after = Some(now_inst + Duration::from_millis(next_secs.saturating_mul(unit_ms)));
                let rearm = self.has_listing_subscribers();
                (false, false, rearm)
            }
        };

        if emit_frame
            && let Some(out) = computed
        {
            self.emit(out.frame);
        }
        if notify_sse {
            self.notify_attention_sse();
        }
        if rearm {
            self.arm_attention_timer(now_inst);
        }
    }
}
