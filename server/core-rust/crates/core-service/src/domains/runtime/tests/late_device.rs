use super::*;
use crate::domains::devices::{
    ROUTES,
    tests::{connect_device, device_app_with_runtime, json_frame},
};
use core_domain::{access::Principal, legacy_digest::hash};
use devices::{MaskedResult, ReceiptProof, Runtime as _};
use futures_util::SinkExt;
use tokio_tungstenite::tungstenite::Message;

pub(super) async fn send_read_only(d: &Driver) -> Operation {
    let (run, intent) = proposal(d, "device.info").await;
    let mut tx = d.tx().await;
    tx.propose(&run, &intent, &Fake).await.unwrap();
    tx.commit().await.unwrap();
    let mut tx = d.tx().await;
    tx.lock_workflow().await.unwrap();
    let attempt = tx.claim_due(TOOLS, 1).await.unwrap().pop().unwrap();
    let op = tx.begin_effect(&attempt, &Fake).await.unwrap().unwrap();
    tx.commit().await.unwrap();
    op
}

#[tokio::test]
async fn stopped_read_only_result_is_acked_without_waking_or_reconciling() {
    isolated(|db|async move {
        let d=driver(&db).await;
        let op=send_read_only(&d).await;
        let token="synthetic-device";
        let (device,call_sql)=include_str!("../../../../../../fixtures/D08/device-review.sql")
            .split_once("INSERT INTO app.device_calls").unwrap();
        db.seed(&d.store,&d.ctx,&d.fence,&format!("{device}
          INSERT INTO app.device_credentials(wid,id,device_id,family_id,generation,access_hash,refresh_hash,status,
             issued_at,access_expires_at,refresh_idle_expires_at,family_expires_at)
          VALUES(app.current_wid(),'credential','d','family',1,'{}',repeat('b',64),'active',
                 1,9000000000000,9000000000000,9000000000000);",hash(token))).await;
        let app=device_app_with_runtime(&d.store,&d.ctx,"d",masking::owner(),Some(Arc::new(bridge())));
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr=listener.local_addr().unwrap();
        let stop=tokio_util::sync::CancellationToken::new();
        let server=tokio::spawn(crate::http::serve(listener,crate::http::router(&[ROUTES],app),stop.clone()));
        let mut socket=connect_device(addr,token).await;
        // Bind the dispatched tool to the connection just authenticated by D04.
        db.seed(&d.store,&d.ctx,&d.fence,&format!("INSERT INTO app.device_calls{call_sql}
          UPDATE app.device_dispatch SET connection=(SELECT connection FROM app.devices WHERE id='d'),
              cut_id='{}',cut_epoch={},owner_epoch={},read_only=true;
          DELETE FROM app.device_receipt_reviews;
          UPDATE app.device_calls SET status='running',lease_issued_at=1,lease_expires_at=99;",
          d.fence.cut_id(),d.fence.cut_epoch(),d.fence.epoch())).await;
        let mut tx=d.tx().await;
        tx.stop_tasks(std::slice::from_ref(&op.task),"stop",&Local).await.unwrap();
        tx.commit().await.unwrap();
        let body=json!({"reply":"must-not-be-saved"});
        let wire=hash(&body.to_string());
        let frame=json!({"type":"result","callId":"call","argumentHash":op.hash,
            "resultHash":wire,"result":body});
        let ctx=wake::caller(db.wid,Principal::Device("d".into()),None).await.unwrap();
        let bad=ReceiptProof{id:"call",device:"d",digest:"incorrect",wire_hash:&wire,failed:false};
        let mut tx=d.store.write(&ctx,&d.fence).await.unwrap();
        assert_eq!(bridge().settle(&mut tx,&bad,MaskedResult{json:"{}",digest:&wire}).await,Err(CoreError::NotFound));
        drop(tx);
        let before: (String,i64,i64)=sqlx::query_as("SELECT t.status,t.run_generation,c.version FROM app.tasks t
            JOIN app.tool_calls c ON c.task_id=t.id WHERE c.status='cancelled'").fetch_one(&db.admin).await.unwrap();
        // A second round trip proves the original socket remains usable.
        // Replaying once more after reconnect must not start a new review.
        for reconnect in [false,false,true] {
            if reconnect {
                socket=connect_device(addr,token).await;
            }
            // A cancel or reconciliation frame queued by hello would arrive before the ACK.
            socket.send(Message::text(frame.to_string())).await.unwrap();
            let ack=json_frame(&mut socket).await;
            assert_eq!(ack,json!({"type":"ack","callId":"call","resultHash":wire}));
        }
        let after:(String,i64,i64)=sqlx::query_as("SELECT t.status,t.run_generation,c.version FROM app.tasks t
            JOIN app.tool_calls c ON c.task_id=t.id WHERE c.status='cancelled' AND c.result_hash IS NULL
              AND c.result_json IS NULL").fetch_one(&db.admin).await.unwrap();
        assert_eq!(before,after);
        let closed:bool=sqlx::query_scalar("SELECT status='succeeded' AND wire_hash=$1 AND received_at IS NOT NULL
           AND result_json='null' AND NOT EXISTS(SELECT FROM app.runtime_deliveries)
           AND NOT EXISTS(SELECT FROM app.call_reconciliations)
           AND NOT EXISTS(SELECT FROM app.runtime_receipt WHERE kind='tool')
           FROM app.device_calls WHERE id='call'").bind(&wire).fetch_one(&db.admin).await.unwrap();
        assert!(closed);
        socket.close(None).await.unwrap();
        stop.cancel();
        server.await.unwrap().unwrap();
    }).await;
}

// A valid receipt can outlive a completion in the other ledger, the
// retention pass or the immediate privacy fence. It cannot undo them.
async fn closed_tool(db: Database, transition: &str) {
    use core_domain::domains::vault::VaultKey;
    use core_store::domains::devices::DeviceReceipt;
    let d = driver(&db).await;
    let (_, _, op) = registration::sending(&d).await;
    let link = masking::device(&db, &d).await;
    db.seed(&d.store, &d.ctx, &d.fence, transition).await;
    let read = || {
        sqlx::query_scalar::<_, Value>("SELECT to_jsonb(c) FROM app.tool_calls c WHERE id='call'")
            .fetch_one(&db.admin)
    };
    let before = read().await.unwrap();
    let ctx = wake::caller(db.wid, Principal::Device("d".into()), None)
        .await
        .unwrap();
    let peer = bridge();
    let body = json!({"late":"must-not-be-saved"});
    let wire = hash(&body.to_string());
    let proof = ReceiptProof {
        id: "call",
        device: "d",
        digest: &op.hash,
        wire_hash: &wire,
        failed: false,
    };
    let key = VaultKey::from_root(&[1; 32], None).unwrap();
    let result = masking::outside(&d, &key, body).await;
    let receipt = DeviceReceipt {
        link: &link,
        proof: &proof,
        result: &result,
        runtime: &peer,
    };
    assert_eq!(
        d.store.register_result(&ctx, &d.fence, &receipt).await,
        Ok(devices::ReceiptStatus::Settled)
    );
    assert_eq!(read().await.unwrap(), before);
    let closed: bool = sqlx::query_scalar(
        "SELECT received_at IS NOT NULL AND result_json='null' AND wire_hash=$1
        AND NOT EXISTS(SELECT FROM app.runtime_deliveries)
        AND NOT EXISTS(SELECT FROM app.runtime_receipt WHERE kind='tool')
        FROM app.device_calls WHERE id='call'",
    )
    .bind(&wire)
    .fetch_one(&db.admin)
    .await
    .unwrap();
    assert!(closed);
}

#[tokio::test]
async fn completed_tool_keeps_its_original_result_on_a_late_receipt() {
    isolated(|db|closed_tool(db,"UPDATE app.tool_calls SET status='succeeded',result_hash=repeat('a',64),result_json='{}'")).await;
}

#[tokio::test]
async fn retention_does_not_prevent_ack_or_restore_the_pruned_body() {
    isolated(|db| {
        closed_tool(
            db,
            "UPDATE app.tool_calls SET status='cancelled',retention_stage=2,
        arguments_json='{}',canonical_envelope='{}',result_json='null'",
        )
    })
    .await;
}

#[tokio::test]
async fn forgotten_task_only_acknowledges_a_bound_device_receipt() {
    isolated(|db| {
        closed_tool(
            db,
            "INSERT INTO app.memory_forgotten_tasks VALUES(app.current_wid(),'t')",
        )
    })
    .await;
}
