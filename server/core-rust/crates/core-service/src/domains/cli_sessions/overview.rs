//! In-memory CLI overview aggregation for `/api/state` (`cliAgents`),
//! `/api/cli-agents/stream` (`summary`) and `/api/events` SSE (`sync.streams`).
//!
//! Removes the persisted `app.cli_overview` write hotspot while preserving:
//! - multi-device online/offline/reconnect aggregation,
//! - device-level and workbench-level archival/deletion/segment exclusion,
//! - pending `cli_agent_requests` + CLI `vault_requests` (and expiry),
//! - global automation pause,
//! - time-driven `needsYou` (20s error delay) via a single weak deadline timer,
//! - coalesced cold-start / dirty-slice rebuilds using read-only snapshots.
use super::*;
use core_store::postgres::PgRead;
use std::collections::HashSet;

#[derive(Debug, Default)]
struct SliceVersions {
    requests: u64,
    vault_requests: u64,
    workbench: u64,
    attention: u64,
    paused: u64,
    devices: HashMap<String, u64>,
}

impl SliceVersions {
    fn device(&self, device: &str) -> u64 {
        self.devices.get(device).copied().unwrap_or(0)
    }

    fn bump_device(&mut self, device: &str) {
        let entry = self.devices.entry(device.to_owned()).or_insert(0);
        *entry = entry.wrapping_add(1);
    }
}

#[derive(Debug)]
struct DirtySlices {
    all_sessions: bool,
    sessions: HashSet<String>,
    requests: bool,
    vault_requests: bool,
    workbench: bool,
    attention: bool,
    paused: bool,
}

impl Default for DirtySlices {
    fn default() -> Self {
        Self {
            all_sessions: true,
            sessions: HashSet::new(),
            requests: true,
            vault_requests: true,
            workbench: true,
            attention: true,
            paused: true,
        }
    }
}

struct OverviewCache {
    data: OverviewSnapshot,
    dirty: DirtySlices,
    versions: SliceVersions,
    loaded_devices: HashSet<String>,
    published_ws: Option<(i64, i64, bool)>,
    published_sse: Option<CliOverviewCounts>,
    armed_deadline_ms: Option<i64>,
    timer_gen: u64,
    timer_abort: Option<tokio::task::AbortHandle>,
}

impl Default for OverviewCache {
    fn default() -> Self {
        Self {
            data: OverviewSnapshot::default(),
            dirty: DirtySlices::default(),
            versions: SliceVersions::default(),
            loaded_devices: HashSet::new(),
            published_ws: None,
            published_sse: None,
            armed_deadline_ms: None,
            timer_gen: 0,
            timer_abort: None,
        }
    }
}

impl Drop for OverviewCache {
    fn drop(&mut self) {
        if let Some(handle) = self.timer_abort.take() {
            handle.abort();
        }
    }
}

pub(super) struct OverviewState {
    cache: Mutex<OverviewCache>,
    rebuild: tokio::sync::Mutex<()>,
    #[cfg(test)]
    sse_wake: watch::Sender<u64>,
}

impl Default for OverviewState {
    fn default() -> Self {
        Self {
            cache: Mutex::default(),
            rebuild: tokio::sync::Mutex::default(),
            #[cfg(test)]
            sse_wake: watch::channel(0).0,
        }
    }
}

struct RefreshPlan {
    need_requests: bool,
    v_requests: u64,
    need_vault_requests: bool,
    v_vault_requests: u64,
    need_workbench: bool,
    v_workbench: u64,
    need_attention: bool,
    v_attention: u64,
    need_paused: bool,
    v_paused: u64,
    need_devices: Vec<(String, u64)>,
    online_versions: HashMap<String, u64>,
    known_sessions: HashMap<String, HashSet<String>>,
    cached_asked_cli: Option<HashMap<String, HashMap<String, i64>>>,
    cached_asked_vault: Option<HashMap<String, HashMap<String, i64>>>,
    clear_all_sessions: bool,
}

impl RefreshPlan {
    fn is_empty(&self) -> bool {
        !self.need_requests
            && !self.need_vault_requests
            && !self.need_workbench
            && !self.need_attention
            && !self.need_paused
            && self.need_devices.is_empty()
            && !self.clear_all_sessions
    }
}

struct LoadedSlices {
    requests: Option<HashMap<String, HashMap<String, i64>>>,
    vault_requests: Option<HashMap<String, HashMap<String, i64>>>,
    workbench: Option<HashSet<String>>,
    attention: Option<HashMap<String, OverviewAttentionRow>>,
    paused: Option<bool>,
    devices_loaded: Vec<(String, u64)>,
    sessions: HashMap<String, HashMap<String, OverviewSessionState>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WsEmit {
    None,
    OnChange,
    OnChangeIfPublished,
    Always,
}

struct PublishAction {
    counts: CliOverviewCounts,
    emit_ws: bool,
    notify_sse: bool,
    next_due: Option<i64>,
    now: i64,
}

impl OverviewCache {
    fn plan(&self, online: &[String], force_full: bool) -> RefreshPlan {
        let need_requests = force_full || self.dirty.requests;
        let need_vault_requests = force_full || self.dirty.vault_requests;
        let need_workbench = force_full || self.dirty.workbench;
        let need_attention = force_full || self.dirty.attention;
        let need_paused = force_full || self.dirty.paused;
        let clear_all_sessions = force_full || self.dirty.all_sessions;

        let mut need_devices = Vec::new();
        let mut online_versions = HashMap::with_capacity(online.len());
        let mut known_sessions = HashMap::with_capacity(online.len());
        for device in online {
            if online_versions.contains_key(device) {
                continue;
            }
            let ver = self.versions.device(device);
            online_versions.insert(device.clone(), ver);
            let needs_load = force_full
                || self.dirty.all_sessions
                || !self.loaded_devices.contains(device)
                || self.dirty.sessions.contains(device);
            if needs_load {
                need_devices.push((device.clone(), ver));
            } else if need_requests || need_vault_requests {
                let keys = self
                    .data
                    .sessions_by_device
                    .get(device)
                    .map(|m| m.keys().cloned().collect())
                    .unwrap_or_default();
                known_sessions.insert(device.clone(), keys);
            }
        }

        let need_asked_for_sessions =
            !need_devices.is_empty() || need_requests || need_vault_requests;
        let cached_asked_cli =
            (need_asked_for_sessions && !need_requests).then(|| self.data.asked_cli.clone());
        let cached_asked_vault = (need_asked_for_sessions && !need_vault_requests)
            .then(|| self.data.asked_vault.clone());

        RefreshPlan {
            need_requests,
            v_requests: self.versions.requests,
            need_vault_requests,
            v_vault_requests: self.versions.vault_requests,
            need_workbench,
            v_workbench: self.versions.workbench,
            need_attention,
            v_attention: self.versions.attention,
            need_paused,
            v_paused: self.versions.paused,
            need_devices,
            online_versions,
            known_sessions,
            cached_asked_cli,
            cached_asked_vault,
            clear_all_sessions,
        }
    }

    fn is_warm_for(&self, online: &[String]) -> bool {
        !self.dirty.requests
            && !self.dirty.vault_requests
            && !self.dirty.workbench
            && !self.dirty.attention
            && !self.dirty.paused
            && !self.dirty.all_sessions
            && online
                .iter()
                .all(|d| self.loaded_devices.contains(d) && !self.dirty.sessions.contains(d))
    }

    fn apply_loaded(
        &mut self,
        plan: &RefreshPlan,
        mut loaded: LoadedSlices,
        online_now: &[String],
        require_unmutated: bool,
    ) -> LoadedSlices {
        let can_install =
            |v_before: u64, v_now: u64| v_now == v_before && (!require_unmutated || v_before == 0);
        if let Some(reqs) = loaded.requests.take() {
            if can_install(plan.v_requests, self.versions.requests) {
                self.data.asked_cli = reqs;
                self.dirty.requests = false;
            } else {
                loaded.requests = Some(reqs);
            }
        }
        if let Some(reqs) = loaded.vault_requests.take() {
            if can_install(plan.v_vault_requests, self.versions.vault_requests) {
                self.data.asked_vault = reqs;
                self.dirty.vault_requests = false;
            } else {
                loaded.vault_requests = Some(reqs);
            }
        }
        if let Some(excluded) = loaded.workbench.take() {
            if can_install(plan.v_workbench, self.versions.workbench) {
                self.data.excluded_keys = excluded;
                self.dirty.workbench = false;
            } else {
                loaded.workbench = Some(excluded);
            }
        }
        if let Some(attention) = loaded.attention.take() {
            if can_install(plan.v_attention, self.versions.attention) {
                self.data.attention = attention;
                self.dirty.attention = false;
            } else {
                loaded.attention = Some(attention);
            }
        }
        if let Some(paused) = loaded.paused.take() {
            if can_install(plan.v_paused, self.versions.paused) {
                self.data.paused = paused;
                self.dirty.paused = false;
            } else {
                loaded.paused = Some(paused);
            }
        }
        let online_set: HashSet<&str> = online_now.iter().map(String::as_str).collect();
        let mut remaining_devices = Vec::new();
        for (device, dv_before) in std::mem::take(&mut loaded.devices_loaded) {
            if online_set.contains(device.as_str())
                && can_install(dv_before, self.versions.device(&device))
            {
                let entries = loaded.sessions.remove(&device).unwrap_or_default();
                self.data.sessions_by_device.insert(device.clone(), entries);
                self.loaded_devices.insert(device.clone());
                self.dirty.sessions.remove(&device);
            } else {
                remaining_devices.push((device, dv_before));
            }
        }
        loaded.devices_loaded = remaining_devices;
        if plan.clear_all_sessions && (!require_unmutated || loaded.devices_loaded.is_empty()) {
            self.data
                .sessions_by_device
                .retain(|d, _| online_set.contains(d.as_str()));
            self.loaded_devices
                .retain(|d| online_set.contains(d.as_str()));
            self.dirty
                .sessions
                .retain(|d| online_set.contains(d.as_str()));
            if online_now.iter().all(|d| self.loaded_devices.contains(d)) {
                self.dirty.all_sessions = false;
            }
        }
        loaded
    }

    fn counts_with_overlay(
        &self,
        uninstalled: &LoadedSlices,
        online: &[String],
        archived: &HashSet<String>,
        now: i64,
    ) -> CliOverviewCounts {
        if uninstalled.requests.is_none()
            && uninstalled.vault_requests.is_none()
            && uninstalled.workbench.is_none()
            && uninstalled.attention.is_none()
            && uninstalled.paused.is_none()
            && uninstalled.devices_loaded.is_empty()
        {
            return self.data.counts(online, archived, now);
        }
        let mut overlay = self.data.clone();
        if let Some(reqs) = &uninstalled.requests {
            overlay.asked_cli = reqs.clone();
        }
        if let Some(reqs) = &uninstalled.vault_requests {
            overlay.asked_vault = reqs.clone();
        }
        if let Some(excluded) = &uninstalled.workbench {
            overlay.excluded_keys = excluded.clone();
        }
        if let Some(attention) = &uninstalled.attention {
            overlay.attention = attention.clone();
        }
        if let Some(paused) = uninstalled.paused {
            overlay.paused = paused;
        }
        for (device, _) in &uninstalled.devices_loaded {
            let entries = uninstalled
                .sessions
                .get(device)
                .cloned()
                .unwrap_or_default();
            overlay.sessions_by_device.insert(device.clone(), entries);
        }
        overlay.counts(online, archived, now)
    }

    fn prepare_publish(
        &mut self,
        online: &[String],
        archived: &HashSet<String>,
        now: i64,
        has_sync: bool,
        ws_emit: WsEmit,
    ) -> PublishAction {
        self.data.prune_expired(now.saturating_sub(60_000));
        let counts = self.data.counts(online, archived, now);
        let next_due = self.data.next_transition_at(online, archived, now);
        let ws_key = counts.summary_key();
        let emit_ws = match ws_emit {
            WsEmit::None => false,
            WsEmit::OnChange => {
                let changed = self.published_ws != Some(ws_key);
                if changed {
                    self.published_ws = Some(ws_key);
                }
                changed
            }
            WsEmit::OnChangeIfPublished => {
                let changed = self.published_ws.is_some_and(|prev| prev != ws_key);
                if changed {
                    self.published_ws = Some(ws_key);
                }
                changed
            }
            WsEmit::Always => {
                self.published_ws = Some(ws_key);
                true
            }
        };
        let notify_sse = if has_sync && self.published_sse != Some(counts) {
            self.published_sse = Some(counts);
            true
        } else {
            false
        };
        PublishAction {
            counts,
            emit_ws,
            notify_sse,
            next_due,
            now,
        }
    }
}

async fn load_plan(tx: &mut PgRead, plan: &RefreshPlan, now: i64) -> Result<LoadedSlices> {
    let requests = if plan.need_requests {
        Some(tx.cli_overview_requests(now).await?)
    } else {
        None
    };
    let vault_requests = if plan.need_vault_requests {
        Some(tx.cli_overview_vault_requests(now).await?)
    } else {
        None
    };
    let workbench = if plan.need_workbench {
        Some(tx.cli_overview_excluded_keys().await?)
    } else {
        None
    };
    let attention = if plan.need_attention {
        Some(tx.cli_overview_attention().await?)
    } else {
        None
    };
    let paused = if plan.need_paused {
        Some(tx.cli_paused().await?)
    } else {
        None
    };

    let mut devices_loaded = plan.need_devices.clone();
    let mut asked_keys = Vec::new();
    if !devices_loaded.is_empty() || plan.need_requests || plan.need_vault_requests {
        let mut keys = HashSet::new();
        for source in [
            requests.as_ref().or(plan.cached_asked_cli.as_ref()),
            vault_requests.as_ref().or(plan.cached_asked_vault.as_ref()),
        ]
        .into_iter()
        .flatten()
        {
            for (key, reqs) in source {
                if reqs.values().any(|&exp| exp > now) {
                    keys.insert(key.clone());
                }
            }
        }
        if plan.need_requests || plan.need_vault_requests {
            let mut scheduled: HashSet<&str> =
                devices_loaded.iter().map(|(d, _)| d.as_str()).collect();
            let mut extra = Vec::new();
            for key in &keys {
                if let Some((device, _)) = session_key(key)
                    && !scheduled.contains(device)
                    && let Some(&ver) = plan.online_versions.get(device)
                    && plan
                        .known_sessions
                        .get(device)
                        .is_none_or(|known| !known.contains(key))
                {
                    extra.push((device.to_owned(), ver));
                    scheduled.insert(device);
                }
            }
            devices_loaded.extend(extra);
        }
        asked_keys = keys.into_iter().collect();
    }

    let sessions = if devices_loaded.is_empty() {
        HashMap::new()
    } else {
        let device_ids: Vec<String> = devices_loaded.iter().map(|(d, _)| d.clone()).collect();
        tx.cli_overview_sessions(&device_ids, &asked_keys).await?
    };

    Ok(LoadedSlices {
        requests,
        vault_requests,
        workbench,
        attention,
        paused,
        devices_loaded,
        sessions,
    })
}

impl Hub {
    /// Bind `Sync` so CLI overview changes wake `/api/events` SSE streams via
    /// `sync.streams.notify_change(wid)` without writing to PostgreSQL.
    pub fn bind_sync(&self, sync: &Arc<crate::domains::sync_push::Sync>) {
        if self.0.sync.set(Arc::downgrade(sync)).is_ok() {
            self.publish_overview_if_warm(WsEmit::None);
        }
    }

    pub(super) fn bind_sync_from_state(&self, state: &crate::http::AppState) {
        if self.0.sync.get().is_none()
            && let Ok(sync) = state.service::<crate::domains::sync_push::Sync>()
        {
            self.bind_sync(&sync);
        }
    }

    fn overview_devices_set(&self) -> Result<(Vec<String>, HashSet<String>)> {
        let mut online = Vec::new();
        let mut archived = HashSet::new();
        for (device, link) in self.links()?.iter().filter(|(_, l)| l.ready) {
            online.push(device.clone());
            archived.extend(
                link.sessions
                    .iter()
                    .filter(|(_, s)| s["archived"] == true)
                    .map(|(k, _)| k.clone()),
            );
        }
        Ok((online, archived))
    }

    fn overview_cache(&self) -> Result<std::sync::MutexGuard<'_, OverviewCache>> {
        self.0
            .overview
            .cache
            .lock()
            .map_err(|_| CoreError::Internal)
    }

    fn has_sync(&self) -> bool {
        self.0.sync.get().and_then(Weak::upgrade).is_some()
    }

    fn dispatch_publish(&self, action: PublishAction) {
        if action.emit_ws {
            self.emit(Self::summary_frame(action.counts.to_json()));
        }
        if action.notify_sse
            && let Some(sync) = self.0.sync.get().and_then(Weak::upgrade)
        {
            sync.streams.notify_change(self.0.job.wid());
            #[cfg(test)]
            self.0
                .overview
                .sse_wake
                .send_modify(|n| *n = n.wrapping_add(1));
        }
        self.arm_overview_timer(action.next_due, action.now);
    }

    fn arm_overview_timer(&self, due_ms: Option<i64>, now: i64) {
        let Ok(mut cache) = self.0.overview.cache.lock() else {
            return;
        };
        if cache.armed_deadline_ms == due_ms {
            return;
        }
        if let Some(handle) = cache.timer_abort.take() {
            handle.abort();
        }
        cache.timer_gen = cache.timer_gen.wrapping_add(1);
        cache.armed_deadline_ms = due_ms;
        let Some(due) = due_ms else {
            return;
        };
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            cache.armed_deadline_ms = None;
            return;
        };
        let expected_gen = cache.timer_gen;
        let delay_ms = due.saturating_sub(now).max(1) as u64;
        let weak = Arc::downgrade(&self.0);
        let handle = rt.spawn(async move {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let revoked = inner.store.revoked();
            drop(inner);
            tokio::select! {
                _ = revoked.cancelled() => return,
                _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
            }
            let Some(inner) = weak.upgrade() else {
                return;
            };
            Hub(inner).fire_overview_timer(expected_gen);
        });
        cache.timer_abort = Some(handle.abort_handle());
    }

    fn fire_overview_timer(&self, expected_gen: u64) {
        {
            let Ok(mut cache) = self.0.overview.cache.lock() else {
                return;
            };
            if cache.timer_gen != expected_gen {
                return;
            }
            cache.armed_deadline_ms = None;
            cache.timer_abort = None;
        }
        self.publish_overview_if_warm(WsEmit::OnChangeIfPublished);
    }

    /// Evaluate and publish strictly from memory when all slices needed for
    /// the current online devices are warm. Returns `true` if warm.
    fn publish_overview_if_warm(&self, ws_emit: WsEmit) -> bool {
        let Ok((online, archived)) = self.overview_devices_set() else {
            return false;
        };
        let has_sync = self.has_sync();
        let now = now_ms();
        let action = {
            let Ok(mut cache) = self.0.overview.cache.lock() else {
                return false;
            };
            if !cache.is_warm_for(&online) {
                return false;
            }
            cache.prepare_publish(&online, &archived, now, has_sync, ws_emit)
        };
        self.dispatch_publish(action);
        true
    }

    /// Read `/api/state` (`Section::Overview.cliAgents`) or `sub.list` summary.
    /// Uses pure memory on warm cache; falls back to the caller's `PgRead`
    /// snapshot without opening a second store transaction when cold or dirty.
    pub(crate) async fn overview_for_state(&self, tx: &mut PgRead) -> Result<Value> {
        let (online, archived) = self.overview_devices_set()?;
        let now = now_ms();
        enum FastOrPlan {
            Fast(CliOverviewCounts, Option<i64>),
            Plan(RefreshPlan),
        }
        let step = {
            let cache = self.overview_cache()?;
            let plan = cache.plan(&online, false);
            if plan.is_empty() {
                FastOrPlan::Fast(
                    cache.data.counts(&online, &archived, now),
                    cache.data.next_transition_at(&online, &archived, now),
                )
            } else {
                FastOrPlan::Plan(plan)
            }
        };
        let plan = match step {
            FastOrPlan::Fast(mut counts, next_due) => {
                counts.needs_you = self.attention_needs_you(tx).await?;
                self.arm_overview_timer(next_due, now);
                return Ok(counts.to_json());
            }
            FastOrPlan::Plan(plan) => plan,
        };
        let loaded = load_plan(tx, &plan, now).await?;
        let (online_now, archived_now) = self.overview_devices_set()?;
        let (mut counts, next_due) = {
            let mut cache = self.overview_cache()?;
            // The caller opened `tx` before entering this method, so only slices
            // that have never been mutated since boot (`version == 0`) are
            // MVCC-safe to install into the shared cache from `tx`.
            let uninstalled = cache.apply_loaded(&plan, loaded, &online_now, true);
            let counts = cache.counts_with_overlay(&uninstalled, &online_now, &archived_now, now);
            let next_due = cache
                .is_warm_for(&online_now)
                .then(|| {
                    cache
                        .data
                        .next_transition_at(&online_now, &archived_now, now)
                })
                .flatten();
            (counts, next_due)
        };
        counts.needs_you = self.attention_needs_you(tx).await?;
        if let Some(due) = next_due {
            self.arm_overview_timer(Some(due), now);
        }
        Ok(counts.to_json())
    }

    /// Cold-start / periodic tick entry called by `cli.queue`.
    /// Never writes `app.cli_overview`; performs a read-only batch rebuild on
    /// recovery or when dirty, and pure in-memory time evaluation otherwise.
    pub(super) async fn sync_overview_tick(
        &self,
        ctx: &WorkspaceContext,
        restart: bool,
    ) -> Result<()> {
        self.refresh_overview_inner(ctx, restart, WsEmit::OnChange)
            .await?;
        Ok(())
    }

    pub(super) async fn publish_overview_summary(&self) -> Result<()> {
        self.overview_mark_requests_dirty();
        self.refresh_overview_inner(&self.0.job, false, WsEmit::Always)
            .await?;
        Ok(())
    }

    pub(super) async fn publish_vault_overview_summary(&self) {
        self.overview_mark_vault_dirty();
        let _ = self
            .refresh_overview_inner(&self.0.job, false, WsEmit::Always)
            .await;
    }

    pub(super) async fn sync_vault_overview_on_change(&self) {
        self.overview_mark_vault_dirty();
        let _ = self
            .refresh_overview_inner(&self.0.job, false, WsEmit::OnChange)
            .await;
    }

    pub(super) fn publish_overview_ws_on_change(&self) {
        self.publish_overview_if_warm(WsEmit::OnChange);
    }

    pub(super) fn overview_vault_differs(
        &self,
        current: &HashMap<String, (String, String)>,
    ) -> bool {
        let Ok(cache) = self.0.overview.cache.lock() else {
            return true;
        };
        let mut cached_count = 0usize;
        for (key, reqs) in &cache.data.asked_vault {
            for cli_id in reqs.keys() {
                cached_count += 1;
                if current.get(cli_id).map(|(k, _)| k.as_str()) != Some(key.as_str()) {
                    return true;
                }
            }
        }
        cached_count != current.len()
    }

    pub(super) async fn sync_overview_best_effort(&self, ctx: &WorkspaceContext) {
        let _ = self.refresh_overview_inner(ctx, false, WsEmit::None).await;
    }

    async fn refresh_overview_inner(
        &self,
        ctx: &WorkspaceContext,
        force_full: bool,
        ws_emit: WsEmit,
    ) -> Result<CliOverviewCounts> {
        let _guard = self.0.overview.rebuild.lock().await;
        let mut full = force_full;
        for _ in 0..3 {
            let (online, archived) = self.overview_devices_set()?;
            let now = now_ms();
            let has_sync = self.has_sync();
            let plan = {
                let mut cache = self.overview_cache()?;
                let plan = cache.plan(&online, full);
                if plan.is_empty() {
                    let action = cache.prepare_publish(&online, &archived, now, has_sync, ws_emit);
                    let counts = action.counts;
                    drop(cache);
                    self.dispatch_publish(action);
                    return Ok(counts);
                }
                plan
            };
            #[cfg(test)]
            if self
                .0
                .fail_overview_rebuild
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(CoreError::Busy);
            }
            let mut tx = self.0.store.read(ctx).await?;
            let loaded = load_plan(&mut tx, &plan, now).await?;
            drop(tx);
            let (online_now, archived_now) = self.overview_devices_set()?;
            let now = now_ms();
            let has_sync = self.has_sync();
            let ready = {
                let mut cache = self.overview_cache()?;
                let _ = cache.apply_loaded(&plan, loaded, &online_now, false);
                if cache.is_warm_for(&online_now) {
                    Some(cache.prepare_publish(&online_now, &archived_now, now, has_sync, ws_emit))
                } else {
                    None
                }
            };
            if let Some(action) = ready {
                let counts = action.counts;
                self.dispatch_publish(action);
                return Ok(counts);
            }
            full = false;
        }
        let (online, archived) = self.overview_devices_set()?;
        let cache = self.overview_cache()?;
        Ok(cache.data.counts(&online, &archived, now_ms()))
    }

    // --- Event-driven incremental / invalidation hooks ---

    pub(super) fn overview_device_offline(&self, device: &str) {
        if let Ok(mut cache) = self.0.overview.cache.lock() {
            cache.data.sessions_by_device.remove(device);
            cache.loaded_devices.remove(device);
            cache.dirty.sessions.remove(device);
            cache.versions.bump_device(device);
        }
        self.mark_attention_dirty();
        self.publish_overview_if_warm(WsEmit::None);
    }

    /// Batch-rebuild a device's overview slice on reconnect / sync readiness.
    pub(super) async fn overview_device_ready(&self, device: &str) {
        if let Ok(mut cache) = self.0.overview.cache.lock() {
            cache.dirty.sessions.insert(device.to_owned());
            cache.dirty.requests = true;
            cache.dirty.workbench = true;
            cache.versions.bump_device(device);
            cache.versions.requests = cache.versions.requests.wrapping_add(1);
            cache.versions.workbench = cache.versions.workbench.wrapping_add(1);
        }
        self.mark_attention_dirty();
        self.sync_overview_best_effort(&self.0.job).await;
    }

    pub(super) async fn overview_directory_updated(
        &self,
        device: &str,
        full: bool,
        upserts: &[(String, OverviewSessionState, bool)],
        removes: &[String],
        orphans: &[(String, String)],
        unheld_any: bool,
    ) {
        {
            let Ok(mut cache) = self.0.overview.cache.lock() else {
                return;
            };
            if full {
                let mut next = HashMap::with_capacity(upserts.len());
                for (key, state, hidden) in upserts {
                    if *hidden {
                        next.remove(key);
                    } else {
                        next.insert(key.clone(), *state);
                    }
                }
                for key in removes {
                    next.remove(key);
                }
                cache
                    .data
                    .sessions_by_device
                    .insert(device.to_owned(), next);
                cache.loaded_devices.insert(device.to_owned());
                cache.dirty.sessions.remove(device);
                cache.versions.bump_device(device);
            } else if cache.loaded_devices.contains(device)
                && !cache.dirty.all_sessions
                && !cache.dirty.sessions.contains(device)
            {
                let entries = cache
                    .data
                    .sessions_by_device
                    .entry(device.to_owned())
                    .or_default();
                for (key, state, hidden) in upserts {
                    if *hidden {
                        entries.remove(key);
                    } else {
                        entries.insert(key.clone(), *state);
                    }
                }
                for key in removes {
                    entries.remove(key);
                }
                cache.versions.bump_device(device);
            } else {
                cache.versions.bump_device(device);
            }
            if !orphans.is_empty() {
                for (key, id) in orphans {
                    if let Some(reqs) = cache.data.asked_cli.get_mut(key) {
                        reqs.remove(id);
                        if reqs.is_empty() {
                            cache.data.asked_cli.remove(key);
                        }
                    }
                }
                cache.versions.requests = cache.versions.requests.wrapping_add(1);
            }
            if unheld_any {
                cache.dirty.requests = true;
                cache.versions.requests = cache.versions.requests.wrapping_add(1);
            }
        }
        self.mark_attention_dirty();
        let is_ready = self
            .links()
            .is_ok_and(|l| l.get(device).is_some_and(|link| link.ready));
        if is_ready && !self.publish_overview_if_warm(WsEmit::None) {
            self.sync_overview_best_effort(&self.0.job).await;
        }
    }

    pub(super) async fn overview_set_paused(&self, ctx: &WorkspaceContext, paused: bool) {
        if let Ok(mut cache) = self.0.overview.cache.lock() {
            cache.data.paused = paused;
            cache.dirty.paused = false;
            cache.versions.paused = cache.versions.paused.wrapping_add(1);
        }
        self.mark_attention_dirty();
        if !self.publish_overview_if_warm(WsEmit::None) {
            self.sync_overview_best_effort(ctx).await;
        }
    }

    pub(super) async fn overview_add_cli_request(&self, key: &str, id: &str, expires_at: i64) {
        let mut need_session_reload = false;
        if let Ok(mut cache) = self.0.overview.cache.lock() {
            cache
                .data
                .asked_cli
                .entry(key.to_owned())
                .or_default()
                .insert(id.to_owned(), expires_at);
            cache.versions.requests = cache.versions.requests.wrapping_add(1);
            if let Some((device, _)) = session_key(key)
                && cache.loaded_devices.contains(device)
                && cache
                    .data
                    .sessions_by_device
                    .get(device)
                    .is_none_or(|m| !m.contains_key(key))
            {
                cache.dirty.sessions.insert(device.to_owned());
                cache.versions.bump_device(device);
                need_session_reload = true;
            }
        }
        self.mark_attention_dirty();
        if need_session_reload || !self.publish_overview_if_warm(WsEmit::None) {
            self.sync_overview_best_effort(&self.0.job).await;
        }
    }

    pub(super) async fn overview_remove_cli_request(&self, key: &str, id: &str) {
        if let Ok(mut cache) = self.0.overview.cache.lock() {
            if let Some(reqs) = cache.data.asked_cli.get_mut(key) {
                reqs.remove(id);
                if reqs.is_empty() {
                    cache.data.asked_cli.remove(key);
                }
            }
            cache.versions.requests = cache.versions.requests.wrapping_add(1);
        }
        self.mark_attention_dirty();
        if !self.publish_overview_if_warm(WsEmit::None) {
            self.sync_overview_best_effort(&self.0.job).await;
        }
    }

    pub(super) async fn overview_remove_cli_requests(&self, items: &[(String, String)]) {
        if items.is_empty() {
            return;
        }
        if let Ok(mut cache) = self.0.overview.cache.lock() {
            for (key, id) in items {
                if let Some(reqs) = cache.data.asked_cli.get_mut(key) {
                    reqs.remove(id);
                    if reqs.is_empty() {
                        cache.data.asked_cli.remove(key);
                    }
                }
            }
            cache.versions.requests = cache.versions.requests.wrapping_add(1);
        }
        self.mark_attention_dirty();
        if !self.publish_overview_if_warm(WsEmit::None) {
            self.sync_overview_best_effort(&self.0.job).await;
        }
    }

    pub(super) fn overview_mark_requests_dirty(&self) {
        if let Ok(mut cache) = self.0.overview.cache.lock() {
            cache.dirty.requests = true;
            cache.versions.requests = cache.versions.requests.wrapping_add(1);
        }
        self.mark_attention_dirty();
    }

    pub(super) fn overview_mark_vault_dirty(&self) {
        if let Ok(mut cache) = self.0.overview.cache.lock() {
            cache.dirty.vault_requests = true;
            cache.versions.vault_requests = cache.versions.vault_requests.wrapping_add(1);
        }
        self.mark_attention_dirty();
    }

    pub(super) fn overview_mark_workbench_dirty(&self) {
        if let Ok(mut cache) = self.0.overview.cache.lock() {
            cache.dirty.workbench = true;
            cache.versions.workbench = cache.versions.workbench.wrapping_add(1);
        }
        self.mark_attention_dirty();
    }

    pub(super) fn overview_on_deleted_keys(&self, keys: &[String]) {
        if let Ok(mut cache) = self.0.overview.cache.lock() {
            for key in keys {
                if let Some((device, _)) = session_key(key)
                    && let Some(sessions) = cache.data.sessions_by_device.get_mut(device)
                {
                    sessions.remove(key);
                }
                cache.data.asked_cli.remove(key);
                cache.data.attention.remove(key);
            }
            cache.dirty.workbench = true;
            cache.dirty.requests = true;
            cache.dirty.attention = true;
            cache.versions.workbench = cache.versions.workbench.wrapping_add(1);
            cache.versions.requests = cache.versions.requests.wrapping_add(1);
            cache.versions.attention = cache.versions.attention.wrapping_add(1);
        }
        self.mark_attention_dirty();
    }

    pub(super) fn overview_mark_sessions_dirty<I>(&self, devices: I)
    where
        I: IntoIterator<Item = String>,
    {
        if let Ok(mut cache) = self.0.overview.cache.lock() {
            for device in devices {
                cache.versions.bump_device(&device);
                cache.dirty.sessions.insert(device);
            }
        }
        self.mark_attention_dirty();
    }

    pub(super) fn overview_mark_attention_dirty(&self, check_requests_key: Option<&str>) {
        if let Ok(mut cache) = self.0.overview.cache.lock() {
            cache.dirty.attention = true;
            cache.versions.attention = cache.versions.attention.wrapping_add(1);
            if let Some(key) = check_requests_key
                && cache.data.asked_cli.contains_key(key)
            {
                cache.dirty.requests = true;
                cache.versions.requests = cache.versions.requests.wrapping_add(1);
            }
        }
        self.mark_attention_dirty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        domains::sync_push::{ROUTES as SYNC_ROUTES, Streams, Sync as SyncService},
        http as web,
    };
    use axum::{
        body::{Body, to_bytes},
        http::{Request as HttpRequest, StatusCode},
    };
    use core_domain::{
        access::{Grant, GrantVerifier, Session, SignedEnvelope, Verification},
        domains::sync_push::{Access, Client, Projection, Section, Selection},
        ports::Authorize,
    };
    use core_store::postgres::fixture::{Database, call, isolated};
    use core_wire::{
        internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
        public::RouteId,
    };
    use tower::ServiceExt;

    struct JobVerifier(Uuid);
    impl GrantVerifier for JobVerifier {
        async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(req.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::Job("cli.overview.test".into()),
                Default::default(),
                1,
                None,
            ))
        }
    }

    struct UserVerifier(Uuid);
    impl GrantVerifier for UserVerifier {
        async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(req.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::User("local-owner".into()),
                Default::default(),
                1,
                Some(Session {
                    id: "owner-session".into(),
                    version: 1,
                }),
            ))
        }
    }

    struct FixedAuth(WorkspaceContext);
    impl web::RequestAuth for FixedAuth {
        fn authorize<'a>(
            &'a self,
            _: RouteId,
            _: &'a axum::http::request::Parts,
            _: &'a Call,
        ) -> Pending<'a, WorkspaceContext> {
            let ctx = self.0.clone();
            Box::pin(async move { Ok(ctx) })
        }
    }

    struct DummyExt;
    impl Extensions for DummyExt {
        fn wake<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a str,
            _: &'a str,
            _: &'a Call,
        ) -> Pending<'a, ()> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
        fn handle<'a>(&'a self, _: &'a str, _: Uuid, _: Value) -> Pending<'a, ExtensionReply> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
        fn write_result<'a>(&'a self, _: &'a str, _: Uuid, _: Value) -> Pending<'a, ()> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
    }

    struct DummyAccess;
    impl Access for DummyAccess {
        fn verify<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a str,
            _: &'a str,
            _: &'a Call,
        ) -> Pending<'a, Client> {
            Box::pin(async {
                Ok(Client {
                    owner: true,
                    user_id: "local-owner".into(),
                    workspace_id: "personal".into(),
                    device_id: None,
                })
            })
        }
    }

    struct OverviewProjection(Hub);
    impl Projection<PgRead> for OverviewProjection {
        fn origin_for(&self, _: &str) -> Option<String> {
            Some("http://127.0.0.1".into())
        }
        fn deleted<'a>(&'a self, _: &'a mut PgRead, _: &'a str, _: &'a str) -> Pending<'a, bool> {
            Box::pin(async { Ok(false) })
        }
        fn read<'a>(
            &'a self,
            tx: &'a mut PgRead,
            _: &'a Selection,
            _: &'a Client,
            section: Section,
        ) -> Pending<'a, Value> {
            let hub = self.0.clone();
            Box::pin(async move {
                let mut map = serde_json::Map::new();
                for &name in section.fields() {
                    let value = match name {
                        "cliAgents" => hub.overview_for_state(tx).await?,
                        "hostDeviceId" | "dataDir" => json!(""),
                        "workspaceAdmin" | "lanEnabled" => json!(false),
                        "historySeq" => json!(0_u64),
                        "config"
                        | "modelStatus"
                        | "modelStatusDefault"
                        | "modelVisibility"
                        | "imageModelSelection"
                        | "feishu"
                        | "wecom"
                        | "node"
                        | "todoSummary"
                        | "userAvatar" => json!({}),
                        _ => json!([]),
                    };
                    map.insert(name.into(), value);
                }
                Ok(Value::Object(map))
            })
        }
    }

    async fn test_job(wid: Uuid) -> WorkspaceContext {
        let raw = serde_json::to_vec(&RouteEnvelope {
            version: ROUTE_VERSION,
            wid,
            target: Target::Workspace,
            route: "JOB /cli.overview".into(),
            session_id: None,
            session_version: None,
            cut_epoch: 1,
            request_id: Uuid::new_v4(),
            deadline: i64::MAX,
            nonce: "overview-test".into(),
        })
        .unwrap();
        JobVerifier(wid)
            .check(
                SignedEnvelope {
                    raw: &raw,
                    signature: b"test",
                },
                "JOB",
                RouteId("/cli.overview"),
                &call(),
            )
            .await
            .unwrap()
    }

    async fn test_owner(wid: Uuid) -> WorkspaceContext {
        let raw = serde_json::to_vec(&RouteEnvelope {
            version: ROUTE_VERSION,
            wid,
            target: Target::Workspace,
            route: "GET /api/state".into(),
            session_id: Some("owner-session".into()),
            session_version: Some(1),
            cut_epoch: 1,
            request_id: Uuid::new_v4(),
            deadline: i64::MAX,
            nonce: "overview-state".into(),
        })
        .unwrap();
        UserVerifier(wid)
            .check(
                SignedEnvelope {
                    raw: &raw,
                    signature: b"test",
                },
                "GET",
                RouteId("/api/state"),
                &call(),
            )
            .await
            .unwrap()
    }

    fn test_sync(hub: &Hub) -> Arc<SyncService> {
        Arc::new(SyncService {
            workspace_core_id: "personal".into(),
            access: Arc::new(DummyAccess),
            projection: Arc::new(OverviewProjection(hub.clone())),
            streams: Streams::default(),
            push: None,
        })
    }

    fn sync_router(
        store: PgStore,
        owner: WorkspaceContext,
        sync: Arc<SyncService>,
    ) -> axum::Router {
        let state = web::AppState::new(
            Default::default(),
            web::Config {
                core_id: "overview-test".into(),
                now: std::time::SystemTime::now,
            },
            store,
            Arc::new(FixedAuth(owner)),
        )
        .with_service_arc(sync);
        web::router(&[SYNC_ROUTES], state)
    }

    async fn fetch_state(app: &axum::Router) -> Value {
        let req = HttpRequest::builder()
            .method("GET")
            .uri("/api/state?view=summary")
            .header("host", "127.0.0.1")
            .body(Body::empty())
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn test_cap() -> CliAgentsCapability {
        CliAgentsCapability::parse(&json!({
            "version": 1,
            "engines": ["pi", "codex"],
            "terminal": {"name": "herdr-core", "version": "1", "ready": true}
        }))
        .unwrap()
    }

    fn insert_link(
        hub: &Hub,
        device: &str,
        socket: Uuid,
        ready: bool,
        sessions: HashMap<String, Value>,
    ) {
        hub.links().unwrap().insert(
            device.to_owned(),
            Link {
                socket,
                round: None,
                installed: true,
                ready,
                cap: test_cap(),
                meta: DeviceMeta::default(),
                tx: mpsc::channel(4).0,
                sessions,
                generations: HashMap::new(),
                review_generations: HashMap::new(),
                turns: HashMap::new(),
            },
        );
    }

    fn drain_summaries(rx: &mut broadcast::Receiver<Arc<Value>>) -> Vec<Value> {
        let mut out = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            if frame["type"] == "summary" {
                out.push(frame.as_ref().clone());
            }
        }
        out
    }

    #[tokio::test]
    async fn memory_overview_handles_cold_start_multi_device_reconnect_archive_pause_requests_and_sse()
     {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = test_job(db.wid).await;
            let owner = test_owner(db.wid).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
            )
            .await;
            let cipher = Arc::new(WorkspaceCipher::from_root(&[9; 32], None).unwrap());
            let hub = Hub::new(
                store.clone(),
                job.clone(),
                cipher.clone(),
                Arc::new(DummyExt),
            )
            .unwrap();
            let sync = test_sync(&hub);
            let app = sync_router(store.clone(), owner, sync.clone());
            let mut ws_rx = hub.0.events.subscribe();

            let s1 = Uuid::new_v4();
            let s2 = Uuid::new_v4();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection) VALUES
                     (app.current_wid(),'dev1','personal','local-owner','d1','macos','1','bound','[]',1,1,'{s1}'),
                     (app.current_wid(),'dev2','personal','local-owner','d2','linux','1','bound','[]',1,1,'{s2}');"
                ),
            )
            .await;
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.cli_link("dev1", s1).await.unwrap();
            tx.cli_link("dev2", s2).await.unwrap();
            tx.cli_directory(
                "dev1",
                &json!({"full":true,"seq":1,"upserts":[
                    {"engine":"pi","nativeId":"r1","cwd":"/a","configDir":"","state":"running","title":"r1","lastActivityAt":1},
                    {"engine":"pi","nativeId":"i1","cwd":"/a","configDir":"","state":"idle","title":"i1","lastActivityAt":1}
                ],"removes":[]}),
            )
            .await
            .unwrap();
            tx.cli_directory(
                "dev2",
                &json!({"full":true,"seq":1,"upserts":[
                    {"engine":"codex","nativeId":"w1","cwd":"/b","configDir":"","state":"waiting","title":"w1","lastActivityAt":1}
                ],"removes":[]}),
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();

            insert_link(&hub, "dev1", s1, true, HashMap::new());
            insert_link(&hub, "dev2", s2, true, HashMap::new());

            // 1. Cold-start rebuild BEFORE binding Sync; binding Sync catches up SSE revision.
            let before_rev = fetch_state(&app).await["sync"]["revision"].as_i64().unwrap();
            hub.sync_overview_tick(&job, true).await.unwrap();
            let persisted: i64 =
                sqlx::query_scalar("SELECT count(*) FROM app.cli_overview WHERE wid=$1")
                    .bind(db.wid)
                    .fetch_one(&db.admin)
                    .await
                    .unwrap();
            assert_eq!(
                persisted, 0,
                "persisted app.cli_overview hotspot must never be written"
            );
            hub.bind_sync(&sync);

            let state1 = fetch_state(&app).await;
            assert_eq!(
                state1["cliAgents"],
                json!({"running":1,"waiting":1,"paused":false,"needsYou":1})
            );
            let rev1 = state1["sync"]["revision"].as_i64().unwrap();
            assert!(rev1 > before_rev, "binding Sync must catch up SSE revision");
            assert!(
                drain_summaries(&mut ws_rx)
                    .last()
                    .is_some_and(|v| v["running"] == 1 && v["waiting"] == 1)
            );

            // 2. Pending request on idle session promotes it to waiting and wakes SSE.
            let exp = now_ms() + 60_000;
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.cli_event(
                "dev1:pi:i1",
                &json!({"type":"cli.request","id":"req-1","kind":"permission","tool":"Write","summary":"s"}),
                &cipher,
                "personal",
                "local-owner",
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
            hub.overview_add_cli_request("dev1:pi:i1", "req-1", exp)
                .await;
            let state2 = fetch_state(&app).await;
            assert_eq!(
                state2["cliAgents"],
                json!({"running":1,"waiting":2,"paused":false,"needsYou":2})
            );
            let rev2 = state2["sync"]["revision"].as_i64().unwrap();
            assert!(rev2 > rev1);

            // 3. Device-level archive excludes `dev1:pi:r1` in memory immediately.
            hub.links()
                .unwrap()
                .get_mut("dev1")
                .unwrap()
                .sessions
                .insert(
                    "dev1:pi:r1".into(),
                    json!({"key":"dev1:pi:r1","archived":true,"state":"running"}),
                );
            hub.publish_overview_if_warm(WsEmit::None);
            let state3 = fetch_state(&app).await;
            assert_eq!(
                state3["cliAgents"],
                json!({"running":0,"waiting":2,"paused":false,"needsYou":2})
            );
            let rev3 = state3["sync"]["revision"].as_i64().unwrap();
            assert!(rev3 > rev2);

            // 4. Pause toggle updates in memory and wakes SSE immediately; next
            //    in-memory tick publishes the WS `summary` delta with zero DB writes.
            hub.overview_set_paused(&job, true).await;
            let state4 = fetch_state(&app).await;
            assert_eq!(
                state4["cliAgents"],
                json!({"running":0,"waiting":2,"paused":true,"needsYou":2})
            );
            let rev4 = state4["sync"]["revision"].as_i64().unwrap();
            assert!(rev4 > rev3);
            hub.sync_overview_tick(&job, false).await.unwrap();
            assert!(
                drain_summaries(&mut ws_rx)
                    .last()
                    .is_some_and(|v| v["paused"] == true)
            );

            // 5. Disconnect dev2 -> drops dev2's waiting session immediately; reconnect rebuilds it.
            hub.links().unwrap().remove("dev2");
            hub.overview_device_offline("dev2");
            let state5 = fetch_state(&app).await;
            assert_eq!(
                state5["cliAgents"],
                json!({"running":0,"waiting":1,"paused":true,"needsYou":1})
            );
            let rev5 = state5["sync"]["revision"].as_i64().unwrap();
            assert!(rev5 > rev4);

            insert_link(&hub, "dev2", s2, true, HashMap::new());
            hub.overview_device_ready("dev2").await;
            let state6 = fetch_state(&app).await;
            assert_eq!(
                state6["cliAgents"],
                json!({"running":0,"waiting":2,"paused":true,"needsYou":2})
            );
            assert!(state6["sync"]["revision"].as_i64().unwrap() > rev5);

            // 6. Still zero rows in app.cli_overview!
            let persisted: i64 =
                sqlx::query_scalar("SELECT count(*) FROM app.cli_overview WHERE wid=$1")
                    .bind(db.wid)
                    .fetch_one(&db.admin)
                    .await
                    .unwrap();
            assert_eq!(persisted, 0);
        })
        .await;
    }

    #[tokio::test]
    async fn time_driven_needs_you_and_seen_cancellation_wake_sse_without_db_writes() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = test_job(db.wid).await;
            let owner = test_owner(db.wid).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
            )
            .await;
            let cipher = Arc::new(WorkspaceCipher::from_root(&[11; 32], None).unwrap());
            let hub = Hub::new(store.clone(), job.clone(), cipher, Arc::new(DummyExt)).unwrap();
            let sync = test_sync(&hub);
            let app = sync_router(store.clone(), owner, sync.clone());
            hub.bind_sync(&sync);
            let mut wake_rx = hub.0.overview.sse_wake.subscribe();

            // Seed an unseen error whose 20s delay matures in ~250ms.
            let ended_at = now_ms() - (ERROR_NEEDS_YOU_DELAY_MS - 250);
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version)
                     VALUES(app.current_wid(),'dev1','personal','local-owner','d1','macos','1','bound','[]',1,1);
                     INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,first_seen_at,updated_at)
                     VALUES(app.current_wid(),'dev1:pi:err','dev1','pi','err','','/a','err','idle',1,1,1);
                     INSERT INTO app.cli_session_attention
                     (wid,session_key,workspace_id,owner_user_id,phase,phase_since,turn_ended_at,turn_device_ended_at,turn_reason,seen_at)
                     VALUES(app.current_wid(),'dev1:pi:err','personal','local-owner','error',{ended_at},{ended_at},{ended_at},'error',0)"
                ),
            )
            .await;

            hub.sync_overview_tick(&job, true).await.unwrap();
            let before = fetch_state(&app).await;
            assert_eq!(before["cliAgents"]["needsYou"], 0);
            let rev_before = before["sync"]["revision"].as_i64().unwrap();
            let _ = wake_rx.borrow_and_update();

            // Wait for the in-memory deadline timer to fire at `ended_at + 20_000`.
            tokio::time::timeout(Duration::from_millis(1500), wake_rx.changed())
                .await
                .expect("time-driven needsYou must wake SSE")
                .unwrap();

            let matured = fetch_state(&app).await;
            assert_eq!(matured["cliAgents"]["needsYou"], 1);
            let rev_matured = matured["sync"]["revision"].as_i64().unwrap();
            assert!(rev_matured > rev_before);

            // Marking `seen` immediately clears `needsYou` and wakes SSE again.
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.cli_mark("seen", &json!({"key":"dev1:pi:err"}))
                .await
                .unwrap();
            tx.commit().await.unwrap();
            hub.overview_mark_attention_dirty(None);
            hub.sync_overview_best_effort(&job).await;

            let after_seen = fetch_state(&app).await;
            assert_eq!(after_seen["cliAgents"]["needsYou"], 0);
            assert!(after_seen["sync"]["revision"].as_i64().unwrap() > rev_matured);

            let persisted: i64 =
                sqlx::query_scalar("SELECT count(*) FROM app.cli_overview WHERE wid=$1")
                    .bind(db.wid)
                    .fetch_one(&db.admin)
                    .await
                    .unwrap();
            assert_eq!(persisted, 0);
        })
        .await;
    }

    #[tokio::test]
    async fn memory_overview_handles_workbench_archive_delete_segments_and_request_expiry_timer() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = test_job(db.wid).await;
            let owner = test_owner(db.wid).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
            )
            .await;
            let cipher = Arc::new(WorkspaceCipher::from_root(&[13; 32], None).unwrap());
            let hub = Hub::new(store.clone(), job.clone(), cipher, Arc::new(DummyExt)).unwrap();
            let sync = test_sync(&hub);
            let app = sync_router(store.clone(), owner, sync.clone());
            hub.bind_sync(&sync);
            let mut wake_rx = hub.0.overview.sse_wake.subscribe();
            let mut ws_rx = hub.0.events.subscribe();

            let s1 = Uuid::new_v4();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
                     VALUES(app.current_wid(),'dev1','personal','local-owner','d1','macos','1','bound','[]',1,1,'{s1}');"
                ),
            )
            .await;
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.cli_link("dev1", s1).await.unwrap();
            tx.cli_directory(
                "dev1",
                &json!({"full":true,"seq":1,"upserts":[
                    {"engine":"pi","nativeId":"s1","cwd":"/a","configDir":"","state":"running","title":"s1","lastActivityAt":1},
                    {"engine":"pi","nativeId":"s2","cwd":"/a","configDir":"","state":"running","title":"s2","lastActivityAt":1}
                ],"removes":[]}),
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
            insert_link(&hub, "dev1", s1, true, HashMap::new());

            // Cold boot initializes both running sessions.
            hub.sync_overview_tick(&job, true).await.unwrap();
            assert_eq!(
                fetch_state(&app).await["cliAgents"],
                json!({"running":2,"waiting":0,"paused":false,"needsYou":0})
            );
            let _ = drain_summaries(&mut ws_rx);

            // Archiving workbench for s1 excludes it on workbench invalidation.
            db.seed(
                &store,
                &job,
                &fence,
                "INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,cwd,archived,created_at,updated_at)
                 VALUES(app.current_wid(),'wb1','dev1:pi:s1','dev1','pi','/a',1,1,1)",
            )
            .await;
            hub.overview_mark_workbench_dirty();
            hub.sync_overview_best_effort(&job).await;
            assert_eq!(
                fetch_state(&app).await["cliAgents"],
                json!({"running":1,"waiting":0,"paused":false,"needsYou":0})
            );

            // Add a short-lived pending request on running session `s2` (expires in ~250ms):
            // `s2` flips running -> waiting immediately, then expires back to running via the timer!
            let expires_at = now_ms() + 250;
            hub.overview_add_cli_request("dev1:pi:s2", "req-exp", expires_at)
                .await;
            hub.sync_overview_tick(&job, false).await.unwrap();
            let _ = drain_summaries(&mut ws_rx);
            let waiting_state = fetch_state(&app).await;
            assert_eq!(
                waiting_state["cliAgents"],
                json!({"running":0,"waiting":1,"paused":false,"needsYou":0})
            );
            let rev_waiting = waiting_state["sync"]["revision"].as_i64().unwrap();
            let _ = wake_rx.borrow_and_update();

            tokio::time::timeout(Duration::from_millis(1500), wake_rx.changed())
                .await
                .expect("request expiry timer must wake SSE")
                .unwrap();

            let expired_state = fetch_state(&app).await;
            assert_eq!(
                expired_state["cliAgents"],
                json!({"running":1,"waiting":0,"paused":false,"needsYou":0})
            );
            assert!(expired_state["sync"]["revision"].as_i64().unwrap() > rev_waiting);
            assert!(
                drain_summaries(&mut ws_rx)
                    .last()
                    .is_some_and(|v| v["running"] == 1 && v["waiting"] == 0)
            );

            // Deleting `s2` removes it from memory cleanly.
            hub.overview_on_deleted_keys(&["dev1:pi:s2".to_owned()]);
            db.seed(
                &store,
                &job,
                &fence,
                "DELETE FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key='dev1:pi:s2'",
            )
            .await;
            hub.sync_overview_best_effort(&job).await;
            assert_eq!(
                fetch_state(&app).await["cliAgents"],
                json!({"running":0,"waiting":0,"paused":false,"needsYou":0})
            );
        })
        .await;
    }

    #[tokio::test]
    async fn handoff_cli_reply_with_ref_invalidates_workbench_overview_without_double_count() {
        use core_domain::domains::devices::Cli;

        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = test_job(db.wid).await;
            let owner = test_owner(db.wid).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
            )
            .await;
            let cipher = Arc::new(WorkspaceCipher::from_root(&[17; 32], None).unwrap());
            let hub = Hub::new(
                store.clone(),
                job.clone(),
                cipher.clone(),
                Arc::new(DummyExt),
            )
            .unwrap();
            let sync = test_sync(&hub);
            let app = sync_router(store.clone(), owner, sync.clone());
            hub.bind_sync(&sync);
            let (tx_frames, mut rx_frames) = mpsc::channel(16);
            hub.0.test_frames.set(tx_frames).unwrap();
            let mut ws_rx = hub.0.events.subscribe();

            let s1 = Uuid::new_v4();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
                     VALUES(app.current_wid(),'dev1','personal','local-owner','d1','macos','1','bound','[]',1,1,'{s1}');"
                ),
            )
            .await;

            let cap = json!({
                "version": 1,
                "engines": ["pi"],
                "terminal": {"name": "herdr-core", "version": "1", "ready": true}
            });
            Cli::online(&hub, "dev1", s1, Some(&cap), None);
            tokio::time::timeout(Duration::from_secs(5), rx_frames.recv())
                .await
                .expect("cli.unknown frame after online")
                .unwrap();

            Cli::message(
                &hub,
                "dev1",
                s1,
                Some(json!({
                    "type": "cli.sessions",
                    "full": true,
                    "seq": 1,
                    "upserts": [
                        {"engine":"pi","nativeId":"old","cwd":"/a","configDir":"","state":"running","title":"old","lastActivityAt":1},
                        {"engine":"pi","nativeId":"new","cwd":"/a","configDir":"","state":"running","title":"new","lastActivityAt":2}
                    ],
                    "removes": []
                })),
                None,
            )
            .unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let frame = ws_rx.recv().await.unwrap();
                    if frame["type"] == "list.delta"
                        && frame["upserts"]
                            .as_array()
                            .is_some_and(|rows| rows.len() == 2)
                    {
                        break;
                    }
                }
            })
            .await
            .expect("directory list.delta");

            hub.sync_overview_tick(&job, true).await.unwrap();
            let before = fetch_state(&app).await;
            assert_eq!(
                before["cliAgents"],
                json!({"running":2,"waiting":0,"paused":false,"needsYou":0})
            );
            let rev_before = before["sync"]["revision"].as_i64().unwrap();
            let _ = drain_summaries(&mut ws_rx);

            // Reserve a handoff `start` op and bind a workbench with pending handoff.
            let mut tx = store.write(&job, &fence).await.unwrap();
            let args = json!({"engine":"pi","cwd":"/a","accountId":"acc2"});
            let req = Operation {
                source: "handoff:wb1:g1:1",
                device: "dev1",
                actor: "workbench",
                op: "start",
                args: &args,
                socket: s1,
                via: None,
                timeout: 30_000,
            };
            let Reservation::New(op_id) = tx.cli_reserve(&req, &cipher).await.unwrap() else {
                panic!("expected new start op reservation");
            };
            tx.commit().await.unwrap();

            let pending = cipher
                .encrypt_json(&json!({
                    "handoffGen": "g1",
                    "sourceSessionKey": "dev1:pi:old",
                    "sourceAccountId": "acc1",
                    "targetAccountId": "acc2",
                    "targetAccountName": "Acc2",
                    "cwd": "/a",
                    "engine": "pi",
                    "startOpId": op_id,
                    "launchVersion": 1,
                    "startedLaunchVersion": 1
                }))
                .unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,cwd,archived,created_at,updated_at,pending_handoff_json)
                     VALUES(app.current_wid(),'wb1','dev1:pi:old','dev1','pi','/a',0,1,1,'{pending}')"
                ),
            )
            .await;

            // Real device `cli.reply` carries `result.ref`, never `result.key`.
            Cli::message(
                &hub,
                "dev1",
                s1,
                Some(json!({
                    "type": "cli.reply",
                    "opId": op_id,
                    "ok": true,
                    "result": {"ref": "pi:new"}
                })),
                None,
            )
            .unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let frame = ws_rx.recv().await.unwrap();
                    if frame["type"] == "settled" && frame["opId"] == op_id {
                        break;
                    }
                }
            })
            .await
            .expect("settled event after handoff cli.reply");

            let after = fetch_state(&app).await;
            assert_eq!(
                after["cliAgents"],
                json!({"running":1,"waiting":0,"paused":false,"needsYou":0}),
                "superseded old segment must be excluded immediately without double-counting"
            );
            assert!(after["sync"]["revision"].as_i64().unwrap() > rev_before);

            hub.sync_overview_tick(&job, false).await.unwrap();
            assert!(
                drain_summaries(&mut ws_rx)
                    .last()
                    .is_some_and(|v| v["running"] == 1 && v["waiting"] == 0)
            );
            Cli::offline(&hub, "dev1", s1);
        })
        .await;
    }

    #[tokio::test]
    async fn answer_triage_clears_overview_cache_when_wait_op_cancels() {
        use tokio_util::sync::CancellationToken;

        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = test_job(db.wid).await;
            let owner = test_owner(db.wid).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
            )
            .await;
            let cipher = Arc::new(WorkspaceCipher::from_root(&[19; 32], None).unwrap());
            let hub = Hub::new(
                store.clone(),
                job.clone(),
                cipher.clone(),
                Arc::new(DummyExt),
            )
            .unwrap();
            let sync = test_sync(&hub);
            let app = sync_router(store.clone(), owner, sync.clone());
            hub.bind_sync(&sync);
            let (tx_frames, mut rx_frames) = mpsc::channel(4);
            hub.0.test_frames.set(tx_frames).unwrap();

            let s1 = Uuid::new_v4();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
                     VALUES(app.current_wid(),'dev1','personal','local-owner','d1','macos','1','bound','[]',1,1,'{s1}');"
                ),
            )
            .await;
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.cli_link("dev1", s1).await.unwrap();
            tx.cli_directory(
                "dev1",
                &json!({"full":true,"seq":1,"upserts":[
                    {"engine":"pi","nativeId":"i1","cwd":"/a","configDir":"","state":"idle","title":"i1","lastActivityAt":1}
                ],"removes":[]}),
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();

            let summary = cipher.encrypt_json(&json!({"summary":"decide"})).unwrap();
            let extra = cipher
                .encrypt_json(&json!({"questions":[{"question":"Continue?"}]}))
                .unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.cli_agent_supervision_actions(wid,id,session_key,turn,ended_at,kind,attempt,due_at,status,reason,created_at)
                     VALUES(app.current_wid(),'q-triage','dev1:pi:i1',1,1,'wakeup',1,1,'skipped','triage:card',1);
                     INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,options_json,status,created_at,expires_at)
                     VALUES(app.current_wid(),'q-triage','dev1:pi:i1','question','nexbot:triage','{summary}','{extra}','pending',1,{})",
                    now_ms() + 600_000
                ),
            )
            .await;

            insert_link(&hub, "dev1", s1, true, HashMap::new());
            hub.sync_overview_tick(&job, true).await.unwrap();
            let before = fetch_state(&app).await;
            assert_eq!(
                before["cliAgents"],
                json!({"running":0,"waiting":1,"paused":false,"needsYou":1})
            );
            let rev_before = before["sync"]["revision"].as_i64().unwrap();
            let mut ws_rx = hub.0.events.subscribe();

            let cancel = CancellationToken::new();
            let req_call = Call {
                cancel: cancel.clone(),
                deadline: Instant::now() + Duration::from_secs(5),
            };
            let body = json!({"id":"q-triage","decision":"allow","answers":{"Continue?":"yes"}});
            let answer_fut = hub.answer_triage(&job, &body, &req_call);
            let cancel_during_wait = async {
                let (_, socket, frame) = rx_frames.recv().await.unwrap();
                assert_eq!(socket, s1);
                assert_eq!(frame["op"], "send");
                let mut saw_resolved = false;
                let mut saw_summary = false;
                while !(saw_resolved && saw_summary) {
                    let event = ws_rx.recv().await.unwrap();
                    if event["type"] == "request.resolved" && event["id"] == "q-triage" {
                        saw_resolved = true;
                    } else if event["type"] == "summary" && event["waiting"] == 0 {
                        saw_summary = true;
                    }
                }
                cancel.cancel();
            };

            let (result, _) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(answer_fut, cancel_during_wait)
            })
            .await
            .unwrap();
            assert_eq!(result, Err(CoreError::UnknownEffect));

            let after = fetch_state(&app).await;
            assert_eq!(
                after["cliAgents"],
                json!({"running":0,"waiting":0,"paused":false,"needsYou":0}),
                "answered triage card must be evicted even when wait_op is cancelled"
            );
            assert!(after["sync"]["revision"].as_i64().unwrap() > rev_before);
        })
        .await;
    }

    #[tokio::test]
    async fn reconcile_vault_cli_clears_stale_asked_vault_loaded_before_first_sync() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = test_job(db.wid).await;
            let owner = test_owner(db.wid).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
            )
            .await;
            let cipher = Arc::new(WorkspaceCipher::from_root(&[23; 32], None).unwrap());
            let hub = Hub::new(store.clone(), job.clone(), cipher, Arc::new(DummyExt)).unwrap();
            let sync = test_sync(&hub);
            let app = sync_router(store.clone(), owner, sync.clone());
            hub.bind_sync(&sync);
            let mut ws_rx = hub.0.events.subscribe();

            let s1 = Uuid::new_v4();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
                     VALUES(app.current_wid(),'dev1','personal','local-owner','d1','macos','1','bound','[]',1,1,'{s1}');"
                ),
            )
            .await;
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.cli_link("dev1", s1).await.unwrap();
            tx.cli_directory(
                "dev1",
                &json!({"full":true,"seq":1,"upserts":[
                    {"engine":"pi","nativeId":"i1","cwd":"/a","configDir":"","state":"idle","title":"i1","lastActivityAt":1}
                ],"removes":[]}),
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();

            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.vault_requests(wid,id,kind,scene,form_json,requester,cli_request_id,status,created_at,expires_at)
                     VALUES(app.current_wid(),'vr-stale-1','fill','API Key','{{\"fields\":[{{\"key\":\"token\",\"label\":\"Token\",\"secret\":true}}]}}'::jsonb,'cli:dev1:pi:i1','vault-req-1','pending',1,{})",
                    now_ms() + 3_600_000
                ),
            )
            .await;

            insert_link(&hub, "dev1", s1, true, HashMap::new());
            // Warm OverviewCache BEFORE `reconcile_vault_cli` has ever observed `vr-stale-1`.
            hub.sync_overview_tick(&job, true).await.unwrap();
            let before = fetch_state(&app).await;
            assert_eq!(
                before["cliAgents"],
                json!({"running":0,"waiting":1,"paused":false,"needsYou":1})
            );
            let rev_before = before["sync"]["revision"].as_i64().unwrap();
            let _ = drain_summaries(&mut ws_rx);

            // External edit/supersede invalidates the vault request before first reconcile.
            db.seed(
                &store,
                &job,
                &fence,
                "UPDATE app.vault_requests SET status='superseded' WHERE wid=app.current_wid() AND id='vr-stale-1'",
            )
            .await;

            hub.sync_vault_cli_requests().await.unwrap();
            let after = fetch_state(&app).await;
            assert_eq!(
                after["cliAgents"],
                json!({"running":0,"waiting":0,"paused":false,"needsYou":0}),
                "reconcile_vault_cli must clear stale asked_vault even when VaultCliSync.pending was empty"
            );
            assert!(after["sync"]["revision"].as_i64().unwrap() > rev_before);
            assert!(
                drain_summaries(&mut ws_rx)
                    .last()
                    .is_some_and(|v| v["waiting"] == 0)
            );

            // Second sync when already clean emits no redundant WS summary.
            hub.sync_vault_cli_requests().await.unwrap();
            assert!(drain_summaries(&mut ws_rx).is_empty());
        })
        .await;
    }
}
