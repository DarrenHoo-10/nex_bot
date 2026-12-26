use super::*;

pub struct Work {
    pub operation: V,
    attempt: Option<Attempt>,
    key: EffectKey,
    proof: Option<Uuid>,
}
impl Work {
    pub fn lookup(&self) -> bool {
        self.attempt.is_none() || self.operation["lookupOnly"] == true
    }
}
impl PgWrite {
    pub(super) async fn team_stage(
        &mut self,
        cipher: &WorkspaceCipher,
        op: V,
        now: i64,
    ) -> Result<()> {
        let key = EffectKey::new(TOPIC, s(&op, "id"), s(&op, "op"), 0)?;
        let payload = cipher.encrypt_json(&op)?;
        if exec!(
            self,
            "INSERT INTO app.cli_team_effects(wid,effect_key,operation,run_id,worker_id,mail_id,payload,due_ms) VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7) ON CONFLICT DO NOTHING",
            key.as_str(),
            s(&op, "op"),
            op["runId"].as_str(),
            op["workerId"].as_str(),
            op["mailId"].as_str(),
            payload,
            now
        ) == 1
        {
            self.enqueue(Effect {
                wid: self.context().wid(),
                key,
                kind: TOPIC.into(),
                payload_ref: s(&op, "id").to_owned(),
                due_ms: now,
            })
            .await?;
            self.notify_on_commit(TOPIC)
        }
        Ok(())
    }
    pub(super) async fn team_mail(
        &mut self,
        cipher: &WorkspaceCipher,
        run: &str,
        m: V,
        now: i64,
    ) -> Result<String> {
        let mid = id();
        // seq is a per-run cursor. Take the run lock even for inserts from recovery.
        let (lead,pull):(String,bool)=sqlx::query_as("SELECT lead_key,coalesce(limits_json::jsonb->>'leadPull'='true',false) FROM app.cli_team_runs WHERE wid=app.current_wid() AND id=$1 FOR UPDATE").bind(run).fetch_one(self.connection()).await.map_err(db_error)?;
        let recipient = s(&m, "recipient");
        let w = recipient.strip_prefix("worker:");
        let target = if let Some(worker) = w {
            one!(
                self,
                "SELECT to_jsonb(session_key) FROM app.cli_team_workers WHERE wid=app.current_wid() AND run_id=$1 AND id=$2 AND session_key IS NOT NULL",
                run,
                worker
            )
        } else {
            V::String(lead.clone())
        };
        let mut payload = m["payload"].clone();
        if m["type"] == "task" {
            if !payload.is_object() {
                payload = json!({})
            }
            let (goal, brief) = summary::task(
                s(&m, "subject"),
                s(&m, "body"),
                s(&payload, "goal"),
                s(&payload, "brief"),
            );
            if !goal.is_empty() {
                payload["goal"] = goal.into()
            }
            if !brief.is_empty() {
                payload["brief"] = brief.into()
            }
        }
        let card = cards::meta(
            &m,
            &payload,
            target.as_str().unwrap_or_default(),
            lead.split(':').nth(1).unwrap_or_default(),
            &mid,
        );
        let req = if m["mode"] == "steer" {
            format!("team-steer:{mid}")
        } else {
            format!("team-mail:{mid}")
        };
        exec!(self,"INSERT INTO app.cli_team_mail(wid,id,run_id,seq,sender,recipient,type,subject,body,payload_json,status,reply_to,created_at,delivery_request_id)
 SELECT app.current_wid(),$1,$2,coalesce(max(seq),0)+1,$3,$4,$5,$6,$7,$8,'pending',$9,$10,$11 FROM app.cli_team_mail WHERE wid=app.current_wid() AND run_id=$2",
 &mid,run,s(&m,"sender"),recipient,s(&m,"type"),s(&m,"subject"),cipher.encrypt(s(&m,"body"))?,(!payload.is_null()).then(||payload.to_string()),m["replyTo"].as_str(),now,&req);
        exec!(
            self,
            "UPDATE app.cli_team_runs SET updated_at=$2 WHERE wid=app.current_wid() AND id=$1",
            run,
            now
        );
        if recipient == "lead" && pull {
            exec!(
                self,
                "UPDATE app.cli_team_mail SET hold_reason='pull',delivery_request_id=NULL WHERE wid=app.current_wid() AND id=$1",
                &mid
            );
        } else if !target.is_null() {
            let text = if m["type"] == "task" {
                "[NexAgent] The lead assigned you a task. Run `nex task` and follow it."
            } else {
                s(&m, "body")
            };
            self.team_stage(cipher,json!({"op":"send","runId":run,"createdAt":now,"boundRequest":true,"id":req,"mailId":mid,"sessionKey":target,"workerId":w,"text":text,"receipt":m["receipt"],"mode":m["mode"],"taskId":m["taskId"],"follow":m["follow"],"previous":m["previous"],"idle":m["idle"],"payload":payload,"card":card,"body":m["body"],"type":m["type"]}),now).await?
        }
        Ok(mid)
    }
    /// The owning service calls this on arrival of a *specific* late receipt.
    /// Resume exactly one read, never the external operation. The regular
    /// reconciliation path still has to validate the receipt and current fence.
    pub async fn team_receipt_ready(&mut self, operation: &str, source: &str) -> Result<bool> {
        core_domain::domains::routines::trusted(self.context())?;
        self.lock_workflow().await?;
        let key = EffectKey::new(TOPIC, source, operation, 0)?;
        let now = self.team_time().await?;
        let changed = exec!(
            self,
            "UPDATE app.cli_team_effects e SET due_ms=$2 FROM app.outbox o WHERE e.wid=app.current_wid() AND (o.wid,o.effect_key)=(e.wid,e.effect_key) AND e.effect_key=$1 AND o.state='unknown' AND e.operation=$3 AND o.payload_ref=$4 AND e.due_ms>$2",
            key.as_str(),
            now,
            operation,
            source
        ) > 0;
        if changed {
            self.team_changed(now).await?
        }
        Ok(changed)
    }

    /// Claim only one item per transaction. A corrupt item cannot roll back
    /// previous results. Delay it independently before opening its envelope.
    pub async fn team_claim(
        &mut self,
        cipher: &WorkspaceCipher,
        lookup: bool,
        paused: bool,
    ) -> Result<Option<Work>> {
        self.lock_workflow().await?;
        let now = self.team_time().await?;
        let (key, attempt, proof) = if lookup {
            let Some(raw)=sqlx::query_scalar::<_,String>("SELECT e.effect_key FROM app.cli_team_effects e JOIN app.outbox o USING(wid,effect_key) WHERE e.wid=app.current_wid() AND e.due_ms<=$1 AND o.state='unknown' ORDER BY e.due_ms,e.effect_key LIMIT 1 FOR UPDATE OF e SKIP LOCKED").bind(now).fetch_optional(self.connection()).await.map_err(db_error)? else{return Ok(None)};
            let key = EffectKey::from_stored(&raw)?;
            let proof = self.unknown_attempt(&key).await?;
            exec!(
                self,
                "UPDATE app.cli_team_effects SET lookup_attempts=least(8,lookup_attempts+1),due_ms=CASE WHEN lookup_attempts>=7 THEN 9223372036854775807 ELSE $2::bigint + least(900000,30000*(1<<lookup_attempts)) END WHERE wid=app.current_wid() AND effect_key=$1",
                &raw,
                now
            );
            (key, None, proof)
        } else {
            let Some(a) = self.claim_due(TOPIC, 1).await?.pop() else {
                return Ok(None);
            };
            (a.key.clone(), Some(a), None)
        };
        let ciphertext:String=sqlx::query_scalar("SELECT payload FROM app.cli_team_effects WHERE wid=app.current_wid() AND effect_key=$1").bind(key.as_str()).fetch_one(self.connection()).await.map_err(db_error)?;
        let Ok(op) = cipher.decrypt_json::<V>(&ciphertext) else {
            // Preserve the original envelope and the attempt for manual repair.
            // A broken row must not monopolize the head of the due queue.
            if let Some(a) = &attempt {
                exec!(
                    self,
                    "UPDATE app.outbox SET state='failed',claim_until=NULL WHERE wid=app.current_wid() AND effect_key=$1 AND attempt_id=$2 AND state='claimed'",
                    key.as_str(),
                    a.attempt_id
                );
            }
            exec!(
                self,
                "UPDATE app.cli_team_effects SET due_ms=9223372036854775807 WHERE wid=app.current_wid() AND effect_key=$1",
                key.as_str()
            );
            exec!(
                self,
                "UPDATE app.cli_team_runs r SET limit_hit='协作回执无法读取，请人工核对',status='paused',updated_at=$2 FROM app.cli_team_effects e WHERE e.wid=app.current_wid() AND e.wid=r.wid AND e.run_id=r.id AND e.effect_key=$1 AND r.status='active'",
                key.as_str(),
                now
            );
            self.team_changed(now).await?;
            return Ok(None);
        };
        if let Some(a) = &attempt {
            let run = s(&op, "runId");
            let bot_approval = op["op"] == "approve" && op["botId"].is_string();
            let stale = if bot_approval {
                paused
                    || one!(
                        self,
                        "SELECT to_jsonb(true) FROM app.bot_cli_approvals a JOIN app.bots b ON (a.wid,a.bot_id)=(b.wid,b.id) WHERE a.wid=app.current_wid() AND b.status='active' AND a.bot_id=$1 AND a.session_key=$2 AND a.request_id=$3 AND a.due_at>$4 AND a.state='deciding' AND (a.dispatch_id IS NULL OR EXISTS(SELECT FROM app.bot_cli_dispatches d WHERE (d.wid,d.id,d.bot_id,d.session_key)=(a.wid,a.dispatch_id,a.bot_id,a.session_key) AND d.status='running'))",
                        s(&op, "botId"),
                        s(&op, "sessionKey"),
                        s(&op, "requestId"),
                        now
                    ) != true
            } else if op["op"] == "bot-send" {
                one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.bot_cli_tool_records r JOIN app.bots b ON (b.wid,b.id)=(r.wid,r.bot_id) WHERE r.wid=app.current_wid() AND r.tool_call_id=$1 AND r.session_key=$2 AND r.sent_at=$3 AND b.status='active' AND (r.dispatch_id IS NULL OR EXISTS(SELECT FROM app.bot_cli_dispatches d WHERE (d.wid,d.id,d.session_key,d.bot_id,d.sent_at)=(r.wid,r.dispatch_id,r.session_key,r.bot_id,r.sent_at) AND d.status='running'))",
                    s(&op, "toolCallId"),
                    s(&op, "sessionKey"),
                    op["sentAt"].as_i64()
                ) != true
            } else {
                false
            };
            if stale {
                if bot_approval {
                    self.team_bot_handoff(
                        cipher,
                        s(&op, "sessionKey"),
                        s(&op, "requestId"),
                        "该请求已交给用户本人处理",
                        now,
                    )
                    .await?;
                    self.team_finish_call(&op["receipt"], &fail("该请求已交给用户本人处理"), now)
                        .await?;
                }
                exec!(
                    self,
                    "UPDATE app.outbox SET state='cancelled',claim_epoch=NULL,attempt_id=NULL,claim_until=NULL WHERE wid=app.current_wid() AND effect_key=$1 AND attempt_id=$2 AND state='claimed'",
                    key.as_str(),
                    a.attempt_id
                );
                exec!(
                    self,
                    "DELETE FROM app.cli_team_effects WHERE wid=app.current_wid() AND effect_key=$1",
                    key.as_str()
                );
                return Ok(None);
            }
            if op["lookupOnly"] != true
                && !run.is_empty()
                && matches!(s(&op, "op"), "start" | "wake-start" | "send" | "approve")
            {
                let state = one!(
                    self,
                    "SELECT to_jsonb(r.status) FROM app.cli_team_runs r WHERE wid=app.current_wid() AND id=$1",
                    run
                );
                let stopped = one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.cli_team_workers WHERE wid=app.current_wid() AND id=$1 AND status IN ('failed','stopped')",
                    s(&op, "workerId")
                );
                let closed = one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.cli_team_mail WHERE wid=app.current_wid() AND id=$1 AND (status<>'pending' OR hold_reason='pull')",
                    s(&op, "mailId")
                );
                if op["op"] == "approve"
                    && (paused
                        || state != "active"
                        || stopped == true
                        || !self
                            .team_approval_held(s(&op, "sessionKey"), s(&op, "requestId"))
                            .await?)
                {
                    self.team_handoff(
                        cipher,
                        s(&op, "sessionKey"),
                        s(&op, "requestId"),
                        "该请求已交给用户本人处理",
                        now,
                    )
                    .await?;
                    exec!(
                        self,
                        "UPDATE app.outbox SET state='cancelled',claim_epoch=NULL,attempt_id=NULL,claim_until=NULL WHERE wid=app.current_wid() AND effect_key=$1 AND attempt_id=$2 AND state='claimed'",
                        key.as_str(),
                        a.attempt_id
                    );
                    exec!(
                        self,
                        "DELETE FROM app.cli_team_effects WHERE wid=app.current_wid() AND effect_key=$1",
                        key.as_str()
                    );
                    self.team_finish_call(&op["receipt"], &fail("该请求已交给用户本人处理"), now)
                        .await?;
                    return Ok(None);
                }
                // Hand off normal mail in run sequence even when two claimers race.
                // A steer is addressed to a live turn and never joins this queue.
                let baseline = op["op"] == "send"
                    && op["payload"]["cardKind"] == "task"
                    && one!(
                        self,
                        "SELECT to_jsonb(true) FROM app.cli_team_reviews WHERE wid=app.current_wid() AND implementer=$1 AND action='baseline'",
                        s(&op, "workerId")
                    ) == true;
                let earlier = op["op"] == "send"
                    && op["mode"] != "steer"
                    && one!(
                        self,
                        "SELECT to_jsonb(true) FROM app.cli_team_mail m JOIN app.cli_team_mail p ON (m.wid,m.run_id,m.recipient)=(p.wid,p.run_id,p.recipient) AND p.seq<m.seq WHERE m.wid=app.current_wid() AND m.id=$1 AND p.status='pending' AND p.read_at IS NULL AND p.hold_reason IS NULL AND coalesce(p.delivery_request_id,'') NOT LIKE 'team-steer:%' LIMIT 1",
                        s(&op, "mailId")
                    ) == true;
                if paused
                    || baseline
                    || earlier
                    || state != "active"
                    || stopped == true
                    || closed == true
                {
                    let next = if (state == "paused"
                        || (paused || baseline || earlier) && state == "active")
                        && stopped != true
                        && closed != true
                    {
                        "ready"
                    } else {
                        "cancelled"
                    };
                    exec!(
                        self,
                        "UPDATE app.outbox SET state=$3,claim_until=NULL,claim_epoch=NULL,attempt_id=NULL,due_at=clock_timestamp()+interval '5 seconds' WHERE wid=app.current_wid() AND effect_key=$1 AND attempt_id=$2 AND state='claimed'",
                        key.as_str(),
                        a.attempt_id,
                        next
                    );
                    if next == "cancelled" {
                        exec!(
                            self,
                            "DELETE FROM app.cli_team_effects WHERE wid=app.current_wid() AND effect_key=$1",
                            key.as_str()
                        );
                    }
                    return Ok(None);
                }
            }
            self.sending(a).await?;
        }
        Ok(Some(Work {
            operation: op,
            attempt,
            key,
            proof,
        }))
    }
    pub async fn team_settle(
        &mut self,
        cipher: &WorkspaceCipher,
        job: Work,
        reply: &V,
    ) -> Result<()> {
        self.lock_workflow().await?;
        let now = self.team_time().await?;
        let lookup = job.lookup();
        let op = job.operation;
        let mut evidence = reply.clone();
        if lookup && op["op"] == "send" {
            if !batch::matches(&op, reply) {
                evidence = json!({"ok":false,"uncertain":true});
            } else if (reply["uncertain"] == true || reply["status"] == "uncertain")
                && let Some(status) = self.team_retire_steer(cipher, &op, reply, now).await?
            {
                if status == "unverified" {
                    // No delivery proof. Preserve unknown in the public outbox and do
                    // not turn the passage of time into permission for another send.
                    if let Some(attempt) = job.attempt {
                        self.finish(&attempt, Outcome::Unknown).await?
                    }
                    exec!(
                        self,
                        "UPDATE app.cli_team_effects SET due_ms=9223372036854775807 WHERE wid=app.current_wid() AND effect_key=$1",
                        job.key.as_str()
                    );
                    self.team_changed(now).await?;
                    return Ok(());
                }
                evidence = json!({"ok":status=="confirmed","status":status,"outboxId":reply["outboxId"],"error":"直接引导未送达，未自动重发。"});
            }
        }
        // A lookup failure describes the query, not the original action.
        // An explicit terminal receipt or proof of non-execution is required.
        if lookup
            && evidence["ok"] == false
            && evidence["notExecuted"] != true
            && !matches!(
                s(&evidence, "status"),
                "failed" | "withdrawn" | "undelivered" | "cancelled"
            )
        {
            evidence["uncertain"] = true.into();
        }
        if lookup && evidence["retryable"] == true {
            evidence["retryable"] = false.into();
        }
        let reply = &evidence;
        let ok = reply["ok"] == true;
        let uncertain = reply["status"] == "queued" && op["op"] == "send"
            || reply["uncertain"] == true
            || matches!(s(reply, "status"), "unknown" | "uncertain")
            || !reply["ok"].is_boolean();
        let reference = s(&op, "id");
        if let Some(attempt) = job.attempt {
            self.finish(
                &attempt,
                if uncertain {
                    Outcome::Unknown
                } else if ok {
                    Outcome::Sent(reference)
                } else {
                    Outcome::Failed
                },
            )
            .await?;
        } else if uncertain {
            // A crash after committing 'sending' can bypass the initial settlement.
            // Surface the first unknown once, while continuing read-only lookups.
            let first = match s(&op, "op") {
                "start" | "wake-start" => one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.cli_team_dispatches WHERE wid=app.current_wid() AND id=$1 AND status='starting'",
                    s(&op, "assignmentId")
                ),
                "send" if reply["status"] != "queued" => one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.cli_team_mail WHERE wid=app.current_wid() AND id=$1 AND status IN ('pending','queued') AND read_at IS NULL",
                    s(&op, "mailId")
                ),
                _ => V::Null,
            };
            if first != true {
                return Ok(());
            }
        } else {
            self.reconcile(
                &job.key,
                job.proof.ok_or(CoreError::Conflict)?,
                "cli.team",
                reference,
                if ok {
                    Decision::ConfirmedSent(reference)
                } else {
                    Decision::ConfirmedNotExecuted { retry: false }
                },
            )
            .await?;
        }
        let run = s(&op, "runId");
        if op["op"] == "approve" {
            if !ok || uncertain {
                self.team_handoff(
                    cipher,
                    s(&op, "sessionKey"),
                    s(&op, "requestId"),
                    "审批未确认，已转交用户",
                    now,
                )
                .await?
            } else {
                self.team_request_closed(s(&op, "sessionKey"), s(&op, "requestId"))
                    .await?
            }
        }
        let result = match s(&op, "op") {
            "bot-send" if uncertain || !ok => {
                exec!(
                    self,
                    "UPDATE app.bot_cli_dispatches SET status='needs_user',question='派活投递未确认，请核对会话',question_id=$3,updated_at=$4 WHERE wid=app.current_wid() AND id=$1 AND sent_at=$2 AND status='running'",
                    s(&op, "dispatchId"),
                    op["sentAt"].as_i64(),
                    id(),
                    now
                );
                reply.clone()
            }
            "wake-start" if ok && !uncertain => {
                let mut next = op.clone();
                next["op"] = "start".into();
                next["wake"] = false.into();
                self.team_stage(cipher, next, now).await?;
                V::Null
            }
            "wake-start" | "start" => {
                let mut response = self
                    .team_settle_start(cipher, &op, reply, uncertain, now)
                    .await?;
                if response["ok"] == true && op["first"] == true {
                    self.team_script(s(&op["receipt"], "caller"), "start", &mut response, now)
                        .await?;
                }
                if response["ok"] == true
                    && let (Some(engine), Some(rounds)) = (
                        op["review"]["engine"].as_str(),
                        op["review"]["rounds"].as_i64(),
                    )
                {
                    response["text"]=format!("{} 已启用自动审查（{engine}，最多 {rounds} 轮）。中间自动修复和复审，等待验收或裁决通知。\n{}",s(&op,"workerName"),s(&response,"text")).into()
                }
                response
            }
            "approve" if ok && !uncertain && op["botId"].is_string() => success(
                "",
                compact(
                    json!({"approved":op["decision"]=="allow","key":op["sessionKey"],"requestId":op["requestId"],"dispatchId":op["dispatchId"],"verdict":op["decision"]}),
                ),
            ),
            "approve" if ok && !uncertain => {
                let name = s(&op, "workerName");
                let msg = if op["decision"] == "escalate" {
                    format!(
                        "已将 {name} 的审批请求（{}）转交给用户处理。请结束本轮等待用户审批。",
                        s(&op, "tool")
                    )
                } else {
                    format!(
                        "已{} {name} 的权限请求（{}）。请结束本轮等待工人继续执行并汇报。",
                        if op["decision"] == "allow" {
                            "允许"
                        } else {
                            "拒绝"
                        },
                        s(&op, "tool")
                    )
                };
                success(
                    msg,
                    json!({"requestId":op["requestId"],"worker":name,"decision":op["decision"]}),
                )
            }
            "wake" if ok && !uncertain => dispatch::wake_reply(&reply["device"], false),
            "send" => {
                self.team_batch(cipher, &op, reply, uncertain, now).await?;
                if op["mode"] == "steer" && ok && !uncertain {
                    let name = s(&op["payload"], "workerName");
                    let follow = op["follow"] == true;
                    let worker = s(&op, "workerId");
                    if follow {
                        let task = self.team_task(worker).await?;
                        if task["assignment_id"] == op["previous"]
                            && task["assignment_status"] == "reported"
                            && self.team_member(worker).await?["status"] == "active"
                        {
                            self.team_follow_up(cipher, &task, worker, s(&op, "text"), now)
                                .await?;
                        }
                    }
                    let msg = if op["idle"] == true {
                        format!(
                            "{name} 当前空闲，已直接投递{}。请结束本轮等待对方汇报，不要轮询。",
                            if follow { "跟进任务" } else { "消息" }
                        )
                    } else {
                        format!(
                            "已向运行中的 {name} 发送直接引导。请结束本轮等待对方汇报，不要轮询。"
                        )
                    };
                    success(
                        msg,
                        json!({"runId":run,"taskId":op["taskId"],"mailId":op["mailId"],"worker":name,"followUp":follow,"mode":"steer","delivered":true}),
                    )
                } else {
                    reply.clone()
                }
            }
            _ => reply.clone(),
        };
        if !result.is_null()
            && !op["receipt"].is_null()
            && !uncertain
            && self
                .team_cache(
                    s(&op["receipt"], "caller"),
                    s(&op["receipt"], "command"),
                    s(&op["receipt"], "request"),
                )
                .await?["status"]
                != "done"
        {
            self.team_finish_call(&op["receipt"], &result, now).await?
        }
        if !uncertain {
            exec!(
                self,
                "DELETE FROM app.cli_team_effects WHERE wid=app.current_wid() AND effect_key=$1",
                job.key.as_str()
            );
        }
        if !run.is_empty() {
            exec!(
                self,
                "UPDATE app.cli_team_runs SET updated_at=$2 WHERE wid=app.current_wid() AND id=$1",
                run,
                now
            );
        }
        self.team_changed(now).await
    }
    async fn team_settle_start(
        &mut self,
        cipher: &WorkspaceCipher,
        op: &V,
        reply: &V,
        uncertain: bool,
        now: i64,
    ) -> Result<V> {
        let run = s(op, "runId");
        let worker = s(op, "workerId");
        let task = s(op, "taskId");
        let dispatch = s(op, "assignmentId");
        let name = s(op, "workerName");
        let row = one!(
            self,
            "SELECT to_jsonb(d)||jsonb_build_object('run',r.status,'worker',w.status,'spec',t.spec,'cwd',w.cwd) FROM app.cli_team_dispatches d JOIN app.cli_team_workers w ON (w.wid,w.id)=(d.wid,d.worker_id) JOIN app.cli_team_tasks t ON (t.wid,t.id,t.worker_id)=(d.wid,d.task_id,w.id) JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id) WHERE d.wid=app.current_wid() AND d.id=$1 AND d.start_op_id=$2 AND t.id=$3 AND w.id=$4 AND r.id=$5",
            dispatch,
            s(op, "id"),
            task,
            worker,
            run
        );
        let key = s(reply, "sessionKey");
        let cancelled = !matches!(s(&row, "run"), "active" | "paused")
            || row["worker"] != "starting"
            || !matches!(s(&row, "status"), "starting" | "unknown");
        if reply["ok"] == true && !uncertain {
            if !key.starts_with(&format!("{}:", s(op, "deviceId"))) || key.is_empty() {
                return Err(CoreError::Invalid);
            }
            if cancelled {
                if one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.cli_team_workers WHERE wid=app.current_wid() AND session_key=$1 AND id<>$2 AND status='active' LIMIT 1",
                    key,
                    worker
                ) == true
                {
                    return Err(CoreError::Conflict);
                }
                self.team_stage(cipher,json!({"op":"stop","id":format!("late:{dispatch}"),"sessionKey":key,"runId":run,"retire":true}),now).await?;
                return Ok(fail(format!("工人 {name} 在启动期间已被停止")));
            }
            let bound = one!(
                self,
                "SELECT to_jsonb(true) FROM app.cli_team_workers w JOIN app.cli_team_runs r ON (w.wid,w.run_id)=(r.wid,r.id) WHERE w.wid=app.current_wid() AND w.session_key=$1 AND w.id<>$2 AND r.status IN ('active','paused') LIMIT 1",
                key,
                worker
            );
            if bound == true {
                return Err(CoreError::Conflict);
            }
            let cwd = reply["cwd"].as_str().unwrap_or_else(|| s(&row, "cwd"));
            exec!(
                self,
                "UPDATE app.cli_team_workers SET status='active',session_key=$2,cwd=$3,base_ref=$4,workbench_id=$5,updated_at=$6 WHERE wid=app.current_wid() AND id=$1",
                worker,
                key,
                cwd,
                reply["baseRef"].as_str(),
                reply["workbenchId"].as_str(),
                now
            );
            exec!(
                self,
                "UPDATE app.cli_team_dispatches SET status='running',updated_at=$2 WHERE wid=app.current_wid() AND id=$1",
                dispatch,
                now
            );
            exec!(
                self,
                "UPDATE app.cli_team_tasks SET status='running',updated_at=$2 WHERE wid=app.current_wid() AND id=$1",
                task,
                now
            );
            let spec = cipher.decrypt(s(&row, "spec"))?;
            self.team_mail(cipher,run,json!({"type":"task","subject":op["title"],"sender":"lead","recipient":format!("worker:{worker}"),"body":spec.as_str(),"payload":{"cardKind":"task","goal":op["goal"],"brief":op["brief"],"taskTitle":op["title"],"role":op["args"]["team"]["role"],"baseRef":reply["baseRef"],"baseBranch":op["args"]["worktree"]["baseBranch"],"workerName":name,"targetSessionKey":key,"cwd":cwd}}),now).await?;
            let mut data = op["data"].clone();
            data["sessionKey"] = key.into();
            data["cwd"] = cwd.into();
            data["permissions"] = "full".into();
            return Ok(success(
                if op["native"] == true {
                    format!(
                        "{name} started. Reports will not auto-wake this session: unread reports will be attached on the next user prompt if hooks are enabled, otherwise run `nex inbox` to check."
                    )
                } else {
                    format!(
                        "{name} started. End your turn now; its report will be delivered to you. Do not poll."
                    )
                },
                data,
            ));
        }
        if !cancelled {
            if !uncertain && reply["notExecuted"] == true && reply["retryable"] == true {
                exec!(
                    self,
                    "DELETE FROM app.cli_team_dispatches WHERE wid=app.current_wid() AND id=$1 AND status IN ('starting','unknown')",
                    dispatch
                );
                exec!(
                    self,
                    "UPDATE app.cli_team_tasks SET status='ready',updated_at=$2 WHERE wid=app.current_wid() AND id=$1",
                    task,
                    now
                );
                let mut data = op["data"].clone();
                data["deferred"] = true.into();
                data["status"] = "queued".into();
                data["permissions"] = "full".into();
                return Ok(success(
                    format!(
                        "{name} 已排队，设备重连或协作恢复后将自动启动。请结束本轮等待，不要重复派活。"
                    ),
                    data,
                ));
            }
            exec!(
                self,
                "UPDATE app.cli_team_dispatches SET status=$2,updated_at=$3,settled_at=CASE WHEN $2='failed' THEN $3 END, failures=failures+CASE WHEN $2='failed' THEN 1 ELSE 0 END WHERE wid=app.current_wid() AND id=$1",
                dispatch,
                if uncertain { "unknown" } else { "failed" },
                now
            );
            exec!(
                self,
                "UPDATE app.cli_team_tasks SET status=$2,updated_at=$3 WHERE wid=app.current_wid() AND id=$1",
                task,
                if uncertain { "blocked" } else { "failed" },
                now
            );
            if !uncertain {
                exec!(
                    self,
                    "UPDATE app.cli_team_workers SET status='failed',updated_at=$2 WHERE wid=app.current_wid() AND id=$1",
                    worker,
                    now
                );
            }
            if !uncertain {
                let gate = self.team_gate(worker).await?;
                if gate["reviewer"] == worker {
                    self.team_review_error(cipher, &gate, "审查者启动失败", now)
                        .await?
                }
                if gate["implementer"] == worker {
                    exec!(
                        self,
                        "UPDATE app.cli_team_reviews SET phase='failed',action=NULL,updated_at=$2 WHERE wid=app.current_wid() AND implementer=$1",
                        worker,
                        now
                    );
                    let reserve = self.team_member(s(&gate, "reviewer")).await?;
                    self.team_retire(cipher, &reserve, now).await?;
                }
            }
            let reason = if uncertain {
                "启动结果未确认，请核对设备"
            } else {
                reply["error"].as_str().unwrap_or("启动失败")
            };
            self.team_notice(cipher, run, &format!("工人 {name} 启动失败：{reason}"), now)
                .await?;
        }
        Ok(reply.clone())
    }
    pub(super) async fn team_notice(
        &mut self,
        cipher: &WorkspaceCipher,
        run: &str,
        text: &str,
        now: i64,
    ) -> Result<()> {
        self.team_mail(
            cipher,
            run,
            json!({"type":"notice","subject":text,"body":text,"sender":"nex","recipient":"lead"}),
            now,
        )
        .await?;
        Ok(())
    }
    pub(super) async fn team_settle_mail(
        &mut self,
        cipher: &WorkspaceCipher,
        op: &V,
        reply: &V,
        uncertain: bool,
        now: i64,
    ) -> Result<()> {
        let mid = s(op, "mailId");
        let delivered = reply["ok"] == true && !uncertain && reply["status"] != "queued";
        let state = if reply["status"] == "queued" {
            "queued"
        } else if uncertain || reply["ok"] != true {
            "held"
        } else if delivered {
            "delivered"
        } else {
            "queued"
        };
        let changed = exec!(
            self,
            "UPDATE app.cli_team_mail SET status=$2,outbox_id=coalesce($3,outbox_id),hold_reason=$4,delivered_at=CASE WHEN $2='delivered' THEN $5 END WHERE wid=app.current_wid() AND id=$1 AND (status IN ('pending','queued') OR hold_reason='uncertain') AND read_at IS NULL",
            mid,
            state,
            reply["outboxId"].as_str(),
            if state == "queued" {
                None
            } else if uncertain {
                Some("uncertain")
            } else if state == "held" {
                Some("denied")
            } else {
                None
            },
            now
        );
        if changed == 0 && !uncertain {
            exec!(
                self,
                "UPDATE app.cli_team_mail SET delivered_at=CASE WHEN $2 THEN coalesce(delivered_at,$3) ELSE delivered_at END, hold_reason=CASE WHEN $2 THEN NULL ELSE 'withdrawn' END,outbox_id=NULL WHERE wid=app.current_wid() AND id=$1 AND read_at IS NOT NULL AND hold_reason='uncertain'",
                mid,
                delivered,
                now
            );
        }
        if changed == 0 && state == "queued" {
            self.team_stage(cipher,json!({"op":"withdraw","id":format!("withdraw:{mid}"),"outboxId":reply["outboxId"],"requestId":op["id"],"sessionKey":op["sessionKey"]}),now).await?;
        }
        if changed > 0 && op["payload"]["cardKind"] == "task" && !op["workerId"].is_null() {
            if state == "held" {
                exec!(
                    self,
                    "UPDATE app.cli_team_tasks t SET status='blocked',updated_at=$2 WHERE wid=app.current_wid() AND worker_id=$1 AND status='running' AND EXISTS(SELECT FROM app.cli_team_dispatches d WHERE d.wid=t.wid AND d.task_id=t.id AND d.status='running')",
                    s(op, "workerId"),
                    now
                );
            } else if delivered {
                exec!(
                    self,
                    "UPDATE app.cli_team_tasks t SET status='running',updated_at=$2 WHERE wid=app.current_wid() AND worker_id=$1 AND status='blocked' AND EXISTS(SELECT FROM app.cli_team_dispatches d WHERE d.wid=t.wid AND d.task_id=t.id AND d.status='running')",
                    s(op, "workerId"),
                    now
                );
            }
        }
        if changed > 0 && state == "held" && !op["workerId"].is_null() {
            self.team_notice(
                cipher,
                s(op, "runId"),
                if uncertain {
                    "引导结果未确认，请核对工人会话"
                } else {
                    "工人消息投递失败，请核对设备和会话"
                },
                now,
            )
            .await?
        }
        Ok(())
    }
}
