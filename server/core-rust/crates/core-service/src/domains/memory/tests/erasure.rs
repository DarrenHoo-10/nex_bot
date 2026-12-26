use super::*;
use core_domain::domains::conversations::{BotModel, Change, Hooks, Pending};
use core_store::domains::memory::{JournalResult, LibraryBridge, LibraryGate, LibraryGrant};
use core_wire::domains::conversations::{Selection, Sent};
use std::time::Instant;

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
            Change::StopTasks(ids) => {
                assert_eq!(ids, ["t1"]);
                Box::pin(async { Ok(()) })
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
        panic!("local export needs no external hook")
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
        panic!("local export needs no external hook")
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
        Box::pin(async { Err(core_domain::CoreError::MissingService) })
    }
    fn copy_files<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a mut [(String, String)],
    ) -> Pending<'a, ()> {
        Box::pin(async { Err(core_domain::CoreError::MissingService) })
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
    fn redact_routine_receipts<'a>(&'a self, _: &'a mut PgWrite, _: &'a [String]) -> Reply<'a, ()> {
        panic!("unbounded hook")
    }
    fn redact_job_receipts<'a>(&'a self, _: &'a mut PgWrite, _: &'a [String]) -> Reply<'a, ()> {
        panic!("unbounded hook")
    }
    fn redact_related<'a>(&'a self, _: &'a mut PgWrite, _: &'a ForgetPlan) -> Reply<'a, ()> {
        panic!("unbounded hook")
    }
}

async fn check_hidden(store: &PgStore, ctx: &WorkspaceContext, fence: &WriteFence) {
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
    let mut tx = store.write(ctx, fence).await.unwrap();
    let selection = Selection {
        bot_id: Some("b".into()),
        mode: "merged".into(),
        message_ids: vec!["m1".into()],
        ..Default::default()
    };
    assert!(matches!(
        tx.message_action("export", selection, &Local).await,
        Err(CoreError::Legacy { message, .. }) if message == "选中的消息已变化"
    ));
}

#[tokio::test]
async fn large_erasure_survives_two_worker_interruptions_and_late_messages() {
    isolated(|db|async move{
        let mut store=db.store().await;
        let auth=Auth(db.wid);
        let parts=Request::get("/api/memory").header("authorization","owner").body(()).unwrap().into_parts().0;
        let ctx=auth.authorize(RouteId("/api/memory"),&parts,&call()).await.unwrap();
        let mut fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
          INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
          INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');
          INSERT INTO app.workspace_memory_settings(wid,id,enabled) VALUES(app.current_wid(),1,1);
          INSERT INTO app.assistant_memory_settings(wid,bot_id,enabled,updated_at) VALUES(app.current_wid(),'b',1,1);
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
                INSERT INTO app.memory_content SELECT app.current_wid(),'d'||i,'清除样本' FROM generate_series({n},{end}) i WHERE i<=1000;
                INSERT INTO app.memory_document_versions SELECT app.current_wid(),'d'||i,1,'清除样本','题目',repeat('d',64) FROM generate_series({n},{end}) i WHERE i<=1000;"#,end=n+49)).await;
        }
        for n in (1..=10000).step_by(100) {
            if n%500==1 {store.renew(&ctx,&fence).await.unwrap();}
            db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms,task_id)
              SELECT app.current_wid(),'m'||i,'b','local-owner',i,'chat','user','message','source'||i,'清除样本',i,'t'||((i-1)/5+1)
              FROM generate_series({n},{end}) i",end=n+99)).await;
        }
        db.seed(&store,&ctx,&fence,r#"INSERT INTO app.session_event(wid,conversation_id,seq,event_id,schema_version,kind,payload,created_ms)
            VALUES(app.current_wid(),'chat',1,'e1',1,'summary','{"summary":"清除样本"}',1)"#).await;
        sqlx::query("ANALYZE app.tasks,app.message,app.assistant_memories,app.memory_documents,app.memory_content,app.memory_document_versions")
            .execute(&db.admin).await.unwrap();
        store.renew(&ctx,&fence).await.unwrap();
        let folder=std::env::temp_dir().join(format!("d27-pages-{}",Uuid::new_v4()));
        tokio::fs::create_dir(&folder).await.unwrap();
        let cfg=config(folder.join("journal"));
        let mut selector=json!({"botId":"b","query":"清除样本"});
        let started=Instant::now();
        let mut durations=Vec::new();
        let plan=store.read(&ctx).await.unwrap().memory_preview(OWNER,&selector).await.unwrap();
        assert_eq!((plan.messages.len(),plan.tasks.len(),plan.documents.len()),(10000,2000,1000));
        selector["revision"]=json!(plan.revision);
        let entry=JournalEntry{id:Uuid::new_v4().to_string(),plan};
        let guard=cfg.journal_state.publisher.clone().lock_owned().await;
        let temp=background::prepare(&cfg,&vec![entry.clone()]).await.unwrap();
        let start=Instant::now();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.prepare_memory_intent(OWNER,&selector,&entry).await.unwrap();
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
        let cleanup=Cleanup::default();
        let mut interrupted=0;
        let mut late=false;
        let mut reads=1;
        let mut committed=0;
        loop {
            assert!(committed<1000,"did not converge");
            if committed%10==0 {store.renew(&ctx,&fence).await.unwrap();}
            let start=Instant::now();
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            let state=tx.apply_forget(OWNER,&entry.id,Some(&Local),Some(&cleanup)).await.unwrap_or_else(|e|panic!("page {committed}: {e:?}"));
            if (committed==5 && interrupted==0) || (committed==100 && interrupted==1) {
                // Stop the worker after mutations and checkpoint update but
                // before COMMIT. Its transaction must roll back as a unit.
                let worker=tokio::spawn(async move {
                    std::future::pending::<()>().await;
                    tx.commit().await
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
            tx.commit().await.unwrap();
            durations.push(start.elapsed());
            committed+=1;
            if committed==1 {
                // The acknowledgement of the first commit was lost. The
                // failure handler has the old page number and must be a no-op.
                let start=Instant::now();
                let mut tx=store.write(&ctx,&fence).await.unwrap();
                tx.defer_forget_page(&entry.id,0).await.unwrap();
                assert_eq!(tx.pending_forget_pages().await.unwrap(),[(entry.id.clone(),1)]);
                tx.commit().await.unwrap();
                durations.push(start.elapsed());
            }
            if committed%50==0 {eprintln!("D27 erasure pages={committed} phase={}",state["phase"]);}
            if state["status"]=="completed"{break}
            if !late && state["phase"]=="message" {
                late=true;
                // Sort the late arrival before the committed cursor. A
                // second fresh message from this bot is outside the rule.
                let write=db.seed(&store,&ctx,&fence,"INSERT INTO app.message(wid,id,bot_id,owner_id,seq,conversation_id,role,kind,source_key,content,created_ms,task_id)
                    VALUES(app.current_wid(),'0-late','b','local-owner',10001,'chat','user','message','late','清除样本',10001,'t1'),
                          (app.current_wid(),'new','b','local-owner',10002,'chat','user','message','new','新内容',10002,NULL)");
                tokio::join!(write,check_hidden(&store,&ctx,&fence));
                reads+=1;
                let mut read=store.read(&ctx).await.unwrap();
                let r=Reader{owner:OWNER,bot:"b",search_allowed:true,public:false};
                let hits=read.memory_rows(&r,Pool::Message,&Filter::default(),10).await.unwrap();
                assert_eq!(hits.iter().map(|r|r.id.as_str()).collect::<Vec<_>>(),["new"]);
            }
        }
        let longest=durations.iter().max().unwrap();
        eprintln!("D27 erasure total_ms={} transactions={} committed_pages={committed} longest_ms={:.2} interruptions={interrupted} checks={reads}",started.elapsed().as_millis(),durations.len(),longest.as_secs_f64()*1000.);
        assert!(*longest<Duration::from_secs(2));
        assert_eq!((interrupted,late,reads),(2,true,4));
        assert_eq!(cleanup.0.load(std::sync::atomic::Ordering::Relaxed),2);
        let totals:(i64,i64,i64,i64,i64,i64,i64)=sqlx::query_as("SELECT
           (SELECT count(*) FROM app.message WHERE content='[已遗忘]'),
           (SELECT count(*) FROM app.tasks WHERE objective='[已遗忘]' AND result_summary='[已遗忘]'),
           (SELECT count(*) FROM app.assistant_memories),
           (SELECT count(*) FROM app.memory_content WHERE content<>''),
           (SELECT count(*) FROM app.memory_document_versions WHERE content<>''),
           (SELECT count(*) FROM app.memory_erasure_progress),
           (SELECT count(*) FROM app.memory_forget_rules WHERE status='completed')").fetch_one(&db.admin).await.unwrap();
        assert_eq!(totals,(10001,2000,0,0,0,0,1));
        let stopped:(String,i64)=sqlx::query_as("SELECT status,run_generation FROM app.tasks WHERE id='t1'")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(stopped,("cancelling".into(),1));
        tokio::fs::remove_file(&cfg.journal).await.unwrap();
        tokio::fs::remove_dir(folder).await.unwrap();
    }).await;
}
