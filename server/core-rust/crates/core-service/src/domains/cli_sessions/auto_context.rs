//! First-turn automatic memory context for newly created private main CLI
//! sessions. Mirrors legacy Node `freshAutoContextKeys` + `<nexbot-memory-context>`
//! wrapping. Cold sessions need proof of a recent start. Never hold a
//! transaction across an identity check or memory lookup.
use super::*;
use crate::http::AppState;
use core_domain::domains::{
    cli_environment::calls::GroupScope, cli_sessions::auto_context as rules,
};
use core_store::postgres::PgRead;
use std::collections::VecDeque;

const AUTO_CONTEXT_TIMEOUT: Duration = Duration::from_millis(1500);
const MAX_FRESH_KEYS: usize = 2048;
const MAX_CONSUMED_KEYS: usize = 2048;
const FRESH_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_QUEUED_CTXS_PER_SESSION: usize = 64;
const MAX_OWNER_LOGINS: usize = 32;
const OWNER_USER: &str = "local-owner";

#[cfg(test)]
pub(super) type TestAutoContextFn = Arc<
    dyn Fn(
            WorkspaceContext,
            String,
            String,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = String> + Send>>
        + Send
        + Sync,
>;

#[derive(Clone)]
struct FreshEntry {
    cwd: String,
    device_id: String,
    socket: Uuid,
    user_ctx: WorkspaceContext,
    queued_ctxs: HashMap<String, WorkspaceContext>,
    created_at: Instant,
}

#[derive(Default)]
pub(super) struct State {
    fresh: HashMap<String, FreshEntry>,
    consumed: VecDeque<String>,
    in_flight: HashMap<String, watch::Receiver<bool>>,
    // Actual CLI HTTP/stream contexts only. Matching the launch login is
    // necessary but not sufficient: recheck with identity before background use.
    owners: VecDeque<(Instant, WorkspaceContext)>,
}

impl State {
    fn remember_owner(&mut self, ctx: &WorkspaceContext) {
        self.owners.retain(|(seen, old)| {
            seen.elapsed() <= FRESH_TTL
                && old.session().map(|s| &s.id) != ctx.session().map(|s| &s.id)
        });
        if self.owners.len() >= MAX_OWNER_LOGINS {
            self.owners.pop_front();
        }
        self.owners.push_back((Instant::now(), ctx.clone()));
    }

    fn record_consumed(&mut self, key: &str) {
        self.fresh.remove(key);
        if self.consumed.iter().any(|existing| existing == key) {
            return;
        }
        if self.consumed.len() >= MAX_CONSUMED_KEYS {
            self.consumed.pop_front();
        }
        self.consumed.push_back(key.to_owned());
    }
}

struct InFlightGuard {
    hub: Hub,
    key: String,
    done: watch::Sender<bool>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut state) = self.hub.0.auto_context.lock() {
            state.in_flight.remove(&self.key);
        }
        let _ = self.done.send(true);
    }
}

enum LiveSessionCheck {
    Ready {
        socket: Uuid,
        generation: Option<Uuid>,
        live_cwd: Option<String>,
    },
    Disqualified,
    NotReady,
    Offline,
}

fn resolve_cwd(db_cwd: &str, live_cwd: Option<&str>, start_cwd: &str) -> String {
    for candidate in [db_cwd, live_cwd.unwrap_or(""), start_cwd] {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    String::new()
}

pub(super) fn live_session_disqualified(s: &Value) -> bool {
    s["archived"] == true
        || s["hidden"] == true
        || s["state"] == "stopped"
        || s.get("forkOf").is_some_and(|v| !v.is_null())
        || s.get("sideOf").is_some_and(|v| !v.is_null())
}

impl Hub {
    pub(super) fn is_private_owner_ctx(&self, ctx: &WorkspaceContext) -> bool {
        if ctx.wid() != self.0.job.wid() || ctx.cut_epoch() != self.0.job.cut_epoch() {
            return false;
        }
        if ctx.session().is_none() {
            return false;
        }
        match ctx.principal() {
            Principal::User(user) => {
                user == OWNER_USER && self.gateway().is_ok_and(|g| g.owner.user == *user)
            }
            _ => false,
        }
    }

    pub(super) fn has_fresh_auto_context(&self, key: &str) -> bool {
        let Ok(state) = self.0.auto_context.lock() else {
            return false;
        };
        state
            .fresh
            .get(key)
            .is_some_and(|entry| entry.created_at.elapsed() <= FRESH_TTL)
    }

    fn fresh_entry(&self, key: &str) -> Option<FreshEntry> {
        let mut state = self.0.auto_context.lock().ok()?;
        let expired = state
            .fresh
            .get(key)
            .is_some_and(|entry| entry.created_at.elapsed() > FRESH_TTL);
        if expired {
            state.fresh.remove(key);
            return None;
        }
        state.fresh.get(key).cloned()
    }

    pub(super) fn remember_auto_context_owner(&self, ctx: &WorkspaceContext) {
        if self.is_private_owner_ctx(ctx)
            && let Ok(mut state) = self.0.auto_context.lock()
        {
            state.remember_owner(ctx);
        }
    }

    async fn fresh_for_send(
        &self,
        device: &str,
        key: &str,
        caller: Option<&WorkspaceContext>,
    ) -> Result<Option<FreshEntry>> {
        if let Some(fresh) = self.fresh_entry(key) {
            return Ok(Some(fresh));
        }
        if caller.is_some_and(|ctx| !self.is_private_owner_ctx(ctx)) {
            return Ok(None);
        }
        {
            let state = self
                .0
                .auto_context
                .lock()
                .map_err(|_| CoreError::Internal)?;
            if state.consumed.iter().any(|k| k == key)
                || (caller.is_none() && state.owners.is_empty())
            {
                return Ok(None);
            }
        }
        let socket = {
            let links = self.links()?;
            let Some(link) = links.get(device).filter(|l| l.installed && l.ready) else {
                return Ok(None);
            };
            if !link
                .sessions
                .get(key)
                .is_some_and(|s| nex::managed(s) && !live_session_disqualified(s))
            {
                return Ok(None);
            }
            link.socket
        };
        let now = now_ms();
        let mut read = self.0.store.read(&self.0.job).await?;
        let Some((actor, started, start_cwd)) = read
            .cli_auto_context_start(key, now - FRESH_TTL.as_millis() as i64, &self.0.cipher)
            .await?
        else {
            // Remember negative evidence so established conversations don't
            // pay a lookup on every send. Don't overwrite a concurrent start.
            let mut state = self
                .0
                .auto_context
                .lock()
                .map_err(|_| CoreError::Internal)?;
            if let Some(fresh) = state.fresh.get(key) {
                return Ok(Some(fresh.clone()));
            }
            state.record_consumed(key);
            return Ok(None);
        };
        let session = read.cli_auto_context_session(key).await?;
        if !session.exists
            || session.disqualified
            || !self.auto_context_personal_scope(&mut read, key).await
        {
            return Ok(None);
        }
        drop(read);
        let Some(age) = u64::try_from(now - started).ok().map(Duration::from_millis) else {
            return Ok(None);
        };
        let Some(created_at) = Instant::now().checked_sub(age) else {
            return Ok(None);
        };
        let owner = match caller {
            Some(ctx) if ctx.session().is_some_and(|s| s.id == actor) => ctx.clone(),
            Some(_) => return Ok(None),
            None => {
                let state = self
                    .0
                    .auto_context
                    .lock()
                    .map_err(|_| CoreError::Internal)?;
                let Some((_, ctx)) = state.owners.iter().find(|(seen, ctx)| {
                    seen.elapsed() <= FRESH_TTL && ctx.session().is_some_and(|s| s.id == actor)
                }) else {
                    return Ok(None);
                };
                ctx.clone()
            }
        };
        self.insert_fresh(
            key.to_owned(),
            device,
            socket,
            start_cwd,
            &owner,
            created_at,
        );
        Ok(self.fresh_entry(key))
    }

    fn try_begin_auto_context_flight(
        &self,
        key: &str,
    ) -> std::result::Result<Option<InFlightGuard>, watch::Receiver<bool>> {
        let Ok(mut state) = self.0.auto_context.lock() else {
            return Ok(None);
        };
        if !state.fresh.contains_key(key) {
            return Ok(None);
        }
        if let Some(existing) = state.in_flight.get(key) {
            return Err(existing.clone());
        }
        let (done, rx) = watch::channel(false);
        state.in_flight.insert(key.to_owned(), rx);
        Ok(Some(InFlightGuard {
            hub: self.clone(),
            key: key.to_owned(),
            done,
        }))
    }

    pub(super) fn mark_fresh_auto_context(
        &self,
        key: String,
        device_id: &str,
        socket: Uuid,
        cwd: String,
        ctx: &WorkspaceContext,
    ) {
        self.remember_auto_context_owner(ctx);
        self.insert_fresh(key, device_id, socket, cwd, ctx, Instant::now());
    }

    fn insert_fresh(
        &self,
        key: String,
        device_id: &str,
        socket: Uuid,
        cwd: String,
        ctx: &WorkspaceContext,
        created_at: Instant,
    ) {
        if !self.is_private_owner_ctx(ctx) {
            return;
        }
        // Keep the link stable until insertion. Otherwise offline could
        // finish clearing the old socket before its entry is installed.
        let Ok(links) = self.links() else {
            return;
        };
        if !links
            .get(device_id)
            .is_some_and(|link| link.socket == socket)
        {
            return;
        }
        let Ok(mut state) = self.0.auto_context.lock() else {
            return;
        };
        if state.consumed.iter().any(|existing| existing == &key) {
            return;
        }
        state
            .fresh
            .retain(|_, entry| entry.created_at.elapsed() <= FRESH_TTL);
        if state.fresh.len() >= MAX_FRESH_KEYS
            && !state.fresh.contains_key(&key)
            && let Some(oldest) = state
                .fresh
                .iter()
                .min_by_key(|(_, entry)| entry.created_at)
                .map(|(k, _)| k.clone())
        {
            state.fresh.remove(&oldest);
        }
        state.fresh.entry(key).or_insert_with(|| FreshEntry {
            cwd,
            device_id: device_id.to_owned(),
            socket,
            user_ctx: ctx.clone(),
            queued_ctxs: HashMap::new(),
            created_at,
        });
    }

    pub(super) fn remember_queued_auto_context(
        &self,
        key: &str,
        entry_id: &str,
        ctx: &WorkspaceContext,
    ) {
        if !self.is_private_owner_ctx(ctx) {
            return;
        }
        let Ok(mut state) = self.0.auto_context.lock() else {
            return;
        };
        state.remember_owner(ctx);
        if let Some(entry) = state.fresh.get_mut(key)
            && (entry.queued_ctxs.len() < MAX_QUEUED_CTXS_PER_SESSION
                || entry.queued_ctxs.contains_key(entry_id))
        {
            entry.queued_ctxs.insert(entry_id.to_owned(), ctx.clone());
        }
    }

    pub(super) fn forget_queued_auto_context(&self, key: &str, entry_id: &str) {
        if let Ok(mut state) = self.0.auto_context.lock()
            && let Some(entry) = state.fresh.get_mut(key)
        {
            entry.queued_ctxs.remove(entry_id);
        }
    }

    pub(super) fn consume_fresh_auto_context(&self, key: &str) {
        if let Ok(mut state) = self.0.auto_context.lock() {
            state.record_consumed(key);
        }
    }

    pub(super) fn forget_fresh_auto_context(&self, key: &str) {
        self.consume_fresh_auto_context(key);
    }

    pub(super) fn clear_device_fresh_auto_context(&self, device_id: &str, socket: Uuid) {
        let Ok(mut state) = self.0.auto_context.lock() else {
            return;
        };
        // Detaching a socket is not evidence that a prompt was sent.
        state
            .fresh
            .retain(|_, entry| entry.device_id != device_id || entry.socket != socket);
    }

    fn auto_context_image_link_bytes(&self, device: &str) -> usize {
        self.files()
            .ok()
            .and_then(|f| f.resources.origin(device).ok())
            .map(|origin| origin.len().saturating_add(110))
            .unwrap_or(rules::IMAGE_LINK_HEADROOM_BYTES)
            .max(rules::IMAGE_LINK_HEADROOM_BYTES)
    }

    fn live_session_check(
        &self,
        device: &str,
        key: &str,
        expected_socket: Uuid,
        require_present: bool,
    ) -> Result<LiveSessionCheck> {
        let links = self.links()?;
        let Some(link) = links.get(device) else {
            return Ok(LiveSessionCheck::Offline);
        };
        if link.socket != expected_socket {
            return Ok(LiveSessionCheck::Offline);
        }
        if !link.installed || !link.ready {
            return Ok(LiveSessionCheck::NotReady);
        }
        match link.sessions.get(key) {
            Some(session) if live_session_disqualified(session) => {
                Ok(LiveSessionCheck::Disqualified)
            }
            Some(session) => Ok(LiveSessionCheck::Ready {
                socket: link.socket,
                generation: link.generations.get(key).copied(),
                live_cwd: session["cwd"].as_str().map(str::to_owned),
            }),
            None if require_present => Ok(LiveSessionCheck::NotReady),
            None => Ok(LiveSessionCheck::Ready {
                socket: link.socket,
                generation: link.generations.get(key).copied(),
                live_cwd: None,
            }),
        }
    }

    async fn auto_context_personal_scope(&self, tx: &mut PgRead, key: &str) -> bool {
        let Some(scope) = self.0.nex_scope.get() else {
            return false;
        };
        matches!(scope.group(tx, key).await, Ok(GroupScope::Personal))
    }

    async fn fetch_first_cli_context(
        &self,
        app: Option<&AppState>,
        ctx: &WorkspaceContext,
        key: &str,
        cwd: &str,
        orig_text: &str,
        remaining: usize,
    ) -> String {
        let started = Instant::now();
        #[cfg(test)]
        if let Some(hook) = self.0.test_auto_context.get() {
            let fut = hook(ctx.clone(), cwd.to_owned(), orig_text.to_owned());
            return match tokio::time::timeout(AUTO_CONTEXT_TIMEOUT, fut).await {
                Ok(text) => text.trim().to_owned(),
                Err(_) => {
                    eprintln!(
                        "[memory-auto-context] timeout session={key} elapsedMs={}",
                        started.elapsed().as_millis()
                    );
                    String::new()
                }
            };
        }
        let Some(state) = app else {
            return String::new();
        };
        match crate::domains::memory::Providers::timeout(
            AUTO_CONTEXT_TIMEOUT,
            crate::domains::memory::first_cli_context(state, ctx, cwd, orig_text, remaining),
        )
        .await
        {
            Ok(text) => text.trim().to_owned(),
            Err(_) => {
                eprintln!(
                    "[memory-auto-context] timeout session={key} elapsedMs={}",
                    started.elapsed().as_millis()
                );
                String::new()
            }
        }
    }

    pub(super) async fn send_direct(
        &self,
        ctx: &WorkspaceContext,
        app: Option<&AppState>,
        source: &str,
        device: &str,
        key: &str,
        reference: &str,
        orig_text: &str,
        call: &Call,
    ) -> Result<Value> {
        let args = json!({"ref": reference, "text": orig_text});
        if !self.links()?.contains_key(device) {
            self.awake(ctx, device, source, call).await?;
        }
        let Some(fresh) = self.fresh_for_send(device, key, Some(ctx)).await? else {
            return self.op(ctx, source, device, "send", args, call).await;
        };
        if rules::is_skippable_control_input(orig_text) {
            return self.op(ctx, source, device, "send", args, call).await;
        }
        if !self.is_private_owner_ctx(ctx) {
            return self
                .op_pinned_inner(
                    ctx,
                    source,
                    (device, None),
                    "send",
                    args,
                    call,
                    Some((key, None)),
                )
                .await;
        }
        let (socket, generation, live_cwd) =
            match self.live_session_check(device, key, fresh.socket, false)? {
                LiveSessionCheck::Offline => return Err(err(CliErrorCode::DeviceOffline)),
                LiveSessionCheck::NotReady => return Err(err(CliErrorCode::Busy)),
                LiveSessionCheck::Disqualified => {
                    self.consume_fresh_auto_context(key);
                    return self.op(ctx, source, device, "send", args, call).await;
                }
                LiveSessionCheck::Ready {
                    socket,
                    generation,
                    live_cwd,
                } => (socket, generation, live_cwd),
            };
        let _flight = match self.try_begin_auto_context_flight(key) {
            Ok(Some(guard)) => guard,
            Ok(None) | Err(_) => return Err(err(CliErrorCode::Busy)),
        };
        if rules::is_sensitive_prompt(orig_text) || rules::contains_memory_context_tag(orig_text) {
            return self
                .op_pinned_inner(
                    ctx,
                    source,
                    (device, Some(socket)),
                    "send",
                    args,
                    call,
                    Some((key, None)),
                )
                .await;
        }
        let Some(remaining) =
            rules::available_context_bytes(orig_text, self.auto_context_image_link_bytes(device))
        else {
            eprintln!("[memory-auto-context] skipped reason=prompt_too_large session={key}");
            return self
                .op_pinned_inner(
                    ctx,
                    source,
                    (device, Some(socket)),
                    "send",
                    args,
                    call,
                    Some((key, None)),
                )
                .await;
        };
        let (session, personal_scope) = {
            let mut read = self.0.store.read(ctx).await?;
            let session = read.cli_auto_context_session(key).await?;
            let personal = if !session.disqualified {
                self.auto_context_personal_scope(&mut read, key).await
            } else {
                false
            };
            (session, personal)
        };
        if session.disqualified || !personal_scope {
            self.consume_fresh_auto_context(key);
            return self.op(ctx, source, device, "send", args, call).await;
        }
        if !session.exists {
            return self.op(ctx, source, device, "send", args, call).await;
        }
        if session.busy_op {
            return Err(err(CliErrorCode::Busy));
        }
        let cwd = resolve_cwd(&session.cwd, live_cwd.as_deref(), &fresh.cwd);
        if cwd.is_empty() || !http::valid_cwd(&cwd) {
            eprintln!("[memory-auto-context] skipped reason=missing_cwd session={key}");
            return self
                .op_pinned_inner(
                    ctx,
                    source,
                    (device, Some(socket)),
                    "send",
                    args,
                    call,
                    Some((key, None)),
                )
                .await;
        }

        let raw_ctx = self
            .fetch_first_cli_context(app, ctx, key, &cwd, orig_text, remaining)
            .await;

        {
            let links = self.links()?;
            let Some(link) = links.get(device).filter(|l| l.socket == socket) else {
                return Err(err(CliErrorCode::DeviceOffline));
            };
            if !self.has_fresh_auto_context(key)
                || (generation.is_some() && link.generations.get(key).copied() != generation)
                || link
                    .sessions
                    .get(key)
                    .is_some_and(live_session_disqualified)
            {
                return Err(err(CliErrorCode::Stopped));
            }
        }
        let prefix = if raw_ctx.is_empty() {
            None
        } else {
            match rules::build_envelope_prefix(&raw_ctx, remaining) {
                Some(p) => Some(p),
                None => {
                    eprintln!("[memory-auto-context] skipped reason=oversize session={key}");
                    None
                }
            }
        };
        self.op_pinned_inner(
            ctx,
            source,
            (device, Some(socket)),
            "send",
            args,
            call,
            Some((key, prefix.as_deref())),
        )
        .await
    }

    pub(super) async fn pump_with_state(
        &self,
        key: &str,
        app: Option<&AppState>,
        caller_ctx: Option<&WorkspaceContext>,
    ) -> Result<()> {
        // Only a changed pending head merits an immediate retry. A second
        // edit yields to the regular queue tick instead of spinning here.
        if self.pump_once(key, app, caller_ctx).await? == ClaimAutoContext::QueueChanged {
            self.pump_once(key, app, caller_ctx).await?;
        }
        Ok(())
    }

    async fn pump_once(
        &self,
        key: &str,
        app: Option<&AppState>,
        caller_ctx: Option<&WorkspaceContext>,
    ) -> Result<ClaimAutoContext> {
        let (d, _) = split(key)?;
        let Some(fresh) = self.fresh_for_send(d, key, caller_ctx).await? else {
            return self.pump_claim_and_dispatch(key, None).await;
        };
        let (socket, generation, live_cwd) =
            match self.live_session_check(d, key, fresh.socket, true)? {
                LiveSessionCheck::Offline | LiveSessionCheck::NotReady => {
                    return Ok(ClaimAutoContext::Preserve);
                }
                LiveSessionCheck::Disqualified => {
                    self.consume_fresh_auto_context(key);
                    return self.pump_claim_and_dispatch(key, None).await;
                }
                LiveSessionCheck::Ready {
                    socket,
                    generation,
                    live_cwd,
                } => (socket, generation, live_cwd),
            };
        let _flight = match self.try_begin_auto_context_flight(key) {
            Ok(Some(guard)) => guard,
            Ok(None) => return Ok(ClaimAutoContext::Preserve),
            Err(mut done) => {
                if caller_ctx.is_some() {
                    let _ = tokio::time::timeout(
                        AUTO_CONTEXT_TIMEOUT + Duration::from_millis(500),
                        done.wait_for(|finished| *finished),
                    )
                    .await;
                }
                return Ok(ClaimAutoContext::Preserve);
            }
        };
        let peek = {
            let mut read = self.0.store.read(&self.0.job).await?;
            let peek = read.cli_auto_context_peek(key, &self.0.cipher).await?;
            if matches!(peek, QueueAutoContextPeek::Candidate(_))
                && !self.auto_context_personal_scope(&mut read, key).await
            {
                QueueAutoContextPeek::Disqualified
            } else {
                peek
            }
        };
        let (candidate, prefix) = match peek {
            QueueAutoContextPeek::Disqualified => {
                self.consume_fresh_auto_context(key);
                return self.pump_claim_and_dispatch(key, None).await;
            }
            QueueAutoContextPeek::NotReady => return Ok(ClaimAutoContext::Preserve),
            QueueAutoContextPeek::SkipEntry(candidate) => (candidate, None),
            QueueAutoContextPeek::Candidate(candidate) => {
                // The inline interrupt handler has no AppState. Let cli.queue
                // handle a plain prompt with access to the memory service.
                if app.is_none() && !rules::is_skippable_control_input(&candidate.raw_text) {
                    return Ok(ClaimAutoContext::Preserve);
                }
                let prefix = self
                    .queued_prefix(
                        key,
                        &candidate,
                        &fresh,
                        live_cwd.as_deref(),
                        app,
                        caller_ctx,
                    )
                    .await;
                (candidate, prefix)
            }
        };
        {
            let links = self.links()?;
            let Some(link) = links.get(d).filter(|l| l.socket == socket && l.ready) else {
                return Ok(ClaimAutoContext::Preserve);
            };
            let Some(session) = link.sessions.get(key) else {
                return Ok(ClaimAutoContext::Preserve);
            };
            if live_session_disqualified(session)
                || (generation.is_some() && link.generations.get(key).copied() != generation)
            {
                self.consume_fresh_auto_context(key);
                return Ok(ClaimAutoContext::Disqualified);
            }
        }
        if !self.has_fresh_auto_context(key) {
            return Ok(ClaimAutoContext::Preserve);
        }
        let prepared = FirstSendPrefix {
            candidate: &candidate,
            prefix: prefix.as_deref(),
        };
        self.pump_claim_and_dispatch(key, Some((socket, &prepared)))
            .await
    }

    async fn queued_prefix(
        &self,
        key: &str,
        candidate: &QueueAutoContextCandidate,
        fresh: &FreshEntry,
        live_cwd: Option<&str>,
        app: Option<&AppState>,
        caller_ctx: Option<&WorkspaceContext>,
    ) -> Option<String> {
        if rules::is_skippable_control_input(&candidate.raw_text)
            || rules::is_sensitive_prompt(&candidate.raw_text)
            || rules::contains_memory_context_tag(&candidate.raw_text)
        {
            return None;
        }
        let remaining = rules::available_context_bytes(
            &candidate.raw_text,
            self.auto_context_image_link_bytes(&fresh.device_id),
        )?;
        let cwd = resolve_cwd(&candidate.cwd, live_cwd, &fresh.cwd);
        if cwd.is_empty() || !http::valid_cwd(&cwd) {
            return None;
        }
        let user_ctx = caller_ctx
            .or_else(|| fresh.queued_ctxs.get(&candidate.entry_id))
            .unwrap_or(&fresh.user_ctx);
        if !self.is_private_owner_ctx(user_ctx)
            || (caller_ctx.is_none() && self.owner(user_ctx, &self.call()).await.is_err())
        {
            return None;
        }
        let raw_ctx = self
            .fetch_first_cli_context(app, user_ctx, key, &cwd, &candidate.raw_text, remaining)
            .await;
        rules::build_envelope_prefix(&raw_ctx, remaining)
    }

    async fn pump_claim_and_dispatch(
        &self,
        key: &str,
        prepared: Option<(Uuid, &FirstSendPrefix<'_>)>,
    ) -> Result<ClaimAutoContext> {
        let (d, _) = split(key)?;
        let (socket, via) = {
            let links = self.links()?;
            let Some(l) = links.get(d).filter(|l| l.ready) else {
                return Ok(ClaimAutoContext::Preserve);
            };
            if prepared.is_some_and(|(socket, _)| socket != l.socket) {
                return Ok(ClaimAutoContext::Preserve);
            }
            (
                l.socket,
                l.sessions
                    .get(key)
                    .and_then(|s| s["sendVia"].as_str())
                    .map(str::to_owned),
            )
        };
        let mut tx = self.write(&self.0.job, &self.call()).await?;
        let (claimed, outcome) = tx
            .cli_claim_with_prefix(
                key,
                socket,
                via.as_deref(),
                &self.0.cipher,
                prepared.map(|(_, check)| check),
            )
            .await?;
        if outcome == ClaimAutoContext::Disqualified {
            self.consume_fresh_auto_context(key);
        }
        if let Some(mut op) = claimed {
            if matches!(op.op.as_str(), "start" | "continue") {
                let links = self.links()?;
                let l = links
                    .get(d)
                    .filter(|l| l.socket == socket && l.ready)
                    .ok_or(err(CliErrorCode::Busy))?;
                launch::validate(&self.0.job, &l.cap, &op.op, &op.args)?;
            } else {
                if !self
                    .links()?
                    .get(d)
                    .is_some_and(|l| l.socket == socket && l.ready && l.sessions.contains_key(key))
                {
                    return Err(err(CliErrorCode::Busy));
                }
                match outcome {
                    ClaimAutoContext::Applied { prefix_len } => {
                        self.deliver_media_with_prefix(&mut tx, d, &mut op.args, prefix_len)
                            .await?;
                    }
                    _ => {
                        self.deliver_media(&mut tx, d, &mut op.args).await?;
                    }
                }
            }
            let dispatched = self.commit_dispatch(tx, op, socket, &self.call()).await;
            if matches!(&dispatched, Ok(()) | Err(CoreError::UnknownEffect))
                && matches!(
                    outcome,
                    ClaimAutoContext::Applied { .. } | ClaimAutoContext::ConsumePlainSend
                )
            {
                self.consume_fresh_auto_context(key);
            }
            dispatched?;
        } else {
            tx.commit().await?;
        }
        Ok(outcome)
    }
}
