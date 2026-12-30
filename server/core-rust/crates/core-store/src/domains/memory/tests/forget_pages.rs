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
            tx.queue_forget(&JournalEntry{id:key.into(),plan:ForgetPlan::default()},None,Some(&FixtureCleanup)).await.unwrap();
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
async fn erasure_follows_old_references_without_widening_the_current_selection() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, BASE).await;
        db.seed(
            &store,
            &ctx,
            &fence,
            r#"INSERT INTO app.assistant_memory_versions(wid,id,version,content,refs_json,created_at)
                 SELECT wid,id,version,content,refs_json,created_at
                 FROM app.assistant_memories WHERE id='f';
               UPDATE app.assistant_memories SET version=version+1,refs_json='[]';
               INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
                 VALUES(app.current_wid(),'unrelated','a','fact','safe','safe','[{"id":"other"}]',1,1);
               INSERT INTO app.memory_forget_rules(wid,id,selector_hash,plan_json,status,created_at)
                 VALUES(app.current_wid(),'previous-source','fixture','{"messages":["msg"]}','pending',1)"#,
        )
        .await;
        let mut read = store.read(&ctx).await.unwrap();
        let targets: Vec<String> = sqlx::query_scalar(
            "SELECT target_id FROM app.memory_pending_targets
             WHERE wid=app.current_wid() AND rule_id='previous-source' AND kind='memories'
             ORDER BY target_id COLLATE \"C\"",
        )
        .fetch_all(read.connection())
        .await
        .unwrap();
        // Only f's old version cites msg. Its topic and parent remain in scope.
        assert_eq!(targets, ["f", "parent", "t"]);
    })
    .await;
}

#[tokio::test]
async fn rule_before_task_filters_late_conversation_and_message() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.queue_forget(&JournalEntry{id:"imported".into(),plan:ForgetPlan{tasks:vec!["later".into()],..Default::default()}},None,Some(&FixtureCleanup)).await.unwrap();
        tx.commit().await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
         VALUES(app.current_wid(),'later','a','fixture','chat','succeeded',1,9,5);
         INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms,task_id)
         VALUES(app.current_wid(),'late','a','fixture',2,'chat','user','message','late','待清理',2,'later')").await;
        let mut read=store.read(&ctx).await.unwrap();
        let reader=Reader{owner:"fixture",bot:"a",public:false,search_allowed:true};
        assert!(read.memory_rows(&reader,Pool::Message,&Filter{ids:&["late".into()],exact:true,..Default::default()},10).await.unwrap().is_empty());
        drop(read);
        db.seed(&store,&ctx,&fence,"INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at,cursor_seq) VALUES(app.current_wid(),'a',1,0,1)").await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let monitor=tx.memory_monitor("fixture","a").await.unwrap();
        assert_eq!(monitor["pending"],0);
        sqlx::query("UPDATE app.assistant_memory_settings SET cursor_seq=2 WHERE bot_id='a'").execute(tx.connection()).await.unwrap();
        assert!(tx.memory_import("fixture",&json!({"botId":"a","fromTime":2,"toTime":3})).await.is_err());
        drop(tx);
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
async fn rule_commit_scrubs_six_projections_for_runtime() {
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
          INSERT INTO app.conversation_note_item_history(wid,id,conversation_id,item_id,bot_id,kind,text,task_id,edited_by_task_id,created_at,archived_at)
            SELECT app.current_wid(),'old'||i,'chat','note','b','rule','机密','old','edit',1,2+i FROM generate_series(1,80)i;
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
        tx.queue_forget(&JournalEntry{id:"projections".into(),plan:ForgetPlan{tasks:vec!["edit".into()],..Default::default()}},None,Some(&FixtureCleanup)).await.unwrap();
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
async fn unrelated_refresh_does_not_invalidate_a_document_review() {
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
            "UPDATE app.sync_head SET revision=revision+1 WHERE wid=app.current_wid()",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.stage_reviewed_forget(&review, None, Some(&FixtureCleanup))
            .await
            .unwrap();
        tx.commit().await.unwrap();
    })
    .await;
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
            tx.stage_reviewed_forget(&review, None, Some(&FixtureCleanup))
                .await,
            Err(CoreError::Legacy { status: 400, .. })
        ));
        assert!(tx.pending_forget().await.unwrap().is_empty());
        tx.commit().await.unwrap();
        assert_empty(&store, &ctx).await;
    })
    .await;
}

#[tokio::test]
async fn only_bound_chat_receipts_release_the_rule_after_both_sides_finish() {
    isolated(|db|async move{
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,BASE).await;
        let entry=JournalEntry{id:"fence".into(),plan:ForgetPlan{messages:vec!["msg".into()],..Default::default()}};
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert_eq!(tx.queue_forget(&entry,None,None).await,Err(CoreError::MissingService));
        drop(tx);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let leaks:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.memory_forget_rules) OR EXISTS(SELECT FROM app.memory_pending_targets)").fetch_one(tx.connection()).await.unwrap();
        assert!(!leaks);
        tx.queue_forget(&entry,None,Some(&FixtureCleanup)).await.unwrap();
        tx.queue_forget(&entry,None,Some(&FixtureCleanup)).await.unwrap();
        let jobs:Vec<String>=sqlx::query_scalar("SELECT chat_jobs FROM app.memory_forget_rules WHERE id='fence'").fetch_one(tx.connection()).await.unwrap();
        assert_eq!(jobs.len(),1);
        // Simulate D07 retaining its last physical page. Neither another
        // job for the same bot nor a lost reply can acknowledge that page.
        sqlx::query("UPDATE app.message_deletion_jobs SET completed_at=NULL WHERE id=$1").bind(&jobs[0]).execute(tx.connection()).await.unwrap();
        sqlx::query("INSERT INTO app.message_deletion_jobs(wid,id,bot_id,message_ids,created_at,completed_at)
            VALUES(app.current_wid(),'other','a','[]',1,2)").execute(tx.connection()).await.unwrap();
        tx.commit().await.unwrap();
        for n in 1..=15 {
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            let state=tx.apply_forget("fixture","fence",None,Some(&FixtureCleanup)).await.unwrap();
            assert_eq!(state["status"],"cleaning");
            if state["phase"]=="chat" {
                assert!(tx.pending_forget_pages().await.unwrap().is_empty());
                assert_eq!(tx.apply_forget("fixture","fence",None,Some(&FixtureCleanup)).await.unwrap()["pages"],state["pages"]);
                let protected:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.memory_pending_targets WHERE rule_id='fence')
                    AND NOT EXISTS(SELECT FROM app.memory_forget_retry)").fetch_one(tx.connection()).await.unwrap();
                assert!(protected);
                tx.commit().await.unwrap();
                break;
            }
            tx.commit().await.unwrap();
            assert!(n<15);
        }
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        sqlx::query("UPDATE app.memory_forget_rules SET chat_jobs=ARRAY['lost'] WHERE id='fence'").execute(tx.connection()).await.unwrap();
        assert_eq!(tx.pending_forget().await.unwrap(),["fence"]);
        assert_eq!(tx.apply_forget("fixture","fence",None,Some(&FixtureCleanup)).await.unwrap_err(),CoreError::Conflict);
        drop(tx);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        sqlx::query("UPDATE app.message_deletion_jobs SET completed_at=3 WHERE id=$1").bind(&jobs[0]).execute(tx.connection()).await.unwrap();
        assert_eq!(tx.pending_forget().await.unwrap(),["fence"]);
        tx.commit().await.unwrap();
        complete_rule(&store,&ctx,&fence,"fence").await;
        assert_empty(&store,&ctx).await;
    }).await;
}
