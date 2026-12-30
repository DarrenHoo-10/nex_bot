use super::*;
use crate::domains::library::Workers;
use core_domain::domains::library::work::{self, Answer, Flight};
use organizer::{Check, Material, Source};

impl organizer::Sources<PgWrite> for Fake {
    fn material<'a>(
        &'a self,
        _: &'a mut PgWrite,
        bot: &'a str,
        s: &'a Source,
    ) -> Pending<'a, Option<Material>> {
        Box::pin(async move {
            assert_eq!(bot, "b");
            assert_eq!(s.version, 7);
            Ok(Some(Material {
                instruction: "提取事实".into(),
                content: json!({"turns":["本轮记录"]}).to_string(),
            }))
        })
    }
    fn current<'a>(
        &'a self,
        _: &'a mut PgWrite,
        bot: &'a str,
        s: &'a Source,
        digest: &'a str,
    ) -> Pending<'a, bool> {
        Box::pin(async move { Ok(bot == "b" && s.version == 7 && digest.len() == 64) })
    }
    fn apply<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        s: &'a Source,
        v: &'a Value,
    ) -> Pending<'a, Check> {
        Box::pin(async move {
            assert_eq!(bot, "b");
            assert_eq!(s.id, "first");
            if v["pages"] != json!([]) {
                return Ok(Check::Invalid("格式错误"));
            }
            tx.ensure_library_settings().await?;
            tx.library_options(&json!({"composeEnabled":true})).await?;
            Ok(Check::Applied)
        })
    }
}
impl work::Organizer<PgWrite> for Fake {
    fn organized(&self, _: &str) -> bool {
        false
    }
    fn window(&self, _: &str) -> usize {
        5000
    }
    fn inbox<'a>(&'a self, _: &'a mut PgWrite, _: work::Request<'a>) -> Pending<'a, Answer> {
        panic!("D22 must own the queue")
    }
    fn model<'a>(&'a self, _: &'a mut PgWrite, _: work::Request<'a>) -> Pending<'a, Answer> {
        assert!(!self.connected, "no model expected on an available lane");
        Box::pin(async { Ok(Answer::Ready(json!({"pages":[]}))) })
    }
    fn receipt<'a>(
        &'a self,
        _: &'a mut PgWrite,
        key: &'a str,
        external: bool,
    ) -> Pending<'a, Answer> {
        assert!(external);
        assert_eq!(key, "first");
        Box::pin(async { Ok(Answer::Ready(json!({"pages":[]}))) })
    }
    fn turns<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a work::Cursor,
    ) -> Pending<'a, Option<work::Batch>> {
        unreachable!()
    }
    fn read_turns<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: &'a work::Cursor,
    ) -> Pending<'a, Option<work::Batch>> {
        unreachable!()
    }
    fn folders<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: i64,
    ) -> Pending<'a, Vec<(String, String)>> {
        unreachable!()
    }
}

#[tokio::test]
async fn library_queue_worker_http_read_and_concurrent_duplicate_answers() {
    isolated(|db:Database| async move{
        let store=db.store().await;
        let ctx=context(db.wid,Principal::Job(organizer::JOB.into())).await;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        let digest=sha("nbext_fixture");
        db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
            INSERT INTO app.bots(wid,id,owner_user_id,status,name) VALUES(app.current_wid(),'b','local-owner','active','test');
            INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,checkin_every_minutes,last_seen_at,created_at,updated_at)
            VALUES(app.current_wid(),'b','muse','{digest}',5,extract(epoch FROM clock_timestamp())*1000,1,1)")).await;
        let state=AppState::new(CancellationToken::new(), Config {core_id:"fixture".into(),now:SystemTime::now},
            store.clone(),Arc::new(Owner(db.wid,Principal::ExternalBot("b".into()))))
            .with_service(VaultKey::from_root(&[9;32],None).unwrap())
            .with_service(External{reader:Box::new(Fake::new(true)),port:Box::new(Fake::new(true)),transport:Box::new(Fake::new(true)),origin:"https://test.example".into(),groups:None,signals:Signals::default()});
        let workers=Workers(Box::new(Fake::new(true))).with_external(state.service::<External>().unwrap(),|lane|(lane=="matters").then(||"b".into()));
        let w=&*workers.0;
        assert!(w.organized("matters") && !w.organized("library:other"));
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let data=json!({"turns":["本轮记录"]});
        for key in ["first","second","last"]{
            let queued=w.inbox(&mut tx,work::Request{instruction:"提取事实",purpose:"nexagent-matters",key,version:7,bot:"material-owner",data:&data}).await.unwrap();
            assert!(matches!(queued,Answer::Pending));
        }
        tx.organizer_cancel(Some(&work::organizer_source("last",7))).await.unwrap();
        tx.commit().await.unwrap();
        db.seed(&store,&ctx,&fence,"UPDATE app.organizer_state SET gather_at=0").await;
        let run=jobs::Run{ state:state.clone(),context:ctx.clone(),fence:fence.clone(),stop:CancellationToken::new(),phase:jobs::Phase::Recover };
        (JOBS.iter().find(|j|j.name==organizer::JOB).unwrap().run)(run).await.unwrap();
        let app=crate::router(state);
        let http=async |method:&str,path:&str,value:Value|{
            let response=app.clone().oneshot(Http::builder().method(method).uri(path)
                .header("authorization","Bearer nbext_fixture")
                .body(Body::from(if value.is_null(){String::new()}else{value.to_string()})).unwrap()).await.unwrap();
            assert_eq!(response.status(),200);
            serde_json::from_slice::<Value>(&to_bytes(response.into_body(),65536).await.unwrap()).unwrap()
        };
        let inbox=http("GET","/api/ext/v1/inbox",Value::Null).await;
        let chat=get_chat(&inbox);
        let path=format!("/api/ext/v1/chats/task%3A{}/messages",&chat[5..]);
        assert!(http("GET",&path,Value::Null).await.to_string().contains("本轮记录"));
        let body=json!({"text":{"results":{"1":{"pages":[]}},"skip":[2]}});
        let (a,b)=tokio::join!(http("POST",&path,body.clone()),http("POST",&path,body));
        assert_eq!(a,b);
        assert_eq!(a["message"],"已收下，任务结束。");
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        let flight=|id:&str,version|Flight{key:id.into(),external:true,started:version,..Default::default()};
        assert!(matches!(tx.library_receipt(w,&flight("first",8)).await.unwrap(),Answer::Pending));
        assert!(matches!(tx.library_receipt(w,&flight("first",7)).await.unwrap(),Answer::Ready(_)));
        assert!(matches!(tx.library_receipt(w,&flight("second",7)).await.unwrap(),Answer::Failed));
        assert!(matches!(tx.library_receipt(w,&flight("last",7)).await.unwrap(),Answer::Dropped));
        let applied:bool=sqlx::query_scalar("SELECT compose_enabled FROM app.library_settings WHERE id=1")
            .fetch_one(&db.admin).await.unwrap();
        assert!(applied);
    }).await
}
fn get_chat(inbox: &Value) -> &str {
    inbox["chats"][0]["chatId"].as_str().unwrap()
}

#[tokio::test]
async fn unbound_organizer_selects_model_before_any_request_is_reserved() {
    isolated(|db: Database| async move {
        let store = db.store().await;
        let ctx = context(db.wid, Principal::Job(organizer::JOB.into())).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let ext = Arc::new(External {
            reader: Box::new(Fake::new(false)),
            port: Box::new(Fake::new(false)),
            transport: Box::new(Fake::new(false)),
            origin: String::new(),
            groups: None,
            signals: Signals::default(),
        });
        let workers =
            Workers(Box::new(Fake::new(false))).with_external(ext.clone(), |_| Some("b".into()));
        let w = &*workers.0;
        assert!(!w.organized("matters"));
        assert!(!w.organized("library:b"));
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let data = json!({"turns":["本轮记录"]});
        let request = work::Request {
            instruction: "提取事实",
            purpose: "nexagent-matters",
            key: "one",
            version: 7,
            bot: "owner",
            data: &data,
        };
        let reply = if w.organized("matters") {
            w.inbox(&mut tx, request).await
        } else {
            w.model(&mut tx, request).await
        };
        assert!(matches!(reply.unwrap(), Answer::Ready(_)));
        // A D27 caller that raced a disconnect can still fall back before admission.
        let source = Source {
            domain: organizer::Domain::Memory,
            id: "two".into(),
            version: 7,
        };
        let material = Material {
            instruction: "提取事实".into(),
            content: data.to_string(),
        };
        assert_eq!(
            tx.organizer_enqueue(&*ext.port, "b", &source, &material)
                .await
                .unwrap(),
            organizer::Receipt::TaskUndelivered
        );
        assert_eq!(tx.organizer_receipt(&source).await.unwrap(), None);
        tx.commit().await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM app.organizer_state")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(count, 0);
    })
    .await
}

tokio::task_local! {
    static ELAPSED: Duration;
}
fn core_time() -> SystemTime {
    SystemTime::now() + ELAPSED.try_with(|v| *v).unwrap_or_default()
}

#[tokio::test]
async fn actual_library_material_apply_review_and_replay() {
    for mode in [
        "matter",
        "ordinary-access",
        "chapter",
        "negative-review",
        "group",
        "group-busy",
        "switch-after",
        "disable-after",
        "delete-after",
        "library-off",
        "parked",
        "offline-other",
        "change-on-resume",
        "changed",
        "source-turn",
        "hidden",
        "moved",
        "team",
        "joined",
        "conversation",
        "started",
        "generation",
        "repo-root",
        "late-start",
        "old-generation",
        "offline",
        "cooldown",
        "siblings",
        "siblings-existing",
        "group-last",
        "group-last-main",
        "independent",
        "group-rename",
        "group-merge",
        "forgotten",
        "before-read",
        "mid-write",
        "busy",
        "large",
        "between",
        "fallback",
    ] {
        core_store::postgres::fixture::isolated_with_memory_double(move |db|async move{
            use crate::domains::library::{self,tests::synthetic_page};
            use std::sync::atomic::{AtomicBool,Ordering};
            let store=db.store().await;
            let ctx=context(db.wid,Principal::Job(organizer::JOB.into())).await;
            let fence=ctx.claim(&store,&call()).await.unwrap();
            let token=sha("nbext_fixture");
            db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                INSERT INTO app.bots(wid,id,owner_user_id,status,name) VALUES(app.current_wid(),'b','local-owner','active','test');
                INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,checkin_every_minutes,last_seen_at,created_at,updated_at)
                VALUES(app.current_wid(),'b','muse','{token}',5,extract(epoch FROM clock_timestamp())*1000,1,1);
                INSERT INTO app.library_settings VALUES(app.current_wid(),1,false,true,0)")).await;
            let revoked=matches!(mode,"hidden"|"moved"|"team"|"joined"|"conversation"|"started"|"generation"|"repo-root"|"late-start");
            if revoked || matches!(mode,"matter"|"source-turn"|"old-generation"|"change-on-resume") {
                db.seed(&store,&ctx,&fence,"
                    INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
                    SELECT app.current_wid(),'d:e:'||k,'d','codex',k,'','/repo','idle',1,1,1 FROM unnest(ARRAY['s','other']) k;
                    INSERT INTO app.cli_agent_turns(wid,session_key,turn_id,started_at,outcome,digest_json,updated_at)
                    SELECT app.current_wid(),key,'t',1,'end','{}',1 FROM app.cli_agent_sessions").await;
            }
            const SORT:&str="INSERT INTO app.matter_sorting(wid,id,since,failures,next_at) VALUES(app.current_wid(),1,100,0,0)";
            if mode.starts_with("group") || mode=="siblings-existing" {
                if mode.starts_with("group") && !mode.starts_with("group-last") {
                    db.seed(&store,&ctx,&fence,SORT).await;
                }
                let keys=if matches!(mode,"group-rename"|"group-merge"|"siblings-existing") {"'repo','repo-old'"} else {"'a','b'"};
                db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
                    SELECT app.current_wid(),k,'w','local-owner',k,'事项 · '||k,'','workspace','active',1,1,1,k FROM unnest(ARRAY[{keys}]) k;
                    UPDATE app.kb_books SET index_document_id=id;
                    INSERT INTO app.matter_pages SELECT wid,id,id,'[]','',false,1,'[]','[]',1,'{{}}',1 FROM app.kb_books")).await;
            }
            let disabled=Arc::new(AtomicBool::new(false));
            let second=Arc::new(AtomicBool::new(matches!(mode,"siblings"|"siblings-existing"|"independent"|"group-rename"|"group-merge")));
            let (services,workers,counter)=if mode=="large" {
                library::tests::large_organizer_fixture(&db,&store,&ctx,&fence).await
            } else {
                let (s,w)=library::tests::organizer_fixture(mode,disabled.clone(),second.clone());
                (s,w,Default::default())
            };
            let state=AppState::new(CancellationToken::new(), Config {core_id:"fixture".into(),now:core_time},
                store.clone(),Arc::new(Owner(db.wid,Principal::ExternalBot("b".into()))))
                .with_service(VaultKey::from_root(&[9;32],None).unwrap()).with_service(services);
            let changed=Arc::new(AtomicBool::new(false));
            let choice=changed.clone();
            let sources=Arc::new(library::LibrarySources::new(state.service().unwrap(),Arc::new(workers),move |_|{
                if choice.load(Ordering::SeqCst) {
                    (mode!="disable-after").then(||"other".to_owned())
                } else {Some("b".into())}
            }));
            let state=state.with_service(External{reader:Box::new(Fake::new(true)),port:Box::new(Fake{connected:true,library:Some(sources.clone())}),transport:Box::new(Fake::new(true)),origin:"https://test.example".into(),groups:None,signals:Signals::default()});
            let workers=sources.workers(state.service().unwrap());
            let state=state.with_service(workers);
            let job=||jobs::Run{state:state.clone(),context:ctx.clone(),fence:fence.clone(),stop:CancellationToken::new(),phase:jobs::Phase::Recover};
            let app=crate::router(state.clone());
            let http=async |method:&str,path:&str,value:Value|{
                let response=app.clone().oneshot(Http::builder().method(method).uri(path)
                    .header("authorization","Bearer nbext_fixture")
                    .body(Body::from(if value.is_null(){String::new()}else{value.to_string()})).unwrap()).await.unwrap();
                let status=response.status();
                let result:Value=serde_json::from_slice(&to_bytes(response.into_body(),65536).await.unwrap()).unwrap();
                assert_eq!(status,200,"{mode} {method} {path}");
                result
            };
            let name=if matches!(mode,"chapter"|"negative-review"){"library.drafts"}else{"library.matters"};
            let run=library::JOBS.iter().find(|j|j.name==name).unwrap().run;
            for round in 0..if matches!(mode,"chapter"|"negative-review"){2}else{1} {
                run(job()).await.unwrap();
                if mode.starts_with("group-last") {
                    db.seed(&store,&ctx,&fence,SORT).await;
                    run(job()).await.unwrap();
                    if mode=="group-last-main" {
                        db.seed(&store,&ctx,&fence,"UPDATE app.matter_sorting SET page_cursor='',inflight=(SELECT inflight||jsonb_build_object('range_key','') FROM app.library_sort_wait);
                            DELETE FROM app.library_sort_wait").await;
                    }
                }
                if mode=="ordinary-access" {
                    let counts:(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.organizer_requests),(SELECT count(*) FROM app.matter_pages)").fetch_one(&db.admin).await.unwrap();
                    assert_eq!(counts,(0,1));
                    // A pending request from before restart must also avoid
                    // using an ordinary port or classifying 403 as withdrawal.
                    let old=work::organizer_source("previous",7);
                    let mut tx=store.write(&ctx,&fence).await.unwrap();
                    let material=Material{instruction:"提取事实".into(),content:json!({"turns":["本轮记录"]}).to_string()};
                    assert_eq!(tx.organizer_enqueue(&Fake::new(true),"b",&old,&material).await.unwrap(),organizer::Receipt::Pending);
                    tx.commit().await.unwrap();
                    db.seed(&store,&ctx,&fence,"UPDATE app.organizer_state SET gather_at=0").await;
                    (JOBS.iter().find(|j|j.name==organizer::JOB).unwrap().run)(job()).await.unwrap();
                    let result=store.read(&ctx).await.unwrap().organizer_receipt(&old).await.unwrap();
                    assert_eq!(result,Some(organizer::Receipt::TaskUndelivered));
                    return;
                }
                db.seed(&store,&ctx,&fence,"UPDATE app.organizer_state SET gather_at=0").await;
                (JOBS.iter().find(|j|j.name==organizer::JOB).unwrap().run)(job()).await.unwrap();
                let inbox=http("GET","/api/ext/v1/inbox",Value::Null).await;
                let chat=get_chat(&inbox);
                let path=format!("/api/ext/v1/chats/task%3A{}/messages",&chat[5..]);
                if mode=="large" || mode=="between" {
                    let bot=context(db.wid,Principal::ExternalBot("b".into())).await;
                    let ext=state.service::<External>().unwrap();
                    let key=state.service::<VaultKey>().unwrap();
                    let svc=ext.services(&key);
                    let results=(1..=if mode=="large"{10}else{1}).map(|i| (i.to_string(),json!({"pages":[]}))).collect::<serde_json::Map<_,_>>();
                    let r=Request{op:Op::SendChat,object:chat.into(),sub:String::new(),data:json!({"opKey":"one-submit","text":{"results":results}})};
                    counter.store(0,Ordering::SeqCst);
                    let view=store.read(&bot).await.unwrap().external_task_view(&svc,&token,&r).await.unwrap();
                    if mode=="between" {
                        db.seed(&store,&ctx,&fence,"UPDATE app.sync_head SET privacy_epoch=privacy_epoch+1").await;
                    }
                    let began=std::time::Instant::now();
                    let mut tx=store.write(&bot,&fence).await.unwrap();
                    let Output::Json(value)=tx.external_task_chat(&svc,&token,&r,view).await.unwrap() else {panic!()};
                    tx.commit().await.unwrap();
                    let elapsed=began.elapsed();
                    assert_eq!(value["done"],true,"{mode} {value}");
                    assert_eq!(value,http("POST",&path,r.data).await);
                    if mode=="large" {
                        assert_eq!(counter.load(Ordering::SeqCst),1);
                        let n:i64=sqlx::query_scalar("SELECT count(*) FROM app.organizer_requests WHERE status='accepted'").fetch_one(&db.admin).await.unwrap();
                        assert_eq!(n,10);
                        let completed:i64=sqlx::query_scalar("SELECT count(*) FROM app.matter_state WHERE project_key LIKE 'new-%' AND covered_turn='t' AND covered_until=123 AND inflight='{}'").fetch_one(&db.admin).await.unwrap();
                        assert_eq!(completed,10);
                        let unchanged:i64=sqlx::query_scalar("SELECT count(*) FROM app.matter_pages").fetch_one(&db.admin).await.unwrap();
                        assert_eq!(unchanged,20_000);
                        eprintln!("D22/D26 100x200 2048B ten accepted, writer={elapsed:?}, writer catalogs=1");
                        assert!(elapsed<Duration::from_secs(2));
                    }
                    break;
                }
                if mode=="before-read" {
                    db.seed(&store,&ctx,&fence,"UPDATE app.sync_head SET privacy_epoch=privacy_epoch+1").await;
                    let response=http("GET",&path,Value::Null).await;
                    assert_eq!(response["messages"],json!([]));
                    break;
                }
                let material=http("GET",&path,Value::Null).await.to_string();
                let expected=match mode { "group"|"group-busy"=>"合成事项","chapter"|"negative-review" if round==1=>"合成草稿","chapter"|"negative-review"=>"概述",_=>"采用试验数据" };
                assert!(material.contains(expected),"source {mode} {round}");
                if matches!(mode,"chapter"|"negative-review") {assert!(material.contains("甲") && material.contains("乙"));}
                if revoked {
                    let sql=match mode {
                        "started"=>"INSERT INTO app.cli_agent_conversation(wid,session_key,item_id,turn_id,ts,seq,epoch,body) VALUES(app.current_wid(),'d:e:s','prompt','t:started',1,1,1,'new prompt')",
                        "generation"=>"UPDATE app.cli_agent_sessions SET conversation_generation=gen_random_uuid() WHERE key='d:e:s'",
                        "repo-root"=>"UPDATE app.cli_agent_sessions SET repo_root='/changed' WHERE key='d:e:s'",
                        "late-start"=>"INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at) VALUES(app.current_wid(),'op','d','d:e:s','start','{}','succeeded','fixture',1)",
                        "hidden"=>"UPDATE app.cli_agent_sessions SET hidden=1 WHERE key='d:e:s'",
                        "moved"=>"UPDATE app.cli_agent_sessions SET cwd='/changed' WHERE key='d:e:s'",
                        "joined"=>"INSERT INTO app.group_cli_sessions VALUES(app.current_wid(),'d:e:s','group')",
                        "team"=>"INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at) VALUES(app.current_wid(),'r','d:e:other','d','test','/repo','{}','active',1,1);
                            INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at) VALUES(app.current_wid(),'a','r','worker','codex','d','d:e:s','/repo','read','active',1,1)",
                        _=>"INSERT INTO app.cli_agent_conversation(wid,session_key,item_id,turn_id,ts,seq,epoch,body) VALUES(app.current_wid(),'d:e:s','i','t',1,1,1,'fixture')"
                    };
                    db.seed(&store,&ctx,&fence,sql).await;
                    let response=http("GET",&path,Value::Null).await;
                    assert_eq!(response["messages"],json!([]),"{mode}");
                    let late=http("POST",&path,json!({"text":{"results":{"1":{"pages":[synthetic_page(0)]}}}})).await;
                    assert!(!late.to_string().contains("采用试验数据"));
                    break;
                }
                if mode=="old-generation" {
                    db.seed(&store,&ctx,&fence,"INSERT INTO app.cli_agent_conversation(wid,session_key,item_id,turn_id,ts,seq,epoch,body,generation) VALUES(app.current_wid(),'d:e:s','i','t:started',1,1,1,'obsolete',gen_random_uuid())").await;
                }
                if mode=="changed"{changed.store(true,Ordering::SeqCst);}
                // Only a change in the selected session invalidates the answer.
                if matches!(mode,"matter"|"source-turn") {
                    let key=if mode=="matter" {"d:e:other"} else {"d:e:s"};
                    db.seed(&store,&ctx,&fence,&format!("UPDATE app.cli_agent_turns SET updated_at=2 WHERE session_key='{key}' AND turn_id='t'")).await;
                }
                if mode=="forgotten"{db.seed(&store,&ctx,&fence,"UPDATE app.sync_head SET privacy_epoch=privacy_epoch+1").await;}
                if mode=="matter"{
                    let bad=http("POST",&path,json!({"text":{"results":{"1":{"pages":[{"action":"create"}]}}}})).await;
                    assert_eq!(bad["ok"],false);
                    assert!(bad["errors"][0].as_str().unwrap().contains("第 1 页"));
                    let mut invalid=(0..10).map(synthetic_page).collect::<Vec<_>>();
                    invalid[8]["title"]=invalid[0]["title"].clone();
                    let bad=http("POST",&path,json!({"text":{"results":{"1":{"pages":invalid}}}})).await;
                    assert!(bad["errors"][0].as_str().unwrap().contains("第 9 页"),"{bad}");
                    let written:i64=sqlx::query_scalar("SELECT count(*) FROM app.matter_pages").fetch_one(&db.admin).await.unwrap();
                    assert_eq!(written,0);
                }
                let answer=match mode {
                    "busy"=>json!({"pages":[synthetic_page(1)]}),
                    "chapter"|"negative-review" if round==0=>json!({"sections":[{"paragraphs":[{"text":"合成草稿","refs":[1,2]}]}]}),
                    "negative-review"=>json!({"supported":false}),
                    "chapter"=>json!({"supported":true}),
                    "group"|"group-busy"=>json!({"items":[{"id":"1","project":"target"},{"id":"2","project":"target"}]}),
                    _=>json!({"pages":(0..10).map(synthetic_page).collect::<Vec<_>>(),"notStored":"raw-response-marker"})
                };
                // A waiting sorting range releases the unrelated matters
                // lane. D22 gathers both requests into this task in order.
                let input=match mode {
                    "fallback"=>json!({"text":{"skip":[1]}}),
                    "group-last"|"group-last-main"=>json!({"text":{"results":{"1":{"pages":[synthetic_page(1)]},"2":{"items":[]}}}}),
                    "siblings"|"siblings-existing"|"independent"=>json!({"text":{"results":{"1":{"pages":[synthetic_page(1)]},"2":{"pages":[synthetic_page(2)]}}}}),
                    "group-rename"|"group-merge"=>{
                        let keys=if mode=="group-merge"{json!(["repo","repo-old"])}else{json!(["repo"])};
                        json!({"text":{"results":{"1":{"items":[],"projects":[{"keys":keys,"name":"repo-main"}]},"2":{"pages":[synthetic_page(1)]},"3":{"pages":[synthetic_page(2)]}}}})
                    }
                    "group"|"group-busy"=>{
                        assert!(material.contains("采用试验数据"));
                        json!({"text":{"results":{"1":answer,"2":{"pages":[]}}}})
                    }
                    _=>json!({"text":{"results":{"1":answer}}}),
                };
                let lock=if mode=="group-busy" {
                    // Begin from the main cursor, before the first attempt to detach.
                    db.seed(&store,&ctx,&fence,"UPDATE app.matter_sorting SET inflight=(SELECT inflight||jsonb_build_object('range_key','') FROM app.library_sort_wait) WHERE EXISTS(SELECT FROM app.library_sort_wait);
                        DELETE FROM app.library_sort_wait;
                        INSERT INTO app.library_drafts(wid,chapter_id,fingerprint,ticket,failures,next_at)
                        SELECT app.current_wid(),'page-'||k,'f',repeat('0',32)::uuid,0,0 FROM unnest(ARRAY['a','b']) k").await;
                    let mut lock=db.admin.begin().await.unwrap();
                    sqlx::query("SELECT chapter_id FROM app.library_drafts WHERE chapter_id='page-b' FOR UPDATE")
                        .fetch_one(&mut *lock).await.unwrap();
                    Some(lock)
                } else { None };
                let first=if mode=="matter" {
                    let (a,b)=tokio::join!(http("POST",&path,input.clone()),http("POST",&path,input.clone()));
                    assert_eq!(a,b);a
                } else {http("POST",&path,input.clone()).await};
                if let Some(lock)=lock {lock.rollback().await.unwrap();}
                assert_eq!(first["done"],true,"{mode} {round} remaining={} issues={}",first["remaining"],first["errors"]);
                if !matches!(mode,"forgotten"|"changed"|"source-turn"){
                    assert_eq!(first,http("POST",&path,input).await);
                }
            }
            let status:String=sqlx::query_scalar("SELECT status FROM app.organizer_requests ORDER BY serial DESC LIMIT 1").fetch_one(&db.admin).await.unwrap();
            if mode.starts_with("group-last") {
                assert_eq!(status,"dropped");
                run(job()).await.unwrap();
                if mode=="group-last-main" {
                    let cursor:String=sqlx::query_scalar("SELECT page_cursor FROM app.matter_sorting").fetch_one(&db.admin).await.unwrap();
                    assert_eq!(cursor,"");
                    run(job()).await.unwrap();
                }
                let retried:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.library_sort_wait w JOIN app.organizer_requests r ON r.source_id=w.inflight->>'key' AND r.version=(w.inflight->>'started')::bigint WHERE r.status='waiting' AND jsonb_array_length(w.inflight->'pages')=2)").fetch_one(&db.admin).await.unwrap();
                assert!(retried,"{mode}");
                return;
            }
            if matches!(mode,"group-merge"|"group-rename"|"siblings"|"siblings-existing"|"independent") {
                let statuses:Vec<(String,i32)>=sqlx::query_as("SELECT status,tries FROM app.organizer_requests ORDER BY serial").fetch_all(&db.admin).await.unwrap();
                let mut expected=vec![("accepted".to_string(),0),(if mode=="independent"{"accepted"}else{"dropped"}.to_owned(),0)];
                if mode.starts_with("group") {
                    expected.push(("accepted".into(),0));
                    let third:i64=sqlx::query_scalar("SELECT count(*) FROM app.matter_pages WHERE project_key='z-other'").fetch_one(&db.admin).await.unwrap();
                    assert_eq!(third,1,"{mode}");
                }
                assert_eq!(statuses,expected,"{mode}");
                let n:i64=sqlx::query_scalar("SELECT count(*) FROM app.matter_pages").fetch_one(&db.admin).await.unwrap();
                assert_eq!(n,match mode {"siblings"=>1,"independent"=>2,_=>3},"{mode}");
                return;
            }
            assert_eq!(status,match mode{_ if revoked=>"dropped","changed"|"source-turn"|"forgotten"|"before-read"|"between"=>"dropped","fallback"=>"skipped",_=>"accepted"},"{mode}");
            if matches!(mode,"chapter"|"negative-review"){
                let n:i64=sqlx::query_scalar("SELECT count(*) FROM app.library_drafts WHERE ciphertext IS NOT NULL AND review_cipher=''").fetch_one(&db.admin).await.unwrap();
                assert_eq!(n,i64::from(mode=="chapter"));
                if mode=="negative-review" {
                    let rejected:i64=sqlx::query_scalar("SELECT count(*) FROM app.library_drafts WHERE failures=3 AND review_cipher='' AND inflight='{}'").fetch_one(&db.admin).await.unwrap();
                    assert_eq!(rejected,1);
                }
            } else {
                if mode=="matter" {
                    let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.matter_pages").fetch_one(&db.admin).await.unwrap();
                    assert_eq!(count,8);
                }
                if mode=="group"{
                    let placed:i64=sqlx::query_scalar("SELECT count(*) FROM app.matter_pages WHERE project_key='target'").fetch_one(&db.admin).await.unwrap();
                    assert_eq!(placed,2,"the first slice must be part of the D22 submission");
                }
                if mode=="group-busy" {
                    let retained:(bool,i64)=sqlx::query_as("SELECT documents @> ARRAY['a','b'],(SELECT count(*) FROM app.library_sort_wait) FROM app.library_actions").fetch_one(&db.admin).await.unwrap();
                    assert_eq!(retained,(true,1));
                }
                if matches!(mode,"switch-after"|"disable-after"|"delete-after"|"library-off"|"parked"|"offline"|"offline-other") {
                    let saved:(i64,String,i64,String)=sqlx::query_as("SELECT (SELECT count(*) FROM app.matter_pages),inflight->>'organizer',(inflight->>'confirmed_at')::bigint,inflight->>'key' FROM app.matter_state").fetch_one(&db.admin).await.unwrap();
                    assert_eq!((saved.0,saved.1.as_str()),(8,"b"));
                    db.seed(&store,&ctx,&fence,"UPDATE app.external_bots SET last_seen_at=1").await;
                    second.store(mode=="offline-other",Ordering::SeqCst);
                    let next=run(job()).await.unwrap().unwrap();
                    let waiting:(i64,i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.matter_pages WHERE project_key='repo'),(SELECT count(*) FROM app.library_actions),next_at,(inflight->>'confirmed_at')::bigint FROM app.matter_state WHERE project_key='repo'").fetch_one(&db.admin).await.unwrap();
                    assert_eq!((waiting.0,waiting.1,waiting.3),(8,1,saved.2));
                    assert!(waiting.2>saved.2);
                    if mode=="offline-other" {
                        let progress:i64=sqlx::query_scalar("SELECT covered_until FROM app.matter_state WHERE project_key='z-other'").fetch_one(&db.admin).await.unwrap();
                        assert_eq!(progress,123);
                        return;
                    }
                    assert!(next>tokio::time::Instant::now()+Duration::from_secs(20),"{mode}");
                    if matches!(mode,"parked"|"delete-after") {
                        ELAPSED.scope(Duration::from_secs(1801),run(job())).await.unwrap();
                        let due:i64=sqlx::query_scalar("SELECT next_at FROM app.matter_state").fetch_one(&db.admin).await.unwrap();
                        assert_eq!(due,i64::MAX);
                        if mode=="parked" {
                            let owner=context(db.wid,Principal::User("local-owner".into())).await;
                            let source=core_domain::domains::library::Snapshot{owner_user_id:"local-owner".into(),..Default::default()};
                            let mut tx=store.write(&owner,&fence).await.unwrap();
                            tx.ensure_library_settings().await.unwrap();
                            assert_eq!(tx.library_unknown(&source,saved.2+1_800_000,None).await.unwrap()[0]["key"],saved.3);
                            tx.library_close_unknown(&source,&saved.3,saved.2+1_800_000).await.unwrap();
                            tx.commit().await.unwrap();
                            let n:i64=sqlx::query_scalar("SELECT count(*) FROM app.library_actions").fetch_one(&db.admin).await.unwrap();
                            assert_eq!(n,0);
                            return;
                        }
                    }
                    match mode {
                        "offline"=>db.seed(&store,&ctx,&fence,"UPDATE app.external_bots SET last_seen_at=extract(epoch FROM clock_timestamp())*1000").await,
                        "library-off"=>disabled.store(true,Ordering::SeqCst),
                        _=>{
                            let mut wake=store.subscribe();
                            let mut tx=store.write(&ctx,&fence).await.unwrap();
                            if mode=="delete-after" {
                                tx.organizer_release("b").await.unwrap();
                            } else {
                                changed.store(true,Ordering::SeqCst);
                                tx.organizer_cancel(None).await.unwrap();
                            }
                            tx.commit().await.unwrap();
                            assert_eq!(wake.try_recv().unwrap().topic,"library.matters");
                            let due:i64=sqlx::query_scalar("SELECT next_at FROM app.matter_state").fetch_one(&db.admin).await.unwrap();
                            assert_eq!(due,0);
                            if mode=="delete-after" {
                                db.seed(&store,&ctx,&fence,"DELETE FROM app.external_bots WHERE bot_id='b'").await;
                            }
                        }
                    }
                }
                if mode=="change-on-resume" {
                    db.seed(&store,&ctx,&fence,"UPDATE app.cli_agent_sessions SET repo_root='/other' WHERE key='d:e:s'").await;
                }
                if mode=="busy" {
                    let pending:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.matter_state WHERE (inflight->>'prepared')::boolean AND (inflight->>'confirmed_at')::bigint>0)").fetch_one(&db.admin).await.unwrap();
                    assert!(pending,"the deferred edit and receipt must commit together");
                }
                if mode=="cooldown"{
                    db.seed(&store,&ctx,&fence,"UPDATE app.organizer_state SET rest_until=9223372036854775807").await;
                }
                if mode=="mid-write"{
                    let staged:i64=sqlx::query_scalar("SELECT count(*) FROM app.library_actions").fetch_one(&db.admin).await.unwrap();
                    assert_eq!(staged,1);
                    db.seed(&store,&ctx,&fence,"UPDATE app.sync_head SET privacy_epoch=privacy_epoch+1").await;
                    let remaining:i64=sqlx::query_scalar("SELECT count(*) FROM app.library_actions").fetch_one(&db.admin).await.unwrap();
                    assert_eq!(remaining,0);
                }
                ELAPSED.scope(Duration::from_secs(60),run(job())).await.unwrap();
                let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.matter_pages WHERE project_key IN ('repo','target')").fetch_one(&db.admin).await.unwrap();
                assert_eq!(count,match mode{"matter"|"old-generation"|"offline"|"cooldown"=>10,"library-off"|"change-on-resume"|"mid-write"|"switch-after"|"disable-after"|"delete-after"=>8,"group"|"group-busy"=>2,"fallback"|"busy"=>1,"large"=>200,_=>0},"{mode}");
                let pending:i64=sqlx::query_scalar("SELECT count(*) FROM app.library_actions").fetch_one(&db.admin).await.unwrap();
                assert_eq!(pending,0,"{mode}");
            }
            let raw:String=sqlx::query_scalar("SELECT json_agg(r)::text FROM app.organizer_requests r").fetch_one(&db.admin).await.unwrap();
            assert!(!raw.contains("raw-response-marker")&&!raw.contains("采用试验数据"));
        }).await
    }
}

#[tokio::test]
async fn concurrent_disjoint_http_submissions_complete_task_as_done() {
    isolated(|db: Database| async move {
        let store = db.store().await;
        let ctx = context(db.wid, Principal::Job(organizer::JOB.into())).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let digest = sha("nbext_fixture");
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                 INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.bots(wid,id,owner_user_id,status,name) VALUES(app.current_wid(),'b','local-owner','active','test');
                 INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,checkin_every_minutes,last_seen_at,created_at,updated_at)
                 VALUES(app.current_wid(),'b','muse','{digest}',5,extract(epoch FROM clock_timestamp())*1000,1,1)"
            ),
        )
        .await;
        let state = AppState::new(
            CancellationToken::new(),
            Config {
                core_id: "fixture".into(),
                now: SystemTime::now,
            },
            store.clone(),
            Arc::new(Owner(db.wid, Principal::ExternalBot("b".into()))),
        )
        .with_service(VaultKey::from_root(&[9; 32], None).unwrap())
        .with_service(External {
            reader: Box::new(Fake::new(true)),
            port: Box::new(Fake::new(true)),
            transport: Box::new(Fake::new(true)),
            origin: "https://test.example".into(),
            groups: None,
            signals: Signals::default(),
        });
        let workers = Workers(Box::new(Fake::new(true))).with_external(
            state.service::<External>().unwrap(),
            |lane| (lane == "matters").then(|| "b".into()),
        );
        let w = &*workers.0;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let data = json!({"turns":["本轮记录"]});
        for key in ["first", "second"] {
            let queued = w
                .inbox(
                    &mut tx,
                    work::Request {
                        instruction: "提取事实",
                        purpose: "nexagent-matters",
                        key,
                        version: 7,
                        bot: "material-owner",
                        data: &data,
                    },
                )
                .await
                .unwrap();
            assert!(matches!(queued, Answer::Pending));
        }
        tx.commit().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.organizer_state SET gather_at=0",
        )
        .await;
        let run = jobs::Run {
            state: state.clone(),
            context: ctx.clone(),
            fence: fence.clone(),
            stop: CancellationToken::new(),
            phase: jobs::Phase::Recover,
        };
        (JOBS.iter().find(|j| j.name == organizer::JOB).unwrap().run)(run)
            .await
            .unwrap();
        let app = crate::router(state);
        let http = async |method: &str, path: &str, value: Value| {
            let response = app
                .clone()
                .oneshot(
                    Http::builder()
                        .method(method)
                        .uri(path)
                        .header("authorization", "Bearer nbext_fixture")
                        .body(Body::from(if value.is_null() {
                            String::new()
                        } else {
                            value.to_string()
                        }))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            serde_json::from_slice::<Value>(&to_bytes(response.into_body(), 65536).await.unwrap())
                .unwrap()
        };
        let inbox = http("GET", "/api/ext/v1/inbox", Value::Null).await;
        let chat = get_chat(&inbox);
        let path = format!("/api/ext/v1/chats/task%3A{}/messages", &chat[5..]);
        let body1 = json!({"opKey":"k1","text":{"results":{"1":{"pages":[]}}}});
        let body2 = json!({"opKey":"k2","text":{"skip":[2]}});
        let (r1, r2) = tokio::join!(
            http("POST", &path, body1.clone()),
            http("POST", &path, body2.clone())
        );
        assert_eq!(r1["ok"], true);
        assert_eq!(r2["ok"], true);
        assert_ne!(r1["done"], r2["done"], "{r1} {r2}");
        assert!(r1["done"] == true || r2["done"] == true, "{r1} {r2}");
        let (open_tasks, outcome, report): (i64, String, Value) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM app.organizer_tasks WHERE outcome IS NULL),
                    outcome, report
             FROM app.organizer_tasks WHERE id=$1",
        )
        .bind(&chat[5..])
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(open_tasks, 0);
        assert_eq!(outcome, "done");
        assert_eq!(report["accepted"], 1);
        assert_eq!(report["skipped"], 1);
        assert_eq!(http("POST", &path, body1).await, r1);
        assert_eq!(http("POST", &path, body2).await, r2);
    })
    .await;
}
