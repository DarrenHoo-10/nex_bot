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
            tx.library_lock().await?;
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

#[tokio::test]
async fn actual_library_material_apply_review_and_replay() {
    for mode in [
        "matter",
        "chapter",
        "group",
        "changed",
        "forgotten",
        "before-read",
        "mid-write",
        "busy",
        "large",
        "between",
        "fallback",
    ] {
        isolated(move |db|async move{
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
            if mode=="group" {
                db.seed(&store,&ctx,&fence,"INSERT INTO app.matter_sorting(wid,id,since,failures,next_at) VALUES(app.current_wid(),1,100,0,0);
                    INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
                    SELECT app.current_wid(),k,'w','local-owner',k,'事项 · '||k,'','workspace','active',1,1,1,k FROM unnest(ARRAY['a','b']) k;
                    INSERT INTO app.matter_pages SELECT wid,id,id,'[]','',false,1,'[]','[]',1,'{}',1 FROM app.kb_books").await;
            }
            let (services,workers,counter)=if mode=="large" {
                library::tests::large_organizer_fixture(&db,&store,&ctx,&fence).await
            } else {
                let (s,w)=library::tests::organizer_fixture(mode);
                (s,w,Default::default())
            };
            let state=AppState::new(CancellationToken::new(), Config {core_id:"fixture".into(),now:SystemTime::now},
                store.clone(),Arc::new(Owner(db.wid,Principal::ExternalBot("b".into()))))
                .with_service(VaultKey::from_root(&[9;32],None).unwrap()).with_service(services);
            let changed=Arc::new(AtomicBool::new(false));
            let choice=changed.clone();
            let sources=Arc::new(library::LibrarySources::new(state.service().unwrap(),Arc::new(workers),move |_|Some(if choice.load(Ordering::SeqCst){"other"}else{"b"}.into())));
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
            let name=if mode=="chapter"{"library.drafts"}else{"library.matters"};
            let run=library::JOBS.iter().find(|j|j.name==name).unwrap().run;
            for round in 0..if mode=="chapter"{2}else{1} {
                run(job()).await.unwrap();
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
                let expected=match mode { "group"=>"合成事项","chapter" if round==1=>"合成草稿","chapter"=>"概述",_=>"采用试验数据" };
                assert!(material.contains(expected),"source {mode} {round}");
                if mode=="chapter" {assert!(material.contains("甲") && material.contains("乙"));}
                if mode=="changed"{changed.store(true,Ordering::SeqCst);}
                if mode=="forgotten"{db.seed(&store,&ctx,&fence,"UPDATE app.sync_head SET privacy_epoch=privacy_epoch+1").await;}
                if mode=="matter"{
                    let bad=http("POST",&path,json!({"text":{"results":{"1":{"pages":[{"action":"create"}]}}}})).await;
                    assert_eq!(bad["ok"],false);
                    assert!(bad["errors"][0].as_str().unwrap().contains("第 1 页"));
                }
                let answer=match mode {
                    "busy"=>json!({"pages":[synthetic_page(1)]}),
                    "chapter" if round==0=>json!({"sections":[{"paragraphs":[{"text":"合成草稿","refs":[1,2]}]}]}),
                    "chapter"=>json!({"supported":true}),
                    "group"=>json!({"items":[{"id":"1","project":"target"},{"id":"2","project":"target"}]}),
                    _=>json!({"pages":(0..10).map(synthetic_page).collect::<Vec<_>>(),"notStored":"raw-response-marker"})
                };
                // A waiting sorting range releases the unrelated matters
                // lane. D22 gathers both requests into this task in order.
                let input=match mode {
                    "fallback"=>json!({"text":{"skip":[1]}}),
                    "group"=>{
                        assert!(material.contains("采用试验数据"));
                        json!({"text":{"results":{"1":answer,"2":{"pages":[]}}}})
                    }
                    _=>json!({"text":{"results":{"1":answer}}}),
                };
                let first=http("POST",&path,input.clone()).await;
                assert_eq!(first["done"],true,"{mode} {round} remaining={} issues={}",first["remaining"],first["errors"]);
                if !matches!(mode,"forgotten"|"changed"){
                    assert_eq!(first,http("POST",&path,input).await);
                }
            }
            let status:String=sqlx::query_scalar("SELECT status FROM app.organizer_requests ORDER BY serial DESC LIMIT 1").fetch_one(&db.admin).await.unwrap();
            assert_eq!(status,match mode{"changed"|"forgotten"|"before-read"|"between"=>"dropped","fallback"=>"skipped",_=>"accepted"},"{mode}");
            if mode=="chapter"{
                let n:i64=sqlx::query_scalar("SELECT count(*) FROM app.library_drafts WHERE ciphertext IS NOT NULL AND review_cipher=''").fetch_one(&db.admin).await.unwrap();
                assert_eq!(n,1);
            } else {
                if mode=="matter" {
                    let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.matter_pages").fetch_one(&db.admin).await.unwrap();
                    assert_eq!(count,8);
                }
                if mode=="group"{
                    let placed:i64=sqlx::query_scalar("SELECT count(*) FROM app.matter_pages WHERE project_key='target'").fetch_one(&db.admin).await.unwrap();
                    assert_eq!(placed,2,"the first slice must be part of the D22 submission");
                }
                if mode=="busy" {
                    let pending:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.matter_state WHERE (inflight->>'prepared')::boolean AND (inflight->>'confirmed_at')::bigint>0)").fetch_one(&db.admin).await.unwrap();
                    assert!(pending,"the deferred edit and receipt must commit together");
                }
                if mode=="mid-write"{
                    let staged:i64=sqlx::query_scalar("SELECT count(*) FROM app.library_actions").fetch_one(&db.admin).await.unwrap();
                    assert_eq!(staged,1);
                    db.seed(&store,&ctx,&fence,"UPDATE app.sync_head SET privacy_epoch=privacy_epoch+1").await;
                    let remaining:i64=sqlx::query_scalar("SELECT count(*) FROM app.library_actions").fetch_one(&db.admin).await.unwrap();
                    assert_eq!(remaining,0);
                }
                run(job()).await.unwrap();
                let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.matter_pages WHERE project_key IN ('repo','target')").fetch_one(&db.admin).await.unwrap();
                assert_eq!(count,match mode{"matter"=>10,"mid-write"=>8,"group"=>2,"fallback"|"busy"=>1,"large"=>200,_=>0},"{mode}");
                let pending:i64=sqlx::query_scalar("SELECT count(*) FROM app.library_actions").fetch_one(&db.admin).await.unwrap();
                assert_eq!(pending,0,"{mode}");
            }
            let raw:String=sqlx::query_scalar("SELECT json_agg(r)::text FROM app.organizer_requests r").fetch_one(&db.admin).await.unwrap();
            assert!(!raw.contains("raw-response-marker")&&!raw.contains("采用试验数据"));
        }).await
    }
}
