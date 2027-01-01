use super::*;
use crate::events::RequestHash;
use crate::postgres::registration::{Registration, sealed};

pub struct Work {
    pub operation: V,
    attempt: Option<Attempt>,
    key: EffectKey,
    proof: Option<Uuid>,
    // A later lookup can supply new evidence for the same unknown attempt.
    // Retries of one lookup, however, must reuse its observation ID.
    observation: Uuid,
}
impl Work {
    pub(crate) fn bot_send_attempt(&self) -> Result<(&str, Uuid)> {
        if self.lookup() || self.operation["op"] != "bot-send" {
            return Err(CoreError::Conflict);
        }
        Ok((
            self.key.as_str(),
            self.attempt.as_ref().ok_or(CoreError::Conflict)?.attempt_id,
        ))
    }

    pub fn lookup(&self) -> bool {
        self.attempt.is_none() || self.operation["lookupOnly"] == true
    }

    pub fn registration<'a>(
        &'a self,
        cipher: &'a WorkspaceCipher,
        result: &'a V,
    ) -> impl Registration<Output = ()> + 'a {
        TeamResult {
            cipher,
            job: self,
            result,
            unsent: None,
        }
    }

    /// A rejected socket admission must release the D25 reservation and the
    /// corresponding D23 claim together, even if the caller's deadline elapsed.
    pub fn bot_registration<'a>(
        &'a self,
        cipher: &'a WorkspaceCipher,
        result: &'a V,
        unsent: Option<(&'a str, Uuid)>,
    ) -> impl Registration<Output = ()> + 'a {
        TeamResult {
            cipher,
            job: self,
            result,
            unsent,
        }
    }
}

struct TeamResult<'a> {
    cipher: &'a WorkspaceCipher,
    job: &'a Work,
    result: &'a V,
    unsent: Option<(&'a str, Uuid)>,
}

impl sealed::Sealed for TeamResult<'_> {}
impl Registration for TeamResult<'_> {
    type Output = ();

    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        tx.team_settle_delivery(self.cipher, self.job, self.result, self.unsent, false)
            .await
    }
}
// Read-only reconciliation must identify the original operation. Missing
// evidence (including an offline "not found") never settles the side effect.
fn receipt_matches(op: &V, reply: &V) -> bool {
    if reply["deleted"] == true || reply["notExecuted"] == true && reply["online"] != true {
        return false;
    }
    if op["op"] == "send" {
        return batch::matches(op, reply);
    }
    let expected = if op["op"] == "wake-start" {
        format!("wake:{}", s(op, "id"))
    } else {
        s(op, "id").to_owned()
    };
    if expected.is_empty() || reply["sourceKey"] != expected {
        return false;
    }
    if op["deviceId"].is_string() && reply["deviceId"] != op["deviceId"] {
        return false;
    }
    if op["sessionKey"].is_string() && reply["key"] != op["sessionKey"] {
        return false;
    }
    if op["op"] == "bot-send" && (reply["actor"] != op["actor"] || reply["sentAt"] != op["sentAt"])
    {
        return false;
    }
    if op["op"] == "approve" && reply["requestId"] != op["requestId"] {
        return false;
    }
    true
}
impl PgWrite {
    pub(super) async fn team_stage(
        &mut self,
        cipher: &WorkspaceCipher,
        op: V,
        now: i64,
    ) -> Result<()> {
        let key = EffectKey::new(TOPIC, s(&op, "id"), s(&op, "op"), 0)?;
        let mut op = op;
        // Never stop a recycled native key after a successful D25 delete.
        if matches!(s(&op,"op"), "stop"|"publish-requests")
            && one!(self,"SELECT to_jsonb(true) FROM app.cli_agent_workbench b WHERE b.wid=app.current_wid()
                AND b.deleted_at IS NOT NULL AND (b.session_key=$1 OR EXISTS(
                    SELECT FROM app.cli_agent_workbench_segments s WHERE (s.wid,s.workbench_id)=(b.wid,b.id) AND s.session_key=$1))
                AND NOT EXISTS(SELECT FROM app.cli_agent_sessions x WHERE x.wid=b.wid AND x.key=$1) LIMIT 1",s(&op,"sessionKey"))==true {
            return Ok(());
        }
        if op["lookupOnly"] != true && op["op"] == "send" && op["workerId"].is_string() {
            op["assignmentId"] = self.team_task(s(&op, "workerId")).await?["assignment_id"].clone();
        }
        let payload = cipher.encrypt_json(&op)?;
        if exec!(
            self,
            "INSERT INTO app.cli_team_effects(wid,effect_key,operation,run_id,worker_id,mail_id,payload,due_ms,bot_dispatch_id,caller_key,command,request_id,lookup_only) VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) ON CONFLICT DO NOTHING",
            key.as_str(),
            s(&op, "op"),
            op["runId"].as_str(),
            op["workerId"].as_str(),
            op["mailId"].as_str(),
            payload,
            now,
            op["dispatchId"]
                .as_str()
                .filter(|_| op["op"] == "bot-send" || op["botId"].is_string()),
            op["receipt"]["caller"].as_str(),
            op["receipt"]["command"].as_str(),
            op["receipt"]["request"].as_str(),
            op["lookupOnly"] == true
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
        let mut card = cards::meta(
            &m,
            &payload,
            target.as_str().unwrap_or_default(),
            lead.split(':').nth(1).unwrap_or_default(),
            &mid,
        );
        // A native session and a short name can appear in multiple runs.
        // Derive the card link from this mail's actual participants.
        if let Some(worker) = w.or_else(|| s(&m, "sender").strip_prefix("worker:")) {
            card["runId"] = json!(run);
            card["workerId"] = json!(worker);
        }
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
            self.team_stage(cipher,json!({"op":"send","runId":run,"createdAt":now,"boundRequest":true,"id":req,"mailId":mid,"sessionKey":target,"workerId":w,"text":text,"receipt":m["receipt"],"mode":m["mode"],"reviveAt":m["reviveAt"],"taskId":m["taskId"],"follow":m["follow"],"previous":m["previous"],"idle":m["idle"],"payload":payload,"card":card,"body":m["body"],"type":m["type"]}),now).await?
        }
        Ok(mid)
    }
    /// The owning service calls this on arrival of a *specific* late receipt.
    /// Resume exactly one read, never the external operation. The regular
    /// reconciliation path still has to validate the receipt and current fence.
    pub async fn team_receipt_ready(&mut self, operation: &str, source: &str) -> Result<bool> {
        core_domain::domains::routines::trusted(self.context())?;
        let key = EffectKey::new(TOPIC, source, operation, 0)?;
        let now = self.team_time().await?;
        let changed = exec!(
            self,
            "UPDATE app.cli_team_effects e SET due_ms=$2 FROM app.outbox o WHERE e.wid=app.current_wid() AND (o.wid,o.effect_key)=(e.wid,e.effect_key) AND e.effect_key=$1 AND (o.state='unknown' OR (o.state='ready' AND e.lookup_only)) AND e.operation=$3 AND o.payload_ref=$4 AND e.due_ms>$2",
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

    /// Only the background drain handles worker retirement. Reuse its
    /// in-memory directory before committing any intent to the device.
    pub async fn team_claim_background(
        &mut self,
        cipher: &WorkspaceCipher,
        lookup: bool,
        paused: bool,
        facts: &Snapshot,
    ) -> Result<Option<Work>> {
        let job = self
            .team_claim_with_snapshot(cipher, lookup, paused, Some(facts))
            .await?;
        if let Some(work) = &job
            && !work.lookup()
            && work.operation["force"] != true
            && (retirement::worker_stop(&work.operation)
                || retirement::late_start(&work.operation).is_some())
            && let Some(attempt) = &work.attempt
            && self
                .team_wait_for_idle(attempt, &work.operation, facts)
                .await?
        {
            self.notify_on_commit(TOPIC);
            return Ok(None);
        }
        Ok(job)
    }

    /// Claim only one item per transaction. A corrupt item cannot roll back
    /// previous results. Delay it independently before opening its envelope.
    pub async fn team_claim(
        &mut self,
        cipher: &WorkspaceCipher,
        lookup: bool,
        paused: bool,
    ) -> Result<Option<Work>> {
        self.team_claim_with_snapshot(cipher, lookup, paused, None)
            .await
    }

    async fn team_claim_with_snapshot(
        &mut self,
        cipher: &WorkspaceCipher,
        lookup: bool,
        paused: bool,
        facts: Option<&Snapshot>,
    ) -> Result<Option<Work>> {
        let now = self.team_time().await?;
        let (key, attempt, proof) = if lookup {
            // Workspace recovery may only query an existing attempt.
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
            // The shared outbox forbids ready -> ready. Keep the wakeable
            // backoff on the team envelope, without changing its delivery ID.
            let epoch = i64::try_from(self.fence().epoch()).map_err(|_| CoreError::Invalid)?;
            let Some((raw,attempt_id,payload_ref))=sqlx::query_as::<_,(String,Uuid,String)>(
                "WITH picked AS (
                    SELECT o.wid,o.effect_key FROM app.outbox o JOIN app.cli_team_effects e USING(wid,effect_key)
                    WHERE o.wid=app.current_wid() AND o.kind=$1 AND o.state='ready'
                    AND o.due_at<=clock_timestamp() AND e.due_ms<=$2
                    ORDER BY o.due_at,o.effect_key LIMIT 1 FOR UPDATE OF o SKIP LOCKED)
                 UPDATE app.outbox o SET state='claimed',claim_epoch=$3,attempt_id=gen_random_uuid(),
                 claim_until=clock_timestamp()+interval '15 seconds' FROM picked p
                 WHERE (o.wid,o.effect_key)=(p.wid,p.effect_key)
                 RETURNING o.effect_key,o.attempt_id,o.payload_ref")
                .bind(TOPIC).bind(now).bind(epoch).fetch_optional(self.connection()).await.map_err(db_error)? else {return Ok(None)};
            let a = Attempt {
                key: EffectKey::from_stored(&raw)?,
                attempt_id,
                kind: TOPIC.into(),
                payload_ref,
            };
            (a.key.clone(), Some(a), None)
        };
        self.team_open_claim(cipher, paused, now, (key, attempt, proof), facts)
            .await
    }

    /// A synchronous DCP reply must not drive an unrelated operation under
    /// the device's grant, even when that operation is first in the queue.
    pub async fn team_claim_call(
        &mut self,
        cipher: &WorkspaceCipher,
        call: &TeamCall,
        paused: bool,
    ) -> Result<Option<Work>> {
        let Principal::Device(device) = self.context().principal() else {
            return Err(CoreError::Forbidden);
        };
        let Some(reference) = call.r#ref.as_deref() else {
            return Err(CoreError::Invalid);
        };
        if !call.valid() || !matches!(call.command.as_str(), "start" | "approve" | "send" | "wake")
        {
            return Err(CoreError::Invalid);
        }
        let caller = format!("{device}:{reference}");
        let request = call.request().unwrap_or_else(|| call.call_id.clone());
        let now = self.team_time().await?;
        let epoch = i64::try_from(self.fence().epoch()).map_err(|_| CoreError::Invalid)?;
        let selected:Option<(String,Uuid,String)>=sqlx::query_as(
            "WITH picked AS (
             SELECT o.wid,o.effect_key FROM app.cli_team_effects e JOIN app.outbox o USING(wid,effect_key)
             WHERE e.wid=app.current_wid() AND e.caller_key=$1 AND e.command=$2 AND e.request_id=$3
               AND NOT e.lookup_only AND o.kind=$4 AND o.state='ready' AND o.due_at<=clock_timestamp() AND e.due_ms<=$6
             ORDER BY o.due_at,o.effect_key LIMIT 1 FOR UPDATE OF o SKIP LOCKED)
             UPDATE app.outbox o SET state='claimed',claim_epoch=$5,attempt_id=gen_random_uuid(),
              claim_until=clock_timestamp()+interval '15 seconds' FROM picked p
              WHERE (o.wid,o.effect_key)=(p.wid,p.effect_key)
              RETURNING o.effect_key,o.attempt_id,o.payload_ref")
            .bind(&caller).bind(&call.command).bind(&request).bind(TOPIC).bind(epoch).bind(now)
            .fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((raw, attempt_id, payload_ref)) = selected else {
            return Ok(None);
        };
        let key = EffectKey::from_stored(&raw)?;
        let attempt = Attempt {
            key: key.clone(),
            attempt_id,
            kind: TOPIC.into(),
            payload_ref,
        };
        let work = self
            .team_open_claim(cipher, paused, now, (key, Some(attempt), None), None)
            .await?;
        if let Some(w) = &work {
            let receipt = &w.operation["receipt"];
            if receipt["caller"] != caller
                || receipt["command"] != call.command
                || receipt["request"] != request
            {
                return Err(CoreError::Conflict);
            }
        }
        Ok(work)
    }

    /// Claim only the exact bot-tool effect staged for `request`, so the
    /// synchronous D08 tool runner delivers it without racing background jobs.
    pub async fn team_claim_bot_tool(
        &mut self,
        cipher: &WorkspaceCipher,
        bot: &str,
        conversation: &str,
        request: &str,
        op: &str,
        paused: bool,
    ) -> Result<Option<Work>> {
        core_domain::domains::routines::trusted(self.context())?;
        let effect_id = match op {
            "bot-send" => format!(
                "bot:{}",
                core_domain::legacy_digest::hash(&json!([bot, conversation, request]).to_string())
            ),
            "approve" => format!("bot-approve:{request}"),
            _ => return Err(CoreError::Invalid),
        };
        let key = EffectKey::new(TOPIC, &effect_id, op, 0)?;
        let now = self.team_time().await?;
        let epoch = i64::try_from(self.fence().epoch()).map_err(|_| CoreError::Invalid)?;
        let selected: Option<(String, Uuid, String)> = sqlx::query_as(
            "WITH picked AS (
             SELECT o.wid,o.effect_key FROM app.cli_team_effects e JOIN app.outbox o USING(wid,effect_key)
             WHERE e.wid=app.current_wid() AND e.effect_key=$1 AND e.operation=$2
               AND NOT e.lookup_only AND o.kind=$3 AND o.state='ready'
             FOR UPDATE OF o SKIP LOCKED)
             UPDATE app.outbox o SET state='claimed',claim_epoch=$4,attempt_id=gen_random_uuid(),
              claim_until=clock_timestamp()+interval '15 seconds' FROM picked p
              WHERE (o.wid,o.effect_key)=(p.wid,p.effect_key)
              RETURNING o.effect_key,o.attempt_id,o.payload_ref",
        )
        .bind(key.as_str())
        .bind(op)
        .bind(TOPIC)
        .bind(epoch)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some((raw, attempt_id, payload_ref)) = selected else {
            return Ok(None);
        };
        let key = EffectKey::from_stored(&raw)?;
        let attempt = Attempt {
            key: key.clone(),
            attempt_id,
            kind: TOPIC.into(),
            payload_ref,
        };
        let work = self
            .team_open_claim(cipher, paused, now, (key, Some(attempt), None), None)
            .await?;
        if let Some(w) = &work
            && w.operation["toolCallId"] != request
        {
            return Err(CoreError::Conflict);
        }
        Ok(work)
    }

    async fn team_open_claim(
        &mut self,
        cipher: &WorkspaceCipher,
        paused: bool,
        now: i64,
        (key, attempt, proof): (EffectKey, Option<Attempt>, Option<Uuid>),
        facts: Option<&Snapshot>,
    ) -> Result<Option<Work>> {
        let ciphertext:Option<String>=sqlx::query_scalar("SELECT payload FROM app.cli_team_effects WHERE wid=app.current_wid() AND effect_key=$1").bind(key.as_str()).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(op) = ciphertext
            .and_then(|raw| cipher.decrypt_json::<V>(&raw).ok())
            .filter(|v| v.is_object() && !s(v, "op").is_empty() && !s(v, "id").is_empty())
        else {
            self.team_corrupt_effect(cipher, &key, attempt.as_ref(), now)
                .await?;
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
                if op["op"] == "bot-send" {
                    exec!(
                        self,
                        "UPDATE app.bot_cli_dispatches SET status='cancelled',updated_at=$3 WHERE wid=app.current_wid() AND id=$1 AND sent_at=$2 AND status='running'",
                        s(&op, "dispatchId"),
                        op["sentAt"].as_i64(),
                        now
                    );
                }
                if op["op"] == "bot-send" && op["receipt"].is_object() {
                    self.team_finish_call(&op["receipt"], &fail("派活已结束，未发送"), now)
                        .await?;
                }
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
                    "UPDATE app.outbox SET state='cancelled',claim_until=NULL WHERE wid=app.current_wid() AND effect_key=$1 AND attempt_id=$2 AND state='claimed'",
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
                let stopped = stopped == true && !self.team_live_steer(&op).await?;
                let closed = one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.cli_team_mail WHERE wid=app.current_wid() AND id=$1 AND (status<>'pending' OR hold_reason='pull')",
                    s(&op, "mailId")
                );
                if op["op"] == "approve"
                    && (paused
                        || state != "active"
                        || stopped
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
                        "UPDATE app.outbox SET state='cancelled',claim_until=NULL WHERE wid=app.current_wid() AND effect_key=$1 AND attempt_id=$2 AND state='claimed'",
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
                // A terminal pointer wakes the lead for the entire inbox. Until
                // that wake is consumed, keep subsequent mail separately readable
                // but do not enqueue another identical line into the terminal.
                // Never merge direct cards, steers, worker tasks or pull receipts.
                let lead_send =
                    op["op"] == "send" && op["workerId"].is_null() && op["mode"] != "steer";
                let pointer = lead_send
                    && facts
                        .and_then(|f| f.sessions.get(s(&op, "sessionKey")))
                        .is_some_and(|session| action::terminal_inbox_pointer(&op, session));
                let earlier = op["op"] == "send"
                    && op["mode"] != "steer"
                    && one!(
                        self,
                        "SELECT to_jsonb(true) FROM app.cli_team_mail m JOIN app.cli_team_mail p ON (m.wid,m.run_id,m.recipient)=(p.wid,p.run_id,p.recipient) AND p.seq<m.seq
                         WHERE m.wid=app.current_wid() AND m.id=$1 AND p.read_at IS NULL AND p.hold_reason IS NULL
                         AND coalesce(p.delivery_request_id,'') NOT LIKE 'team-steer:%'
                         AND (p.status='pending' OR ($2 AND m.recipient='lead' AND p.terminal_pointer
                              AND p.status IN ('queued','delivered'))) LIMIT 1",
                        s(&op, "mailId"), pointer
                    ) == true;
                if paused || baseline || earlier || state != "active" || stopped || closed == true {
                    let next = if (state == "paused"
                        || (paused || baseline || earlier) && state == "active")
                        && !stopped
                        && closed != true
                    {
                        "ready"
                    } else {
                        "cancelled"
                    };
                    exec!(
                        self,
                        "UPDATE app.outbox SET state=$3,claim_until=NULL,claim_epoch=CASE WHEN $3='cancelled' THEN claim_epoch END,attempt_id=CASE WHEN $3='cancelled' THEN attempt_id END,due_at=clock_timestamp()+interval '5 seconds' WHERE wid=app.current_wid() AND effect_key=$1 AND attempt_id=$2 AND state='claimed'",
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
                if lead_send {
                    // A retry may have switched from the terminal to direct
                    // delivery. Only the current attempt can cover later mail.
                    exec!(
                        self,
                        "UPDATE app.cli_team_mail SET terminal_pointer=$2
                         WHERE wid=app.current_wid() AND id=$1 AND status='pending'
                           AND read_at IS NULL AND terminal_pointer<>$2",
                        s(&op, "mailId"),
                        pointer
                    );
                }
            }
            self.sending(a).await?;
        }
        Ok(Some(Work {
            operation: op,
            observation: attempt.as_ref().map_or_else(Uuid::new_v4, |a| a.attempt_id),
            attempt,
            key,
            proof,
        }))
    }
    pub async fn team_settle(
        &mut self,
        cipher: &WorkspaceCipher,
        job: impl std::borrow::Borrow<Work>,
        reply: &V,
    ) -> Result<()> {
        self.team_settle_delivery(cipher, job.borrow(), reply, None, false)
            .await
    }

    // Only a persisted *registering*
    // phase proves this producer could never have entered its writer.
    pub(crate) async fn team_recover_bridge(
        &mut self,
        c: &WorkspaceCipher,
        id: &str,
        socket: Uuid,
        effect: &str,
        token: Uuid,
    ) -> Result<()> {
        let row:Option<(String,String,String)>=sqlx::query_as("SELECT o.state,o.payload_ref,e.payload
            FROM app.cli_bridge_images b JOIN app.outbox o USING(wid,effect_key,attempt_id)
            JOIN app.cli_team_effects e USING(wid,effect_key)
            WHERE b.wid=app.current_wid() AND b.op_id=$1 AND b.socket=$2 AND b.effect_key=$3
            AND b.attempt_id=$4 AND b.phase='registering' AND o.kind=$5 AND o.state IN ('sending','unknown')
            LIMIT 1 FOR UPDATE OF o").bind(id).bind(socket).bind(effect).bind(token).bind(TOPIC)
            .fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((state, payload_ref, ciphertext)) = row else {
            // The attempt no longer owns the envelope. Do not disturb any
            // later receipt or another queue entry. No frame could use these IDs.
            return self.cli_discard_bridge(id, socket).await;
        };
        let key = EffectKey::from_stored(effect)?;
        let operation = c.decrypt_json::<V>(&ciphertext)?;
        if operation["op"] != "bot-send" {
            return Err(CoreError::Conflict);
        }
        let job = Work {
            operation,
            attempt: (state == "sending").then(|| Attempt {
                key: key.clone(),
                attempt_id: token,
                kind: TOPIC.into(),
                payload_ref,
            }),
            key,
            proof: Some(token),
            observation: Uuid::new_v4(),
        };
        self.team_settle_delivery(
            c,
            &job,
            &json!({"ok":false,"notExecuted":true,"code":"not_sent"}),
            Some((id, socket)),
            true,
        )
        .await
    }

    async fn team_settle_delivery(
        &mut self,
        cipher: &WorkspaceCipher,
        job: &Work,
        reply: &V,
        unsent: Option<(&str, Uuid)>,
        recovered_pending: bool,
    ) -> Result<()> {
        // Normalize object order before opening the transaction. Keep
        // array order and integer precision in the receipt comparison.
        let hash = {
            let mut ordered = reply.clone();
            ordered.sort_all_objects();
            RequestHash::of(ordered.to_string().as_bytes())
        };
        let token = job
            .attempt
            .as_ref()
            .map(|a| a.attempt_id)
            .or(job.proof)
            .ok_or(CoreError::StaleFence)?;
        // Recovery and a late producer have different observations. Persist
        // a distinct, scoped recovery fingerprint only after atomically proving
        // non-delivery on the matching D25 reservation below.
        let recovered_hash = unsent
            .filter(|_| reply["notExecuted"] == true && job.operation["op"] == "bot-send")
            .map(|(id, socket)| {
                let op = &job.operation;
                RequestHash::of(
                    json!([
                        "cli.bridge.not_sent",
                        job.key.as_str(),
                        token,
                        id,
                        socket,
                        op["id"],
                        op["toolCallId"],
                        op["sessionKey"],
                        op["dispatchId"],
                        op["sentAt"],
                        op["receipt"]["caller"],
                        op["receipt"]["command"],
                        op["receipt"]["request"]
                    ])
                    .to_string()
                    .as_bytes(),
                )
            });
        let hash = if recovered_pending {
            recovered_hash.as_ref().ok_or(CoreError::Conflict)?
        } else {
            &hash
        };
        // Keep the last receipt even after the envelope is deleted (terminal)
        // or the attempt ID is cleared (definitely unsent, back to ready).
        let (state, current, replay, same, recovered) =
            sqlx::query_as::<_, (String, Option<Uuid>, bool, bool, bool)>(
                "SELECT o.state,o.attempt_id,
                coalesce(r.attempt_id=$2 AND r.observation_id=$3,false),
                coalesce(r.result_hash=$4,false),
                coalesce(r.attempt_id=$2 AND r.result_hash=$6 AND o.claim_epoch=$7,false)
             FROM app.outbox o LEFT JOIN app.cli_team_result_receipts r USING(wid,effect_key)
             WHERE o.wid=app.current_wid() AND o.effect_key=$1 AND o.kind=$5 FOR UPDATE OF o",
            )
            .bind(job.key.as_str())
            .bind(token)
            .bind(job.observation)
            .bind(hash.bytes().as_slice())
            .bind(TOPIC)
            .bind(recovered_hash.as_ref().map(|h| h.bytes().as_slice()))
            .bind(i64::try_from(self.fence().epoch()).map_err(|_| CoreError::StaleFence)?)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .ok_or(CoreError::StaleFence)?;
        if current.is_some_and(|id| id != token) {
            return Err(CoreError::StaleFence);
        }
        if replay {
            return if same {
                Ok(())
            } else {
                Err(CoreError::Conflict)
            };
        }
        if let Some((id, _)) = unsent
            && recovered
            && !job.lookup()
            && state == "failed"
            && current == Some(token)
        {
            let confirmed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_agent_ops d
                JOIN app.bot_cli_tool_records t ON (t.wid,t.session_key)=(d.wid,d.session_key)
                WHERE d.wid=app.current_wid() AND d.id=$1 AND d.status='failed' AND d.error_code='not_sent'
                AND d.session_key=$2 AND t.tool_call_id=$3 AND t.sent_at=$4)")
                .bind(id).bind(s(&job.operation,"sessionKey")).bind(s(&job.operation,"toolCallId"))
                .bind(job.operation["sentAt"].as_i64()).fetch_one(self.connection()).await.map_err(db_error)?;
            if !confirmed {
                return Err(CoreError::StaleFence);
            }
            // A registration may have completed after the first G lookup.
            // Make its pending compensation immediately eligible, even if the
            // original producer dies before it can run the short revoke pass.
            exec!(self,"UPDATE app.cli_bridge_images SET next_check=0
                WHERE wid=app.current_wid() AND op_id=$1 AND effect_key=$2 AND attempt_id=$3 AND phase='revoke'",
                id,job.key.as_str(),token);
            return Ok(());
        }
        let expected = if job.attempt.is_some() {
            "sending"
        } else {
            "unknown"
        };
        // The lease sweeper may have moved this very attempt to unknown
        // while the original writer was still deciding whether to accept.
        let rejected_after_expiry = unsent.is_some() && state == "unknown";
        if current != Some(token) || (state != expected && !rejected_after_expiry) {
            return Err(CoreError::StaleFence);
        }
        if let Some((id, socket)) = unsent {
            // An identical retry has already returned above. On the first
            // attempt require an actual release of this exact D25 delivery.
            if reply["notExecuted"] != true
                || (job.lookup() && !recovered_pending)
                || !matches!(s(&job.operation, "op"), "bot-send" | "approve")
                || self
                    .cli_late_team_effect(id)
                    .await?
                    .is_none_or(|(kind, source)| {
                        job.operation["op"] != kind || job.operation["id"] != source
                    })
                || !self.cli_rejected_before_write(id, socket, cipher).await?
            {
                return Err(CoreError::UnknownEffect);
            }
            self.cli_discard_bridge(id, socket).await?;
        }
        self.team_apply_result(cipher, job, reply, rejected_after_expiry.then_some(token))
            .await?;
        exec!(self,"INSERT INTO app.cli_team_result_receipts(wid,effect_key,attempt_id,observation_id,result_hash)
            VALUES(app.current_wid(),$1,$2,$3,$4)
            ON CONFLICT(wid,effect_key) DO UPDATE SET attempt_id=excluded.attempt_id,
                observation_id=excluded.observation_id,result_hash=excluded.result_hash",
            job.key.as_str(),token,job.observation,hash.bytes().as_slice());
        Ok(())
    }

    async fn team_apply_result(
        &mut self,
        cipher: &WorkspaceCipher,
        job: &Work,
        reply: &V,
        rejected_attempt: Option<Uuid>,
    ) -> Result<()> {
        let now = self.team_time().await?;
        // The exact producer rejection above is independent of any device lookup.
        let lookup = job.lookup() && rejected_attempt.is_none();
        let op = &job.operation;
        let mut evidence = if reply.is_object() {
            reply.clone()
        } else {
            json!({"ok":false,"uncertain":true})
        };
        if lookup && !receipt_matches(op, reply) {
            evidence = json!({"ok":false,"uncertain":true});
        } else if lookup
            && op["op"] == "send"
            && (reply["uncertain"] == true || reply["status"] == "uncertain")
            && let Some(status) = self.team_retire_steer(cipher, op, reply, now).await?
        {
            if status == "unverified" {
                // No delivery proof. Preserve unknown in the public outbox and do
                // not turn the passage of time into permission for another send.
                if let Some(attempt) = job.attempt.as_ref() {
                    self.finish(attempt, Outcome::Unknown).await?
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
        if evidence["notExecuted"] == true
            || matches!(
                s(&evidence, "status"),
                "cancelled" | "withdrawn" | "failed" | "undelivered"
            )
        {
            evidence["ok"] = false.into();
        }
        if op["op"] == "stop"
            && (evidence.get("stopped").is_some_and(|v| v != true)
                || evidence["result"].get("stopped").is_some_and(|v| v != true))
        {
            evidence["ok"] = false.into();
        }
        if lookup && evidence["retryable"] == true {
            evidence["retryable"] = false.into();
        }
        if op["op"] == "start"
            && evidence["ok"] == true
            && !reuse::valid_start_result(op, &evidence)
        {
            // An unrelated start receipt proves neither rejection nor delivery.
            evidence = json!({"ok":false,"uncertain":true});
        }
        let reply = &evidence;
        let ok = reply["ok"] == true;
        let uncertain = reply["status"] == "queued" && matches!(s(op, "op"), "send" | "bot-send")
            || reply["uncertain"] == true
            || matches!(s(reply, "status"), "unknown" | "uncertain")
            || !reply["ok"].is_boolean();
        let reference = s(op, "id");
        if let Some(attempt) = job.attempt.as_ref().filter(|_| rejected_attempt.is_none()) {
            if !lookup
                && !uncertain
                && !ok
                && op["op"] == "send"
                && op["mode"] != "steer"
                && !reference.starts_with("team-steer:")
                && reply["retryable"] == true
                && reply["notExecuted"] == true
                && reply["outboxId"].is_null()
                && !matches!(s(reply, "status"), "withdrawn" | "cancelled" | "denied")
                && matches!(
                    s(reply, "code"),
                    "device_offline" | "busy" | "syncing" | "paused" | "snapshot_unavailable"
                )
                && self
                    .team_defer_mail(attempt, op, reply["waitOnline"] == true, now)
                    .await?
            {
                return Ok(());
            }
            self.finish(
                attempt,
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
            let first = match s(op, "op") {
                "start" | "wake-start" => one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.cli_team_dispatches WHERE wid=app.current_wid() AND id=$1 AND status='starting'",
                    s(op, "assignmentId")
                ),
                "bot-send" => one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.bot_cli_dispatches WHERE wid=app.current_wid() AND id=$1 AND sent_at=$2 AND status='running' AND NOT send_uncertain",
                    s(op, "dispatchId"),
                    op["sentAt"].as_i64()
                ),
                "send" if reply["status"] != "queued" => one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.cli_team_mail WHERE wid=app.current_wid() AND id=$1 AND status IN ('pending','queued') AND read_at IS NULL",
                    s(op, "mailId")
                ),
                _ => V::Null,
            };
            if first != true {
                if op["op"] == "stop" {
                    self.team_worker_stop_settled(op, reply, ok, uncertain, false, now)
                        .await?;
                }
                return Ok(());
            }
        } else {
            self.reconcile(
                &job.key,
                rejected_attempt.or(job.proof).ok_or(CoreError::Conflict)?,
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
        let stop_retried = if !ok
            && !uncertain
            && op["op"] == "stop"
            && reply["code"] == "busy"
            && reply["status"] == "failed"
            && receipt_matches(op, reply)
        {
            self.team_retry_worker_stop(cipher, op, now).await?
        } else {
            false
        };
        let run = s(op, "runId");
        if op["op"] == "approve" && !uncertain {
            if !ok {
                self.team_handoff(
                    cipher,
                    s(op, "sessionKey"),
                    s(op, "requestId"),
                    "审批未确认，已转交用户",
                    now,
                )
                .await?
            } else {
                self.team_request_closed(s(op, "sessionKey"), s(op, "requestId"))
                    .await?
            }
        }
        let result = match s(op, "op") {
            "bot-send" => {
                // A pending or ambiguous D25 delivery still owns its session.
                // Never release the unique active slot on a timeout.
                if uncertain {
                    exec!(
                        self,
                        "UPDATE app.bot_cli_dispatches SET send_uncertain=true,updated_at=$3 WHERE wid=app.current_wid() AND id=$1 AND sent_at=$2 AND status='running' AND NOT send_uncertain",
                        s(op, "dispatchId"),
                        op["sentAt"].as_i64(),
                        now
                    );
                } else {
                    exec!(
                        self,
                        "UPDATE app.bot_cli_dispatches SET send_uncertain=false,status=CASE WHEN $3 THEN 'running' ELSE 'failed' END,updated_at=$4 WHERE wid=app.current_wid() AND id=$1 AND sent_at=$2 AND status='running'",
                        s(op, "dispatchId"),
                        op["sentAt"].as_i64(),
                        ok,
                        now
                    );
                }
                if ok && !uncertain && op["completion"].is_object() {
                    success("", op["completion"].clone())
                } else {
                    reply.clone()
                }
            }
            "wake-start" if ok && !uncertain => {
                if one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.cli_team_dispatches d JOIN app.cli_team_workers w ON (d.wid,d.worker_id)=(w.wid,w.id) WHERE d.wid=app.current_wid() AND d.id=$1 AND w.status='starting' AND d.status IN ('starting','unknown')",
                    s(op, "assignmentId")
                ) != true
                {
                    fail("唤醒完成时派活已关闭")
                } else {
                    let mut next = op.clone();
                    next["op"] = "start".into();
                    next["wake"] = false.into();
                    self.team_stage(cipher, next, now).await?;
                    V::Null
                }
            }
            "wake-start" | "start" => {
                let mut response = self
                    .team_settle_start(cipher, op, reply, uncertain, now)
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
                    response["text"]=format!("{} 已启用自动审查（{engine}，最多 {rounds} 轮）。中间自动修复和复审，等待验收或裁决通知。\n{}",s(op,"workerName"),s(&response,"text")).into()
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
                let name = s(op, "workerName");
                let msg = if op["decision"] == "escalate" {
                    format!(
                        "已将 {name} 的审批请求（{}）转交给用户处理。请结束本轮等待用户审批。",
                        s(op, "tool")
                    )
                } else {
                    format!(
                        "已{} {name} 的权限请求（{}）。请结束本轮等待工人继续执行并汇报。",
                        if op["decision"] == "allow" {
                            "允许"
                        } else {
                            "拒绝"
                        },
                        s(op, "tool")
                    )
                };
                success(
                    msg,
                    json!({"requestId":op["requestId"],"worker":name,"decision":op["decision"]}),
                )
            }
            "wake" if ok && !uncertain => dispatch::wake_reply(&reply["device"], false),
            "send" => {
                // A successful steer can arrive after done. Still settle its
                // delivery, but never create work under a terminal run.
                let follow = op["mode"] == "steer"
                    && op["follow"] == true
                    && ok
                    && !uncertain
                    && exec!(
                        self,
                        "UPDATE app.cli_team_runs SET updated_at=greatest(updated_at,$2)
                        WHERE wid=app.current_wid() AND id=$1 AND status IN ('active','paused')",
                        run,
                        now
                    ) == 1;
                self.team_batch(cipher, op, reply, uncertain, now).await?;
                if op["mode"] == "steer"
                    && op["reviveAt"].is_i64()
                    && (ok || uncertain)
                    && reply["notExecuted"] != true
                    && !matches!(
                        s(reply, "status"),
                        "queued" | "failed" | "cancelled" | "withdrawn" | "undelivered"
                    )
                {
                    self.team_settle_revival(cipher, op, now).await?;
                }
                if op["mode"] == "steer" && ok && !uncertain {
                    let name = s(&op["payload"], "workerName");
                    let worker = s(op, "workerId");
                    if follow {
                        let task = self.team_task(worker).await?;
                        if task["assignment_id"] == op["previous"]
                            && task["assignment_status"] == "reported"
                            && self.team_member(worker).await?["status"] == "active"
                        {
                            self.team_follow_up(cipher, &task, worker, s(op, "text"), now)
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
            "stop" => {
                self.team_handoff_stop_settled(op, reply, ok, uncertain, now)
                    .await?;
                self.team_worker_stop_settled(op, reply, ok, uncertain, stop_retried, now)
                    .await?;
                reply.clone()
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
    pub(super) async fn team_settle_start(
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
            "SELECT to_jsonb(d)||jsonb_build_object('run',r.status,'lead',r.lead_key,'run_device',r.device_id,'run_cwd',r.cwd,'worker',w.status,'engine',w.engine,'device',w.device_id,'spec',t.spec,'task_title',t.title,'cwd',w.cwd) FROM app.cli_team_dispatches d JOIN app.cli_team_workers w ON (w.wid,w.id)=(d.wid,d.worker_id) JOIN app.cli_team_tasks t ON (t.wid,t.id,t.worker_id)=(d.wid,d.task_id,w.id) JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id) WHERE d.wid=app.current_wid() AND d.id=$1 AND d.start_op_id=$2 AND t.id=$3 AND w.id=$4 AND r.id=$5",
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
        if cancelled && op["args"]["team"]["resume"].is_object() && !uncertain {
            exec!(self,"UPDATE app.cli_team_worker_pool SET state='disabled',removed=true,updated_at=$3
                    WHERE wid=app.current_wid() AND reserved_worker_id=$1 AND id=$2 AND state='reserved'
                        AND EXISTS(SELECT FROM app.cli_team_workers w WHERE w.wid=app.current_wid()
                            AND w.id=$1 AND w.binding_id=$4)",
                    worker,s(&op["reuseSource"],"pool"),now,s(&op["args"]["team"]["resume"],"bindingId"));
            return Ok(fail(format!("工人 {name} 的恢复请求已失效")));
        }
        if !cancelled
            && !uncertain
            && reply["ok"] == false
            && self.team_resume_rejected(cipher, op, reply, now).await?
        {
            return Ok(V::Null);
        }
        if reply["ok"] == true && !uncertain {
            if !key.starts_with(&format!("{}:", s(op, "deviceId"))) || key.is_empty() {
                return Err(CoreError::Invalid);
            }
            self.team_can_use_key(key).await?;
            if one!(
                self,
                "SELECT to_jsonb(true) FROM app.cli_team_runs WHERE wid=app.current_wid() AND lead_key=$1 AND status IN ('active','paused') LIMIT 1",
                key
            ) == true
            {
                return Err(CoreError::Conflict);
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
                self.team_stage(cipher,json!({"op":"stop","id":format!("late:{dispatch}"),"sessionKey":key,"runId":run,"retire":true,"retireAt":now}),now).await?;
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
            if !self.team_bind_resume(op, reply).await? {
                // The user may have removed the candidate while a device
                // was starting. Never mail the old task to a stale identity.
                return Box::pin(self.team_settle_start(
                    cipher,
                    op,
                    &json!({
                        "ok":false,"error":"候选会话已经变化，未下发任务"
                    }),
                    false,
                    now,
                ))
                .await;
            }
            let cwd = reply["cwd"].as_str().unwrap_or_else(|| s(&row, "cwd"));
            let wb_id = self
                .team_attach_worker_workbench(
                    s(&row, "lead"),
                    s(&row, "run_device"),
                    s(&row, "run_cwd"),
                    worker,
                    key,
                    s(&row, "device"),
                    s(&row, "engine"),
                    cwd,
                    s(&row, "task_title"),
                    reply["workbenchId"].as_str(),
                    now,
                )
                .await?;
            let wb_ref = wb_id.as_deref().or_else(|| reply["workbenchId"].as_str());
            exec!(
                self,
                "UPDATE app.cli_team_workers SET status='active',session_key=$2,cwd=$3,base_ref=coalesce(base_ref,$4),workbench_id=$5,updated_at=$6 WHERE wid=app.current_wid() AND id=$1",
                worker,
                key,
                cwd,
                reply["baseRef"].as_str(),
                wb_ref,
                now
            );
            exec!(
                self,
                "UPDATE app.cli_team_handoffs SET status='done',updated_at=$2 WHERE wid=app.current_wid() AND new_worker_id=$1 AND status='launching'",
                worker,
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
            let resumed = op["args"]["team"]["resume"].is_object();
            let instruction = if resumed {
                format!(
                    "新协作已开始。此前消息仅作背景，请先运行 nex task 核对本轮任务与权限。\n\n{}",
                    spec.as_str()
                )
            } else {
                spec.to_string()
            };
            self.team_mail(cipher,run,json!({"type":"task","subject":op["title"],"sender":"lead","recipient":format!("worker:{worker}"),"body":instruction,"payload":{"cardKind":"task","goal":op["goal"],"brief":op["brief"],"taskTitle":op["title"],"role":op["args"]["team"]["role"],"baseRef":reply["baseRef"],"baseBranch":op["args"]["worktree"]["baseBranch"],"workerName":name,"targetSessionKey":key,"cwd":cwd}}),now).await?;
            let mut data = op["data"].clone();
            if data.is_object() {
                data["assignmentId"] = json!(dispatch);
                data["workerId"] = json!(worker);
                if op["reuseSource"].is_object() {
                    data["sourceRunId"] = op["reuseSource"]["run"].clone();
                    if op["args"]["team"]["resume"].is_object() {
                        data["reuseMode"] = json!("resume");
                        data["poolWorkerId"] = op["reuseSource"]["pool"].clone();
                    } else {
                        data["reuseMode"] = json!("handoff");
                    }
                } else {
                    data["reuseMode"] = json!("fresh");
                }
            }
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
            // A definite preflight failure relinquishes the worker and any
            // reserved reviewer. Another launch needs a new user action.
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
            let reason = if uncertain {
                "启动结果未确认，请核对设备"
            } else {
                reply["error"].as_str().unwrap_or("启动失败")
            };
            let mut rolled_back_handoff = false;
            if !uncertain {
                rolled_back_handoff = self
                    .team_handoff_fail_for_new_worker(cipher, worker, reason, now)
                    .await?;
                if !rolled_back_handoff {
                    // Release the reserved reviewer when no worker was launched.
                    let gate = self.team_gate(worker).await?;
                    if gate["reviewer"] == worker {
                        self.team_review_error(cipher, &gate, "审查者启动失败", now)
                            .await?
                    }
                    if gate["implementer"] == worker {
                        self.team_end_review(cipher, &gate, true, now).await?;
                    }
                }
            }
            if !rolled_back_handoff {
                let notice = if uncertain {
                    format!("工人 {name} 启动结果未确认，请核对设备或停止该工人")
                } else {
                    format!("工人 {name} 启动失败：{reason}")
                };
                self.team_notice(cipher, run, &notice, now).await?;
            }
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
        if changed > 0
            && state == "held"
            && !uncertain
            && op["payload"]["cardKind"] == "task"
            && op["workerId"].is_string()
        {
            let worker = s(op, "workerId");
            let w = self.team_member(worker).await?;
            // A definite task-delivery rejection releases the seat. Leave
            // uncertain attempts blocked until evidence or a user decision.
            exec!(
                self,
                "UPDATE app.cli_team_dispatches SET status='failed',settled_at=$2,updated_at=$2 WHERE wid=app.current_wid() AND worker_id=$1 AND status='running'",
                worker,
                now
            );
            exec!(
                self,
                "UPDATE app.cli_team_tasks SET status='failed',updated_at=$2 WHERE wid=app.current_wid() AND worker_id=$1 AND status IN ('running','blocked')",
                worker,
                now
            );
            exec!(
                self,
                "UPDATE app.cli_team_workers SET status='failed',updated_at=$2 WHERE wid=app.current_wid() AND id=$1 AND status='active'",
                worker,
                now
            );
            let gate = self.team_gate(worker).await?;
            if gate["implementer"] == worker {
                self.team_end_review(cipher, &gate, true, now).await?;
            } else if gate["reviewer"] == worker {
                self.team_review_error(cipher, &gate, "审查任务投递失败", now)
                    .await?;
            }
            self.team_stop_process(cipher, &w, now).await?;
        } else if changed > 0 && op["payload"]["cardKind"] == "task" && !op["workerId"].is_null() {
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

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn team_attach_worker_workbench(
        &mut self,
        lead_key: &str,
        run_device: &str,
        run_cwd: &str,
        _worker_id: &str,
        worker_key: &str,
        worker_device: &str,
        worker_engine: &str,
        worker_cwd: &str,
        title: &str,
        hint_wb_id: Option<&str>,
        now: i64,
    ) -> Result<Option<String>> {
        if lead_key.is_empty() || worker_key.is_empty() || lead_key == worker_key {
            return Ok(None);
        }
        let split_key = |k: &str| -> (String, String) {
            let mut parts = k.splitn(3, ':');
            (
                parts.next().unwrap_or_default().to_owned(),
                parts.next().unwrap_or_default().to_owned(),
            )
        };

        let existing_lead: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT w.id,w.parent_id FROM app.cli_agent_workbench w
             WHERE w.wid=app.current_wid() AND w.deleted_at IS NULL
               AND (w.session_key=$1 OR EXISTS(
                 SELECT FROM app.cli_agent_workbench_segments g
                 WHERE (g.wid,g.workbench_id)=(w.wid,w.id) AND g.session_key=$1
               ))
             ORDER BY (w.session_key=$1) DESC,w.updated_at DESC,w.legacy_seq DESC
             LIMIT 1",
        )
        .bind(lead_key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;

        let (lead_wb_id, lead_parent) = if let Some(found) = existing_lead {
            found
        } else {
            let deleted_lead: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                  SELECT FROM app.cli_agent_workbench w
                  WHERE w.wid=app.current_wid() AND w.deleted_at IS NOT NULL
                    AND (w.session_key=$1 OR EXISTS(
                      SELECT FROM app.cli_agent_workbench_segments g
                      WHERE (g.wid,g.workbench_id)=(w.wid,w.id) AND g.session_key=$1
                    ))
                )",
            )
            .bind(lead_key)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if deleted_lead {
                return Ok(None);
            }
            let session_meta: Option<(String, String, String)> = sqlx::query_as(
                "SELECT device_id,engine,cwd FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=$1 LIMIT 1",
            )
            .bind(lead_key)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
            let (parsed_dev, parsed_eng) = split_key(lead_key);
            let (dev, eng, cwd) = match session_meta {
                Some((d, e, c)) => (d, e, c),
                None => (
                    if !run_device.is_empty() {
                        run_device.to_owned()
                    } else {
                        parsed_dev
                    },
                    parsed_eng,
                    run_cwd.to_owned(),
                ),
            };
            let lead_id = id();
            sqlx::query(
                "INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,cwd,parent_id,kind,title,created_at,updated_at)
                 VALUES(app.current_wid(),$1,$2,nullif($3,''),nullif($4,''),$5,NULL,'main','',$6,$6)",
            )
            .bind(&lead_id)
            .bind(lead_key)
            .bind(&dev)
            .bind(&eng)
            .bind(&cwd)
            .bind(now)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            (lead_id, None)
        };

        let existing_worker: Option<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT w.id,w.kind,w.parent_id FROM app.cli_agent_workbench w
             WHERE w.wid=app.current_wid() AND w.deleted_at IS NULL
               AND (w.session_key=$1 OR EXISTS(
                 SELECT FROM app.cli_agent_workbench_segments g
                 WHERE (g.wid,g.workbench_id)=(w.wid,w.id) AND g.session_key=$1
               ))
             ORDER BY (w.session_key=$1) DESC,w.updated_at DESC,w.legacy_seq DESC
             LIMIT 1",
        )
        .bind(worker_key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;

        if let Some((wb_id, wb_kind, wb_parent)) = existing_worker {
            if wb_id == lead_wb_id || lead_parent.as_deref() == Some(wb_id.as_str()) {
                return Ok(Some(wb_id));
            }
            if matches!(wb_kind.as_str(), "main" | "worker") && wb_parent.is_none() {
                sqlx::query(
                    "UPDATE app.cli_agent_workbench
                     SET parent_id=$2,kind='worker',title=CASE WHEN title='' THEN $3 ELSE title END,version=version+1,updated_at=$4
                     WHERE wid=app.current_wid() AND id=$1 AND deleted_at IS NULL",
                )
                .bind(&wb_id)
                .bind(&lead_wb_id)
                .bind(title)
                .bind(now)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            }
            return Ok(Some(wb_id));
        }

        let deleted_worker: bool = sqlx::query_scalar(
            "SELECT EXISTS(
              SELECT FROM app.cli_agent_workbench w
              WHERE w.wid=app.current_wid() AND w.deleted_at IS NOT NULL
                AND (w.session_key=$1 OR EXISTS(
                  SELECT FROM app.cli_agent_workbench_segments g
                  WHERE (g.wid,g.workbench_id)=(w.wid,w.id) AND g.session_key=$1
                ))
            )",
        )
        .bind(worker_key)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if deleted_worker {
            return Ok(None);
        }

        let wb_id = match hint_wb_id.filter(|h| !h.is_empty()) {
            Some(hint) => {
                let exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT FROM app.cli_agent_workbench WHERE wid=app.current_wid() AND id=$1)",
                )
                .bind(hint)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
                if exists { id() } else { hint.to_owned() }
            }
            None => id(),
        };
        let (parsed_dev, parsed_eng) = split_key(worker_key);
        let dev = if !worker_device.is_empty() {
            worker_device
        } else {
            &parsed_dev
        };
        let eng = if !worker_engine.is_empty() {
            worker_engine
        } else {
            &parsed_eng
        };
        sqlx::query(
            "INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,cwd,parent_id,kind,title,created_at,updated_at)
             VALUES(app.current_wid(),$1,$2,nullif($3,''),nullif($4,''),$5,$6,'worker',$7,$8,$8)",
        )
        .bind(&wb_id)
        .bind(worker_key)
        .bind(dev)
        .bind(eng)
        .bind(worker_cwd)
        .bind(&lead_wb_id)
        .bind(title)
        .bind(now)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(Some(wb_id))
    }

    pub(super) async fn team_repair_worker_workbenches(&mut self, now: i64) -> Result<bool> {
        let candidates = rows!(
            self,
            "SELECT jsonb_build_object(
                'workerId',w.id,'sessionKey',w.session_key,'workerDevice',w.device_id,'workerEngine',w.engine,
                'workerCwd',w.cwd,'workerTitle',coalesce(nullif(t.title,''),w.title,''),'workerWbId',w.workbench_id,
                'leadKey',r.lead_key,'runDevice',r.device_id,'runCwd',r.cwd
             )
             FROM app.cli_team_workers w
             JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
             LEFT JOIN LATERAL (
                SELECT title FROM app.cli_team_tasks t WHERE (t.wid,t.worker_id)=(w.wid,w.id) ORDER BY legacy_seq DESC LIMIT 1
             ) t ON true
             LEFT JOIN app.cli_agent_workbench wb ON wb.wid=w.wid AND wb.session_key=w.session_key AND wb.deleted_at IS NULL
             WHERE w.wid=app.current_wid()
               AND w.session_key IS NOT NULL AND w.session_key<>'' AND w.session_key<>r.lead_key
               AND NOT EXISTS(SELECT FROM app.cli_agent_workbench dw WHERE dw.wid=w.wid AND dw.session_key=w.session_key AND dw.deleted_at IS NOT NULL)
               AND NOT EXISTS(SELECT FROM app.cli_agent_workbench dl WHERE dl.wid=r.wid AND dl.session_key=r.lead_key AND dl.deleted_at IS NOT NULL)
               AND (
                 (wb.id IS NOT NULL AND wb.kind IN ('main','worker') AND wb.parent_id IS NULL)
                 OR (wb.id IS NULL AND NOT EXISTS(
                   SELECT FROM app.cli_agent_workbench_segments g
                   JOIN app.cli_agent_workbench gw ON (gw.wid,gw.id)=(g.wid,g.workbench_id)
                   WHERE g.wid=w.wid AND g.session_key=w.session_key AND gw.deleted_at IS NULL
                 ))
                 OR (wb.id IS NOT NULL AND wb.kind='worker' AND wb.parent_id IS NOT NULL AND w.workbench_id IS DISTINCT FROM wb.id)
               )
             ORDER BY w.updated_at DESC,w.legacy_seq DESC
             LIMIT 50"
        );
        if candidates.is_empty() {
            return Ok(false);
        }
        let mut repaired = 0usize;
        for c in &candidates {
            if self.batch_full() {
                return Ok(true);
            }
            let worker_id = s(c, "workerId");
            let session_key = s(c, "sessionKey");
            if let Some(wb_id) = self
                .team_attach_worker_workbench(
                    s(c, "leadKey"),
                    s(c, "runDevice"),
                    s(c, "runCwd"),
                    worker_id,
                    session_key,
                    s(c, "workerDevice"),
                    s(c, "workerEngine"),
                    s(c, "workerCwd"),
                    s(c, "workerTitle"),
                    c["workerWbId"].as_str(),
                    now,
                )
                .await?
            {
                exec!(
                    self,
                    "UPDATE app.cli_team_workers SET workbench_id=$2 WHERE wid=app.current_wid() AND id=$1 AND workbench_id IS DISTINCT FROM $2",
                    worker_id,
                    &wb_id
                );
                repaired += 1;
            }
        }
        Ok(repaired == 50)
    }
}
