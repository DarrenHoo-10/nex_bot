//! D04 authenticates the decision and updates its review row first. A job
//! identity alone never authorizes D08 to close a device tool.
use super::*;
use crate::postgres::Decision;
use core_domain::domains::conversations;
use devices::{ReceiptReview, Resolution};

fn label(decision: Resolution) -> &'static str {
    match decision {
        Resolution::NotExecuted => "confirmed_not_executed",
        Resolution::Stopped => "confirmed_stopped",
        Resolution::ClosedUnknown => "closed_unknown",
    }
}

struct Attestation {
    owner: String,
    session: Option<String>,
    reviewer: String,
    evidence: String,
    recorded_at: i64,
    current: bool,
}

pub(super) async fn apply(
    tx: &mut PgWrite,
    review: &ReceiptReview,
    verdict: Resolution,
) -> Result<()> {
    let (owner, session, reviewer) = match tx.context().principal() {
        Principal::User(owner) => {
            let session = core_domain::domains::sync_push::session(tx.context())?;
            (Some(owner.clone()), Some(session.to_owned()), hash(session))
        }
        Principal::Job(name) => (None, None, hash(&format!("device-admin:{name}"))),
        _ => return Err(CoreError::Forbidden),
    };
    // A matching D04 decision must already exist, including for ClosedUnknown.
    let row: Option<(String, String, i64, bool)> = get!(
        tx,
        "SELECT d.owner_user_id,r.evidence_hash,r.recorded_at,r.xmin=pg_current_xact_id()::xid
         FROM app.device_receipt_reviews r JOIN app.device_calls d
           ON d.wid=r.wid AND d.id=r.call_id AND d.device_id=r.device_id
         JOIN app.tool_calls t ON t.wid=d.wid AND t.id=d.id AND t.bot_id=d.bot_id
           AND t.workspace_id=d.workspace_id AND t.owner_user_id=d.owner_user_id
         WHERE r.call_id=$1 AND r.device_id=$2 AND r.argument_hash=$3 AND r.source_cut=$4
           AND r.source_epoch=$5 AND r.wire_hash IS NOT DISTINCT FROM $6
           AND r.decision=$7 AND r.reviewer_hash=$8 AND r.resolved_at IS NOT NULL
           AND length(r.evidence_hash)=64 AND ($9::text IS NULL OR d.owner_user_id=$9)",
        &review.call,
        &review.device,
        &review.argument_hash,
        review.source_cut,
        review.source_epoch,
        &review.wire_hash,
        label(verdict),
        &reviewer,
        owner
    );
    let (owner, evidence, recorded_at, current) = row.ok_or(CoreError::Forbidden)?;
    finish(
        tx,
        review,
        verdict,
        Attestation {
            owner,
            session,
            reviewer,
            evidence,
            recorded_at,
            current,
        },
    )
    .await
}

async fn finish(
    tx: &mut PgWrite,
    review: &ReceiptReview,
    verdict: Resolution,
    proof: Attestation,
) -> Result<()> {
    let (outcome, message, resolution) = match verdict {
        Resolution::NotExecuted => (
            label(verdict),
            "已核对，操作未执行",
            Some(Decision::ConfirmedNotExecuted { retry: false }),
        ),
        Resolution::Stopped => (
            label(verdict),
            "已核对，操作已停止，不得重做",
            Some(Decision::ConfirmedSent("confirmed-stopped")),
        ),
        // The shared outbox has no confirmed outcome for this attempt.
        // Preserve its evidence. Only the local waiting state is terminal.
        Resolution::ClosedUnknown => ("inconclusive", "结果不明，已关闭，不得重做", None),
    };
    let source = if proof.session.is_some() {
        "owner_attestation"
    } else {
        "device_admin"
    };
    let evidence = hash(
        &json!([
            review.device,
            review.call,
            review.argument_hash,
            review.source_cut,
            review.source_epoch,
            review.wire_hash,
            proof.recorded_at,
            proof.reviewer,
            proof.evidence
        ])
        .to_string(),
    );
    let row: Option<(String, String, i64, Option<String>, String)> = get!(
        tx,
        "SELECT task_id,status,version,effect_key,tool_name FROM app.tool_calls
         WHERE id=$1 AND owner_user_id=$2 AND target_kind='device'
           AND target_id=$3 AND argument_hash=$4 FOR UPDATE",
        &review.call,
        &proof.owner,
        &review.device,
        &review.argument_hash
    );
    let (task, status, version, key, tool) = row.ok_or(CoreError::Forbidden)?;
    let settled = matches!(
        status.as_str(),
        "cancelled" | "rejected" | "succeeded" | "failed"
    );
    if status != "unknown" {
        let (duplicate, reviewed): (bool, bool) = get!(
            tx,
            "SELECT coalesce(bool_or(decision_key=$2 AND outcome=$3 AND source=$4),false),count(*)>0
             FROM app.call_reconciliations WHERE tool_call_id=$1",
            &review.call,
            &evidence,
            outcome,
            source
        )
        .ok_or(CoreError::Conflict)?;
        if duplicate {
            return Ok(());
        }
        if !settled || reviewed {
            return Err(CoreError::Conflict);
        }
    }
    if !proof.current {
        return Err(CoreError::Conflict);
    }
    if let (Some(raw), Some(resolution)) = (key, resolution) {
        let key = EffectKey::from_stored(&raw)?;
        if let Some(attempt) = tx.unknown_attempt(&key).await? {
            tx.reconcile(&key, attempt, &proof.reviewer, &evidence, resolution)
                .await?;
        }
    }
    if verdict != Resolution::NotExecuted
        && !(settled && conversations::READ_ONLY.contains(&tool.as_str()))
    {
        // A cancelled tool alone would allow retry_topic to replay the effect.
        exec!(
            tx,
            "INSERT INTO app.retired_call_keys(wid,digest) VALUES(app.current_wid(),$1)
            ON CONFLICT DO NOTHING",
            hash(&json!(["effect", task]).to_string())
        );
    }
    // Stopping a task settles its read-only calls at once, before the device
    // answers. Closing the device side then must not rewrite that result.
    if !settled {
        tx.write_result(
            super::super::effects::ResultFence::Reconcile(version),
            &ToolResult {
                call_id: review.call.clone(),
                outcome: ToolOutcome::Cancelled,
                result: json!({"error":message}),
                media: vec![],
            },
        )
        .await?;
    }
    exec!(tx,"INSERT INTO app.call_reconciliations(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,
        decision_key,expected_call_version,source,outcome,evidence_json,reviewed_by_session_id,created_at)
        SELECT wid,$1,id,workspace_id,owner_user_id,argument_hash,$2,$3,$4,$5,$6,$7,$8
        FROM app.tool_calls WHERE id=$9",id(),&evidence,version,source,outcome,
        json!({"digest":evidence,"reviewerHash":proof.reviewer,"decision":label(verdict)}).to_string(),
        proof.session,now(),&review.call);
    tx.audit_run(
        if verdict == Resolution::ClosedUnknown {
            "tool.closed_unknown"
        } else {
            "tool.reviewed"
        },
        "tool_call",
        &review.call,
        json!({"decision":label(verdict),"digest":evidence,"source":source}),
    )
    .await?;
    tx.wake_reviewed_task(&task).await
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
