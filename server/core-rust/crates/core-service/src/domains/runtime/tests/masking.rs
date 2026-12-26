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
