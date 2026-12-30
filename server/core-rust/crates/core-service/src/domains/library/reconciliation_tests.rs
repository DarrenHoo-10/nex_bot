use super::*;
use crate::http::jobs::{Phase, Run};
use core_store::postgres::fixture::Database;
use work::Flight;

#[tokio::test]
async fn unreachable_receipt_does_not_block_another_serial_folder() {
    isolated(|db:Database|async move{
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())").await;
        let model=Model::default();
        let m=Memory::default();
        let state=command_tests::app(db.wid,store.clone(),&m).with_service(Workers(Box::new(model.clone())));
        let scheduler=JOBS.iter().find(|j|j.name=="library.matters").unwrap().run;
        let run=||Run{state:state.clone(),context:ctx.clone(),fence:fence.clone(),phase:Phase::Recover,stop:CancellationToken::new()};
        scheduler(run()).await.unwrap();
        let read=||sqlx::query_as::<_,(i64,Value)>("SELECT next_at,inflight FROM app.matter_state WHERE project_key='repo'").fetch_one(&db.admin);
        let (first,f)=read().await.unwrap();
        assert_eq!(first,f["started"].as_i64().unwrap()+30_000);
        scheduler(run()).await.unwrap();
        assert_eq!(model.lookups.load(Ordering::SeqCst),0);
        model.second.store(true,Ordering::SeqCst);
        model.unavailable.store(true,Ordering::SeqCst);
        db.seed(&store,&ctx,&fence,"UPDATE app.matter_state SET next_at=0").await;
        scheduler(run()).await.unwrap();
        let (due,waiting)=read().await.unwrap();
        assert!(due>=first+30_000);
        assert_eq!(waiting["key"],f["key"]);
        assert_eq!(model.lookups.load(Ordering::SeqCst),1);
        assert_eq!(model.inbox.load(Ordering::SeqCst),2);
        assert_eq!(model.model.load(Ordering::SeqCst),1);
        let covered:i64=sqlx::query_scalar("SELECT covered_until FROM app.matter_state WHERE project_key='z-other'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(covered,123);
        model.unavailable.store(false,Ordering::SeqCst);
        model.error.store(true,Ordering::SeqCst);
        db.seed(&store,&ctx,&fence,"UPDATE app.matter_state SET next_at=0,inflight=jsonb_set(inflight,'{polls}','16') WHERE project_key='repo'").await;
        scheduler(run()).await.unwrap();
        assert_eq!(read().await.unwrap().0,i64::MAX);
        scheduler(run()).await.unwrap();
        assert_eq!(model.lookups.load(Ordering::SeqCst),2);
        assert_eq!(model.model.load(Ordering::SeqCst),1);
    }).await;
}

#[tokio::test]
async fn owner_closes_only_the_selected_uncertain_request_and_late_receipt_is_ignored() {
    isolated(|db:Database|async move{
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        let m=Memory::default();
        let writer=http::router(&[ROUTES],command_tests::app(db.wid,store.clone(),&m));
        let shadow=http::router(&[ROUTES],command_tests::app(db.wid,db.shadow_store().await,&m));
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
          INSERT INTO app.matter_sorting(wid,id,since,failures,next_at) VALUES(app.current_wid(),1,100,0,0);
          INSERT INTO app.library_drafts(wid,chapter_id,fingerprint,failures,next_at) VALUES(app.current_wid(),'c','f',0,0)").await;
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        let mut f=Flight{key:hash("first"),started:1,end:(47,"t".into()),..Default::default()};
        f.park();
        tx.library_folders(&[("missing".into(),"b".into()),("other".into(),"c".into())],&(0,String::new()),1).await.unwrap();
        tx.library_save_flight(Some("missing"),&f).await.unwrap();
        f.key=hash("other");
        tx.library_save_flight(Some("other"),&f).await.unwrap();
        f.key=hash("sort");
        f.end=(100,"p9".into());
        f.pages.push(work::PageRef::new(&Page{id:"p9".into(),..Default::default()},"repo",false));
        tx.library_defer_sort(&mut f,1).await.unwrap();
        tx.commit().await.unwrap();
        db.seed(&store,&ctx,&fence,&format!("UPDATE app.library_drafts SET next_at={},inflight='{}',review_cipher='fixture'",i64::MAX,json!(Flight{key:hash("review"),unknown:true,started:1,..Default::default()}))).await;
        let key=hash("first");
        let close=|k:&str|json!({"key":k,"confirmed":true});
        assert_eq!(send(&shadow,"member","/unknown",Value::Null).await.0,403);
        assert_eq!(send(&writer,"member","/close-unknown",close(&key)).await.0,403);
        let (code,list)=send(&shadow,"owner","/unknown",Value::Null).await;
        assert_eq!(code,200,"{list}");
        assert_eq!(array(&list["items"]).len(),4);
        assert!(!list.to_string().contains("fixture"));
        assert_eq!(send(&writer,"owner","/close-unknown",json!({"key":key})).await.0,400);
        assert_eq!(send(&writer,"owner","/close-unknown",close(&hash("wrong"))).await.0,404);
        for k in [&key,&key,&hash("review"),&hash("sort")]{
            let (code,body)=send(&writer,"owner","/close-unknown",close(k)).await;
            assert_eq!(code,200,"{body}");
        }
        let (_,list)=send(&shadow,"owner","/unknown",Value::Null).await;
        assert_eq!(array(&list["items"]).len(),1);
        assert_eq!(list["items"][0]["key"],hash("other"));
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        assert!(!tx.library_reconciled(&key).await.unwrap());
        assert!(!tx.library_reconciled(&hash("sort")).await.unwrap());
        assert!(!tx.library_reconciled(&hash("review")).await.unwrap());
        tx.commit().await.unwrap();
        let saved:(i64,i64,String,String,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.library_closed),
          (SELECT covered_until FROM app.matter_state WHERE project_key='missing'),
          (SELECT page_cursor FROM app.matter_sorting),(SELECT review_cipher FROM app.library_drafts),
          (SELECT count(*) FROM app.library_sort_wait)").fetch_one(&db.admin).await.unwrap();
        assert_eq!(saved,(3,47,"p9".into(),String::new(),0));
    }).await;
}

#[tokio::test]
async fn pending_regroup_does_not_hold_the_next_range() {
    isolated(|db:Database|async move{
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
           INSERT INTO app.matter_sorting(wid,id,since,failures,next_at) VALUES(app.current_wid(),1,100,0,0);
           INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
           VALUES(app.current_wid(),'src','w','local-owner','src','事项 · src','','workspace','active',1,1,1,'src');
           INSERT INTO app.matter_pages SELECT app.current_wid(),'p'||lpad(n::text,3,'0'),'src','[]','',false,1,'[]','[]',1,'{}',1 FROM generate_series(1,151)n;").await;
        let m=Memory::default();
        m.0.lock().unwrap().extend((1..=151).map(|i|("src".into(),Page{id:format!("p{i:03}"),version:1,slug:format!("item-{i}"),title:format!("测试{i}"),content:"示例".into(),..Default::default()})));
        let model=Model::default();
        model.pending.store(true,Ordering::SeqCst);
        let workers=Workers(Box::new(model.clone()));
        let svc=command_tests::app(db.wid,store.clone(),&m).service::<Services>().unwrap();
        for pass in 0..3{
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            tx.ensure_library_settings().await.unwrap();
            let mut inv=tx.library_projects(&m).await.unwrap();
            inv.source.compose_bot=Some("b".into());
            regroup::regroup(&mut tx,&svc,&workers,&mut inv,200+pass).await.unwrap();
            tx.commit().await.unwrap();
        }
        let ranges:Vec<(String,i32)>=sqlx::query_as("SELECT inflight#>>'{end,1}',jsonb_array_length(inflight->'pages') FROM app.library_sort_wait ORDER BY 1").fetch_all(&db.admin).await.unwrap();
        assert_eq!(ranges,vec![("p150".into(),150),("p151".into(),1)]);
        assert_eq!(model.inbox.load(Ordering::SeqCst),2);
        assert_eq!(model.lookups.load(Ordering::SeqCst),0);
    }).await;
}

#[tokio::test]
async fn compose_and_review_recover_without_resubmission() {
    isolated(|db: Database| async move {
        let ctx = trusted(db.wid, "JOB", "/recovery").await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let m = Memory::default();
        let svc = command_tests::app(db.wid, store.clone(), &m)
            .service::<Services>()
            .unwrap();
        let model = Model::default();
        let workers = Workers(Box::new(model.clone()));
        let chapter = shelf::Chapter {
            id: "ch".into(),
            title: "示例".into(),
            sources: vec![
                json!({"id":"a","content":"甲"}),
                json!({"id":"b","content":"乙"}),
            ],
            material: json!({"composeBot":"b","item":{"kind":"topic","id":"memory:example"}}),
            paragraphs: vec![],
            fingerprint: "f".into(),
            meta: json!({}),
        };
        let draft = json!({"sections":[{"paragraphs":[{"text":"合成草稿","refs":[1,2]}]}]});
        let mut saved = String::new();
        for pass in 0..4 {
            let at = [10, 30010, 1_900_010, 1_900_011][pass];
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.ensure_library_settings().await.unwrap();
            if pass == 3 {
                assert!(tx.library_draft(&chapter, "b", at).await.unwrap().is_none());
                assert!(tx.library_reconciled(&saved).await.unwrap());
            }
            let (n, ticket) = tx.library_draft(&chapter, "b", at).await.unwrap().unwrap();
            model
                .pending
                .store(pass == 0 || pass == 2, Ordering::SeqCst);
            if pass == 1 {
                *model.ready.lock().unwrap() = Some(draft.clone());
            }
            if pass == 3 {
                *model.ready.lock().unwrap() = Some(json!({"supported":true}));
            }
            let result = worker::draft_step(
                &mut tx,
                &svc,
                &workers,
                &chapter,
                &json!([ticket, n]),
                (ticket, at),
                &mut false,
            )
            .await
            .unwrap();
            if pass == 3 {
                tx.library_edition(&chapter, n, ticket, result.unwrap(), at)
                    .await
                    .unwrap();
            } else {
                assert!(result.is_none());
                let (flight, cipher) = tx.library_draft_flight(&chapter.id, ticket).await.unwrap();
                let flight = flight.unwrap();
                if pass == 0 {
                    assert!(cipher.is_empty());
                }
                if pass == 1 {
                    assert_ne!(saved, flight.key);
                    assert!(!cipher.contains("合成草稿"));
                    assert_eq!(svc.cipher.decrypt_json::<Value>(&cipher).unwrap(), draft);
                }
                if pass == 2 {
                    assert!(!flight.unknown);
                    assert!(flight.next_at > at && flight.next_at < i64::MAX);
                    assert_eq!(flight.key, saved);
                }
                saved = flight.key;
            }
            tx.commit().await.unwrap();
        }
        let row: (String, String, Value) =
            sqlx::query_as("SELECT ciphertext,review_cipher,inflight FROM app.library_drafts")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(svc.cipher.decrypt_json::<Value>(&row.0).unwrap(), draft);
        assert_eq!(row.1, "");
        assert_eq!(row.2, json!({}));
        assert_eq!(model.inbox.load(Ordering::SeqCst), 2);
        assert_eq!(model.model.load(Ordering::SeqCst), 0);
    })
    .await
}

#[test]
fn external_wait_and_confirmed_write_have_independent_clocks() {
    let mut flight = Flight {
        external: true,
        started: 10,
        ..Default::default()
    };
    let late = 42 * 60_000;
    flight.defer(late);
    assert!(!flight.unknown);
    assert_eq!(flight.next_at, late + 30_000);
    flight.retry_later(late);
    assert_eq!(flight.next_at, late + 2_000);
    let mut restored: Flight = serde_json::from_value(json!(flight)).unwrap();
    restored.retry_later(late + 1_799_999);
    assert_eq!(restored.next_at, late + 1_800_000);
    restored.retry_later(late + 1_800_000);
    assert!(restored.unknown);
    assert_eq!(restored.next_at, i64::MAX);
}

#[test]
fn receipt_backoff_has_a_core_deadline() {
    let mut f = Flight {
        started: 1000,
        ..Default::default()
    };
    let mut at = f.started;
    for delay in [
        30_000, 60_000, 120_000, 240_000, 300_000, 300_000, 300_000, 300_000, 150_000,
    ] {
        f.defer(at);
        assert_eq!(f.next_at - at, delay);
        assert!(!f.unknown);
        at = f.next_at;
    }
    assert_eq!(at, 1_801_000);
    f.defer(at);
    assert!(f.unknown);
    assert_eq!(f.next_at, i64::MAX);
}

#[tokio::test]
async fn dropped_external_input_releases_the_original_cursor_without_model_fallback() {
    isolated(|db:Database|async move{
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())").await;
        let model=Model::default();
        let state=command_tests::app(db.wid,store.clone(),&Memory::default()).with_service(Workers(Box::new(model.clone())));
        let scheduler=JOBS.iter().find(|j|j.name=="library.matters").unwrap().run;
        let run=||Run{state:state.clone(),context:ctx.clone(),fence:fence.clone(),phase:Phase::Recover,stop:CancellationToken::new()};
        scheduler(run()).await.unwrap();
        let read=||sqlx::query_as::<_,(i64,Value,i64)>("SELECT covered_until,inflight,failures FROM app.matter_state WHERE project_key='repo'").fetch_one(&db.admin);
        let (covered,before,n)=read().await.unwrap();
        assert_eq!(before["external"],true);
        model.dropped.store(true,Ordering::SeqCst);
        db.seed(&store,&ctx,&fence,"UPDATE app.matter_state SET next_at=0").await;
        scheduler(run()).await.unwrap();
        assert_eq!(read().await.unwrap(),(covered,json!({}),n));
        assert_eq!(model.inbox.load(Ordering::SeqCst),1);
        assert_eq!(model.model.load(Ordering::SeqCst),0);
    }).await;
}

pub(super) fn topics() -> Vec<Value> {
    (0..10).map(|i| json!({
        "composeBot":"b",
        "item":{"id":format!("memory:{i}"),"kind":"topic","scope":"workspace","title":format!("主题{i}"),"content":"试验"},
        "evidence":[{"item":{"id":format!("src-a-{i}"),"content":"甲"}},{"item":{"id":format!("src-b-{i}"),"content":"乙"}}]
    })).collect()
}

#[tokio::test]
async fn undelivered_chapters_share_one_model_slot_and_resume_at_first_unclaimed() {
    isolated(|db|async move{
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
          INSERT INTO app.library_settings VALUES(app.current_wid(),1,false,true,0)").await;
        let memory=Memory::default();
        memory.6.lock().unwrap().materials=topics();
        let model=Model::default();
        model.offline.store(true,Ordering::SeqCst);
        let state=command_tests::app(db.wid,store.clone(),&memory).with_service(Workers(Box::new(model.clone())));
        let scheduler=JOBS.iter().find(|j|j.name=="library.drafts").unwrap().run;
        let mut ids=topics().iter().map(|m|content::anchor(json!(["chapter",m["item"]["id"]]))).collect::<Vec<_>>();
        ids.sort();
        for (i,id) in ids.iter().enumerate().take(3) {
            scheduler(Run{state:state.clone(),context:ctx.clone(),fence:fence.clone(),phase:Phase::Tick,stop:CancellationToken::new()}).await.unwrap();
            assert_eq!(model.model.load(Ordering::SeqCst),i+1);
            let (last,tickets):(String,i64)=sqlx::query_as("SELECT after_id,(SELECT count(*) FROM app.library_drafts) FROM app.library_batch_cursor").fetch_one(&db.admin).await.unwrap();
            assert_eq!(&last,id);
            assert_eq!(tickets,i as i64+1);
        }
    }).await;
}

#[tokio::test]
async fn malformed_accepted_results_are_terminal_for_drafts_and_matters() {
    isolated(|db| async move {
        let ctx = trusted(db.wid, "JOB", "/recovery").await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
          INSERT INTO app.library_settings VALUES(app.current_wid(),1,false,true,0)",
        )
        .await;
        let memory = Memory::default();
        memory.6.lock().unwrap().materials = topics();
        let model = Model::default();
        let state = command_tests::app(db.wid, store.clone(), &memory)
            .with_service(Workers(Box::new(model.clone())));
        let run = || Run {
            state: state.clone(),
            context: ctx.clone(),
            fence: fence.clone(),
            phase: Phase::Tick,
            stop: CancellationToken::new(),
        };
        let matters = JOBS
            .iter()
            .find(|j| j.name == "library.matters")
            .unwrap()
            .run;
        matters(run()).await.unwrap();
        *model.ready.lock().unwrap() = Some(json!({"malformed":true}));
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.matter_state SET next_at=0",
        )
        .await;
        matters(run()).await.unwrap();
        let result: (i64, String) =
            sqlx::query_as("SELECT covered_until,last_error FROM app.matter_state")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(result, (123, "助手整理结果无效".into()));
        model.invalid.store(true, Ordering::SeqCst);
        let drafts = JOBS
            .iter()
            .find(|j| j.name == "library.drafts")
            .unwrap()
            .run;
        for expected in [8, 10, 10] {
            drafts(run()).await.unwrap();
            let n: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.library_drafts WHERE failures=3 AND inflight='{}'",
            )
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(n, expected);
        }
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.library_rejections WHERE reason='invalid_result'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(n, 11);
        assert_eq!(model.model.load(Ordering::SeqCst), 0);
    })
    .await;
}

#[tokio::test]
async fn active_workspace_completes_matters_and_chapters_but_discards_changed_inputs() {
    isolated(|db|async move {
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
          INSERT INTO app.library_settings VALUES(app.current_wid(),1,false,true,0);
          INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
          VALUES(app.current_wid(),'repo','w','local-owner','repo','事项 · repo','','workspace','active',1,1,1,'repo')").await;
        let m=Memory::default();
        m.0.lock().unwrap().push(("repo".into(),Page{id:"index".into(),slug:"index".into(),version:1,title:"目录".into(),content:"目录".into(),..Default::default()}));
        let model=Model::default();
        let run=||Run{state:command_tests::app(db.wid,store.clone(),&m).with_service(Workers(Box::new(model.clone()))),
            context:ctx.clone(),fence:fence.clone(),phase:Phase::Recover,stop:CancellationToken::new()};
        let chapter=JOBS.iter().find(|j|j.name=="library.drafts").unwrap().run;
        let (ticks,mut observed)=tokio::sync::watch::channel(0usize);
        let tick=async {
            let mut interval=tokio::time::interval(Duration::from_millis(100));
            for i in 0..600 {
                interval.tick().await;
                // Renew by step, not by count: on a loaded machine twenty
                // writes can outlast the 15 s lease.
                store.renew(&ctx,&fence).await.unwrap();
                db.seed(&store,&ctx,&fence,"UPDATE app.sync_head SET revision=revision+1 WHERE wid=app.current_wid()").await;
                ticks.send_replace(i+1);
            }
            interval.tick().await;
        };
        let work=async{
            for stage in 0..4 {
                let mut read=store.read(&ctx).await.unwrap();
                let revision=read.library_job_revision().await.unwrap();
                let plan=read.library_projects(&m).await.unwrap();
                // Keep the reader checked out until another connection of
                // the same fenced store has committed an unrelated update.
                observed.borrow_and_update();
                tokio::time::timeout(Duration::from_secs(1),observed.changed()).await.unwrap().unwrap();
                drop(read);
                match stage {
                    0=>m.0.lock().unwrap()[0].1.version+=1,
                    1=>db.seed(&store,&ctx,&fence,"UPDATE app.sync_head SET privacy_epoch=privacy_epoch+1").await,
                    3=>{
                        *model.ready.lock().unwrap()=Some(json!({"pages":[synthetic_page(1)]}));
                        db.seed(&store,&ctx,&fence,"UPDATE app.matter_state SET next_at=0").await;
                    }
                    _=>{}
                }
                worker::matters_write(run(),revision,plan).await.unwrap();
                assert_eq!(model.inbox.load(Ordering::SeqCst),usize::from(stage>=2));
            }
            let pages:i64=sqlx::query_scalar("SELECT count(*) FROM app.matter_pages").fetch_one(&db.admin).await.unwrap();
            assert_eq!(pages,1);
            m.6.lock().unwrap().materials=topics().into_iter().take(1).collect();
            for reply in [None,Some(json!({"sections":[{"paragraphs":[{"text":"合成草稿","refs":[1,2]}]}]})),Some(json!({"supported":true}))] {
                *model.ready.lock().unwrap()=reply;
                db.seed(&store,&ctx,&fence,"UPDATE app.library_drafts SET next_at=0").await;
                let mut hold=db.admin.begin().await.unwrap();
        sqlx::query("LOCK TABLE app.library_drafts IN SHARE MODE").execute(&mut *hold).await.unwrap();
                let release=async{tokio::time::sleep(Duration::from_millis(125)).await; hold.commit().await.unwrap()};
                let (_,done)=tokio::join!(release,chapter(run()));
                done.unwrap();
            }
            let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.library_drafts WHERE ciphertext IS NOT NULL").fetch_one(&db.admin).await.unwrap();
            assert_eq!(count,1);
        };
        tokio::join!(tick,work);
        let revision:i64=sqlx::query_scalar("SELECT revision FROM app.sync_head").fetch_one(&db.admin).await.unwrap();
        assert!(revision>=600);
    }).await
}

#[tokio::test]
async fn staged_actions_expire_on_turn_session_document_and_last_folder_removal() {
    isolated(|db:Database|async move{
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"
            INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
               SELECT app.current_wid(),'s'||i,'device','codex','n'||i,'','/repo','idle',1,1,1 FROM generate_series(1,3)i;
            INSERT INTO app.cli_agent_turns(wid,session_key,turn_id,started_at,outcome,digest_json,updated_at)
               SELECT app.current_wid(),'s'||i,'t'||CASE WHEN i=3 THEN 1 ELSE i END,1,'end','{}',1 FROM generate_series(1,3)i;
            INSERT INTO app.matter_state(wid,project_key,covered_until,covered_turn,failures,next_at,retry_until,retry_turn,inflight)
               SELECT app.current_wid(),'f'||i,0,'',0,0,0,'',jsonb_build_object('key',repeat(i::text,64),'started',1,'prepared',true,'turn_ids',ARRAY['t'||i]) FROM generate_series(1,5)i;
            INSERT INTO app.library_actions(wid,request_key,started,actions,documents,turns)
               SELECT app.current_wid(),repeat(i::text,64),1,'encrypted',ARRAY['d'||i],ARRAY['t'||i] FROM generate_series(1,5)i;
            UPDATE app.matter_state SET inflight=inflight||jsonb_build_object('turn_ids',ARRAY['t1'],'turn_refs',ARRAY['cli:s3:t1']) WHERE project_key='f5';
            UPDATE app.library_actions SET turns=ARRAY['cli:s3:t1'] WHERE documents=ARRAY['d5'];
            UPDATE app.matter_state SET inflight=inflight||jsonb_build_object('turn_refs',ARRAY['cli:s1:t1']) WHERE project_key='f1';
            UPDATE app.library_actions SET turns=ARRAY['cli:s1:t1'] WHERE documents=ARRAY['d1'];
            DELETE FROM app.cli_agent_turns WHERE session_key='s1' AND turn_id='t1';
            DELETE FROM app.cli_agent_sessions WHERE key='s2'").await;
        let remaining:Vec<String>=sqlx::query_scalar("SELECT project_key FROM app.matter_state WHERE inflight<>'{}' ORDER BY project_key").fetch_all(&db.admin).await.unwrap();
        assert_eq!(remaining,["f3","f4","f5"]);
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.ensure_library_settings().await.unwrap();
        tx.library_forget_pages(&["d3"]).await.unwrap();
        tx.library_release_missing_folders(&["f3".into(),"f5".into()]).await.unwrap();
        tx.commit().await.unwrap();
        let ids:Vec<String>=sqlx::query_scalar("SELECT documents[1] FROM app.library_actions").fetch_all(&db.admin).await.unwrap();
        assert_eq!(ids,["d5"]);
    }).await;
}

#[tokio::test]
async fn a_manual_conclusion_unmerge_or_new_project_note_invalidates_the_read_plan() {
    isolated(|db:Database|async move {
        let ctx=trusted(db.wid,"JOB","/recovery").await;
        let store=db.store().await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
          INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
          VALUES(app.current_wid(),'repo','w','local-owner','repo','事项 · repo','','workspace','active',1,1,1,'repo');
          INSERT INTO app.matter_pages VALUES(app.current_wid(),'p','repo','[]','',true,0,'[]','[]',1,'{}',1);
          INSERT INTO app.matter_aliases VALUES(app.current_wid(),'old','repo')").await;
        let m=Memory::default();
        m.0.lock().unwrap().push(("repo".into(),Page{id:"p".into(),slug:"page".into(),version:1,title:"任务".into(),content:"内容".into(),..Default::default()}));
        let model=Model::default();
        for i in 0..8 {
            let mut read=store.read(&ctx).await.unwrap();
            let revision=read.library_job_revision().await.unwrap();
            let plan=read.library_projects(&m).await.unwrap();
            drop(read);
            match i {
                0=>db.seed(&store,&ctx,&fence,"UPDATE app.matter_pages SET ongoing=false,concluded_at=10,updated_at=10").await,
                1=>db.seed(&store,&ctx,&fence,"DELETE FROM app.matter_aliases").await,
                2=>m.6.lock().unwrap().notes.push(json!({"id":"new","project_key":"repo","scope":"project","status":"active"})),
                3=>m.0.lock().unwrap()[0].1.title="新标题".into(),
                4=>m.0.lock().unwrap()[0].1.summary="新摘要".into(),
                5=>m.6.lock().unwrap().compose_bot=Some("other".into()),
                6=>m.6.lock().unwrap().repositories.push("new-repo".into()),
                _=>db.seed(&store,&ctx,&fence,"UPDATE app.matter_pages SET updated_at=updated_at+1").await,
            }
            let run=Run{state:command_tests::app(db.wid,store.clone(),&m).with_service(Workers(Box::new(model.clone()))),
                context:ctx.clone(),fence:fence.clone(),phase:Phase::Recover,stop:CancellationToken::new()};
            worker::matters_write(run,revision,plan).await.unwrap();
            assert_eq!(model.inbox.load(Ordering::SeqCst),0,"case {i}");
        }
    }).await;
}

#[tokio::test]
async fn compose_aborts_when_disabled_or_source_forgotten_before_commit() {
    isolated(|db: Database| async move {
        let ctx = trusted(db.wid, "JOB", "/recovery").await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
             INSERT INTO app.library_settings VALUES(app.current_wid(),1,false,true,0)",
        )
        .await;
        let m = Memory::default();
        m.6.lock().unwrap().materials = topics().into_iter().take(1).collect();
        let model = Model::default();
        *model.ready.lock().unwrap() =
            Some(json!({"sections":[{"paragraphs":[{"text":"合成草稿","refs":[1,2]}]}]}));
        let state = command_tests::app(db.wid, store.clone(), &m)
            .with_service(Workers(Box::new(model.clone())));
        let chapter = JOBS
            .iter()
            .find(|j| j.name == "library.drafts")
            .unwrap()
            .run;
        let run = || Run {
            state: state.clone(),
            context: ctx.clone(),
            fence: fence.clone(),
            phase: Phase::Tick,
            stop: CancellationToken::new(),
        };

        // Hold an uncommitted composeEnabled=false update while compose runs
        // through draft creation and hits the deferred settings FK check.
        let mut disable_tx = store.write(&ctx, &fence).await.unwrap();
        disable_tx.ensure_library_settings().await.unwrap();
        disable_tx
            .library_options(&json!({"composeEnabled":false}))
            .await
            .unwrap();
        let finish_disable = async move {
            tokio::time::sleep(Duration::from_millis(125)).await;
            disable_tx.commit().await.unwrap();
        };
        let (_, done) = tokio::join!(finish_disable, chapter(run()));
        done.unwrap();
        let state_after: (bool, i64, i64) = sqlx::query_as(
            "SELECT (SELECT compose_enabled FROM app.library_settings WHERE id=1),
                    (SELECT count(*) FROM app.library_drafts),
                    (SELECT count(*) FROM app.library_inputs)",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(state_after, (false, 0, 0));

        // Re-enable compose, then mark memory:0 as pending forget; compose must
        // neither persist a draft nor dispatch a late external/model request.
        let mut enable_tx = store.write(&ctx, &fence).await.unwrap();
        enable_tx.ensure_library_settings().await.unwrap();
        enable_tx
            .library_options(&json!({"composeEnabled":true}))
            .await
            .unwrap();
        enable_tx.commit().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.memory_pending_targets(wid,kind,target_id,rule_id)
               VALUES(app.current_wid(),'memories','0','rule-forget')",
        )
        .await;
        let before_inbox = model.inbox.load(Ordering::SeqCst);
        let before_model = model.model.load(Ordering::SeqCst);
        chapter(run()).await.unwrap();
        assert_eq!(model.inbox.load(Ordering::SeqCst), before_inbox);
        assert_eq!(model.model.load(Ordering::SeqCst), before_model);
        let drafts: i64 = sqlx::query_scalar("SELECT count(*) FROM app.library_drafts")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(drafts, 0);
    })
    .await;
}
