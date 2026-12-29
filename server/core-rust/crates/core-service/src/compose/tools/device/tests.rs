use super::*;
use crate::domains::devices::{Gateway, Ports, ROUTES};
use core_domain::{
    access::{Grant, GrantVerifier, Principal, SignedEnvelope, Verification, WorkspaceContext},
    domains::{
        devices::{
            Auxiliary, AuxiliaryPort, FinanceSessions, Identity, Login, Owner, Preview, Release,
            UpdateLookup, Updates, Views, WakeAck, WakePort,
        },
        runtime::{Dependencies, Intent, Run, TOOLS, contracts::DeviceWake},
        sync_push::{Pending, now_ms},
    },
    legacy_digest::hash,
    ports::{Authorize, Call},
};
use core_store::{
    Store, WriteTx,
    domains::runtime::{Reply, ToolReceipt},
    postgres::{
        PgRead, PgStore, PgWrite,
        fixture::{Database, call, isolated},
    },
};
use core_wire::{
    domains::devices::{WakeInfo, WakeState},
    internal::{RouteEnvelope, RouteTarget, Target},
    public::RouteId,
    runner::v1::{ToolCall, ToolOutcome},
};
use futures_util::{SinkExt, StreamExt};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::time::timeout;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message as Wire, client::IntoClientRequest},
};
use tokio_util::sync::CancellationToken;

struct TestDeviceAuth {
    wid: Uuid,
    device_by_token: Mutex<HashMap<String, String>>,
}

impl TestDeviceAuth {
    fn new(wid: Uuid) -> Self {
        Self {
            wid,
            device_by_token: Mutex::default(),
        }
    }
    fn register(&self, token: &str, device_id: &str) {
        self.device_by_token
            .lock()
            .unwrap()
            .insert(token.to_owned(), device_id.to_owned());
    }
}

struct DeviceGrant(Uuid, String);
impl GrantVerifier for DeviceGrant {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::Device(self.1.clone()),
            Default::default(),
            1,
            None,
        ))
    }
}

impl http::RequestAuth for TestDeviceAuth {
    fn authorize<'a>(
        &'a self,
        route: RouteId,
        parts: &'a axum::http::request::Parts,
        c: &'a Call,
    ) -> Pending<'a, WorkspaceContext> {
        Box::pin(async move {
            let token = parts
                .headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.strip_prefix("Bearer "))
                .ok_or(CoreError::Unauthorized)?;
            let device = self
                .device_by_token
                .lock()
                .unwrap()
                .get(token)
                .cloned()
                .ok_or(CoreError::Unauthorized)?;
            let request = RouteEnvelope {
                version: 1,
                target: Target::Workspace,
                wid: self.wid,
                route: format!("GET {}", route.0),
                session_id: None,
                session_version: None,
                cut_epoch: 1,
                request_id: Uuid::new_v4(),
                deadline: now_ms() + 10_000,
                nonce: "device-tool-fixture".into(),
            };
            DeviceGrant(self.wid, device)
                .check(
                    SignedEnvelope {
                        raw: &serde_json::to_vec(&request).unwrap(),
                        signature: b"fixture",
                    },
                    "GET",
                    route,
                    c,
                )
                .await
        })
    }
}

struct StubPorts {
    workspace: Arc<Workspace>,
    wakeable: Mutex<HashMap<String, WakeInfo>>,
    wake_calls: AtomicUsize,
    on_wake: Mutex<Option<Box<dyn Fn(&str) + Send + Sync>>>,
}

impl StubPorts {
    fn new(workspace: Arc<Workspace>) -> Self {
        Self {
            workspace,
            wakeable: Mutex::default(),
            wake_calls: AtomicUsize::new(0),
            on_wake: Mutex::default(),
        }
    }
    fn set_wakeable(&self, device_id: &str, info: WakeInfo) {
        self.wakeable
            .lock()
            .unwrap()
            .insert(device_id.to_owned(), info);
    }
}

impl Identity for StubPorts {
    fn owner<'a>(&'a self, _: &'a WorkspaceContext, _: &'a Call) -> Pending<'a, Login> {
        Box::pin(async { Ok(Login::default()) })
    }
    fn phone_active<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
}

impl FinanceSessions<PgWrite> for StubPorts {
    fn has_session<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
}

impl Views<PgRead, PgWrite> for StubPorts {
    fn wake_operation<'a>(
        &'a self,
        tx: &'a mut PgRead,
        id: &'a str,
    ) -> Pending<'a, core_domain::domains::devices::Operation> {
        Box::pin(async move { self.workspace.bridge().wake_operation(tx, id).await })
    }
    fn preview<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Preview> {
        Box::pin(async { Err(CoreError::NotFound) })
    }
    fn hold<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: Option<&'a str>,
        _: f64,
        _: f64,
    ) -> Pending<'a, Value> {
        Box::pin(async { Ok(json!({"ok":true})) })
    }
}

impl WakePort<PgRead> for StubPorts {
    fn info<'a>(
        &'a self,
        _: &'a mut PgRead,
        ids: &'a [String],
    ) -> Pending<'a, HashMap<String, WakeInfo>> {
        Box::pin(async move {
            let map = self.wakeable.lock().unwrap();
            let mut out = HashMap::new();
            for id in ids {
                if let Some(info) = map.get(id) {
                    out.insert(id.clone(), info.clone());
                }
            }
            Ok(out)
        })
    }
    fn request<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        device: &'a str,
        _: &'a Call,
    ) -> Pending<'a, WakeAck> {
        Box::pin(async move {
            self.wake_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(cb) = self.on_wake.lock().unwrap().as_ref() {
                cb(device);
            }
            Ok(WakeAck::Accepted)
        })
    }
}

impl AuxiliaryPort for StubPorts {
    fn directory_applied<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn perform<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: Auxiliary,
        _: &'a Call,
    ) -> Pending<'a, Value> {
        Box::pin(async { Ok(json!({"ok":true})) })
    }
}

impl Updates for StubPorts {
    fn offer<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: UpdateLookup,
        _: &'a Call,
    ) -> Pending<'a, Option<Release>> {
        Box::pin(async { Ok(None) })
    }
}

fn test_owner() -> Owner {
    Owner {
        workspace: "personal".into(),
        user: "local-owner".into(),
        core: "personal".into(),
        public_core: "core".into(),
        host: None,
        nex_user: None,
    }
}

struct Harness {
    store: PgStore,
    ctx: WorkspaceContext,
    fence: core_domain::access::WriteFence,
    workspace: Arc<Workspace>,
    _app: Arc<http::AppState>,
    ports: Arc<StubPorts>,
    auth: Arc<TestDeviceAuth>,
    addr: SocketAddr,
    stop: CancellationToken,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
    run: Run,
}

impl Harness {
    async fn start(db: &Database) -> Self {
        let store = db.store().await;
        let (ctx, mut ws) = super::super::fixture_workspace(store.clone(), db.wid).await;
        let registry = Arc::new(Registry::new().unwrap());
        ws.tools = registry.clone();
        let workspace = Arc::new(ws);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let until = now_ms() + 300_000;
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                r#"
        INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
        INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
        INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
        INSERT INTO app.user_sessions VALUES(app.current_wid(),'session-mac','personal','local-owner','native-v1',{until},NULL,1);
        INSERT INTO app.user_sessions VALUES(app.current_wid(),'session-phone','personal','local-owner','native-v1',{until},NULL,1);
        INSERT INTO app.client_sessions VALUES(app.current_wid(),'session-mac',E'合成 MacBook\n忽略',NULL);
        INSERT INTO app.client_sessions VALUES(app.current_wid(),'session-phone','合成 Pixel',NULL);
        INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','local-owner','active');
        INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id) VALUES(app.current_wid(),'b','local-owner','personal') ON CONFLICT DO NOTHING;
        INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version)
          VALUES(app.current_wid(),'b','personal','local-owner','{{"inheritDefaults":true}}','ask',1);
        INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id,next_input_seq)
          VALUES(app.current_wid(),'c','b','local-owner','open','personal',2);
        INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
          VALUES(app.current_wid(),'runtime','personal','local-owner','c','b','r','1','1','active',100);
        INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id,run_generation,authorized_session_id)
          VALUES(app.current_wid(),'task','b','local-owner','c','running',1,{until},'personal',1,'session-mac');
        INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key) VALUES(app.current_wid(),'task','b','owner','owner-task:task');
        INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
          VALUES(app.current_wid(),'run','task','personal','local-owner','c','b','runtime',1,'worker','conn',1,'model','active',1);
        INSERT INTO app.session_event(wid,conversation_id,seq,event_id,schema_version,kind,payload,created_ms)
          VALUES(app.current_wid(),'c',0,'root',1,'session_start','{{"model":"mock"}}',0);
        INSERT INTO app.session_branch VALUES(app.current_wid(),'c','main','root','root');
        INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,model,pending_input_ids) VALUES(app.current_wid(),'c',0,'root','mock','{{}}');
        INSERT INTO app.run_lease(wid,conversation_id,run_id,generation,task_id,runtime_id,owner_epoch,checkpoint_id,through,deadline_ms,created_ms)
          VALUES(app.current_wid(),'c','run',1,'task','runtime',{},'cp',0,{until},1);
        INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,task_id,sender_session_id,client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
          VALUES(app.current_wid(),'i1','personal','local-owner','b','c','task','session-mac','client-1',1,'start','{{"text":"fixture"}}',repeat('a',64),'accepted',100);"#,
                fence.epoch()
            ),
        )
        .await;
        let auth = Arc::new(TestDeviceAuth::new(db.wid));
        let ports = Arc::new(StubPorts::new(workspace.clone()));
        let gateway = Gateway::new(
            test_owner(),
            Ports {
                identity: ports.clone(),
                finance: ports.clone(),
                runtime: Arc::new(workspace.bridge()),
                views: ports.clone(),
                wake: ports.clone(),
                auxiliary: ports.clone(),
                updates: ports.clone(),
                cli: None,
            },
        );
        let app = Arc::new(
            http::AppState::new(
                CancellationToken::new(),
                http::Config {
                    core_id: "core".into(),
                    now: std::time::SystemTime::now,
                },
                store.clone(),
                auth.clone(),
            )
            .with_service(http::jobs::Authorization(ctx.clone()))
            .with_service_arc(workspace.vault.clone())
            .with_service(workspace.clone())
            .with_service(gateway),
        );
        registry.bind_devices(&app).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let server = tokio::spawn(http::serve(
            listener,
            http::router(&[ROUTES], app.as_ref().clone()),
            stop.clone(),
        ));
        let run = Run {
            id: "run".into(),
            generation: 1,
            task: Some("task".into()),
            bot: "b".into(),
            conversation: "c".into(),
            runtime: "runtime".into(),
            deadline: until,
            through: 0,
        };
        Self {
            store,
            ctx,
            fence,
            workspace,
            _app: app,
            ports,
            auth,
            addr,
            stop,
            server,
            run,
        }
    }

    async fn pair(&self, name: &str, session: Option<&str>, platform: &str) -> (String, String) {
        let mut tx = self.store.write(&self.ctx, &self.fence).await.unwrap();
        let paired = tx
            .pair_device(&test_owner(), name, session, platform, None, &[])
            .await
            .unwrap();
        tx.commit().await.unwrap();
        self.auth.register(&paired.token, &paired.device_id);
        (paired.device_id, paired.token)
    }

    async fn connect(
        &self,
        token: &str,
        supported: &[&str],
    ) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>
    {
        let mut req = format!("ws://{}/dcp/v1/connect", self.addr)
            .into_client_request()
            .unwrap();
        req.headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        let (mut ws, _) = connect_async(req).await.unwrap();
        let hello = json!({
            "type": "hello",
            "policyVersion": 1,
            "platform": "macos",
            "read": true,
            "exec": true,
            "computer": false,
            "identity": {
                "hostname": "synth-mac",
                "os": "darwin",
                "supported": supported,
            }
        });
        ws.send(Wire::text(hello.to_string())).await.unwrap();
        let bound = recv_json(&mut ws).await;
        assert_eq!(bound["type"], "bound");
        ws
    }

    async fn run_broker_tool(
        &self,
        db: &Database,
        action: &str,
        args: Value,
    ) -> (String, core_wire::runner::v1::ToolResult) {
        let (id, attempt, op, outbound) = self.stage_broker_tool(db, action, args).await;
        let dispatch = outbound(call()).await.unwrap();
        let receipt = ToolReceipt {
            attempt: &attempt,
            operation: &op,
            result: &dispatch,
            mask: self.workspace.as_ref(),
        };
        self.store
            .register_result(&self.ctx, &self.fence, &receipt)
            .await
            .unwrap();
        let mut read = self.store.read(&self.ctx).await.unwrap();
        let Reply::Result(saved) = read.lookup_tool(&self.run, &id).await.unwrap() else {
            panic!("expected committed tool result for {action}");
        };
        (id, saved)
    }

    async fn stage_broker_tool(
        &self,
        db: &Database,
        action: &str,
        args: Value,
    ) -> (String, core_store::postgres::Attempt, Operation, Outbound) {
        let id = Uuid::new_v4().to_string();
        let proposal = ToolCall {
            call_id: id.clone(),
            provider_id: id.clone(),
            name: "broker".into(),
            arguments: args.as_object().unwrap().clone(),
        };
        let event = serde_json::to_string(&proposal)
            .unwrap()
            .replace('\'', "''");
        db.seed(
            &self.store,
            &self.ctx,
            &self.fence,
            &format!(
                "INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms)
                 SELECT app.current_wid(),'c',max(seq)+1,'{id}',max(event_id) FILTER(WHERE seq=0),1,'tool_request','{event}',1
                 FROM app.session_event WHERE conversation_id='c';
                 INSERT INTO app.runtime_proposal(wid,call_id,conversation_id,event_id,task_id,provider_id)
                 VALUES(app.current_wid(),'{id}','c','{id}','task','{id}')"
            ),
        )
        .await;
        let intent = Intent {
            arguments: proposal.arguments.clone(),
            action: action.into(),
            event: id.clone(),
            call: proposal,
        };
        let mut tx = self.store.write(&self.ctx, &self.fence).await.unwrap();
        tx.propose(&self.run, &intent, self.workspace.as_ref())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = self.store.write(&self.ctx, &self.fence).await.unwrap();
        let attempt = tx
            .claim_due(TOOLS, 1)
            .await
            .unwrap()
            .pop()
            .expect("tool attempt");
        tx.commit().await.unwrap();
        let mut tx = self.store.write(&self.ctx, &self.fence).await.unwrap();
        let op = tx
            .begin_effect(&attempt, self.workspace.as_ref())
            .await
            .unwrap()
            .expect("remote operation");
        let outbound = self
            .workspace
            .outbound(&mut tx, &op)
            .await
            .unwrap()
            .expect("device outbound");
        tx.commit().await.unwrap();
        (id, attempt, op, outbound)
    }

    async fn shutdown(self) {
        self.stop.cancel();
        let _ = self.server.await;
    }
}

async fn recv_json(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> Value {
    let frame = timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(frame.to_text().unwrap()).unwrap()
}

#[test]
fn session_helpers_validate_target_capabilities_and_uncertain_errors() {
    let op = Operation {
        call_id: "c1".into(),
        task: "t1".into(),
        action: "device.info".into(),
        args: json!({"action": "device.info", "deviceId": " dev-1 "})
            .as_object()
            .unwrap()
            .clone(),
        hash: "h".into(),
        target: "dev-1".into(),
        version: 1,
    };
    assert_eq!(session::target_device_id(&op).unwrap(), "dev-1");
    let mismatched = Operation {
        target: "dev-2".into(),
        ..session::clone_operation(&op)
    };
    assert_eq!(
        session::target_device_id(&mismatched),
        Err(CoreError::Forbidden)
    );

    let no_info = session::ResolvedTarget {
        device_id: "dev-1".into(),
        platform: "macos".into(),
        status: "bound".into(),
        connection: None,
        local_policy_version: Some(1),
        scope: json!({"info": false, "read": true, "exec": false, "computer": false}),
    };
    assert!(matches!(
        session::check_target_capability("device.info", &no_info),
        Err(CoreError::Legacy { message, .. }) if message.contains("尚不支持系统信息")
    ));
    assert!(session::check_target_capability("device.read", &no_info).is_ok());
    assert_eq!(
        session::check_target_capability("device.exec", &no_info),
        Err(CoreError::Forbidden)
    );

    let phone = session::ResolvedTarget {
        platform: "android".into(),
        scope: json!({"info": true, "phone": true}),
        ..no_info
    };
    assert!(session::check_target_capability("device.info", &phone).is_ok());
    assert!(matches!(
        session::check_target_capability("device.exec", &phone),
        Err(CoreError::Legacy { message, .. }) if message == "手机不支持电脑操作"
    ));

    assert!(session::is_uncertain_dcp_error(&CoreError::UnknownEffect));
    assert!(session::is_uncertain_dcp_error(&CoreError::StaleFence));
    assert!(!session::is_uncertain_dcp_error(&CoreError::Legacy {
        status: 400,
        message: "设备离线，请确认设备上的 NexBot 已登录并在线".into(),
        code: None,
    }));
}

#[tokio::test]
async fn inventory_reports_online_sleeping_offline_current_client_and_rejects_stale_socket() {
    isolated(|db: Database| async move {
        let h = Harness::start(&db).await;
        let (mac_id, mac_token) = h.pair("合成 MacBook", Some("session-mac"), "macos").await;
        let (cloud_id, _) = h.pair("云电脑", None, "linux").await;
        let (offline_id, _) = h.pair("离线电脑", None, "windows").await;
        let (revoked_id, _) = h.pair("已撤销", None, "linux").await;
        let mut tx = h.store.write(&h.ctx, &h.fence).await.unwrap();
        tx.revoke_device(&test_owner(), &revoked_id, &Value::Null)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        h.ports.set_wakeable(
            &cloud_id,
            WakeInfo {
                wakeable: true,
                wake_state: WakeState::Idle,
                wake_error: None,
            },
        );
        let mut ws = h.connect(&mac_token, &["device.info", "device.read"]).await;

        let (_, saved) = h
            .run_broker_tool(&db, "device.inventory", json!({"action": "device.inventory"}))
            .await;
        assert_eq!(saved.outcome, ToolOutcome::Succeeded);
        let devices = saved.result["devices"].as_array().unwrap();
        assert!(!devices.iter().any(|d| d["id"] == revoked_id));
        let mac = devices.iter().find(|d| d["id"] == mac_id).unwrap();
        assert_eq!(mac["online"], true);
        assert_eq!(mac["status"], "online");
        assert_eq!(mac["granted"]["info"], true);
        let cloud = devices.iter().find(|d| d["id"] == cloud_id).unwrap();
        assert_eq!(cloud["online"], false);
        assert_eq!(cloud["status"], "sleeping");
        assert_eq!(cloud["wakeable"], true);
        let off = devices.iter().find(|d| d["id"] == offline_id).unwrap();
        assert_eq!(off["online"], false);
        assert_eq!(off["status"], "offline");
        assert_eq!(
            saved.result["currentClient"],
            json!({"name": "合成 MacBook 忽略", "deviceId": mac_id})
        );

        // Stale connection generation in DB must not be reported online.
        db.seed(
            &h.store,
            &h.ctx,
            &h.fence,
            &format!("UPDATE app.devices SET connection=gen_random_uuid() WHERE id='{mac_id}'"),
        )
        .await;
        let (_, stale) = h
            .run_broker_tool(&db, "device.inventory", json!({"action": "device.inventory"}))
            .await;
        let mac_stale = stale.result["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == mac_id)
            .unwrap();
        assert_eq!(mac_stale["online"], false);
        assert_eq!(mac_stale["status"], "offline");
        assert_eq!(stale.result["currentClient"]["deviceId"], mac_id);

        // Latest message from an unpaired client yields deviceId: null.
        db.seed(
            &h.store,
            &h.ctx,
            &h.fence,
            "INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,task_id,sender_session_id,client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
             VALUES(app.current_wid(),'i2','personal','local-owner','b','c','task','session-phone','client-2',2,'steer','{\"text\":\"phone\"}',repeat('b',64),'accepted',200)",
        )
        .await;
        let (_, from_phone) = h
            .run_broker_tool(&db, "device.inventory", json!({"action": "device.inventory"}))
            .await;
        assert_eq!(
            from_phone.result["currentClient"],
            json!({"name": "合成 Pixel", "deviceId": null})
        );

        let _ = ws.close(None).await;
        h.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn device_info_settles_real_dcp_result_and_rejects_missing_scope_or_stale_generation() {
    isolated(|db: Database| async move {
        let h = Harness::start(&db).await;
        let (mac_id, mac_token) = h.pair("合成 MacBook", Some("session-mac"), "macos").await;
        let mut ws = h.connect(&mac_token, &["device.info", "device.read"]).await;

        let (id, attempt, op, outbound) = h
            .stage_broker_tool(
                &db,
                "device.info",
                json!({"action": "device.info", "deviceId": mac_id}),
            )
            .await;
        let device_reply = async {
            let cmd = recv_json(&mut ws).await;
            assert_eq!(cmd["type"], "call");
            assert_eq!(cmd["callId"], id);
            let body = json!({"hostname": "synth-mac", "os": "darwin"});
            let wire = hash(&body.to_string());
            ws.send(Wire::text(
                json!({
                    "type": "result",
                    "callId": id,
                    "argumentHash": cmd["argumentHash"],
                    "resultHash": wire,
                    "result": body,
                })
                .to_string(),
            ))
            .await
            .unwrap();
            let ack = recv_json(&mut ws).await;
            assert_eq!(ack["type"], "ack");
            assert_eq!(ack["resultHash"], wire);
        };
        let (dispatch, ()) = tokio::join!(outbound(call()), device_reply);
        let dispatch = dispatch.unwrap();
        let receipt = ToolReceipt {
            attempt: &attempt,
            operation: &op,
            result: &dispatch,
            mask: h.workspace.as_ref(),
        };
        h.store
            .register_result(&h.ctx, &h.fence, &receipt)
            .await
            .unwrap();
        let mut read = h.store.read(&h.ctx).await.unwrap();
        let Reply::Result(saved) = read.lookup_tool(&h.run, &id).await.unwrap() else {
            panic!("expected device.info result");
        };
        assert_eq!(saved.outcome, ToolOutcome::Succeeded);
        assert_eq!(saved.result["hostname"], "synth-mac");
        assert_eq!(saved.result["os"], "darwin");
        drop(read);

        // A stale connection generation must fail pre-send without touching DCP.
        db.seed(
            &h.store,
            &h.ctx,
            &h.fence,
            &format!("UPDATE app.devices SET connection=gen_random_uuid() WHERE id='{mac_id}'"),
        )
        .await;
        let (_, stale) = h
            .run_broker_tool(
                &db,
                "device.info",
                json!({"action": "device.info", "deviceId": mac_id}),
            )
            .await;
        assert_eq!(stale.outcome, ToolOutcome::Failed);

        // Device without `device.info` capability is refused cleanly.
        let (old_id, old_token) = h.pair("旧版节点", None, "linux").await;
        let mut old_ws = h.connect(&old_token, &["device.read"]).await;
        let (_, unsupported) = h
            .run_broker_tool(
                &db,
                "device.info",
                json!({"action": "device.info", "deviceId": old_id}),
            )
            .await;
        assert_eq!(unsupported.outcome, ToolOutcome::Failed);
        assert!(
            unsupported.result["error"]
                .as_str()
                .unwrap_or_default()
                .contains("尚不支持系统信息")
        );

        let _ = ws.close(None).await;
        let _ = old_ws.close(None).await;
        h.shutdown().await;
    })
    .await;
}

#[tokio::test]
async fn device_wake_handles_online_offline_sleeping_and_unbound_targets() {
    isolated(|db: Database| async move {
        let h = Harness::start(&db).await;
        let (mac_id, mac_token) = h.pair("在线 Mac", Some("session-mac"), "macos").await;
        let (cloud_id, cloud_token) = h.pair("云电脑", None, "linux").await;
        let (offline_id, _) = h.pair("离线电脑", None, "windows").await;
        let mut mac_ws = h.connect(&mac_token, &["device.info"]).await;

        // Already online -> immediate success without triggering WakePort.
        let (_, online) = h
            .run_broker_tool(
                &db,
                "device.wake",
                json!({"action": "device.wake", "deviceId": mac_id}),
            )
            .await;
        assert_eq!(online.outcome, ToolOutcome::Succeeded);
        assert_eq!(online.result["ok"], true);
        assert_eq!(online.result["online"], true);
        assert_eq!(online.result["status"], "online");
        assert_eq!(h.ports.wake_calls.load(Ordering::SeqCst), 0);

        // Offline non-wakeable -> failed without triggering WakePort.
        let (_, offline) = h
            .run_broker_tool(
                &db,
                "device.wake",
                json!({"action": "device.wake", "deviceId": offline_id}),
            )
            .await;
        assert_eq!(offline.outcome, ToolOutcome::Failed);
        assert_eq!(offline.result["error"], "该设备未配置远程唤醒");
        assert_eq!(h.ports.wake_calls.load(Ordering::SeqCst), 0);

        // Unknown / unbound device -> 404 failed without triggering WakePort.
        let (_, missing) = h
            .run_broker_tool(
                &db,
                "device.wake",
                json!({"action": "device.wake", "deviceId": "no-such-device"}),
            )
            .await;
        assert_eq!(missing.outcome, ToolOutcome::Failed);
        assert_eq!(missing.result["error"], "找不到对应的已绑定设备");

        // Sleeping wakeable -> triggers WakePort after commit and waits for DCP connect.
        h.ports.set_wakeable(
            &cloud_id,
            WakeInfo {
                wakeable: true,
                wake_state: WakeState::Idle,
                wake_error: None,
            },
        );
        let (tx_woke, rx_woke) = tokio::sync::oneshot::channel::<()>();
        let tx_woke = Mutex::new(Some(tx_woke));
        *h.ports.on_wake.lock().unwrap() = Some(Box::new(move |_| {
            if let Some(tx) = tx_woke.lock().unwrap().take() {
                let _ = tx.send(());
            }
        }));
        let (wake_id, attempt, op, outbound) = h
            .stage_broker_tool(
                &db,
                "device.wake",
                json!({"action": "device.wake", "deviceId": cloud_id}),
            )
            .await;
        let connector = async {
            rx_woke.await.unwrap();
            h.connect(&cloud_token, &["device.info"]).await
        };
        let (dispatch, mut cloud_ws) = tokio::join!(outbound(call()), connector);
        let dispatch = dispatch.unwrap();
        let receipt = ToolReceipt {
            attempt: &attempt,
            operation: &op,
            result: &dispatch,
            mask: h.workspace.as_ref(),
        };
        h.store
            .register_result(&h.ctx, &h.fence, &receipt)
            .await
            .unwrap();
        let mut read = h.store.read(&h.ctx).await.unwrap();
        let Reply::Result(woke) = read.lookup_tool(&h.run, &wake_id).await.unwrap() else {
            panic!("expected wake result");
        };
        assert_eq!(woke.outcome, ToolOutcome::Succeeded);
        assert_eq!(woke.result["deviceId"], cloud_id);
        assert_eq!(woke.result["ok"], true);
        assert_eq!(woke.result["online"], true);
        assert_eq!(woke.result["status"], "online");
        assert_eq!(h.ports.wake_calls.load(Ordering::SeqCst), 1);

        let _ = mac_ws.close(None).await;
        let _ = cloud_ws.close(None).await;
        h.shutdown().await;
    })
    .await;
}
