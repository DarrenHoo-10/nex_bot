//! Workspace-scoped hub. D04 owns sockets, D25 owns CLI generations and receipts.
mod answer;
mod attention;
mod auto_context;
mod environment;
mod review;
pub use environment::Environment;
mod files;
mod http;
mod media;
pub use files::{Files, Resources};
mod forward;
mod launch;
// Construct a fresh future on each attempt, allowing the inbound frame
// and the per-socket round to be borrowed mutably until that attempt ends.
macro_rules! retry_busy {
    ($work:expr) => {{
        let mut delays = [10, 40, 160].into_iter();
        loop {
            match (($work).await, delays.next()) {
                (Err(CoreError::Busy), Some(ms)) => {
                    tokio::time::sleep(Duration::from_millis(ms)).await
                }
                (result, _) => break result,
            }
        }
    }};
}
mod lifecycle;
mod link;
mod message;
mod nex;
mod overview;
mod pi_time;
mod queries;
mod recovery;
mod segments;
mod steering;
mod stream;
mod summary;
mod switch;
mod tasks;
mod team_adapter;
mod team_binding;
mod team_results;
mod teams;
pub use core_store::domains::cli_sessions::TeamReceipts;
pub use teams::TeamHooks;
mod terminal;
mod timeline;
mod worker_history;
use super::devices::Gateway;
use crate::http::jobs;
use axum::extract::ws::Message;
use core_domain::{
    CoreError, Result,
    access::{Principal, WorkspaceContext},
    domains::{
        cli_sessions::*,
        sync_push::{Pending, now_ms},
    },
    legacy_crypto::WorkspaceCipher,
    ports::Call,
};
use core_store::{
    Store, WriteTx,
    domains::cli_sessions::*,
    postgres::{PgStore, PgWrite},
};
use core_wire::public::CliErrorCode;
pub use http::ROUTES;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Duration,
};
pub use tasks::Assistance;
use tokio::{
    sync::{broadcast, mpsc, watch},
    time::Instant,
};
use uuid::Uuid;

pub trait Extensions: Send + Sync {
    /// D09 can reserve a permission request for the owner's reviewer before
    /// D23 takes it. A true result also covers a mandatory manual decision.
    fn review_permission<'a>(
        &'a self,
        _tx: &'a mut PgWrite,
        _key: &'a str,
        _id: &'a str,
    ) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    /// D04 must persist its wake intent against this source before touching the
    /// host. The hub only waits for the new, reconciled CLI generation.
    fn wake<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        source: &'a str,
        device: &'a str,
        call: &'a Call,
    ) -> Pending<'a, ()>;
    /// Stage team recovery in the same transaction as the dedup checkpoint.
    /// Implementations may enqueue work, but must not call the device here.
    fn turn<'a>(
        &'a self,
        _tx: &'a mut PgWrite,
        _key: &'a str,
        _event: &'a Value,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    /// Verify that the workers are exclusively owned by these lead segments.
    /// On deletion D23 must fence new assignments until lifecycle() settles.
    fn workers<'a>(
        &'a self,
        _tx: &'a mut PgWrite,
        _lead: &'a [String],
        _delete: bool,
    ) -> Pending<'a, Vec<String>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn lifecycle<'a>(
        &'a self,
        _tx: &'a mut PgWrite,
        _action: &'a str,
        _result: &'a Value,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    /// Cross-domain DCP calls. Implementations authorize the live device, ref,
    /// command and request id before invoking D23, D16, D10, D27 or D26.
    fn handle<'a>(
        &'a self,
        device: &'a str,
        socket: Uuid,
        frame: Value,
    ) -> Pending<'a, ExtensionReply>;
    /// D04 must pin this to socket and acknowledge sink.send, not merely
    /// mpsc admission. A dropped writer or a replaced socket is an error.
    fn write_result<'a>(&'a self, device: &'a str, socket: Uuid, frame: Value) -> Pending<'a, ()>;
}
#[derive(Default)]
struct VaultCliSync {
    /// cli_request_id -> (session_key, vault_request_id)
    pending: HashMap<String, (String, String)>,
    /// Bounded recently-resolved cli_request_ids to deduplicate immediate HTTP
    /// notifications and async `vault.cli` job wakeups.
    resolved: std::collections::VecDeque<String>,
}
impl VaultCliSync {
    fn was_resolved(&self, id: &str) -> bool {
        self.resolved.iter().any(|existing| existing == id)
    }
    fn mark_resolved(&mut self, id: &str) {
        if self.was_resolved(id) {
            return;
        }
        if self.resolved.len() >= 256 {
            self.resolved.pop_front();
        }
        self.resolved.push_back(id.to_owned());
    }
}
#[derive(Default)]
struct MobileRootsCache {
    /// Last known DB `cli_mobile_roots` eligibility per session key.
    known: HashMap<String, bool>,
    /// Keys emitted without `mobileNotify` after lookup failure, pending backfill.
    pending_backfill: std::collections::HashSet<String>,
    backfill_scheduled: bool,
    backfill_backoff_secs: u64,
    backfill_abort: Option<tokio::task::AbortHandle>,
}
impl Drop for MobileRootsCache {
    fn drop(&mut self) {
        if let Some(handle) = self.backfill_abort.take() {
            handle.abort();
        }
    }
}
#[derive(Clone)]
pub struct Hub(Arc<Inner>);
struct Inner {
    #[cfg(test)]
    test_frames: OnceLock<mpsc::Sender<(String, Uuid, Value)>>,
    #[cfg(test)]
    lose_approval_ack: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    fail_overview_rebuild: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    fail_mobile_roots: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    mobile_roots_backfill_unit_ms: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    test_auto_context: OnceLock<auto_context::TestAutoContextFn>,
    auto_context: Mutex<auto_context::State>,
    enrichment_cache: Mutex<HashMap<(Uuid, String), CachedEnrichmentCatalog>>,
    attention: attention::AttentionState,
    mobile_roots: Mutex<MobileRootsCache>,
    overview: overview::OverviewState,
    sync: OnceLock<Weak<crate::domains::sync_push::Sync>>,
    vault: OnceLock<Arc<core_domain::domains::vault::VaultKey>>,
    cards: nex::Cards,
    vault_cli: tokio::sync::Mutex<VaultCliSync>,
    nex_scope: nex::Scope,
    boot_ms: i64,
    queue_recovered: OnceLock<()>,
    dropped_frames: std::sync::atomic::AtomicU64,
    segment_ids: Mutex<segments::ShortIds>,
    queries: Mutex<queries::PendingReads>,
    queue_notices: Mutex<HashMap<String, (Instant, u8)>>,
    teams: OnceLock<Arc<dyn TeamHooks>>,
    assistance: OnceLock<Arc<dyn Assistance>>,
    drafts: Mutex<HashMap<String, i64>>,
    files: OnceLock<Files>,
    store: PgStore,
    terms: Mutex<terminal::Terminals>,
    streams: Mutex<stream::Streams>,
    job: WorkspaceContext,
    gateway: OnceLock<Weak<Gateway>>,
    cipher: Arc<WorkspaceCipher>,
    links: Mutex<HashMap<String, Link>>,
    events: broadcast::Sender<Arc<Value>>,
    receipts: watch::Sender<u64>,
    ext: Arc<dyn Extensions>,
}
#[allow(dead_code)]
#[derive(Clone)]
pub(crate) struct LiveLink {
    pub socket: Uuid,
    pub ready: bool,
    pub installed: bool,
    pub cap: CliAgentsCapability,
}
#[derive(Clone, Default)]
pub(super) struct DeviceMeta {
    pub(super) name: String,
    pub(super) platform: String,
    pub(super) accounts: Vec<Value>,
    pub(super) catalogs: HashMap<String, Value>,
    pub(super) account_catalogs: HashMap<String, Value>,
    // Device-provided launch proofs are private to D23, never list.delta.
    team_bindings: HashMap<String, String>,
}
#[derive(Clone)]
struct Link {
    socket: Uuid,
    round: Option<Uuid>,
    installed: bool,
    ready: bool,
    cap: CliAgentsCapability,
    meta: DeviceMeta,
    tx: mpsc::Sender<Value>,
    sessions: HashMap<String, Value>,
    generations: HashMap<String, Uuid>,
    review_generations: HashMap<String, Uuid>,
    // Committed CLI end events only. Directory frames cannot assign a turn.
    turns: HashMap<String, i64>,
}
/// Short-lived per-(workspace, owner) cache for visible matters and project context
/// so rapid `list.delta` pushes do not repeatedly scan all matter pages and up to 5000 repo roots.
const ENRICHMENT_CACHE_TTL: Duration = Duration::from_secs(30);
const ENRICHMENT_CACHE_MAX_ENTRIES: usize = 16;

#[derive(Clone)]
struct CachedEnrichmentCatalog {
    fetched_at: Instant,
    matter_index: Arc<HashMap<String, Vec<summary::SessionMatter>>>,
    project_resolver: Arc<summary::SessionProjectResolver>,
}

struct SessionListEnrichment {
    batch_len: usize,
    digests: Vec<(String, String)>,
    allowed_keys: Vec<String>,
    matter_index: Arc<HashMap<String, Vec<summary::SessionMatter>>>,
    project_resolver: Arc<summary::SessionProjectResolver>,
}
fn err(code: CliErrorCode) -> CoreError {
    CoreError::Cli {
        code,
        message: "".into(),
    }
}
fn string<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.is_empty())
        .ok_or(CoreError::Invalid)
}
fn split(key: &str) -> Result<(&str, &str)> {
    session_key(key).ok_or(CoreError::Invalid)
}
fn timeout_ms(op: &str) -> i64 {
    match op {
        "send" | "steer" => 70000,
        "compact" | "harness_install" | "harness_upgrade" => 300000,
        "history_image" | "attach" => 60000,
        "dirs" | "branches" => 8000,
        "start" | "continue" | "models" | "file" | "account_probe" | "account_shell_import" => {
            30000
        }
        "watch" | "unwatch" => 5000,
        "read" | "skills" | "stop_session" => 15000,
        "dispatch_checks" | "git" | "archive" | "delete" | "probe" | "account_upsert"
        | "account_shell_scan" | "auth_start" | "auth_submit" | "harness_status" => 20000,
        _ => 10000,
    }
}
impl Hub {
    pub fn new(
        store: PgStore,
        job: WorkspaceContext,
        cipher: Arc<WorkspaceCipher>,
        ext: Arc<dyn Extensions>,
    ) -> Result<Self> {
        if !matches!(job.principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        Ok(Self(Arc::new(Inner {
            #[cfg(test)]
            test_frames: OnceLock::new(),
            #[cfg(test)]
            lose_approval_ack: Default::default(),
            #[cfg(test)]
            fail_overview_rebuild: Default::default(),
            #[cfg(test)]
            fail_mobile_roots: Default::default(),
            #[cfg(test)]
            mobile_roots_backfill_unit_ms: Default::default(),
            #[cfg(test)]
            test_auto_context: OnceLock::new(),
            auto_context: Mutex::default(),
            enrichment_cache: Mutex::default(),
            attention: Default::default(),
            mobile_roots: Mutex::default(),
            overview: Default::default(),
            sync: OnceLock::new(),
            vault: OnceLock::new(),
            cards: Mutex::default(),
            vault_cli: tokio::sync::Mutex::default(),
            nex_scope: OnceLock::new(),
            boot_ms: now_ms(),
            queue_recovered: OnceLock::new(),
            dropped_frames: Default::default(),
            segment_ids: Mutex::default(),
            queries: Mutex::default(),
            queue_notices: Mutex::default(),
            teams: OnceLock::new(),
            assistance: OnceLock::new(),
            drafts: Mutex::default(),
            files: OnceLock::new(),
            store,
            terms: Mutex::default(),
            streams: Mutex::default(),
            job,
            cipher,
            ext,
            gateway: OnceLock::new(),
            links: Mutex::default(),
            events: broadcast::channel(128).0,
            receipts: watch::channel(0).0,
        })))
    }
    pub fn bind(&self, g: &Arc<Gateway>) -> Result<()> {
        self.0
            .gateway
            .set(Arc::downgrade(g))
            .map_err(|_| CoreError::Conflict)
    }
    pub fn bind_vault(&self, vault: Arc<core_domain::domains::vault::VaultKey>) {
        let _ = self.0.vault.set(vault);
    }
    pub(super) fn bind_vault_from_state(&self, state: &crate::http::AppState) {
        if self.0.vault.get().is_none()
            && let Ok(vault) = state.service::<core_domain::domains::vault::VaultKey>()
        {
            self.bind_vault(vault);
        }
    }
    pub(super) async fn vault_masks<M: Send>(
        &self,
        tx: &mut core_store::postgres::PgTx<M>,
    ) -> Result<core_domain::domains::vault::Masks> {
        match self.0.vault.get() {
            Some(key) => tx.vault_masks(key).await,
            None => Ok(core_domain::domains::vault::Masks::default()),
        }
    }
    pub(super) async fn requests_for_client<M: Send>(
        &self,
        tx: &mut core_store::postgres::PgTx<M>,
        key: Option<&str>,
    ) -> Result<Vec<Value>> {
        let masks = self.vault_masks(tx).await?;
        tx.cli_requests_with_masks(key, &self.0.cipher, &masks)
            .await
    }
    /// The broker authorizes one key before and after this read. Do not
    /// forward caller-supplied views, segment selectors or alternate keys.
    #[cfg(any(feature = "local-compose", feature = "account-canary"))]
    pub(crate) async fn bot_items(
        &self,
        key: &str,
        before: Option<&str>,
        call: &Call,
    ) -> Result<Value> {
        let mut query = json!({"key":key});
        if let Some(before) = before {
            query["before"] = json!(before);
        }
        self.native_items(&self.0.job, query, call).await
    }

    #[allow(dead_code)]
    pub(crate) fn live_link(&self, device: &str) -> Result<Option<LiveLink>> {
        Ok(self.links()?.get(device).map(|l| LiveLink {
            socket: l.socket,
            ready: l.ready,
            installed: l.installed,
            cap: l.cap.clone(),
        }))
    }
    #[allow(dead_code)]
    pub(crate) fn subscribe_receipts(&self) -> watch::Receiver<u64> {
        self.0.receipts.subscribe()
    }
    #[allow(dead_code)]
    pub(crate) fn notify_receipts(&self) {
        self.0.receipts.send_modify(|n| *n = n.wrapping_add(1));
    }
    #[allow(dead_code)]
    pub(crate) fn link_current(&self, device: &str, socket: Uuid) -> bool {
        self.current(device, socket)
    }
    #[allow(dead_code)]
    pub(crate) fn validate_launch(
        ctx: &WorkspaceContext,
        cap: &CliAgentsCapability,
        op: &str,
        args: &Value,
    ) -> Result<()> {
        launch::validate(ctx, cap, op, args)
    }
    #[allow(dead_code)]
    pub(crate) fn native_answer_args(card: &Value, b: &Value) -> Result<Value> {
        answer::native_answer(card, b).map(|(args, _)| args)
    }
    #[cfg(all(test, feature = "local-compose"))]
    pub(crate) fn install_test_link(
        &self,
        device: &str,
        socket: Uuid,
        ready: bool,
        cap: CliAgentsCapability,
        sessions: HashMap<String, Value>,
        turns: HashMap<String, i64>,
    ) {
        let (tx, _rx) = mpsc::channel(16);
        let generations: HashMap<String, Uuid> = sessions
            .keys()
            .map(|k| (k.clone(), Uuid::new_v4()))
            .collect();
        self.links().unwrap().insert(
            device.to_owned(),
            Link {
                socket,
                round: Some(Uuid::new_v4()),
                installed: true,
                ready,
                cap,
                meta: DeviceMeta::default(),
                tx,
                sessions,
                review_generations: generations.clone(),
                generations,
                turns,
            },
        );
    }
    fn gateway(&self) -> Result<Arc<Gateway>> {
        self.0
            .gateway
            .get()
            .and_then(Weak::upgrade)
            .ok_or(CoreError::MissingService)
    }
    fn check(&self, ctx: &WorkspaceContext) -> Result<()> {
        if ctx.wid() != self.0.job.wid() || ctx.cut_epoch() != self.0.job.cut_epoch() {
            return Err(CoreError::Forbidden);
        }
        match ctx.principal() {
            Principal::User(u) if u == &self.gateway()?.owner.user && ctx.session().is_some() => {
                Ok(())
            }
            Principal::Job(_) => Ok(()),
            _ => Err(CoreError::Forbidden),
        }
    }
    #[cfg(feature = "site")]
    pub(crate) fn managed_workload(
        &self,
        ctx: &WorkspaceContext,
        device: &str,
        socket: Option<Uuid>,
    ) -> Result<(usize, Value)> {
        self.check(ctx)?;
        let links = self.links()?;
        let Some(link) = links
            .get(device)
            .filter(|l| l.ready && Some(l.socket) == socket)
        else {
            return Ok((0, json!([])));
        };
        let active = link
            .sessions
            .values()
            .filter(|v| {
                v["archived"] != true
                    && v["hidden"] != true
                    && matches!(v["state"].as_str(), Some("running" | "waiting"))
            })
            .count();
        Ok((active, json!(link.cap.engines)))
    }
    fn links(&self) -> Result<std::sync::MutexGuard<'_, HashMap<String, Link>>> {
        self.0.links.lock().map_err(|_| CoreError::Internal)
    }
    fn current(&self, d: &str, socket: Uuid) -> bool {
        self.links()
            .is_ok_and(|l| l.get(d).is_some_and(|s| s.socket == socket))
    }
    fn emit(&self, v: Value) {
        let _ = self.0.events.send(Arc::new(v));
    }
    pub(crate) async fn sync_vault_cli_requests(&self) -> Result<()> {
        self.reconcile_vault_cli(None).await
    }
    pub(crate) async fn notify_vault_cli_resolved(
        &self,
        key: &str,
        cli_request_id: &str,
        by: &'static str,
    ) -> Result<()> {
        self.reconcile_vault_cli(Some((key, cli_request_id, by)))
            .await
    }
    async fn reconcile_vault_cli(
        &self,
        resolved_hint: Option<(&str, &str, &'static str)>,
    ) -> Result<()> {
        let mut state = self.0.vault_cli.lock().await;
        let mut tx = self.0.store.read(&self.0.job).await?;
        let current = tx.cli_vault_pending().await?;
        let mut current_map = HashMap::with_capacity(current.len());
        for (cli_id, key, rid) in current {
            current_map.insert(cli_id, (key, rid));
        }
        let mut dirty_keys = std::collections::BTreeSet::<String>::new();
        let mut resolved_events: Vec<(String, String, &'static str)> = Vec::new();
        let hint_resolved = resolved_hint.and_then(|(hint_key, hint_cli_id, hint_by)| {
            (!current_map.contains_key(hint_cli_id) && !state.was_resolved(hint_cli_id))
                .then_some((hint_key.to_owned(), hint_cli_id.to_owned(), hint_by))
        });
        if let Some((key, id, by)) = hint_resolved {
            dirty_keys.insert(key.clone());
            resolved_events.push((key, id, by));
        }
        for (cli_id, (key, rid)) in &state.pending {
            if current_map.contains_key(cli_id) {
                continue;
            }
            if resolved_events.iter().any(|(_, id, _)| id == cli_id) {
                continue;
            }
            let by = match tx.vault_request_status(rid).await?.as_deref() {
                Some("provided" | "dismissed" | "revealed") => Some("nexbot"),
                Some("expired" | "pending") => Some("timeout"),
                Some("superseded") => None,
                _ => Some("gone"),
            };
            if let Some(by) = by
                && !state.was_resolved(cli_id)
            {
                resolved_events.push((key.clone(), cli_id.clone(), by));
            }
            dirty_keys.insert(key.clone());
        }
        for (cli_id, (key, _)) in &current_map {
            if !state.pending.contains_key(cli_id) {
                dirty_keys.insert(key.clone());
            }
        }
        if dirty_keys.is_empty() && resolved_events.is_empty() {
            let sync_overview = self.overview_vault_differs(&current_map);
            state.pending = current_map;
            drop(tx);
            if sync_overview {
                self.sync_vault_overview_on_change().await;
            }
            return Ok(());
        }
        let mut key_requests = Vec::with_capacity(dirty_keys.len());
        for key in &dirty_keys {
            let rows = self.requests_for_client(&mut tx, Some(key)).await?;
            key_requests.push((key.clone(), rows));
        }
        drop(tx);
        state.pending = current_map;
        for (_, id, _) in &resolved_events {
            state.mark_resolved(id);
        }
        for (key, id, by) in resolved_events {
            self.emit(json!({"type":"request.resolved","key":key,"id":id,"by":by}));
        }
        for (key, requests) in key_requests {
            self.emit(json!({"type":"requests","key":key,"requests":requests}));
        }
        self.publish_vault_overview_summary().await;
        Ok(())
    }
    fn frame(&self, d: &str, socket: Uuid, v: Value) -> Result<()> {
        #[cfg(test)]
        if let Some(tx) = self.0.test_frames.get() {
            return tx
                .try_send((d.to_owned(), socket, v))
                .map_err(|_| CoreError::Busy);
        }
        self.gateway()?
            .cli_send(d, socket, Message::Text(v.to_string().into()))
            .map_err(|e| {
                if e == CoreError::Forbidden {
                    CoreError::Busy
                } else {
                    e
                }
            })
    }
    fn call(&self) -> Call {
        Call {
            cancel: self.0.store.revoked(),
            deadline: Instant::now() + Duration::from_secs(30),
        }
    }
    async fn write(&self, ctx: &WorkspaceContext, call: &Call) -> Result<PgWrite> {
        self.check(ctx)?;
        let fence = ctx.claim(&self.0.store, call).await?;
        self.0.store.write(ctx, &fence).await
    }
    fn cached_enrichment_catalog(
        &self,
        wid: Uuid,
        owner: &str,
        now: Instant,
    ) -> Option<(
        Arc<HashMap<String, Vec<summary::SessionMatter>>>,
        Arc<summary::SessionProjectResolver>,
    )> {
        let cache = self.0.enrichment_cache.lock().ok()?;
        let entry = cache.get(&(wid, owner.to_owned()))?;
        (now.saturating_duration_since(entry.fetched_at) < ENRICHMENT_CACHE_TTL).then(|| {
            (
                Arc::clone(&entry.matter_index),
                Arc::clone(&entry.project_resolver),
            )
        })
    }
    fn store_enrichment_catalog(
        &self,
        wid: Uuid,
        owner: String,
        fetched_at: Instant,
        matter_index: Arc<HashMap<String, Vec<summary::SessionMatter>>>,
        project_resolver: Arc<summary::SessionProjectResolver>,
    ) {
        if let Ok(mut cache) = self.0.enrichment_cache.lock() {
            cache.retain(|_, entry| {
                fetched_at.saturating_duration_since(entry.fetched_at) < ENRICHMENT_CACHE_TTL
            });
            if cache.len() >= ENRICHMENT_CACHE_MAX_ENTRIES
                && !cache.contains_key(&(wid, owner.clone()))
            {
                if let Some(oldest_key) = cache
                    .iter()
                    .min_by_key(|(_, entry)| entry.fetched_at)
                    .map(|(k, _)| k.clone())
                {
                    cache.remove(&oldest_key);
                }
            }
            cache.insert(
                (wid, owner),
                CachedEnrichmentCatalog {
                    fetched_at,
                    matter_index,
                    project_resolver,
                },
            );
        }
    }
    async fn load_session_enrichment(
        &self,
        ctx: &WorkspaceContext,
        read: &mut core_store::postgres::PgRead,
        list: &[Value],
        refresh_catalog: bool,
    ) -> Result<Option<SessionListEnrichment>> {
        let batch_len = list.len().min(summary::LAST_SUMMARY_BATCH_LIMIT);
        let batch_keys: Vec<String> = list[..batch_len]
            .iter()
            .filter_map(|s| s["key"].as_str().map(str::to_owned))
            .collect();
        if batch_keys.is_empty() {
            return Ok(None);
        }
        let owner = match ctx.principal() {
            Principal::User(u) => u.to_owned(),
            _ => self
                .gateway()
                .ok()
                .map(|g| g.owner.user.clone())
                .unwrap_or_else(|| "local-owner".to_owned()),
        };
        let digests = read.cli_latest_turn_digests(&batch_keys).await?;
        let allowed_keys = read
            .cli_allowed_enrichment_keys(&batch_keys)
            .await
            .unwrap_or_default();
        if allowed_keys.is_empty() {
            return Ok(Some(SessionListEnrichment {
                batch_len,
                digests,
                allowed_keys,
                matter_index: Arc::new(HashMap::new()),
                project_resolver: Arc::new(summary::SessionProjectResolver::default()),
            }));
        }
        let now = Instant::now();
        let (matter_index, project_resolver) = if !refresh_catalog
            && let Some(cached) = self.cached_enrichment_catalog(ctx.wid(), &owner, now)
        {
            cached
        } else {
            let matter_res = read.cli_visible_matter_rows(&owner).await;
            let project_res = match &matter_res {
                Ok(_) => read.cli_project_context(&owner).await,
                Err(_) => Ok(CliSessionProjectContext::default()),
            };
            match (matter_res, project_res) {
                (Ok(matters), Ok(project_ctx)) => {
                    let matter_index = Arc::new(summary::index_session_matter_candidates(&matters));
                    let project_resolver =
                        Arc::new(summary::SessionProjectResolver::from_context(&project_ctx));
                    self.store_enrichment_catalog(
                        ctx.wid(),
                        owner,
                        now,
                        Arc::clone(&matter_index),
                        Arc::clone(&project_resolver),
                    );
                    (matter_index, project_resolver)
                }
                (matters, project_ctx) => (
                    Arc::new(summary::index_session_matter_candidates(
                        &matters.unwrap_or_default(),
                    )),
                    Arc::new(summary::SessionProjectResolver::from_context(
                        &project_ctx.unwrap_or_default(),
                    )),
                ),
            }
        };
        Ok(Some(SessionListEnrichment {
            batch_len,
            digests,
            allowed_keys,
            matter_index,
            project_resolver,
        }))
    }
    fn apply_session_enrichment(&self, list: &mut [Value], enrichment: SessionListEnrichment) {
        let mut digests_by_key: HashMap<String, Vec<Value>> = HashMap::new();
        for (session_key, sealed) in enrichment.digests {
            if let Ok(digest) = self.0.cipher.decrypt_json::<Value>(&sealed) {
                digests_by_key.entry(session_key).or_default().push(digest);
            }
        }
        let allowed_set: std::collections::HashSet<String> =
            enrichment.allowed_keys.into_iter().collect();
        let batch_len = list.len().min(enrichment.batch_len);
        let mut candidates: HashMap<String, Vec<summary::SessionMatter>> = HashMap::new();
        for s in &list[..batch_len] {
            if let Some(k) = s["key"].as_str()
                && allowed_set.contains(k)
                && !candidates.contains_key(k)
                && let Some(items) = enrichment.matter_index.get(k)
            {
                candidates.insert(k.to_owned(), items.clone());
            }
        }
        for s in &mut list[..batch_len] {
            let Some(k) = s["key"].as_str().map(str::to_owned) else {
                continue;
            };
            let is_running = s["state"].as_str() == Some("running");
            if let Some(session_digests) = digests_by_key.remove(&k)
                && let Some(text) =
                    summary::summarize_session_turn_digests(&session_digests, is_running)
            {
                s["lastSummary"] = json!(text);
            } else if let Some(obj) = s.as_object_mut() {
                obj.remove("lastSummary");
            }
        }
        summary::apply_session_matters_brief_and_project(
            &mut list[..batch_len],
            &candidates,
            &allowed_set,
            Some(enrichment.project_resolver.as_ref()),
        );
    }
    async fn enrich_session_list(&self, ctx: &WorkspaceContext, list: &mut [Value]) -> Result<()> {
        if list.is_empty() {
            return Ok(());
        }
        let mut read = self.0.store.read(ctx).await?;
        let enrichment = self
            .load_session_enrichment(ctx, &mut read, list, false)
            .await?;
        drop(read);
        if let Some(enrichment) = enrichment {
            self.apply_session_enrichment(list, enrichment);
        }
        Ok(())
    }

    async fn query_mobile_roots_once(
        &self,
        ctx: &WorkspaceContext,
        keys: &[String],
    ) -> Result<std::collections::HashSet<String>> {
        #[cfg(test)]
        if self
            .0
            .fail_mobile_roots
            .try_update(
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
                |n| n.checked_sub(1),
            )
            .is_ok()
        {
            return Err(CoreError::Busy);
        }
        let mut read = self.0.store.read(ctx).await?;
        read.cli_mobile_roots(keys).await
    }

    async fn query_mobile_roots_with_retry(
        &self,
        ctx: &WorkspaceContext,
        keys: &[String],
    ) -> Result<std::collections::HashSet<String>> {
        match self.query_mobile_roots_once(ctx, keys).await {
            Ok(roots) => Ok(roots),
            Err(_) => self.query_mobile_roots_once(ctx, keys).await,
        }
    }

    fn remember_mobile_roots(
        &self,
        keys: &[String],
        roots: &std::collections::HashSet<String>,
    ) {
        let Ok(mut cache) = self.0.mobile_roots.lock() else {
            return;
        };
        for k in keys {
            cache.known.insert(k.clone(), roots.contains(k));
            cache.pending_backfill.remove(k);
        }
    }
    async fn sessions(&self, ctx: &WorkspaceContext, key: Option<&str>) -> Result<Vec<Value>> {
        let mut read = self.0.store.read(ctx).await?;
        let list = match key {
            Some(key) => read.cli_list(Some(key)).await?,
            None => read.cli_display_sessions().await?,
        };
        let keys: Vec<String> = list
            .iter()
            .filter_map(|s| s["key"].as_str().map(str::to_owned))
            .collect();
        let roots = read.cli_mobile_roots(&keys).await?;
        let enrichment = self
            .load_session_enrichment(ctx, &mut read, &list, key.is_none())
            .await?;
        drop(read);
        self.remember_mobile_roots(&keys, &roots);
        let mut list = self.merge_live_sessions(list, &roots)?;
        if let Some(enrichment) = enrichment {
            self.apply_session_enrichment(&mut list, enrichment);
        }
        Ok(list)
    }

    async fn sessions_by_keys(
        &self,
        ctx: &WorkspaceContext,
        keys: &[String],
    ) -> Result<Vec<Value>> {
        if keys.is_empty() {
            return Ok(vec![]);
        }
        let roots = self.query_mobile_roots_once(ctx, keys).await?;
        let mut read = self.0.store.read(ctx).await?;
        let list = read.cli_list_keys(keys).await?;
        let enrichment = self
            .load_session_enrichment(ctx, &mut read, &list, false)
            .await?;
        drop(read);
        self.remember_mobile_roots(keys, &roots);
        let mut list = self.merge_live_sessions(list, &roots)?;
        if let Some(enrichment) = enrichment {
            self.apply_session_enrichment(&mut list, enrichment);
        }
        Ok(list)
    }

    fn merge_live_sessions(
        &self,
        mut list: Vec<Value>,
        roots: &std::collections::HashSet<String>,
    ) -> Result<Vec<Value>> {
        let links = self.links()?;
        for s in &mut list {
            let unknown = s
                .as_object_mut()
                .and_then(|v| v.remove("permissionsUnknown"))
                .is_some();
            let link = links.get(string(s, "deviceId")?);
            s["online"] = json!(link.is_some());
            if let Some(live) = link.and_then(|l| l.sessions.get(s["key"].as_str()?)) {
                for k in [
                    "sendVia",
                    "titleSource",
                    "context",
                    "telemetry",
                    "writerUnknown",
                    "repoRoot",
                    "forkOf",
                    "sideOf",
                    "archived",
                    "workerSpace",
                ] {
                    if let Some(x) = live.get(k) {
                        s[k] = x.clone();
                    }
                }
                // Persisted session permissions/effort from cli_agent_ops take precedence
                // over device-reported values; fall back to live fields when unrecorded.
                for k in ["permissions", "effort"] {
                    if !(unknown && k == "permissions")
                        && s.get(k).is_none()
                        && let Some(x) = live.get(k)
                    {
                        s[k] = x.clone();
                    }
                }
            }
        }
        Self::apply_mobile_notify(&mut list, roots);
        Ok(list)
    }

    fn apply_mobile_notify_for_session(s: &mut Value, db_root: bool) {
        let eligible = db_root
            && s["hidden"] != true
            && s["archived"] != true
            && s.get("forkOf").is_none_or(Value::is_null)
            && s.get("sideOf").is_none_or(Value::is_null);
        s["mobileNotify"] = json!(eligible);
    }

    pub(super) fn apply_mobile_notify(
        sessions: &mut [Value],
        roots: &std::collections::HashSet<String>,
    ) {
        for s in sessions {
            let db_root = s["key"].as_str().is_some_and(|k| roots.contains(k));
            Self::apply_mobile_notify_for_session(s, db_root);
        }
    }

    fn schedule_mobile_roots_backfill(&self) {
        let Ok(mut cache) = self.0.mobile_roots.lock() else {
            return;
        };
        if cache.backfill_scheduled || cache.pending_backfill.is_empty() {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let next_secs = attention::next_attention_retry_secs(cache.backfill_backoff_secs);
        cache.backfill_backoff_secs = next_secs;
        cache.backfill_scheduled = true;
        #[cfg(test)]
        let unit_ms = match self
            .0
            .mobile_roots_backfill_unit_ms
            .load(std::sync::atomic::Ordering::Acquire)
        {
            0 => 1_000,
            ms => ms,
        };
        #[cfg(not(test))]
        let unit_ms = 1_000_u64;
        let delay = Duration::from_millis(next_secs.saturating_mul(unit_ms));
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
            Hub(inner).run_mobile_roots_backfill().await;
        });
        cache.backfill_abort = Some(handle.abort_handle());
    }

    async fn run_mobile_roots_backfill(&self) {
        let keys: Vec<String> = {
            let Ok(mut cache) = self.0.mobile_roots.lock() else {
                return;
            };
            cache.backfill_abort = None;
            if self.0.events.receiver_count() == 0 || cache.pending_backfill.is_empty() {
                cache.backfill_scheduled = false;
                cache.backfill_backoff_secs = 0;
                return;
            }
            cache.pending_backfill.iter().cloned().collect()
        };

        match self.sessions_by_keys(&self.0.job, &keys).await {
            Ok(upserts) => {
                let need_more = {
                    let Ok(mut cache) = self.0.mobile_roots.lock() else {
                        return;
                    };
                    // `remember_mobile_roots` removed resolved keys; clear any
                    // vanished keys from this batch as well.
                    for k in &keys {
                        cache.pending_backfill.remove(k);
                    }
                    cache.backfill_scheduled = false;
                    cache.backfill_backoff_secs = 0;
                    !cache.pending_backfill.is_empty() && self.0.events.receiver_count() > 0
                };
                if !upserts.is_empty() && self.0.events.receiver_count() > 0 {
                    self.emit(json!({"type":"list.delta","upserts":upserts,"removes":[]}));
                }
                if need_more {
                    self.schedule_mobile_roots_backfill();
                }
            }
            Err(_) => {
                let retry = {
                    let Ok(mut cache) = self.0.mobile_roots.lock() else {
                        return;
                    };
                    cache.backfill_scheduled = false;
                    !cache.pending_backfill.is_empty() && self.0.events.receiver_count() > 0
                };
                if retry {
                    self.schedule_mobile_roots_backfill();
                }
            }
        }
    }

    /// Single exit for every `list.delta` carrying session upserts.
    /// Skips the DB query when nobody is subscribed to workspace stream events.
    /// Retries once on DB failure; if still failing, reuses the last remembered
    /// eligibility per key, or omits `mobileNotify` and schedules a backfill for
    /// keys with no prior result so mobile Live Activity is never wrongly dropped.
    pub(super) async fn emit_list_delta(
        &self,
        ctx: &WorkspaceContext,
        mut upserts: Vec<Value>,
        removes: Vec<String>,
        devices: Option<Vec<Value>>,
    ) {
        if !removes.is_empty()
            && let Ok(mut cache) = self.0.mobile_roots.lock()
        {
            for k in &removes {
                cache.known.remove(k);
                cache.pending_backfill.remove(k);
            }
        }
        if self.0.events.receiver_count() == 0 {
            return;
        }
        let mut need_backfill = false;
        if !upserts.is_empty() {
            let keys: Vec<String> = upserts
                .iter()
                .filter_map(|s| s["key"].as_str().map(str::to_owned))
                .collect();
            match self.query_mobile_roots_with_retry(ctx, &keys).await {
                Ok(roots) => {
                    self.remember_mobile_roots(&keys, &roots);
                    Self::apply_mobile_notify(&mut upserts, &roots);
                }
                Err(_) => {
                    if let Ok(mut cache) = self.0.mobile_roots.lock() {
                        for s in &mut upserts {
                            let cached = s["key"]
                                .as_str()
                                .and_then(|k| cache.known.get(k).copied());
                            if let Some(db_root) = cached {
                                Self::apply_mobile_notify_for_session(s, db_root);
                            } else {
                                if let Some(obj) = s.as_object_mut() {
                                    obj.remove("mobileNotify");
                                }
                                if let Some(k) = s["key"].as_str() {
                                    cache.pending_backfill.insert(k.to_owned());
                                }
                            }
                        }
                        need_backfill = !cache.pending_backfill.is_empty();
                    } else {
                        for s in &mut upserts {
                            if let Some(obj) = s.as_object_mut() {
                                obj.remove("mobileNotify");
                            }
                        }
                    }
                }
            }
            let _ = self.enrich_session_list(ctx, &mut upserts).await;
        }
        let mut delta = json!({"type":"list.delta","upserts":upserts,"removes":removes});
        if let Some(devices) = devices {
            delta["devices"] = json!(devices);
        }
        self.emit(delta);
        if need_backfill {
            self.schedule_mobile_roots_backfill();
        }
    }
    pub(super) async fn ensure_agy_desktop_takeover(
        &self,
        ctx: &WorkspaceContext,
        source: &str,
        key: &str,
        active_account_id: Option<&str>,
        call: &Call,
    ) -> Result<()> {
        let human = matches!(ctx.principal(), Principal::User(_));
        let (device, reference) = split(key)?;
        if !human || !reference.starts_with("agy:") {
            return Ok(());
        }
        let Some(meta) = self.0.store.read(ctx).await?.cli_session_meta(key).await? else {
            return Ok(());
        };
        let target = {
            let links = self.links()?;
            links.get(device).and_then(|l| {
                let live = l.sessions.get(key);
                let has_send_via =
                    live.is_some_and(|s| s.get("sendVia").is_some_and(|v| !v.is_null()));
                let writer_unknown = live.is_some_and(|s| s["writerUnknown"] == true);
                launch::is_agy_desktop_takeover(human, &meta, has_send_via, writer_unknown, "send")
                    .then(|| (l.socket, l.cap.clone()))
            })
        };
        let Some((socket, cap)) = target else {
            return Ok(());
        };
        let mut continue_args = json!({"ref": reference});
        launch::inherit_settings(
            &mut continue_args,
            &meta,
            &cap,
            human,
            launch::Inherit::DesktopTakeover,
        )?;
        if let Some(account) = active_account_id.filter(|s| !s.is_empty())
            && cap.has("accounts")
        {
            continue_args["accountId"] = json!(account);
        }
        let continued = self
            .op_pinned(
                ctx,
                &format!("takeover:{source}:{key}"),
                (device, Some(socket)),
                "continue",
                continue_args,
                call,
            )
            .await?;
        if continued["key"].as_str() != Some(key) || !self.current(device, socket) {
            return Err(err(CliErrorCode::Stopped));
        }
        Ok(())
    }
    async fn dispatch(&self, op: Dispatch, socket: Uuid) -> Result<()> {
        let frame =
            json!({"type":"cli.op","opId":op.id,"op":op.op,"args":op.args,"deadlineMs":op.timeout});
        #[cfg(test)]
        if self.0.test_frames.get().is_some() {
            return self.frame(&op.device, socket, frame);
        }
        self.gateway()?
            .cli_send_confirmed(&op.device, socket, Message::Text(frame.to_string().into()))
            .await
    }

    /// The producer owns the commit-to-flush interval. Dropping the
    /// HTTP future cannot strand a committed reservation in that interval.
    pub(crate) async fn commit_dispatch(
        &self,
        tx: PgWrite,
        op: Dispatch,
        socket: Uuid,
        call: &Call,
    ) -> Result<()> {
        call.check()?;
        let h = self.clone();
        let call = call.clone();
        tokio::spawn(async move {
            let id = op.id.clone();
            let op_name = op.op.clone();
            tx.commit().await?;
            let result = async {
                call.check()?;
                tokio::select! {
                    _=call.cancel.cancelled()=>return Err(CoreError::Busy),
                    _=tokio::time::sleep_until(call.deadline)=>return Err(CoreError::Timeout),
                    r=h.register_images(&op.args)=>r?,
                }
                call.check()?;
                if !h.current(&op.device, socket) {
                    return Err(CoreError::UnknownEffect);
                }
                h.dispatch(op, socket).await.map_err(|error| match error {
                    CoreError::Forbidden | CoreError::Timeout | CoreError::StaleFence => {
                        CoreError::UnknownEffect
                    }
                    other => other,
                })
            }
            .await;
            if let Err(error) = result {
                // Never release a reservation if the connection disappeared or
                // the writer could have started. A late receipt can still win.
                let unknown = error == CoreError::UnknownEffect;
                retry_busy!(async {
                    let mut tx = h.write(&h.0.job, &h.call()).await?;
                    if unknown {
                        tx.cli_write_unknown(&id, socket).await?;
                    } else {
                        tx.cli_unsent(&id, socket, &h.0.cipher).await?;
                    }
                    tx.commit().await
                })
                .map_err(|e| if unknown { CoreError::UnknownEffect } else { e })?;
                if !unknown && matches!(op_name.as_str(), "answer" | "send") {
                    h.overview_mark_requests_dirty();
                    h.sync_overview_best_effort(&h.0.job).await;
                }
                h.0.receipts.send_modify(|n| *n = n.wrapping_add(1));
                return Err(error);
            }
            Ok(())
        })
        .await
        .map_err(|_| CoreError::UnknownEffect)?
    }
    async fn awake(
        &self,
        ctx: &WorkspaceContext,
        device: &str,
        source: &str,
        call: &Call,
    ) -> Result<()> {
        self.check(ctx)?;
        if self.links()?.contains_key(device) {
            return Ok(());
        }
        let g = self.gateway()?;
        if !g
            .ports
            .wake
            .info(&mut self.0.store.read(ctx).await?, &[device.to_owned()])
            .await?
            .get(device)
            .is_some_and(|w| w.wakeable)
        {
            return Ok(());
        }
        self.0.ext.wake(ctx, source, device, call).await?;
        let deadline = call.deadline.min(Instant::now() + Duration::from_secs(60));
        loop {
            if self.links()?.get(device).is_some_and(|s| s.ready) {
                return Ok(());
            }
            tokio::select! {_=call.cancel.cancelled()=>return Err(CoreError::Busy),_=tokio::time::sleep_until(deadline)=>return Err(err(CliErrorCode::DeviceOffline)),_=tokio::time::sleep(Duration::from_millis(100))=>{}}
        }
    }
    async fn op(
        &self,
        ctx: &WorkspaceContext,
        source: &str,
        device: &str,
        op: &str,
        args: Value,
        call: &Call,
    ) -> Result<Value> {
        self.op_pinned(ctx, source, (device, None), op, args, call)
            .await
    }
    async fn op_pinned(
        &self,
        ctx: &WorkspaceContext,
        source: &str,
        target: (&str, Option<Uuid>),
        op: &str,
        args: Value,
        call: &Call,
    ) -> Result<Value> {
        self.op_pinned_inner(ctx, source, target, op, args, call, None)
            .await
    }
    pub(super) async fn op_pinned_inner(
        &self,
        ctx: &WorkspaceContext,
        source: &str,
        target: (&str, Option<Uuid>),
        op: &str,
        args: Value,
        call: &Call,
        direct_auto_context: Option<(&str, Option<&str>)>,
    ) -> Result<Value> {
        let (device, pinned) = target;
        self.check(ctx)?;
        if source.is_empty() || !device_id(device) || !args.is_object() {
            return Err(CoreError::Invalid);
        }
        if pinned.is_none() && (!queries::read_only(op, &args) || matches!(op, "dirs" | "attach")) {
            self.awake(ctx, device, source, call).await?
        }
        let (socket, via) = {
            let links = self.links()?;
            let link = links.get(device).ok_or(err(CliErrorCode::DeviceOffline))?;
            if pinned.is_some_and(|socket| socket != link.socket) {
                return Err(err(CliErrorCode::Busy));
            }
            if !link.installed
                || !link.ready && !matches!(op, "stop_session" | "watch" | "unwatch" | "interrupt")
            {
                return Err(err(CliErrorCode::Busy));
            }
            launch::validate(ctx, &link.cap, op, &args)?;
            let via = if let Some(r) = args.get("ref") {
                let r = r
                    .as_str()
                    .filter(|s| session_ref(s).is_some())
                    .ok_or(CoreError::Invalid)?;
                link.sessions
                    .get(&format!("{device}:{r}"))
                    .and_then(|s| s["sendVia"].as_str())
                    .map(str::to_owned)
            } else {
                None
            };
            (link.socket, via)
        };
        if queries::read_only(op, &args) {
            return self.query_op(device, socket, op, args, call).await;
        }
        let timeout = timeout_ms(op);
        let mut tx = self.write(ctx, call).await?;
        if matches!(op, "send" | "steer")
            && matches!(ctx.principal(), Principal::Job(_))
            && tx.cli_paused().await?
        {
            return Err(err(CliErrorCode::Paused));
        }
        let mut args = args;
        let mut applied_prefix_len = 0usize;
        let mut consume_after_dispatch = direct_auto_context.is_some();
        if let Some((session_key, prefix_opt)) = direct_auto_context {
            if tx.cli_auto_context_session(session_key).await?.disqualified {
                self.consume_fresh_auto_context(session_key);
                consume_after_dispatch = false;
            } else if let Some(prefix) = prefix_opt
                && let Some(orig) = args["text"].as_str()
                && let Some(wrapped) =
                    core_domain::domains::cli_sessions::auto_context::wrap_prompt(prefix, orig)
            {
                args["text"] = json!(wrapped);
                applied_prefix_len = prefix.len();
            }
        }
        let actor = ctx.session().map_or("core", |s| s.id.as_str());
        let req = Operation {
            source,
            actor,
            device,
            op,
            args: &args,
            socket,
            timeout,
            via: via.as_deref(),
        };
        let id = match tx.cli_reserve(&req, &self.0.cipher).await? {
            Reservation::Replay(v) => return Ok(v),
            Reservation::New(id) => id,
        };
        let fresh_start_cwd = (op == "start"
            && self.is_private_owner_ctx(ctx)
            && core_domain::domains::cli_sessions::auto_context::is_fresh_start_args(&args))
        .then(|| args["cwd"].as_str().unwrap_or_default().trim().to_owned());
        let stop_key = (op == "stop_session")
            .then(|| args["ref"].as_str().map(|r| format!("{device}:{r}")))
            .flatten();
        if op == "start"
            && let Some(fields) = args.as_object_mut()
        {
            fields.remove("parentId");
        }
        if matches!(op, "send" | "steer") {
            self.deliver_media_with_prefix(&mut tx, device, &mut args, applied_prefix_len)
                .await?;
        }
        let notify = self.0.receipts.subscribe();
        let dispatched = self
            .commit_dispatch(
                tx,
                Dispatch {
                    device: device.into(),
                    id: id.clone(),
                    op: op.into(),
                    args,
                    timeout,
                },
                socket,
                call,
            )
            .await;
        if matches!(&dispatched, Ok(()) | Err(CoreError::UnknownEffect))
            && consume_after_dispatch
            && let Some((session_key, _)) = direct_auto_context
        {
            self.consume_fresh_auto_context(session_key);
        }
        dispatched?;
        let result = self
            .wait_op(ctx, (device, socket), &id, timeout, call, notify)
            .await?;
        if let Some(fallback_cwd) = fresh_start_cwd
            && let Some(started_key) = result["key"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| result["ref"].as_str().map(|r| format!("{device}:{r}")))
        {
            let resolved_cwd = result["cwd"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or(fallback_cwd);
            self.mark_fresh_auto_context(started_key, device, socket, resolved_cwd, ctx);
        }
        if result["stopped"] == true
            && let Some(key) = stop_key
        {
            self.forget_fresh_auto_context(&key);
        }
        Ok(result)
    }
    async fn wait_op(
        &self,
        ctx: &WorkspaceContext,
        target: (&str, Uuid),
        id: &str,
        timeout: i64,
        call: &Call,
        mut notify: watch::Receiver<u64>,
    ) -> Result<Value> {
        let (device, socket) = target;
        let until = call
            .deadline
            .min(Instant::now() + Duration::from_millis(timeout as u64));
        let mut backoff = Duration::from_millis(20);
        let mut retry = false;
        loop {
            tokio::select! {
                _ = call.cancel.cancelled() => return Err(CoreError::UnknownEffect),
                _ = tokio::time::sleep_until(until) => return Err(CoreError::UnknownEffect),
                _ = tokio::time::sleep(backoff), if retry => {},
                _ = notify.changed(), if !retry => {},
            }
            if !self.current(device, socket) {
                return Err(CoreError::UnknownEffect);
            }
            let lookup = async {
                let mut read = self.0.store.read(ctx).await?;
                match read.cli_receipt_by_op(id, &self.0.cipher).await {
                    Err(CoreError::UnknownEffect)
                        if read.cli_op_status(id).await?.as_deref() == Some("sent") =>
                    {
                        Ok(None)
                    }
                    result => result,
                }
            };
            // Admission already happened. A failed observation cannot turn it
            // into a rejection, and retrying the read must not require a new
            // device event. Keep the original deadline even on pool pressure.
            let result = tokio::select! {
                _ = call.cancel.cancelled() => return Err(CoreError::UnknownEffect),
                _ = tokio::time::sleep_until(until) => return Err(CoreError::UnknownEffect),
                result = lookup => result,
            };
            match result {
                Ok(Some(v)) => return Ok(v),
                Ok(None) => {
                    retry = false;
                    backoff = Duration::from_millis(20);
                }
                Err(CoreError::Busy | CoreError::Timeout | CoreError::Internal) => {
                    retry = true;
                    backoff = (backoff * 2).min(Duration::from_millis(500));
                }
                Err(e) => return Err(e),
            }
        }
    }
    async fn submit(
        &self,
        ctx: &WorkspaceContext,
        key: &str,
        b: &Value,
        call: &Call,
    ) -> Result<Value> {
        self.submit_with_state(ctx, None, key, b, call).await
    }
    pub(super) async fn submit_with_state(
        &self,
        ctx: &WorkspaceContext,
        app: Option<&crate::http::AppState>,
        key: &str,
        b: &Value,
        call: &Call,
    ) -> Result<Value> {
        let resolved = self.0.store.read(ctx).await?.cli_resolve_board(key).await?;
        let key = resolved
            .as_ref()
            .and_then(|b| b["session_key"].as_str())
            .unwrap_or(key);
        let (device, reference) = split(key)?;
        let mut body = b.clone();
        let text = string(&body, "text")?;
        if text.len() > 32768 {
            return Err(CoreError::TooLarge);
        }
        let human = matches!(ctx.principal(), Principal::User(_));
        self.awake(ctx, device, string(b, "requestId")?, call)
            .await?;
        if human && reference.starts_with("agy:") && body["regenerate"] != true {
            let account = resolved
                .as_ref()
                .and_then(|board| board["active_account_id"].as_str());
            self.ensure_agy_desktop_takeover(ctx, string(b, "requestId")?, key, account, call)
                .await?;
        }
        let recovery = {
            let links = self.links()?;
            if let Some(l) = links.get(device) {
                if !l.ready {
                    return Err(err(CliErrorCode::Busy));
                }
                if body["regenerate"] == true && !l.cap.has("regenerate") {
                    return Err(CoreError::Invalid);
                }
                if body.get("claudeSettings").is_some()
                    && (!human
                        || !l.cap.has("claudeSettings")
                        || !reference.starts_with("claude:")
                        || body["delivery"] == "steer"
                        || body.get("revisesMessageId").is_some())
                {
                    return Err(CoreError::Invalid);
                }
                l.sessions
                    .get(key)
                    .filter(|s| {
                        human
                            && l.cap.has("terminalRecovery")
                            && matches!(s["engine"].as_str(), Some("codex" | "claude"))
                            && s["liveIn"] == "nexbot"
                            && body["delivery"] != "steer"
                            && body.get("revisesMessageId").is_none()
                            && !text.trim_start().starts_with('/')
                    })
                    .and_then(|s| s.get("terminal").cloned())
            } else {
                None
            }
        };
        let instruction = self.message_instruction(ctx, key, &body);
        if let Some(fields) = body.as_object_mut() {
            fields.remove("ownerMessage");
            fields.remove("ownerMessageUsed");
            if let Some(proof) = instruction {
                fields.insert("ownerMessage".into(), json!(proof));
            }
            fields.remove("recoverTerminal");
            if human {
                fields.insert("actor".into(), json!("user"));
                fields.remove("noQueueFallback");
            } else if fields.get("actor").is_none_or(|actor| actor == "user") {
                // A job cannot opt into owner-only recall via a supplied actor.
                fields.insert("actor".into(), json!("core"));
            }
        }
        if let Some(id) = recovery {
            body["recoverTerminal"] = id
        }
        let mut tx = self.write(ctx, call).await?;
        if !human && tx.cli_paused().await? {
            return Err(err(CliErrorCode::Paused));
        }
        if !human
            && body["delivery"] == "steer"
            && body["actor"]
                .as_str()
                .is_some_and(|s| s.starts_with("team:"))
        {
            return self.team_steer(tx, key, body, call).await;
        }
        let hooks = self.0.teams.get().filter(|_| human);
        let (v, created) = tx.cli_submit_once(key, &body, &self.0.cipher).await?;
        if human
            && created
            && body["regenerate"] != true
            && body["delivery"] != "steer"
            && let Some(entry_id) = v["messageId"].as_str()
            && let Some(req_id) = body["requestId"].as_str()
            && core_domain::domains::cli_sessions::auto_context::is_plain_human_send_request_id(
                req_id,
            )
        {
            self.remember_queued_auto_context(key, entry_id, ctx);
        }
        if created && let Some(hooks) = hooks {
            hooks.team_user_input(&mut tx, key).await?;
        }
        if body["delivery"] == "steer" && v["status"] == "pending" && v["version"] == 1 {
            let (socket, via) = self.ready_steer(key)?;
            let active = self
                .links()?
                .get(device)
                .and_then(|l| l.sessions.get(key))
                .is_some_and(|s| s["state"] != "idle");
            if active {
                let id = string(&v, "messageId")?;
                let mut op = tx
                    .cli_claim_for(key, socket, via.as_deref(), &self.0.cipher, Some(id))
                    .await?
                    .ok_or(err(CliErrorCode::Busy))?;
                if matches!(op.op.as_str(), "send" | "steer") {
                    self.deliver_media(&mut tx, device, &mut op.args).await?;
                }
                self.commit_dispatch(tx, op, socket, call).await?;
                if self.publish_queue(key).await.is_none() {
                    return Ok(v);
                }
                return self.wait_delivery(ctx, id, call).await;
            }
        }
        if let Some(text) = body["text"]
            .as_str()
            .filter(|s| s.contains("/api/cli-agents/images/"))
        {
            let mut image_args = json!({"text":text});
            self.deliver_media(&mut tx, device, &mut image_args).await?;
        }
        tx.commit().await?;
        let immediate = body["delivery"] != "queue";
        if v["status"] == "pending" {
            let _ = self.pump_with_state(key, app, human.then_some(ctx)).await;
        }
        // Admission is durable. Never turn a failed notification into a
        // pre-dispatch error that invites the caller to send again.
        if self.publish_queue(key).await.is_none() {
            return Ok(v);
        }
        if immediate {
            self.wait_delivery(ctx, string(&v, "messageId")?, call)
                .await
        } else {
            Ok(v)
        }
    }
    async fn wait_delivery(&self, ctx: &WorkspaceContext, id: &str, call: &Call) -> Result<Value> {
        let mut changed = self.0.receipts.subscribe();
        let until = call.deadline.min(Instant::now() + Duration::from_secs(80));
        loop {
            let (v, waiting) = self
                .0
                .store
                .read(ctx)
                .await?
                .cli_delivery(id, &self.0.cipher)
                .await?;
            if !waiting {
                return Ok(v);
            }
            tokio::select! {
                _=call.cancel.cancelled()=>return Err(CoreError::UnknownEffect),
                _=tokio::time::sleep_until(until)=>return Err(CoreError::UnknownEffect),
                _=changed.changed()=>{}
            }
        }
    }

    async fn try_publish_queue(&self, key: &str) -> Result<Value> {
        let notices = || {
            self.0
                .queue_notices
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        };
        let previous = notices().get(key).copied();
        let q = self
            .0
            .store
            .read(&self.0.job)
            .await?
            .cli_queue(key, &self.0.cipher)
            .await?;
        self.emit(json!({"type":"queue","queue":q}));
        self.mark_attention_dirty();
        // Do not erase a newer failure registered while this read was in flight.
        if let Some(previous) = previous {
            let mut pending = notices();
            if pending.get(key) == Some(&previous) {
                pending.remove(key);
            }
        }
        Ok(q)
    }

    // Only session keys are retained. A retry reads a fresh snapshot and
    // cannot enqueue, claim or send a device operation. New subscribers get
    // the same snapshot on watch, including after a process restart.
    async fn publish_queue(&self, key: &str) -> Option<Value> {
        match self.try_publish_queue(key).await {
            Ok(queue) => Some(queue),
            Err(_) => {
                self.defer_queue_notice(key, Instant::now(), 0);
                None
            }
        }
    }

    fn defer_queue_notice(&self, key: &str, now: Instant, attempt: u8) {
        if attempt >= 4 {
            eprintln!("CLI queue notification retries exhausted");
            return;
        }
        let mut pending = self
            .0
            .queue_notices
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending
            .entry(key.to_owned())
            .and_modify(|notice| {
                if attempt == 0 {
                    *notice = (now + Duration::from_secs(1), 0);
                }
            })
            .or_insert_with(|| {
                eprintln!("CLI queue notification deferred");
                (now + Duration::from_secs(1 << attempt), attempt)
            });
        drop(pending);
        self.0.store.wake_cli_queue();
    }

    async fn retry_queue_notices(&self, now: Instant, stop: &tokio_util::sync::CancellationToken) {
        let due: Vec<_> = self
            .0
            .queue_notices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, (at, _))| *at <= now)
            .take(8)
            .map(|(key, _)| key.clone())
            .collect();
        for key in due {
            if stop.is_cancelled() {
                break;
            }
            let notice = self
                .0
                .queue_notices
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key);
            if let Some((_, attempt)) = notice
                && self.try_publish_queue(&key).await.is_err()
            {
                self.defer_queue_notice(&key, now, attempt + 1);
            }
        }
    }

    async fn pump(&self, key: &str) -> Result<()> {
        self.pump_with_state(key, None, None).await
    }
}
impl Sessions for Hub {
    fn perform<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        source: &'a str,
        a: Action,
        call: &'a Call,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            self.check(ctx)?;
            call.check()?;
            match a {
                Action::Start { device, args } => {
                    self.op(ctx, source, &device, "start", args, call).await
                }
                Action::Send { key, mut body } => {
                    if !body.is_object() {
                        return Err(CoreError::Invalid);
                    }
                    for (k, s) in [
                        ("requestId", source),
                        ("clientMessageId", source),
                        ("delivery", "send"),
                    ] {
                        if body.get(k).is_none() {
                            body[k] = json!(s)
                        }
                    }
                    self.submit(ctx, &key, &body, call).await
                }
                Action::Stop { key, force } => {
                    let (d, r) = split(&key)?;
                    self.op(
                        ctx,
                        source,
                        d,
                        "stop_session",
                        json!({"ref":r,"force":force}),
                        call,
                    )
                    .await
                }
                Action::Interrupt { key } => {
                    let (d, r) = split(&key)?;
                    self.op(ctx, source, d, "interrupt", json!({"ref":r}), call)
                        .await
                }
                Action::Queue { key } => {
                    self.0
                        .store
                        .read(ctx)
                        .await?
                        .cli_queue(&key, &self.0.cipher)
                        .await
                }
                Action::Session { key } => self
                    .sessions(ctx, Some(&key))
                    .await?
                    .pop()
                    .ok_or(CoreError::NotFound),
                Action::Capability { device } => {
                    Ok(json!(self.links()?.get(&device).map(|l| &l.cap)))
                }
                Action::Op { device, op, args } => {
                    self.op(ctx, source, &device, &op, args, call).await
                }
                Action::TeamReceipt { key, actor } => {
                    self.team_receipt(ctx, &key, source, &actor, call).await
                }
                Action::Receipt => self
                    .0
                    .store
                    .read(ctx)
                    .await?
                    .cli_receipt(source, None, &self.0.cipher)
                    .await?
                    .ok_or(CoreError::NotFound),
            }
        })
    }
}

macro_rules! worker {
    ($kind:literal) => {
        jobs::Job {
            name: concat!("cli.", $kind),
            owner: jobs::Owner::Workspace,
            schedule: jobs::Schedule::LongExactDue,
            stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
            wake_topics: &[],
            run: |run| {
                Box::pin(async move {
                    let h = run.state.service::<Hub>()?;
                    h.bind_sync_from_state(&run.state);
                    h.bind_vault_from_state(&run.state);
                    h.tick($kind, concat!("cli.", $kind), &run).await.map(Some)
                })
            },
        }
    };
}
/// Assistance workers are registered separately from the always-on queue.
pub const TRANSLATION_JOBS: &[jobs::Job] = JOBS.split_at(1).0;
pub const SUPERVISION_JOBS: &[jobs::Job] = JOBS.split_at(1).1.split_at(1).0;
pub const FORK_JOBS: &[jobs::Job] = JOBS.split_at(2).1.split_at(1).0;
pub const QUEUE_JOBS: &[jobs::Job] = JOBS.split_at(3).1;
pub const JOBS: &[jobs::Job] = &[
    worker!("translation"),
    worker!("supervision"),
    worker!("fork"),
    worker!("attention"),
    jobs::Job {
        name: "cli.image_sweep",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Every(Duration::from_secs(3600)),
        stop: jobs::Stop::Cancel,
        wake_topics: &[],
        run: |run| {
            Box::pin(async move {
                loop {
                    let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                    let more = tx.cli_clean_images().await?;
                    tx.commit().await?;
                    if !more {
                        break;
                    }
                }
                Ok(None)
            })
        },
    },
    jobs::Job {
        name: "cli.requests",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::ExactDue,
        stop: jobs::Stop::Cancel,
        wake_topics: &[
            core_store::postgres::topics::CLI_REQUESTS,
            core_store::postgres::topics::VAULT_CLI,
        ],
        run: |run| {
            Box::pin(async move {
                let h = run.state.service::<Hub>()?;
                h.bind_sync_from_state(&run.state);
                let mut expired_cli = Vec::new();
                let mut had_vault_expired = false;
                let store = run.state.store()?;
                let mut delay = store
                    .read(&run.context)
                    .await?
                    .cli_expiry_delay(now_ms())
                    .await?;
                if delay.is_some_and(|ms| ms <= 0) {
                    loop {
                        let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                        let expired = tx.cli_expire().await?;
                        let more = expired.len() == 100;
                        let had_cli_expired = !expired.is_empty();
                        if let Some(hooks) = h.0.teams.get() {
                            for (key, id) in &expired {
                                hooks.team_request_closed(&mut tx, key, id).await?;
                            }
                        }
                        let (vault_expired, more_vault) = tx.vault_expire_cli().await?;
                        if had_cli_expired || vault_expired > 0 {
                            tx.commit().await?;
                            expired_cli.extend(expired);
                            had_vault_expired |= vault_expired > 0;
                        } else {
                            drop(tx);
                        }
                        if !more && !more_vault {
                            break;
                        }
                    }
                    delay = store
                        .read(&run.context)
                        .await?
                        .cli_expiry_delay(now_ms())
                        .await?;
                }
                let next = Instant::now()
                    + Duration::from_millis(delay.unwrap_or(300_000).clamp(250, 300_000) as u64);
                if !expired_cli.is_empty() {
                    h.overview_remove_cli_requests(&expired_cli).await;
                }
                if had_vault_expired {
                    h.overview_mark_vault_dirty();
                    h.sync_overview_best_effort(&run.context).await;
                }
                h.sync_vault_cli_requests().await?;
                Ok(Some(next))
            })
        },
    },
    jobs::Job {
        name: "cli.queue",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::LongExactDue,
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &[core_store::postgres::topics::CLI_QUEUE],
        run: |run| {
            Box::pin(async move {
                let h = run.state.service::<Hub>()?;
                h.bind_sync_from_state(&run.state);
                let restart = matches!(run.phase, jobs::Phase::Recover);
                let permit = run.db_permit("cli.queue").await?;
                if !restart
                    && !h
                        .0
                        .store
                        .read(&run.context)
                        .await?
                        .cli_queue_active()
                        .await?
                {
                    drop(permit);
                    h.sync_overview_tick(&run.context, false).await?;
                    h.retry_queue_notices(Instant::now(), &run.stop).await;
                    let fallback = Instant::now()
                        + Duration::from_secs(30)
                        + jobs::startup_jitter(
                            run.context.wid(),
                            "cli.queue",
                            Duration::from_secs(30),
                        );
                    let next =
                        h.0.queue_notices
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .values()
                            .map(|(at, _)| *at)
                            .min()
                            .unwrap_or(fallback);
                    return Ok(Some(next.min(fallback)));
                }
                if restart {
                    let mut recovery = run.state.store()?.write(&run.context, &run.fence).await?;
                    recovery.cli_end_producer(None, h.0.boot_ms).await?;
                    recovery.commit().await?;
                    let mut cursor = String::new();
                    loop {
                        let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                        let next = tx.cli_boot_page(&cursor, &h.0.cipher).await?;
                        tx.commit().await?;
                        let Some(after) = next else { break };
                        cursor = after;
                    }
                }
                loop {
                    let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                    let more = tx.cli_recover(restart, &h.0.cipher).await?;
                    let more = if restart {
                        tx.cli_reap_nex_cards(h.0.boot_ms).await? || more
                    } else {
                        more
                    };
                    tx.commit().await?;
                    if !more {
                        break;
                    }
                }
                drop(permit);
                let _ = h.retry_image_revocations(None).await;
                if restart {
                    let _permit = run.db_permit("cli.queue").await?;
                    let mut cursor = String::new();
                    loop {
                        let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                        let next = tx.cli_restore_launches(&cursor, &h.0.cipher).await?;
                        tx.commit().await?;
                        let Some(after) = next else { break };
                        cursor = after;
                    }
                }
                h.0.receipts.send_modify(|n| *n = n.wrapping_add(1));
                h.sync_overview_tick(&run.context, restart).await?;
                let (devices, _) = h.overview_devices()?;
                if !devices.is_empty() {
                    h.cleanup_abandoned(&devices).await?;
                }
                for key in
                    h.0.store
                        .read(&run.context)
                        .await?
                        .cli_heads(&devices)
                        .await?
                {
                    if run.stop.is_cancelled() {
                        break;
                    }
                    if h.pump_with_state(&key, Some(&run.state), None)
                        .await
                        .is_err()
                    {
                        eprintln!("CLI queue dispatch deferred")
                    }
                }
                h.retry_queue_notices(Instant::now(), &run.stop).await;
                // A reconnected device can drive D23 inline. Publish readiness only
                // after the entire Recover pass, including its final write, succeeded.
                if restart
                    && !run.stop.is_cancelled()
                    && !run.state.shutdown.is_cancelled()
                    && !h.0.store.revoked().is_cancelled()
                {
                    let _ = h.0.queue_recovered.set(());
                }
                // While active, re-check timeouts and uncertain receipts at the
                // original cadence. A single empty probe returns to idle mode.
                Ok(Some(Instant::now() + Duration::from_secs(1)))
            })
        },
    },
];
#[cfg(test)]
mod auto_context_tests;
#[cfg(test)]
mod nex_tests;
#[cfg(test)]
mod tests;
