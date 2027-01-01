use super::*;
impl PgWrite {
    async fn team_stopped_long_enough(&mut self, w: &V, now: i64) -> Result<bool> {
        let first:i64=sqlx::query_scalar("INSERT INTO app.cli_team_stop_grace(wid,worker_id,session_key,first_seen)
 VALUES(app.current_wid(),$1,$2,$3) ON CONFLICT(wid,worker_id) DO UPDATE SET first_seen=CASE WHEN cli_team_stop_grace.session_key=excluded.session_key THEN cli_team_stop_grace.first_seen ELSE excluded.first_seen END,session_key=excluded.session_key RETURNING first_seen").bind(s(w,"id")).bind(s(w,"session_key")).bind(now).fetch_one(self.connection()).await.map_err(db_error)?;
        Ok(now - first >= 5000)
    }

    /// Run after DCP and CLI have both installed their current generation.
    /// Do not infer a stop merely from absence in a partial sync.
    pub async fn team_sweep(&mut self, cipher: &WorkspaceCipher, facts: &Snapshot) -> Result<bool> {
        if self.batch_full() {
            return Ok(true);
        }
        let now = self.team_time().await?;
        // The old result was already recorded and queued for delivery. Do not
        // re-send it, change its completion time or wait for the device to reconnect.
        let settled = exec!(
            self,
            "WITH legacy AS (
                SELECT wid,id FROM app.bot_cli_dispatches
                WHERE wid=app.current_wid() AND status='reviewing'
                ORDER BY legacy_seq LIMIT 50 FOR UPDATE SKIP LOCKED
             )
             UPDATE app.bot_cli_dispatches d SET status=CASE d.result_reason
                WHEN 'error' THEN 'failed' WHEN 'interrupted' THEN 'cancelled' ELSE 'completed' END
             FROM legacy l WHERE (d.wid,d.id)=(l.wid,l.id) AND d.status='reviewing'"
        );
        if settled > 0 {
            self.team_changed(now).await?;
            if settled == 50 || self.batch_full() {
                return Ok(true);
            }
        }
        let expired=exec!(self,"WITH old AS (
            SELECT wid,caller_key,command,request_id FROM app.cli_team_call_receipts
            WHERE wid=app.current_wid() AND status='done' AND updated_at<$1
            ORDER BY updated_at LIMIT 100 FOR UPDATE SKIP LOCKED)
            DELETE FROM app.cli_team_call_receipts c USING old
            WHERE (c.wid,c.caller_key,c.command,c.request_id)=(old.wid,old.caller_key,old.command,old.request_id)",
            now - 86_400_000);
        let n = exec!(
            self,
            "WITH due AS (SELECT wid,caller_key,command,request_id FROM app.cli_team_call_receipts WHERE wid=app.current_wid() AND status='in_progress' ORDER BY created_at,caller_key,command,request_id LIMIT 50 FOR UPDATE SKIP LOCKED) UPDATE app.cli_team_call_receipts c SET status='unknown',updated_at=$1 FROM due WHERE (c.wid,c.caller_key,c.command,c.request_id)=(due.wid,due.caller_key,due.command,due.request_id)",
            now
        );
        if n > 0 {
            self.team_changed(now).await?
        }
        let bot_approvals = self
            .team_bot_approval_tick(cipher, facts.automation_paused, now)
            .await?;
        if self.batch_full() {
            return Ok(true);
        }
        let approvals = self.team_approval_tick(cipher, facts, now).await? || bot_approvals;
        if self.batch_full() {
            return Ok(true);
        }
        let repaired_wb = self.team_repair_worker_workbenches(now).await?;
        if self.batch_full() {
            return Ok(true);
        }
        if !facts.synced {
            return Ok(n == 50 || expired == 100 || approvals || repaired_wb);
        }
        let online: Vec<_> = facts
            .devices
            .iter()
            .filter(|d| d["online"] == true && d["syncing"] != true)
            .filter_map(|d| d["id"].as_str())
            .collect();
        let wake_more = self.team_wake_mail(&online, false).await? == 50;
        let more_bots = self.team_expire_bots(facts, now).await?;
        if self.batch_full() {
            return Ok(true);
        }
        let due = rows!(
            self,
            "SELECT to_jsonb(r) FROM app.cli_team_runs r WHERE wid=app.current_wid() AND status IN ('active','paused') AND next_check<=$1 ORDER BY next_check,legacy_seq LIMIT 4 FOR UPDATE SKIP LOCKED",
            now
        );
        let automate =
            !facts.automation_paused && self.team_settings().await?["dispatchMode"] != "off";
        for r in &due {
            // next_check is the cursor. Leave the unstarted tail due, even
            // on a short page, and let the scheduler open a new transaction.
            if self.batch_full() {
                return Ok(true);
            }
            self.begin_item().await?;
            let result = self
                .team_resume_run(cipher, facts, r, now, automate && r["status"] == "active")
                .await;
            let delay = match self.end_item(result).await? {
                Ok(()) => 5000,
                Err(error) => {
                    // A busy notification row may itself have caused the
                    // rollback. Only changing next_check avoids its trigger.
                    if !matches!(error, CoreError::Busy | CoreError::Timeout) && !self.batch_full()
                    {
                        self.begin_item().await?;
                        let warning = self.team_recovery_warning(s(r, "id"), now).await;
                        match self.end_item(warning).await? {
                            Ok(()) | Err(CoreError::Busy | CoreError::Timeout) => (),
                            Err(error) => return Err(error),
                        }
                    }
                    30000
                }
            };
            exec!(
                self,
                "UPDATE app.cli_team_runs SET next_check=$2 WHERE wid=app.current_wid() AND id=$1",
                s(r, "id"),
                now + delay
            );
        }
        Ok(approvals
            || more_bots
            || wake_more
            || repaired_wb
            || due.len() == 4
            || n == 50
            || expired == 100)
    }
    async fn team_recovery_warning(&mut self, run: &str, now: i64) -> Result<()> {
        exec!(
            self,
            "UPDATE app.cli_team_runs SET limit_hit='协作恢复失败，请核对设备和会话' WHERE wid=app.current_wid() AND id=$1",
            run
        );
        self.team_changed(now).await
    }

    async fn team_resume_run(
        &mut self,
        cipher: &WorkspaceCipher,
        facts: &Snapshot,
        r: &V,
        now: i64,
        automate: bool,
    ) -> Result<()> {
        let run = s(r, "id");
        let mut changed = self.team_revive_page(facts, r, now).await?;
        changed |= self.team_clear_confirmed_stops(facts, run, now).await?;
        changed |= self
            .team_handoff_tick(cipher, facts, run, now, automate)
            .await?;
        // Imported starts have no Rust outbox row. Only ask for the old operation.
        // A resume always uses its sealed effect, never a reconstructed lookup
        // missing the original proof, even if its receipt is still unknown.
        let starts = rows!(
            self,
            "SELECT to_jsonb(d)||jsonb_build_object('device',w.device_id,'name',w.name,'title',w.title)
             FROM app.cli_team_workers w JOIN app.cli_team_dispatches d ON (d.wid,d.worker_id)=(w.wid,w.id)
             WHERE w.wid=app.current_wid() AND w.run_id=$1 AND d.status IN ('starting','unknown')
               AND NOT w.parked AND w.binding_id IS NULL AND w.reuse_mode IS DISTINCT FROM 'resume'
               AND (d.status='starting' OR d.start_op_id IS NOT NULL)
               AND NOT EXISTS(SELECT FROM app.cli_team_effects e WHERE e.wid=d.wid AND e.worker_id=d.worker_id
                   AND e.operation IN ('start','wake-start')) ORDER BY d.created_at,d.legacy_seq LIMIT 20",
            run
        );
        for d in starts {
            let worker = s(&d, "worker_id");
            exec!(
                self,
                "UPDATE app.cli_team_dispatches SET status='unknown',updated_at=$2 WHERE wid=app.current_wid() AND id=$1",
                s(&d, "id"),
                now
            );
            exec!(
                self,
                "UPDATE app.cli_team_tasks SET status='blocked',updated_at=$2 WHERE wid=app.current_wid() AND id=$1 AND status='running'",
                s(&d, "task_id"),
                now
            );
            if !s(&d, "start_op_id").is_empty() {
                self.team_stage(cipher,json!({"op":"start","lookupOnly":true,"id":d["start_op_id"],"runId":run,"workerId":worker,"workerName":d["name"],"taskId":d["task_id"],"assignmentId":d["id"],"title":d["title"],"deviceId":d["device"]}),now).await?;
            } else {
                self.team_notice(
                    cipher,
                    run,
                    "启动结果未知，缺少启动操作编号，请人工核对。",
                    now,
                )
                .await?
            }
            changed = true
        }
        if automate {
            self.team_restore_mail(run, None).await?;
        }
        let mails = rows!(
            self,
            "SELECT to_jsonb(m) FROM app.cli_team_mail m WHERE wid=app.current_wid() AND run_id=$1 AND coalesce(hold_reason,'')<>'pull' AND (status IN ('queued','pending') OR hold_reason='uncertain' AND status IN ('held','read')) AND NOT EXISTS(SELECT FROM app.cli_team_effects e WHERE e.wid=m.wid AND (e.mail_id=m.id OR EXISTS(SELECT FROM app.cli_team_mail anchor WHERE anchor.wid=m.wid AND anchor.id=e.mail_id AND anchor.run_id=m.run_id AND anchor.recipient=m.recipient AND anchor.delivery_request_id=m.delivery_request_id))) ORDER BY seq LIMIT 20",
            run
        );
        for m in mails {
            let mid = s(&m, "id");
            let worker = s(&m, "recipient").strip_prefix("worker:");
            let target = if let Some(w) = worker {
                let member = self.team_member(w).await?;
                if member["run_id"] != run || member["parked"] == true {
                    continue;
                }
                member["session_key"].clone()
            } else {
                r["lead_key"].clone()
            };
            if m["status"] == "pending" && (!automate || target.is_null()) {
                continue;
            }
            let legacy = m["status"] != "pending"
                || !m["outbox_id"].is_null()
                || !m["delivery_request_id"].is_null();
            let op_id = m["delivery_request_id"]
                .as_str()
                .map_or_else(|| format!("team-mail:{mid}"), str::to_owned);
            let body = if legacy {
                String::new()
            } else {
                cipher.decrypt(s(&m, "body"))?.to_string()
            };
            let text = if legacy {
                String::new()
            } else if m["type"] == "task" {
                "[NexAgent] The lead assigned you a task. Run `nex task` and follow it.".into()
            } else {
                body.clone()
            };
            self.team_stage(cipher,json!({"op":"send","lookupOnly":legacy,"boundRequest":m["delivery_request_id"].is_string(),"createdAt":m["created_at"],"deliveredAt":m["delivered_at"],"id":op_id,"runId":run,"workerId":worker,"mailId":mid,"outboxId":m["outbox_id"],"sessionKey":target,"text":text,"body":body,"type":m["type"],"payload":parse(&m,"payload_json")}),now).await?;
            changed = true
        }
        if automate {
            let limits = parse(r, "limits_json");
            let idle_ms = limits["idlePauseHours"]
                .as_i64()
                .unwrap_or(24)
                .clamp(1, 8760)
                * 3600000;
            if now - r["updated_at"].as_i64().unwrap_or(now) >= idle_ms {
                let online: Vec<_> = facts
                    .devices
                    .iter()
                    .filter(|d| d["online"] == true)
                    .filter_map(|d| d["id"].as_str())
                    .collect();
                if exec!(
                    self,
                    "UPDATE app.cli_team_runs SET status='paused',updated_at=$2
                     WHERE wid=app.current_wid() AND id=$1 AND status='active' AND updated_at<=$3
                     AND NOT EXISTS (SELECT FROM app.cli_team_workers w JOIN app.cli_team_dispatches d
                        ON (w.wid,w.id)=(d.wid,d.worker_id)
                        WHERE w.wid=app.current_wid() AND w.run_id=$1 AND d.status IN ('starting','running','unknown')
                        AND (w.device_id=ANY($4::text[]) OR NOT EXISTS (SELECT FROM app.cli_team_reviews g
                            WHERE g.wid=w.wid AND g.run_id=w.run_id AND w.id IN (g.implementer,g.reviewer))))",
                    run,
                    now,now-idle_ms,&online
                )>0 {
                    self.team_release_run(cipher,run,None,now).await?;
                    return self.team_changed(now).await;
                }
            }
            let tasks = rows!(
                self,
                "SELECT to_jsonb(t) FROM app.cli_team_tasks t JOIN app.cli_team_workers w ON (w.wid,w.id)=(t.wid,t.worker_id) WHERE t.wid=app.current_wid() AND t.run_id=$1 AND t.status IN ('waiting','ready') AND w.status='starting' AND NOT EXISTS(SELECT FROM app.cli_team_dispatches d WHERE d.wid=t.wid AND d.task_id=t.id AND d.status IN ('starting','running','unknown')) AND NOT EXISTS(SELECT FROM app.cli_team_handoffs h WHERE h.wid=w.wid AND h.new_worker_id=w.id AND (h.status IN ('requested','stopping') OR h.status='launching' AND t.status<>'waiting')) ORDER BY t.created_at,t.legacy_seq LIMIT 20",
                run
            );
            for t in tasks {
                let worker = s(&t, "worker_id");
                let deps = strings(&parse(&t, "after_json"), 20);
                let ready = match self.team_dependencies(run, &deps).await? {
                    DepState::Ready => true,
                    DepState::Failed { dep, .. } => {
                        exec!(
                            self,
                            "UPDATE app.cli_team_tasks SET status='blocked',updated_at=$2 WHERE wid=app.current_wid() AND id=$1",
                            s(&t, "id"),
                            now
                        );
                        exec!(
                            self,
                            "UPDATE app.cli_team_workers SET status='failed',updated_at=$2 WHERE wid=app.current_wid() AND id=$1",
                            worker,
                            now
                        );
                        let gate = self.team_gate(worker).await?;
                        if gate["implementer"] == worker {
                            self.team_end_review(cipher, &gate, true, now).await?;
                        }
                        self.team_notice(
                            cipher,
                            run,
                            &format!("依赖的工人 {dep} 未能成功完成"),
                            now,
                        )
                        .await?;
                        changed = true;
                        false
                    }
                    DepState::Waiting(_) | DepState::Missing(_) => false,
                };
                if ready {
                    let w = self.team_member(worker).await?;
                    if !facts.devices.iter().any(|d| {
                        d["id"] == w["device_id"] && d["online"] == true && d["syncing"] != true
                    }) {
                        continue;
                    }
                    exec!(
                        self,
                        "UPDATE app.cli_team_reviews SET phase='implementing',updated_at=$2 WHERE wid=app.current_wid() AND implementer=$1 AND phase='waiting'",
                        worker,
                        now
                    );
                    self.team_launch(cipher, facts, worker, s(&t, "id"), json!({}), now)
                        .await?;
                    changed = true
                }
            }
            let gates = rows!(
                self,
                "SELECT to_jsonb(g) FROM app.cli_team_reviews g WHERE wid=app.current_wid() AND run_id=$1 AND (phase IN ('implementing','reviewing','fixing') OR phase='needs_decision' AND pending_phase IN ('implementing','fixing')) ORDER BY updated_at,implementer LIMIT 20",
                run
            );
            for gate in gates {
                self.team_advance(cipher, facts, &gate, now).await?;
                changed = true
            }
            let workers = rows!(
                self,
                "SELECT to_jsonb(w) FROM app.cli_team_workers w WHERE wid=app.current_wid() AND run_id=$1 AND status='active' AND NOT parked ORDER BY legacy_seq LIMIT 20",
                run
            );
            for w in workers {
                let key = s(&w, "session_key");
                let Some(session) = facts.sessions.get(key) else {
                    continue;
                };
                changed |= self.team_resume_turn(cipher, &w, session, now).await?;
                if session["state"] == "stopped"
                    && session["confirmedStopped"] == true
                    && session["teamBindingId"] == w["binding_id"]
                    && self.team_seat_owns_key(run, s(&w, "id"), key).await?
                    && (w["binding_id"].is_null()
                        || self
                            .cli_current_team_launch(key, s(&w, "binding_id"), None)
                            .await?)
                {
                    if !self.team_stopped_long_enough(&w, now).await? {
                        continue;
                    }
                    self.team_stop(cipher, run, s(&w, "name"), "重连后会话已停止", false, now)
                        .await?;
                    self.team_notice(
                        cipher,
                        run,
                        &format!("工人 {} 重连失败：会话已停止", s(&w, "name")),
                        now,
                    )
                    .await?;
                    changed = true
                } else {
                    exec!(
                        self,
                        "DELETE FROM app.cli_team_stop_grace WHERE wid=app.current_wid() AND worker_id=$1",
                        s(&w, "id")
                    );
                }
            }
        }
        if changed {
            self.team_changed(now).await?
        }
        Ok(())
    }
}
