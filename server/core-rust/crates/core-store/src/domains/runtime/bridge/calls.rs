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
        devices::Runtime::task_label(&DeviceRecovery, tx, id)
    }
    fn prepare<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str) -> Pending<'a, devices::Operation> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            let epoch = number(tx.fence().epoch())?;
            self.device_operation(tx, id, Some(epoch)).await
        })
    }
    fn settle<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        proof: &'a devices::ReceiptProof<'a>,
        masked: devices::MaskedResult<'a>,
    ) -> Pending<'a, devices::Settled> {
        devices::Runtime::settle(&DeviceRecovery, tx, proof, masked)
    }
    fn reviewed<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        review: &'a devices::ReceiptReview,
        decision: devices::Resolution,
    ) -> Pending<'a, ()> {
        devices::Runtime::reviewed(&DeviceRecovery, tx, review, decision)
    }
    fn unknown<'a>(&'a self, tx: &'a mut PgWrite, ids: &'a [String]) -> Pending<'a, ()> {
        devices::Runtime::unknown(&DeviceRecovery, tx, ids)
    }
    fn retired<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        proof: &'a devices::ReceiptProof<'a>,
    ) -> Pending<'a, bool> {
        devices::Runtime::retired(&DeviceRecovery, tx, proof)
    }
}

/// Replay and settle only previously recorded dispatches. This port cannot
/// authorize new commands or manufacture missing original dispatch proofs.
pub struct DeviceRecovery;

// An interrupted call has no body. Actual receipts go through D04 masks and
// settlement::settle. Never let this path store an unmasked response.
impl ToolResultMask<PgWrite> for DeviceRecovery {
    fn mask_result<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a mut ToolResult,
    ) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
}
impl devices::Runtime<PgWrite> for DeviceRecovery {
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
    fn prepare<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, devices::Operation> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn settle<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        proof: &'a devices::ReceiptProof<'a>,
        masked: devices::MaskedResult<'a>,
    ) -> Pending<'a, devices::Settled> {
        Box::pin(super::settlement::settle(tx, proof, masked))
    }
    fn reviewed<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        review: &'a devices::ReceiptReview,
        decision: devices::Resolution,
    ) -> Pending<'a, ()> {
        Box::pin(super::review::apply(tx, review, decision))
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
                    tx.record_tool(&attempt, &op, &Dispatch::Unknown, self)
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
