use super::*;
impl PgWrite {
    pub(super) async fn team_retire(
        &mut self,
        cipher: &WorkspaceCipher,
        w: &V,
        now: i64,
    ) -> Result<()> {
        self.team_retire_as(cipher, w, now, false).await
    }

    pub(super) async fn team_retire_as(
        &mut self,
        cipher: &WorkspaceCipher,
        w: &V,
        now: i64,
        failed: bool,
    ) -> Result<()> {
        self.team_retire_as_with_facts(cipher, w, now, failed, false, None)
            .await
    }

    pub(super) async fn team_retire_as_with_facts(
        &mut self,
        cipher: &WorkspaceCipher,
        w: &V,
        now: i64,
        failed: bool,
        force: bool,
        facts: Option<&Snapshot>,
    ) -> Result<()> {
        let worker = s(w, "id");
        let run = s(w, "run_id");
        self.team_pool_disable(worker, now).await?;
        self.team_close_scope(closure::Scope::Worker(run, worker), now)
            .await?;
        self.team_release_run(cipher, run, Some(worker), now)
            .await?;
        if exec!(
            self,
            "UPDATE app.cli_team_workers SET status=$3,updated_at=$2 WHERE wid=app.current_wid() AND id=$1 AND status<>'stopped' AND (status<>'failed' OR $3='stopped')",
            worker,
            now,
            if failed { "failed" } else { "stopped" }
        ) == 0
        {
            // A seat can already be released while its device is still busy.
            return self
                .team_stop_process_with_force(cipher, w, now, force, facts)
                .await;
        }
        exec!(
            self,
            "UPDATE app.cli_team_dispatches SET status=CASE WHEN $3 AND status='running' THEN 'failed' ELSE 'stopped' END,updated_at=$2,settled_at=$2 WHERE wid=app.current_wid() AND worker_id=$1 AND status IN ('starting','running','unknown')",
            worker,
            now,
            failed
        );
        exec!(
            self,
            "UPDATE app.cli_team_tasks SET status=$3,updated_at=$2 WHERE wid=app.current_wid() AND worker_id=$1 AND status IN ('waiting','ready','running','blocked')",
            worker,
            now,
            if failed { "failed" } else { "cancelled" }
        );
        exec!(
            self,
            "UPDATE app.cli_team_mail SET status='read',read_at=$3,hold_reason='cancelled' WHERE wid=app.current_wid() AND run_id=$1 AND recipient=$2 AND status IN ('pending','queued','held')",
            run,
            format!("worker:{worker}"),
            now
        );
        exec!(
            self,
            "UPDATE app.cli_team_runs SET updated_at=$2,limit_hit=NULL WHERE wid=app.current_wid() AND id=$1",
            run,
            now
        );
        self.team_stop_process_with_force(cipher, w, now, force, facts)
            .await
    }
    pub(super) async fn team_end_review(
        &mut self,
        cipher: &WorkspaceCipher,
        gate: &V,
        failed: bool,
        now: i64,
    ) -> Result<()> {
        self.team_end_review_with_force(cipher, gate, failed, false, now, None)
            .await
    }
    pub(super) async fn team_end_review_with_force(
        &mut self,
        cipher: &WorkspaceCipher,
        gate: &V,
        failed: bool,
        force: bool,
        now: i64,
        facts: Option<&Snapshot>,
    ) -> Result<()> {
        self.team_close_decision(gate, now, false).await?;
        exec!(self,"UPDATE app.cli_team_reviews SET phase=$2,action=NULL,pending_phase=NULL,stalled_at=NULL,updated_at=$3
            WHERE wid=app.current_wid() AND implementer=$1 AND phase NOT IN ('accepted','cancelled','failed')",
            s(gate,"implementer"),if failed {"failed"} else {"cancelled"},now);
        for member in ["implementer", "reviewer"] {
            let worker = self.team_member(s(gate, member)).await?;
            self.team_retire_as_with_facts(cipher, &worker, now, failed, force, facts)
                .await?;
        }
        Ok(())
    }
    pub(super) async fn team_stop(
        &mut self,
        cipher: &WorkspaceCipher,
        run: &str,
        name: &str,
        reason: &str,
        by_user: bool,
        now: i64,
    ) -> Result<V> {
        self.team_stop_with_facts(cipher, run, name, reason, by_user, now, None)
            .await
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn team_stop_with_facts(
        &mut self,
        cipher: &WorkspaceCipher,
        run: &str,
        name: &str,
        reason: &str,
        by_user: bool,
        now: i64,
        facts: Option<&Snapshot>,
    ) -> Result<V> {
        if run.is_empty() {
            return Ok(fail("当前没有进行中的协作"));
        }
        if name.is_empty() {
            return Ok(fail("缺少工人名称：`nex stop <工人>`"));
        }
        let w = self.team_worker(run, name).await?;
        if w.is_null() {
            return Ok(fail(format!("找不到工人 {name}")));
        }
        if !w["review_replaced_by"].is_null() {
            return Ok(fail("审查工人已被替换"));
        }
        let worker = s(&w, "id");
        let gate = self.team_gate(worker).await?;
        let task = self.team_task(worker).await?;
        let open =
            !gate.is_null() && !matches!(s(&gate, "phase"), "accepted" | "failed" | "cancelled");
        let released = !open
            && ((w["status"] == "active" && task["status"] == "succeeded")
                || w["parked"] == true);
        let force = !released;
        if open && (by_user || gate["implementer"] == worker) {
            self.team_end_review_with_force(cipher, &gate, false, true, now, facts)
                .await?;
        } else {
            self.team_retire_as_with_facts(cipher, &w, now, false, force, facts)
                .await?;
            if open {
                self.team_review_error(cipher, &gate, reason, now).await?
            }
        }
        Ok(success(
            format!(
                "已停止 {name}（{reason}）。{}",
                if released {
                    "已释放名额，保留交付结果，进程空闲后回收。"
                } else {
                    ""
                }
            ),
            compact(json!({"runId":run,"taskId":task["id"],"worker":name,"status":"stopped"})),
        ))
    }
    pub(super) async fn team_done(&mut self, c: &Command<'_>) -> Result<V> {
        let run = c.run_id();
        if run.is_empty() {
            return Ok(fail("当前没有进行中的协作"));
        }
        let summary = field(c.args(), &["body", "text", "summary"], 16000);
        if summary.is_empty() {
            return Ok(fail("缺少交付摘要，请使用 `--file <摘要文件>` 或 `--text`"));
        }
        let phase = one!(
            self,
            "SELECT to_jsonb(phase) FROM app.cli_team_reviews WHERE wid=app.current_wid() AND run_id=$1 AND phase NOT IN ('accepted','failed','cancelled') LIMIT 1",
            run
        );
        if let Some(p) = phase.as_str() {
            return Ok(fail(format!(
                "还有未决审查（{p}），请等待验收或用 nex decide 裁决。"
            )));
        }
        if one!(
            self,
            "SELECT to_jsonb(true) FROM app.cli_team_handoffs WHERE wid=app.current_wid() AND run_id=$1 AND status IN ('requested','stopping','launching') LIMIT 1",
            run
        ) == true
        {
            return Ok(fail("还有进行中的换人接手，请等接手完成或失败后再结束协作。"));
        }
        // An unknown start still owns its seat until stopped or confirmed.
        let pending = rows!(
            self,
            "SELECT to_jsonb(w.name||'('||t.status||')') FROM app.cli_team_tasks t JOIN app.cli_team_workers w ON (t.wid,t.worker_id)=(w.wid,w.id) WHERE t.wid=app.current_wid() AND t.run_id=$1 AND (t.status IN ('waiting','ready','running') OR t.status='blocked' AND w.status IN ('starting','active')) ORDER BY t.legacy_seq LIMIT 20",
            run
        );
        if !pending.is_empty() {
            return Ok(fail(format!(
                "还有未结算的工人：{}。请等他们汇报或先运行 `nex stop <工人>` 后再调用 `nex done`。",
                pending
                    .iter()
                    .filter_map(V::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        if one!(
            self,
            "SELECT to_jsonb(true) FROM app.cli_team_workers w
            JOIN app.cli_team_dispatches d ON (d.wid,d.worker_id)=(w.wid,w.id)
            WHERE w.wid=app.current_wid() AND w.run_id=$1
              AND d.status IN ('starting','running','unknown') LIMIT 1",
            run
        ) == true
        {
            return Ok(fail("还有未结算的指派，请先核对工人状态"));
        }
        if exec!(
            self,
            "UPDATE app.cli_team_runs SET status='finished',summary=$2,updated_at=$3,finished_at=$3
            WHERE wid=app.current_wid() AND id=$1 AND lead_key=$4 AND xmin::text=$5 AND status IN ('active','paused')",
            run,
            c.cipher.encrypt(&summary)?,
            c.now,
            &c.key,
            s(&c.run, "_version")
        ) != 1 {
            return Err(CoreError::Conflict);
        }
        self.team_pool_finish(c).await?;
        self.team_release_run(c.cipher, run, None, c.now).await?;
        self.team_finish_workers(c.cipher, run, c.now).await?;
        Ok(success(
            "协作已结束，交付摘要已保存。未保留复用的工人进程将在空闲后自动回收。",
            json!({"runId":run,"status":"finished"}),
        ))
    }
    pub(super) async fn team_approve(&mut self, c: &Command<'_>) -> Result<V> {
        let run = c.run_id();
        if run.is_empty() {
            return Ok(fail("当前没有进行中的协作"));
        }
        if c.run["status"] == "paused" {
            return Ok(fail("当前协作已暂停"));
        }
        let a = c.args();
        let req = field(a, &["requestId", "id"], 128);
        if req.is_empty() {
            return Ok(fail(
                "缺少审批请求 ID：`nex approve <请求ID> [--deny|--escalate] [--reason <原因>]`",
            ));
        }
        let choice = field(a, &["decision"], 32).to_lowercase();
        let decision = if choice.is_empty() { "allow" } else { &choice };
        if !matches!(decision, "allow" | "deny" | "escalate") {
            return Ok(fail("无效的审批决定，请使用 allow、deny 或 escalate"));
        }
        for w in rows!(
            self,
            "SELECT to_jsonb(w) FROM app.cli_team_workers w WHERE wid=app.current_wid() AND run_id=$1 AND status='active' LIMIT 20",
            run
        ) {
            let Some(session) = c.facts.sessions.get(s(&w, "session_key")) else {
                continue;
            };
            let Some(pending) = std::iter::once(&session["pendingRequest"])
                .chain(session["requests"].as_array().into_iter().flatten())
                .find(|p| p["id"] == req)
            else {
                continue;
            };
            let key = s(&w, "session_key");
            if pending["kind"] != "permission"
                || pending["sensitive"] == true
                || pending["trust"] == true
                || s(pending, "tool").starts_with("nexbot:")
            {
                return Ok(fail(
                    "该类型请求（用户提问或密钥/敏感确认）只能由用户本人处理",
                ));
            }
            if c.facts.automation_paused || !self.team_claim_decision(run, key, &req, c.now).await?
            {
                if decision == "escalate" {
                    return Ok(success(
                        format!("审批请求 {req} 已展示给用户处理。请结束本轮等待用户审批。"),
                        json!({"requestId":req,"decision":decision,"worker":w["name"]}),
                    ));
                }
                return Ok(fail("该请求已交给用户本人处理"));
            }
            if decision == "escalate" {
                self.team_handoff(c.cipher, key, &req, s(a, "reason"), c.now)
                    .await?;
                return Ok(success(
                    format!(
                        "已将 {name} 的审批请求（{tool}）转交给用户处理。请结束本轮等待用户审批。",
                        name = s(&w, "name"),
                        tool = s(pending, "tool")
                    ),
                    json!({"requestId":req,"worker":w["name"],"decision":"escalate"}),
                ));
            }
            self.team_stage(c.cipher,json!({"op":"approve","runId":run,"workerId":w["id"],"workerName":w["name"],"id":format!("approve:{}:{req}",s(&w,"id")),"requestId":req,"sessionKey":w["session_key"],"decision":decision,"tool":pending["tool"],"reason":field(a,&["reason","message"],1000),"always":decision=="allow"&&a["always"]==true&&pending["always"]==true,"receipt":c.receipt()}),c.now).await?;
            return Ok(
                json!({"ok":false,"uncertain":true,"status":"unknown","error":format!("审批请求 {req} 的结果待确认，请勿重复提交，请运行 `nex status` 核对。"),"data":{"approvalRequestId":req,"runId":run,"actor":format!("team:{run}:lead"),"worker":w["name"],"workerKey":key,"decision":decision}}),
            );
        }
        Ok(fail(format!("找不到属于当前协作的待审批请求：{req}")))
    }
}
