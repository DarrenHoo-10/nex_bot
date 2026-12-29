//! D23 owns team policy and intent creation. D25 executes a persisted intent
//! once and only exposes evidence on the independent reconciliation path.
use super::*;
use core_domain::access::WriteFence;
use core_store::postgres::PgRead;

/// Composition root supplies D23 on the same workspace. Every callback runs
/// inside a workflow transaction and must neither open another tx nor do IO
/// outside this database. authorize checks the rendered team envelope, the
/// current run, account and bot/turn ownership against the decrypted intent.
pub trait TeamHooks: TeamReceipts {
    fn team_device_config<'a>(&'a self, tx: &'a mut PgRead, device: &'a str) -> Pending<'a, Value>;
    fn authorize<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        intent: &'a Value,
        action: &'a Value,
        live: &'a Value,
    ) -> Pending<'a, ()>;
    fn team_request_created<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        key: &'a str,
        request: &'a Value,
    ) -> Pending<'a, bool>;
    fn team_approval_held<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        key: &'a str,
        id: &'a str,
    ) -> Pending<'a, bool>;
    fn team_user_input<'a>(&'a self, tx: &'a mut PgWrite, key: &'a str) -> Pending<'a, ()>;
}

impl Hub {
    pub(super) fn team_receipts(&self) -> Option<&dyn TeamReceipts> {
        self.0
            .teams
            .get()
            .map(|hooks| hooks.as_ref() as &dyn TeamReceipts)
    }
    pub fn bind_teams(&self, hooks: Arc<dyn TeamHooks>) -> Result<()> {
        self.0.teams.set(hooks).map_err(|_| CoreError::Conflict)
    }
    pub(super) async fn send_team_config(&self, device: &str, socket: Uuid) -> Result<()> {
        let Some(hooks) = self.0.teams.get() else {
            return Ok(());
        };
        let ready = || {
            self.links().is_ok_and(|links| {
                links
                    .get(device)
                    .is_some_and(|l| l.ready && l.socket == socket && l.cap.has("team"))
            })
        };
        if !ready() {
            return Ok(());
        }
        let config = hooks
            .team_device_config(&mut self.0.store.read(&self.0.job).await?, device)
            .await?;
        if config["type"] != "cli.team.config" || !config["config"].is_object() {
            return Err(CoreError::Invalid);
        }
        if ready() {
            self.frame(device, socket, config)?;
        }
        Ok(())
    }
    /// D04 calls this only for a matching persisted wake receipt. Merely
    /// observing a reconnect is insufficient to confirm an earlier wake.
    pub async fn team_wake_receipt(
        &self,
        tx: &mut PgWrite,
        device: &str,
        socket: Uuid,
        source: &str,
    ) -> Result<bool> {
        use core_store::ReadTx;
        self.check(tx.context())?;
        if !matches!(tx.context().principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        let hooks = self.0.teams.get().ok_or(CoreError::MissingService)?;
        tx.lock_workflow().await?;
        tx.cli_connected(device, socket).await?;
        if !self
            .links()?
            .get(device)
            .is_some_and(|l| l.socket == socket && l.ready)
        {
            return Err(CoreError::Busy);
        }
        let action = json!({"op":"wake","id":source,"deviceId":device});
        if !tx.cli_team_bound(&action).await? {
            return Ok(false);
        }
        tx.cli_bind_team_effect(&action, None, None, true).await?;
        let (kind, id) = source
            .strip_prefix("wake:")
            .map_or(("wake", source), |id| ("wake-start", id));
        hooks.team_receipt_ready(tx, kind, id).await
    }
    // Only D23 entry points wait. Link setup, queue recovery and incoming
    // receipt archival must keep working while a previous boot is reconciled.
    pub(super) fn require_team_recovery(&self, ctx: &WorkspaceContext) -> Result<()> {
        if matches!(ctx.principal(), Principal::Job(_) | Principal::Device(_))
            && self.0.queue_recovered.get().is_none()
        {
            return Err(CoreError::Busy);
        }
        Ok(())
    }

    fn team_context(&self, ctx: &WorkspaceContext) -> Result<()> {
        if ctx.wid() != self.0.job.wid() || ctx.cut_epoch() != self.0.job.cut_epoch() {
            return Err(CoreError::Forbidden);
        }
        if self.0.store.revoked().is_cancelled() {
            return Err(CoreError::Busy);
        }
        if matches!(ctx.principal(), Principal::Device(_)) {
            self.require_team_recovery(ctx)
        } else {
            self.check(ctx)
        }
    }
    /// Synchronous view for D23. Device configuration and all raw snapshots
    /// stay internal. Never forward this value to a device or an HTTP client.
    pub fn team_snapshot(&self, ctx: &WorkspaceContext) -> Result<Value> {
        self.team_context(ctx)?;
        let mut devices = vec![];
        let mut sessions = json!({});
        for (device, link) in self.links()?.iter() {
            devices.push(json!({"id":device,"online":true,"syncing":!link.ready,"generation":link.socket,"engines":link.cap.engines,"accountApi":link.cap.has("accounts")}));
            for (key, s) in &link.sessions {
                let mut v = s.clone();
                v["turn"] = json!(link.turns.get(key).copied().unwrap_or(0));
                v["generation"] = json!(link.socket);
                v["sessionGeneration"] = json!(link.generations.get(key));
                v["online"] = json!(true);
                v["synced"] = json!(link.ready);
                v["managed"] = json!(nex::managed(s));
                sessions[key] = v;
            }
        }
        Ok(json!({"devices":devices,"sessions":sessions}))
    }
    pub(super) fn team_caller(
        &self,
        ctx: &WorkspaceContext,
        socket: Uuid,
        key: &str,
    ) -> Result<Uuid> {
        self.team_context(ctx)?;
        let (d, _) = split(key)?;
        if !matches!(ctx.principal(),Principal::Device(id) if id==d) {
            return Err(CoreError::Forbidden);
        }
        self.nex_stamp(key, socket)
            .map(|s| s.0)
            .ok_or(CoreError::Busy)
    }

    /// generation is captured by the authenticated socket reader, never an
    /// argument parsed from the inbound device frame.
    pub async fn perform_device(
        &self,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        generation: Uuid,
        action: &Value,
    ) -> Result<Value> {
        self.team_context(ctx)?;
        let Principal::Device(d) = ctx.principal() else {
            return Err(CoreError::Forbidden);
        };
        if !self.current(d, generation) {
            return Err(CoreError::Busy);
        }
        self.team_action(ctx, fence, Some(generation), action).await
    }
    pub async fn perform_team(
        &self,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        action: &Value,
    ) -> Result<Value> {
        self.check(ctx)?;
        self.require_team_recovery(ctx)?;
        self.team_action(ctx, fence, None, action).await
    }
    async fn team_action(
        &self,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        socket: Option<Uuid>,
        a: &Value,
    ) -> Result<Value> {
        let hooks = self.0.teams.get().ok_or(CoreError::MissingService)?;
        let c = &self.0.cipher;
        let mut tx = self.0.store.write(ctx, fence).await?;
        tx.lock_workflow().await?;
        let intent = tx.cli_team_intent(a, c).await?;
        let caller = if let Some(socket) = socket {
            let caller = string(&intent["receipt"], "caller")?;
            let stamp = self.team_caller(ctx, socket, caller)?;
            tx.cli_connected(split(caller)?.0, socket).await?;
            Some((socket, caller, stamp))
        } else {
            None
        };
        let recheck = || -> Result<()> {
            if let Some((s, k, g)) = caller
                && self.team_caller(ctx, s, k)? != g
            {
                return Err(CoreError::Busy);
            }
            Ok(())
        };
        let live = self.team_snapshot(ctx)?;
        hooks.authorize(&mut tx, &intent, a, &live).await?;
        recheck()?;
        let kind = string(a, "op")?;
        let id = string(a, "id")?;
        let key = intent["sessionKey"].as_str();
        let mut call = self.call();
        call.deadline = Instant::now() + Duration::from_secs(if kind == "wake" { 60 } else { 85 });
        if tx.cli_team_bound(a).await? {
            let proof = tx.cli_team_evidence(a, c).await?;
            recheck()?;
            return Ok(proof);
        }
        if matches!(kind, "send" | "start") && tx.cli_paused().await? {
            return Err(err(CliErrorCode::Paused));
        }
        match kind {
            "withdraw" => {
                let k = key.ok_or(CoreError::Invalid)?;
                tx.cli_team_withdraw(a, c).await?;
                recheck()?;
                tx.commit().await?;
                let _ = self.publish_queue(k).await;
            }
            "settle-steer" => {
                let k = key.ok_or(CoreError::Invalid)?;
                if !tx.cli_settle_steer(a, c).await? {
                    return Err(CoreError::Conflict);
                }
                tx.cli_bind_team_effect(a, None, Some(string(a, "outboxId")?), true)
                    .await?;
                recheck()?;
                tx.commit().await?;
                let _ = self.publish_queue(k).await;
            }
            "publish-requests" => {
                let k = key.ok_or(CoreError::Invalid)?;
                let request = string(a, "requestId")?;
                if hooks.team_approval_held(&mut tx, k, request).await? {
                    return Err(err(CliErrorCode::Busy));
                }
                tx.cli_hold_request(k, request, false).await?;
                let rows = tx.cli_requests(Some(k), c).await?;
                tx.cli_bind_team_effect(a, None, None, true).await?;
                recheck()?;
                tx.commit().await?;
                self.emit(json!({"type":"requests","key":k,"requests":rows}));
            }
            "wake" => {
                let device = string(a, "deviceId")?;
                if !device_id(device) || a["timeoutMs"] != 60000 {
                    return Err(CoreError::Invalid);
                }
                tx.cli_bind_team_effect(a, None, None, false).await?;
                recheck()?;
                tx.commit().await?;
                if !self.links()?.get(device).is_some_and(|l| l.ready) {
                    // The locked team intent and caller generation were verified
                    // above. Only the workspace job may wake the destination.
                    self.0.ext.wake(&self.0.job, id, device, &call).await?;
                    loop {
                        call.check()?;
                        if self.links()?.get(device).is_some_and(|l| l.ready) {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
                recheck()?;
                let socket = self
                    .links()?
                    .get(device)
                    .filter(|l| l.ready)
                    .ok_or(CoreError::UnknownEffect)?
                    .socket;
                self.0
                    .store
                    .register_result(ctx, fence, &TeamWake { action: a, socket })
                    .await?;
            }
            "send" | "start" | "stop" | "approve" => {
                let device = if let Some(k) = key {
                    split(k)?.0
                } else {
                    string(a, "deviceId")?
                };
                let (target, via, cap, turn) = {
                    let links = self.links()?;
                    let l = links
                        .get(device)
                        .filter(|l| l.ready && l.installed)
                        .ok_or(err(CliErrorCode::DeviceOffline))?;
                    let s = if let Some(k) = key {
                        let s = l
                            .sessions
                            .get(k)
                            .filter(|s| s["hidden"] != true && s["archived"] != true)
                            .ok_or(CoreError::NotFound)?;
                        if live["sessions"][k]["sessionGeneration"] != json!(l.generations.get(k))
                            || live["sessions"][k]["generation"] != json!(l.socket)
                            || s["accountId"] != live["sessions"][k]["accountId"]
                            || live["sessions"][k]["turn"] != l.turns.get(k).copied().unwrap_or(0)
                        {
                            return Err(err(CliErrorCode::Busy));
                        }
                        s
                    } else {
                        if !live["devices"].as_array().is_some_and(|ds| {
                            ds.iter()
                                .any(|d| d["id"] == device && d["generation"] == json!(l.socket))
                        }) {
                            return Err(err(CliErrorCode::Busy));
                        }
                        &Value::Null
                    };
                    (
                        l.socket,
                        s["sendVia"].as_str().map(str::to_owned),
                        l.cap.clone(),
                        key.and_then(|k| l.turns.get(k)).copied().unwrap_or(0),
                    )
                };
                tx.cli_connected(device, target).await?;
                let dispatch = if kind == "send" {
                    let k = key.ok_or(CoreError::Invalid)?;
                    let mut body = a["body"].clone();
                    body["actor"] = a["actor"].clone();
                    // A later generic pump would bypass the D23 assignment and
                    // bot turn checks. Re-admission belongs to D23 alone.
                    body["noQueueFallback"] = json!(true);
                    let (entry, created) = tx.cli_submit_once(k, &body, c).await?;
                    let outbox = string(&entry, "messageId")?;
                    // Existing entries are evidence, never an instruction to resend.
                    if !created
                        || entry["operationId"].is_string()
                        || entry["status"] != "pending"
                        || entry["version"] != 1
                    {
                        return Err(CoreError::UnknownEffect);
                    }
                    let mut op = tx
                        .cli_claim_for(k, target, via.as_deref(), c, Some(outbox))
                        .await?
                        .ok_or(err(CliErrorCode::Busy))?;
                    if !matches!(op.op.as_str(), "send" | "steer") {
                        return Err(err(CliErrorCode::Busy));
                    }
                    self.deliver_media(&mut tx, device, &mut op.args).await?;
                    tx.cli_bind_team_effect(a, Some(&op.id), Some(outbox), false)
                        .await?;
                    op
                } else {
                    let (op, mut args) = match kind {
                        "start" => ("start", a["args"].clone()),
                        "approve" => {
                            let request = string(a, "requestId")?;
                            let card = tx.cli_card(request, c).await?;
                            if card["key"] != intent["sessionKey"]
                                || card["tool"] != intent["tool"]
                                || card["kind"] != "permission"
                            {
                                return Err(CoreError::Conflict);
                            }
                            let mut answer = json!({"id":request,"decision":a["decision"],"always":a["always"]==true});
                            if let Some(reason) = a["reason"].as_str() {
                                answer["message"] = json!(reason);
                            }
                            ("answer", answer::native_answer(&card, &answer)?.0)
                        }
                        _ => {
                            let k = key.ok_or(CoreError::Invalid)?;
                            if a["withdrawTeamOutbox"] == true {
                                tx.cli_withdraw_team_pending(k, c).await?;
                            }
                            ("stop_session", json!({"ref":split(k)?.1,"force":false}))
                        }
                    };
                    launch::validate(ctx, &cap, op, &args)?;
                    let timeout = timeout_ms(op);
                    let req = Operation {
                        source: &format!("team:{op}:{id}"),
                        actor: a["actor"].as_str().unwrap_or("team"),
                        device,
                        op,
                        args: &args,
                        socket: target,
                        timeout,
                        via: via.as_deref(),
                    };
                    let Reservation::New(op_id) = tx.cli_reserve(&req, c).await? else {
                        return Err(CoreError::UnknownEffect);
                    };
                    tx.cli_bind_team_effect(a, Some(&op_id), None, false)
                        .await?;
                    if op == "start"
                        && let Some(o) = args.as_object_mut()
                    {
                        o.remove("parentId");
                    }
                    Dispatch {
                        device: device.into(),
                        id: op_id,
                        op: op.into(),
                        args,
                        timeout,
                    }
                };
                recheck()?;
                if !self.links()?.get(device).is_some_and(|l| {
                    l.socket == target
                        && l.ready
                        && key.is_none_or(|k| {
                            l.sessions.get(k).is_some_and(|s| {
                                l.turns.get(k).copied().unwrap_or(0) == turn
                                    && s["accountId"] == live["sessions"][k]["accountId"]
                                    && live["sessions"][k]["sessionGeneration"]
                                        == json!(l.generations.get(k))
                            })
                        })
                }) {
                    return Err(err(CliErrorCode::Busy));
                }
                let notify = self.0.receipts.subscribe();
                let op = dispatch.id.clone();
                let timeout = dispatch.timeout;
                self.commit_dispatch(tx, dispatch, target, &call).await?;
                if let Some(k) = key {
                    let _ = self.publish_queue(k).await;
                }
                // Resolve the outcome from the durable binding, never the
                // waiter's transport error or the current device directory.
                let _ = self
                    .wait_op(ctx, (device, target), &op, timeout, &call, notify)
                    .await;
                if !self.current(device, target) {
                    return Err(CoreError::UnknownEffect);
                }
            }
            _ => return Err(CoreError::Invalid),
        }
        self.0.store.validate(ctx, fence).await?;
        let result = self
            .0
            .store
            .read(ctx)
            .await?
            .cli_team_evidence(a, c)
            .await?;
        recheck()?;
        Ok(result)
    }

    pub async fn reconcile_team(&self, ctx: &WorkspaceContext, a: &Value) -> Result<Value> {
        self.require_team_recovery(ctx)?;
        self.check(ctx)?;
        let mut read = self.0.store.read(ctx).await?;
        let mut result = read.cli_team_evidence(a, &self.0.cipher).await?;
        if a["op"] == "send"
            && a["dispatchId"].is_null()
            && result["status"] == "unknown"
            && let Some(request) = read.cli_legacy_team_request(a, &self.0.cipher).await?
        {
            drop(read);
            result = self
                .team_receipt(
                    ctx,
                    string(a, "key")?,
                    &request,
                    string(a, "actor")?,
                    &self.call(),
                )
                .await?;
            result["sourceKey"] = a["id"].clone();
            result["deleted"] = json!(false);
        }
        Ok(result)
    }
}
