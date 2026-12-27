use super::*;
use crate::postgres::Decision;

type Expiring = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    i64,
    i64,
);

pub enum Reply {
    Result(ToolResult),
    Pending(PendingState),
}

pub(super) fn retryable_read(op: &Operation) -> bool {
    READ_ONLY.contains(&op.action.as_str())
        || matches!(
            op.action.as_str(),
            "agent.directory"
                | "todo.list"
                | "routine.list"
                | "attachment.read"
                | "secret.list"
                | "job.list"
        )
        || (op.action == "web.fetch"
            && op.args.get("method").is_none_or(|v| {
                v.as_str().is_some_and(|m| {
                    m.eq_ignore_ascii_case("GET") || m.eq_ignore_ascii_case("HEAD")
                })
            }))
        || (op.action == "connector.call"
            && op.args.get("tool").is_some_and(|v| v == "feishu_read"))
}
fn decode(
    id: &str,
    status: &str,
    result: Option<String>,
    media: Value,
    interrupted: bool,
) -> Result<Reply> {
    let outcome = match status {
        "awaiting_approval" => return Ok(Reply::Pending(PendingState::Approval)),
        "ready" | "proposed" | "executing" => return Ok(Reply::Pending(PendingState::Executing)),
        "succeeded" => ToolOutcome::Succeeded,
        "cancelled" => ToolOutcome::Cancelled,
        "rejected" => ToolOutcome::Rejected,
        "failed" if interrupted => ToolOutcome::Interrupted,
        "failed" => ToolOutcome::Failed,
        "unknown" => ToolOutcome::Unknown,
        _ => return Err(CoreError::Invalid),
    };
    let mut result=result.map(|s|serde_json::from_str::<Value>(&s)).transpose().map_err(|_|CoreError::Invalid)?
      .unwrap_or_else(||json!({"error":if status=="unknown" {failure_text(FailureCode::UnknownEffect)}else{status}}));
    // Keep full evidence in the receipt. Bound only the projection returned to the pipe.
    let text = result.to_string();
    if text.len() > 512 * 1024 {
        result = json!({"truncated":true,"excerpt":core_domain::domains::conversations::prefix(&text,64_000)})
    }
    Ok(Reply::Result(ToolResult {
        call_id: id.into(),
        outcome,
        result,
        media: serde_json::from_value(media).map_err(|_| CoreError::Invalid)?,
    }))
}

impl PgRead {
    pub async fn lookup_tool(&mut self, run: &Run, call: &str) -> Result<Reply> {
        let item: Option<(String, Option<String>, Value, bool)> = get!(
            self,
            "SELECT status,result_json,media,interrupted FROM app.tool_calls WHERE id=$1 AND task_id=$2 AND conversation_id=$3 AND retention_stage=0",
            call,
            &run.task,
            &run.conversation
        );
        match item {
            Some((status, result, media, interrupted)) => {
                decode(call, &status, result, media, interrupted)
            }
            // A checkpoint may precede dispatch. A missing ledger row does
            // not establish non-execution for an imported call.
            None => decode(call, "unknown", None, json!([]), false),
        }
    }
}

impl PgWrite {
    /// A canonical proposal acknowledged before the runner died may not have
    /// reached ToolIntent. Only D08 proposals with *no* ledger row can be
    /// authorized here. Imported calls without a positive proof stay unknown.
    pub async fn unsubmitted(
        &mut self,
        run: &Run,
        key: &str,
    ) -> Result<Option<(String, ToolCall)>> {
        self.lock_workflow().await?;
        let through = self.assert_run(run).await?;
        let row:Option<(Value,)>=get!(self,"SELECT to_jsonb(e)-'wid'-'work_tokens'-'metadata' FROM app.runtime_proposal p
         JOIN app.session_event e USING(wid,conversation_id,event_id)
         JOIN app.pending_tool t ON t.conversation_id=p.conversation_id AND t.call_id=p.call_id AND t.through=$4
         WHERE p.call_id=$1 AND p.conversation_id=$2 AND p.task_id=$3 AND NOT EXISTS(SELECT FROM app.tool_calls WHERE id=$1)",
         key,&run.conversation,&run.task,through);
        let Some((body,)) = row else { return Ok(None) };
        let event: SessionEvent = serde_json::from_value(body).map_err(|_| CoreError::Invalid)?;
        let call = event
            .event
            .calls()
            .find(|c| c.call_id == key)
            .cloned()
            .ok_or(CoreError::Conflict)?;
        Ok(Some((event.event_id, call)))
    }

    /// Imported ready calls lack a native outbox key. They have not started,
    /// and are still subject to recheck immediately before sending.
    pub(super) async fn adopt_legacy_calls(&mut self, task: &str) -> Result<()> {
        let items: Vec<(String, String)> = rows!(
            self,
            "SELECT id,target_id FROM app.tool_calls WHERE task_id=$1 AND effect_key IS NULL
         AND status='ready' AND retention_stage=0 ORDER BY legacy_seq FOR UPDATE",
            task
        );
        for (id, target) in items {
            let key = EffectKey::new(TOOLS, &id, &hash(&target), 0)?;
            exec!(
                self,
                "UPDATE app.tool_calls SET effect_key=$2 WHERE id=$1",
                &id,
                key.as_str()
            );
            self.enqueue_tool(&id, key).await?;
        }
        Ok(())
    }
    pub async fn propose(&mut self, run: &Run, intent: &Intent, ports: &Ports) -> Result<Reply> {
        self.lock_workflow().await?;
        self.assert_run(run).await?;
        let task = run.task.as_ref().ok_or(CoreError::Forbidden)?;
        let key = &intent.call.call_id;
        let record:Option<(Value,)>=get!(self,"SELECT to_jsonb(e)-'wid'-'work_tokens'-'metadata' FROM app.runtime_proposal p JOIN app.session_event e USING(wid,conversation_id,event_id)
            WHERE p.call_id=$1 AND p.event_id=$2 AND p.task_id=$3 AND p.provider_id=$4",key,&intent.event,task,&intent.call.provider_id);
        let source: SessionEvent = serde_json::from_value(record.ok_or(CoreError::Conflict)?.0)
            .map_err(|_| CoreError::Invalid)?;
        if !source.event.calls().any(|c| c == &intent.call)
            || intent.arguments.get("action").and_then(Value::as_str) != Some(&intent.action)
        {
            return Err(CoreError::Conflict);
        }
        let saved: Option<(String, String, Option<String>, Value, bool)> = get!(
            self,
            "SELECT arguments_json,status,result_json,media,interrupted FROM app.tool_calls WHERE id=$1 AND task_id=$2 FOR UPDATE",
            key,
            task
        );
        if let Some((args, status, result, media, interrupted)) = saved {
            if canonical(&serde_json::from_str(&args).map_err(|_| CoreError::Invalid)?)
                != canonical(&json!(intent.arguments))
            {
                return Err(CoreError::InputMismatch);
            }
            return decode(key, &status, result, media, interrupted);
        }
        let auth = ports.authorize(self, run, intent).await?;
        let authorized = auth.grants.permits(&intent.action)?;
        let args = Value::Object(intent.arguments.clone());
        let envelope = json!({"version":1,"callId":key,"botId":run.bot,"taskId":task,"capability":intent.action,"targetId":auth.target_id,"arguments":args});
        let digest = hash(&canonical(&envelope));
        let mut status = match auth.gate {
            Gate::Unavailable(_) => "failed",
            Gate::Approval => "awaiting_approval",
            Gate::Execute => "ready",
            Gate::Reject => "rejected",
        };
        if !authorized {
            status = "rejected"
        }
        let invalid = catalog::missing(&intent.action, &intent.arguments)?;
        let local = if let Gate::Unavailable(owner) = auth.gate {
            status = "failed";
            Some(
                json!({"error":format!("{} 暂未接入（{owner}）",intent.action),"code":"tool_unavailable","owner":owner,"action":intent.action}),
            )
        } else if status == "rejected" {
            Some(json!({"error":"该助手无权调用此工具"}))
        } else if invalid.is_some() {
            status = "failed";
            invalid
        } else if status == "ready" && intent.action == "tool.search" {
            status = "succeeded";
            Some(auth.grants.search(&intent.arguments)?)
        } else {
            None
        };
        let effect = EffectKey::new(TOOLS, key, &hash(&auth.target_id), 0)?;
        let mut facts = auth.facts;
        if !facts.is_object() {
            return Err(CoreError::Invalid);
        }
        if facts.get("policyVersion").is_none() {
            facts["policyVersion"] = json!(
                auth.policy_version
                    .parse::<i64>()
                    .map_err(|_| CoreError::Invalid)?
            );
        }
        let result = local.map(|value| value.to_string());
        let result_hash = result.as_deref().map(hash);
        exec!(self,"INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,
            provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,authorization_snapshot_json,
            result_json,result_hash,created_at,effect_key)
            SELECT wid,$1,id,$2,workspace_id,owner_user_id,conversation_id,bot_id,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18
            FROM app.tasks WHERE id=$19",key,&run.id,&run.runtime,&intent.event,&intent.call.provider_id,&intent.action,"1",
            &auth.target_kind,&auth.target_id,canonical(&args),canonical(&envelope),&digest,status,facts.to_string(),&result,&result_hash,now(),effect.as_str(),task);
        self.audit_run(
            "tool.propose",
            "tool_call",
            key,
            json!({"taskId":task,"action":intent.action,"hash":digest}),
        )
        .await?;
        if status == "awaiting_approval" {
            let op = self.operation(key).await?;
            ports.approval(self, &op).await?;
        } else if status == "ready" {
            self.enqueue_tool(key, effect).await?;
        }
        decode(key, status, result, json!([]), false)
    }

    async fn enqueue_tool(&mut self, call: &str, key: EffectKey) -> Result<()> {
        self.enqueue(Effect {
            wid: self.context().wid(),
            key,
            kind: TOOLS.into(),
            payload_ref: call.to_owned(),
            due_ms: now(),
        })
        .await?;
        self.notify_on_commit(TOOLS);
        Ok(())
    }
    pub async fn operation(&mut self, call: &str) -> Result<Operation> {
        let record: Option<(String, String, String, String, String, i64)> = get!(
            self,
            "SELECT task_id,tool_name,arguments_json,argument_hash,target_id,version
           FROM app.tool_calls c WHERE id=$1 AND retention_stage=0
           AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=c.task_id) FOR UPDATE",
            call
        );
        let (task, action, args, hash, target, version) = record.ok_or(CoreError::NotFound)?;
        Ok(Operation {
            task,
            action,
            hash,
            target,
            call_id: call.into(),
            version,
            args: serde_json::from_str(&args).map_err(|_| CoreError::Invalid)?,
        })
    }
    pub async fn decide_tool(
        &mut self,
        call: &str,
        digest: &str,
        version: i64,
        allow: bool,
    ) -> Result<()> {
        self.lock_workflow().await?;
        let row:Option<(String,Option<String>,String)>=get!(self,"UPDATE app.tool_calls c SET status=$4,version=version+1
            WHERE id=$1 AND argument_hash=$2 AND version=$3 AND status='awaiting_approval'
            AND EXISTS(SELECT FROM app.tasks t WHERE t.id=c.task_id AND t.ended_at IS NULL AND t.status IN ('running','awaiting_approval'))
            RETURNING task_id,effect_key,target_id",call,digest,version,if allow{"ready"}else{"rejected"});
        let (task, key, target) = row.ok_or(CoreError::StaleFence)?;
        if allow {
            let effect = if let Some(key) = key {
                EffectKey::from_stored(&key)?
            } else {
                let fresh = EffectKey::new(TOOLS, call, &hash(&target), 0)?;
                exec!(
                    self,
                    "UPDATE app.tool_calls SET effect_key=$2 WHERE id=$1",
                    call,
                    fresh.as_str()
                );
                fresh
            };
            self.enqueue_tool(call, effect).await?
        }
        exec!(
            self,
            "UPDATE app.tasks SET status='queued',version=version+1 WHERE id=$1 AND status='awaiting_approval' AND NOT EXISTS(SELECT FROM app.tool_calls WHERE task_id=$1 AND status='awaiting_approval')",
            task
        );
        self.audit_run("approval.decide", "tool_call", call, json!({"allow":allow}))
            .await?;
        self.notify_on_commit(DISPATCH);
        Ok(())
    }

    /// Caller must commit this transaction before calling dispatch.
    pub async fn begin_effect(
        &mut self,
        attempt: &Attempt,
        ports: &Ports,
    ) -> Result<Option<Operation>> {
        self.lock_workflow().await?;
        let id = &attempt.payload_ref;
        let allowed:bool=val!(self,"SELECT EXISTS(SELECT FROM app.tool_calls c JOIN app.tasks t ON t.id=c.task_id
           JOIN app.run_lease l ON l.task_id=t.id AND l.generation=t.run_generation WHERE c.id=$1 AND c.status='ready'
           AND c.effect_key=$2 AND t.status='running' AND l.owner_epoch=$3 AND l.deadline_ms>$4 FOR UPDATE OF t,c)",id,attempt.key.as_str(),number(self.fence().epoch())?,now());
        if !allowed {
            // A reapproved task may not have its new worker yet.
            exec!(self,"UPDATE app.outbox SET state=CASE WHEN EXISTS(SELECT FROM app.tool_calls c JOIN app.tasks t ON t.id=c.task_id
                 WHERE c.id=$3 AND c.status='ready' AND t.status IN ('queued','running')) THEN 'ready' ELSE 'cancelled' END,
                 due_at=clock_timestamp()+interval '1 second',attempt_id=NULL,claim_epoch=NULL,claim_until=NULL
                 WHERE effect_key=$1 AND attempt_id=$2 AND state='claimed'",attempt.key.as_str(),attempt.attempt_id,id);
            return Ok(None);
        }
        let op = self.operation(id).await?;
        match ports.recheck(self, &op).await {
            Ok(()) => (),
            Err(CoreError::Forbidden | CoreError::Unauthorized | CoreError::NotFound) => {
                if exec!(
                    self,
                    "UPDATE app.outbox SET state='cancelled',claim_until=NULL WHERE effect_key=$1 AND state='claimed' AND attempt_id=$2 AND claim_epoch=$3",
                    attempt.key.as_str(),
                    attempt.attempt_id,
                    number(self.fence().epoch())?
                ) != 1
                {
                    return Err(CoreError::StaleFence);
                }
                // Close any unconsumed approval with its denied call. A consumed
                // approval for a previous read attempt must stay consumed.
                self.cancel_approval(id).await?;
                self.write_result(&ToolResult {
                    call_id: id.clone(),
                    outcome: ToolOutcome::Rejected,
                    result: json!({"error":"权限已变化，操作没有执行"}),
                    media: vec![],
                })
                .await?;
                self.audit_run("tool.denied", "tool_call", id, json!({"stage":"dispatch"}))
                    .await?;
                return Ok(None);
            }
            Err(e) => return Err(e),
        }
        if op.action == "agent.delegate" && self.defer_child(attempt, false).await? {
            return Ok(None);
        }
        self.sending_for(attempt, TOOL_TIMEOUT).await?;
        exec!(
            self,
            "UPDATE app.tool_calls c SET status='executing',delivery_run=l.run_id FROM app.run_lease l WHERE c.id=$1 AND c.status='ready' AND l.task_id=c.task_id",
            id
        );
        self.audit_run(
            "tool.dispatch",
            "tool_call",
            id,
            json!({"attempt":attempt.attempt_id}),
        )
        .await?;
        ports.start_tool(self, &op, &attempt.key).await?;
        // A rollback must undo both the domain mutation and its receipt.
        // Only the external lane may leave this transaction in "sending".
        self.begin_item().await?;
        let local = ports.local(self, &op).await;
        let result = match self.end_item(local).await? {
            Ok(None) => return Ok(Some(op)),
            Ok(Some(result)) => result,
            Err(
                e @ (CoreError::Busy
                | CoreError::Timeout
                | CoreError::StaleFence
                | CoreError::Internal),
            ) => return Err(e),
            Err(e) => {
                let public = e.public();
                ToolResult {
                    call_id: id.clone(),
                    outcome: ToolOutcome::Failed,
                    media: vec![],
                    result: json!({"error":public.message,"code":public.code}),
                }
            }
        };
        if op.action == "agent.delegate"
            && result.outcome == ToolOutcome::Succeeded
            && self.defer_child(attempt, true).await?
        {
            return Ok(None);
        }
        self.record_tool(attempt, &op, &Dispatch::Delivered(result), ports)
            .await?;
        Ok(None)
    }
    // A local delegation is durable but is not a result yet. Poll the same
    // link without keeping a worker transaction open or starting another child.
    async fn defer_child(&mut self, attempt: &Attempt, started: bool) -> Result<bool> {
        if !val!(self,"SELECT EXISTS(SELECT FROM app.a2a_messages a JOIN app.tasks t ON (a.wid,a.child_task_id)=(t.wid,t.id)
           WHERE a.wid=app.current_wid() AND a.call_id=$1 AND a.status IN ('queued','running') AND t.ended_at IS NULL)",&attempt.payload_ref){return Ok(false)}
        if exec!(
            self,
            "UPDATE app.outbox SET state='ready',attempt_id=NULL,claim_epoch=NULL,claim_until=NULL,due_at=clock_timestamp()+interval '1 second' WHERE effect_key=$1 AND attempt_id=$2 AND state=$3",
            attempt.key.as_str(),
            attempt.attempt_id,
            if started { "sending" } else { "claimed" }
        ) != 1
        {
            return Err(CoreError::StaleFence);
        }
        if started {
            exec!(
                self,
                "UPDATE app.tool_calls SET status='ready',delivery_run=NULL WHERE wid=app.current_wid() AND id=$1 AND status='executing'",
                &attempt.payload_ref
            );
        }
        Ok(true)
    }
    /// D04 owns the outer receipt transaction when a device reports back.
    /// Never open a nested PgStore transaction from that path.
    pub async fn settle_tool_effect(
        &mut self,
        attempt: &Attempt,
        op: &Operation,
        dispatch: Dispatch,
        ports: &Ports,
    ) -> Result<()> {
        self.record_tool(attempt, op, &dispatch, ports).await
    }

    pub(super) async fn write_tool_outcome(
        &mut self,
        attempt: &Attempt,
        op: &Operation,
        dispatch: &Dispatch,
        mask: &dyn ToolResultMask<PgWrite>,
    ) -> Result<()> {
        let id = &op.call_id;
        match dispatch {
            Dispatch::Delivered(result) if result.outcome != ToolOutcome::Unknown => {
                let mut result = result.clone();
                if result.call_id != *id {
                    return Err(CoreError::Conflict);
                }
                mask.mask_result(self, id, &mut result).await?;
                if result.call_id != *id || result.outcome == ToolOutcome::Unknown {
                    return Err(CoreError::Conflict);
                }
                self.write_result(&result).await?;
                self.finish(attempt, Outcome::Sent(id)).await?;
            }
            Dispatch::NotExecuted if retryable_read(op) => {
                self.finish(attempt, Outcome::RetryNotExecuted).await?;
                exec!(self,"UPDATE app.tool_calls SET status=CASE WHEN (SELECT state FROM app.outbox WHERE effect_key=$2)='ready'
                  THEN 'ready' ELSE 'cancelled' END,version=version+1 WHERE id=$1",id,attempt.key.as_str());
            }
            Dispatch::NotExecuted => {
                self.finish(attempt, Outcome::Failed).await?;
                exec!(
                    self,
                    "UPDATE app.tool_calls SET status='cancelled',version=version+1 WHERE id=$1",
                    id
                );
            }
            _ => {
                // runtime_unknown_tool also covers expiry by another worker.
                self.finish(attempt, Outcome::Unknown).await?;
            }
        }
        Ok(())
    }
    pub(super) async fn write_result(&mut self, result: &ToolResult) -> Result<()> {
        let content = result.result.to_string();
        self.store_result(
            &result.call_id,
            result.outcome,
            &content,
            &hash(&content),
            json!(result.media),
        )
        .await
    }

    /// The caller has already masked, encoded and hashed the body.
    pub(super) async fn store_result(
        &mut self,
        call: &str,
        outcome: ToolOutcome,
        content: &str,
        digest: &str,
        media: Value,
    ) -> Result<()> {
        let status = match outcome {
            ToolOutcome::Succeeded => "succeeded",
            ToolOutcome::Rejected => "rejected",
            ToolOutcome::Cancelled => "cancelled",
            _ => "failed",
        };
        // Return only delivery metadata. Bind the potentially large text
        // last, and never fetch it back into the write transaction.
        exec!(self,"WITH stored AS (
             UPDATE app.tool_calls SET status=$2,result_json=$7,result_hash=$3,media=$4,version=version+1,interrupted=$5
             WHERE id=$1 RETURNING wid,runtime_session_id,id,workspace_id,owner_user_id,conversation_id,result_hash,retention_stage,task_id)
           INSERT INTO app.runtime_deliveries(wid,runtime_session_id,tool_call_id,workspace_id,owner_user_id,conversation_id,result_hash,status,created_at)
           SELECT wid,runtime_session_id,id,workspace_id,owner_user_id,conversation_id,result_hash,'pending',$6
           FROM stored c WHERE c.retention_stage=0 AND EXISTS(
             SELECT FROM app.tasks t WHERE t.wid=c.wid AND t.id=c.task_id AND t.ended_at IS NULL AND t.status<>'cancelling')
           ON CONFLICT DO NOTHING",call,status,digest,media,outcome == ToolOutcome::Interrupted,now(),content);
        Ok(())
    }

    /// Unknown effects can only transition through evidence-backed reconciliation.
    pub async fn resolve_unknown(
        &mut self,
        op: &Operation,
        proof: &str,
        result: &ToolResult,
        ports: &Ports,
    ) -> Result<()> {
        self.lock_workflow().await?;
        if proof.trim().is_empty()
            || result.call_id != op.call_id
            || !matches!(
                result.outcome,
                ToolOutcome::Succeeded | ToolOutcome::Failed | ToolOutcome::Interrupted
            )
        {
            return Err(CoreError::Invalid);
        }
        let decision = self.start_reconciliation(op, proof).await?;
        let mut masked = result.clone();
        ports.mask_result(self, &op.call_id, &mut masked).await?;
        self.write_result(&masked).await?;
        self.complete_reconciliation(
            op,
            proof,
            &decision,
            masked.outcome == ToolOutcome::Succeeded,
        )
        .await
    }

    pub(super) async fn start_reconciliation(
        &mut self,
        op: &Operation,
        proof: &str,
    ) -> Result<String> {
        let stored: Option<(Option<String>,)> = get!(
            self,
            "SELECT effect_key FROM app.tool_calls WHERE id=$1 AND version=$2 AND argument_hash=$3 AND status='unknown' AND retention_stage=0 FOR UPDATE",
            &op.call_id,
            op.version,
            &op.hash
        );
        let actor = match self.context().principal() {
            Principal::Job(s) | Principal::User(s) | Principal::Device(s) => s.clone(),
            _ => return Err(CoreError::Forbidden),
        };
        let decision = if let Some(raw) = stored.ok_or(CoreError::StaleFence)?.0 {
            let key = EffectKey::from_stored(&raw)?;
            let attempt = self
                .unknown_attempt(&key)
                .await?
                .ok_or(CoreError::UnknownEffect)?;
            self.reconcile(
                &key,
                attempt,
                &actor,
                proof,
                Decision::ConfirmedSent(&op.call_id),
            )
            .await?;
            attempt.to_string()
        } else {
            // Migrated sending rows never had a PG attempt. Preserve the old
            // receipt as evidence and do not manufacture an outbox delivery.
            hash(&json!(["import", op.call_id, op.hash, proof]).to_string())
        };
        Ok(decision)
    }

    pub(super) async fn complete_reconciliation(
        &mut self,
        op: &Operation,
        proof: &str,
        decision: &str,
        succeeded: bool,
    ) -> Result<()> {
        exec!(self,"INSERT INTO app.call_reconciliations(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,decision_key,expected_call_version,source,outcome,evidence_json,created_at)
             SELECT wid,$1,id,workspace_id,owner_user_id,argument_hash,$2,$3,'tool_receipt',$4,$5,$6 FROM app.tool_calls WHERE id=$7",
             id(),decision,op.version,if succeeded{"confirmed_succeeded"}else{"confirmed_failed"},json!({"ref":proof}).to_string(),now(),&op.call_id);
        self.wake_reviewed_task(&op.task).await
    }

    pub(super) async fn wake_reviewed_task(&mut self, task: &str) -> Result<()> {
        exec!(
            self,
            "UPDATE app.tasks SET status=CASE WHEN EXISTS(
              SELECT FROM app.tool_calls WHERE task_id=$1 AND status='awaiting_approval')
              THEN 'awaiting_approval' ELSE 'queued' END,version=version+1,result_summary=NULL
              WHERE id=$1 AND status='needs_reconciliation' AND ended_at IS NULL AND NOT EXISTS(
              SELECT FROM app.tool_calls WHERE task_id=$1 AND status IN ('unknown','executing'))",
            task
        );
        self.notify_on_commit(DISPATCH);
        Ok(())
    }

    pub async fn prune_calls(&mut self, ports: &Ports, at: i64) -> Result<BatchProgress> {
        self.lock_workflow().await?;
        if self.batch_full() {
            return Ok(BatchProgress::new(true));
        }
        let due:Vec<Expiring>=rows!(self,"SELECT c.id,c.task_id,c.runtime_session_id,c.assistant_entry_id,c.provider_tool_call_id,
             c.tool_name,c.status,t.ended_at,c.retention_stage FROM app.tool_calls c JOIN app.tasks t ON t.id=c.task_id
             WHERE c.retention_stage<2 AND c.created_at<=$1 AND t.ended_at<=CASE WHEN c.retention_stage=0 THEN $1 ELSE $2 END
             AND c.status IN ('succeeded','failed','rejected','cancelled') AND NOT EXISTS(SELECT FROM app.pending_tool p WHERE p.call_id=c.id)
             AND NOT EXISTS(SELECT FROM app.runtime_deliveries d WHERE d.tool_call_id=c.id AND d.status='pending')
             AND NOT EXISTS(SELECT FROM app.runtime_batch_retry b WHERE b.kind='prune' AND b.item=c.id AND b.next_ms>$3)
             ORDER BY c.created_at,c.legacy_seq LIMIT 64 FOR UPDATE OF c SKIP LOCKED",at-7*DAY,at-30*DAY,at);
        let mut batch = BatchProgress::new(due.len() == 64);
        for item in due {
            if self.batch_full() {
                batch.more = true;
                break;
            }
            self.begin_item().await?;
            let result = self.prune_item(ports, at, &item).await;
            batch.record(
                self.finish_runtime_item("prune", &item.0, at, result)
                    .await?,
            );
        }
        Ok(batch)
    }

    async fn prune_item(&mut self, ports: &Ports, at: i64, item: &Expiring) -> Result<bool> {
        let (call, task, runtime, entry, provider, tool, status, ended, stage) = item;
        let Retention::Eligible {
            settled_ms,
            receipt_key,
        } = ports.retention(self, call).await?
        else {
            return Ok(false);
        };
        let since = at - (*ended).max(settled_ms);
        // A late receipt can postpone retirement even after the task is
        // 30 days old. Back off instead of reclaiming the same first page.
        if since < 7 * DAY || (*stage == 1 && since < 30 * DAY) {
            return Ok(false);
        }
        let retire = since >= 30 * DAY;
        if retire {
            let mut keys = vec![hash(
                &json!(["proposal", runtime, entry, provider]).to_string(),
            )];
            if let Some(key) = receipt_key {
                keys.push(key);
            }
            if status == "succeeded" && !READ_ONLY.contains(&tool.as_str()) {
                keys.push(hash(&json!(["effect", task]).to_string()))
            }
            exec!(
                self,
                "INSERT INTO app.retired_call_keys SELECT app.current_wid(),unnest($1::text[]) ON CONFLICT DO NOTHING",
                keys
            );
        }
        exec!(self,"UPDATE app.tool_calls SET arguments_json='{}',canonical_envelope='{}',authorization_snapshot_json=NULL,
               result_json=$2,result_artifact_id=NULL,media='[]',retention_stage=$3 WHERE id=$1",call,json!({"error":"调用详情已过期"}).to_string(),if retire{2_i64}else{1_i64});
        Ok(true)
    }
}
