use super::*;
use crate::domains::conversations::fixture::Local;

#[tokio::test]
async fn erasure_and_review_resume_independently_in_either_order() {
    for review_first in [false, true] {
        isolated(move |db| async move {
            let store=db.store().await;
            let ctx=workspace(db.wid,1).0;
            let fence=ctx.claim(&store,&call()).await.unwrap();
            db.seed(&store,&ctx,&fence,BASE).await;
            db.seed(&store,&ctx,&fence,"INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq) VALUES(app.current_wid(),'b','fixture',193);
             INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms)
             SELECT app.current_wid(),'m'||i,'b','fixture',i,'user','message','m'||i,'WITHDRAWN',1 FROM generate_series(1,192)i;
             INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
             SELECT app.current_wid(),'memo'||i,'b','fact','title','WITHDRAWN',
             jsonb_build_array(jsonb_build_object('id','m'||i,'hash',encode(sha256(convert_to('WITHDRAWN','UTF8')),'hex')))::text,1,1
             FROM generate_series(1,192,4)i;").await;
            let ids: Vec<_>=(1..=192).map(|n|format!("m{n}")).collect();
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            // Local is the D07-only fixture. Invoke the real D27 hook in
            // this very transaction, and put D07 first in queue order.
            let job=tx.revoke_chat("b",&ids,true,&Local).await.unwrap()["jobId"].as_str().unwrap().to_owned();
            tx.memory_revoke_messages("b",&ids).await.unwrap();
            sqlx::query("UPDATE app.message_deletion_jobs SET created_at=1 WHERE id=$1")
                .bind(&job).execute(tx.connection()).await.unwrap();
            assert!(tx.drain_erasure().await.unwrap());
            let first=tx.review_batch("fixture","b").await.unwrap().remove(0);
            assert!(string(&first,"job").starts_with("memory:"));
            assert_eq!(first["cursor"],0);
            tx.review_result("fixture",&first,&json!({"action":"retire"})).await.unwrap();
            tx.commit().await.unwrap();

            let mut abandoned=store.write(&ctx,&fence).await.unwrap();
            assert!(abandoned.drain_erasure().await.unwrap());
            let second=abandoned.review_batch("fixture","b").await.unwrap().remove(0);
            abandoned.review_result("fixture",&second,&json!({"action":"retire"})).await.unwrap();
            drop(abandoned);
            db.phase("RUST_ACTIVE").await;
            let store=db.fresh_store().await;
            let ctx=workspace(db.wid,1).0;
            let fence=ctx.claim(&store,&call()).await.unwrap();
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            tx.lock_workflow().await.unwrap();
            assert_eq!(tx.review_batch("fixture","b").await.unwrap()[0],second);
            let mut count=1;
            for review in [review_first,!review_first] {
                if review {
                    while let Some(item)=tx.review_batch("fixture","b").await.unwrap().pop(){
                        assert!(item["evidence"].as_array().unwrap().is_empty());
                        tx.review_result("fixture",&item,&json!({"action":"retire"})).await.unwrap();
                        count+=1;
                        assert!(count<=48);
                    }
                } else {
                    assert!(tx.drain_erasure().await.unwrap());
                    assert!(tx.drain_erasure().await.unwrap());
                    assert!(!tx.drain_erasure().await.unwrap());
                }
                tx.commit().await.unwrap();
                let hidden:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.chat_visible WHERE bot_id='b' AND content='WITHDRAWN')")
                    .fetch_one(&db.admin).await.unwrap();
                assert!(hidden);
                let mut read=store.read(&ctx).await.unwrap();
                let rows=read.memory_index(&Reader{owner:"fixture",bot:"b",public:false,search_allowed:true},None).await.unwrap();
                assert!(!format!("{rows:?}").contains("WITHDRAWN"));
                let pending:Vec<String>=sqlx::query_scalar("SELECT id FROM app.message_deletion_jobs WHERE completed_at IS NULL")
                    .fetch_all(&db.admin).await.unwrap();
                if review==review_first {
                    assert_eq!(pending.len(),1);
                    assert_eq!(pending[0]==job,review);
                }else{assert!(pending.is_empty());}
                tx=store.write(&ctx,&fence).await.unwrap();
                tx.lock_workflow().await.unwrap();
            }
            assert_eq!(count,48);
            let done:bool=sqlx::query_scalar("SELECT (SELECT count(*) FROM app.message WHERE bot_id='b' AND content='[已遗忘]')=192
                AND (SELECT count(*) FROM app.assistant_memories WHERE bot_id='b' AND status='retired')=48
                AND NOT EXISTS(SELECT FROM app.chat_erase_batch)").fetch_one(&db.admin).await.unwrap();
            assert!(done);
        }).await;
    }
}
