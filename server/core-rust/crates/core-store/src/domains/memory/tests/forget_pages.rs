use super::*;
use crate::postgres::PgStore;

struct Hook(bool);
impl ForgetHooks<PgWrite> for Hook {
    fn redact_page<'a>(
        &'a self,
        _: &'a mut PgWrite,
        page: ForgetPage<'a>,
    ) -> Reply<'a, ForgetBatch> {
        Box::pin(async move {
            let next = if self.0 {
                Some(if page.after.is_empty() {
                    "z".into()
                } else {
                    "a".into()
                })
            } else {
                None
            };
            Ok(ForgetBatch { affected: 1, next })
        })
    }
    fn verify_forget<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a ForgetPlan,
    ) -> Reply<'a, bool> {
        Box::pin(async { Ok(false) })
    }
}
#[tokio::test]
async fn backwards_or_dirty_pages_pause_and_allow_owner_retry() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        for back in [true,false] {
            let key=if back{"cursor"}else{"dirty"};
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            tx.queue_forget(&JournalEntry{id:key.into(),plan:ForgetPlan::default()}).await.unwrap();
            tx.commit().await.unwrap();
            let mut failed=0;
            let mut pages=0;
            for _ in 0..50 {
                let mut tx=store.write(&ctx,&fence).await.unwrap();
                let result=tx.apply_forget("fixture",key,None,Some(&Hook(back))).await;
                match result {
                    Ok(v)=>{pages=v["pages"].as_i64().unwrap();tx.commit().await.unwrap();}
                    Err(e)=>{
                        drop(tx);
                        assert_eq!(e,CoreError::Conflict);
                        let mut retry=store.write(&ctx,&fence).await.unwrap();
                        retry.defer_forget_page(key,pages,&e).await.unwrap();
                        failed+=1;
                        sqlx::query("UPDATE app.memory_forget_retry SET due=0").execute(retry.connection()).await.unwrap();
                        retry.commit().await.unwrap();
                        if failed==8{break;}
                    }
                }
            }
            assert_eq!(failed,8);
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            assert!(tx.pending_forget().await.unwrap().is_empty());
            let state:(i32,i32,String)=sqlx::query_as("SELECT rescan_count,attempts,last_error FROM app.memory_erasure_progress JOIN app.memory_forget_retry USING(wid,rule_id) WHERE rule_id=$1")
                .bind(key).fetch_one(tx.connection()).await.unwrap();
            assert_eq!(state,(if back{0}else{3},8,"conflict".into()));
            tx.save_memory_settings("fixture",&json!({"retryForgetId":key})).await.unwrap();
            tx.commit().await.unwrap();
            complete_rule(&store,&ctx,&fence,key).await;
        }
    }).await;
}

#[tokio::test]
async fn rule_before_task_filters_late_conversation_and_message() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.queue_forget(&JournalEntry{id:"imported".into(),plan:ForgetPlan{tasks:vec!["later".into()],..Default::default()}}).await.unwrap();
        tx.commit().await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
         VALUES(app.current_wid(),'later','a','fixture','chat','succeeded',1,9,5);
         INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms,task_id)
         VALUES(app.current_wid(),'late','a','fixture',2,'chat','user','message','late','待清理',2,'later')").await;
        let mut read=store.read(&ctx).await.unwrap();
        let covered:i64=sqlx::query_scalar("SELECT count(DISTINCT kind) FROM app.memory_pending_keys
          WHERE (kind,id) IN (('task','later'),('message','late'),('conversation','chat'))").fetch_one(read.connection()).await.unwrap();
        assert_eq!(covered,3);
        let reader=Reader{owner:"fixture",bot:"a",public:false,search_allowed:true};
        assert!(read.memory_rows(&reader,Pool::Message,&Filter{ids:&["late".into()],exact:true,..Default::default()},10).await.unwrap().is_empty());
        drop(read);
        complete_rule(&store,&ctx,&fence,"imported").await;
        assert_empty(&store,&ctx).await;
    }).await;
}

async fn assert_empty(store: &PgStore, ctx: &core_domain::access::WorkspaceContext) {
    let mut read = store.read(ctx).await.unwrap();
    let empty:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.memory_pending_targets) AND NOT EXISTS(SELECT FROM app.memory_erasure_progress)")
        .fetch_one(read.connection()).await.unwrap();
    assert!(empty);
}

#[tokio::test]
async fn first_batch_scrubs_six_projections_for_runtime() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        db.seed(&store,&ctx,&fence,r#"UPDATE app.conversations SET title='机密';
          INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
            VALUES(app.current_wid(),'edit','a','fixture','chat','succeeded',1,9,5);
          INSERT INTO app.conversation_note_items(wid,conversation_id,id,seq,bot_id,kind,text,task_id,created_at,updated_at)
            VALUES(app.current_wid(),'chat','note',1,'b','rule','机密','old',1,2);
          INSERT INTO app.conversation_note_item_history(wid,id,conversation_id,item_id,bot_id,kind,text,task_id,edited_by_task_id,created_at,archived_at)
            VALUES(app.current_wid(),'history','chat','note','b','rule','机密','old','edit',1,2);
          INSERT INTO app.conversation_handovers(wid,conversation_id,bot_id,first_entry,last_entry,started_at,ended_at,body,model,notes_snapshot_json,gathered_at,created_at)
            VALUES(app.current_wid(),'chat','b','start','end',1,2,'机密','model','{}',2,2);
          INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind)
            VALUES(app.current_wid(),'r','a','机密','机密','interval',600000,'UTC',0,NULL,1,1,'monitor');
          INSERT INTO app.routine_origins VALUES(app.current_wid(),'r','edit');
          INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,title,brief_json,source_key,created_at)
            VALUES(app.current_wid(),'j','a','chat','机密','{}','test',1);
          INSERT INTO app.agent_job_reports(wid,id,job_id,task_id,state,summary,automatic,message_id,created_at)
            VALUES(app.current_wid(),'report','j','edit','ready','机密',1,'msg',1)"#).await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.queue_forget(&JournalEntry{id:"projections".into(),plan:ForgetPlan{tasks:vec!["edit".into()],..Default::default()}}).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let page=tx.apply_forget("fixture","projections",None,Some(&FixtureCleanup)).await.unwrap();
        assert_eq!(page["status"],"cleaning");
        tx.commit().await.unwrap();
        let mut read=store.read(&ctx).await.unwrap();
        let leaks:Vec<bool>=sqlx::query_scalar("SELECT unnest(ARRAY[
            EXISTS(SELECT FROM app.conversations WHERE title='机密'),
            EXISTS(SELECT FROM app.conversation_handovers WHERE body='机密'),
            EXISTS(SELECT FROM app.conversation_note_items WHERE text='机密') OR EXISTS(SELECT FROM app.conversation_note_item_history WHERE text='机密'),
            EXISTS(SELECT FROM app.agent_routines WHERE name='机密' OR prompt='机密'),
            EXISTS(SELECT FROM app.agent_jobs WHERE title='机密'),
            EXISTS(SELECT FROM app.agent_job_reports WHERE summary='机密'),
            (SELECT rolsuper FROM pg_roles WHERE rolname=current_user)])")
            .fetch_all(read.connection()).await.unwrap();
        assert_eq!(leaks,[false;7]);
        drop(read);
        complete_rule(&store,&ctx,&fence,"projections").await;
        assert_empty(&store,&ctx).await;
    }).await;
}

#[tokio::test]
async fn published_review_cannot_be_reused_after_an_edit() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, BASE).await;
        let mut selector = json!({"botId":"b","documentId":"doc"});
        let mut read = store.read(&ctx).await.unwrap();
        selector["revision"] = json!(
            read.memory_preview("fixture", &selector)
                .await
                .unwrap()
                .revision
        );
        let review = read.review_forget("fixture", &selector).await.unwrap();
        drop(read);
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.memory_documents SET version=version+1,title='changed' WHERE id='doc'",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(matches!(
            tx.stage_reviewed_forget(&review).await,
            Err(CoreError::Legacy { status: 400, .. })
        ));
        assert!(tx.pending_forget().await.unwrap().is_empty());
        tx.commit().await.unwrap();
        assert_empty(&store, &ctx).await;
    })
    .await;
}
