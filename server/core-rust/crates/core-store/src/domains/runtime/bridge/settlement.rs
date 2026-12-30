//! D04 verifies the connection, wire proof and mask revision under the
//! same transaction. D08 receives the final JSON and its digest by reference.
use super::super::effects::ResultFence;
use super::*;
use devices::{MaskedResult, ReceiptProof, Settled};
use registration::ReceiptSource;

pub(super) async fn settle(
    tx: &mut PgWrite,
    proof: &ReceiptProof<'_>,
    masked: MaskedResult<'_>,
) -> Result<Settled> {
    let result = settle_once(tx, proof, masked).await;
    if !matches!(result, Err(CoreError::StaleFence)) {
        return result;
    }
    // The tool CAS, run lease and outbox attempt use the same error as a
    // fenced workspace. Only a live writer may retry a lost business race.
    // A server-side fence error already aborted the transaction, in which
    // case validation also fails and the original error must escape.
    let fence = tx.fence().clone();
    if sqlx::query("SELECT control.validate($1,$2,$3,$4)")
        .bind(fence.cut_id())
        .bind(number(fence.cut_epoch())?)
        .bind(fence.owner_boot())
        .bind(number(fence.epoch())?)
        .execute(tx.connection())
        .await
        .is_err()
    {
        return Err(CoreError::StaleFence);
    }
    // DeviceReceipt retries the entire write with the same prepared proof.
    // Re-read unknown/terminal state there, never after a partial outbox
    // transition in this transaction.
    Err(CoreError::Busy)
}

async fn settle_once(
    tx: &mut PgWrite,
    proof: &ReceiptProof<'_>,
    masked: MaskedResult<'_>,
) -> Result<Settled> {
    if proof.id.is_empty()
        || proof.device.is_empty()
        || proof.digest.is_empty()
        || proof.wire_hash.trim().is_empty()
        || masked.json.is_empty()
        || masked.digest.is_empty()
    {
        return Err(CoreError::Invalid);
    }
    let owner = match tx.context().principal() {
        Principal::User(user) if tx.context().session().is_some() => Some(user.clone()),
        Principal::Device(device) if device == proof.device => None,
        _ => return Err(CoreError::NotFound),
    };
    // A late device result may close its own dispatch, but it cannot
    // overwrite a terminal tool or bring a forgotten task back to life.
    let row: Option<(String, i64, bool, bool)> = get!(
        tx,
        "SELECT c.status,c.version,c.retention_stage<>0 OR EXISTS(
              SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=c.wid AND f.task_id=c.task_id),
            d.id IS NOT NULL AND p.id IS NOT NULL AND d.received_at IS NULL
              AND d.status IN ('delivered','running','unknown') AND p.tool=c.tool_name
         FROM app.tool_calls c
         LEFT JOIN app.device_calls d ON (d.wid,d.id)=(c.wid,c.id)
         LEFT JOIN app.device_dispatch p ON (p.wid,p.id)=(c.wid,c.id)
         WHERE c.wid=app.current_wid() AND c.id=$1 AND c.target_kind='device'
           AND c.target_id=$2 AND c.argument_hash=$3
           AND ($4::text IS NULL OR c.owner_user_id=$4)
           AND control.allowed(app.current_wid(),ARRAY['runtime'])
           AND (d.id IS NULL OR (d.workspace_id,d.owner_user_id,d.bot_id,d.device_id)
               IS NOT DISTINCT FROM (c.workspace_id,c.owner_user_id,c.bot_id,c.target_id))
           AND (p.id IS NULL OR (p.task_id,p.conversation_id,p.device_id,p.argument_hash)
               IS NOT DISTINCT FROM (c.task_id,c.conversation_id,c.target_id,c.argument_hash))",
        proof.id,
        proof.device,
        proof.digest,
        owner.as_deref()
    );
    // Every device call has a tool parent (cross_device_calls_id).
    // A missing or inaccessible parent cannot authorize settlement.
    let (status, version, erased, dispatched) = row.ok_or(CoreError::NotFound)?;
    if erased
        || matches!(
            status.as_str(),
            "cancelled" | "rejected" | "succeeded" | "failed"
        )
    {
        // Only an authenticated device may supply late evidence. D08
        // keeps ownership of the result (including an absent/scrubbed
        // body). D04 records its wire proof and closes its own outbox.
        return if dispatched && owner.is_none() {
            Ok(Settled::InTool)
        } else {
            Err(CoreError::NotFound)
        };
    }
    let outcome = if proof.failed {
        ToolOutcome::Failed
    } else {
        ToolOutcome::Succeeded
    };
    match status.as_str() {
        "unknown" => {
            let op = tx.operation(proof.id).await?;
            let decision = match tx.start_reconciliation(&op, proof.wire_hash).await {
                // Another resolver may already have claimed this unknown attempt.
                Err(CoreError::Conflict | CoreError::UnknownEffect) => return Err(CoreError::Busy),
                result => result?,
            };
            tx.store_result(
                ResultFence::Reconcile(version),
                proof.id,
                outcome,
                masked.json,
                masked.digest,
                json!([]),
            )
            .await?;
            tx.complete_reconciliation(&op, proof.wire_hash, &decision, !proof.failed)
                .await?;
        }
        "executing" => {
            // The proof identifies the observed version. Read its original attempt
            // and live generation together, without loading the arguments or
            // reconstructing a worker observation from the device result.
            let (key,attempt_id,run,through):(String,Uuid,String,i64)=get!(tx,
                "SELECT o.effect_key,o.attempt_id,l.run_id,l.through FROM app.tool_calls c
                 JOIN app.outbox o ON o.wid=c.wid AND o.effect_key=c.effect_key AND o.payload_ref=c.id
                 JOIN app.tasks t ON t.wid=c.wid AND t.id=c.task_id AND t.status='running' AND t.ended_at IS NULL
                 JOIN app.run_lease l ON l.wid=c.wid AND l.task_id=t.id AND l.generation=t.run_generation
                   AND l.conversation_id=c.conversation_id AND l.runtime_id=c.runtime_session_id AND l.run_id=c.delivery_run
                 WHERE c.wid=app.current_wid() AND c.id=$1 AND o.kind=$2 AND o.state='sending'
                   AND o.claim_epoch=$3 AND l.owner_epoch=o.claim_epoch
                 AND c.status='executing' AND c.version=$4",proof.id,TOOLS,number(tx.fence().epoch())?,version).ok_or(CoreError::StaleFence)?;
            let attempt = Attempt {
                key: EffectKey::from_stored(&key)?,
                attempt_id,
                kind: TOOLS.into(),
                payload_ref: proof.id.into(),
            };
            tx.store_result(
                ResultFence::Executing(&run, version),
                proof.id,
                outcome,
                masked.json,
                masked.digest,
                json!([]),
            )
            .await?;
            tx.finish(&attempt, Outcome::Sent(proof.id)).await?;
            tx.save_tool_receipt(
                &attempt,
                &run,
                through,
                masked.digest,
                ReceiptSource::Device,
            )
            .await?;
        }
        _ => return Err(CoreError::Conflict),
    }
    Ok(Settled::InTool)
}
