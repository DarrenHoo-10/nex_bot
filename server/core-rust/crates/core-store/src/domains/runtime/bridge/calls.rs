use super::*;

impl<A: ToolPolicy> approvals::Runtime<PgWrite> for Bridge<A> {
    fn lock_call<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        call: &'a str,
        remember: bool,
    ) -> Pending<'a, approvals::Call> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            let op = tx.operation(call).await?;
            let (bot,live,device):(String,bool,bool)=get!(tx,"SELECT c.bot_id,t.ended_at IS NULL AND t.status IN ('running','awaiting_approval')
               AND c.status='awaiting_approval', c.target_kind='device' FROM app.tool_calls c JOIN app.tasks t ON t.id=c.task_id
               WHERE c.id=$1 FOR UPDATE OF t",call).ok_or(CoreError::NotFound)?;
            let locked = self.adjacent.policy(tx, &op, remember).await?;
            Ok(approvals::Call {
                bot,
                live,
                device,
                tool: op.action,
                args: Value::Object(op.args),
                argument_hash: op.hash,
                policy: locked.bot_version,
                resource: locked.resource_version,
                local_snapshot: locked.local_snapshot,
                local_active: locked.local_active,
                mismatch: locked.mismatch,
                remember_disabled: locked.remember_disabled,
            })
        })
    }
    fn apply<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        call: &'a str,
        d: &'a approvals::Decision<'a>,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            let op = tx.operation(call).await?;
            tx.decide_tool(call, d.hash, op.version, d.allow).await?;
            if d.discuss && !d.allow {
                let result = json!({"error":"用户希望先讨论，操作没有执行"}).to_string();
                exec!(
                    tx,
                    "UPDATE app.tool_calls SET result_json=$2,result_hash=$3 WHERE id=$1 AND status='rejected'",
                    call,
                    &result,
                    hash(&result)
                );
            }
            Ok(())
        })
    }
    fn expired<'a>(&'a self, tx: &'a mut PgWrite, call: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            let row: Option<(String, i64)> = get!(
                tx,
                "SELECT argument_hash,version FROM app.tool_calls WHERE id=$1 AND status='awaiting_approval' FOR UPDATE",
                call
            );
            if let Some((digest, ver)) = row {
                tx.decide_tool(call, &digest, ver, false).await?
            }
            Ok(())
        })
    }
    fn audit<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        action: &'static str,
        id: &'a str,
        details: Value,
    ) -> Pending<'a, ()> {
        Box::pin(tx.audit_run(action, "approval", id, details))
    }
}

async fn device_attempt(tx: &mut PgWrite, id: &str) -> Result<Attempt> {
    let row:Option<(String,Uuid)>=get!(tx,"SELECT o.effect_key,o.attempt_id FROM app.tool_calls c JOIN app.outbox o ON o.effect_key=c.effect_key
        WHERE c.id=$1 AND c.status='executing' AND c.target_kind='device' AND o.state='sending' AND o.kind=$2 AND o.payload_ref=c.id
        AND o.claim_epoch=$3 FOR UPDATE OF o,c",id,TOOLS,number(tx.fence().epoch())?);
    let (key, attempt_id) = row.ok_or(CoreError::StaleFence)?;
    Ok(Attempt {
        key: EffectKey::from_stored(&key)?,
        attempt_id,
        kind: TOOLS.into(),
        payload_ref: id.to_owned(),
    })
}
impl<A: ToolPolicy> devices::Runtime<PgWrite> for Bridge<A> {
    fn task_label<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str) -> Pending<'a, String> {
        Box::pin(async move {
            let row: Option<(String,)> = get!(
                tx,
                "SELECT objective FROM app.tasks t WHERE id=$1 AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=t.id)",
                id
            );
            Ok(core_domain::domains::conversations::prefix(
                &row.ok_or(CoreError::NotFound)?.0,
                80,
            ))
        })
    }
    fn prepare<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str) -> Pending<'a, devices::Operation> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            let op = tx.operation(id).await?;
            device_attempt(tx, id).await?;
            let row:Option<(String,String,String)>=get!(tx,"SELECT t.bot_id,t.conversation_id,c.canonical_envelope FROM app.tool_calls c
             JOIN app.tasks t ON t.id=c.task_id JOIN app.run_lease l ON l.task_id=t.id AND l.generation=t.run_generation
             WHERE c.id=$1 AND c.delivery_run=l.run_id AND t.status='running' AND l.owner_epoch=$2 AND l.deadline_ms>$3 FOR UPDATE OF t",
             id,number(tx.fence().epoch())?,now());
            let (bot, conversation, envelope) = row.ok_or(CoreError::StaleFence)?;
            self.ports.recheck(tx, &op).await?;
            let policy = self.adjacent.policy(tx, &op, false).await?;
            let version = policy
                .local_active
                .filter(|v| Some(*v) == policy.local_snapshot)
                .ok_or(CoreError::Forbidden)?;
            let secret = self.adjacent.secret(tx, &op).await?;
            Ok(devices::Operation {
                id: id.into(),
                device: op.target,
                task: op.task,
                bot,
                conversation,
                tool: op.action,
                envelope,
                digest: op.hash,
                policy: version,
                args: Value::Object(op.args),
                phone_allowed: policy.phone_allowed,
                running: true,
                secret,
            })
        })
    }
    fn masked<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str, result: Value) -> Pending<'a, Value> {
        Box::pin(async move {
            let mut value = ToolResult {
                call_id: id.into(),
                outcome: ToolOutcome::Succeeded,
                result,
                media: vec![],
            };
            self.ports.mask_result(tx, id, &mut value).await?;
            Ok(value.result)
        })
    }
    fn settle<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        proof: &'a devices::ReceiptProof<'a>,
        masked: &'a Value,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            let op = tx.operation(proof.id).await?;
            if op.target != proof.device || op.hash != proof.digest || proof.wire_hash.is_empty() {
                return Err(CoreError::Forbidden);
            }
            let result = ToolResult {
                call_id: proof.id.into(),
                outcome: if proof.failed {
                    ToolOutcome::Failed
                } else {
                    ToolOutcome::Succeeded
                },
                result: masked.clone(),
                media: vec![],
            };
            let unknown: bool = val!(
                tx,
                "SELECT status='unknown' FROM app.tool_calls WHERE id=$1",
                proof.id
            );
            if unknown {
                tx.resolve_unknown(&op, proof.wire_hash, &result, &*self.ports)
                    .await?;
            } else {
                let attempt = device_attempt(tx, proof.id).await?;
                tx.settle_tool_effect(&attempt, &op, Dispatch::Delivered(result), &*self.ports)
                    .await?;
            }
            let equal: bool = val!(
                tx,
                "SELECT result_json=$2 FROM app.tool_calls WHERE id=$1",
                proof.id,
                masked.to_string()
            );
            Ok(equal)
        })
    }
    fn reviewed<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        review: &'a devices::ReceiptReview,
        decision: devices::Resolution,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            use crate::postgres::Decision;
            use devices::Resolution;
            tx.lock_workflow().await?;
            let owner = core_domain::domains::conversations::user(tx.context())?.to_owned();
            let session = core_domain::domains::sync_push::session(tx.context())?.to_owned();
            let (outcome, message, resolution) = if decision == Resolution::NotExecuted {
                (
                    "confirmed_not_executed",
                    "已核对，操作未执行",
                    Some(Decision::ConfirmedNotExecuted { retry: false }),
                )
            } else if decision == Resolution::Stopped {
                (
                    "confirmed_stopped",
                    "已核对，操作已停止，不得重做",
                    Some(Decision::ConfirmedSent("confirmed-stopped")),
                )
            } else {
                // ClosedUnknown retains the original uncertain outbox evidence.
                ("inconclusive", "结果不明，已关闭，不得重做", None)
            };
            // D04 has already checked the exact receipt, its cut and owner by CAS.
            // Bind the D08 decision to the same evidence, including a missing hash.
            let evidence = hash(
                &json!([
                    review.device,
                    review.call,
                    review.argument_hash,
                    review.source_cut,
                    review.source_epoch,
                    review.wire_hash
                ])
                .to_string(),
            );
            let row: Option<(String, String, i64, Option<String>)> = get!(
                tx,
                "SELECT task_id,status,version,effect_key FROM app.tool_calls
                 WHERE id=$1 AND owner_user_id=$2 AND target_kind='device'
                 AND target_id=$3 AND argument_hash=$4 FOR UPDATE",
                &review.call,
                &owner,
                &review.device,
                &review.argument_hash
            );
            let (task, status, version, key) = row.ok_or(CoreError::Forbidden)?;
            if status != "unknown" {
                let duplicate:bool=val!(tx,"SELECT EXISTS(SELECT FROM app.call_reconciliations
                    WHERE tool_call_id=$1 AND decision_key=$2 AND outcome=$3 AND source='owner_attestation')",
                    &review.call,&evidence,outcome);
                return if duplicate {
                    Ok(())
                } else {
                    Err(CoreError::Conflict)
                };
            }
            if let (Some(raw), Some(resolution)) = (key, resolution) {
                let key = EffectKey::from_stored(&raw)?;
                if let Some(attempt) = tx.unknown_attempt(&key).await? {
                    tx.reconcile(&key, attempt, &owner, &evidence, resolution)
                        .await?;
                }
            }
            if decision != Resolution::NotExecuted {
                // A cancelled tool alone would allow retry_topic to replay the effect.
                exec!(
                    tx,
                    "INSERT INTO app.retired_call_keys(wid,digest) VALUES(app.current_wid(),$1)
                     ON CONFLICT DO NOTHING",
                    hash(&json!(["effect", task]).to_string())
                );
            }
            tx.write_result(&ToolResult {
                call_id: review.call.clone(),
                outcome: ToolOutcome::Cancelled,
                result: json!({"error":message}),
                media: vec![],
            })
            .await?;
            exec!(tx,"INSERT INTO app.call_reconciliations(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,
                decision_key,expected_call_version,source,outcome,evidence_json,reviewed_by_session_id,created_at)
                SELECT wid,$1,id,workspace_id,owner_user_id,argument_hash,$2,$3,'owner_attestation',$4,$5,$6,$7
                FROM app.tool_calls WHERE id=$8",id(),&evidence,version,outcome,
                json!({"digest":evidence}).to_string(),session,now(),&review.call);
            tx.audit_run(
                if outcome == "inconclusive" {
                    "tool.closed_unknown"
                } else {
                    "tool.reviewed"
                },
                "tool_call",
                &review.call,
                json!({"decision":outcome,"digest":evidence}),
            )
            .await?;
            tx.wake_reviewed_task(&task).await
        })
    }
    fn unknown<'a>(&'a self, tx: &'a mut PgWrite, ids: &'a [String]) -> Pending<'a, ()> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            for id in ids {
                let live: bool = val!(
                    tx,
                    "SELECT EXISTS(SELECT FROM app.tool_calls WHERE id=$1 AND status='executing' AND target_kind='device')",
                    id
                );
                if live {
                    let op = tx.operation(id).await?;
                    let attempt = device_attempt(tx, id).await?;
                    tx.settle_tool_effect(&attempt, &op, Dispatch::Unknown, &*self.ports)
                        .await?;
                }
            }
            Ok(())
        })
    }
    fn retired<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        proof: &'a devices::ReceiptProof<'a>,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            let digest = hash(
                &json!([
                    "receipt",
                    proof.device,
                    proof.id,
                    proof.digest,
                    proof.wire_hash
                ])
                .to_string(),
            );
            Ok(val!(
                tx,
                "SELECT EXISTS(SELECT FROM app.retired_call_keys WHERE digest=$1)",
                digest
            ))
        })
    }
}
