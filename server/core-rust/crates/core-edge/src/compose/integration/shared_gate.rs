//! Isolated writer databases, real signed G/W routers and synthetic peers.
use super::*;
use crate::domains::{
    finance::FinanceEdge,
    shared_feishu::{JOBS, Shared, gate::SharedGate},
};
use crate::http::jobs::{Phase, Run};
use core_domain::domains::{
    finance::{Reply, Stock},
    shared_feishu::{self as channel, transport::fixture},
};
use core_service::composition::{SummaryModel, WorkspaceFinance};
use core_wire::domains::shared_feishu::*;
use futures_util::{SinkExt, StreamExt};
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering::SeqCst},
};
use tokio::sync::Notify;
use tokio::time::timeout;

struct NoModel;
impl SummaryModel for NoModel {
    fn complete<'a>(
        &'a self,
        _: Uuid,
        _: &'a str,
        _: &'a str,
        _: Value,
        _: i64,
    ) -> Reply<'a, String> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}
#[derive(Default)]
struct Probe {
    ownership: Mutex<(i64, String)>,
    changes: AtomicUsize,
    online: AtomicUsize,
    opened: AtomicUsize,
    sends: AtomicUsize,
    inbound: Notify,
    acknowledged: Notify,
    started: Notify,
    release: Notify,
    zero_mode: AtomicUsize,
}
impl Probe {
    fn change(&self, version: i64, owner: &str) {
        *self.ownership.lock().unwrap() = (version, owner.to_owned());
    }
    fn current(&self) -> Value {
        let o = self.ownership.lock().unwrap();
        json!({"managed":true,"appId":"app","version":o.0,"owner":o.1})
    }
    async fn serve(self: &Arc<Self>, http: TcpListener, sock: TcpListener) {
        let ws = sock.local_addr().unwrap();
        let (read, write, online, sends, connect) = (
            self.clone(),
            self.clone(),
            self.clone(),
            self.clone(),
            self.clone(),
        );
        let api = Router::new()
            .route(
                "/api/v1/finance/channels/feishu",
                get(move || async move {
                    if read.zero_mode.load(SeqCst) == 5 {
                        (axum::http::StatusCode::SERVICE_UNAVAILABLE, Json(json!({})))
                    } else {
                        (axum::http::StatusCode::OK, Json(read.current()))
                    }
                })
                .post(move |Json(v): Json<Value>| async move {
                    write.changes.fetch_add(1, SeqCst);
                    assert_eq!(write.online.load(SeqCst), 0);
                    let old = write.current();
                    assert_eq!(old["version"], v["expectedVersion"]);
                    assert_eq!(v["appId"], "app");
                    write.change(
                        old["version"].as_i64().unwrap() + 1,
                        v["owner"].as_str().unwrap(),
                    );
                    if write.zero_mode.load(SeqCst) == 4 {
                        return (axum::http::StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
                    }
                    (axum::http::StatusCode::OK, Json(write.current()))
                }),
            )
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code":0,"tenant_access_token":"fixture"})) }),
            )
            .route(
                "/open-apis/event/v1/connection",
                get(move || async move {
                    match online.zero_mode.load(SeqCst) {
                        1 => Json(json!({"code":0})),
                        2 => Json(json!({"code":0,"online_instance_cnt":1})),
                        3 => {
                            online.change(9, "stock");
                            Json(json!({"code":0,"online_instance_cnt":0}))
                        }
                        _ => {
                            Json(json!({"code":0,"online_instance_cnt":online.online.load(SeqCst)}))
                        }
                    }
                }),
            )
            .route(
                "/callback/ws/endpoint",
                post(move || async move {
                    Json(json!({"code":0,"data":{"URL":format!("ws://{ws}/?service_id=1")}}))
                }),
            )
            .route(
                "/open-apis/im/v1/messages",
                post(move || async move {
                    sends.sends.fetch_add(1, SeqCst);
                    sends.started.notify_one();
                    sends.release.notified().await;
                    Json(json!({"code":0,"data":{"message_id":"fixture"}}))
                }),
            );
        let sockets = async move {
            while let Ok((peer, _)) = sock.accept().await {
                let mut socket = tokio_tungstenite::accept_async(peer).await.unwrap();
                connect.opened.fetch_add(1, SeqCst);
                assert_eq!(connect.online.fetch_add(1, SeqCst), 0);
                loop {
                    tokio::select! {
                        peer=socket.next()=>{
                            let Some(Ok(frame))=peer else{break};
                            if frame.is_close(){break;}
                            if let Some(code)=fixture::ack(frame){
                                assert_eq!(code,200);
                                connect.acknowledged.notify_one();
                            }
                        },
                        _=connect.inbound.notified()=>{
                            socket.send(fixture::event(json!({
                                "header":{"app_id":"app","event_type":"im.message.receive_v1"},
                                "event":{"sender":{"tenant_key":"tenant","sender_type":"user","sender_id":{"open_id":"actor"}},
                                         "message":{"chat_type":"p2p","chat_id":"chat","message_id":"inbound","content":json!({"text":"hello"}).to_string()}}
                            }))).await.unwrap();
                        }
                    }
                }
                connect.online.fetch_sub(1, SeqCst);
            }
        };
        tokio::join!(async { axum::serve(http, api).await.unwrap() }, sockets);
    }
}
#[tokio::test]
async fn shared_gate_signed_transfer_drains_real_socket_and_does_not_wait_for_ready() {
    isolated(|db: Database| async move {
        timeout(Duration::from_secs(50), scenario_gate(db))
            .await
            .expect("shared channel stalled");
    })
    .await
}

async fn scenario_gate(db: Database) {
    let dir = Folder::new();
    let (_n, n) = socket().await;
    let (internal, callback) = socket().await;
    let (workspace, w) = socket().await;
    let (provider, p) = socket().await;
    let (ws_server, ws) = socket().await;
    let probe = Arc::new(Probe::default());
    probe.change(1, "core");
    let fake = probe.clone();
    let provider_task = tokio::spawn(async move { fake.serve(provider, ws_server).await });
    let stock = || {
        Stock::new(
            &format!("http://{p}"),
            "s".repeat(32),
            "inst".into(),
            "core".into(),
            Some("app".into()),
        )
        .unwrap()
    };
    let primary: Uuid =
        sqlx::query_scalar("SELECT wid FROM control.workspace WHERE legacy_key='two'")
            .fetch_one(&db.admin)
            .await
            .unwrap();
    let store = db.edge_store().await;
    let ctx = identity::job_context(db.wid, 1, &call()).await.unwrap();
    let fence = ctx.claim(&store, &call()).await.unwrap();
    let (wctx, _) = core_store::test_support::workspace(primary, 1);
    let wf = wctx.claim(&db.other, &call()).await.unwrap();
    let root = core_domain::domains::identity::random::<32>().unwrap();
    let secret = WorkspaceCipher::from_root(&root, None)
        .unwrap()
        .encrypt("synthetic-fixture")
        .unwrap();
    let base = format!("http://{p}");
    db.seed(&store,&ctx,&fence,&format!("
       INSERT INTO control.users VALUES('{0}','local-owner','owner','active',1,1,NULL,'owner@example.org');
       INSERT INTO control.workspaces VALUES('{0}','personal','core',1,'local-owner','local','active',1,1);
       INSERT INTO control.memberships VALUES('{0}','personal','local-owner','active',1,1);
       INSERT INTO control.external_identities VALUES('{0}','ext','local-owner','native-v1','{base}','one','active',1,NULL);
       INSERT INTO control.identity_provider VALUES('{0}',1,'nex-user','{base}','Local','ext',TRUE,1);
       INSERT INTO control.identity VALUES('{0}','{base}','one','{primary}',clock_timestamp(),NULL,1);
       INSERT INTO control.shared_feishu_apps(wid,connector_id,app_id,brand,app_secret,bot_id,bot_open_id,user_scopes_json,connection,created_at,profile_revision)
         VALUES('{0}','fs','app','feishu','{secret}','bot','open','[]','idle',1,0);
       INSERT INTO control.feishu_account_bindings(wid,app_id,tenant_key,open_id,issuer,subject)
          VALUES('{0}','app','tenant','actor','{base}','one');
       INSERT INTO control.feishu_private_chats VALUES('{0}','app','tenant','chat','actor',1)",db.wid)).await;
    db.seed(&db.other,&wctx,&wf,&format!("
       INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
       INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
       INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
       INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'bot','personal','local-owner','active');
       INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id) VALUES(app.current_wid(),'bot','local-owner','personal') ON CONFLICT DO NOTHING;
       INSERT INTO app.agent_roles VALUES(app.current_wid(),'personal','local-owner','finance_assistant','bot');
       INSERT INTO app.feishu_shared_apps VALUES(app.current_wid(),'fs','app','feishu','bot','open',1);
       INSERT INTO app.personal_connectors(wid,id,name,url,transport,provider,account,kind,enabled,version,credential,tools_json,created_at)
          VALUES(app.current_wid(),'fin','Stock','https://example.invalid','http','mcp',NULL,'stock-finance',1,3,NULL,'[]',1);
       INSERT INTO app.stock_finance_bindings(wid,instance_id,issuer,subject,grant_id,lease,expires_at,connector_id)
          VALUES(app.current_wid(),'inst','{base}','one','grant','fixture',9999999999999,'fin')")).await;
    let root_path = dir.key("root");
    std::fs::write(&root_path, root).unwrap();
    let cfg = Settings {
        wecom_inventory: None,
        wecom_inventory_sha256: None,
        wid: db.wid,
        cut_id: db.cut,
        cut_epoch: 1,
        core_id: "core".into(),
        primary,
        workspace_epoch: 1,
        legacy: Default::default(),
        workspace: w,
        node: n,
        issuer: p,
        origin: "http://127.0.0.1:8080".into(),
        #[cfg(unix)]
        workspace_socket: None,
        #[cfg(unix)]
        node_socket: None,
        ui: None,
        protection: dir.0.clone(),
        g_to_w: dir.key("gw"),
        w_to_g: dir.key("wg"),
        g_to_n: dir.key("gn"),
        bridge: dir.key("bridge"),
        index: dir.key("index"),
        root: root_path,
        shared_feishu: Some(
            serde_json::from_value(json!({"app":"app","disconnected":1,"catchup":"unconfirmed"}))
                .unwrap(),
        ),
    };
    let stop = CancellationToken::new();
    let auth = WorkspaceAuth {
        store: db.other.clone(),
        wid: primary,
        epoch: 1,
        incoming: Key::load(&cfg.g_to_w).unwrap(),
        outgoing: Key::load(&cfg.w_to_g).unwrap(),
        endpoint: EdgeEndpoint::Loopback(callback),
    };
    let wcfg = workspace::Settings {
        protection: ProtectionLog::open_workspace(&dir.0, db.cut, primary).unwrap(),
        auth,
        bridge: Key::load(&cfg.bridge).unwrap(),
        public_core: "core".into(),
        workspace_core: "personal".into(),
        origin: cfg.origin.clone(),
        cipher: WorkspaceCipher::from_root(&root, None).unwrap(),
        channel_keys: workspace::ChannelKeys::from_root(&root).unwrap(),
        shared_feishu: Some(
            serde_json::from_value(json!({"app":"app","bot":"bot","open_id":"open"})).unwrap(),
        ),
        files_key: WorkspaceCipher::from_root(&root, None).unwrap(),
        apple: None,
        collector: None,
        vault: VaultKey::from_root(&root, None).unwrap(),
    };
    let worker = workspace::assemble(db.other.clone(), wcfg, stop.child_token())
        .await
        .unwrap();
    let f = worker
        .state
        .service::<core_service::domains::feishu::Feishu>()
        .unwrap();
    let chat = worker
        .state
        .service::<core_service::domains::conversations::Links>()
        .unwrap()
        .0
        .clone();
    let state = worker
        .state
        .as_ref()
        .clone()
        .with_finance(WorkspaceFinance {
            wid: primary,
            edge: f.auth.clone(),
            stock: stock(),
            chat,
            key: WorkspaceCipher::from_root(&root, None).unwrap(),
            model: Arc::new(NoModel),
        })
        .unwrap();
    let finance = state
        .service::<core_service::domains::finance::Finance>()
        .unwrap();
    let wtask = tokio::spawn(async move {
        axum::serve(workspace, core_service::router(state))
            .await
            .unwrap()
    });
    let app = compose(store.clone(), cfg, stop.clone()).await.unwrap();
    app.public
        .service::<ProtectionLog>()
        .unwrap()
        .activate(&store)
        .await
        .unwrap();
    let shared = app
        .public
        .service::<Arc<Shared>>()
        .unwrap()
        .as_ref()
        .clone();
    let (public, internal_state) = crate::composition::feishu::install_channels(
        app.public,
        app.internal,
        shared.clone(),
        Some(stock()),
    )
    .unwrap();
    let gate = public.service::<SharedGate>().unwrap();
    assert!(Arc::ptr_eq(
        &gate,
        &internal_state.service::<SharedGate>().unwrap()
    ));
    assert!(Arc::ptr_eq(
        &public.service::<FinanceEdge>().unwrap(),
        &internal_state.service::<FinanceEdge>().unwrap()
    ));
    let routes = crate::internal_router(internal_state).layer(axum::middleware::from_fn(
        move |req: axum::extract::Request, next: axum::middleware::Next| async move {
            fixture::provider(p, ws, next.run(req)).await
        },
    ));
    let gtask = tokio::spawn(async move { axum::serve(internal, routes).await.unwrap() });
    let issue = || Run {
        state: public.clone(),
        context: ctx.clone(),
        fence: fence.clone(),
        stop: stop.child_token(),
        phase: Phase::Tick,
    };
    let socket_job = JOBS
        .iter()
        .find(|j| j.name == "feishu.connection")
        .unwrap()
        .run;
    let start = || tokio::spawn(fixture::provider(p, ws, socket_job(issue())));
    let ready = async || {
        timeout(Duration::from_secs(8), async {
            loop {
                let a = store
                    .read(&ctx)
                    .await
                    .unwrap()
                    .feishu_channel_source("app")
                    .await
                    .unwrap();
                if a.connected && probe.online.load(SeqCst) == 1 {
                    return a.generation.unwrap();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap()
    };
    let link = &f.shared.as_ref().unwrap().link;
    let q = ChannelReady {
        app: "app".into(),
        bot: "bot".into(),
        connector: "fs".into(),
        open_id: "open".into(),
        identity: core_domain::legacy_digest::hash(&json!([base, "one"]).to_string()),
        instance: "inst".into(),
        core: "core".into(),
        version: 1,
        generation: Uuid::new_v4(),
        challenge: Uuid::new_v4(),
    };
    let target = link.target;
    let forward = &shared.links.iter().find(|l| l.target == target).unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(4))
        .build()
        .unwrap();
    let post = async |packet: &Packet| {
        client
            .post(format!("http://{w}{CHANNEL_READY}"))
            .json(packet)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    };
    let signed = channel::sign(&forward.outbound, target, 1, CHANNEL_READY, &q).unwrap();
    assert_eq!(post(&signed).await, 200);
    assert_ne!(post(&signed).await, 200);
    assert_ne!(
        post(&channel::sign(&link.outbound, target, 1, CHANNEL_READY, &q).unwrap()).await,
        200
    );
    assert_ne!(
        post(&channel::sign(&forward.outbound, target, 2, CHANNEL_READY, &q).unwrap()).await,
        200
    );
    let mut wrong = q.clone();
    wrong.open_id = "wrong".into();
    assert!(forward.channel_ready(&wrong).await.is_err());
    let _held = finance.channel.lock().await;
    assert!(
        timeout(Duration::from_secs(2), forward.channel_ready(&q))
            .await
            .unwrap()
            .is_ok()
    );
    // Missing count, nonzero count and an invalid target role are all fenced.
    for blocked in [1, 2] {
        probe.zero_mode.store(blocked, SeqCst);
        assert!(start().await.unwrap().is_err());
        assert!(
            fixture::provider(p, ws, gate.transfer("app", 1, "paused", &call()))
                .await
                .is_err()
        );
        assert_eq!(probe.changes.load(SeqCst), 0);
    }
    probe.zero_mode.store(0, SeqCst);
    db.seed(
        &db.other,
        &wctx,
        &wf,
        "UPDATE app.bots SET status='deleted' WHERE id='bot'",
    )
    .await;
    assert!(start().await.unwrap().is_err());
    db.seed(
        &db.other,
        &wctx,
        &wf,
        "UPDATE app.bots SET status='active' WHERE id='bot'",
    )
    .await;
    let first = start();
    let original = ready().await;
    assert!(start().await.unwrap().is_err());
    assert_eq!(probe.opened.load(SeqCst), 1);
    // Drive an actual signed dispatch, including the receipt after W commit.
    probe.inbound.notify_one();
    timeout(Duration::from_secs(5), probe.acknowledged.notified())
        .await
        .unwrap();
    let route = JOBS
        .iter()
        .find(|j| j.name == core_store::domains::shared_feishu::ROUTER)
        .unwrap()
        .run;
    route(issue()).await.unwrap();
    let (landed,registered):(bool,bool)=sqlx::query_as(
        "SELECT EXISTS(SELECT FROM app.personal_feishu_messages WHERE wid=$1 AND message_id='inbound'),
               EXISTS(SELECT FROM control.feishu_router_inbox WHERE wid=$2 AND message_id='inbound' AND target_wid=$1 AND state='routed')"
    ).bind(primary).bind(db.wid).fetch_one(&db.admin).await.unwrap();
    assert!(landed && registered);
    // No traffic. Ownership changes still close and register the old generation.
    probe.change(2, "paused");
    timeout(Duration::from_secs(7), first)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        store
            .read(&ctx)
            .await
            .unwrap()
            .feishu_channel_closed("app")
            .await
            .unwrap()
    );
    probe.change(1, "core");
    assert!(start().await.unwrap().is_err());
    probe.change(3, "core");
    let lost = start();
    ready().await;
    probe.zero_mode.store(5, SeqCst);
    timeout(Duration::from_secs(7), lost)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(start().await.unwrap().is_err());
    assert_eq!(probe.online.load(SeqCst), 0);
    probe.zero_mode.store(0, SeqCst);
    let second = start();
    let next = ready().await;
    assert_ne!(original, next);
    let scope = Scope {
        app_id: "app".into(),
        tenant_key: "tenant".into(),
        chat_id: "chat".into(),
        actor_open_id: "actor".into(),
        group: false,
        binding_version: 1,
        identity_version: 1,
    };
    let build = |key: &str| SendPart {
        scope: scope.clone(),
        source_key: key.into(),
        part: 0,
        uuid: Uuid::new_v4().to_string(),
        operation: "send".into(),
        msg_type: "text".into(),
        target_id: None,
        content: "{}".into(),
        inline: false,
    };
    let original = build("original");
    let send = Command::Send(original.clone());
    let inflight = async { link.dispatch(&send).await };
    let transfer = async {
        timeout(Duration::from_secs(5), probe.started.notified())
            .await
            .unwrap();
        let mut tx = db.other.write(&wctx, &wf).await.unwrap();
        let pending = tx
            .finance_start_channel("channel:app", "3:paused", None, "core")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(!pending.unknown);
        assert!(
            timeout(Duration::from_secs(2), forward.channel_ready(&q))
                .await
                .unwrap()
                .is_err()
        );
        let release = async {
            timeout(Duration::from_secs(5), async {
                loop {
                    let src = store
                        .read(&ctx)
                        .await
                        .unwrap()
                        .feishu_channel_source("app")
                        .await
                        .unwrap();
                    if src.generation.is_none() && probe.online.load(SeqCst) == 0 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(probe.changes.load(SeqCst), 0);
            assert!(gate.transfer("app", 3, "stock", &call()).await.is_err());
            let blocked = link.dispatch(&Command::Send(build("blocked"))).await;
            assert_ne!(blocked.state, "sent");
            assert_eq!(probe.sends.load(SeqCst), 1);
            probe.release.notify_one();
        };
        let (out, ()) = tokio::join!(finance.managed.transfer("app", 3, "paused"), release);
        let actual = out.unwrap();
        assert_eq!(actual["owner"], "paused");
        assert_eq!(actual["version"], 4);
    };
    let (result, ()) = tokio::join!(inflight, transfer);
    assert_eq!(result.state, "sent");
    second.await.unwrap().unwrap();
    assert_eq!(probe.changes.load(SeqCst), 1);
    let prior: Outcome = link
        .post(COMMAND, &Command::Lookup(original))
        .await
        .unwrap();
    assert_eq!(prior.state, "sent");
    // A restarted gate cannot use a static handoff with an outstanding W receipt.
    let client_g = public
        .service::<Arc<crate::domains::identity::Gateway>>()
        .unwrap();
    let (a, b) = client_g.as_ref().clone().install(stop.child_token());
    let (restarted, _) =
        crate::composition::feishu::install_channels(a, b, shared, Some(stock())).unwrap();
    probe.change(5, "core");
    let mut reboot = issue();
    reboot.state = restarted;
    assert!(fixture::provider(p, ws, socket_job(reboot)).await.is_err());
    assert_eq!(probe.opened.load(SeqCst), 3);
    probe.zero_mode.store(3, SeqCst);
    assert!(finance.managed.transfer("app", 5, "paused").await.is_err());
    assert_eq!(probe.changes.load(SeqCst), 1);
    probe.zero_mode.store(4, SeqCst);
    assert!(finance.managed.transfer("app", 9, "core").await.is_err());
    assert_eq!(probe.changes.load(SeqCst), 2);
    assert_eq!(
        finance.managed.ownership("app").await.unwrap()["version"],
        10
    );
    assert_eq!(probe.changes.load(SeqCst), 2);
    stop.cancel();
    gtask.abort();
    wtask.abort();
    provider_task.abort();
}
