use super::*;

// Only classify errors from the pre-I/O policy hooks. In particular a
// database conflict, an expired fence or an inconclusive effect is not proof
// of invalid input. Internal and UnknownEffect also map to HTTP 400.
pub(super) fn permanent_rejection(error: &CoreError) -> Option<&'static str> {
    match error {
        CoreError::Forbidden | CoreError::Unauthorized | CoreError::NotFound => Some("denied"),
        CoreError::Invalid
        | CoreError::MalformedBody
        | CoreError::TooLarge
        | CoreError::InputMismatch => Some("invalid_input"),
        CoreError::Legacy {
            status: 400 | 401 | 403 | 404 | 413 | 422,
            ..
        }
        | CoreError::Vault {
            status: 400 | 401 | 403 | 404 | 413 | 422,
            ..
        } => Some("invalid_material"),
        _ => None,
    }
}

impl PgWrite {
    /// Batch-local scheduling only. Each attempt still needs its own write
    /// transaction and full claim, lease and authorization checks.
    pub async fn claim_tool_batches(&mut self, limit: u16) -> Result<Vec<Vec<Attempt>>> {
        let attempts = self.claim_due(TOOLS, limit).await?;
        if attempts.len() < 2 {
            return Ok(attempts.into_iter().map(|a| vec![a]).collect());
        }
        let keys: Vec<_> = attempts.iter().map(|a| a.key.as_str()).collect();
        let calls: Vec<(String, String)> = rows!(
            self,
            "SELECT effect_key,task_id FROM app.tool_calls WHERE wid=app.current_wid() AND effect_key=ANY($1)",
            &keys
        );
        let mut tasks: HashMap<_, _> = calls.into_iter().collect();
        let mut batches: HashMap<_, Vec<Attempt>> = HashMap::new();
        for attempt in attempts {
            // Orphans must also pass through the normal cancellation path.
            let task = tasks.remove(attempt.key.as_str());
            batches.entry(task).or_default().push(attempt);
        }
        Ok(batches.into_values().collect())
    }

    // guard_effect requires BOTH identity fields to survive claimed ->
    // cancelled. Only returning to ready releases the identity.
    pub(super) async fn release_tool_claim(
        &mut self,
        attempt: &Attempt,
        retry_seconds: Option<i32>,
    ) -> Result<()> {
        if exec!(self,
            "UPDATE app.outbox SET state=CASE WHEN $6::integer IS NOT NULL THEN 'ready' ELSE 'cancelled' END,
               claim_until=NULL,attempt_id=CASE WHEN $6 IS NULL THEN attempt_id END,
               claim_epoch=CASE WHEN $6 IS NULL THEN claim_epoch END,
               due_at=CASE WHEN $6 IS NOT NULL THEN clock_timestamp()+$6*interval '1 second' ELSE due_at END
             WHERE wid=app.current_wid() AND effect_key=$1 AND kind=$2 AND payload_ref=$3
               AND state='claimed' AND attempt_id=$4 AND claim_epoch=$5 AND claim_until>clock_timestamp()",
            attempt.key.as_str(),TOOLS,&attempt.payload_ref,attempt.attempt_id,number(self.fence().epoch())?,retry_seconds) != 1 {
            return Err(CoreError::StaleFence);
        }
        Ok(())
    }

    pub(super) async fn inactive_tool(&mut self, attempt: &Attempt) -> Result<()> {
        let id = &attempt.payload_ref;
        // A missing lease is normal during reapproval, pause, reconciliation
        // and worker replacement. Never treat a privacy hold as permission.
        let state: Option<(String, i64)> = get!(
            self,
            "SELECT CASE
                WHEN c.status<>'ready' THEN 'not_ready'
                WHEN c.retention_stage<>0 OR EXISTS(SELECT FROM app.memory_forgotten_tasks f
                  WHERE (f.wid,f.task_id)=(c.wid,c.task_id)) THEN 'retired'
                WHEN t.id IS NULL THEN 'missing_task'
                WHEN t.ended_at IS NOT NULL OR t.status='cancelling' THEN 'task_closed'
                WHEN t.status IN ('paused','needs_reconciliation','awaiting_approval')
                  OR EXISTS(SELECT FROM app.memory_pending_targets p WHERE p.wid=c.wid
                    AND p.kind='tasks' AND p.target_id=c.task_id) THEN 'parked'
                ELSE 'wait' END,c.version
             FROM app.tool_calls c LEFT JOIN app.tasks t
               ON (t.wid,t.id,t.conversation_id,t.bot_id,t.workspace_id,t.owner_user_id)
                =(c.wid,c.task_id,c.conversation_id,c.bot_id,c.workspace_id,c.owner_user_id)
             WHERE c.wid=app.current_wid() AND c.id=$1 AND c.effect_key=$2",
            id,
            attempt.key.as_str()
        );
        let reason = state.as_ref().map_or("unmatched_call", |(r, _)| r.as_str());
        match reason {
            "wait" => return self.release_tool_claim(attempt, Some(1)).await,
            "parked" => return self.release_tool_claim(attempt, Some(5)).await,
            _ => (),
        }
        if let Some((_, version)) = &state
            && reason != "not_ready"
        {
            // Same order as stop/steer: approval -> call -> outbox. The
            // runtime_stop_effect trigger closes the claim on cancellation.
            // Check its live identity before, and the retained identity after,
            // in case recovery replaced it while the UPDATE waited.
            self.cancel_approval(id).await?;
            let epoch = number(self.fence().epoch())?;
            if exec!(self,
                "UPDATE app.tool_calls SET status='cancelled',version=version+1
                 WHERE wid=app.current_wid() AND id=$1 AND effect_key=$2 AND status='ready' AND version=$3
                   AND EXISTS(SELECT FROM app.outbox WHERE wid=app.current_wid() AND payload_ref=$1
                     AND effect_key=$2 AND kind=$4 AND state='claimed' AND attempt_id=$5
                     AND claim_epoch=$6 AND claim_until>clock_timestamp())",
                id,attempt.key.as_str(),version,TOOLS,attempt.attempt_id,epoch) != 1 {
                return Err(CoreError::StaleFence);
            }
            let closed: bool = val!(self,
                "SELECT EXISTS(SELECT FROM app.outbox WHERE wid=app.current_wid() AND payload_ref=$1
                   AND effect_key=$2 AND kind=$3 AND state='cancelled' AND attempt_id=$4
                   AND claim_epoch=$5 AND claim_until IS NULL)",
                id,attempt.key.as_str(),TOOLS,attempt.attempt_id,epoch);
            if !closed {
                return Err(CoreError::StaleFence);
            }
            // As in finalize_stop, don't carry an ended task's pending
            // request into the next turn on the same conversation.
            exec!(self,
                "DELETE FROM app.pending_tool p USING app.tool_calls c,app.tasks t
                 WHERE c.wid=app.current_wid() AND c.id=$1 AND c.effect_key=$2
                   AND (p.wid,p.conversation_id,p.call_id)=(c.wid,c.conversation_id,c.id)
                   AND (t.wid,t.id,t.conversation_id)=(c.wid,c.task_id,c.conversation_id) AND t.ended_at IS NOT NULL",
                id,attempt.key.as_str());
        } else {
            // No ready call to transition. Preserve any existing result.
            self.release_tool_claim(attempt, None).await?;
        }
        self.audit_run(
            "tool.cancelled",
            "tool_attempt",
            &attempt.attempt_id.to_string(),
            json!({"stage":"claim","reason":reason}),
        )
        .await
    }

    pub(super) async fn reject_unsent_tool(
        &mut self,
        attempt: &Attempt,
        run: &str,
        version: i64,
        stage: &'static str,
        reason: &'static str,
    ) -> Result<()> {
        let id = &attempt.payload_ref;
        self.cancel_approval(id).await?;
        let denied = reason == "denied";
        let (outcome, message) = if denied {
            (ToolOutcome::Rejected, "权限已变化，操作没有执行")
        } else {
            (ToolOutcome::Failed, "工具参数或授权材料无效，未执行操作")
        };
        self.write_result(
            ResultFence::Denied(run, version),
            &ToolResult {
                call_id: id.clone(),
                outcome,
                result: json!({"error":message}),
                media: vec![],
            },
        )
        .await?;
        // Rejected/failed calls don't run runtime_stop_effect. Lose the
        // entire transaction, including the delivery, on a stale claim.
        self.release_tool_claim(attempt, None).await?;
        self.audit_run(
            if denied { "tool.denied" } else { "tool.failed" },
            "tool_call",
            id,
            json!({"stage":stage,"reason":reason,"attempt":attempt.attempt_id}),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infrastructure_and_inconclusive_failures_are_not_policy_rejections() {
        for error in [
            CoreError::Internal,
            CoreError::Busy,
            CoreError::Timeout,
            CoreError::StaleFence,
            CoreError::UnknownEffect,
            CoreError::MissingService,
            CoreError::RateLimited,
            CoreError::Conflict,
        ] {
            assert_eq!(permanent_rejection(&error), None);
        }
    }
}
