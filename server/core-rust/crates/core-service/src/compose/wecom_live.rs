//! D20 live WeCom installation and supervisor/control-plane verification.
//! Only a writer-fenced, cutover-authorized instance may dial; disable or
//! fence loss drops the socket immediately; duplicate inbound messages are
//! deduplicated in PostgreSQL.
use super::*;
use crate::composition::WorkspaceWecom;
use core_domain::{domains::vault::VaultKey, legacy_crypto::WorkspaceCipher};
use core_store::domains::runtime::bridge::Workspace;

pub(super) fn install(
    state: http::AppState,
    auth: Arc<WorkspaceAuth>,
    key: WorkspaceCipher,
    vault: VaultKey,
) -> Result<http::AppState> {
    let chat = state.service::<domains::conversations::Links>()?.0.clone();
    let workspace = state.service::<Arc<Workspace>>()?;
    state.with_wecom(WorkspaceWecom {
        wid: auth.wid,
        edge: auth,
        key,
        vault,
        chat,
        approvals: Arc::new(workspace.bridge()),
        session: "desktop-owner".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::wecom::Wecom;
    use axum::{
        Router,
        body::{Body, to_bytes},
        extract::ws::{Message as WsMsg, WebSocket, WebSocketUpgrade},
        http::Request as HttpRequest,
        routing::get,
    };
    use core_domain::{
        access::{
            Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification,
            WorkspaceContext, WriteFence,
        },
        domains::{
            finance::Reply,
            wecom::{Registry, UNOWNED, text},
        },
        ports::Authorize,
    };
    use core_store::{
        Store, WriteTx,
        postgres::fixture::{Database, call, isolated},
    };
    use core_wire::{
        internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
        public::RouteId,
    };
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::{Notify, mpsc};
    use tokio::time::timeout;
    use tower::ServiceExt;

    async fn enable(
        state: &http::AppState,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        id: &str,
        data: &Value,
    ) -> Result<Value> {
        let api = state.service::<Wecom>()?;
        let store = state.store()?;
        let prev = store
            .read(ctx)
            .await?
            .wecom_app_at_version(id, &data["version"])
            .await?;
        let account = text(&prev["wecom_bot_id"], 128)?;
        let check = if prev["verified_at"].is_number() {
            "held"
        } else {
            "available"
        };
        api.registry.update(ctx.wid(), check, account, id).await?;
        let mut tx = store.write(ctx, fence).await?;
        let body = tx
            .wecom_change("toggle", id, data, &api.key, api.chat.as_ref())
            .await?;
        tx.commit().await?;
        api.changed.notify_one();
        Ok(body)
    }

    struct OwnerAuth(Uuid);
    impl GrantVerifier for OwnerAuth {
        async fn verify(&self, v: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(v.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::User("local-owner".into()),
                Default::default(),
                1,
                Some(Session {
                    id: "desktop-owner".into(),
                    version: 1,
                }),
            ))
        }
    }
    impl http::RequestAuth for OwnerAuth {
        fn authorize<'a>(
            &'a self,
            route: RouteId,
            parts: &'a axum::http::request::Parts,
            call: &'a Call,
        ) -> futures_util::future::BoxFuture<'a, Result<WorkspaceContext>> {
            Box::pin(async move {
                let raw = serde_json::to_vec(&RouteEnvelope {
                    version: ROUTE_VERSION,
                    wid: self.0,
                    target: Target::Workspace,
                    route: format!("{} {}", parts.method, route.0),
                    session_id: Some("desktop-owner".into()),
                    session_version: Some(1),
                    cut_epoch: 1,
                    request_id: Uuid::new_v4(),
                    deadline: i64::MAX,
                    nonce: "wecom-test".into(),
                })
                .unwrap();
                self.check(
                    SignedEnvelope {
                        raw: &raw,
                        signature: b"fixture",
                    },
                    parts.method.as_str(),
                    route,
                    call,
                )
                .await
            })
        }
    }

    async fn owner_ctx(wid: Uuid) -> WorkspaceContext {
        let auth = OwnerAuth(wid);
        let req = axum::http::Request::post("/api/wecom/toggle")
            .body(())
            .unwrap();
        http::RequestAuth::authorize(
            &auth,
            RouteId("/api/wecom/toggle"),
            &req.into_parts().0,
            &call(),
        )
        .await
        .unwrap()
    }

    async fn setup_app(
        db: &Database,
        store: PgStore,
        endpoint: String,
        enabled: bool,
    ) -> (http::AppState, WorkspaceContext, WriteFence) {
        setup_app_with_registry(db, store, endpoint, enabled, Arc::new(PeerStub)).await
    }

    async fn setup_app_with_registry(
        db: &Database,
        store: PgStore,
        endpoint: String,
        enabled: bool,
        registry: Arc<dyn Registry>,
    ) -> (http::AppState, WorkspaceContext, WriteFence) {
        let ctx = owner_ctx(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let root = [17u8; 32];
        let cipher = WorkspaceCipher::from_root(&root, None).unwrap();
        let secret = cipher.encrypt("SYNTHETIC_WECOM_SECRET").unwrap();
        let model_key = cipher.encrypt("SYNTHETIC_MODEL_KEY").unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                 INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.secrets(wid,id,ciphertext)
                   VALUES(app.current_wid(),'model-key','{model_key}');
                 INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,enabled,is_default,sort_order)
                   VALUES(app.current_wid(),'default','personal','local-owner','Test','openai','https://example.invalid','model-key','gpt-4o','active',1,true,true,1);
                 INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,model_connection_id)
                   VALUES(app.current_wid(),'bot-1','personal','local-owner','active','助手','default');
                 INSERT INTO app.personal_connectors(wid,id,workspace_id,owner_user_id,name,kind,transport,url,enabled,version,created_at)
                   VALUES(app.current_wid(),'wecom-1','personal','local-owner','企微','wecom','http','wss://example.invalid',{en},1,1);
                 INSERT INTO app.personal_wecom_apps(wid,connector_id,wecom_bot_id,bot_secret,name,bot_id,owner_userid,connection,created_at)
                   VALUES(app.current_wid(),'wecom-1','wb-1','{secret}','企微','bot-1','owner-1','{conn}',1);",
                en = i32::from(enabled),
                conn = if enabled { "idle" } else { "disabled" },
            ),
        )
        .await;
        let state = build_state(db.wid, store, endpoint, registry);
        (state, ctx, fence)
    }

    fn build_state(
        wid: Uuid,
        store: PgStore,
        endpoint: String,
        registry: Arc<dyn Registry>,
    ) -> http::AppState {
        let root = [17u8; 32];
        let cipher = WorkspaceCipher::from_root(&root, None).unwrap();
        let vault = VaultKey::from_root(&root, None).unwrap();
        let auth = Arc::new(crate::domains::identity::WorkspaceAuth {
            store: store.clone(),
            wid,
            epoch: 1,
            incoming: core_domain::domains::identity::Key::new(
                &core_domain::domains::identity::random::<32>().unwrap(),
            )
            .unwrap(),
            outgoing: core_domain::domains::identity::Key::new(
                &core_domain::domains::identity::random::<32>().unwrap(),
            )
            .unwrap(),
            endpoint: crate::domains::identity::EdgeEndpoint::Loopback(
                "127.0.0.1:1".parse().unwrap(),
            ),
        });
        let links = Arc::new(
            super::adapters::Links::new(
                auth,
                "http://127.0.0.1:1".into(),
                Arc::new(WorkspaceCipher::from_root(&root, None).unwrap()),
                store.clone(),
            )
            .unwrap(),
        );
        let ws = Arc::new(Workspace {
            bots: links,
            tools: Arc::new(super::tools::Registry::new().unwrap()),
            origin: "http://127.0.0.1:1".into(),
            devices: Default::default(),
            public_core: "core".into(),
            workspace_core: "personal".into(),
            cipher: Arc::new(WorkspaceCipher::from_root(&root, None).unwrap()),
            vault: Arc::new(VaultKey::from_root(&root, None).unwrap()),
            zone: "Asia/Shanghai".into(),
            allowed_private_model_hosts: vec![],
        });
        let files_auth = Arc::new(DummyFiles);
        http::AppState::new(
            CancellationToken::new(),
            http::Config {
                core_id: "core".into(),
                now: std::time::SystemTime::now,
            },
            store,
            Arc::new(OwnerAuth(wid)),
        )
        .with_service(cipher)
        .with_service(VaultKey::from_root(&root, None).unwrap())
        .with_service(domains::attachments::Files {
            key: WorkspaceCipher::from_root(&root, None).unwrap(),
            objects: None,
            root: None,
            auth: files_auth.clone(),
            references: files_auth,
        })
        .with_service(Wecom {
            registry,
            key: WorkspaceCipher::from_root(&root, None).unwrap(),
            vault,
            chat: ws.clone(),
            files: Arc::new(domains::attachments::Files {
                key: WorkspaceCipher::from_root(&root, None).unwrap(),
                objects: None,
                root: None,
                auth: Arc::new(DummyFiles),
                references: Arc::new(DummyFiles),
            }),
            approvals: Arc::new(ws.bridge()),
            session: "desktop-owner".into(),
            changed: Notify::new(),
            outbound: Notify::new(),
            endpoint,
        })
    }

    struct DenyRegistry;
    impl Registry for DenyRegistry {
        fn verified<'a>(&'a self, _: Uuid, _: &'a str) -> Reply<'a, Vec<(String, String)>> {
            Box::pin(async { Err(CoreError::Forbidden) })
        }
        fn update<'a>(&'a self, _: Uuid, _: &'static str, _: &'a str, _: &'a str) -> Reply<'a, ()> {
            Box::pin(async { Err(CoreError::Forbidden) })
        }
    }

    struct PeerStub;
    impl core_domain::domains::wecom::Registry for PeerStub {
        fn verified<'a>(&'a self, _: Uuid, _: &'a str) -> Reply<'a, Vec<(String, String)>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn update<'a>(&'a self, _: Uuid, _: &'static str, _: &'a str, _: &'a str) -> Reply<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    struct DummyFiles;
    impl core_domain::domains::attachments::Authorization for DummyFiles {
        fn recheck<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a Call,
        ) -> core_domain::domains::sync_push::Pending<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    impl
        core_domain::domains::attachments::References<
            core_store::postgres::PgRead,
            core_store::postgres::PgWrite,
        > for DummyFiles
    {
        fn visible<'a>(
            &'a self,
            _: &'a mut core_store::postgres::PgRead,
            _: &'a core_domain::domains::attachments::Record,
            _: Option<&'a str>,
        ) -> core_domain::domains::sync_push::Pending<'a, bool> {
            Box::pin(async { Ok(false) })
        }
        fn retained<'a>(
            &'a self,
            _: &'a mut core_store::postgres::PgWrite,
            _: &'a core_domain::domains::attachments::Record,
        ) -> core_domain::domains::sync_push::Pending<'a, bool> {
            Box::pin(async { Ok(false) })
        }
        fn cli_bytes<'a>(
            &'a self,
            _: &'a mut core_store::postgres::PgWrite,
        ) -> core_domain::domains::sync_push::Pending<'a, i64> {
            Box::pin(async { Ok(0) })
        }
        fn cli_object<'a>(
            &'a self,
            _: &'a mut core_store::postgres::PgWrite,
            _: &'a str,
        ) -> core_domain::domains::sync_push::Pending<'a, bool> {
            Box::pin(async { Ok(false) })
        }
        fn tool<'a>(
            &'a self,
            _: &'a mut core_store::postgres::PgRead,
            _: &'a str,
        ) -> core_domain::domains::sync_push::Pending<
            'a,
            Option<core_domain::domains::attachments::Tool>,
        > {
            Box::pin(async { Ok(None) })
        }
        fn snapshot<'a>(
            &'a self,
            _: &'a mut core_store::postgres::PgRead,
            _: Option<&'a str>,
            _: &'a str,
        ) -> core_domain::domains::sync_push::Pending<
            'a,
            Option<core_domain::domains::attachments::Snapshot>,
        > {
            Box::pin(async { Ok(None) })
        }
    }

    async fn start_ws_stub() -> (
        String,
        Arc<AtomicUsize>,
        Arc<Notify>,
        Arc<Notify>,
        mpsc::UnboundedSender<Value>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/ws", listener.local_addr().unwrap());
        let connects = Arc::new(AtomicUsize::new(0));
        let connected = Arc::new(Notify::new());
        let disconnected = Arc::new(Notify::new());
        let (push_tx, push_rx) = mpsc::unbounded_channel::<Value>();
        let push_rx = Arc::new(tokio::sync::Mutex::new(push_rx));

        let c_cnt = connects.clone();
        let c_not = connected.clone();
        let d_not = disconnected.clone();
        let handle = tokio::spawn(async move {
            let app = Router::new().route(
                "/ws",
                get(move |ws: WebSocketUpgrade| {
                    let c_cnt = c_cnt.clone();
                    let c_not = c_not.clone();
                    let d_not = d_not.clone();
                    let push_rx = push_rx.clone();
                    async move {
                        ws.on_upgrade(move |mut socket: WebSocket| async move {
                            c_cnt.fetch_add(1, Ordering::SeqCst);
                            if let Some(Ok(WsMsg::Text(raw))) = socket.recv().await {
                                let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
                                if v["cmd"] == "aibot_subscribe" {
                                    let req_id = v["headers"]["req_id"].clone();
                                    let _ = socket
                                        .send(WsMsg::Text(
                                            json!({"headers":{"req_id":req_id},"errcode":0})
                                                .to_string()
                                                .into(),
                                        ))
                                        .await;
                                    c_not.notify_waiters();
                                }
                            }
                            let mut rx = push_rx.lock().await;
                            loop {
                                tokio::select! {
                                    Some(frame) = rx.recv() => {
                                        if socket.send(WsMsg::Text(frame.to_string().into())).await.is_err() {
                                            break;
                                        }
                                    }
                                    incoming = socket.recv() => {
                                        match incoming {
                                            Some(Ok(WsMsg::Close(_))) | Some(Err(_)) | None => break,
                                            _ => {}
                                        }
                                    }
                                }
                            }
                            d_not.notify_waiters();
                        })
                    }
                }),
            );
            axum::serve(listener, app).await.unwrap();
        });
        (url, connects, connected, disconnected, push_tx, handle)
    }

    #[tokio::test]
    async fn wecom_toggle_enable_connects_stub_dedups_message_and_disconnects_on_disable() {
        isolated(|db| async move {
            let (url, connects, connected, disconnected, push_tx, stub) = start_ws_stub().await;
            let store = db.store().await;
            let (state, ctx, fence) = setup_app(&db, store.clone(), url, false).await;
            let stop = CancellationToken::new();
            let job = domains::wecom::JOBS
                .iter()
                .find(|j| j.name == "wecom.channels")
                .unwrap();
            let supervisor = tokio::spawn((job.run)(http::jobs::Run {
                state: state.clone(),
                context: core_store::test_support::workspace(db.wid, 1).0,
                fence: fence.clone(),
                stop: stop.clone(),
                phase: http::jobs::Phase::Tick,
            }));

            // Disabled initially -> never connects.
            tokio::time::sleep(Duration::from_millis(150)).await;
            assert_eq!(connects.load(Ordering::SeqCst), 0);

            // Enable via toggle -> supervisor connects to local stub.
            let body = enable(
                &state,
                &ctx,
                &fence,
                "wecom-1",
                &json!({"id":"wecom-1","version":1,"enabled":true}),
            )
            .await
            .unwrap();
            assert_eq!(body["ok"], true);
            timeout(Duration::from_secs(5), connected.notified())
                .await
                .unwrap();
            assert_eq!(connects.load(Ordering::SeqCst), 1);

            // Push duplicate message twice -> processed exactly once.
            let frame = json!({
                "cmd": "aibot_msg_callback",
                "headers": {"req_id": "req-1"},
                "body": {
                    "aibotid": "wb-1",
                    "chattype": "single",
                    "from": {"userid": "owner-1"},
                    "msgid": "dup-msg-1",
                    "msgtype": "text",
                    "text": {"content": "测试企微消息"}
                }
            });
            push_tx.send(frame.clone()).unwrap();
            push_tx.send(frame).unwrap();

            timeout(Duration::from_secs(5), async {
                loop {
                    let count: i64 = sqlx::query_scalar(
                        "SELECT count(*) FROM app.personal_wecom_messages
                         WHERE wid=$1 AND message_id='dup-msg-1' AND state='completed'",
                    )
                    .bind(db.wid)
                    .fetch_one(&db.admin)
                    .await
                    .unwrap();
                    if count == 1 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            let messages: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.message WHERE wid=$1 AND bot_id='bot-1' AND role='user'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(messages, 1);

            // Disable -> disconnects immediately.
            let key = state.service::<WorkspaceCipher>().unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.wecom_disable(
                "wecom-1",
                &json!({"id":"wecom-1","version":2,"enabled":false}),
                &key,
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
            state.service::<Wecom>().unwrap().changed.notify_one();
            timeout(Duration::from_secs(5), disconnected.notified())
                .await
                .unwrap();

            stop.cancel();
            let _ = timeout(Duration::from_secs(5), supervisor).await;
            stub.abort();
        })
        .await;
    }

    #[tokio::test]
    async fn wecom_disconnects_immediately_on_fence_loss_and_blocks_unleased_dial() {
        isolated(|db| async move {
            let (url, connects, connected, disconnected, _push_tx, stub) = start_ws_stub().await;
            let store = db.store().await;
            let (state, _, fence) = setup_app(&db, store.clone(), url, true).await;
            let job = domains::wecom::JOBS
                .iter()
                .find(|j| j.name == "wecom.channels")
                .unwrap();
            let supervisor = tokio::spawn((job.run)(http::jobs::Run {
                state: state.clone(),
                context: core_store::test_support::workspace(db.wid, 1).0,
                fence: fence.clone(),
                stop: CancellationToken::new(),
                phase: http::jobs::Phase::Tick,
            }));

            timeout(Duration::from_secs(5), connected.notified())
                .await
                .unwrap();
            assert_eq!(connects.load(Ordering::SeqCst), 1);

            // Losing write permission drops the socket immediately and returns StaleFence.
            store.revoke();
            timeout(Duration::from_secs(5), disconnected.notified())
                .await
                .unwrap();
            let exit = timeout(Duration::from_secs(5), supervisor)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(exit, Err(CoreError::StaleFence));

            // An instance without write permission cannot reconnect.
            let retry = (job.run)(http::jobs::Run {
                state,
                context: core_store::test_support::workspace(db.wid, 1).0,
                fence,
                stop: CancellationToken::new(),
                phase: http::jobs::Phase::Tick,
            })
            .await;
            assert_eq!(retry, Err(CoreError::StaleFence));
            assert_eq!(connects.load(Ordering::SeqCst), 1);
            stub.abort();
        })
        .await;
    }

    async fn call_route(
        app: &Router,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut builder = HttpRequest::builder().method(method).uri(path);
        let payload = if let Some(v) = body {
            builder = builder.header("content-type", "application/json");
            Body::from(serde_json::to_vec(&v).unwrap())
        } else {
            Body::empty()
        };
        let resp = app
            .clone()
            .oneshot(builder.body(payload).unwrap())
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let raw = to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
        let json = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        (status, json)
    }

    #[tokio::test]
    async fn wecom_routes_enforce_registry_authority_and_full_control_plane_crud() {
        isolated(|db| async move {
            let store = db.store().await;
            let (denied_state, ctx, fence) = setup_app_with_registry(
                &db,
                store.clone(),
                "ws://127.0.0.1:1/ws".into(),
                false,
                Arc::new(DenyRegistry),
            )
            .await;
            let denied = http::router(&[domains::wecom::ROUTES], denied_state.clone());

            // Without cutover ownership proof: creating a new app or enabling
            // an existing app MUST fail closed with 403.
            let (status, _) = call_route(
                &denied,
                "POST",
                "/api/wecom/save",
                Some(json!({"wecomBotId":"wb-new","secret":"SYNTHETIC_SECRET","botId":"bot-1","name":"新企微"})),
            )
            .await;
            assert_eq!(status, 403);
            let (status, _) = call_route(
                &denied,
                "POST",
                "/api/wecom/toggle",
                Some(json!({"id":"wecom-1","version":1,"enabled":true})),
            )
            .await;
            assert_eq!(status, 403);

            // Editing a disabled app locally does not dial or claim a lease.
            let (status, edited) = call_route(
                &denied,
                "POST",
                "/api/wecom/save",
                Some(json!({"id":"wecom-1","version":1,"wecomBotId":"wb-1","botId":"bot-1","name":"已修改"})),
            )
            .await;
            assert_eq!(status, 200);
            assert_eq!(edited["id"], "wecom-1");

            // Switching to an authorized cutover registry enables the full
            // add / bind-start / save / toggle / delete control plane.
            let ok_state = build_state(
                db.wid,
                store.clone(),
                "ws://127.0.0.1:1/ws".into(),
                Arc::new(PeerStub),
            );
            let app = http::router(&[domains::wecom::ROUTES], ok_state);

            // Delete existing seeded app first -> enqueues app.wecom_releases.
            let (status, list) = call_route(&app, "GET", "/api/wecom", None).await;
            assert_eq!(status, 200);
            let v1 = list["apps"][0]["version"].clone();
            let (status, _) = call_route(
                &app,
                "POST",
                "/api/wecom/delete",
                Some(json!({"id":"wecom-1","version":v1})),
            )
            .await;
            assert_eq!(status, 200);
            let releases: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.wecom_releases WHERE wid=$1 AND connector_id='wecom-1'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(releases, 1);

            // Create new app -> starts enabled with 6-digit bind code.
            let (status, created) = call_route(
                &app,
                "POST",
                "/api/wecom/save",
                Some(json!({"wecomBotId":"wb-2","secret":"SYNTHETIC_SECRET_2","botId":"bot-1","name":"研发助手"})),
            )
            .await;
            assert_eq!(status, 200);
            let new_id = created["id"].as_str().unwrap().to_owned();
            let (status, state_view) = call_route(&app, "GET", "/api/wecom", None).await;
            assert_eq!(status, 200);
            assert_eq!(state_view["apps"][0]["id"], new_id);
            assert_eq!(state_view["apps"][0]["ownerBound"], false);
            assert!(
                state_view["apps"][0]["bindCode"]
                    .as_str()
                    .is_some_and(|c| c.len() == 6)
            );
            let ver = state_view["apps"][0]["version"].clone();

            // Un-cutover registry refuses /api/wecom/bind/start and editing an enabled app.
            let (status, _) = call_route(
                &denied,
                "POST",
                "/api/wecom/bind/start",
                Some(json!({"id":new_id,"version":ver})),
            )
            .await;
            assert_eq!(status, 403);
            let (status, _) = call_route(
                &denied,
                "POST",
                "/api/wecom/save",
                Some(json!({"id":new_id,"version":ver,"wecomBotId":"wb-2","botId":"bot-1","name":"改名"})),
            )
            .await;
            assert_eq!(status, 403);

            // Authorized registry refreshes bind code via /api/wecom/bind/start.
            let (status, started) = call_route(
                &app,
                "POST",
                "/api/wecom/bind/start",
                Some(json!({"id":new_id,"version":ver})),
            )
            .await;
            assert_eq!(status, 200);
            assert!(
                started["code"]
                    .as_str()
                    .is_some_and(|c| c.len() == 6 && c.bytes().all(|b| b.is_ascii_digit()))
            );

            // Archiving the bound bot pauses enabled WeCom receivers immediately.
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert_eq!(tx.wecom_pause_bot("bot-1").await.unwrap(), 1);
            tx.commit().await.unwrap();
            let (status, paused) = call_route(&app, "GET", "/api/wecom", None).await;
            assert_eq!(status, 200);
            assert_eq!(paused["apps"][0]["enabled"], false);
            assert_eq!(paused["apps"][0]["connection"], "disabled");
        })
        .await;
    }

    #[tokio::test]
    async fn wecom_unowned_receiver_refuses_to_dial_and_records_unowned_error() {
        isolated(|db| async move {
            let (url, connects, _connected, _disconnected, _push_tx, stub) = start_ws_stub().await;
            let store = db.store().await;
            let (state, _, fence) =
                setup_app_with_registry(&db, store.clone(), url, true, Arc::new(DenyRegistry))
                    .await;
            let stop = CancellationToken::new();
            let job = domains::wecom::JOBS
                .iter()
                .find(|j| j.name == "wecom.channels")
                .unwrap();
            let supervisor = tokio::spawn((job.run)(http::jobs::Run {
                state: state.clone(),
                context: core_store::test_support::workspace(db.wid, 1).0,
                fence,
                stop: stop.clone(),
                phase: http::jobs::Phase::Tick,
            }));

            timeout(Duration::from_secs(5), async {
                loop {
                    let row: (String, Option<String>) = sqlx::query_as(
                        "SELECT connection, error FROM app.personal_wecom_apps
                         WHERE wid=$1 AND connector_id='wecom-1'",
                    )
                    .bind(db.wid)
                    .fetch_one(&db.admin)
                    .await
                    .unwrap();
                    if row.0 == "error" && row.1.as_deref() == Some(UNOWNED) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(connects.load(Ordering::SeqCst), 0);

            // Real GET /api/wecom surfaces the exact UNOWNED error and does
            // not forge `connection = "idle"`.
            let app = http::router(&[domains::wecom::ROUTES], state);
            let (status, view) = call_route(&app, "GET", "/api/wecom", None).await;
            assert_eq!(status, 200);
            assert_eq!(view["apps"][0]["connection"], "error");
            assert_eq!(view["apps"][0]["error"], UNOWNED);

            stop.cancel();
            let _ = timeout(Duration::from_secs(5), supervisor).await;
            stub.abort();
        })
        .await;
    }
}
