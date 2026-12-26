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
            .with_service(External{port:Box::new(Fake{connected:true}),reader:Box::new(Fake{connected:true}),transport:Box::new(Fake{connected:true}),origin:"https://test.example".into(),groups:None,signals:Signals::default()});
        let workers=Workers(Box::new(Fake{connected:true})).with_external(state.service::<External>().unwrap(),|lane|(lane=="matters").then(||"b".into()));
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
            port: Box::new(Fake { connected: false }),
            reader: Box::new(Fake { connected: false }),
            transport: Box::new(Fake { connected: false }),
            origin: String::new(),
            groups: None,
            signals: Signals::default(),
        });
        let workers = Workers(Box::new(Fake { connected: false }))
            .with_external(ext.clone(), |_| Some("b".into()));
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
