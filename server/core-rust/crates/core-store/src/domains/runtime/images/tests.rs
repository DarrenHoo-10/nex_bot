use super::*;
use crate::{
    Store,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};
use std::sync::atomic::{AtomicBool, Ordering};

const SEED:&str="
INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','fixture','active');
INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id) VALUES(app.current_wid(),'c','b','fixture','open','personal');
INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
 VALUES(app.current_wid(),'r','personal','fixture','c','b','r','1','1','active',100);
INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id,authorized_session_id,run_generation)
 VALUES(app.current_wid(),'t','b','fixture','c','running',100,9007199254740991,'personal','fixture',2);
INSERT INTO app.agent_task_links VALUES(app.current_wid(),'t','b','owner','source');
INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,
 model_connection_id,model_connection_version,model_id,status,started_at,ended_at)
 VALUES(app.current_wid(),'old','t','personal','fixture','c','b','r',1,'worker','conn',1,'model','ended',100,101),
       (app.current_wid(),'run','t','personal','fixture','c','b','r',2,'worker','conn',1,'model','active',102,NULL);
INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,
 provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at,delivery_run)
 SELECT app.current_wid(),k,'t','old','personal','fixture','c','b','r','entry',k,CASE WHEN k='other' THEN 'image.models' ELSE 'image.generate' END,
 '1','connector','d','{}','{}',repeat('a',64),'executing',100,CASE WHEN k='late' THEN 'old' ELSE 'run' END
 FROM unnest(ARRAY['draw','second','third','late','other']) AS k;";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfixture";

struct Events;
impl ModelEvents for Events {
    fn running<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn changed<'a>(&'a self, _: &'a mut PgWrite, _: Change<'a>) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}
struct Policy(AtomicBool);
impl ToolRecheck<PgWrite> for Policy {
    fn recheck<'a>(&'a self, _: &'a mut PgWrite, op: &'a Operation) -> Pending<'a, ()> {
        Box::pin(async move {
            assert_eq!(op.action, "image.generate");
            if self.0.load(Ordering::Relaxed) {
                Ok(())
            } else {
                Err(CoreError::Forbidden)
            }
        })
    }
}
fn adapter() -> (RuntimeImages<Events>, Arc<Policy>) {
    let policy = Arc::new(Policy(AtomicBool::new(true)));
    (
        RuntimeImages::new(
            Events,
            policy.clone(),
            Arc::new(WorkspaceCipher::from_root(&[8; 32], None).unwrap()),
        ),
        policy,
    )
}

#[tokio::test]
async fn image_requires_live_delivery_generation_session_and_rechecked_policy() {
    isolated(|db| async move {
        let (ctx, _) = workspace(db.wid, 1);
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let (links, policy) = adapter();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        for invalid in ["missing", "late", "other"] {
            assert_eq!(
                links.image_task(&mut tx, invalid).await,
                Err(CoreError::Forbidden)
            );
        }
        assert_eq!(links.image_task(&mut tx, "draw").await.unwrap(), "t");
        policy.0.store(false, Ordering::Relaxed);
        assert_eq!(
            links
                .save_image(&mut tx, "draw", "m", "image/png", PNG)
                .await,
            Err(CoreError::Forbidden)
        );
        policy.0.store(true, Ordering::Relaxed);
        assert!(
            links
                .save_image(&mut tx, "draw", "m", "image/jpeg", PNG)
                .await
                .is_err()
        );
        tx.commit().await.unwrap();
        for sql in [
            "UPDATE app.tasks SET authorized_session_id='other'",
            "UPDATE app.tasks SET authorized_session_id='fixture',run_generation=3",
            "UPDATE app.tasks SET run_generation=2,status='cancelling'",
            "UPDATE app.tasks SET status='cancelled',ended_at=110",
        ] {
            db.seed(&store, &ctx, &f, sql).await;
            let mut tx = store.write(&ctx, &f).await.unwrap();
            assert!(
                links
                    .save_image(&mut tx, "draw", "m", "image/png", PNG)
                    .await
                    .is_err()
            );
            tx.commit().await.unwrap();
        }
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM app.chat_attachments")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(n, 0);
    })
    .await;
}

#[tokio::test]
async fn paid_image_rolls_back_and_binds_once_while_parked() {
    isolated(|db|async move{
 let (ctx,_)=workspace(db.wid,1);
 let store=db.store().await;let f=ctx.claim(&store,&call()).await.unwrap();
 db.seed(&store,&ctx,&f,SEED).await;
 let (links,_)=adapter();
 let counts=||sqlx::query_as::<_,(i64,i64,i64,i64)>("SELECT (SELECT count(*) FROM app.chat_attachments),(SELECT count(*) FROM app.attachment_bytes),(SELECT count(*) FROM app.transcript),(SELECT count(*) FROM app.message)").fetch_one(&db.admin);
 let mut tx=store.write(&ctx,&f).await.unwrap();
 links.save_image(&mut tx,"draw","m","image/png",PNG).await.unwrap();
 drop(tx);
 assert_eq!(counts().await.unwrap(),(0,0,0,0));
 for (state,op) in [("awaiting_approval","draw"),("queued","second")]{
 db.seed(&store,&ctx,&f,&format!("UPDATE app.tasks SET status='{state}'")).await;
 let mut tx=store.write(&ctx,&f).await.unwrap();
 let id=links.save_image(&mut tx,op,"m","image/png",PNG).await.unwrap();
 let file=tx.attachment(&id).await.unwrap().unwrap();
 assert_eq!(file.file.name,"生成图片.png");assert_eq!(file.session,"fixture");
 let row:(String,String,String)=sqlx::query_as("SELECT m.source_key,m.content,b.ciphertext FROM app.message m JOIN app.attachment_bytes b ON b.id=$1 WHERE m.id=$2").bind(&id).bind(file.message.unwrap()).fetch_one(tx.connection()).await.unwrap();
 assert_eq!(row.0,format!("image:{op}"));assert!(row.1.contains(&format!("/api/attachments/{id}")));
 assert_eq!(links.cipher.decrypt(&row.2).unwrap().as_str(),"iVBORw0KGgpmaXh0dXJl");
 assert_eq!(links.save_image(&mut tx,op,"m","image/png",PNG).await,Err(CoreError::Conflict));
 tx.commit().await.unwrap();
 }
 assert_eq!(counts().await.unwrap(),(2,2,2,2));
 db.seed(&store,&ctx,&f,"UPDATE app.agent_task_links SET origin='routine'").await;
 let mut tx=store.write(&ctx,&f).await.unwrap();
 let id=links.save_image(&mut tx,"third","m","image/png",PNG).await.unwrap();
 assert!(tx.attachment(&id).await.unwrap().unwrap().message.is_none());
 tx.commit().await.unwrap();assert_eq!(counts().await.unwrap(),(3,3,3,2));
 }).await;
}
