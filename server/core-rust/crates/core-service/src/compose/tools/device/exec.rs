//! Authorized terminal execution (`device.exec`) over the existing DCP
//! gateway, D08 approval/outbox ledger, and D16 vault injection/masking path.
//!
//! Plaintext secret values are never resolved inside this handler or written to
//! logs/model history. Secret material is resolved only inside D04/D08's locked
//! dispatch path (`Bridge::prepare` -> `Workspace::device_material`), zeroized
//! after frame encoding, and masked in D04's receipt settlement.
use super::super::*;
use super::session;
use core_domain::domains::{
    conversations::text,
    devices::{bad, device_secret_refs},
    vault,
};

const MAX_COMMAND_CHARS: usize = 16_000;
const MAX_SECRET_ENV_BINDINGS: usize = 16;
const MAX_ENV_NAME_BYTES: usize = 64;
const MAX_SECRET_FIELD_BYTES: usize = 32;
const MAX_RISK_REASON_CHARS: usize = 500;

pub(super) fn prepare<'a>(
    services: &'a DeviceServices,
    workspace: &'a Workspace,
    tx: &'a mut PgWrite,
    op: &'a Operation,
) -> Pending<'a, Outbound> {
    if op.action != "device.exec" {
        return Box::pin(async { Err(CoreError::Forbidden) });
    }
    session::prepare_dcp(services, workspace, tx, op, validate_args)
}

fn valid_env_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_ENV_NAME_BYTES
        && !bytes[0].is_ascii_digit()
        && bytes
            .iter()
            .all(|&b| b == b'_' || b.is_ascii_alphanumeric())
}

fn valid_secret_ref(raw: &str) -> bool {
    let Some((id, field)) = raw.split_once('.') else {
        return false;
    };
    if vault::item_id(id).ok() != Some(id) {
        return false;
    }
    let bytes = field.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_SECRET_FIELD_BYTES
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub(super) fn validate_args(op: &Operation) -> Result<()> {
    let command = op
        .args
        .get("command")
        .and_then(Value::as_str)
        .ok_or_else(|| bad("请输入要执行的命令"))?;
    text(command, MAX_COMMAND_CHARS)?;

    if let Some(risk) = op.args.get("risk")
        && !matches!(risk.as_str(), Some("standard" | "dangerous"))
    {
        return Err(bad("操作风险标记无效"));
    }
    if let Some(reason) = op.args.get("riskReason")
        && !reason
            .as_str()
            .is_some_and(|s| s.encode_utf16().count() <= MAX_RISK_REASON_CHARS)
    {
        return Err(bad("操作风险说明无效"));
    }

    let mut rest = Value::Object(op.args.clone());
    if let Some(raw_env) = op.args.get("secretEnv") {
        let env = raw_env
            .as_object()
            .ok_or_else(|| bad("secretEnv 须为环境变量名到密钥引用的键值对象"))?;
        if env.len() > MAX_SECRET_ENV_BINDINGS {
            return Err(bad("secretEnv 最多绑定 16 个环境变量"));
        }
        for (name, value) in env {
            if !valid_env_name(name) {
                return Err(bad("secretEnv 环境变量名无效"));
            }
            let Some(reference) = value.as_str() else {
                return Err(bad("secretEnv 须为 sec_xxxxxxxxxxxx.field 引用"));
            };
            if !valid_secret_ref(reference) {
                return Err(bad("secretEnv 须为 sec_xxxxxxxxxxxx.field 引用"));
            }
        }
        rest["secretEnv"] = Value::Null;
    }

    if rest.to_string().contains("{{secret:") || !device_secret_refs(&rest).is_empty() {
        return Err(bad("该参数不支持密钥引用"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::devices::{Gateway, Ports, ROUTES};
    use core_domain::{
        access::{Grant, GrantVerifier, Principal, SignedEnvelope, Verification, WorkspaceContext},
        domains::{
            approvals::{Decision, Via},
            devices::{
                Auxiliary, AuxiliaryPort, FinanceSessions, Identity, Login, Owner, Preview,
                Release, UpdateLookup, Updates, Views, WakeAck, WakePort,
            },
            runtime::{Dependencies, Intent, Run, TOOLS, contracts::DeviceWake},
            sync_push::{Pending, now_ms},
        },
        legacy_digest::hash,
        ports::{Authorize, Call},
    };
    use core_store::{
        Store, WriteTx,
        domains::{
            runtime::{Reply, ToolReceipt},
            vault::Audit,
        },
        postgres::{
            PgRead, PgStore, PgWrite,
            fixture::{Database, call, isolated},
        },
    };
    use core_wire::{
        domains::devices::WakeInfo,
        internal::{RouteEnvelope, RouteTarget, Target},
        public::RouteId,
        runner::v1::{PendingState, ToolCall, ToolOutcome},
    };
    use futures_util::{SinkExt, StreamExt};
    use std::{
        collections::HashMap,
        net::SocketAddr,
        sync::{Arc, Mutex},
        time::Duration,
    };
    use tokio::time::timeout;
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{Message as Wire, client::IntoClientRequest},
    };
    use tokio_util::sync::CancellationToken;

    fn exec_op(args: Value) -> Operation {
        Operation {
            call_id: "exec-1".into(),
            task: "task-1".into(),
            action: "device.exec".into(),
            args: args.as_object().unwrap().clone(),
            hash: "h".into(),
            target: "dev-1".into(),
            version: 1,
        }
    }

    #[test]
    fn validate_args_enforces_command_risk_and_secret_env_boundaries() {
        assert!(
            validate_args(&exec_op(json!({
                "action": "device.exec",
                "deviceId": "dev-1",
                "command": "echo ok",
                "risk": "standard",
                "riskReason": "ordinary check",
                "secretEnv": {"API_TOKEN": "sec_abcdefghijkl.token"}
            })))
            .is_ok()
        );
        assert!(
            validate_args(&exec_op(json!({
                "action": "device.exec",
                "deviceId": "dev-1",
                "command": "pwd",
                "secretEnv": {}
            })))
            .is_ok()
        );

        // Blank, NUL, or oversized commands are rejected.
        for bad_cmd in ["   ", "echo\0hi", &"a".repeat(MAX_COMMAND_CHARS + 1)] {
            assert!(
                validate_args(&exec_op(json!({
                    "action": "device.exec",
                    "deviceId": "dev-1",
                    "command": bad_cmd
                })))
                .is_err()
            );
        }

        // Invalid risk metadata.
        assert!(
            validate_args(&exec_op(json!({
                "action": "device.exec",
                "deviceId": "dev-1",
                "command": "pwd",
                "risk": "high"
            })))
            .is_err()
        );
        assert!(
            validate_args(&exec_op(json!({
                "action": "device.exec",
                "deviceId": "dev-1",
                "command": "pwd",
                "riskReason": "r".repeat(MAX_RISK_REASON_CHARS + 1)
            })))
            .is_err()
        );

        // Secret references are strictly limited to secretEnv.
        for bad_command in [
            "echo {{secret:sec_abcdefghijkl.token}}",
            "echo sec_abcdefghijkl.token",
        ] {
            let err = validate_args(&exec_op(json!({
                "action": "device.exec",
                "deviceId": "dev-1",
                "command": bad_command
            })))
            .unwrap_err();
            assert!(
                matches!(err, CoreError::Legacy { message, .. } if message == "该参数不支持密钥引用")
            );
        }

        // Malformed secretEnv object, null, names, references, and overflow.
        assert!(
            validate_args(&exec_op(json!({
                "action": "device.exec",
                "deviceId": "dev-1",
                "command": "pwd",
                "secretEnv": null
            })))
            .is_err()
        );
        assert!(
            validate_args(&exec_op(json!({
                "action": "device.exec",
                "deviceId": "dev-1",
                "command": "pwd",
                "secretEnv": ["sec_abcdefghijkl.token"]
            })))
            .is_err()
        );
        assert!(
            validate_args(&exec_op(json!({
                "action": "device.exec",
                "deviceId": "dev-1",
                "command": "pwd",
                "secretEnv": {"1BAD": "sec_abcdefghijkl.token"}
            })))
            .is_err()
        );
        assert!(
            validate_args(&exec_op(json!({
                "action": "device.exec",
                "deviceId": "dev-1",
                "command": "pwd",
                "secretEnv": {"OK": "{{secret:sec_abcdefghijkl.token}}"}
            })))
            .is_err()
        );
        let mut too_many = serde_json::Map::new();
        for i in 0..=MAX_SECRET_ENV_BINDINGS {
            too_many.insert(format!("K_{i}"), json!("sec_abcdefghijkl.token"));
        }
        assert!(
            validate_args(&exec_op(json!({
                "action": "device.exec",
                "deviceId": "dev-1",
                "command": "pwd",
                "secretEnv": too_many
            })))
            .is_err()
        );
    }

    struct ExecAuth {
        wid: Uuid,
        tokens: Mutex<HashMap<String, String>>,
    }

    impl ExecAuth {
        fn new(wid: Uuid) -> Self {
            Self {
                wid,
                tokens: Mutex::default(),
            }
        }
        fn register(&self, token: &str, device_id: &str) {
            self.tokens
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

    impl http::RequestAuth for ExecAuth {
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
                    .tokens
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
                    nonce: "device-exec-fixture".into(),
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

    struct ExecPorts {
        workspace: Arc<Workspace>,
    }

    impl Identity for ExecPorts {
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

    impl FinanceSessions<PgWrite> for ExecPorts {
        fn has_session<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
            Box::pin(async { Ok(false) })
        }
    }

    impl Views<PgRead, PgWrite> for ExecPorts {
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

    impl WakePort<PgRead> for ExecPorts {
        fn info<'a>(
            &'a self,
            _: &'a mut PgRead,
            _: &'a [String],
        ) -> Pending<'a, HashMap<String, WakeInfo>> {
            Box::pin(async { Ok(HashMap::new()) })
        }
        fn request<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a str,
            _: &'a str,
            _: &'a Call,
        ) -> Pending<'a, WakeAck> {
            Box::pin(async { Ok(WakeAck::Rejected("未配置唤醒".into())) })
        }
    }

    impl AuxiliaryPort for ExecPorts {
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

    impl Updates for ExecPorts {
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

    fn owner() -> Owner {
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
        auth: Arc<ExecAuth>,
        addr: SocketAddr,
        stop: CancellationToken,
        server: tokio::task::JoinHandle<std::io::Result<()>>,
        run: Run,
    }

    impl Harness {
        async fn start(db: &Database, approval_mode: &str) -> Self {
            let store = db.store().await;
            let (ctx, mut ws) = super::super::super::fixture_workspace(store.clone(), db.wid).await;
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
            INSERT INTO app.user_sessions VALUES(app.current_wid(),'session','personal','local-owner','native-v1',{until},NULL,1);
            INSERT INTO app.client_sessions VALUES(app.current_wid(),'session','合成终端',NULL);
            INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','local-owner','active');
            INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id) VALUES(app.current_wid(),'b','local-owner','personal') ON CONFLICT DO NOTHING;
            INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version)
              VALUES(app.current_wid(),'b','personal','local-owner','{{"inheritDefaults":true}}','ask',1);
            INSERT INTO app.agent_approval_settings(wid,bot_id,mode,version)
              VALUES(app.current_wid(),'b','{approval_mode}',1);
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id,next_input_seq)
              VALUES(app.current_wid(),'c','b','local-owner','open','personal',2);
            INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
              VALUES(app.current_wid(),'runtime','personal','local-owner','c','b','r','1','1','active',100);
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id,run_generation,authorized_session_id)
              VALUES(app.current_wid(),'task','b','local-owner','c','running',1,{until},'personal',1,'session');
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
              VALUES(app.current_wid(),'i1','personal','local-owner','b','c','task','session','client-1',1,'start','{{"text":"fixture"}}',repeat('a',64),'accepted',100);"#,
                    fence.epoch()
                ),
            )
            .await;
            let auth = Arc::new(ExecAuth::new(db.wid));
            let ports = Arc::new(ExecPorts {
                workspace: workspace.clone(),
            });
            let gateway = Gateway::new(
                owner(),
                Ports {
                    identity: ports.clone(),
                    finance: ports.clone(),
                    runtime: Arc::new(workspace.bridge()),
                    views: ports.clone(),
                    wake: ports.clone(),
                    auxiliary: ports.clone(),
                    updates: ports,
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
                auth,
                addr,
                stop,
                server,
                run,
            }
        }

        async fn pair(&self, name: &str) -> (String, String) {
            let mut tx = self.store.write(&self.ctx, &self.fence).await.unwrap();
            let paired = tx
                .pair_device(&owner(), name, Some("session"), "linux", None, &[])
                .await
                .unwrap();
            tx.commit().await.unwrap();
            self.auth.register(&paired.token, &paired.device_id);
            (paired.device_id, paired.token)
        }

        async fn connect(
            &self,
            token: &str,
            exec_enabled: bool,
            supported: &[&str],
        ) -> tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        > {
            let mut req = format!("ws://{}/dcp/v1/connect", self.addr)
                .into_client_request()
                .unwrap();
            req.headers_mut()
                .insert("authorization", format!("Bearer {token}").parse().unwrap());
            let (mut ws, _) = connect_async(req).await.unwrap();
            let hello = json!({
                "type": "hello",
                "policyVersion": 1,
                "platform": "linux",
                "read": true,
                "exec": exec_enabled,
                "computer": false,
                "identity": {
                    "hostname": "synth-linux",
                    "os": "linux",
                    "supported": supported,
                }
            });
            ws.send(Wire::text(hello.to_string())).await.unwrap();
            let bound = recv_json(&mut ws).await;
            assert_eq!(bound["type"], "bound");
            ws
        }

        async fn create_secret(&self, secret_value: &str) -> String {
            let mut tx = self.store.write(&self.ctx, &self.fence).await.unwrap();
            let item = tx
                .vault_create(
                    &self.workspace.vault,
                    &json!({
                        "scene": "合成密钥",
                        "form": {"fields": [{"key": "token", "label": "Token", "type": "password"}]},
                        "values": {"token": secret_value}
                    }),
                    "user",
                    &Audit::app("user", None),
                )
                .await
                .unwrap();
            tx.commit().await.unwrap();
            item["id"].as_str().unwrap().to_owned()
        }

        async fn propose_exec(&self, db: &Database, args: Value) -> (String, Reply) {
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
                action: "device.exec".into(),
                event: id.clone(),
                call: proposal,
            };
            let mut tx = self.store.write(&self.ctx, &self.fence).await.unwrap();
            let reply = tx
                .propose(&self.run, &intent, self.workspace.as_ref())
                .await
                .unwrap();
            tx.commit().await.unwrap();
            (id, reply)
        }

        async fn claim_and_prepare(&self) -> (core_store::postgres::Attempt, Operation, Outbound) {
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
                .expect("remote exec operation");
            let outbound = self
                .workspace
                .outbound(&mut tx, &op)
                .await
                .unwrap()
                .expect("exec outbound");
            tx.commit().await.unwrap();
            (attempt, op, outbound)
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

    #[tokio::test]
    async fn exec_honors_standard_approval_injects_secret_env_and_masks_result() {
        isolated(|db: Database| async move {
            let h = Harness::start(&db, "standard").await;
            let secret_plain = "synthetic-exec-secret-999";
            let secret_id = h.create_secret(secret_plain).await;
            let (dev_id, token) = h.pair("合成 Linux").await;
            let mut ws = h
                .connect(
                    &token,
                    true,
                    &["device.info", "device.exec", "secret-material"],
                )
                .await;

            // Standard mode must gate non-ordinary device.exec behind owner approval.
            let (call_id, reply) = h
                .propose_exec(
                    &db,
                    json!({
                        "action": "device.exec",
                        "deviceId": dev_id,
                        "command": "python run.py",
                        "secretEnv": {"MY_TOKEN": format!("{secret_id}.token")},
                    }),
                )
                .await;
            assert!(matches!(reply, Reply::Pending(PendingState::Approval)));

            // Stored proposal snapshot must never contain plaintext secret.
            let stored_snapshot: String = sqlx::query_scalar(
                "SELECT authorization_snapshot_json FROM app.tool_calls WHERE wid=$1 AND id=$2",
            )
            .bind(db.wid)
            .bind(&call_id)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(!stored_snapshot.contains(secret_plain));

            // Approve the pending card, then resume and dispatch.
            let mut tx = h.store.write(&h.ctx, &h.fence).await.unwrap();
            tx.lock_workflow().await.unwrap();
            let pending = tx.pending_approvals().await.unwrap();
            assert_eq!(pending.len(), 1);
            let card = &pending[0];
            tx.decide_approval(
                &h.workspace.bridge(),
                &Decision {
                    id: card["id"].as_str().unwrap(),
                    hash: card["argument_hash"].as_str().unwrap(),
                    allow: true,
                    remember: false,
                    discuss: false,
                    session: "session",
                    via: Via::Owner,
                },
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();

            let (attempt, op, outbound) = h.claim_and_prepare().await;
            let device_peer = async {
                let cmd = recv_json(&mut ws).await;
                assert_eq!(cmd["type"], "call");
                assert_eq!(cmd["callId"], call_id);
                assert_eq!(cmd["args"]["command"], "python run.py");
                assert_eq!(cmd["secretMaterial"]["env"]["MY_TOKEN"], secret_plain);
                let body = json!({
                    "exitCode": 0,
                    "stdout": format!("ok={secret_plain}"),
                    "stderr": ""
                });
                let wire = hash(&body.to_string());
                ws.send(Wire::text(
                    json!({
                        "type": "result",
                        "callId": call_id,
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
            let (dispatch, ()) = tokio::join!(outbound(call()), device_peer);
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
            let Reply::Result(saved) = read.lookup_tool(&h.run, &call_id).await.unwrap() else {
                panic!("expected committed device.exec result");
            };
            assert_eq!(saved.outcome, ToolOutcome::Succeeded);
            assert!(!saved.result.to_string().contains(secret_plain));
            assert!(saved.result["masked"].as_f64().unwrap_or(0.0) >= 1.0);
            let mask_refs: Value = sqlx::query_scalar(
                "SELECT mask_refs FROM app.device_dispatch WHERE wid=$1 AND id=$2",
            )
            .bind(db.wid)
            .bind(&call_id)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(!mask_refs.to_string().contains(secret_plain));

            let _ = ws.close(None).await;
            h.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn exec_rejects_unsupported_secret_material_stale_connection_and_never_replays_unknown() {
        isolated(|db: Database| async move {
            let h = Harness::start(&db, "full").await;
            let secret_id = h.create_secret("synthetic-exec-secret-777").await;

            // 1) Device without `secret-material` capability rejects secretEnv pre-send.
            let (old_id, old_token) = h.pair("旧客户端").await;
            let mut old_ws = h.connect(&old_token, true, &["device.exec"]).await;
            let (id1, reply1) = h
                .propose_exec(
                    &db,
                    json!({
                        "action": "device.exec",
                        "deviceId": old_id,
                        "command": "echo hi",
                        "secretEnv": {"TOK": format!("{secret_id}.token")},
                    }),
                )
                .await;
            assert!(matches!(reply1, Reply::Pending(PendingState::Executing)));
            let (attempt1, op1, outbound1) = h.claim_and_prepare().await;
            let dispatch1 = outbound1(call()).await.unwrap();
            h.store
                .register_result(
                    &h.ctx,
                    &h.fence,
                    &ToolReceipt {
                        attempt: &attempt1,
                        operation: &op1,
                        result: &dispatch1,
                        mask: h.workspace.as_ref(),
                    },
                )
                .await
                .unwrap();
            let mut read = h.store.read(&h.ctx).await.unwrap();
            let Reply::Result(res1) = read.lookup_tool(&h.run, &id1).await.unwrap() else {
                panic!("expected pre-send failure for unsupported secret-material");
            };
            assert_eq!(res1.outcome, ToolOutcome::Failed);
            assert_eq!(res1.result["error"], "请更新客户端后再使用密钥");
            drop(read);

            // 2) Stale connection generation is rejected pre-send without reaching DCP.
            db.seed(
                &h.store,
                &h.ctx,
                &h.fence,
                &format!("UPDATE app.devices SET connection=gen_random_uuid() WHERE id='{old_id}'"),
            )
            .await;
            let (id2, reply2) = h
                .propose_exec(
                    &db,
                    json!({
                        "action": "device.exec",
                        "deviceId": old_id,
                        "command": "pwd",
                    }),
                )
                .await;
            assert!(matches!(reply2, Reply::Pending(PendingState::Executing)));
            let (attempt2, op2, outbound2) = h.claim_and_prepare().await;
            let dispatch2 = outbound2(call()).await.unwrap();
            h.store
                .register_result(
                    &h.ctx,
                    &h.fence,
                    &ToolReceipt {
                        attempt: &attempt2,
                        operation: &op2,
                        result: &dispatch2,
                        mask: h.workspace.as_ref(),
                    },
                )
                .await
                .unwrap();
            let mut read = h.store.read(&h.ctx).await.unwrap();
            let Reply::Result(res2) = read.lookup_tool(&h.run, &id2).await.unwrap() else {
                panic!("expected pre-send failure for stale connection");
            };
            assert_eq!(res2.outcome, ToolOutcome::Failed);
            drop(read);

            // 3) Disconnect after DCP send settles as unknown and must NEVER auto-replay.
            let (live_id, live_token) = h.pair("在线 Linux").await;
            let mut live_ws = h
                .connect(&live_token, true, &["device.info", "device.exec"])
                .await;
            let (id3, reply3) = h
                .propose_exec(
                    &db,
                    json!({
                        "action": "device.exec",
                        "deviceId": live_id,
                        "command": "echo once",
                    }),
                )
                .await;
            assert!(matches!(reply3, Reply::Pending(PendingState::Executing)));
            let (attempt3, op3, outbound3) = h.claim_and_prepare().await;
            let drop_after_recv = async {
                let cmd = recv_json(&mut live_ws).await;
                assert_eq!(cmd["type"], "call");
                assert_eq!(cmd["callId"], id3);
                drop(live_ws);
            };
            let (dispatch3, ()) = tokio::join!(outbound3(call()), drop_after_recv);
            let dispatch3 = dispatch3.unwrap();
            assert!(matches!(dispatch3, Dispatch::Unknown));
            h.store
                .register_result(
                    &h.ctx,
                    &h.fence,
                    &ToolReceipt {
                        attempt: &attempt3,
                        operation: &op3,
                        result: &dispatch3,
                        mask: h.workspace.as_ref(),
                    },
                )
                .await
                .unwrap();
            let status3: String =
                sqlx::query_scalar("SELECT status FROM app.tool_calls WHERE wid=$1 AND id=$2")
                    .bind(db.wid)
                    .bind(&id3)
                    .fetch_one(&db.admin)
                    .await
                    .unwrap();
            assert_eq!(status3, "unknown");
            let mut tx = h.store.write(&h.ctx, &h.fence).await.unwrap();
            tx.lock_workflow().await.unwrap();
            tx.recover_effects().await.unwrap();
            assert!(tx.claim_due(TOOLS, 1).await.unwrap().is_empty());
            tx.commit().await.unwrap();

            let _ = old_ws.close(None).await;
            h.shutdown().await;
        })
        .await;
    }
}
