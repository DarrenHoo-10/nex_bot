use super::*;
fn recipient(c: &Command<'_>) -> String {
    if c.worker.is_null() {
        "lead".into()
    } else {
        format!("worker:{}", s(&c.worker, "id"))
    }
}
impl PgWrite {
    pub(super) async fn team_mail_budget(
        &mut self,
        c: &Command<'_>,
        lead: bool,
    ) -> Result<Option<V>> {
        // Migration 143 ran on SQLite. Never rewrite an explicit imported limit.
        let cap = parse(&c.run, "limits_json")["mailPerHour"]
            .as_i64()
            .unwrap_or(DEFAULT_MAIL_PER_HOUR);
        let used: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.cli_team_mail
             WHERE wid=app.current_wid() AND run_id=$1 AND created_at >= $2",
        )
        .bind(c.run_id())
        .bind(c.now - 3_600_000)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if used >= cap {
            let reason = format!("已达到每小时协作消息上限（{cap} 条）");
            exec!(
                self,
                "UPDATE app.cli_team_runs SET limit_hit=$2,updated_at=$3 WHERE wid=app.current_wid() AND id=$1",
                c.run_id(),
                &reason,
                c.now
            );
            return Ok(Some(fail(reason)));
        }
        if lead {
            let count=one!(self,"SELECT to_jsonb(count(*)) FROM app.cli_team_mail WHERE wid=app.current_wid() AND run_id=$1 AND recipient='lead' AND status IN ('pending','queued')",c.run_id()).as_i64().unwrap_or_default();
            if count >= 10 {
                return Ok(Some(fail(format!(
                    "主会话 的待投递协作消息队列已满（{count}/10 条），请等待对方处理或读取后再发"
                ))));
            }
        }
        Ok(None)
    }

    async fn team_consume(&mut self, c: &Command<'_>, row: &V) -> Result<()> {
        let mid = s(row, "id");
        exec!(
            self,
            "UPDATE app.cli_team_mail SET status='read',read_at=$2,delivered_at=coalesce(delivered_at,$2) WHERE wid=app.current_wid() AND id=$1 AND read_at IS NULL",
            mid,
            c.now
        );
        if !row["outbox_id"].is_null()
            && row["status"] == "queued"
            && !s(row, "delivery_request_id").starts_with("team-steer:")
            && one!(
                self,
                "SELECT to_jsonb(true) FROM app.cli_team_mail WHERE wid=app.current_wid() AND run_id=$1 AND recipient=$2 AND (outbox_id=$3 OR delivery_request_id=$4) AND read_at IS NULL AND status IN ('queued','pending') LIMIT 1",
                c.run_id(),
                recipient(c),
                row["outbox_id"].as_str(),
                row["delivery_request_id"].as_str()
            ) != true
        {
            self.team_stage(c.cipher,json!({"op":"withdraw","id":format!("withdraw:{mid}"),"outboxId":row["outbox_id"],"sessionKey":c.key,"requestId":row["delivery_request_id"].as_str().map(str::to_owned).unwrap_or_else(||format!("team-mail:{mid}"))}),c.now).await?
        }
        Ok(())
    }
    async fn team_unread(&mut self, c: &Command<'_>) -> Result<Vec<V>> {
        Ok(rows!(
            self,
            "SELECT to_jsonb(m)||jsonb_build_object('label',CASE m.sender WHEN 'lead' THEN '主会话' WHEN 'nex' THEN 'NexAgent' ELSE coalesce(w.name,m.sender) END) FROM app.cli_team_mail m LEFT JOIN app.cli_team_workers w ON w.wid=m.wid AND w.run_id=m.run_id AND m.sender='worker:'||w.id WHERE m.wid=app.current_wid() AND m.run_id=$1 AND m.recipient=$2 AND m.read_at IS NULL AND m.status<>'held' AND coalesce(m.hold_reason,'') NOT IN ('denied','cancelled','withdrawn') ORDER BY m.seq LIMIT 100",
            c.run_id(),
            recipient(c)
        ))
    }
    pub(super) async fn team_inbox(&mut self, c: &Command<'_>) -> Result<V> {
        let cmd = c.call.command.as_str();
        let run = c.run_id();
        let a = c.args();
        let mut ids = vec![];
        let mut items = vec![];
        let mut text = String::new();
        if cmd == "pull-ack" {
            if !c.call.native || !c.worker.is_null() {
                return Ok(fail("内部命令仅限原生主会话使用"));
            }
            if s(a, "runId").is_empty() {
                return Ok(fail("缺少 runId"));
            }
            let Some(wanted) = a["ids"].as_array() else {
                return Ok(fail("缺少或无效的 ids 数组"));
            };
            if wanted.iter().take(100).any(|v| {
                v.as_str()
                    .is_none_or(|v| v.trim().is_empty() || v.len() > 128)
            }) {
                return Ok(fail("ids 包含无效项"));
            }
            if a["runId"] != run || !matches!(s(&c.run, "status"), "active" | "paused") {
                return Ok(fail("找不到属于当前主会话的活跃协作"));
            }
            let pull_only = !c
                .facts
                .sessions
                .get(&c.key)
                .is_some_and(approvals::can_push);
            for id in wanted.iter().take(100).filter_map(V::as_str).map(str::trim) {
                if exec!(
                    self,
                    "UPDATE app.cli_team_mail m SET status='delivered',delivered_at=$3,hold_reason='pull'
                     WHERE wid=app.current_wid() AND run_id=$1 AND id=$2 AND recipient='lead' AND status='pending'
                     AND (hold_reason='pull' OR ($4 AND hold_reason IS NULL AND NOT EXISTS (
                       SELECT FROM app.cli_team_effects e JOIN app.outbox o USING(wid,effect_key)
                       WHERE e.wid=m.wid AND e.mail_id=m.id AND o.state IN ('sending','unknown'))))
                     AND outbox_id IS NULL AND delivered_at IS NULL AND read_at IS NULL",
                    run,
                    id,
                    c.now,pull_only
                ) == 1
                {
                    ids.push(V::from(id))
                }
            }
            return Ok(json!({"ok":true,"data":{"runId":run,"acked":ids.len(),"ids":ids}}));
        }
        if c.run.is_null() {
            return Ok(success("没有新消息。", json!({"messages":[]})));
        }
        let mut worker_assign = String::new();
        let worker_readonly = !c.worker.is_null() && c.worker["permissions"] == "readonly";
        if !c.worker.is_null() {
            let worker_id = s(&c.worker, "id");
            let g = self.team_gate(worker_id).await?;
            if !g.is_null()
                && (!g["action"].is_null()
                    || c.run["status"] != "active"
                    || c.facts.automation_paused
                    || matches!(s(&g, "phase"), "accepted" | "cancelled" | "failed"))
            {
                return Ok(fail("当前没有可执行的审查指派"));
            }
            let active_task = self.team_task(worker_id).await?;
            worker_assign = s(&active_task, "assignment_id").trim().to_owned();
        }
        self.team_restore_mail(run, Some(&recipient(c))).await?;
        let unread = self.team_unread(c).await?;
        let filtered: Vec<V> = if c.worker.is_null() {
            unread.into_iter().take(50).collect()
        } else if worker_assign.is_empty() {
            vec![]
        } else {
            unread
                .into_iter()
                .filter(|m| {
                    let payload = parse(m, "payload_json");
                    payload["assignmentId"].as_str().map(str::trim) == Some(worker_assign.as_str())
                })
                .take(50)
                .collect()
        };
        for m in filtered {
            let mid = s(&m, "id");
            let sender = s(&m, "label");
            let ty = s(&m, "type");
            let title = s(&m, "subject");
            let body = c.cipher.decrypt(s(&m, "body"))?;
            let mut payload = parse(&m, "payload_json");
            if !payload.is_object() {
                payload = json!({})
            }
            self.team_consume(c, &m).await?;
            if !text.is_empty() {
                text.push_str("\n\n---\n\n")
            }
            text.push_str(&format!(
                "[NexAgent team] From {sender} · {ty} · {title} (id={mid})\n{}",
                body.as_str()
            ));
            if ty == "question" {
                text.push_str(&format!(
                    "\n回复方式：`nex reply {mid} --text \"<你的答复>\"`"
                ))
            } else if !c.worker.is_null() && ty == "message" {
                let msg_assign = payload["assignmentId"]
                    .as_str()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .unwrap_or(&worker_assign);
                text.push_str(&format!(
                    "\n{}",
                    help::worker_followup_footer(worker_readonly, msg_assign)
                ));
            }
            items.push(json!({"id":mid,"seq":m["seq"],"sender":sender,"type":ty,"subject":title,"body":body.as_str(),"payload":payload,"createdAt":m["created_at"]}))
        }
        if items.is_empty() {
            text = "没有未读协作消息。".into()
        }
        Ok(success(text, json!({"messages":items})))
    }
    pub(super) async fn team_task_details(&mut self, c: &Command<'_>) -> Result<V> {
        let w = &c.worker;
        let worker = s(w, "id");
        let run = c.run_id();
        match s(&c.run, "status") {
            "active" => {}
            "paused" => return Ok(fail("当前协作已暂停，请等待用户恢复后再读取任务")),
            _ => return Ok(fail("当前协作已结束，请勿继续执行")),
        }
        if w["status"] == "stopped" {
            return Ok(fail("当前工人已停止，请勿继续执行"));
        }
        let task = self.team_task(worker).await?;
        if task.is_null() {
            return Ok(fail("当前没有分配给你的任务"));
        }
        if matches!(s(&task, "status"), "cancelled" | "blocked") {
            return Ok(fail("当前任务已取消或阻塞，请勿执行"));
        }
        let gate = self.team_gate(worker).await?;
        if !gate.is_null()
            && (!gate["action"].is_null()
                || task["assignment_status"] != "running"
                || matches!(s(&gate, "phase"), "accepted" | "cancelled" | "failed")
                || c.facts.automation_paused)
        {
            return Ok(fail("目前没有可执行的审查流程指派，请结束本轮等待。"));
        }
        let assign = s(&task, "assignment_id").trim().to_owned();
        if assign.is_empty() {
            return Ok(fail("当前没有有效指派，请勿继续执行"));
        }
        self.team_restore_mail(run, Some(&recipient(c))).await?;
        let task_mails = rows!(
            self,
            "SELECT to_jsonb(m) FROM app.cli_team_mail m WHERE wid=app.current_wid() AND run_id=$1 AND recipient=$2 AND type='task' ORDER BY seq DESC",
            run,
            recipient(c)
        );
        let initial = task_mails
            .iter()
            .find(|m| {
                parse(m, "payload_json")["assignmentId"]
                    .as_str()
                    .map(str::trim)
                    == Some(assign.as_str())
            })
            .or_else(|| {
                (task["rounds"].as_i64().unwrap_or(1) == 1)
                    .then(|| {
                        task_mails
                            .iter()
                            .find(|m| parse(m, "payload_json")["assignmentId"].is_null())
                    })
                    .flatten()
            });
        if initial.is_some_and(|m| {
            matches!(s(m, "hold_reason"), "cancelled" | "denied" | "withdrawn")
        }) {
            return Ok(fail("当前任务已取消，请勿执行。"));
        }
        let original_spec = c.cipher.decrypt(s(&task, "spec"))?.to_string();
        let follow_body = task["followup_spec"]
            .as_str()
            .map(|enc| c.cipher.decrypt_json::<V>(enc))
            .transpose()?
            .and_then(|v| {
                v["body"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            });
        let spec = if !gate.is_null() {
            follow_body.clone().unwrap_or_else(|| original_spec.clone())
        } else {
            original_spec
        };
        let follow_section = if gate.is_null() { follow_body } else { None };
        let mut followups = vec![];
        for m in self.team_unread(c).await? {
            let payload = parse(&m, "payload_json");
            if payload["assignmentId"].as_str().map(str::trim) != Some(assign.as_str()) {
                continue;
            }
            self.team_consume(c, &m).await?;
            if m["type"] != "task" {
                followups.push(format!(
                    "[{}] {}\n{}",
                    s(&m, "type"),
                    s(&m, "subject"),
                    c.cipher.decrypt(s(&m, "body"))?.as_str()
                ))
            }
        }
        let mut data = compact(
            json!({"runId":run,"taskId":task["id"],"assignmentId":assign,"worker":w["name"],"role":w["role"],"title":task["title"],"cwd":w["cwd"],"baseRef":w["base_ref"],"spec":spec,"followUp":follow_section,"followups":followups}),
        );
        let role = s(w, "role");
        let read_only = w["permissions"] == "readonly";
        let review = role.to_lowercase().contains("review")
            || ["审查", "评审", "验收", "复核"]
                .iter()
                .any(|k| role.contains(k));
        let mut text = help::worker_rules(read_only, review, Some(&assign));
        text.push_str(&format!("\n\n# 当前任务：{}", s(&task, "title")));
        if !role.is_empty() {
            text.push_str(&format!("\n角色：{role}"))
        }
        text.push_str(&format!(
            "\n工人代号：{}\n指派编号（assignmentId）：{}\n工作目录：{}",
            s(w, "name"),
            assign,
            s(w, "cwd")
        ));
        if let Some(base) = w["base_ref"].as_str() {
            text.push_str(&format!("\n基线提交（base_ref）：{base}"))
        }
        text.push_str(&format!("\n\n## 任务说明\n{spec}\n"));
        if let Some(ref follow) = follow_section {
            text.push_str(&format!("\n## 本轮跟进要求\n{follow}\n"));
        }
        if !followups.is_empty() {
            text.push_str(&format!("\n## 主控补充消息\n{}\n", followups.join("\n")))
        }
        if !gate.is_null() {
            data["phase"] = gate["phase"].clone();
            data["reviewRound"] = gate["round"].clone();
            data["reviewRounds"] = gate["max_rounds"].clone();
            text.push_str(&format!("本次指派编号 {assign}。汇报、提问与升级均使用这个编号：nex report --assignment {assign} --outcome succeeded --brief \"<简报>\"（MCP nex_report 传 assignmentId）；提问或升级阻塞用 nex ask --assignment {assign} --text \"...\" / nex escalate --assignment {assign} --file <路径>。\n"));
            text.push_str(if gate["reviewer"]==worker{"完成审查必须加 --verdict pass（无问题）或 --verdict fail（必须用 --findings 附 JSON 数组，逐项给出 file、issue、severity，可含 line）。无法审查用 --outcome failed。"}else{"汇报前停止全部写入和后台写入任务。无法完成用 --outcome failed。"});
            text.push_str("\n汇报后立即结束本轮。")
        } else if read_only {
            text.push_str(&format!("\n当前指派编号 {assign}。完成后请用 `nex_report`（传入 `assignmentId: \"{assign}\"`）提交 outcome、brief 和 body，可附 findings；提问或遇到阻塞用 `nex_ask` / `nex_escalate`（均传入 `assignmentId: \"{assign}\"`），然后结束本轮。"))
        } else {
            text.push_str(&format!("\n当前指派编号 {assign}。完成后请运行 `nex report --assignment {assign} --outcome succeeded --brief \"<1-3 句简报>\" --file <汇报文件>`（审查类可附 `--findings <JSON 数组文件路径或带引号的数组>`；提问用 `nex ask --assignment {assign} --text \"...\"`；遇到无法解决的阻塞用 `--outcome failed` 或 `nex escalate --assignment {assign} --file <路径>`），然后结束本轮。"))
        }
        Ok(success(text, data))
    }
    pub(super) async fn team_worker_message(&mut self, c: &Command<'_>) -> Result<V> {
        let a = c.args();
        let worker = s(&c.worker, "id");
        let run = c.run_id();
        if !matches!(s(&c.run, "status"), "active" | "paused") {
            return Ok(fail("当前协作已结束"));
        }
        if c.call.command == "ask" && c.run["status"] == "paused" {
            return Ok(fail("协作已暂停，等待用户恢复"));
        }
        if !c.worker["review_replaced_by"].is_null() {
            return Ok(fail("审查工人已被替换"));
        }
        if c.worker["status"] == "stopped" {
            return Ok(fail("当前工人已停止，请勿继续操作"));
        }
        let t = self.team_task(worker).await?;
        let assign = s(&t, "assignment_id").trim().to_owned();
        if t.is_null() || assign.is_empty() {
            return Ok(fail("没有找到进行中的指派"));
        }
        if matches!(s(&t, "status"), "cancelled" | "blocked") {
            return Ok(fail("当前任务已取消或阻塞，请勿继续操作"));
        }
        if t["assignment_status"] != "running" {
            return Ok(fail("该指派已结束"));
        }
        let gate = self.team_gate(worker).await?;
        let launch_json = parse(&t, "launch_json");
        let handoff_count = launch_json["a2a"]["handoffCount"].as_i64().unwrap_or(0);
        let has_superseded = launch_json["a2a"]["supersededAssignments"]
            .as_array()
            .is_some_and(|items| !items.is_empty());
        let explicit_required =
            !gate.is_null() || t["rounds"].as_i64().unwrap_or(1) > 1 || handoff_count > 0 || has_superseded;
        if let Some(raw_assign) = a.get("assignmentId") {
            let req_assign = raw_assign.as_str().map(str::trim).unwrap_or("");
            let superseded = launch_json["a2a"]["supersededAssignments"]
                .as_array()
                .is_some_and(|items| {
                    items.iter().any(|v| v.as_str().map(str::trim) == Some(req_assign))
                });
            if req_assign.is_empty() || superseded || req_assign != assign.as_str() {
                return Ok(fail("指派编号缺失或已过期，请核对 nex task，禁止用旧编号提交操作"));
            }
        } else if explicit_required {
            return Ok(fail("指派编号缺失或已过期，请核对 nex task，禁止用旧编号提交操作"));
        }
        let (ty, subject, answer) = match c.call.command.as_str() {
            "note" => {
                let text = field(a, &["text", "body"], 2000);
                if text.is_empty() {
                    return Ok(fail("缺少进度内容：`nex note --text <进度>`"));
                }
                exec!(
                    self,
                    "UPDATE app.cli_team_workers SET progress_note=$2,progress_at=$3,updated_at=$3 WHERE wid=app.current_wid() AND id=$1",
                    worker,
                    c.cipher.encrypt(&text)?,
                    c.now
                );
                return Ok(success(
                    "已记录进度（不会打扰主会话）。",
                    json!({"assignmentId":assign}),
                ));
            }
            "ask" => {
                if body(a).is_empty() {
                    return Ok(fail("缺少提问内容：`nex ask --text <问题>`"));
                }
                (
                    "question",
                    "提问",
                    "问题已发给主会话。请结束本轮等待答复，不要轮询。",
                )
            }
            _ => {
                if body(a).is_empty() {
                    return Ok(fail(
                        "缺少升级说明：`nex escalate --file <路径>` 或 `--text`",
                    ));
                }
                (
                    "escalation",
                    "阻塞升级",
                    "已向主会话上报阻塞。请停下等待主会话处理。",
                )
            }
        };
        if let Some(error) = self.team_mail_budget(c, true).await? {
            return Ok(error);
        }
        let options = strings(&a["options"], 10);
        let mut content = field(
            a,
            &["body", "text"],
            if ty == "question" { 16000 } else { 32000 },
        );
        if ty == "question" && !options.is_empty() {
            content.push_str(&format!("\n\n可选项：{}", options.join(" / ")))
        }
        let mid=self.team_mail(c.cipher,run,json!({"sender":recipient(c),"recipient":"lead","type":ty,"subject":format!("{subject} · {}",s(&c.worker,"title")),"body":content,"payload":compact(json!({"workerName":c.worker["name"],"role":c.worker["role"],"brief":a["brief"],"sourceSessionKey":c.key,"actorEngine":c.worker["engine"],"assignmentId":assign,"options":strings(&a["options"],10),"callRequestId":c.request,"blocker":a["blocker"],"needsHelp":a["needsHelp"]}))}),c.now).await?;
        Ok(success(answer, json!({"mailId":mid,"assignmentId":assign})))
    }
    pub(super) async fn team_lead_message(&mut self, c: &Command<'_>) -> Result<V> {
        let a = c.args();
        let run = c.run_id();
        let reply = c.call.command == "reply";
        if c.run.is_null() {
            return Ok(fail(if reply {
                "当前没有进行中的协作"
            } else {
                "当前没有进行中的协作，请先用 `nex start` 派出工人"
            }));
        }
        if c.run["status"] == "paused" {
            return Ok(fail(if reply {
                "当前协作已暂停"
            } else {
                "当前协作已暂停，等待用户恢复后再发消息"
            }));
        }
        let text = body(a);
        let mail = field(a, &["mailId", "id"], 128);
        let mut question = V::Null;
        let w = if reply {
            if mail.is_empty() {
                return Ok(fail(
                    "缺少要回复的消息 ID：`nex reply <消息ID> --text <答复>`",
                ));
            }
            if text.is_empty() {
                return Ok(fail("缺少答复内容"));
            }
            question = one!(
                self,
                "SELECT to_jsonb(m) FROM app.cli_team_mail m WHERE wid=app.current_wid() AND run_id=$1 AND id=$2 AND recipient='lead' AND type='question' AND NOT EXISTS(SELECT FROM app.cli_team_mail a WHERE a.wid=m.wid AND a.run_id=m.run_id AND a.reply_to=m.id AND a.type='answer')",
                run,
                &mail
            );
            if question.is_null() {
                return Ok(fail(format!("找不到待回答的提问消息：{mail}")));
            }
            one!(
                self,
                "SELECT to_jsonb(w) FROM app.cli_team_workers w WHERE wid=app.current_wid() AND run_id=$1 AND 'worker:'||id=$2",
                run,
                s(&question, "sender")
            )
        } else {
            let name = field(a, &["worker", "target"], 64);
            if name.is_empty() {
                return Ok(fail(
                    "缺少目标工人名称，例如 `nex send agy-1 --file fixes.md`",
                ));
            }
            if text.is_empty() {
                return Ok(fail("缺少消息正文，请使用 `--file <路径>` 或 `--text`"));
            }
            if a["steer"] == true && a["queue"] == true {
                return Ok(fail("`--steer` 与 `--queue` 不能同时使用"));
            }
            if !matches!(s(a, "mode"), "" | "queue" | "steer") {
                return Ok(fail(
                    "无效的投递方式，请使用 `queue`（排队）或 `steer`（直接引导）",
                ));
            }
            let w = self.team_worker(run, &name).await?;
            if w.is_null() {
                return Ok(fail(format!("找不到工人 {name}")));
            }
            w
        };
        if w.is_null() {
            return Ok(fail("提问的工人不存在"));
        }
        let name = s(&w, "name");
        let worker = s(&w, "id");
        let to = format!("worker:{worker}");
        if !w["review_replaced_by"].is_null() {
            return Ok(fail("审查工人已被替换"));
        }
        if w["status"] == "stopped" {
            return Ok(fail(format!(
                "工人 {name} 已停止，请用 `nex start` 重新派活"
            )));
        }
        let failed = w["status"] == "failed";
        if failed && !revive::alive(c.facts, s(&w, "session_key"), false) {
            return Ok(fail(format!(
                "工人 {name} 失败且其会话已不在设备上，请用 `nex start` 重新派活"
            )));
        }
        if failed && !self.team_revivable(&w).await? {
            return Ok(fail(format!(
                "工人 {name} 失败且无法恢复，请用 `nex start` 重新派活"
            )));
        }
        if w["session_key"].is_null() {
            return Ok(fail(format!("工人 {name} 尚未启动完成，无法发送消息")));
        }
        let task = self.team_task(worker).await?;
        let gate = self.team_gate(worker).await?;
        let follow = task["assignment_status"] == "reported"
            || !reply
                && failed
                && !task.is_null()
                && (task["assignment_id"].is_null()
                    || matches!(s(&task, "assignment_status"), "failed" | "stopped"));
        let assign_id = s(&task, "assignment_id").trim().to_owned();
        let q = parse(&question, "payload_json");
        if reply {
            let q_assign = q["assignmentId"].as_str().map(str::trim);
            let can_answer_failed = gate.is_null() && failed && task["assignment_status"] == "failed";
            if assign_id.is_empty()
                || (task["assignment_status"] != "running" && !can_answer_failed)
                || ((q_assign.is_some()
                    || !gate.is_null()
                    || task["rounds"].as_i64().unwrap_or(1) > 1)
                    && q_assign != Some(assign_id.as_str()))
            {
                return Ok(fail("该问题的指派已结束"));
            }
        } else if task.is_null()
            || (!follow
                && (assign_id.is_empty()
                    || !matches!(s(&task, "assignment_status"), "running" | "starting")))
        {
            return Ok(fail("当前工人没有有效的活跃指派，请重新派活后再发消息"));
        }
        if follow && !gate.is_null() {
            return Ok(fail(
                "该工人由审查流程调度，不能手动开启新一轮。待裁决时请用 nex decide。",
            ));
        }
        if let Some(error) = self.team_mail_budget(c, false).await? {
            return Ok(error);
        }
        let steer = !reply && (a["mode"] == "steer" || a["steer"] == true);
        let mode = if steer { "steer" } else { "queue" };
        let count=one!(self,"SELECT to_jsonb(count(*)) FROM app.cli_team_mail WHERE wid=app.current_wid() AND run_id=$1 AND recipient=$2 AND status IN ('pending','queued')",run,&to).as_i64().unwrap_or_default();
        if steer {
            let session = c
                .facts
                .sessions
                .get(s(&w, "session_key"))
                .unwrap_or(&V::Null);
            if session["state"] == "idle" && (count > 0 || session["queued"] == true) {
                return Ok(fail("目标会话当前空闲但已有排队消息待处理"));
            }
            if !matches!(s(session, "state"), "idle" | "running") {
                return Ok(fail(format!(
                    "目标会话当前状态（{}）不可直接引导",
                    s(session, "state")
                )));
            }
        }
        if !steer && count >= 10 {
            return Ok(fail(format!(
                "{name} 的待投递协作消息队列已满（{count}/10 条），请等待对方处理后再发，或按需用 `--steer` 直接引导 / `nex stop {name}` 停止后重派"
            )));
        }
        if failed && !steer && !self.team_revive(&w, c.now, follow).await? {
            return Ok(fail(format!(
                "工人 {name} 失败且无法恢复，请用 `nex start` 重新派活"
            )));
        }
        if reply {
            exec!(
                self,
                "UPDATE app.cli_team_mail SET status='read',read_at=coalesce(read_at,$2)
                WHERE wid=app.current_wid() AND id=$1",
                &mail,
                c.now
            );
        }
        let bound_assign = if follow { id() } else { assign_id.clone() };
        if follow && !steer {
            self.team_follow_up_with_id(c.cipher, &task, worker, &text, c.now, Some(&bound_assign))
                .await?;
        }
        let mid=self.team_mail(c.cipher,run,json!({"sender":"lead","recipient":to,"type":if reply{"answer"}else{"message"},"replyTo":question["id"],"subject":format!("{} · {}",if reply{"答复"}else if follow{"跟进要求"}else{"补充说明"},s(&task,"title")),"body":text,"mode":mode,"reviveAt":(steer && failed).then(||w["updated_at"].clone()),"receipt":steer.then(||c.receipt()),"follow":follow,"previous":task["assignment_id"],"nextAssignmentId":(follow && steer).then_some(bound_assign.as_str()),"taskId":task["id"],"idle":c.facts.sessions.get(s(&w,"session_key")).is_some_and(|v|v["state"]=="idle"),"payload":compact(json!({"assignmentId":&bound_assign,"deliveryMode":mode,"callRequestId":c.request,"workerName":name,"role":w["role"],"taskTitle":task["title"],"steerActivityAt":steer.then(||c.facts.sessions.get(s(&w,"session_key")).map(|session|&session["lastActivityAt"])),"previousEnd":steer.then(||c.facts.sessions.get(s(&w,"session_key")).map(|session|&session["turnDeviceEndedAt"]))}))}),c.now).await?;
        if reply {
            return Ok(success(
                format!("已向 {name} 发送答复。请结束本轮等待对方继续工作并汇报。"),
                json!({"mailId":mid,"worker":name,"assignmentId":bound_assign}),
            ));
        }
        if steer {
            return Ok(unknown(&c.request));
        }
        Ok(success(
            format!(
                "已把{}交给 {name}，NexBot 会在对方空闲时投递，投递失败会通知你。请结束本轮等待对方汇报，不要轮询。",
                if follow { "跟进任务" } else { "消息" }
            ),
            json!({"runId":run,"taskId":task["id"],"assignmentId":bound_assign,"mailId":mid,"worker":name,"followUp":follow,"mode":mode,"queued":count+1,"queueLimit":10}),
        ))
    }
    pub(super) async fn team_follow_up(
        &mut self,
        cipher: &WorkspaceCipher,
        task: &V,
        w: &str,
        text: &str,
        now: i64,
    ) -> Result<String> {
        self.team_follow_up_with_id(cipher, task, w, text, now, None)
            .await
    }
    pub(super) async fn team_follow_up_with_id(
        &mut self,
        cipher: &WorkspaceCipher,
        task: &V,
        w: &str,
        text: &str,
        now: i64,
        assignment_override: Option<&str>,
    ) -> Result<String> {
        self.team_can_assign(s(task, "run_id")).await?;
        let member = self.team_member(w).await?;
        self.team_can_use_key(s(&member, "session_key")).await?;
        let assignment = assignment_override.map(str::to_owned).unwrap_or_else(id);
        exec!(
            self,
            "INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,status,followup_spec,created_at,updated_at) VALUES(app.current_wid(),$1,$2,$3,'running',$4,$5,$5)",
            &assignment,
            s(task, "id"),
            w,
            cipher.encrypt_json(&json!({"body":text}))?,
            now
        );
        exec!(
            self,
            "UPDATE app.cli_team_tasks SET status='running',rounds=rounds+1,updated_at=$2 WHERE wid=app.current_wid() AND id=$1",
            s(task, "id"),
            now
        );
        Ok(assignment)
    }
}
