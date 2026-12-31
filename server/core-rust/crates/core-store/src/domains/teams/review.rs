use super::*;
const LIMIT: &str =
    "本关卡已追加两次，不能再 extend。请主会话询问用户决定，或选择 accept / cancel。";
fn next(g: &V, replacement: bool) -> (&str, Option<&str>, i64) {
    if let Some(pending) = g["pending_phase"].as_str() {
        (pending, g["action"].as_str(), 0)
    } else if !replacement && g["decision_kind"] == "fail" {
        ("fixing", Some("fix"), 0)
    } else {
        ("reviewing", Some("review"), 1)
    }
}
fn hint(name: &str, g: &V, reason: &str) -> String {
    let failed = g["decision_kind"] == "fail";
    let limited = g["extensions"].as_i64().unwrap_or(0) >= 2;
    let progress = if g["pending_phase"].is_null() {
        format!("第 {} 轮", g["round"])
    } else {
        "实现尚未完成，".into()
    };
    let lead = if !failed && reason.contains(" 停下：") {
        format!("{reason}\n{name} {progress}审查没能进行，需裁决。")
    } else {
        format!(
            "{name} {progress}{}，需裁决。原因：{reason}",
            if failed {
                "审查没通过"
            } else {
                "审查没能进行"
            }
        )
    };
    format!(
        "{lead}\n运行 nex decide {name} {} --assignment {}。\n{}{}",
        if limited {
            "accept|cancel"
        } else {
            "accept|extend|cancel"
        },
        s(g, "decision_id"),
        if !g["pending_phase"].is_null() {
            "实现者仍会继续原指派，完成后才能 accept。\n"
        } else {
            ""
        },
        if limited {
            LIMIT.to_string()
        } else {
            format!(
                "extend 将{}，加 --review <agent> [--review-model <模型>] [--review-effort <强度>] 可换人审当前版本。",
                if failed {
                    "退回实现者修复"
                } else {
                    "重新送审"
                }
            )
        }
    )
}
fn same_version(raw: &str, current: &V) -> bool {
    let Ok(mut prior) = serde_json::from_str::<V>(raw) else {
        return false;
    };
    if !prior.is_object() || !current.is_object() {
        return false;
    }
    // Legacy reviewSnapshot serialized optional fields as null. The adapter
    // can omit them. Compare structured values, including all nested changes.
    for key in ["changes", "head", "base"] {
        if prior[key].is_null() && current[key].is_null() {
            if let Some(value) = current.get(key) {
                prior[key] = value.clone();
            } else if let Some(map) = prior.as_object_mut() {
                map.remove(key);
            }
        }
    }
    prior == *current
}
fn idle(session: &V) -> bool {
    session["online"] == true
        && session["state"] == "idle"
        && session["pendingRequest"].is_null()
        && session["queued"] != true
        && session["archived"] != true
        && session["busy"] != true
        && session["synced"] != false
        && !queue_blocked(session)
}

fn queue_blocked(session: &V) -> bool {
    session["queuePaused"] == true
        || session["queue"]["paused"] == true
        || session["uncertain"] == true
        || session["queue"]["entries"]
            .as_array()
            .is_some_and(|items| items.iter().any(|v| v["status"] == "uncertain"))
}
fn reviewer_unusable(worker: &V, session: &V, cwd: &str) -> bool {
    let path = |v: &str| v.replace('\\', "/").trim_end_matches('/').to_owned();
    worker["status"] != "active"
        || session["online"] != true
        || session["archived"] == true
        || session["state"] == "stopped"
        || queue_blocked(session)
        || path(s(session, "cwd")) != path(cwd)
}
impl PgWrite {
    pub(super) async fn team_close_decision(
        &mut self,
        gate: &V,
        now: i64,
        decided: bool,
    ) -> Result<()> {
        if let Some(token) = gate["decision_id"].as_str() {
            exec!(self,"UPDATE app.cli_team_mail SET status='read',read_at=coalesce(read_at,$3),
                payload_json=CASE WHEN $4 THEN jsonb_set(payload_json::jsonb,'{decidedAt}',to_jsonb($3::bigint))::text ELSE payload_json END
                WHERE wid=app.current_wid() AND run_id=$1 AND recipient='lead' AND type='escalation'
                AND payload_json::jsonb->>'assignmentId'=$2",s(gate,"run_id"),token,now,decided);
        }
        Ok(())
    }
    /// Called by D25 in its transaction before accepting a human message.
    pub async fn team_user_input(&mut self, session: &str) -> Result<()> {
        let now = self.team_time().await?;
        let member = one!(
            self,
            "SELECT to_jsonb(w.id) FROM app.cli_team_workers w JOIN app.cli_team_runs r ON (w.wid,w.run_id)=(r.wid,r.id) WHERE w.wid=app.current_wid() AND w.session_key=$1 AND w.status='active' AND r.status IN ('active','paused') LIMIT 1",
            session
        );
        if let Some(w) = member.as_str() {
            exec!(
                self,
                "UPDATE app.cli_team_workers SET stop_json=NULL WHERE wid=app.current_wid() AND id=$1 AND stop_json IS NOT NULL",
                w
            );
            exec!(
                self,
                "UPDATE app.cli_team_dispatches SET nudged_turn=NULL,nudge_due=NULL WHERE wid=app.current_wid() AND worker_id=$1 AND status='running'",
                w
            );
            exec!(
                self,
                "UPDATE app.cli_team_reviews SET implementer_inputs=implementer_inputs+CASE WHEN implementer=$1 AND phase IN ('reviewing','needs_decision') THEN 1 ELSE 0 END,decision_version_json=CASE WHEN implementer<>$1 THEN decision_version_json END,stalled_at=NULL,updated_at=$2 WHERE wid=app.current_wid() AND $1 IN (implementer,reviewer) AND phase NOT IN ('accepted','failed','cancelled')",
                w,
                now
            );
            self.team_changed(now).await?
        }
        Ok(())
    }

    pub(super) async fn team_member(&mut self, worker: &str) -> Result<V> {
        Ok(one!(
            self,
            "SELECT to_jsonb(w) FROM app.cli_team_workers w WHERE wid=app.current_wid() AND id=$1",
            worker
        ))
    }
    pub(super) async fn team_decision_notice(
        &mut self,
        cipher: &WorkspaceCipher,
        g: &V,
        now: i64,
    ) -> Result<String> {
        let w = self.team_member(s(g, "implementer")).await?;
        let reason = cipher.decrypt(s(g, "decision_reason"))?;
        let msg = hint(s(&w, "name"), g, &reason);
        self.team_mail(cipher,s(g,"run_id"),json!({"sender":"nex","recipient":"lead","type":"escalation","subject":if g["decision_kind"]=="fail"{"审查没通过，需裁决"}else{"审查没能进行，需裁决"},"body":msg,"payload":{"cardKind":"escalation","assignmentId":g["decision_id"],"brief":msg,"needsHelp":msg}}),now).await
    }
    pub(super) async fn team_review_error(
        &mut self,
        cipher: &WorkspaceCipher,
        g: &V,
        reason: &str,
        now: i64,
    ) -> Result<()> {
        let updated = one!(
            self,
            "UPDATE app.cli_team_reviews g SET phase='needs_decision',pending_phase=CASE WHEN phase IN ('waiting','implementing','fixing') THEN phase END,action=CASE WHEN phase<>'reviewing' THEN action END,stalled_at=NULL,decision_id=$2,decision_kind='error',decision_reason=$3,decision_version_json=NULL,updated_at=$4 WHERE wid=app.current_wid() AND implementer=$1 AND phase IN ('waiting','implementing','fixing','reviewing') RETURNING to_jsonb(g)",
            s(g, "implementer"),
            id(),
            cipher.encrypt(reason)?,
            now
        );
        if !updated.is_null() {
            self.team_decision_notice(cipher, &updated, now).await?;
        }
        Ok(())
    }
    async fn team_replace(
        &mut self,
        cipher: &WorkspaceCipher,
        g: &V,
        author: &V,
        mut spec: V,
        now: i64,
    ) -> Result<()> {
        let old = self.team_member(s(g, "reviewer")).await?;
        let run = s(g, "run_id");
        spec["cwd"] = author["cwd"].clone();
        spec["deviceId"] = author["device_id"].clone();
        spec["role"] = "审查".into();
        let (new, name) = self
            .team_reserve_worker(run, &spec, &format!("审查 · {}", s(author, "title")), now)
            .await?;
        self.team_retire(cipher, &old, now).await?;
        exec!(
            self,
            "UPDATE app.cli_team_workers SET review_replaced_by=$2 WHERE wid=app.current_wid() AND id=$1",
            s(&old, "id"),
            &new
        );
        exec!(
            self,
            "UPDATE app.cli_team_reviews SET reviewer=$2,stalled_at=NULL,updated_at=$3 WHERE wid=app.current_wid() AND implementer=$1",
            s(g, "implementer"),
            new,
            now
        );
        exec!(self,"UPDATE app.cli_team_tasks t SET
            after_json=CASE WHEN after_json::jsonb ? $2 THEN
                (SELECT jsonb_agg(CASE WHEN dep=$2 THEN $3 ELSE dep END ORDER BY pos)::text
                FROM jsonb_array_elements_text(t.after_json::jsonb) WITH ORDINALITY a(dep,pos))
                ELSE after_json END,
            launch_json=CASE WHEN launch_json::jsonb->>'inTarget'=$2 THEN
                jsonb_set(launch_json::jsonb,'{inTarget}',to_jsonb($3::text))::text ELSE launch_json END
            WHERE wid=app.current_wid() AND run_id=$1 AND status='waiting'
            AND (after_json::jsonb ? $2 OR launch_json::jsonb->>'inTarget'=$2)",run,s(&old,"name"),name);
        Ok(())
    }
    pub(super) async fn team_decide(&mut self, c: &Command<'_>) -> Result<V> {
        if c.run["status"] != "active" {
            return Ok(fail("请在协作进行中裁决"));
        }
        let a = c.args();
        let name = s(a, "worker");
        let w = self.team_worker(c.run_id(), name).await?;
        let worker = s(&w, "id");
        let gate = self.team_gate(worker).await?;
        if gate["phase"] != "needs_decision" || gate["implementer"] != worker {
            return Ok(fail("请指定待裁决的实现者"));
        }
        let choice = s(a, "decision");
        if gate["decision_id"].is_null()
            || a["assignmentId"] != gate["decision_id"]
            || !matches!(choice, "accept" | "extend" | "cancel")
        {
            let reason = c.cipher.decrypt(s(&gate, "decision_reason"))?;
            return Ok(fail(hint(name, &gate, &reason)));
        }
        if choice == "extend" && gate["extensions"].as_i64().unwrap_or(0) >= 2 {
            return Ok(fail(LIMIT));
        }
        if a.get("reviewRounds").is_some() {
            return Ok(fail("裁决不能指定 --review-rounds"));
        }
        let replacement = match dispatch::review_spec(a) {
            Ok(r) => r,
            Err(e) => return Ok(fail(e)),
        };
        if replacement.is_some() && choice != "extend" {
            return Ok(fail("仅 extend 可更换审查者"));
        }
        self.team_apply_run(&c.run, c.now, false).await?;
        match choice {
            "extend" => {
                let (phase, action, step) = next(&gate, replacement.is_some());
                let old = self.team_member(s(&gate, "reviewer")).await?;
                if let Some(mut spec) = replacement {
                    let Some(device) = c
                        .facts
                        .devices
                        .iter()
                        .find(|d| d["id"] == w["device_id"] && d["online"] == true)
                    else {
                        return Ok(fail("设备不在线"));
                    };
                    if !c.facts.synced || device["syncing"] == true {
                        return Ok(retry("目标设备正在同步状态，请稍后重试"));
                    }
                    if let Err(reason) =
                        dispatch::review_target(&self.team_settings().await?, device, &mut spec)
                    {
                        return Ok(fail(reason));
                    }
                    self.team_replace(c.cipher, &gate, &w, spec, c.now).await?
                } else if matches!(s(&old, "status"), "failed" | "stopped") {
                    self.team_replace(c.cipher, &gate, &w, old, c.now).await?
                }
                if exec!(
                    self,
                    "UPDATE app.cli_team_reviews SET phase=$2,action=$3,round=round+$4,extensions=extensions+1,max_rounds=max_rounds+1,pending_phase=NULL,decision_id=NULL,decision_kind=NULL,decision_reason=NULL,decision_version_json=NULL,stalled_at=NULL,updated_at=$5
                     WHERE wid=app.current_wid() AND implementer=$1 AND phase='needs_decision'
                       AND decision_id=$6 AND implementer_inputs=$7 AND round=$8",
                    worker,
                    phase,
                    action,
                    step,
                    c.now,
                    s(&gate, "decision_id"),
                    gate["implementer_inputs"].as_i64(),
                    gate["round"].as_i64()
                ) != 1 {
                    return Err(CoreError::Conflict);
                }
            }
            "accept" => {
                if !gate["pending_phase"].is_null() {
                    return Ok(fail("实现者尚未完成指派，不能验收"));
                }
                let session = c
                    .facts
                    .sessions
                    .get(s(&w, "session_key"))
                    .unwrap_or(&V::Null);
                let snapshot = probes::current(c.facts, &gate, &w);
                if !idle(session) || snapshot.is_none() {
                    return Ok(fail(
                        "无法确认实现者空闲或目录版本，请等待空闲后重新核对再裁决",
                    ));
                }
                let version = snapshot.ok_or(CoreError::Conflict)?;
                let incomplete = gate["implementer_inputs"].as_i64().unwrap_or(0) > 0
                    && gate["decision_version_json"].is_null()
                    && !c
                        .facts
                        .probes
                        .get(worker)
                        .is_some_and(|v| v["strong"] == true);
                if incomplete
                    || !gate["decision_version_json"]
                        .as_str()
                        .or(gate["version_json"].as_str())
                        .is_some_and(|v| same_version(v, version))
                {
                    if exec!(
                        self,
                        "UPDATE app.cli_team_reviews g SET decision_version_json=$2 WHERE wid=app.current_wid() AND implementer=$1 AND to_jsonb(g)=$3",
                        worker,
                        version.to_string(),
                        &gate
                    ) != 1
                    {
                        return Err(CoreError::Conflict);
                    }
                    return Ok(fail("目录版本已变化，请重新核对后再裁决。"));
                }
                if exec!(
                    self,
                    "UPDATE app.cli_team_reviews g SET phase='accepted',action=NULL,stalled_at=NULL,updated_at=$2 WHERE wid=app.current_wid() AND implementer=$1 AND to_jsonb(g)=$3",
                    worker,
                    c.now,
                    &gate
                ) != 1
                {
                    return Err(CoreError::Conflict);
                }
            }
            _ => self.team_end_review(c.cipher, &gate, false, c.now).await?,
        }
        self.team_close_decision(&gate, c.now, true).await?;
        Ok(json!({"ok":true,"text":format!("已裁决：{choice}。")}))
    }
    pub(super) async fn team_advance(
        &mut self,
        cipher: &WorkspaceCipher,
        facts: &Snapshot,
        g: &V,
        now: i64,
    ) -> Result<()> {
        let owner = s(g, "implementer");
        let run = s(g, "run_id");
        let reviewer = s(g, "reviewer");
        if self.team_has_stopping_handoff(run, owner, reviewer).await? {
            if !g["stalled_at"].is_null() {
                exec!(
                    self,
                    "UPDATE app.cli_team_reviews SET stalled_at=NULL WHERE wid=app.current_wid() AND implementer=$1",
                    owner
                );
            }
            return Ok(());
        }
        let author = self.team_member(owner).await?;
        let needs_decision = g["phase"] == "needs_decision";
        if needs_decision && (g["action"].is_null() || author["status"] != "active") {
            if !g["stalled_at"].is_null() {
                exec!(
                    self,
                    "UPDATE app.cli_team_reviews SET stalled_at=NULL WHERE wid=app.current_wid() AND implementer=$1",
                    owner
                );
            }
            return Ok(());
        }
        let critic = self.team_member(reviewer).await?;
        let session = facts
            .sessions
            .get(s(&author, "session_key"))
            .unwrap_or(&V::Null);
        let other = facts
            .sessions
            .get(s(&critic, "session_key"))
            .unwrap_or(&V::Null);
        let reviewing = g["phase"] == "reviewing";
        if reviewing
            && matches!(g["action"].as_str(), Some("review" | "recheck"))
            && critic["status"] != "starting"
        {
            // Wait for a complete device snapshot before treating a missing
            // session as gone. Replacement invalidates the current Git token.
            let ready = facts.devices.iter().any(|d| {
                d["id"] == author["device_id"]
                    && d["online"] == true
                    && d["syncing"] != true
                    && d["sessionsSynced"] != false
            });
            if !facts.synced || !ready || other["synced"] == false {
                return Ok(());
            }
            if reviewer_unusable(&critic, other, s(&author, "cwd")) {
                return self.team_replace(cipher, g, &author, critic, now).await;
            }
        }
        let target = if reviewing { reviewer } else { owner };
        let active = if reviewing { other } else { session };
        let last = one!(
            self,
            "SELECT to_jsonb(m) FROM app.cli_team_mail m WHERE wid=app.current_wid() AND run_id=$1 AND (sender=$2 OR recipient=$2) ORDER BY seq DESC LIMIT 1",
            run,
            format!("worker:{target}")
        );
        let waiting =
            matches!(s(&last, "type"), "question" | "escalation") && g["action"].is_null();
        // A later notice must not start the stall timer while the actual
        // task is still waiting to be delivered.
        let pending_task = g["action"].is_null()
            && one!(
                self,
                "SELECT to_jsonb(true)
            FROM app.cli_team_mail WHERE wid=app.current_wid() AND run_id=$1 AND recipient=$2
            AND type='task' AND status='pending' AND read_at IS NULL LIMIT 1",
                run,
                format!("worker:{target}")
            ) == true;
        if !facts.synced
            || pending_task
            || session["state"] == "running"
            || active["state"] == "running"
            || !session["pendingRequest"].is_null()
            || !other["pendingRequest"].is_null()
            || waiting
        {
            if !g["stalled_at"].is_null() {
                exec!(
                    self,
                    "UPDATE app.cli_team_reviews SET stalled_at=NULL WHERE wid=app.current_wid() AND implementer=$1",
                    owner
                );
            }
            return Ok(());
        }
        if needs_decision {
            if !g["stalled_at"].is_null() {
                exec!(
                    self,
                    "UPDATE app.cli_team_reviews SET stalled_at=NULL WHERE wid=app.current_wid() AND implementer=$1",
                    owner
                );
            }
        } else {
            let since = g["stalled_at"].as_i64().unwrap_or(now);
            if now - since >= 600000 {
                if reviewing {
                    self.team_retire(cipher, &critic, now).await?;
                    self.team_review_error(cipher, g, "审查流程停滞超时：投递未确认", now)
                        .await?;
                } else {
                    self.team_end_review(cipher, g, true, now).await?;
                    self.team_notice(cipher, run, "审查流程停滞超时：空闲且未收到有效汇报", now)
                        .await?;
                }
                return Ok(());
            }
            if g["stalled_at"].is_null() {
                exec!(
                    self,
                    "UPDATE app.cli_team_reviews SET stalled_at=$2 WHERE wid=app.current_wid() AND implementer=$1",
                    owner,
                    now
                );
            }
            if g["action"].is_null() {
                if idle(active)
                    && now - since >= 10000
                    && matches!(s(&last, "status"), "delivered" | "read")
                {
                    let task = self.team_task(target).await?;
                    let turn = active["turn"].as_i64().unwrap_or(0);
                    if exec!(
                        self,
                        "UPDATE app.cli_team_dispatches SET nudged_turn=$2 WHERE wid=app.current_wid() AND id=$1 AND status='running' AND pending_end_turn IS NULL AND nudged_turn IS DISTINCT FROM $2",
                        s(&task, "assignment_id"),
                        turn
                    ) > 0
                    {
                        self.team_mail(cipher,run,json!({"sender":"nex","recipient":format!("worker:{target}"),"type":"notice","subject":"等待汇报","body":"[NexAgent] Your turn ended without a report. If the task is done, run nex report; if you need the lead, run nex ask; if you are blocked, run nex escalate."}),now).await?;
                    }
                }
                return Ok(());
            }
        }
        if !reviewing
            && g["action"] == "fix"
            && author["status"] == "starting"
            && author["session_key"].is_null()
        {
            let device_ready = facts.devices.iter().any(|d| {
                d["id"] == author["device_id"] && d["online"] == true && d["syncing"] != true
            });
            if !device_ready {
                return Ok(());
            }
            let current = self.team_task(owner).await?;
            if current["status"] == "ready" && current["assignment_id"].is_null() {
                if exec!(
                    self,
                    "UPDATE app.cli_team_reviews current_gate SET action=NULL,stalled_at=NULL,updated_at=$2
                     WHERE wid=app.current_wid() AND implementer=$1 AND (to_jsonb(current_gate)-'stalled_at')=($3::jsonb-'stalled_at')",
                    owner,
                    now,
                    g
                ) == 0 {
                    return Ok(());
                }
                self.team_launch(cipher, facts, owner, s(&current, "id"), json!({}), now)
                    .await?;
            }
            return Ok(());
        }
        if !idle(session) || reviewing && !critic["session_key"].is_null() && !idle(other) {
            return Ok(());
        }
        let version = probes::current(facts, g, &author).unwrap_or(&V::Null);
        if g["action"] != "fix" && version.is_null() {
            return Ok(());
        }
        if g["action"] == "baseline" {
            exec!(
                self,
                "UPDATE app.cli_team_workers SET base_ref=coalesce($2,base_ref),cwd=coalesce($3,cwd) WHERE wid=app.current_wid() AND id=$1",
                owner,
                version["head"].as_str(),
                version["cwd"].as_str()
            );
            self.team_refresh_baseline(cipher, &author, version).await?;
            exec!(
                self,
                "UPDATE app.cli_team_reviews SET action=NULL,stalled_at=NULL,updated_at=$2 WHERE wid=app.current_wid() AND implementer=$1",
                owner,
                now
            );
            return Ok(());
        }
        if g["action"] == "recheck"
            && same_version(s(g, "version_json"), version)
            && facts.probes.get(owner).is_some_and(|v| v["strong"] == true)
        {
            if exec!(
                self,
                "UPDATE app.cli_team_reviews current_gate SET phase='accepted',action=NULL,stalled_at=NULL,updated_at=$2
                 WHERE wid=app.current_wid() AND implementer=$1 AND (to_jsonb(current_gate)-'stalled_at')=($3::jsonb-'stalled_at')",
                owner,
                now,
                g
            ) == 0 {
                return Ok(());
            }
            self.team_notice(cipher, run, "审查通过。", now).await?;
            return Ok(());
        }
        let current = self.team_task(owner).await?;
        let prior = self.team_task(reviewer).await?;
        let original = cipher.decrypt(s(&current, "spec"))?;
        let predecessor = if prior["result"].is_null() {
            one!(
                self,
                "SELECT to_jsonb(t.result) FROM app.cli_team_workers w
                JOIN app.cli_team_tasks t ON (w.wid,w.id)=(t.wid,t.worker_id)
                WHERE w.wid=app.current_wid() AND w.run_id=$1 AND w.review_replaced_by=$2
                AND t.result IS NOT NULL ORDER BY t.legacy_seq DESC LIMIT 1",
                run,
                reviewer
            )
        } else {
            V::Null
        };
        let previous: V = if let Some(enc) = prior["result"].as_str().or(predecessor.as_str()) {
            cipher.decrypt_json(enc)?
        } else {
            V::Null
        };
        let issues = previous["findings"]
            .as_array()
            .map(|v| json!(v).to_string())
            .unwrap_or_default();
        let text = format!(
            "第 {}/{} 轮{}\n{}\n目录：{}\n原任务：\n{}",
            g["round"],
            g["max_rounds"],
            if reviewing {
                "独立审查。只读检查，不要修改文件。"
            } else {
                "审查未通过。请按原任务逐项修复并汇报，说明未解决的问题。"
            },
            issues,
            s(&author, "cwd"),
            original.as_str()
        );
        if exec!(
            self,
            "UPDATE app.cli_team_reviews current_gate SET action=NULL,stalled_at=NULL,version_json=coalesce($2,version_json),implementer_inputs=0,updated_at=$3
             WHERE wid=app.current_wid() AND implementer=$1 AND (to_jsonb(current_gate)-'stalled_at')=($4::jsonb-'stalled_at')",
            owner,
            reviewing.then(|| version.to_string()),
            now,
            g
        ) == 0 {
            return Ok(());
        }
        if reviewing && critic["session_key"].is_null() {
            exec!(
                self,
                "UPDATE app.cli_team_workers SET cwd=$2,base_ref=coalesce(base_ref,$3) WHERE wid=app.current_wid() AND id=$1",
                reviewer,
                s(&author, "cwd"),
                author["base_ref"].as_str()
            );
            if prior["status"] == "ready" && prior["assignment_id"].is_null() {
                self.team_launch(cipher, facts, reviewer, s(&prior, "id"), json!({}), now)
                    .await?;
            } else {
                let task = id();
                let spec = compact(
                    json!({"engine":critic["engine"],"deviceId":author["device_id"],"inTarget":"here","cwd":author["cwd"],"permissions":"full","model":critic["model"],"effort":critic["effort"],"reuse":"never"}),
                );
                exec!(
                    self,
                    "INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,role,title,spec,launch_json,status,rounds,created_at,updated_at) VALUES(app.current_wid(),$1,$2,$3,'审查',$4,$5,$6,'ready',1,$7,$7)",
                    &task,
                    run,
                    reviewer,
                    s(&critic, "title"),
                    cipher.encrypt(&text)?,
                    spec.to_string(),
                    now
                );
                self.team_launch(cipher, facts, reviewer, &task, json!({}), now)
                    .await?;
            }
        } else {
            let t = if reviewing { &prior } else { &current };
            self.team_follow_up(cipher, t, target, &text, now).await?;
            self.team_mail(cipher,run,json!({"type":"task","sender":"lead","recipient":format!("worker:{target}"),"subject":t["title"],"body":text,"payload":{"cardKind":"task","cwd":author["cwd"]}}),now).await?;
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn imported_version_ignores_object_order_and_absent_changes_only() {
        let legacy = r#"{"cwd":"a","head":"h","base":null,"changes":null,"fingerprint":"v"}"#;
        let mut current = json!({"base":null,"cwd":"a","fingerprint":"v","head":"h"});
        assert!(same_version(legacy, &current));
        current["changes"] = json!([]);
        assert!(!same_version(legacy, &current));
        current["changes"] = V::Null;
        current["fingerprint"] = "other".into();
        assert!(!same_version(legacy, &current));
        assert!(!same_version("bad", &current));
    }
    #[test]
    fn replacement_requires_enabled_and_installed_engine_and_unambiguous_model() {
        let cfg = json!({"enabledEngines":["pi"]});
        let d = json!({"online":true,"engines":["pi"],"catalogs":{"pi":{"models":[{"id":"m1","label":"first"},{"id":"m2","label":"second"}]}}});
        let mut spec = json!({"engine":"pi","model":"first"});
        assert!(dispatch::review_target(&json!({}), &d, &mut spec).is_err());
        assert!(dispatch::review_target(&cfg, &json!({"online":true}), &mut spec).is_err());
        dispatch::review_target(&cfg, &d, &mut spec).unwrap();
        assert_eq!(spec["model"], "m1");
        spec["model"] = "missing".into();
        assert!(dispatch::review_target(&cfg, &d, &mut spec).is_err());
    }
    #[test]
    fn reviewer_queue_or_directory_can_invalidate_the_reservation() {
        let w = json!({"status":"active"});
        let session = json!({"online":true,"state":"idle","cwd":"/work/"});
        assert!(!reviewer_unusable(&w, &session, "/work"));
        assert!(reviewer_unusable(&w, &session, "/other"));
        for (k, v) in [
            ("online", json!(false)),
            ("state", json!("stopped")),
            ("archived", json!(true)),
            ("queue", json!({"entries":[{"status":"uncertain"}]})),
            ("queuePaused", json!(true)),
        ] {
            let mut other = session.clone();
            other[k] = v;
            assert!(reviewer_unusable(&w, &other, "/work"));
        }
    }
    #[test]
    fn extension_preserves_unfinished_work() {
        let mut g = json!({"decision_kind":"fail"});
        assert_eq!(next(&g, false), ("fixing", Some("fix"), 0));
        assert_eq!(next(&g, true), ("reviewing", Some("review"), 1));
        g["pending_phase"] = "implementing".into();
        assert_eq!(next(&g, true), ("implementing", None, 0));
    }
}
