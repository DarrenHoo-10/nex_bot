use super::*;
use core_domain::{
    access::{Grant, GrantVerifier, Principal, SignedEnvelope, Verification},
    domains::vault::VaultKey,
    ports::Authorize,
};
use core_store::domains::groups::Services;
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};

struct Job(WorkspaceId);
impl GrantVerifier for Job {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::Job(groups::DRAIN.into()),
            Default::default(),
            1,
            None,
        ))
    }
}

impl bridge::GroupState for Fake {
    fn joined<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, i64> {
        unreachable!()
    }
    fn membership<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
        _: Option<i64>,
    ) -> Pending<'a, ()> {
        unreachable!()
    }
    fn dispatch<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        op: &'static str,
        _: Value,
    ) -> Pending<'a, bool> {
        assert!(matches!(op, "cleanup-pending" | "withdraw" | "stop"));
        Box::pin(async { Ok(false) })
    }
    fn erase<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: bool) -> Pending<'a, Vec<String>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn cleanup<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
        unreachable!()
    }
    fn public_prose(&self, text: &str) -> String {
        text.into()
    }
    fn mime(&self, _: &[u8]) -> Result<String> {
        unreachable!()
    }
    fn read_file(&self, _: &str, _: &str, _: &str) -> Result<Value> {
        unreachable!()
    }
}

async fn rebuilt_delivery(db: Database, summary: bool, invalidate: bool) {
    let store = db.store().await;
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid: db.wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: None,
        session_version: None,
        cut_epoch: 1,
        request_id: uuid::Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "test".into(),
    })
    .unwrap();
    let ctx = Job(db.wid)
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
        .unwrap();
    let fence = ctx.claim(&store, &call()).await.unwrap();
    let port = bridge();
    let key = VaultKey::from_root(&[1; 32], None).unwrap();
    let svc = Services {
        port: &port,
        key: &key,
    };
    db.seed(
        &store,
        &ctx,
        &fence,
        &FIXTURE.replace("'fixture'", "'local-owner'"),
    )
    .await;
    db.seed(&store,&ctx,&fence,r#"UPDATE app.tasks SET status='succeeded',ended_at=120;
            INSERT INTO app.native_groups VALUES(app.current_wid(),'g','name','{"history":8}',1,0,0,1,'b',NULL);
            INSERT INTO app.group_roots VALUES(app.current_wid(),'root',0,0,'s',0);
            INSERT INTO app.group_conversations VALUES(app.current_wid(),'g','b','c',5000);
            INSERT INTO app.chat_group_restart VALUES(app.current_wid(),'c','g');"#).await;
    for start in (1..=5001).step_by(250) {
        db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.group_messages
                SELECT app.current_wid(),NULL,'m'||i,'g','root',NULL,'owner','item'||i,'[]',NULL,'quiet','',NULL,NULL,NULL,NULL,i,0,
                CASE WHEN i=4999 THEN 1 END FROM generate_series({start},{}) i",(start+249).min(5001))).await;
    }
    // The previous binding survives a departure. Rejoin only after
    // the marker and all 5,000 old messages exist.
    let (message, stage, seq) = if summary {
        ("m4990", "summary", 4990)
    } else {
        ("m5001", "respond", 5001)
    };
    db.seed(&store,&ctx,&fence,&format!("
            INSERT INTO app.group_members(wid,group_id,bot_id,position,manager) VALUES(app.current_wid(),'g','b',1,1);
            UPDATE app.group_messages SET quote_id='m100' WHERE id='m5001';
            INSERT INTO app.group_files(wid,id,group_id,message_id,session_id,name,size,mime,ciphertext,created_at)
               VALUES(app.current_wid(),'file','g','m4990','s','original.jpg',7,'image/jpeg','cipher',1);
            INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,external_unread,attempt)
               VALUES(app.current_wid(),'next','g','root','{message}','b','{stage}','queued','',0,1)")).await;
    if invalidate {
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.group_messages SET deleted_at=2 WHERE id='m5000'",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.group_messages_deleted(&port, "g", &["m5000".into()])
            .await
            .unwrap();
        tx.commit().await.unwrap();
    } else {
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.drain_groups(&svc, false).await.unwrap();
        tx.commit().await.unwrap();
    }
    let cleared: bool = sqlx::query_scalar(
        "SELECT through_seq=0 AND NOT EXISTS(SELECT FROM app.chat_group_restart)
            FROM app.group_conversations",
    )
    .fetch_one(&db.admin)
    .await
    .unwrap();
    assert!(cleared);
    let mut tx = store.write(&ctx, &fence).await.unwrap();
    tx.drain_groups(&svc, false).await.unwrap();
    tx.commit().await.unwrap();
    let cursor: i64 = sqlx::query_scalar("SELECT through_seq FROM app.group_conversations")
        .fetch_one(&db.admin)
        .await
        .unwrap();
    assert_eq!(cursor, seq);
    let prompt:String=sqlx::query_scalar("SELECT content_json::jsonb->>'text' FROM app.conversation_inputs WHERE client_message_id='next:1'")
            .fetch_one(&db.admin).await.unwrap();
    assert_eq!(prompt.matches("更早的发言").count(), 8);
    assert!(!prompt.contains("item4999"));
    if summary {
        assert!(prompt.contains("item4990") && prompt.contains("original.jpg"));
        assert!(!prompt.contains("接续群消息") && !prompt.contains("item4981"));
        for id in 4982..4990 {
            assert!(prompt.contains(&format!("item{id}")));
        }
    } else {
        assert!(prompt.contains("item5001") && prompt.contains("item100"));
        for id in 4992..4999 {
            assert!(prompt.contains(&format!("item{id}")));
        }
        assert_eq!(prompt.contains("item4991"), invalidate);
        assert_eq!(prompt.contains("item5000"), !invalidate);
    }
}

#[tokio::test]
async fn first_delivery_after_group_rebuild_injects_only_eight_live_messages() {
    isolated(|db| rebuilt_delivery(db, false, false)).await;
}

#[tokio::test]
async fn queued_summary_after_rejoin_receives_original_question_and_file() {
    isolated(|db| rebuilt_delivery(db, true, false)).await;
}

#[tokio::test]
async fn deletion_before_first_delivery_discards_import_marker_and_refills_history() {
    isolated(|db| rebuilt_delivery(db, false, true)).await;
}

#[tokio::test]
async fn forgotten_summary_cannot_publish_a_group_reply_or_routine_report() {
    isolated(|db|async move {
        let store=db.store().await;
        let raw=serde_json::to_vec(&RouteEnvelope{version:ROUTE_VERSION,wid:db.wid,target:Target::Workspace,route:"POST /fixture".into(),session_id:None,
            session_version:None,cut_epoch:1,request_id:uuid::Uuid::new_v4(),deadline:i64::MAX,nonce:"test".into()}).unwrap();
        let ctx=Job(db.wid).check(SignedEnvelope{raw:&raw,signature:b"fixture"},"POST",RouteId("/fixture"),&call()).await.unwrap();
        let fence=ctx.claim(&store,&call()).await.unwrap();
        let port=bridge();
        let key=VaultKey::from_root(&[1;32],None).unwrap();
        let svc=Services{port:&port,key:&key};
        db.seed(&store,&ctx,&fence,&FIXTURE.replace("'fixture'","'local-owner'")).await;

        db.seed(&store,&ctx,&fence,r#"UPDATE app.tasks SET status='succeeded',ended_at=120,result_summary='PRIVATE';
            UPDATE app.agent_task_links SET origin='routine';
            INSERT INTO app.native_groups VALUES(app.current_wid(),'g','name','{}',1,0,0,1,'b',NULL);
            INSERT INTO app.group_members(wid,group_id,bot_id,position,manager) VALUES(app.current_wid(),'g','b',1,1);
            INSERT INTO app.group_roots VALUES(app.current_wid(),'root',0,0,'s',0);
            INSERT INTO app.group_messages VALUES(app.current_wid(),NULL,'msg','g','root',NULL,'owner','q','[]',NULL,'quiet','',NULL,NULL,NULL,NULL,1,0,NULL);
            INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,task_id,external_unread,attempt)
              VALUES(app.current_wid(),'next','g','root','msg','b','respond','running','','t',0,1);
            INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,version,created_at,task_kind)
              VALUES(app.current_wid(),'routine','b','name','q','interval',60000,'UTC',0,1,1,'report');
            INSERT INTO app.routine_occurrences(wid,id,routine_id,routine_version,scheduled_at,status,task_id,created_at,name,prompt,task_kind,trigger_source,attempt,max_attempts)
              VALUES(app.current_wid(),'o','routine',1,1,'running','t',1,'name','q','report','manual',1,1);
            INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,task_id,created_ms,conversation_id)
              SELECT app.current_wid(),'m'||i,'personal','b','local-owner',i,'assistant','message','PRIVATE','source'||i,'t',1,'c'
              FROM generate_series(1,65) i;"#).await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.revoke_chat("b",&["m1".into()],true,&Local).await.unwrap();
        tx.commit().await.unwrap();
        for pending in [true,false] {
            let retained:bool=sqlx::query_scalar("SELECT result_summary IS NOT NULL FROM app.tasks WHERE id='t'")
                .fetch_one(&db.admin).await.unwrap();
            assert_eq!(retained,pending);
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            assert!(tx.settle_group(&svc,"t").await.unwrap());
            assert!(tx.settle_routine(&port,"t").await.unwrap());
            tx.commit().await.unwrap();
            let ok:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.group_messages WHERE content LIKE '%PRIVATE%')
                AND NOT EXISTS(SELECT FROM app.message WHERE source_key='routine-report:t')
                AND EXISTS(SELECT FROM app.group_deliveries WHERE status='stopped')
                AND EXISTS(SELECT FROM app.routine_occurrences WHERE status='succeeded' AND reason IS NULL)")
                .fetch_one(&db.admin).await.unwrap();
            assert!(ok);
            if pending {
                for _ in 0..6 {
                    let mut tx=store.write(&ctx,&fence).await.unwrap();
                    let moved=tx.drain_erasure().await.unwrap();
                    tx.commit().await.unwrap();
                    if !moved {break}
                }
            }
        }
    }).await;
}
