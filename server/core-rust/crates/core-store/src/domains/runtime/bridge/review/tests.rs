use super::*;
use crate::{
    Store,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};
use core_domain::{
    access::{Grant, GrantVerifier, SignedEnvelope, Verification, WorkspaceContext},
    ports::{Authorize, Call},
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};

struct Admin(Uuid);
impl GrantVerifier for Admin {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::Job("review-fixture".into()),
            Default::default(),
            1,
            None,
        ))
    }
}
async fn job(wid: Uuid) -> WorkspaceContext {
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: None,
        session_version: None,
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "test".into(),
    })
    .unwrap();
    Admin(wid)
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: b"fixture",
            },
            "POST",
            RouteId("/fixture"),
            &call(),
        )
        .await
        .unwrap()
}

const TOOLS_FIXTURE:&str="
INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','fixture','active');
INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id) VALUES(app.current_wid(),'c','b','fixture','open','personal');
INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
 VALUES(app.current_wid(),'r','personal','fixture','c','b','r','1','1','active',100);
INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id)
 VALUES(app.current_wid(),'t','b','fixture','c','needs_reconciliation',100,101,'personal');
INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,
 model_connection_id,model_connection_version,model_id,status,started_at,ended_at)
 VALUES(app.current_wid(),'run','t','personal','fixture','c','b','r',1,'worker','conn',1,'model','interrupted',100,101);
INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,
 provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
 SELECT app.current_wid(),k,'t','run','personal','fixture','c','b','r','entry',k,'device.exec','1','device','d','{}','{}',repeat('a',64),'unknown',100
 FROM unnest(ARRAY['call','other']) AS k;
";

#[tokio::test]
async fn admin_needs_d04_decision_and_closed_unknown_only_unblocks_the_last_call() {
    isolated(|db| async move {
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,TOOLS_FIXTURE).await;
        db.seed(&store,&ctx,&fence,include_str!(concat!(env!("CARGO_MANIFEST_DIR"),"/../../fixtures/D08/device-review.sql"))).await;
        let owner=devices::Owner{
            workspace:"personal".into(),user:"fixture".into(),core:"personal".into(),
            public_core:"public".into(),nex_user:None,host:None,
        };
        let job=job(db.wid).await;
        let mut review=store.read(&job).await.unwrap().pending_device_reviews(&owner)
            .await.unwrap().pop().unwrap();
        let mut tx=store.write(&job,&fence).await.unwrap();
        assert!(apply(&mut tx,&review,Resolution::Stopped).await.is_err());
        let reviewer=hash("device-admin:review-fixture");
        // Simulate the reviewed row written by the signed D04 admin channel.
        sqlx::query("UPDATE app.device_receipt_reviews SET decision='confirmed_stopped',
            reviewer_hash=$1,evidence_hash=$2,resolved_at=3 WHERE call_id='call'")
            .bind(&reviewer).bind(hash("evidence")).execute(tx.connection()).await.unwrap();
        assert!(apply(&mut tx,&review,Resolution::NotExecuted).await.is_err());
        apply(&mut tx,&review,Resolution::Stopped).await.unwrap();
        let status:String=sqlx::query_scalar("SELECT status FROM app.tasks")
            .fetch_one(tx.connection()).await.unwrap();
        assert_eq!(status,"needs_reconciliation");
        tx.commit().await.unwrap();
        let mut tx=store.write(&job,&fence).await.unwrap();
        apply(&mut tx,&review,Resolution::Stopped).await.unwrap();
        // The second call must also be attested before closing it.
        review.call="other".into();
        assert!(apply(&mut tx,&review,Resolution::ClosedUnknown).await.is_err());
        sqlx::query("INSERT INTO app.device_calls(wid,id,workspace_id,owner_user_id,bot_id,target_kind,device_id,grant_id,local_grant_id,
            grant_version,local_policy_version,status,delivery_count,lease_seq,deadline_at,created_at,version,result_in_tool)
            SELECT wid,'other',workspace_id,owner_user_id,bot_id,target_kind,device_id,grant_id,local_grant_id,grant_version,
              local_policy_version,'unknown',1,1,100,1,1,false FROM app.device_calls WHERE id='call'")
            .execute(tx.connection()).await.unwrap();
        sqlx::query("INSERT INTO app.device_receipt_reviews(wid,call_id,device_id,argument_hash,source_cut,source_epoch,recorded_at,
              decision,reviewer_hash,evidence_hash,resolved_at)
            SELECT wid,'other',device_id,argument_hash,source_cut,source_epoch,4,'closed_unknown',$1,$2,5
            FROM app.device_receipt_reviews WHERE call_id='call'")
            .bind(&reviewer).bind(hash("removed")).execute(tx.connection()).await.unwrap();
        review.recorded_at=4;
        for _ in 0..2 {
            apply(&mut tx,&review,Resolution::ClosedUnknown).await.unwrap();
        }
        assert!(apply(&mut tx,&review,Resolution::NotExecuted).await.is_err());
        assert!(tx.claim_due(TOOLS,1).await.unwrap().is_empty());
        tx.commit().await.unwrap();
        let facts:(String,String,String,i64,i64,i64)=sqlx::query_as("SELECT t.status,c.status,r.outcome,
            (SELECT count(*) FROM app.audit_records WHERE action='tool.closed_unknown'),
            (SELECT count(*) FROM app.call_reconciliations WHERE source='device_admin' AND reviewed_by_session_id IS NULL),
            (SELECT count(*) FROM app.retired_call_keys)
            FROM app.tasks t JOIN app.tool_calls c ON c.task_id=t.id JOIN app.call_reconciliations r ON r.tool_call_id=c.id
            WHERE c.id='other' AND r.evidence_json::jsonb->>'decision'='closed_unknown'")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(facts,("queued".into(),"cancelled".into(),"inconclusive".into(),1,2,1));
    }).await;
}
