//! Device capabilities and directory rows are evidence, never authority by
//! themselves. The D24 router asks for fresh facts before each disclosure.
use super::*;
use core_domain::{
    domains::cli_environment::calls::{
        Command, Confirmation, Family, GroupScope, Live, LiveSessions,
    },
    legacy_digest::hash,
};
use core_store::postgres::PgRead;
use tokio::sync::oneshot;

pub(super) struct Waiter {
    pub(super) card: NexApproval,
    project: Option<String>,
    group: GroupScope,
    restricted: bool,
    decision: Mutex<Option<oneshot::Sender<bool>>>,
}
pub(super) type Cards = Mutex<HashMap<String, Arc<Waiter>>>;
pub(super) type Scope = OnceLock<Arc<dyn NexScope<PgRead>>>;

struct Registration<'a> {
    hub: &'a Hub,
    id: String,
    key: String,
    armed: bool,
}
impl Drop for Registration<'_> {
    fn drop(&mut self) {
        if let Ok(mut entries) = self.hub.0.cards.lock() {
            entries.remove(&self.id);
        }
        if self.armed
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            let hub = self.hub.clone();
            let id = self.id.clone();
            let key = self.key.clone();
            rt.spawn(async move {
                let _ = hub.close_card(&id, &key, "gone").await;
            });
        }
    }
}
pub(super) fn managed(s: &Value) -> bool {
    s["state"] != "stopped"
        && s["archived"] != true
        && (s["liveIn"] == "nexbot"
            || s["liveIn"] == "background"
                && matches!(
                    (s["engine"].as_str(), s["sendVia"].as_str()),
                    (Some("pi"), Some("rpc")) | (Some("agy"), Some("acp"))
                ))
}

impl Link {
    pub(super) fn observe(&mut self, key: &str, s: &Value) {
        // Terminal sessions may receive binary permissions without being
        // eligible to issue nex commands. Never grant a managed generation here.
        if s["state"] == "stopped" || s["archived"] == true || s["hidden"] == true {
            self.review_generations.remove(key);
        } else {
            if self.sessions.get(key).is_some_and(|old| {
                ["terminal", "permissions", "cwd", "accountId", "liveIn"]
                    .iter()
                    .any(|k| old[*k] != s[*k])
            }) {
                self.review_generations.remove(key);
            }
            self.review_generations
                .entry(key.into())
                .or_insert_with(Uuid::new_v4);
        }
        if managed(s) {
            self.generations
                .entry(key.into())
                .or_insert_with(Uuid::new_v4);
        } else {
            self.generations.remove(key);
        }
    }
}
impl Hub {
    pub fn bind_nex_scope(&self, scope: Arc<dyn NexScope<PgRead>>) -> Result<()> {
        self.0.nex_scope.set(scope).map_err(|_| CoreError::Conflict)
    }
    pub(super) fn nex_stamp(&self, key: &str, socket: Uuid) -> Option<(Uuid, String, String)> {
        let (device, _) = session_key(key)?;
        let links = self.links().ok()?;
        let l = links
            .get(device)
            .filter(|l| l.socket == socket && l.ready)?;
        let s = l.sessions.get(key).filter(|s| managed(s))?;
        Some((
            *l.generations.get(key)?,
            s["liveIn"].as_str()?.to_owned(),
            s["sendVia"].as_str().unwrap_or_default().to_owned(),
        ))
    }
    fn nex_context(&self, ctx: &WorkspaceContext, key: &str) -> Result<()> {
        let (d, _) = split(key)?;
        if ctx.wid() != self.0.job.wid()
            || ctx.cut_epoch() != self.0.job.cut_epoch()
            || self.0.store.revoked().is_cancelled()
        {
            return Err(CoreError::Forbidden);
        }
        match ctx.principal() {
            Principal::Device(id) if id == d => Ok(()),
            Principal::Job(_) => Ok(()),
            _ => Err(CoreError::Forbidden),
        }
    }
    async fn nex_live(
        &self,
        ctx: &WorkspaceContext,
        key: &str,
        socket: Uuid,
    ) -> Result<Option<Live>> {
        self.nex_context(ctx, key)?;
        let Some(stamp) = self.nex_stamp(key, socket) else {
            return Ok(None);
        };
        let (device, _) = split(key)?;
        let mut tx = self.0.store.read(ctx).await?;
        let Some(row) = tx.cli_nex_session(key, socket).await? else {
            return Ok(None);
        };
        let scope = self.0.nex_scope.get().ok_or(CoreError::MissingService)?;
        let group = scope.group(&mut tx, key).await?;
        let project = scope
            .project(&mut tx, device, &row.cwd, row.repo_root.as_deref())
            .await?;
        if self.nex_stamp(key, socket).as_ref() != Some(&stamp) || row.live_in != stamp.1 {
            return Ok(None);
        }
        let live = Live {
            key: key.into(),
            group,
            project,
            socket,
            generation: stamp.0,
            live_in: stamp.1,
            via: stamp.2,
            stopped: false,
            started_or_continued: true,
        };
        Ok(live.allows(key, socket).then_some(live))
    }
    async fn close_card(&self, id: &str, key: &str, by: &str) -> Result<()> {
        let mut tx = self.write(&self.0.job, &self.call()).await?;
        if tx.cli_close_nex_card(id, by).await? {
            tx.commit().await?;
            self.emit(json!({"type":"request.resolved","id":id,"key":key,"by":by}));
            self.overview_remove_cli_request(key, id).await;
        }
        Ok(())
    }
    pub(super) fn get_card(&self, id: &str) -> Result<Option<Arc<Waiter>>> {
        Ok(self
            .0
            .cards
            .lock()
            .map_err(|_| CoreError::Internal)?
            .get(id)
            .cloned())
    }
    /// Called only from the authenticated owner route. A device-generated
    /// resolution must never satisfy a permission card or wake its waiter.
    pub(super) async fn answer_nex(
        &self,
        ctx: &WorkspaceContext,
        b: &Value,
        call: &Call,
    ) -> Result<Option<Value>> {
        let id = string(b, "id")?;
        let Some(waiter) = self.get_card(id)? else {
            return Ok(None);
        };
        if !matches!(ctx.principal(), Principal::User(_)) {
            return Err(CoreError::Forbidden);
        }
        if waiter.card.tool == SESSION_MESSAGE_TOOL
            && (b["always"] == true || !b["answers"].is_null())
        {
            return Err(CoreError::Invalid);
        }
        let allow = match string(b, "decision")? {
            "allow" => true,
            "deny" => false,
            _ => return Err(CoreError::Invalid),
        };
        if let Some(key) = b["key"].as_str()
            && key != waiter.card.key
        {
            return Err(CoreError::Conflict);
        }
        let card = &waiter.card;

        if allow
            && !self
                .nex_live(&self.0.job, &card.key, card.socket)
                .await?
                .is_some_and(|live| {
                    live.generation == card.generation
                        && (!waiter.restricted
                            || (live.project == waiter.project && live.group == waiter.group))
                })
        {
            return Err(CoreError::Conflict);
        }
        self.commit_choice(self.write(ctx, call).await?, &waiter, allow)
            .await?;
        Ok(Some(json!({"outcome":"ok"})))
    }
    pub(super) async fn commit_choice(
        &self,
        mut tx: PgWrite,
        waiter: &Waiter,
        allow: bool,
    ) -> Result<()> {
        // Taking the sender elects the single decision owner. The mutex
        // protects only this handoff, never a database or channel wait.
        let send = waiter
            .decision
            .lock()
            .map_err(|_| CoreError::Internal)?
            .take()
            .ok_or(CoreError::Conflict)?;
        let card = &waiter.card;
        let id = &card.id;
        tx.cli_decide_nex_card(card, allow, &self.0.cipher).await?;
        if !self.card_current(card) {
            return Err(CoreError::Conflict);
        }
        tx.commit().await?;
        let _ = send.send(allow);
        self.emit(json!({"type":"request.resolved","key":card.key,"id":id,"by":"nexbot"}));
        self.overview_remove_cli_request(&card.key, id).await;
        Ok(())
    }
    fn card_current(&self, card: &NexApproval) -> bool {
        self.is_current(&card.key, card.socket, card.generation)
    }
    async fn confirm_nex(
        &self,
        ctx: &WorkspaceContext,
        live: &Live,
        input: Confirmation<'_>,
        call: &Call,
    ) -> Result<bool> {
        self.nex_context(ctx, &live.key)?;
        if call.cancel.is_cancelled() {
            return Err(CoreError::Busy);
        }
        if call.deadline <= Instant::now() {
            return Err(CoreError::Timeout);
        }
        let same = self
            .nex_live(ctx, &live.key, live.socket)
            .await?
            .is_some_and(|now| {
                now.generation == live.generation
                    && now.project == live.project
                    && now.group == live.group
            });
        if !same {
            return Err(CoreError::Busy);
        }
        let p = input.preview;
        let family = input.command.family();
        if matches!(family, Family::Memory | Family::Kb)
            && matches!(live.group, GroupScope::External | GroupScope::Deleted)
        {
            return Err(CoreError::Forbidden);
        }
        if !valid_tool(input.command, input.tool)
            || input.receipt.is_empty()
            || p.id.trim().is_empty()
            || p.version < 0
        {
            return Err(CoreError::Invalid);
        }
        let id = Uuid::new_v4().to_string();
        let binding = hash(
            &json!([
                ctx.wid(),
                live.socket,
                live.generation,
                live.key,
                input.tool,
                input.command.wire_name(),
                input.receipt,
                input.digest.bytes(),
                p.id,
                p.version,
                p.snapshot
            ])
            .to_string(),
        );
        let now = Instant::now();
        let until = call.deadline.min(now + Duration::from_secs(540));
        let ttl = until.saturating_duration_since(now).as_millis() as i64;
        if ttl == 0 {
            return Err(CoreError::Timeout);
        }
        let expires = now_ms() + ttl;
        let card = NexApproval {
            id: id.clone(),
            key: live.key.clone(),
            socket: live.socket,
            generation: live.generation,
            tool: input.tool,
            receipt: input.receipt.into(),
            digest: input.digest,
            binding,
            expires,
        };
        self.await_nex_card(
            live,
            card,
            (&p.summary, &p.detail),
            matches!(family, Family::Memory | Family::Kb),
            call,
            until,
        )
        .await
    }

    /// All Core-managed prompts share the same authenticated owner decision,
    /// expiry, restart recovery and disconnect cleanup.
    pub(super) async fn await_nex_card(
        &self,
        live: &Live,
        card: NexApproval,
        preview: (&str, &str),
        restricted: bool,
        call: &Call,
        until: Instant,
    ) -> Result<bool> {
        let id = card.id.clone();
        let expires = card.expires;
        let mut changes = self.0.receipts.subscribe();
        let (send, mut rx) = oneshot::channel();
        let waiter = Arc::new(Waiter {
            card,
            project: live.project.clone(),
            group: live.group,
            restricted,
            decision: Mutex::new(Some(send)),
        });
        let mut tx = self.write(&self.0.job, call).await?;
        tx.cli_open_nex_card(&waiter.card, preview.0, preview.1, &self.0.cipher)
            .await?;
        if !self.card_current(&waiter.card) {
            return Err(CoreError::Busy);
        }
        {
            let mut cards = self.0.cards.lock().map_err(|_| CoreError::Internal)?;
            if waiter.card.tool == SESSION_MESSAGE_TOOL
                && cards.values().any(|pending| {
                    pending.card.tool == SESSION_MESSAGE_TOOL && pending.card.key == live.key
                })
            {
                return Err(CoreError::Busy);
            }
            cards.insert(id.clone(), waiter.clone());
        }
        let mut registration = Registration {
            hub: self,
            id: id.clone(),
            key: live.key.clone(),
            armed: true,
        };
        tx.commit().await?;
        let requests = self
            .0
            .store
            .read(&self.0.job)
            .await?
            .cli_requests(Some(&live.key), &self.0.cipher)
            .await?;
        self.emit(json!({"type":"requests","key":live.key,"requests":requests}));
        self.overview_add_cli_request(&live.key, &id, expires).await;
        let revoked = self.0.store.revoked();
        let failure = loop {
            if !self.card_current(&waiter.card) {
                break CoreError::Busy;
            }
            tokio::select! {
                answer=&mut rx=>{
                    // An aborted decision drops its sender. Keep the card
                    // cleanup armed unless the database commit succeeded.
                    let answer = answer.map_err(|_|CoreError::Busy)?;
                    registration.armed=false;
                    return Ok(answer)
                },
                _=revoked.cancelled()=>break CoreError::Busy,
                _=call.cancel.cancelled()=>break CoreError::Busy,
                _=tokio::time::sleep_until(until)=>break CoreError::Timeout,
                _=changes.changed()=>{}
            }
        };
        let cancelled = waiter
            .decision
            .lock()
            .map_err(|_| CoreError::Internal)?
            .take();
        // If an answer already won, observe its commit outside the mutex.
        if cancelled.is_none()
            && let Ok(answer) = rx.await
        {
            registration.armed = false;
            return Ok(answer);
        }
        drop(cancelled);
        self.close_card(
            &id,
            &live.key,
            if failure == CoreError::Timeout {
                "timeout"
            } else {
                "gone"
            },
        )
        .await?;
        registration.armed = false;
        Err(failure)
    }
}

fn valid_tool(command: Command, tool: &str) -> bool {
    match (command.family(), command.wire_name()) {
        (Family::Secret, "put" | "delete") => tool == "nexbot:secret:confirm",
        (Family::Todo, "delete") => tool == "nexbot:todo:confirm",
        (Family::Memory, "delete" | "forget") => tool == "nexbot:memory:confirm",
        (Family::Kb, "delete") => tool == "nexbot:kb:confirm",
        _ => false,
    }
}
impl LiveSessions for Hub {
    fn is_current(&self, key: &str, socket: Uuid, generation: Uuid) -> bool {
        self.nex_stamp(key, socket)
            .is_some_and(|(current, _, _)| current == generation)
    }

    fn lookup<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        key: &'a str,
        socket: Uuid,
    ) -> Pending<'a, Option<Live>> {
        Box::pin(self.nex_live(ctx, key, socket))
    }
    fn confirm<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a Live,
        card: Confirmation<'a>,
        call: &'a Call,
    ) -> Pending<'a, bool> {
        Box::pin(self.confirm_nex(ctx, live, card, call))
    }
}
