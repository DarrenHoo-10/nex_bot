use super::settings::{conflict, installed, invalid, owner};
use super::*;
use core_domain::legacy_digest::hash;
use core_wire::public::CliErrorCode;
impl PgRead {
    pub async fn team_panel(
        &mut self,
        cipher: &WorkspaceCipher,
        facts: &Snapshot,
        path: &str,
        params: &V,
    ) -> Result<V> {
        owner(self.context(), path.starts_with("/api/bots/"))?;
        if path.ends_with("/team-settings") {
            let mut cfg = self.team_settings().await?;
            installed(&mut cfg, facts);
            return Ok(json!({"settings":cfg}));
        }
        if path.ends_with("/dispatch-defaults") {
            return self.team_defaults().await;
        }
        let now = self.team_time().await?;
        if path.ends_with("/collaborations") {
            return self.team_collaborations(cipher, facts, params, now).await;
        }
        let board = path.ends_with("/board");
        let lead = if board { None } else { params["lead"].as_str() };
        if lead.is_some_and(|k| !valid_key(k)) {
            return Err(invalid(""));
        }
        let rows = if board {
            rows!(
                self,
                "SELECT to_jsonb(r) FROM app.cli_team_runs r WHERE wid=app.current_wid() AND (status IN ('active','paused') OR updated_at>=$1) ORDER BY (status IN ('active','paused')) DESC,updated_at DESC,legacy_seq DESC LIMIT 20",
                now - 86400000
            )
        } else {
            rows!(
                self,
                "SELECT to_jsonb(r) FROM app.cli_team_runs r WHERE wid=app.current_wid() AND ($1::text IS NULL OR lead_key=$1) ORDER BY created_at DESC,legacy_seq DESC LIMIT $2",
                lead,
                if lead.is_some() { 100_i64 } else { 200 }
            )
        };
        let mut runs = vec![];
        for r in rows {
            runs.push(self.team_view(&r, cipher, facts, board).await?)
        }
        if !board {
            return Ok(json!({"runs":runs}));
        }
        let dispatches = self.team_dispatch_views(&V::Null, now, true).await?;
        let waiting = cards::waiting(facts, &dispatches);
        Ok(json!({"at":now,"dispatches":dispatches,"runs":runs,"waiting":waiting}))
    }

    pub async fn team_handoff_brief(&mut self, cipher: &WorkspaceCipher, facts: &Snapshot, run: &str, name: &str) -> Result<V> {
        let r = one!(self, "SELECT to_jsonb(r) FROM app.cli_team_runs r WHERE wid=app.current_wid() AND id=$1", run);
        if r.is_null() { return Err(CoreError::NotFound); }
        let w = self.team_worker(run, name).await?;
        if w.is_null() { return Err(CoreError::NotFound); }
        if !w["review_replaced_by"].is_null() { return Err(conflict("这个工人已经换人接手")); }
        let task = self.team_task(s(&w, "id")).await?;
        if task.is_null() { return Err(CoreError::NotFound); }
        let gate = self.team_gate(s(&w, "id")).await?;
        let result = if gate.is_null() { V::Null } else {
            let reviewer = one!(self, "SELECT to_jsonb(w) FROM app.cli_team_workers w WHERE wid=app.current_wid() AND id=$1", s(&gate, "reviewer"));
            let reviewer_task = one!(self, "SELECT to_jsonb(t) FROM app.cli_team_tasks t WHERE wid=app.current_wid() AND worker_id=$1 ORDER BY legacy_seq DESC LIMIT 1", s(&reviewer, "id"));
            reviewer_task["result"].as_str().map(|enc| cipher.decrypt_json(enc)).transpose()?.unwrap_or_default()
        };
        let files = w["git_changes_json"].clone();
        let file_count = files["files"].as_i64().unwrap_or(0);
        let body = format!("[NexAgent] 这是同一任务的接手会话。请沿用原目录、任务和审查关卡，不要从头另派任务。\n\n## 原任务全文\n{}\n{}{}\n## 未提交文件清单（{} 个）\n（设备未返回文件路径清单，请先查看当前目录）\n请先运行 nex task 确认当前指派，完成后按当前审查轮次汇报。",
            cipher.decrypt(s(&task, "spec"))?.to_string(),
            if !result.is_null() { format!("\n## 未解决的审查意见\n{}\n", s(&result, "brief")) } else { String::new() },
            if !s(&w, "progress_note").is_empty() { format!("\n## 旧工人最后进展\n{}\n", cipher.decrypt(s(&w, "progress_note"))?.to_string()) } else { String::new() },
            file_count);
        let device = facts.devices.iter().find(|d| s(d, "id") == s(&w, "device_id"));
        let mut suggestions = vec![];
        for engine in ENGINES {
            if engine == s(&w, "engine") || !device.is_some_and(|d| strings(&d["engines"], 10).iter().any(|e| e == engine)) { continue; }
            suggestions.push(json!({"engine":engine}));
        }
        Ok(json!({"brief":body,"files":file_count,"suggestions":suggestions}))
    }
}
pub(super) fn valid_key(key: &str) -> bool {
    let mut parts = key.splitn(3, ':');
    parts
        .next()
        .is_some_and(|d| !d.is_empty() && d.len() <= 128)
        && matches!(
            parts.next(),
            Some("pi" | "agy" | "claude" | "codex" | "zcode")
        )
        && parts
            .next()
            .is_some_and(|id| !id.is_empty() && !id.chars().any(char::is_control))
}
impl PgWrite {
    pub(super) async fn team_cancel(
        &mut self,
        cipher: &WorkspaceCipher,
        run: &str,
        now: i64,
    ) -> Result<()> {
        if exec!(
            self,
            "UPDATE app.cli_team_runs SET status='cancelled',updated_at=$2,finished_at=$2 WHERE wid=app.current_wid() AND id=$1 AND status IN ('active','paused')",
            run,
            now
        ) == 0
        {
            return Ok(());
        }
        self.team_close_scope(closure::Scope::Run(run), now).await?;
        // Imported dispatches may predate explicit links. Only use the
        // legacy fallback if no dispatch already claimed this run.
        let linked=one!(self,"SELECT jsonb_build_object('id',d.id,'key',d.session_key)
            FROM app.cli_team_runs r JOIN app.bot_cli_dispatches d ON (r.wid,r.lead_key)=(d.wid,d.session_key)
            JOIN app.bots b ON (b.wid,b.id)=(d.wid,d.bot_id)
            WHERE r.wid=app.current_wid() AND r.id=$1 AND b.owner_user_id='local-owner'
            AND d.status IN ('running','reviewing','needs_user')
            AND (d.team_runs_json::jsonb @> jsonb_build_array(jsonb_build_object('id',r.id))
              OR (d.team_runs_json IS NULL AND NOT EXISTS(
                SELECT FROM app.bot_cli_dispatches other WHERE (other.wid,other.session_key)=(r.wid,r.lead_key)
                AND other.team_runs_json::jsonb @> jsonb_build_array(jsonb_build_object('id',r.id)))))
            ORDER BY d.updated_at DESC,d.legacy_seq DESC LIMIT 1 FOR UPDATE OF d",run);
        if let Some(dispatch) = linked["id"].as_str() {
            self.team_close_scope(closure::Scope::Dispatch(dispatch), now)
                .await?;
            self.team_release_dispatch(cipher, dispatch, now).await?;
            exec!(
                self,
                "UPDATE app.bot_cli_dispatches SET status='cancelled',updated_at=$2
                WHERE wid=app.current_wid() AND id=$1",
                dispatch,
                now
            );
            self.team_stage(
                cipher,
                json!({"op":"stop","id":format!("bot-stop:{dispatch}"),"sessionKey":linked["key"]}),
                now,
            )
            .await?;
        }
        for gate in rows!(self,"SELECT to_jsonb(g) FROM app.cli_team_reviews g
            WHERE wid=app.current_wid() AND run_id=$1 AND phase NOT IN ('accepted','failed','cancelled')
            ORDER BY implementer",run) {
            self.team_end_review(cipher,&gate,false,now).await?;
        }
        for w in rows!(
            self,
            "SELECT to_jsonb(w) FROM app.cli_team_workers w WHERE wid=app.current_wid() AND run_id=$1 AND status IN ('starting','active') ORDER BY legacy_seq",
            run
        ) {
            self.team_retire(cipher, &w, now).await?
        }
        exec!(
            self,
            "UPDATE app.cli_team_mail SET hold_reason='cancelled',status='read',read_at=$2 WHERE wid=app.current_wid() AND run_id=$1 AND status IN ('queued','pending','held')",
            run,
            now
        );
        Ok(())
    }
    pub(super) async fn team_retry(
        &mut self,
        cipher: &WorkspaceCipher,
        facts: &Snapshot,
        r: &V,
        name: &str,
        input: &V,
        now: i64,
    ) -> Result<()> {
        let req = s(input, "requestId");
        let run = s(r, "id");
        if req.trim().is_empty()
            || req.len() > 128
            || input.get("engine").is_some() && !ENGINES.contains(&s(input, "engine"))
            || !s(input, "model").is_empty() && !valid_model(s(input, "model"))
            || s(input, "effort").len() > 32
        {
            return Err(invalid(""));
        }
        let task_id = format!("retry_{}", hash(&json!([run, name, req]).to_string()));
        if one!(
            self,
            "SELECT to_jsonb(true) FROM app.cli_team_tasks WHERE wid=app.current_wid() AND id=$1",
            &task_id
        ) == true
        {
            return Ok(());
        }
        if r["status"] != "active" {
            return Err(conflict("只能在协作进行中重试"));
        }
        let source = self.team_worker(run, name).await?;
        if !source["review_replaced_by"].is_null() {
            return Err(conflict("审查工人已被替换"));
        }
        let gate = self.team_gate(s(&source, "id")).await?;
        if !gate.is_null() && !matches!(s(&gate, "phase"), "failed" | "cancelled" | "accepted") {
            return Err(conflict("审查流程尚未结束，请由主会话裁决"));
        }
        let worker = if gate.is_null() {
            source.clone()
        } else {
            self.team_member(s(&gate, "implementer")).await?
        };
        let t = self.team_task(s(&worker, "id")).await?;
        if t.is_null() {
            return Err(conflict("找不到原任务"));
        }
        if worker["status"] != "failed" && t["status"] != "failed" && gate["phase"] != "failed" {
            return Err(conflict("只能重试失败的工人"));
        }
        let mut args = parse(&t, "launch_json");
        if !args.is_object() {
            args = json!({})
        }
        args["engine"] = worker["engine"].clone();
        args["device"] = worker["device_id"].clone();
        args["title"] = t["title"].clone();
        args["in"] = args["inTarget"].clone();
        if matches!(s(&args, "inTarget"), "" | "here" | "worktree") {
            args["cwd"] = worker["cwd"].clone();
        } else if let Some(map) = args.as_object_mut() {
            map.remove("cwd");
        }
        if !args["accountId"].is_null() {
            args["account"] = args["accountId"].clone();
        }
        args["body"] = cipher.decrypt(s(&t, "spec"))?.to_string().into();
        if let Some(enc) = t["followup_spec"].as_str() {
            let f: V = cipher.decrypt_json(enc)?;
            args["body"] = f["body"].clone()
        }
        if !gate.is_null() {
            let critic = self.team_member(s(&gate, "reviewer")).await?;
            args["review"] = critic["engine"].clone();
            args["reviewModel"] = critic["model"].clone();
            args["reviewEffort"] = critic["effort"].clone();
            args["reviewRounds"] = gate["max_rounds"].as_i64().unwrap_or(3).min(5).into()
        }
        for (key, review) in [
            ("engine", "review"),
            ("model", "reviewModel"),
            ("effort", "reviewEffort"),
        ] {
            if let Some(value) = input.get(key) {
                args[if gate["reviewer"] == source["id"] {
                    review
                } else {
                    key
                }] = value.clone()
            }
        }
        let call = TeamCall {
            kind: "cli.team.call".into(),
            call_id: req.into(),
            request_id: Some(req.into()),
            r#ref: None,
            command: "start".into(),
            args: compact(args),
            native: false,
        };
        let c = Command {
            call: &call,
            key: s(r, "lead_key").into(),
            device: s(r, "device_id").into(),
            request: req.into(),
            worker: V::Null,
            run: r.clone(),
            now,
            cipher,
            facts,
            retry: Some(task_id),
        };
        let res = self.team_start(&c).await?;
        if res["ok"] != true && res["uncertain"] != true {
            return Err(conflict(s(&res, "error")));
        }
        Ok(())
    }

    pub(super) async fn team_worker_handoff(
        &mut self,
        cipher: &WorkspaceCipher,
        facts: &Snapshot,
        r: &V,
        name: &str,
        input: &V,
        now: i64,
    ) -> Result<V> {
        let req = s(input, "requestId").trim();
        let engine = s(input, "engine").trim();
        let run = s(r, "id");
        if req.is_empty() || req.len() > 128 || !ENGINES.contains(&engine) || s(input, "note").len() > 4000 {
            return Err(invalid("handoff 参数无效"));
        }
        let existing = one!(self, "SELECT to_jsonb(w) FROM app.cli_team_handoffs h JOIN app.cli_team_workers w ON (w.wid,w.id)=(h.wid,h.new_worker_id) WHERE h.wid=app.current_wid() AND h.request_id=$1", req);
        if !existing.is_null() {
            return Ok(success("任务已交接", json!({"worker":s(&existing, "name")})));
        }
        if s(r, "status") != "active" && s(r, "status") != "paused" { return Err(conflict("协作已结束")); }
        let old = self.team_worker(run, name).await?;
        if old.is_null() { return Err(CoreError::NotFound); }
        if !old["review_replaced_by"].is_null() { return Err(conflict("这个工人已经换人接手")); }
        let key = s(&old, "session_key");
        if let Some(session) = facts.sessions.get(key) {
            if session["state"] != "stopped" {
                if session["state"] == "idle" && session["online"] == true && session["synced"] == true {
                    self.team_stage(cipher,json!({"op":"stop","id":format!("handoff-stop:{req}"),"sessionKey":key}),now).await?;
                }
                return Ok(success("已请求停止旧会话，确认停止后请重试 nex handoff", json!({"pending":true,"requestId":req})));
            }
        } else if !matches!(s(&old, "status"), "failed" | "stopped") {
            return Ok(success("旧会话状态未知，未启动新会话。确认停止后请重试 nex handoff", json!({"pending":true,"requestId":req})));
        }
        let task = self.team_task(s(&old, "id")).await?;
        if task.is_null() { return Err(CoreError::NotFound); }
        if exec!(self,"UPDATE app.cli_team_workers SET handoff_request_id=$2 WHERE wid=app.current_wid() AND id=$1 AND handoff_request_id IS NULL",s(&old,"id"),req) != 1 {
            return Err(conflict("这个工人的交接正在进行，请稍后查看状态"));
        }
        let original = cipher.decrypt(s(&task, "spec"))?.to_string();
        let note = field(input, &["note"], 4000);
        let body = format!("[NexAgent] 这是同一任务的接手会话。请沿用原目录、任务和审查关卡。\n\n## 原任务全文\n{original}\n{}\n请先运行 nex task 确认当前指派，完成后按当前审查轮次汇报。", if note.is_empty() { String::new() } else { format!("\n## 主控补充\n{note}") });
        let call = TeamCall { kind:"cli.team.call".into(), call_id:req.into(), request_id:Some(req.into()), r#ref:None, command:"start".into(), args:compact(json!({"engine":engine,"title":s(&old,"title"),"body":body,"role":s(&old,"role"),"permissions":s(&old,"permissions"),"cwd":s(&old,"cwd"),"in":"here","device":s(&old,"device_id"),"model":input.get("model"),"effort":input.get("effort"),"account":input.get("accountId")})), native:false };
        let c = Command { call:&call, key:s(r,"lead_key").into(), device:s(r,"device_id").into(), request:req.into(), worker:V::Null, run:r.clone(), now, cipher, facts, retry:Some(format!("handoff_{}", hash(req))) };
        let started = self.team_start(&c).await?;
        let new_name = s(&started["data"], "worker").to_owned();
        if new_name.is_empty() { return Err(invalid(s(&started,"error"))); }
        let new = self.team_worker(run, &new_name).await?;
        if new.is_null() { return Err(conflict("新会话已启动但 Core 未收到工人记录")); }
        let old_id = s(&old,"id");
        let new_id = s(&new,"id");
        let gate = self.team_gate(old_id).await?;
        exec!(self,"UPDATE app.cli_team_workers SET status='stopped',review_replaced_by=$3,updated_at=$2 WHERE wid=app.current_wid() AND id=$1",old_id,now,new_id);
        exec!(self,"UPDATE app.cli_team_dispatches SET status='stopped',updated_at=$2,settled_at=coalesce(settled_at,$2) WHERE wid=app.current_wid() AND worker_id=$1 AND status IN ('starting','running','unknown')",old_id,now);
        exec!(self,"UPDATE app.cli_team_tasks SET status='failed',updated_at=$2 WHERE wid=app.current_wid() AND worker_id=$1 AND status IN ('waiting','ready','running')",old_id,now);
        exec!(self,"UPDATE app.cli_team_tasks SET rounds=$2,after_json=$3,updated_at=$4 WHERE wid=app.current_wid() AND worker_id=$1",new_id,task["rounds"].as_i64().unwrap_or(1),task["after_json"].clone(),now);
        if !gate.is_null() {
            let field = if s(&gate,"implementer") == old_id { "implementer" } else { "reviewer" };
            let phase = if matches!(s(&gate,"phase"), "needs_decision" | "failed") { if field == "reviewer" { "reviewing" } else if task["rounds"].as_i64().unwrap_or(1) > 1 { "fixing" } else { "implementing" } } else { s(&gate,"phase") };
            let action = if phase == "fixing" { "fix" } else if phase == "reviewing" { "review" } else { "baseline" };
            exec!(self,&format!("UPDATE app.cli_team_reviews SET {field}=$2,phase=$3,action=$4,pending_phase=NULL,decision_id=NULL,decision_kind=NULL,decision_reason=NULL,decision_version_json=NULL,updated_at=$5 WHERE wid=app.current_wid() AND run_id=$1 AND {field}=$6"),run,new_id,phase,action,now,old_id);
        }
        for downstream in rows!(self,"SELECT to_jsonb(t) FROM app.cli_team_tasks t WHERE wid=app.current_wid() AND run_id=$1 AND status IN ('waiting','ready')",run) {
            let mut after = strings(&parse(&downstream,"after_json"),20);
            let mut launch = parse(&downstream,"launch_json");
            let changed = after.iter_mut().any(|dep| if dep == name { *dep = new_name.clone(); true } else { false });
            if launch["inTarget"] == name { launch["inTarget"] = new_name.clone().into(); launch["deviceId"] = new["device_id"].clone(); launch["cwd"] = new["cwd"].clone(); }
            if changed || launch != parse(&downstream,"launch_json") { exec!(self,"UPDATE app.cli_team_tasks SET after_json=$2,launch_json=$3,updated_at=$4 WHERE wid=app.current_wid() AND id=$1",s(&downstream,"id"),json!(after).to_string(),launch.to_string(),now); }
        }
        exec!(self,"INSERT INTO app.cli_team_handoffs(wid,request_id,run_id,old_worker_id,new_worker_id,created_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5)",req,run,old_id,new_id,now);
        Ok(success("任务已交接", json!({"worker":new_name})))
    }
    pub async fn team_control(
        &mut self,
        cipher: &WorkspaceCipher,
        facts: &Snapshot,
        run: &str,
        name: &str,
        action: &str,
        input: &V,
    ) -> Result<V> {
        owner(self.context(), false)?;
        self.lock_workflow().await?;
        let now = self.team_time().await?;
        let r = one!(
            self,
            "SELECT to_jsonb(r) FROM app.cli_team_runs r WHERE wid=app.current_wid() AND id=$1 FOR UPDATE",
            run
        );
        if r.is_null() {
            return Err(CoreError::Cli {
                code: CliErrorCode::NotFound,
                message: "找不到该协作".into(),
            });
        }
        let mut handoff_worker: Option<String> = None;
        match action {
            "pause" | "resume" => {
                let pause = action == "pause";
                if pause {
                    self.team_release_run(cipher, run, None, now).await?;
                }
                if pause && r["status"] != "active" {
                    return Err(conflict("当前协作不在进行中"));
                }
                if !pause && r["status"] != "paused" {
                    return Err(conflict("当前协作未暂停"));
                }
                if !pause {
                    self.team_restore_mail(run, None).await?;
                    exec!(
                        self,
                        "UPDATE app.cli_team_effects e SET due_ms=0,retry_device=NULL
                        FROM app.outbox o WHERE e.wid=app.current_wid() AND e.run_id=$1
                        AND (e.wid,e.effect_key)=(o.wid,o.effect_key) AND e.operation='send'
                        AND NOT e.lookup_only AND o.state='ready' AND o.attempts>0",
                        run
                    );
                }
                exec!(
                    self,
                    "UPDATE app.cli_team_runs SET status=$2,updated_at=$3,next_check=0 WHERE wid=app.current_wid() AND id=$1",
                    run,
                    if pause { "paused" } else { "active" },
                    now
                );
                exec!(
                    self,
                    "UPDATE app.cli_team_reviews SET stalled_at=NULL WHERE wid=app.current_wid() AND run_id=$1",
                    run
                );
            }
            "stop" => {
                let result = self
                    .team_stop(cipher, run, name, "用户停止", true, now)
                    .await?;
                if result["ok"] != true {
                    return Err(conflict(s(&result, "error")));
                }
            }
            "retry" => self.team_retry(cipher, facts, &r, name, input, now).await?,
            "handoff" => {
                let result = self.team_worker_handoff(cipher, facts, &r, name, input, now).await?;
                handoff_worker = result["data"]["worker"].as_str().map(str::to_owned);
            }
            "cancel" => self.team_cancel(cipher, run, now).await?,
            _ => return Err(CoreError::NotFound),
        }
        let r = one!(
            self,
            "SELECT to_jsonb(r) FROM app.cli_team_runs r WHERE wid=app.current_wid() AND id=$1",
            run
        );
        let view = self.team_view(&r, cipher, facts, false).await?;
        self.team_changed(now).await?;
        let mut result = json!({"run":view});
        if let Some(worker) = handoff_worker { result["worker"] = worker.into(); }
        Ok(result)
    }
}
