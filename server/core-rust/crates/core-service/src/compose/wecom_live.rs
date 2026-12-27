//! D20 live WeCom installation and toggle-enable wiring.
//! Only a writer-fenced instance may dial; disable or fence loss drops the
//! socket immediately; duplicate inbound messages are deduplicated in PostgreSQL.
use super::*;
use crate::{composition::WorkspaceWecom, domains::wecom::Wecom};
use core_domain::{
    access::{WorkspaceContext, WriteFence},
    domains::{vault::VaultKey, wecom::text},
    legacy_crypto::WorkspaceCipher,
};
use core_store::{Store, WriteTx, domains::runtime::bridge::Workspace};
use serde_json::Value;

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

pub(super) async fn enable(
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

pub(super) fn notify_disabled(state: &http::AppState) {
    if let Ok(api) = state.service::<Wecom>() {
        api.changed.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        extract::ws::{Message as WsMsg, WebSocket, WebSocketUpgrade},
        routing::get,
    };
    use core_domain::{
        access::{Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification},
        domains::finance::Reply,
        ports::Authorize,
    };
    use core_store::postgres::fixture::{Database, call, isolated};
    use core_wire::{
        internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
        public::RouteId,
    };
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::{Notify, mpsc};
    use tokio::time::timeout;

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
        let ctx = owner_ctx(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let root = [17u8; 32];
        let cipher = WorkspaceCipher::from_root(&root, None).unwrap();
        let vault = VaultKey::from_root(&root, None).unwrap();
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

        let auth = Arc::new(crate::domains::identity::WorkspaceAuth {
            store: store.clone(),
            wid: db.wid,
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
        let state = http::AppState::new(
            CancellationToken::new(),
            http::Config {
                core_id: "core".into(),
                now: std::time::SystemTime::now,
            },
            store,
            Arc::new(OwnerAuth(db.wid)),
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
            registry: Arc::new(PeerStub),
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
            endpoint,
        });
        (state, ctx, fence)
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
            notify_disabled(&state);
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
}
