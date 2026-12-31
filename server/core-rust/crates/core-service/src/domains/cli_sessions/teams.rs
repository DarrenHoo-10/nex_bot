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
    fn team_runs_snapshot<'a>(&'a self, _tx: &'a mut PgRead) -> Pending<'a, Option<Vec<Value>>> {
        Box::pin(async { Ok(None) })
    }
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
            let needs_upgrade = !link.cap.has("team") || !link.cap.has("permissions");
            let name = if link.meta.name.is_empty() {
                device.as_str()
            } else {
                link.meta.name.as_str()
            };
            let mut entry = json!({
                "id": device,
                "name": name,
                "platform": link.meta.platform,
                "status": "online",
                "online": true,
                "syncing": !link.ready,
                "generation": link.socket,
                "engines": link.cap.engines,
                "team": link.cap.has("team"),
                "teamResumeV1": link.cap.has("teamResumeV1"),
                "workerHistoryV1": link.cap.has("workerHistoryV1"),
                "accountApi": link.cap.has("accountApi") || link.cap.has("accounts"),
                "catalogs": link.meta.catalogs,
                "accounts": link.meta.accounts,
                "accountCatalogs": link.meta.account_catalogs,
            });
            if needs_upgrade {
                entry["needsUpgrade"] = json!(true);
            }
            devices.push(entry);
            for (key, s) in &link.sessions {
                let mut v = s.clone();
                if let Some(id) = link.meta.team_bindings.get(key) {
                    v["teamBindingId"] = json!(id);
                }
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

    pub(super) async fn refresh_device_meta(&self, d: &str, socket: Uuid) {
        let Ok(mut read) = self.0.store.read(&self.0.job).await else {
            return;
        };
        let meta = if let Ok(g) = self.gateway() {
            read.devices(&g.owner, Some(d))
                .await
                .ok()
                .and_then(|mut list| list.pop())
                .map(|dev| (dev.name, dev.platform))
        } else {
            None
        };
        let accounts = read.cli_accounts(d).await.ok();
        drop(read);
        if let Ok(mut links) = self.links()
            && let Some(link) = links.get_mut(d).filter(|l| l.socket == socket)
        {
            if let Some((name, platform)) = meta {
                link.meta.name = name;
                link.meta.platform = platform;
            }
            if let Some(rows) = accounts {
                link.meta.accounts = format_team_accounts(&rows);
            }
        }
    }

    pub(super) fn update_link_accounts(&self, device: &str, rows: &[Value]) {
        let formatted = format_team_accounts(rows);
        if let Ok(mut links) = self.links()
            && let Some(link) = links.get_mut(device)
        {
            let ids: std::collections::HashSet<&str> =
                formatted.iter().filter_map(|a| a["id"].as_str()).collect();
            link.meta
                .account_catalogs
                .retain(|id, _| ids.contains(id.as_str()));
            link.meta.accounts = formatted;
        }
    }

    pub(super) fn cache_model_catalog(
        &self,
        device: &str,
        socket: Uuid,
        engine: &str,
        account_id: Option<&str>,
        result: &Value,
    ) {
        if !result.is_object() {
            return;
        }
        if let Ok(mut links) = self.links()
            && let Some(link) = links.get_mut(device).filter(|l| l.socket == socket)
        {
            if let Some(account_id) = account_id {
                link.meta
                    .account_catalogs
                    .insert(account_id.to_owned(), result.clone());
            } else {
                link.meta.catalogs.insert(engine.to_owned(), result.clone());
            }
        }
    }

    /// Async enrichment for `cli.team.call` outside any DB write transaction:
    /// refreshes `name`/`platform`/offline wakeable devices/`accounts` from a
    /// short read tx, and fetches live `models` catalogs on demand for commands
    /// that resolve or list models. Never holds `links` across `.await`.
    pub(crate) async fn enrich_team_snapshot(
        &self,
        ctx: &WorkspaceContext,
        call: &core_wire::domains::teams::TeamCall,
        facts: &mut core_domain::domains::teams::Snapshot,
    ) -> Result<()> {
        let cmd = call.command.as_str();
        if !matches!(
            cmd,
            "devices" | "wake" | "models" | "agents" | "start" | "decide" | "handoff"
        ) {
            return Ok(());
        }
        let online_ids: Vec<String> = facts
            .devices
            .iter()
            .filter(|d| d["online"] == true)
            .filter_map(|d| d["id"].as_str().map(str::to_owned))
            .collect();
        let need_accounts = matches!(cmd, "models" | "agents" | "start" | "handoff");
        let (bound_devices, wake_map, accounts_map) = {
            let mut read = self.0.store.read(ctx).await?;
            let bound = if let Ok(g) = self.gateway() {
                read.devices(&g.owner, None).await?
            } else {
                Vec::new()
            };
            let offline_ids: Vec<String> = bound
                .iter()
                .filter(|d| {
                    d.status == "bound"
                        && d.platform != "android"
                        && !online_ids.iter().any(|id| id == &d.id)
                })
                .map(|d| d.id.clone())
                .collect();
            let wake = if !offline_ids.is_empty()
                && matches!(cmd, "devices" | "wake" | "start" | "models" | "agents")
                && let Ok(g) = self.gateway()
            {
                g.ports
                    .wake
                    .info(&mut read, &offline_ids)
                    .await
                    .unwrap_or_default()
            } else {
                HashMap::new()
            };
            let mut accounts_map = HashMap::new();
            if need_accounts {
                for dev_id in &online_ids {
                    if let Ok(rows) = read.cli_accounts(dev_id).await {
                        accounts_map.insert(dev_id.clone(), format_team_accounts(&rows));
                    }
                }
            }
            (bound, wake, accounts_map)
        };
        let bound_by_id: HashMap<&str, &core_store::domains::devices::Device> = bound_devices
            .iter()
            .filter(|d| d.status == "bound")
            .map(|d| (d.id.as_str(), d))
            .collect();
        for d in &mut facts.devices {
            let Some(dev_id) = d["id"].as_str().map(str::to_owned) else {
                continue;
            };
            if let Some(row) = bound_by_id.get(dev_id.as_str()) {
                d["name"] = json!(row.name);
                d["platform"] = json!(row.platform);
            }
            if let Some(accounts) = accounts_map.get(&dev_id) {
                d["accounts"] = json!(accounts);
            }
        }
        if let Ok(mut links) = self.links() {
            for (dev_id, link) in links.iter_mut() {
                if let Some(row) = bound_by_id.get(dev_id.as_str()) {
                    link.meta.name = row.name.clone();
                    link.meta.platform = row.platform.clone();
                }
                if let Some(accounts) = accounts_map.get(dev_id) {
                    link.meta.accounts = accounts.clone();
                }
            }
        }
        if matches!(cmd, "devices" | "wake" | "start" | "models" | "agents") {
            for dev in bound_devices
                .iter()
                .filter(|d| d.status == "bound" && d.platform != "android")
            {
                if facts.devices.iter().any(|d| d["id"] == dev.id) {
                    continue;
                }
                let wake = wake_map.get(&dev.id);
                let wakeable = wake.is_some_and(|w| w.wakeable);
                let mut row = json!({
                    "id": dev.id,
                    "name": dev.name,
                    "platform": dev.platform,
                    "status": if wakeable { "sleeping" } else { "offline" },
                    "online": false,
                    "syncing": false,
                    "wakeable": wakeable,
                    "engines": [],
                });
                if let Some(w) = wake {
                    row["wakeState"] = json!(w.wake_state);
                }
                facts.devices.push(row);
            }
        }
        let targets = model_fetch_targets(cmd, &call.args, facts);
        if targets.is_empty() {
            return Ok(());
        }
        let fetches = targets
            .into_iter()
            .map(|(dev_id, engine, account_id)| async move {
                let link_info = self.links().ok().and_then(|links| {
                    let l = links.get(&dev_id)?;
                    (l.ready && l.cap.has("models") && l.cap.engines.iter().any(|e| e == &engine))
                        .then_some((l.socket, l.cap.has("accounts")))
                });
                let (socket, has_accounts) = link_info?;
                let mut args = json!({"engine": engine});
                if has_accounts && let Some(ref acc) = account_id {
                    args["accountId"] = json!(acc);
                }
                let query_call = Call {
                    cancel: self.0.store.revoked(),
                    deadline: Instant::now() + Duration::from_secs(10),
                };
                let catalog = self
                    .query_op(&dev_id, socket, "models", args, &query_call)
                    .await
                    .ok()?;
                Some((dev_id, engine, account_id, catalog))
            });
        for item in futures_util::future::join_all(fetches)
            .await
            .into_iter()
            .flatten()
        {
            let (dev_id, engine, account_id, catalog) = item;
            if let Some(d) = facts.devices.iter_mut().find(|d| d["id"] == dev_id) {
                if let Some(acc) = account_id {
                    if !d["accountCatalogs"].is_object() {
                        d["accountCatalogs"] = json!({});
                    }
                    d["accountCatalogs"][acc] = catalog;
                } else {
                    if !d["catalogs"].is_object() {
                        d["catalogs"] = json!({});
                    }
                    d["catalogs"][engine] = catalog;
                }
            }
        }
        Ok(())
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
        match hooks.authorize(&mut tx, &intent, a, &live).await {
            Ok(()) => {}
            // A changed assignment can invalidate a leased start between
            // staging and dispatch. Persist the producer's refusal, never
            // infer non-execution from a later lookup or transport error.
            Err(CoreError::Forbidden)
                if a["op"] == "start"
                    && matches!(ctx.principal(), Principal::Device(_) | Principal::Job(_)) =>
            {
                recheck()?;
                let denied = tx.cli_reject_team_start(a, &live, c).await?;
                recheck()?;
                tx.commit().await?;
                return Ok(denied);
            }
            Err(e) => return Err(e),
        }
        recheck()?;
        let kind = string(a, "op")?;
        let id = string(a, "id")?;
        // A resumed start is already tied to a known session. Pin its
        // account, turn and generation through the same checks as a send.
        let resume = if kind == "start" {
            team_resume(&a["args"])?
        } else {
            None
        };
        let resume_key = if let Some(r) = &resume {
            Some(format!("{}:{}", string(a, "deviceId")?, r.reference))
        } else {
            None
        };
        let key = resume_key
            .as_deref()
            .or_else(|| intent["sessionKey"].as_str());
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
        if let (Some(resume), Some(k)) = (&resume, key) {
            let session = &live["sessions"][k];
            if session["lastActivityAt"] != resume.checkpoint_at
                || session["accountId"] != a["args"]["accountId"]
                || session["busy"] == true
                || session["writerUnknown"] == true
                || session["teamBindingId"] == resume.binding_id
                || !matches!(session["state"].as_str(), Some("idle" | "stopped"))
                || session["hidden"] == true
                || session["archived"] == true
            {
                return Ok(
                    json!({"ok":false,"code":"busy","error":"原会话状态已变化，操作尚未发出"}),
                );
            }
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
                self.overview_mark_requests_dirty();
                self.sync_overview_best_effort(&self.0.job).await;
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
                            ("stop_session", json!({"ref":split(k)?.1,"force":a["force"]==true}))
                        }
                    };
                    if op == "start" {
                        if a["deviceId"] != device {
                            return Err(CoreError::Forbidden);
                        }
                        launch::validate_team_start(ctx, &cap, &args)?;
                    } else {
                        launch::validate(ctx, &cap, op, &args)?;
                    }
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
                    let op_id = match tx.cli_reserve(&req, c).await {
                        Ok(Reservation::New(id)) => id,
                        Ok(Reservation::Replay(_)) => return Err(CoreError::UnknownEffect),
                        Err(CoreError::Cli {
                            code: CliErrorCode::Busy,
                            ..
                        }) if resume.is_some() => {
                            return Ok(
                                json!({"ok":false,"code":"busy","error":"原工作台不可用，操作尚未发出"}),
                            );
                        }
                        Err(e) => return Err(e),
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
                                    && resume.as_ref().is_none_or(|r| {
                                        // Stopped sessions have no managed generation.
                                        l.meta.team_bindings.get(k).map(String::as_str)
                                            == live["sessions"][k]["teamBindingId"].as_str()
                                            && s["lastActivityAt"] == r.checkpoint_at
                                            && s["state"] == live["sessions"][k]["state"]
                                    })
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
                if let Some(k) = key
                    && resume.is_none()
                {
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

fn format_team_accounts(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .map(|row| {
            let mut out = json!({
                "id": row["id"],
                "engine": row["engine"],
                "name": row["name"],
                "isDefault": row["isDefault"] == true,
                "team": row["team"] == true,
            });
            if let Some(status) = row["status"].as_str() {
                out["status"] = json!(status);
            }
            if let Some(weekly) = row.get("weekly").filter(|v| v.as_array().is_some_and(|a| !a.is_empty())) {
                out["weekly"] = weekly.clone();
            }
            if let Some(api) = row.get("api").and_then(Value::as_object) {
                if let Some(host) = api
                    .get("baseUrl")
                    .and_then(Value::as_str)
                    .and_then(|raw| reqwest::Url::parse(raw).ok())
                    .and_then(|url| {
                        let host = url.host_str()?;
                        if host.is_empty() {
                            return None;
                        }
                        Some(match url.port() {
                            Some(port) => format!("{host}:{port}"),
                            None => host.to_owned(),
                        })
                    })
                {
                    out["apiHost"] = json!(host);
                }
                if let Some(model) = api
                    .get("model")
                    .and_then(Value::as_str)
                    .filter(|m| !m.is_empty())
                {
                    out["model"] = json!(model);
                }
            }
            out
        })
        .collect()
}

fn resolve_online_device<'a>(
    facts: &'a core_domain::domains::teams::Snapshot,
    selector: Option<&Value>,
) -> Option<&'a Value> {
    let eligible =
        |d: &&Value| d["online"] == true && d["syncing"] != true && d["needsUpgrade"] != true;
    let Some(arg) = selector else {
        return facts
            .devices
            .iter()
            .find(|d| d["id"] == facts.device && eligible(d));
    };
    let value = arg.as_str()?.trim();
    if value.is_empty() {
        return None;
    }
    let chosen = if let Some(d) = facts.devices.iter().find(|d| d["id"] == value) {
        d
    } else {
        let lower = value.to_lowercase();
        let mut matches = facts.devices.iter().filter(|d| {
            d["name"]
                .as_str()
                .is_some_and(|n| n.trim().to_lowercase() == lower)
        });
        let first = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        first
    };
    eligible(&chosen).then_some(chosen)
}

fn resolve_team_account_id(device: &Value, engine: &str, wanted: &str) -> Option<String> {
    let wanted = wanted.trim();
    if wanted.is_empty() || device["accountApi"] != true {
        return None;
    }
    let all = device["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| a["engine"] == engine);
    let lower = wanted.to_lowercase();
    let item = all.clone().find(|a| a["id"] == wanted).or_else(|| {
        all.filter(|a| {
            a["name"]
                .as_str()
                .is_some_and(|n| n.to_lowercase() == lower)
        })
        .min_by_key(|a| !(a["team"] == true || a["isDefault"] == true))
    })?;
    (item["team"] == true || item["isDefault"] == true)
        .then(|| item["id"].as_str().map(str::to_owned))
        .flatten()
}

fn model_fetch_targets(
    cmd: &str,
    args: &Value,
    facts: &core_domain::domains::teams::Snapshot,
) -> Vec<(String, String, Option<String>)> {
    let team_engines = core_domain::domains::teams::ENGINES;
    let mut targets: Vec<(String, String, Option<String>)> = Vec::new();
    let mut push_target = |d: &Value, engine: &str, account: Option<String>| {
        if !team_engines.contains(&engine) {
            return;
        }
        let Some(dev_id) = d["id"].as_str() else {
            return;
        };
        let has_engine = d["engines"]
            .as_array()
            .is_some_and(|es| es.iter().any(|e| e == engine));
        if !has_engine {
            return;
        }
        let key = (dev_id.to_owned(), engine.to_owned(), account);
        if !targets.contains(&key) {
            targets.push(key);
        }
    };
    let engine_arg = args
        .get("agent")
        .or_else(|| args.get("engine"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());
    let account_arg = args
        .get("account")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    match cmd {
        "models" => {
            let Some(d) = resolve_online_device(facts, args.get("device")) else {
                return targets;
            };
            if let Some(ref engine) = engine_arg {
                let acc = resolve_team_account_id(d, engine, account_arg);
                if !account_arg.is_empty() && acc.is_none() {
                    return targets;
                }
                push_target(d, engine, acc);
            } else if let Some(engines) = d["engines"].as_array() {
                for engine in engines.iter().filter_map(Value::as_str) {
                    push_target(d, engine, None);
                }
            }
        }
        "agents" => {
            let Some(d) = resolve_online_device(facts, args.get("device")) else {
                return targets;
            };
            if let Some(engines) = d["engines"].as_array() {
                for engine in engines.iter().filter_map(Value::as_str) {
                    push_target(d, engine, None);
                }
            }
        }
        "start" => {
            let need_model = args
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            let need_review = args
                .get("reviewModel")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !need_model && !need_review {
                return targets;
            }
            let review_engine = args
                .get("review")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty());
            let by_worker = args.get("device").is_none()
                && args
                    .get("in")
                    .and_then(Value::as_str)
                    .is_some_and(|m| !m.is_empty() && !matches!(m, "here" | "worktree"));
            let candidates: Vec<&Value> = if by_worker {
                facts
                    .devices
                    .iter()
                    .filter(|d| {
                        d["online"] == true && d["syncing"] != true && d["needsUpgrade"] != true
                    })
                    .collect()
            } else {
                resolve_online_device(facts, args.get("device"))
                    .into_iter()
                    .collect()
            };
            for d in candidates {
                if need_model && let Some(ref engine) = engine_arg {
                    let acc = resolve_team_account_id(d, engine, account_arg);
                    if account_arg.is_empty() || acc.is_some() {
                        push_target(d, engine, acc);
                    }
                }
                if need_review && let Some(ref engine) = review_engine {
                    push_target(d, engine, None);
                }
            }
        }
        "decide" => {
            let need_review = args["decision"] == "extend"
                && args
                    .get("reviewModel")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty());
            if need_review
                && let Some(engine) = args
                    .get("review")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_lowercase())
                    .filter(|s| !s.is_empty())
            {
                for d in facts.devices.iter().filter(|d| {
                    d["online"] == true && d["syncing"] != true && d["needsUpgrade"] != true
                }) {
                    push_target(d, &engine, None);
                }
            }
        }
        "handoff" => {
            let need_model = args
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if need_model
                && let Some(engine) = args
                    .get("to")
                    .or_else(|| args.get("engine"))
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_lowercase())
                    .filter(|s| !s.is_empty())
            {
                let acct = args
                    .get("account")
                    .or_else(|| args.get("accountId"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim();
                for d in facts.devices.iter().filter(|d| {
                    d["online"] == true && d["syncing"] != true && d["needsUpgrade"] != true
                }) {
                    let acc = resolve_team_account_id(d, &engine, acct);
                    if acct.is_empty() || acc.is_some() {
                        push_target(d, &engine, acc);
                    }
                }
            }
        }
        _ => {}
    }
    targets
}
