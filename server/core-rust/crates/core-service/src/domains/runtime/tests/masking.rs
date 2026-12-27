use super::*;
use core_domain::{domains::vault::VaultKey, legacy_digest::hash};
use core_store::domains::{
    runtime::bridge::{DeviceMaskPlan, DeviceSettlement, MaskedDeviceResult},
    vault::{Audit, Edit},
};

fn proof<'a>(op: &'a Operation, wire: &'a str) -> devices::ReceiptProof<'a> {
    devices::ReceiptProof {
        id: &op.call_id,
        device: &op.target,
        digest: &op.hash,
        wire_hash: wire,
        failed: false,
    }
}

async fn plan(d: &Driver, key: &VaultKey, p: &devices::ReceiptProof<'_>) -> DeviceMaskPlan {
    let mut r = d.store.read(&d.ctx).await.unwrap();
    DeviceMaskPlan::load(&mut r, key, p).await.unwrap()
}

async fn outside(
    d: &Driver,
    key: &VaultKey,
    p: &devices::ReceiptProof<'_>,
    raw: &str,
) -> MaskedDeviceResult {
    let snapshot = plan(d, key, p).await;
    let raw = raw.to_owned();
    tokio::task::spawn_blocking(move || snapshot.apply(&raw))
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn device_mask_snapshot_rejects_changed_policy_and_mismatched_proof() {
    isolated(|db|async move{
        let d=driver(&db).await;
        let (_,_,op)=registration::sending(&d).await;
        let key=VaultKey::from_root(&[1;32],None).unwrap();
        let raw=json!({"text":format!("{}fixture-canary","z".repeat(256*1024))}).to_string();
        let wire=hash(&devices::device_result_json(&raw).unwrap());
        let p=proof(&op,&wire);
        assert!(matches!(plan(&d,&key,&p).await.apply("{}"),Err(CoreError::InputMismatch)));
        let stale=outside(&d,&key,&p,&raw).await;
        let audit=Audit::app("fixture",None);
        let mut tx=d.tx().await;
        let item=tx.vault_create(&key,&json!({"scene":"site","form":{"fields":[{"key":"pwd","label":"PIN","type":"password"}]},
          "values":{"pwd":"fixture-canary"}}),"fixture",&audit).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx=d.tx().await;
        assert_eq!(stale.settle(&mut tx,&p).await.unwrap(),DeviceSettlement::RefreshPolicy);
        drop(tx);
        let masked=outside(&d,&key,&p,&raw).await;
        let mut tx=d.tx().await;
        let altered=devices::ReceiptProof{failed:true,..proof(&op,&wire)};
        assert_eq!(masked.settle(&mut tx,&altered).await,Err(CoreError::InputMismatch));
        drop(tx);
        let mut tx=d.tx().await;
        assert!(masked.current(&mut tx,&p).await.unwrap());
        tx.vault_edit(&key,item["id"].as_str().unwrap(),Edit::Delete,&json!({}),&audit).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx=d.tx().await;
        assert!(!masked.current(&mut tx,&p).await.unwrap());
        tx.vault_edit(&key,item["id"].as_str().unwrap(),Edit::Restore,&json!({"expectedVersion":2}),&audit).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx=d.tx().await;
        assert!(!masked.current(&mut tx,&p).await.unwrap());
        drop(tx);
        let fresh=outside(&d,&key,&p,&raw).await;
        let mut tx=d.tx().await;
        assert_eq!(fresh.settle(&mut tx,&p).await.unwrap(),DeviceSettlement::Shared);
        tx.commit().await.unwrap();
        let stored:(bool,String,i64)=sqlx::query_as("SELECT result_json LIKE '%[已隐藏]%' AND result_json NOT LIKE '%fixture-canary%',
            result_hash,(SELECT count(*) FROM app.runtime_receipt WHERE kind='tool') FROM app.tool_calls")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(stored,(true,fresh.result_hash().to_owned(),1));
    }).await;
}

#[tokio::test]
async fn prepared_device_receipt_can_reconcile_an_unknown_attempt() {
    isolated(|db| async move {
        let d = driver(&db).await;
        let (run, attempt, op) = registration::sending(&d).await;
        let mut tx = d.tx().await;
        tx.settle_tool_effect(&attempt, &op, Dispatch::Unknown, &Fake)
            .await
            .unwrap();
        tx.interrupt_run(&run, RunOutcome::UnknownEffect, &Fake)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let key = VaultKey::from_root(&[1; 32], None).unwrap();
        let raw = r#"{ "items": [1.0, 2] }"#;
        let wire = hash(&devices::device_result_json(raw).unwrap());
        let p = proof(&op, &wire);
        let result = outside(&d, &key, &p, raw).await;
        let mut tx = d.tx().await;
        assert_eq!(
            result.settle(&mut tx, &p).await.unwrap(),
            DeviceSettlement::Shared
        );
        tx.commit().await.unwrap();
        let state: bool = sqlx::query_scalar(
            "SELECT (SELECT status='succeeded' FROM app.tool_calls)
            AND (SELECT state='sent' AND attempts=1 FROM app.outbox)
            AND (SELECT count(*)=1 FROM app.call_reconciliations)
            AND (SELECT status='queued' FROM app.tasks)",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(state);
    })
    .await;
}

#[tokio::test]
async fn worker_completion_preserves_the_authoritative_device_receipt() {
    isolated(|db|async move {
        let d=driver(&db).await;
        let (_,attempt,op)=registration::sending(&d).await;
        let key=VaultKey::from_root(&[1;32],None).unwrap();
        let raw=r#"{"device":"original"}"#;
        let wire=hash(&devices::device_result_json(raw).unwrap());
        let p=proof(&op,&wire);
        let prepared=outside(&d,&key,&p,raw).await;
        let mut tx=d.tx().await;
        assert_eq!(prepared.settle(&mut tx,&p).await.unwrap(),DeviceSettlement::Shared);
        tx.commit().await.unwrap();

        let snapshot="SELECT jsonb_build_array(c.version,c.status,c.result_json,c.result_hash,o.state,o.attempts,
            o.receipt_ref,r.digest,(SELECT count(*) FROM app.runtime_deliveries),
            (SELECT count(*) FROM app.audit_records WHERE action='tool.receipt'),r.device_receipt)
            FROM app.tool_calls c JOIN app.outbox o USING(effect_key)
            JOIN app.runtime_receipt r ON r.run_id=c.delivery_run AND r.request_id=o.attempt_id::text AND r.kind='tool'";
        let before:Value=sqlx::query_scalar(snapshot).fetch_one(&db.admin).await.unwrap();
        assert_eq!(before[3],prepared.result_hash());
        assert_eq!(before[4],"sent");
        assert_eq!(before[9],1);
        assert_eq!(before[10],true);
        for observed in [
            Dispatch::Delivered(ToolResult{call_id:op.call_id.clone(),outcome:ToolOutcome::Succeeded,
                result:json!({"worker":"transport"}),media:vec![]}),
            Dispatch::Unknown,
        ] {
            let receipt=ToolReceipt{attempt:&attempt,operation:&op,result:&observed,mask:&Fake};
            assert_eq!(d.store.register_result(&d.ctx,&d.fence,&receipt).await,Ok(()));
            let after:Value=sqlx::query_scalar(snapshot).fetch_one(&db.admin).await.unwrap();
            assert_eq!(after,before);
        }
        let mut wrong=op;
        wrong.version+=1;
        let receipt=ToolReceipt{attempt:&attempt,operation:&wrong,result:&Dispatch::Unknown,mask:&Fake};
        assert_eq!(d.store.register_result(&d.ctx,&d.fence,&receipt).await,Err(CoreError::InputMismatch));
    }).await;
}

#[tokio::test]
async fn stopped_device_exec_accepts_the_receipt_before_lease_expiry() {
    isolated(|db| async move {
        let d = driver(&db).await;
        let (run, intent) = proposal(&d, "device.exec").await;
        let mut tx = d.tx().await;
        assert!(matches!(
            tx.propose(&run, &intent, &Fake).await.unwrap(),
            Reply::Pending(PendingState::Approval)
        ));
        tx.interrupt_run(&run, RunOutcome::AwaitingApproval, &Fake)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = d.tx().await;
        tx.lock_workflow().await.unwrap();
        let pending = tx.operation("call").await.unwrap();
        tx.decide_tool("call", &pending.hash, pending.version, true)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let _ = d.claim(false).await;
        let mut tx = d.tx().await;
        tx.lock_workflow().await.unwrap();
        let attempt = tx.claim_due(TOOLS, 1).await.unwrap().pop().unwrap();
        let op = tx.begin_effect(&attempt, &Fake).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let raw = r#"{"result":"device reply"}"#;
        let wire = hash(&devices::device_result_json(raw).unwrap());
        let p = proof(&op, &wire);
        let key = VaultKey::from_root(&[1; 32], None).unwrap();
        let prepared = outside(&d, &key, &p, raw).await;
        let mut tx = d.tx().await;
        tx.stop_tasks(std::slice::from_ref(&op.task), "stop", &Local)
            .await
            .unwrap();
        let before: bool = sqlx::query_scalar(
            "SELECT c.status='executing' AND o.state='sending' AND o.claim_until>clock_timestamp()
            FROM app.tool_calls c JOIN app.outbox o USING(effect_key)",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(before);
        tx.commit().await.unwrap();
        let stopped: bool = sqlx::query_scalar(
            "SELECT c.status='unknown' AND o.state='unknown' AND o.claim_until IS NULL
            FROM app.tool_calls c JOIN app.outbox o USING(effect_key)",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        let mut tx = d.tx().await;
        assert_eq!(
            prepared.settle(&mut tx, &p).await,
            Ok(DeviceSettlement::Shared)
        );
        assert!(stopped);
        assert!(tx.claim_due(TOOLS, 1).await.unwrap().is_empty());
        tx.commit().await.unwrap();
        let mut tx = d.tx().await;
        assert_eq!(tx.drain_stops(&Fake).await.unwrap().attempted, 1);
        tx.commit().await.unwrap();
        let ok: bool = sqlx::query_scalar(
            "SELECT (SELECT state='sent' AND attempts=1 AND attempt_id=$1 FROM app.outbox)
            AND (SELECT status='succeeded' AND result_hash=$2 FROM app.tool_calls)
            AND (SELECT count(*)=1 FROM app.call_reconciliations)
            AND (SELECT status='cancelled' AND ended_at IS NOT NULL FROM app.tasks)",
        )
        .bind(attempt.attempt_id)
        .bind(prepared.result_hash())
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(ok);
    })
    .await;
}
