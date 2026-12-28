use super::*;
use crate::{
    domains::{
        attachments::tests::fixture_files, feishu::JOBS, identity::EdgeEndpoint,
        todos::tests::job_context,
    },
    http::Config,
};
use axum::{
    Json, Router,
    routing::{get, post},
};
use core_domain::{
    access::{WorkspaceContext, WriteFence},
    domains::{
        feishu::{Connector, Hooks},
        identity::Key,
        shared_feishu::{self as channel, Link, transport::fixture},
    },
};
use core_store::{
    Store, WriteTx,
    domains::{
        conversations::fixture::Local,
        feishu::{Intent, PRIVATE, SEND},
    },
    postgres::{
        PgWrite,
        fixture::{Database, call, isolated},
    },
};
use core_wire::{
    domains::{
        feishu::{Approval, Report},
        shared_feishu::{Delivery, RECEIVE, Receipt, Scope},
    },
    internal::{RouteTarget, Target},
};
use futures_util::{SinkExt, StreamExt, future::BoxFuture};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    time::{Duration, SystemTime},
};
use tokio::{net::TcpListener, time::timeout};
use tokio_util::sync::CancellationToken;

struct LocalPorts;
type Reply<'a, T> = BoxFuture<'a, Result<T>>;
impl Channels for LocalPorts {
    fn private(&self, app: &str) -> Result<CancellationToken> {
        assert_eq!(app, "cli_private");
        Ok(CancellationToken::new())
    }
    fn configured(&self) -> bool {
        false
    }
    fn scan<'a>(&'a self, _: &'a str, _: i64) -> Reply<'a, ()> {
        unreachable!()
    }
    fn profile<'a>(&'a self, _: &'a str) -> Reply<'a, String> {
        Box::pin(async { Ok("fixture".into()) })
    }
    fn profile_asset<'a>(&'a self, _: &'a str) -> Reply<'a, Option<Vec<u8>>> {
        Box::pin(async { Ok(None) })
    }
    fn judge<'a>(&'a self, _: &'a Value) -> Reply<'a, Value> {
        unreachable!()
    }
}
impl Hooks<PgWrite, PgRead> for LocalPorts {
    fn check_connector<'a>(&'a self, _: &'a mut PgRead, _: &'a str, _: i64) -> Reply<'a, ()> {
        unreachable!()
    }
    fn connector<'a>(&'a self, _: &'a mut PgWrite, _: Connector<'a>) -> Reply<'a, ()> {
        unreachable!()
    }
    fn session<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Reply<'a, String> {
        Box::pin(async { Ok("fixture".into()) })
    }
    fn pending<'a>(&'a self, _: &'a mut PgWrite, _: usize) -> Reply<'a, Vec<Approval>> {
        unreachable!()
    }
    fn decide<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a Value) -> Reply<'a, Value> {
        unreachable!()
    }
    fn report_topic<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a Report,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Reply<'a, String> {
        unreachable!()
    }
}

struct Setup {
    state: WorkspaceState,
    ctx: WorkspaceContext,
    fence: WriteFence,
    link: Link,
    addr: SocketAddr,
}
impl Setup {
    async fn new(db: &Database) -> Self {
        Self::with_gateway(db, None).await
    }
    async fn with_gateway(db: &Database, gateway: Option<SocketAddr>) -> Self {
        let store = db.store().await;
        let ctx = job_context(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let cipher = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
        let secret = cipher.encrypt("synthetic-fixture").unwrap();
        db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
 INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
 INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'bot','fixture','active');
 INSERT INTO app.personal_connectors(wid,id,name,url,transport,kind,created_at) VALUES(app.current_wid(),'connector','test','','http','feishu',1);
 INSERT INTO app.personal_feishu_apps(wid,connector_id,app_id,brand,owner_open_id,app_secret,bot_id,created_at) VALUES(app.current_wid(),'connector','cli_private','feishu','alice','{secret}','bot',1);
 INSERT INTO app.feishu_destinations(wid,app_id,chat_id,chat_type,actor_open_id) VALUES(app.current_wid(),'cli_private','c','p2p','alice');
 INSERT INTO app.feishu_shared_apps VALUES(app.current_wid(),'shared-id','cli_shared','feishu','bot','robot',1)")).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let key = |n| Key::new(&[n; 32]).unwrap();
        let target = RouteTarget {
            wid: db.wid,
            target: Target::Workspace,
        };
        let link = Link::new(target, 1, key(3), key(4), &addr.to_string()).unwrap();
        let auth = Arc::new(WorkspaceAuth {
            wid: db.wid,
            store: store.clone(),
            epoch: 1,
            incoming: key(1),
            outgoing: key(2),
            endpoint: EdgeEndpoint::Loopback(addr),
        });
        let setup = || WorkspaceFeishu {
            wid: db.wid,
            auth: auth.clone(),
            cipher: WorkspaceCipher::from_root(&[7; 32], None).unwrap(),
            vault: VaultKey::from_root(&[9; 32], None).unwrap(),
            hooks: Arc::new(LocalPorts),
            channels: Arc::new(LocalPorts),
            shared: Some(SharedApp {
                app: "cli_shared".into(),
                bot: "bot".into(),
                open_id: "robot".into(),
                link: Link::new(
                    target,
                    1,
                    key(4),
                    key(3),
                    &gateway.unwrap_or(addr).to_string(),
                )
                .unwrap(),
            }),
        };
        let state = WorkspaceState::new(
            CancellationToken::new(),
            Config {
                core_id: "test".into(),
                now: SystemTime::now,
            },
            store,
            auth.clone(),
        )
        .with_service(jobs::Authorization(ctx.clone()))
        .with_service(Links(Arc::new(Local)));
        assert!(matches!(
            state.clone().with_feishu(setup()),
            Err(CoreError::MissingService)
        ));
        let state = state
            .with_service(fixture_files(ctx.clone()))
            .with_feishu(setup())
            .unwrap();
        let router = crate::router(state.clone());
        let stop = state.shutdown.clone();
        tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(stop.cancelled_owned())
                .await
                .unwrap()
        });
        Self {
            ctx,
            fence,
            state,
            addr,
            link,
        }
    }
    fn run(&self, name: &str) -> BoxFuture<'static, Result<Option<tokio::time::Instant>>> {
        let j = JOBS.iter().find(|j| j.name == name).unwrap();
        (j.run)(jobs::Run {
            state: self.state.clone(),
            context: self.ctx.clone(),
            fence: self.fence.clone(),
            phase: jobs::Phase::Tick,
            stop: self.state.shutdown.child_token(),
        })
    }
    async fn deliver(&self, mid: &str) -> Result<Receipt> {
        let scope = Scope {
            app_id: "cli_shared".into(),
            tenant_key: "t".into(),
            actor_open_id: "alice".into(),
            chat_id: "shared-chat".into(),
            group: false,
            binding_version: 1,
            identity_version: 1,
        };
        let mut d = Delivery {
            source_key: channel::source(&scope, "message", mid),
            scope,
            destination: self.link.target,
            message_id: mid.into(),
            kind: "message".into(),
            event: message("shared-chat", mid),
            digest: String::new(),
        };
        d.digest = channel::digest(&d);
        self.link.post(RECEIVE, &d).await
    }
    async fn queue(&self) {
        let mut tx = self
            .state
            .store()
            .unwrap()
            .write(&self.ctx, &self.fence)
            .await
            .unwrap();
        assert!(
            tx.enqueue_feishu(&Intent {
                source: "reply:test",
                app: "cli_private",
                chat: "c",
                conversation: "conv",
                actor: "alice",
                audience: "private",
                root: None,
                target: None,
                job: None,
                subscription: None,
                kind: None,
                scenario: "conversation",
                inline: false,
                part: 0,
                content: json!({"text":"reply"}).to_string(),
                msg_type: "text"
            })
            .await
            .unwrap()
        );
        tx.commit().await.unwrap();
    }
}
impl Drop for Setup {
    fn drop(&mut self) {
        self.state.shutdown.cancel();
    }
}
fn message(chat: &str, id: &str) -> Value {
    json!({"sender":{"tenant_key":"t","sender_type":"user","sender_id":{"open_id":"alice"}},"message":{"chat_type":"p2p","chat_id":chat,"message_id":id,"message_type":"text","content":json!({"text":"hello"}).to_string()}})
}

#[tokio::test]
async fn signed_shared_http_delivery_returns_the_same_committed_receipt() {
    isolated(|db| async move {
        let setup = Setup::new(&db).await;
        let receipt = setup.deliver("first").await.unwrap();
        assert!(!receipt.receipt_id.is_empty());
        assert_eq!(
            receipt.receipt_id,
            setup.deliver("first").await.unwrap().receipt_id
        );
        let rows: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.personal_feishu_messages WHERE app_id='cli_shared'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(rows, 1);
        let url = format!("http://{}/feishu/s/0123456789012345678901", setup.addr);
        let http=reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        assert_eq!(http.get(&url).send().await.unwrap().status(),410);
        let digest=core_domain::legacy_digest::hash("0123456789012345678901");
        db.seed(setup.state.store().unwrap(),&setup.ctx,&setup.fence,
            &format!("INSERT INTO app.feishu_flows(wid,kind,generation,stage,owner_id,scan_digest,url,expires_at)
            VALUES(app.current_wid(),'register',gen_random_uuid(),'qr','bot','{digest}','https://accounts.feishu.cn/qr',floor(extract(epoch FROM clock_timestamp())*1000)+60000)")).await;
        for request in [http.get(&url),http.head(&url)]{
            let r=request.send().await.unwrap();
            assert_eq!(r.status(),302);
            assert_eq!(r.headers()["location"],"https://accounts.feishu.cn/qr");
        }
    })
    .await
}

async fn provider(s: &Setup, ws: SocketAddr) -> (SocketAddr, tokio::sync::mpsc::Receiver<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (out, rx) = tokio::sync::mpsc::channel(4);
    let router = Router::new()
        .route(
            "/open-apis/auth/v3/tenant_access_token/internal",
            post(|| async { Json(json!({"code":0,"tenant_access_token":"test"})) }),
        )
        .route(
            "/open-apis/bot/v3/info",
            get(|| async { Json(json!({"code":0,"bot":{"open_id":"robot"}})) }),
        )
        .route(
            "/open-apis/event/v1/connection",
            get(|| async { Json(json!({"code":0,"online_instance_cnt":0})) }),
        )
        .route(
            "/callback/ws/endpoint",
            post(move || async move {
                Json(json!({"code":0,"data":{"URL":format!("ws://{ws}/?service_id=1")}}))
            }),
        )
        .route(
            "/open-apis/im/v1/messages",
            post(move |Json(v): Json<Value>| async move {
                out.send(v).await.unwrap();
                Json(json!({"code":0,"data":{"message_id":"posted"}}))
            }),
        );
    let stop = s.state.shutdown.clone();
    tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(stop.cancelled_owned())
            .await
            .unwrap()
    });
    (addr, rx)
}
#[tokio::test]
async fn reply_sent_by_worker_records_real_http_receipt() {
    isolated(|db| async move {
        let setup = Setup::new(&db).await;
        setup.queue().await;
        let (http, mut rx) = provider(&setup, setup.addr).await;
        fixture::provider(http, setup.addr, setup.run(SEND))
            .await
            .unwrap();
        let body = rx.try_recv().unwrap();
        assert_eq!(body["receive_id"], "c");
        assert!(rx.try_recv().is_err());
        let id: String = sqlx::query_scalar(
            "SELECT message_id FROM app.feishu_delivery_parts WHERE state='sent'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(id, "posted");
    })
    .await
}
#[tokio::test]
async fn deleted_bot_rejects_ingress_and_queued_reply() {
    async fn run(db: Database) {
        let setup = Setup::new(&db).await;
        setup.queue().await;
        let store = setup.state.store().unwrap();
        db.seed(
            store,
            &setup.ctx,
            &setup.fence,
            "UPDATE app.bots SET status='deleted'",
        )
        .await;
        let mut tx = store.write(&setup.ctx, &setup.fence).await.unwrap();
        let (_, cleaner) = FeishuCleanup::registration();
        use core_domain::domains::bots::{Cleanup, Phase};
        cleaner
            .clean(
                &mut tx,
                Cleanup {
                    bot: "bot",
                    operation: "test",
                    phase: Phase::Finish,
                    cursor: "",
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let (http, mut rx) = provider(&setup, setup.addr).await;
        assert!(matches!(
            setup.deliver("gone").await,
            Err(CoreError::Forbidden)
        ));
        fixture::provider(http, setup.addr, setup.run(SEND))
            .await
            .unwrap();
        assert!(rx.try_recv().is_err());
        let closed:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.personal_feishu_messages) AND NOT EXISTS(SELECT FROM app.feishu_delivery_parts WHERE state IN ('sent','sending','pending'))").fetch_one(&db.admin).await.unwrap();
        assert!(closed);
    }
    isolated(run).await
}
async fn socket_rounds(db: Database, rounds: usize) {
    let setup = Setup::new(&db).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws = listener.local_addr().unwrap();
    let (http, _) = provider(&setup, ws).await;
    let worker = tokio::spawn(fixture::provider(http, ws, setup.run(PRIVATE)));
    timeout(Duration::from_secs(12),async{
 for i in 0..rounds{
 let mut socket=tokio_tungstenite::accept_async(listener.accept().await.unwrap().0).await.unwrap();
 socket.send(fixture::event(json!({"header":{"event_type":"im.message.receive_v1","app_id":"cli_private"},"event":message("c",&format!("m{i}"))}))).await.unwrap();
 loop{
 if let Some(code)=fixture::ack(socket.next().await.unwrap().unwrap()){
 assert_eq!(code,200);break;
 }
 }
 if i+1==rounds {setup.state.shutdown.cancel();}
 else { socket.close(None).await.unwrap(); }
 }
 worker.await.unwrap().unwrap();
 }).await.unwrap();
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.personal_feishu_messages WHERE app_id='cli_private'",
    )
    .fetch_one(&db.admin)
    .await
    .unwrap();
    assert_eq!(count, rounds as i64);
    let status: String = sqlx::query_scalar("SELECT connection FROM app.personal_feishu_apps")
        .fetch_one(&db.admin)
        .await
        .unwrap();
    assert_ne!(status, "connected");
}
#[tokio::test]
async fn dedicated_socket_accepts_and_acknowledges_message() {
    isolated(|db| socket_rounds(db, 1)).await;
}
#[tokio::test]
async fn dedicated_socket_reconnects_after_disconnect() {
    isolated(|db| socket_rounds(db, 2)).await;
}

// Method/path pairs from D01 legacy-public.tsv c2fd00f8f. Require the
// domain-specific response even when the caller lacks owner privileges.
#[tokio::test]
async fn legacy_feishu_routes_reach_the_owner_check_or_scan() {
    use crate::http::RequestAuth;
    use axum::{
        body::{Body, to_bytes},
        http::{Request, request::Parts},
    };
    use core_domain::ports::Call;
    use core_wire::public::RouteId;
    use tower::ServiceExt;
    struct Member(WorkspaceContext);
    impl RequestAuth for Member {
        fn authorize<'a>(
            &'a self,
            _: RouteId,
            _: &'a Parts,
            _: &'a Call,
        ) -> Reply<'a, WorkspaceContext> {
            Box::pin(async move { Ok(self.0.clone()) })
        }
    }
    async fn scenario(db: Database) {
        let store = db.store().await;
        let ctx = core_store::test_support::workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let router = crate::router(WorkspaceState::new(
            CancellationToken::new(),
            Config {
                core_id: "test".into(),
                now: SystemTime::now,
            },
            store,
            Arc::new(Member(ctx)),
        ));
        for (method, path) in [
            ("POST", "/api/feishu/bind/start"),
            ("POST", "/api/feishu/delete"),
            ("GET", "/api/feishu/deliveries"),
            ("POST", "/api/feishu/deliveries/reconcile"),
            ("GET", "/api/feishu/destinations"),
            ("GET", "/api/feishu/group-avatar"),
            ("GET", "/api/feishu/groups"),
            ("POST", "/api/feishu/groups/save"),
            ("GET", "/api/feishu/jev/decisions"),
            ("GET", "/api/feishu/jev/defaults"),
            ("POST", "/api/feishu/jev/defaults"),
            ("POST", "/api/feishu/receiver"),
            ("POST", "/api/feishu/register/cancel"),
            ("POST", "/api/feishu/register/start"),
            ("POST", "/api/feishu/save"),
            ("GET", "/api/feishu/stickers"),
            ("POST", "/api/feishu/stickers/create"),
            ("POST", "/api/feishu/stickers/delete"),
            ("GET", "/api/feishu/stickers/image"),
            ("HEAD", "/api/feishu/stickers/image"),
            ("POST", "/api/feishu/stickers/import"),
            ("POST", "/api/feishu/stickers/update"),
            ("GET", "/api/feishu/subscriptions"),
            ("POST", "/api/feishu/subscriptions"),
            ("POST", "/api/feishu/toggle"),
            ("POST", "/api/feishu/user-auth/cancel"),
            ("POST", "/api/feishu/user-auth/start"),
            ("GET", "/feishu/s/{token}"),
            ("HEAD", "/feishu/s/{token}"),
        ] {
            let body = json!({"id":"unknown","action":"cancel","evidence":"test"});
            let req = Request::builder()
                .method(method)
                .uri(path.replace("{token}", "expired"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let response = router.clone().oneshot(req).await.unwrap();
            let scan = path.starts_with("/feishu/s/");
            assert_eq!(
                response.status(),
                if scan { 410 } else { 403 },
                "{method} {path}"
            );
            if !scan && method != "HEAD" {
                let bytes = to_bytes(response.into_body(), 8192).await.unwrap();
                assert!(
                    String::from_utf8_lossy(&bytes).contains("仅主人可"),
                    "{method} {path}"
                );
            }
        }
    }
    isolated(scenario).await
}

async fn rejected_scan(db: Database, hang: bool) {
    use core_store::domains::feishu::AUTHORIZE;
    use core_wire::domains::shared_feishu::{Packet, REGISTER_SCAN, ScanRoute};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let setup = Setup::with_gateway(&db, Some(addr)).await;
    let begins = Arc::new(AtomicUsize::new(0));
    let scans = Arc::new(AtomicUsize::new(0));
    let begin = begins.clone();
    let scan = scans.clone();
    let target = setup.link.target;
    let router=Router::new().route("/oauth/v1/app/registration",post(move ||async move{
        begin.fetch_add(1,Ordering::SeqCst);
        Json(json!({"device_code":"synthetic","verification_uri":"https://accounts.feishu.cn/qr","expires_in":900}))
    })).route(REGISTER_SCAN,post(move |Json(packet):Json<Packet>|async move {
        let (_,route)=channel::verify::<ScanRoute>(&Key::new(&[4;32]).unwrap(),target,1,REGISTER_SCAN,&packet).unwrap();
        assert_eq!(route.digest.len(),64);
        scan.fetch_add(1,Ordering::SeqCst);
        if hang {std::future::pending::<()>().await;}
        Json(json!({"ok":false}))
    }));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    db.seed(setup.state.store().unwrap(),&setup.ctx,&setup.fence,"INSERT INTO app.feishu_flows(wid,kind,generation,stage,owner_id) VALUES(app.current_wid(),'register',gen_random_uuid(),'preparing','bot')").await;
    let start = tokio::time::Instant::now();
    timeout(
        Duration::from_secs(9),
        fixture::provider(addr, addr, setup.run(AUTHORIZE)),
    )
    .await
    .unwrap()
    .unwrap();
    if hang {
        assert!(start.elapsed() >= Duration::from_secs(5))
    }
    let result:(String,bool)=sqlx::query_as("SELECT stage,step_receipt IS NOT NULL AND scan_cipher IS NULL AND scan_digest IS NULL AND url IS NULL AND payload IS NULL FROM app.feishu_flows").fetch_one(&db.admin).await.unwrap();
    assert_eq!(result, ("error".into(), true));
    fixture::provider(addr, addr, setup.run(AUTHORIZE))
        .await
        .unwrap();
    assert_eq!(
        (begins.load(Ordering::SeqCst), scans.load(Ordering::SeqCst)),
        (1, 1)
    );
    server.abort();
}
#[tokio::test]
async fn rejected_gateway_scan_closes_the_attempt_without_resending() {
    isolated(|db| rejected_scan(db, false)).await
}
#[tokio::test]
async fn gateway_scan_timeout_closes_the_attempt_without_resending() {
    isolated(|db| rejected_scan(db, true)).await
}
#[tokio::test]
async fn shutdown_leaves_unclaimed_authorization_and_profile_work_pending() {
    use core_store::domains::feishu::{AUTHORIZE, PROFILE};
    isolated(|db|async move{
        let setup=Setup::new(&db).await;
        db.seed(setup.state.store().unwrap(),&setup.ctx,&setup.fence,"INSERT INTO app.feishu_flows(wid,kind,generation,stage,owner_id) VALUES(app.current_wid(),'register',gen_random_uuid(),'preparing','bot');
            UPDATE app.personal_feishu_apps SET profile_status='pending'").await;
        setup.state.shutdown.cancel();
        for name in [AUTHORIZE,PROFILE] {
            assert!(fixture::provider(setup.addr,setup.addr,setup.run(name)).await.unwrap().is_none());
        }
        let unchanged:bool=sqlx::query_scalar("SELECT stage='preparing' AND step_attempt IS NULL AND (SELECT profile_status='pending' FROM app.personal_feishu_apps) FROM app.feishu_flows").fetch_one(&db.admin).await.unwrap();
        assert!(unchanged);
    }).await
}

#[tokio::test]
async fn profile_drains_an_already_sent_update_through_its_receipt() {
    use core_store::domains::feishu::PROFILE;
    assert!(
        matches!(JOBS.iter().find(|j|j.name==PROFILE).unwrap().stop,jobs::Stop::Drain(d) if d==crate::http::DRAIN_TIMEOUT)
    );
    isolated(|db| async move {
        let setup = Setup::new(&db).await;
        db.seed(
            setup.state.store().unwrap(),
            &setup.ctx,
            &setup.fence,
            "UPDATE app.personal_feishu_apps SET profile_status='pending'",
        )
        .await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = setup.state.shutdown.clone();
        let router = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code":0,"tenant_access_token":"test"})) }),
            )
            .route(
                "/open-apis/application/v7/applications/cli_private/base",
                axum::routing::patch(move || async move {
                    stop.cancel();
                    tokio::task::yield_now().await;
                    Json(json!({"code":0}))
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        fixture::provider(addr, addr, setup.run(PROFILE))
            .await
            .unwrap();
        assert!(setup.state.shutdown.is_cancelled());
        let state: (String, bool) = sqlx::query_as(
            "SELECT profile_status,profile_receipt IS NOT NULL FROM app.personal_feishu_apps",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(state, ("publication".into(), true));
        server.abort();
    })
    .await
}
