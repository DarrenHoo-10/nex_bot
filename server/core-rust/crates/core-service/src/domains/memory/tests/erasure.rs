use super::*;
use core_domain::domains::conversations::{BotModel, Change, Hooks, Pending};
use core_store::domains::memory::{JournalResult, LibraryBridge, LibraryGate, LibraryGrant};
use core_wire::domains::conversations::{Selection, Sent};
use std::time::Instant;
mod reviews;

struct Local;
#[allow(unused_variables)]
impl Hooks<PgRead, PgWrite> for Local {
    fn selection<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, Value> {
        panic!("local export needs no external hook")
    }
    fn model<'a>(&'a self, tx: &'a mut PgRead, bot: &'a str) -> Pending<'a, Option<BotModel>> {
        panic!("local export needs no external hook")
    }
    fn sync<'a>(&'a self, tx: &'a mut PgRead) -> Pending<'a, Value> {
        panic!("local export needs no external hook")
    }
    fn references<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        ids: &'a [String],
    ) -> Pending<'a, String> {
        panic!("local export needs no external hook")
    }
    fn change<'a>(&'a self, tx: &'a mut PgWrite, change: Change<'a>) -> Pending<'a, ()> {
        match change {
            Change::StopTopic("topic") => Box::pin(async { Ok(()) }),
            Change::StopTasks(ids) => {
                assert_eq!(ids, ["t1"]);
                Box::pin(async { Ok(()) })
            }
            Change::RevokeMessages { bot, ids, .. } => {
                Box::pin(async move { tx.memory_revoke_messages(bot, ids).await })
            }
            _ => panic!("unexpected chat effect"),
        }
    }
    fn destinations<'a>(&'a self, tx: &'a mut PgRead) -> Pending<'a, Vec<Value>> {
        panic!("local export needs no external hook")
    }
    fn episode<'a>(
        &'a self,
        tx: &'a mut PgRead,
        bot: &'a str,
        id: &'a str,
    ) -> Pending<'a, Option<Value>> {
        panic!("local export needs no external hook")
    }
    fn mark_topic<'a>(&'a self, tx: &'a mut PgWrite, conversation: &'a str) -> Pending<'a, bool> {
        panic!("local export needs no external hook")
    }
    fn remove_topic<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        conversation: &'a str,
    ) -> Pending<'a, Value> {
        assert_eq!((bot, conversation), ("a", "topic"));
        Box::pin(async { Ok(json!({"deleted": true})) })
    }
    fn remove_image<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        message: &'a str,
        attachment: &'a str,
    ) -> Pending<'a, Value> {
        panic!("local export needs no external hook")
    }
    fn group_execution<'a>(&'a self, tx: &'a mut PgRead, conv: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn external<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, bool> {
        panic!("local export needs no external hook")
    }
    fn external_input<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        content: &'a str,
        client: &'a str,
    ) -> Pending<'a, Sent> {
        panic!("local export needs no external hook")
    }
    fn groups<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        action: &'a str,
        selection: &'a Selection,
    ) -> Pending<'a, Value> {
        panic!("local export needs no external hook")
    }
    fn export_group<'a>(&'a self, _: &'a mut PgRead, _: &'a Selection) -> Pending<'a, Value> {
        panic!("not used")
    }
    fn copy_files<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a mut [(String, String)],
    ) -> Pending<'a, ()> {
        panic!("not used")
    }
}

use core_domain::domains::jobs as job_domain;

impl job_domain::Reader<PgRead> for Local {
    fn context<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: &'a str,
    ) -> Pending<'a, job_domain::ToolContext> {
        panic!("unexpected tool context")
    }
    fn worker_tasks<'a>(&'a self, _: &'a mut PgRead) -> Pending<'a, Vec<String>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn facts<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: &'a str,
        _: Option<&'a str>,
        _: Option<&'a str>,
    ) -> Pending<'a, job_domain::Facts> {
        Box::pin(async { Ok(Default::default()) })
    }
    fn transcript<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: &'a str,
    ) -> Pending<'a, job_domain::Transcript> {
        panic!("unexpected transcript")
    }
    fn visual<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Option<(String, Value)>> {
        panic!("unexpected visual")
    }
}

impl LibraryGate for Local {
    fn verify(&self, _: &WorkspaceContext) -> Result<LibraryGrant> {
        Ok(LibraryGrant {
            owner: OWNER.into(),
            finance: false,
            public_group: false,
        })
    }
}

#[derive(Default)]
struct Cleanup(std::sync::atomic::AtomicUsize);
impl ForgetHooks<PgWrite> for Cleanup {
    fn redact_page<'a>(
        &'a self,
        _: &'a mut PgWrite,
        page: ForgetPage<'a>,
    ) -> Reply<'a, ForgetBatch> {
        Box::pin(async move {
            assert!(page.limit > 0 && page.limit <= 24);
            assert_eq!(page.plan.tasks.len(), 2000);
            // Force a continuation in each provider. Every request carries
            // the original rule id and only the last committed cursor.
            let next = match page.after {
                "" => Some("next".into()),
                "next" => None,
                _ => panic!("unexpected provider position"),
            };
            Ok(ForgetBatch { affected: 0, next })
        })
    }
    fn verify_forget<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a ForgetPlan,
    ) -> Reply<'a, bool> {
        // A related receipt arrived behind the provider cursor. Completion
        // must wait for the provider's next successful verification.
        Box::pin(async { Ok(self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed) > 0) })
    }
}

async fn check_hidden(store: &PgStore, ctx: &WorkspaceContext, _fence: &WriteFence) {
    let reader = Reader {
        owner: OWNER,
        bot: "b",
        search_allowed: true,
        public: false,
    };
    let mut read = store.read(ctx).await.unwrap();
    assert!(matches!(
        read.memory_detail(&reader, "d1", None).await,
        Err(CoreError::Legacy { status: 404, .. })
    ));
    for pool in [Pool::Document, Pool::Message, Pool::Memory] {
        let ids = match pool {
            Pool::Document => "d1",
            Pool::Message => "m1",
            _ => "a1",
        };
        assert!(
            read.memory_rows(
                &reader,
                pool,
                &Filter {
                    ids: &[ids.into()],
                    exact: true,
                    ..Default::default()
                },
                5
            )
            .await
            .unwrap()
            .is_empty(),
            "{pool:?}"
        );
    }
    assert!(
        !json!(read.routines().await.unwrap())
            .to_string()
            .contains("清除样本")
    );
    assert!(
        !read
            .job_snapshot(&Local)
            .await
            .unwrap()
            .to_string()
            .contains("清除样本")
    );
    let context = read.memory_core(OWNER, "b").await.unwrap();
    assert!(!context.to_string().contains("清除样本"));
    let reader = LibraryBridge {
        wid: ctx.wid(),
        gate: Arc::new(Local),
    };
    assert!(
        reader
            .catalog(&mut read)
            .await
            .unwrap()
            .source
            .documents
            .is_empty()
    );
    assert_eq!(
        read.search_history("b", "entry:e1", &Local).await.unwrap(),
        json!([])
    );
    assert_eq!(
        read.search_history("b", "message:m1", &Local)
            .await
            .unwrap(),
        json!([])
    );
    drop(read);
    let mut tx = store.read(ctx).await.unwrap();
    let selection = Selection {
        bot_id: Some("b".into()),
        mode: "merged".into(),
        message_ids: vec!["m1".into()],
        ..Default::default()
    };
    assert!(matches!(
        tx.export_messages(selection, &Local).await,
        Err(CoreError::Legacy { message, .. }) if matches!(message.as_ref(),"选中的消息已变化"|"选中的消息已删除")
    ));
}

#[tokio::test]
async fn chat_withdrawal_rolls_back_with_the_rule_and_survives_replay() {
    isolated(|db|async move {
        let store=db.store().await;
        let auth=Auth(db.wid);
        let parts=Request::get("/api/memory").header("authorization","owner").body(()).unwrap().into_parts().0;
        let ctx=auth.authorize(RouteId("/api/memory"),&parts,&call()).await.unwrap();
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,r#"
            INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
            INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');
            INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq) VALUES(app.current_wid(),'b','local-owner',3);
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,title) VALUES(app.current_wid(),'chat','b','local-owner','open','旧标题');
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,objective,created_at,deadline_at,ended_at)
              VALUES(app.current_wid(),'t','b','local-owner','chat','succeeded','旧正文',1,5,2);
            INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms,task_id)
              VALUES(app.current_wid(),'m1','b','local-owner',1,'chat','user','message','src1','旧正文',1,'t'),
                    (app.current_wid(),'m2','b','local-owner',2,'chat','user','message','src2','保留消息',2,NULL)"#).await;
        let entry=JournalEntry{id:"j".into(),plan:ForgetPlan{messages:vec!["m1".into()],tasks:vec!["t".into()],..Default::default()}};
        let cleanup=Cleanup::default();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.queue_forget(&entry,Some(&Local),Some(&cleanup)).await.unwrap();
        drop(tx);
        let mut read=store.read(&ctx).await.unwrap();
        assert!(read.search_history("b","message:m1",&Local).await.unwrap().to_string().contains("旧正文"));
        drop(read);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.queue_forget(&entry,Some(&Local),Some(&cleanup)).await.unwrap();
        tx.commit().await.unwrap();
        // Existing jobs must not use the supplied hooks again.
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.replay_memory_entry(&entry,None,None).await.unwrap();
        tx.commit().await.unwrap();
        let mut read=store.read(&ctx).await.unwrap();
        assert_eq!(read.search_history("b","message:m1",&Local).await.unwrap(),json!([]));
        assert!(read.search_history("b","message:m2",&Local).await.unwrap().to_string().contains("保留消息"));
        let state:(i64,i64,i64,i64)=sqlx::query_as("SELECT
            (SELECT count(*) FROM app.memory_forgotten_tasks WHERE task_id='t'),
            (SELECT count(*) FROM app.memory_deletion_reviews WHERE bot_id='b' AND message_ids ? 'm1'),
            (SELECT count(*) FROM app.message_deletion_jobs),
            (SELECT count(*) FROM app.conversations WHERE title='旧标题')")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(state,(1,1,1,0));
    }).await;
}

#[tokio::test]
async fn large_erasure_survives_two_worker_interruptions_and_late_messages() {
    run_erasure(10_000).await;
}
#[tokio::test]
async fn fifty_thousand_message_erasure() {
    run_erasure(50_000).await;
}

async fn run_erasure(size: usize) {
    isolated(move |db|async move{
        let mut store=db.store().await;
        let auth=Auth(db.wid);
        let parts=Request::get("/api/memory").header("authorization","owner").body(()).unwrap().into_parts().0;
        let ctx=auth.authorize(RouteId("/api/memory"),&parts,&call()).await.unwrap();
        let mut fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
          INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
          INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');
          INSERT INTO app.workspace_memory_settings(wid,id,enabled) VALUES(app.current_wid(),1,1);
          INSERT INTO app.assistant_memory_settings(wid,bot_id,updated_at) VALUES(app.current_wid(),'b',1);
          INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq) VALUES(app.current_wid(),'b','local-owner',10001);
          INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'chat','b','local-owner','open');
          INSERT INTO app.assistant_core_memory VALUES(app.current_wid(),'bot','b','{\"topics\":[{\"title\":\"清除样本\",\"line\":\"旧记录\",\"ref\":\"memory:d1\"}]}',1,1)").await;
        for n in (1..=2000).step_by(50){
            if n%500==1 {store.renew(&ctx,&fence).await.unwrap();}
            db.seed(&store,&ctx,&fence,&format!(r#"
                INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,objective,result_summary,created_at,deadline_at,ended_at)
                    SELECT app.current_wid(),'t'||i,'b','local-owner','chat',CASE WHEN i=1 THEN 'running' ELSE 'succeeded' END,'清除样本','清除样本',1,3,CASE WHEN i<>1 THEN 2 END FROM generate_series({n},{end}) i;
                INSERT INTO app.assistant_memories(wid,id,bot_id,kind,title,content,refs_json,created_at,updated_at)
                    SELECT app.current_wid(),'a'||i,'b','fact','清除样本','正文',jsonb_build_array(jsonb_build_object('id','m'||i,'hash',encode(sha256(convert_to('清除样本','UTF8')),'hex')))::text,i,i
                     FROM generate_series({n},{end}) i;
                INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at)
                    SELECT app.current_wid(),'d'||i,'personal','local-owner','workspace','题目','d'||i,repeat('d',64),'{{}}','active',i,i
                     FROM generate_series({n},{end}) i WHERE i<=1000;
                INSERT INTO app.memory_content SELECT app.current_wid(),'d'||i,'清除样本'||CASE WHEN i%2=0 THEN repeat('字',396) ELSE repeat('x',4084) END FROM generate_series({n},{end}) i WHERE i<=1000;
                INSERT INTO app.memory_document_versions SELECT app.current_wid(),'d'||i,1,'清除样本','题目',repeat('d',64) FROM generate_series({n},{end}) i WHERE i<=1000;"#,end=n+49)).await;
        }
        db.seed(&store,&ctx,&fence,r#"INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'z','local-owner','active');
          INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq) VALUES(app.current_wid(),'z','local-owner',1);
          INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'unrelated','z','local-owner','open');
          INSERT INTO app.workspace_memories(wid,id,workspace_id,owner_user_id,scope,kind,title,content,content_hash,created_at,updated_at)
            SELECT app.current_wid(),'note'||i,'personal','local-owner','workspace','fact','清除样本',repeat('字',400),repeat('0',64),i,i FROM generate_series(1,32) i;
          INSERT INTO app.memory_vectors SELECT app.current_wid(),'memory','a'||i,'dense',1536,decode(repeat('0000803f',1536),'hex'),repeat('d',64),1 FROM generate_series(1,100) i;
          UPDATE app.assistant_memories SET kind='topic' WHERE id IN (SELECT 'a'||i FROM generate_series(1,20) i);
          INSERT INTO app.assistant_topics(wid,topic_id,bot_id,summary,owner) SELECT app.current_wid(),'a'||i,'b','清除样本','bot' FROM generate_series(1,20) i;
          INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at)
            VALUES(app.current_wid(),'r2','t2','personal','local-owner','chat','b','session',1,'host','model',1,'m','ended',1,2);
          INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
            VALUES(app.current_wid(),'call','t2','r2','personal','local-owner','chat','b','session','e','provider','routine.save','1','memory','x','{"text":"清除样本"}','{}',repeat('a',64),'ready',1);
          UPDATE app.inbox SET next_seq=60001 WHERE bot_id='b'"#).await;
        for n in (1..=size).step_by(100) {
            if n%500==1 {store.renew(&ctx,&fence).await.unwrap();}
            db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms,task_id)
              SELECT app.current_wid(),'m'||i,'b','local-owner',i,'chat','user','message','source'||i,'清除样本'||CASE WHEN i%2=0 THEN repeat('字',396) ELSE repeat('x',4084) END,i,'t'||((i-1)%2000+1)
              FROM generate_series({n},{end}) i",end=n+99)).await;
        }
        db.seed(&store,&ctx,&fence,r#"INSERT INTO app.session_event(wid,conversation_id,seq,event_id,schema_version,kind,payload,created_ms)
            VALUES(app.current_wid(),'chat',0,'start',1,'session_start','{"model":"model"}',0);
          INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms,source_ref)
            VALUES(app.current_wid(),'chat',1,'answer','start',1,'assistant','{"content":[{"type":"text","text":"清除样本"}]}',1,'message:m1'),
                  (app.current_wid(),'chat',2,'e1','answer',1,'summary','{"from":1,"through":1,"content":[{"type":"text","text":"清除样本"}]}',2,NULL);
          INSERT INTO app.session_branch VALUES(app.current_wid(),'chat','main','start','e1');
          INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,summary_id,model,pending_input_ids)
            VALUES(app.current_wid(),'chat',2,'e1','e1','model','{}');
          INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind)
            VALUES(app.current_wid(),'routine','b','清除样本','清除样本','interval',600000,'UTC',0,NULL,1,1,'monitor');
          INSERT INTO app.routine_origins VALUES(app.current_wid(),'routine','t2');
          INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,title,brief_json,source_key,created_at)
            VALUES(app.current_wid(),'job','b','chat','清除样本','{}','test',1);
          INSERT INTO app.agent_job_reports(wid,id,job_id,task_id,state,summary,automatic,message_id,created_at)
            VALUES(app.current_wid(),'report','job','t2','ready','清除样本',1,'m2',1)"#).await;
        sqlx::query("ANALYZE app.tasks,app.message,app.assistant_memories,app.memory_documents,app.memory_content,app.memory_document_versions")
            .execute(&db.admin).await.unwrap();
        store.renew(&ctx,&fence).await.unwrap();
        let folder=std::env::temp_dir().join(format!("d27-pages-{}",Uuid::new_v4()));
        tokio::fs::create_dir(&folder).await.unwrap();
        let cfg=config(folder.join("journal"));
        let mut before=store.read(&ctx).await.unwrap();
        assert!(json!(before.routines().await.unwrap()).to_string().contains("清除样本"));
        assert!(before.job_snapshot(&Local).await.unwrap().to_string().contains("清除样本"));
        drop(before);
        let baseline=read_cost(&store,&ctx).await;
        let mut selector=json!({"botId":"b","query":"清除样本"});
        let started=Instant::now();
        let mut durations=Vec::new();
        let plan=store.read(&ctx).await.unwrap().memory_preview(OWNER,&selector).await.unwrap();
        eprintln!("D27 preview size={size} ms={:.2}",started.elapsed().as_secs_f64()*1000.);
        assert_eq!((plan.messages.len(),plan.tasks.len(),plan.documents.len()),(size,2000,1000));
        selector["revision"]=json!(plan.revision);
        // Preview and the confirmed request are separate client calls.
        // The fixture has no background lease renewal worker.
        store.renew(&ctx,&fence).await.unwrap();
        let review=store.read(&ctx).await.unwrap().review_forget(OWNER,&selector).await.unwrap();
        let entry=review.entry().clone();
        let guard=cfg.journal_state.publisher.clone().lock_owned().await;
        let temp=background::prepare(&cfg,&vec![entry.clone()]).await.unwrap();
        let start=Instant::now();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let cleanup=Cleanup::default();
        tx.stage_reviewed_forget(&review,Some(&Local),Some(&cleanup)).await.unwrap();
        tx.commit().await.unwrap();
        durations.push(start.elapsed());
        let (guard,published)=background::publish(&cfg,guard,temp).await.unwrap();
        assert!(published);
        let start=Instant::now();
        store.register_result(&ctx,&fence,&JournalResult::Published(std::slice::from_ref(&entry))).await.unwrap();
        durations.push(start.elapsed());
        drop(guard);
        eprintln!("D27 erasure barrier {:?}",started.elapsed());
        check_hidden(&store,&ctx,&fence).await;
        db.seed(&store,&ctx,&fence,r#"INSERT INTO app.maintenance_runs(wid,id,conversation_id,bot_id,runtime_session_id,model_id,reason,status,estimate,started_at)
            VALUES(app.current_wid(),'new-run','chat','b','session','model','digest','active',0,10);
            INSERT INTO app.run_lease(wid,conversation_id,run_id,generation,runtime_id,owner_epoch,checkpoint_id,through,deadline_ms,created_ms)
            SELECT app.current_wid(),'chat','new-run',2,'session',1,branch_head,through,9007199254740991,10
            FROM app.session_checkpoint WHERE conversation_id='chat' ORDER BY through DESC LIMIT 1"#).await;
        check_runtime(&store,&ctx).await;
        db.seed(&store,&ctx,&fence,"DELETE FROM app.run_lease WHERE run_id='new-run'; DELETE FROM app.maintenance_runs WHERE id='new-run'").await;
        let pending=read_cost(&store,&ctx).await;
        eprintln!("D27 read size={size} median_ms (document, note, message, memory) idle={baseline:?} pending={pending:?}");
        let mut interrupted=0;
        let mut late=false;
        let mut reads=1;
        let mut committed=0;
        let mut peak=(Duration::ZERO,String::new());
        let mut writers=0;
        let mut last_phase=json!("stop");
        loop {
            assert!(committed<5000,"did not converge");
            if committed%10==0 {store.renew(&ctx,&fence).await.unwrap();}
            let start=Instant::now();
            let concurrent=committed==1 || (committed>1 && committed!=100 && committed%20==0);
            let execute=async {
                let mut tx=store.write(&ctx,&fence).await.unwrap();
                let state=tx.apply_forget(OWNER,&entry.id,Some(&Local),Some(&cleanup)).await.unwrap_or_else(|e|panic!("page {committed}, phase {last_phase}, elapsed {:?}: {e:?}", start.elapsed()));
                if concurrent {
                    tx.commit().await.unwrap();
                    (None,state,start.elapsed())
                }else{(Some(tx),state,start.elapsed())}
            };
            let traffic=async {
                if !concurrent {return;}
                if committed==1 {
                    db.seed(&store,&ctx,&fence,r#"DO $$ BEGIN
                      IF (SELECT rolsuper FROM pg_roles WHERE rolname=current_user) THEN RAISE EXCEPTION 'runtime required'; END IF;
                      UPDATE app.tasks SET status='cancelled',ended_at=50 WHERE id='t1' AND status='cancelling' AND run_generation=1;
                      IF NOT FOUND THEN RAISE EXCEPTION 'settlement lost'; END IF;
                      INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
                       VALUES(app.current_wid(),'fresh-task','b','local-owner','chat','running',100,300);
                      INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms,task_id)
                       VALUES(app.current_wid(),'fresh','b','local-owner',60001,'chat','user','message','fresh','新内容',60001,'fresh-task');
                    END $$"#).await;
                }
                for j in 1..=3 {
                    let seq=committed*10+j;
                    db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms)
                        VALUES(app.current_wid(),'z{seq}','z','local-owner',{seq},'unrelated','user','message','z{seq}','无关写入',{seq}) RETURNING id")).await;
                }
            };
            let ((tx,state,elapsed),())=tokio::join!(execute,traffic);
            if concurrent {writers+=3;}
            if (committed==5 && interrupted==0) || (committed==100 && interrupted==1) {
                // Stop the worker after mutations and checkpoint update but
                // before COMMIT. Its transaction must roll back as a unit.
                let worker=tokio::spawn(async move {
                    std::future::pending::<()>().await;
                    tx.unwrap().commit().await
                });
                worker.abort();
                assert!(matches!(worker.await,Err(e) if e.is_cancelled()));
                durations.push(start.elapsed());
                interrupted+=1;
                // A new boot cannot reuse its predecessor's fencing token.
                sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1")
                    .bind(db.wid).execute(&db.admin).await.unwrap();
                store=db.fresh_store().await;
                fence=ctx.claim(&store,&call()).await.unwrap();
                let current:i64=sqlx::query_scalar("SELECT pages FROM app.memory_erasure_progress WHERE rule_id=$1")
                    .bind(&entry.id).fetch_one(&db.admin).await.unwrap();
                assert_eq!(current,committed);
                check_hidden(&store,&ctx,&fence).await;
                reads+=1;
                continue
            }
            let duration=if let Some(tx)=tx{tx.commit().await.unwrap();start.elapsed()}else{elapsed};
            if duration>Duration::from_millis(250){eprintln!("D27 slow size={size} page={committed} phase={last_phase} time={duration:?}");}
            if duration>peak.0 {peak=(duration,last_phase.to_string());}
            last_phase=state["phase"].clone();
            // The old D07 finishes synchronously. On paged D07 let its
            // independent worker finish before D27's terminal verification.
            if state["phase"]=="chat" {
                drain_chat(&store,&ctx,&fence).await;
            }
            durations.push(duration);
            committed+=1;
            if committed==1 {
                // The acknowledgement of the first commit was lost. The
                // failure handler has the old page number and must be a no-op.
                let start=Instant::now();
                let mut tx=store.write(&ctx,&fence).await.unwrap();
                tx.defer_forget_page(&entry.id,0,&CoreError::Busy).await.unwrap();
                assert_eq!(tx.pending_forget_pages().await.unwrap(),[(entry.id.clone(),1)]);
                tx.commit().await.unwrap();
                durations.push(start.elapsed());
            }
            if committed%50==0 {eprintln!("D27 erasure pages={committed} phase={}",state["phase"]);}
            if state["status"]=="completed"{break}
            if !late && committed==6 {
                late=true;
                // A new run in the same conversation can also settle while
                // erasure is still pending. Then simulate a late old write.
                db.seed(&store,&ctx,&fence,"DO $$ BEGIN
                    UPDATE app.tasks SET status='succeeded',ended_at=200 WHERE id='fresh-task' AND status='running';
                    IF NOT FOUND THEN RAISE EXCEPTION 'fresh task lost'; END IF;
                END $$").await;
                let write=db.seed(&store,&ctx,&fence,"INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms,task_id)
                    VALUES(app.current_wid(),'0-late','b','local-owner',60002,'chat','user','message','late','清除样本',10001,'t1'),
                          (app.current_wid(),'new','b','local-owner',60003,'chat','user','message','new','新内容',10002,NULL)");
                tokio::join!(write,check_hidden(&store,&ctx,&fence));
                reads+=1;
                let mut read=store.read(&ctx).await.unwrap();
                let r=Reader{owner:OWNER,bot:"b",search_allowed:true,public:false};
                let hits=read.memory_rows(&r,Pool::Message,&Filter::default(),10).await.unwrap();
                assert_eq!(hits.iter().map(|r|r.id.as_str()).collect::<Vec<_>>(),["fresh","new"]);
            }
        }
        let longest=durations.iter().max().unwrap();
        eprintln!("D27 pages size={size} unrelated_writes={writers} cleanup_max={peak:?}");
        assert!(writers>6);
        eprintln!("D27 erasure total_ms={} transactions={} committed_pages={committed} longest_ms={:.2} interruptions={interrupted} checks={reads}",started.elapsed().as_millis(),durations.len(),longest.as_secs_f64()*1000.);
        assert!(*longest<Duration::from_secs(2));
        assert_eq!((interrupted,late,reads),(2,true,4));
        assert_eq!(cleanup.0.load(std::sync::atomic::Ordering::Relaxed),2);
        let totals:(i64,i64,i64,i64,i64,i64,i64)=sqlx::query_as("SELECT
           (SELECT count(*) FROM app.message WHERE content='[已遗忘]'),
           (SELECT count(*) FROM app.tasks WHERE objective='[已遗忘]' AND result_summary IS NULL),
           (SELECT count(*) FROM app.assistant_memories),
           (SELECT count(*) FROM app.memory_content WHERE content<>''),
           (SELECT count(*) FROM app.memory_document_versions WHERE content<>''),
           (SELECT count(*) FROM app.memory_erasure_progress),
           (SELECT count(*) FROM app.memory_forget_rules WHERE status='completed')").fetch_one(&db.admin).await.unwrap();
        assert_eq!(totals,(size as i64+1,2000,0,0,0,0,1));
        let stopped:(String,i64)=sqlx::query_as("SELECT status,run_generation FROM app.tasks WHERE id='t1'")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(stopped,("cancelled".into(),1));
        db.seed(&store,&ctx,&fence,"DO $$ BEGIN
            IF EXISTS(SELECT FROM app.memory_pending_targets) OR EXISTS(SELECT FROM app.memory_vectors)
                OR EXISTS(SELECT FROM app.assistant_topics) OR EXISTS(SELECT FROM app.workspace_memories WHERE content<>'')
                OR EXISTS(SELECT FROM app.tool_calls WHERE arguments_json<>'{}')
                OR EXISTS(SELECT FROM app.session_event WHERE payload::text LIKE '%清除样本%')
                OR EXISTS(SELECT FROM app.agent_routines WHERE prompt='清除样本')
                OR EXISTS(SELECT FROM app.agent_job_reports WHERE summary='清除样本')
                OR EXISTS(SELECT FROM app.agent_jobs WHERE title='清除样本') THEN RAISE EXCEPTION 'leftover material'; END IF;
        END $$").await;
        tokio::fs::remove_file(&cfg.journal).await.unwrap();
        tokio::fs::remove_dir(folder).await.unwrap();
    }).await;
}

async fn read_cost(store: &PgStore, ctx: &WorkspaceContext) -> Vec<f64> {
    let reader = Reader {
        owner: OWNER,
        bot: "b",
        search_allowed: true,
        public: false,
    };
    let mut medians = vec![];
    for (pool, id) in [
        (Pool::Document, "d1"),
        (Pool::Note, "note1"),
        (Pool::Message, "m1"),
        (Pool::Memory, "a1"),
    ] {
        let mut times = vec![];
        for _ in 0..5 {
            let mut read = store.read(ctx).await.unwrap();
            let start = Instant::now();
            read.memory_rows(
                &reader,
                pool,
                &Filter {
                    ids: &[id.into()],
                    exact: true,
                    ..Default::default()
                },
                5,
            )
            .await
            .unwrap();
            times.push(start.elapsed());
        }
        times.sort();
        medians.push(times[2].as_secs_f64() * 1000.);
    }
    medians
}

async fn drain_chat(store: &PgStore, ctx: &WorkspaceContext, fence: &WriteFence) {
    let mut n = 0;
    loop {
        if n % 10 == 0 {
            store.renew(ctx, fence).await.unwrap();
        }
        let mut tx = store.write(ctx, fence).await.unwrap();
        let more = tx.drain_erasure().await.unwrap();
        tx.commit().await.unwrap();
        if !more {
            break;
        }
        n += 1;
        assert!(n < 3000);
    }
    eprintln!("D07 pages={n}");
}

async fn check_runtime(store: &PgStore, ctx: &WorkspaceContext) {
    use core_domain::domains::runtime::Run;
    use core_wire::runner::v1::{ApiProtocol, AuthScheme, Mode, StartRun};
    let run = Run {
        id: "new-run".into(),
        generation: 2,
        task: None,
        bot: "b".into(),
        conversation: "chat".into(),
        runtime: "session".into(),
        deadline: 9007199254740991,
        through: 3,
    };
    let start = StartRun {
        conversation_id: "chat".into(),
        task_id: None,
        mode: Mode::Maintain,
        maintain_reason: None,
        task_input_ids: vec![],
        inputs: vec![],
        tools: vec![],
        api_protocol: ApiProtocol::OpenaiCompletions,
        auth_scheme: AuthScheme::Bearer,
        policy_ref: "test".into(),
        provider: "test".into(),
        endpoint: "".into(),
        model: "model".into(),
        system_prompt: "".into(),
        volatile_prompt: "".into(),
        context_window: 4096,
        max_output_tokens: 256,
        reasoning: None,
        image_input: false,
        context_budget: None,
        calibration: None,
        calibration_trusted: false,
        blocked_ranges: vec![],
        opening_gap: None,
        prepared_handover: None,
        compaction_state: None,
        handover_idle_timeout_ms: None,
        handover_total_timeout_ms: None,
        handover_extended_timeout_ms: None,
        restrict_private_network: true,
        allowed_private_model_hosts: vec![],
        committed_through: 3,
        deadline: 9007199254740991,
    };
    let spec = store
        .read(ctx)
        .await
        .unwrap()
        .load_run(&run, start)
        .await
        .unwrap();
    assert!(!json!(spec.history.events).to_string().contains("清除样本"));
    assert_eq!(spec.history.checkpoint.through, 3);
}
