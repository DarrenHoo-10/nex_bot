//! `device.list` and `device.read` broker handlers.
//!
//! Aligns with `server/personal-os` (`policy.ts`, `devices.ts`, `node.ts`):
//! - Reuses `device::session::prepare_dcp` for session/run-lease verification,
//!   bound-device + active `'shared'` local-grant checks, capability checks,
//!   connection-generation fencing, and D04/D08 original-call settlement.
//! - Enforces path type/presence/UTF-16 length/NUL bounds and rejects vault
//!   secret references before any DCP frame is emitted.
//! - Directory resolution against the device's authorized shared root, 300-entry
//!   listing cap, file size caps (20 MB file / 5 MB image / 25 MB video), and
//!   80,000-char text truncation remain enforced by the device node, with D04
//!   36 MB frame limits, D16 vault masking, and D08 receipt projection on Core.
use super::super::*;
use super::session;
use core_domain::{
    CoreError, Result,
    domains::{
        conversations::{Pending, invalid, text},
        devices::{bad, device_secret_refs},
        runtime::{Operation, Outbound},
    },
};
use core_store::{domains::runtime::bridge::Workspace, postgres::PgWrite};
use serde_json::Value;

/// Maximum `path` length in UTF-16 code units, matching `server/personal-os/policy.ts`
/// (`text(args.path ?? ".", 4096)`).
const MAX_PATH_UTF16: usize = 4096;

pub(super) fn prepare_list<'a>(
    services: &'a DeviceServices,
    workspace: &'a Workspace,
    tx: &'a mut PgWrite,
    op: &'a Operation,
) -> Pending<'a, Outbound> {
    if op.action != "device.list" {
        return Box::pin(async { Err(CoreError::Forbidden) });
    }
    session::prepare_dcp(services, workspace, tx, op, validate_list_args)
}

pub(super) fn prepare_read<'a>(
    services: &'a DeviceServices,
    workspace: &'a Workspace,
    tx: &'a mut PgWrite,
    op: &'a Operation,
) -> Pending<'a, Outbound> {
    if op.action != "device.read" {
        return Box::pin(async { Err(CoreError::Forbidden) });
    }
    session::prepare_dcp(services, workspace, tx, op, validate_read_args)
}

fn validate_list_args(op: &Operation) -> Result<()> {
    if op.action != "device.list" {
        return Err(CoreError::Forbidden);
    }
    reject_secret_refs(op)?;
    match op.args.get("path") {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(raw)) => validate_path(raw).map(|_| ()),
        Some(_) => Err(invalid("请输入有效内容（长度超出限制或为空）")),
    }
}

fn validate_read_args(op: &Operation) -> Result<()> {
    if op.action != "device.read" {
        return Err(CoreError::Forbidden);
    }
    reject_secret_refs(op)?;
    match op.args.get("path") {
        Some(Value::String(raw)) => validate_path(raw).map(|_| ()),
        _ => Err(invalid("请输入有效内容（长度超出限制或为空）")),
    }
}

fn reject_secret_refs(op: &Operation) -> Result<()> {
    if op.args.contains_key("secretEnv")
        || !device_secret_refs(&Value::Object(op.args.clone())).is_empty()
    {
        return Err(bad("该参数不支持密钥引用"));
    }
    Ok(())
}

fn validate_path(raw: &str) -> Result<&str> {
    if raw.contains('\0') {
        return Err(bad("路径无效"));
    }
    text(raw, MAX_PATH_UTF16)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::{
        attachments::Files,
        devices::{Gateway, Ports, ROUTES},
    };
    use base64::{Engine, engine::general_purpose::STANDARD};
    use core_domain::{
        access::{Grant, GrantVerifier, Principal, SignedEnvelope, Verification, WorkspaceContext},
        domains::{
            attachments::{Authorization, Record, References, Snapshot, Tool},
            devices::{
                Auxiliary, AuxiliaryPort, FinanceSessions, Identity, Login, Owner, Preview,
                Release, UpdateLookup, Updates, Views, WakeAck, WakePort,
            },
            runtime::{Dependencies, Intent, Run, TOOLS, contracts::DeviceWake},
            sync_push::now_ms,
        },
        legacy_crypto::WorkspaceCipher,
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
            PgRead, PgStore,
            fixture::{Database, call, isolated},
        },
    };
    use core_wire::{
        domains::devices::WakeInfo,
        internal::{RouteEnvelope, RouteTarget, Target},
        public::RouteId,
        runner::v1::{ToolCall, ToolOutcome},
    };
    use futures_util::{SinkExt, StreamExt};
    use serde_json::json;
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
    use uuid::Uuid;

    fn make_op(action: &str, args: Value) -> Operation {
        Operation {
            call_id: "call-1".into(),
            task: "task-1".into(),
            action: action.into(),
            args: args.as_object().unwrap().clone(),
            hash: "hash-1".into(),
            target: "dev-1".into(),
            version: 1,
        }
    }

    #[test]
    fn list_and_read_validate_paths_types_and_secret_refs() {
        // device.list accepts omitted/null path (defaults to ".") and valid relative/home/absolute paths.
        for valid in [
            json!({"action": "device.list", "deviceId": "dev-1"}),
            json!({"action": "device.list", "deviceId": "dev-1", "path": null}),
            json!({"action": "device.list", "deviceId": "dev-1", "path": "."}),
            json!({"action": "device.list", "deviceId": "dev-1", "path": "docs/notes"}),
            json!({"action": "device.list", "deviceId": "dev-1", "path": "~/Desktop"}),
            json!({"action": "device.list", "deviceId": "dev-1", "path": "C:\\work\\project"}),
            json!({"action": "device.list", "deviceId": "dev-1", "path": "a".repeat(MAX_PATH_UTF16)}),
            // 2048 surrogate-pair emoji == 4096 UTF-16 code units.
            json!({"action": "device.list", "deviceId": "dev-1", "path": "😀".repeat(MAX_PATH_UTF16 / 2)}),
        ] {
            assert!(validate_list_args(&make_op("device.list", valid)).is_ok());
        }

        // device.list rejects empty/blank, oversized UTF-16, and non-string path values.
        for invalid_args in [
            json!({"action": "device.list", "deviceId": "dev-1", "path": ""}),
            json!({"action": "device.list", "deviceId": "dev-1", "path": "   \t\n "}),
            json!({"action": "device.list", "deviceId": "dev-1", "path": "a".repeat(MAX_PATH_UTF16 + 1)}),
            json!({"action": "device.list", "deviceId": "dev-1", "path": "😀".repeat(MAX_PATH_UTF16 / 2 + 1)}),
            json!({"action": "device.list", "deviceId": "dev-1", "path": 123}),
            json!({"action": "device.list", "deviceId": "dev-1", "path": true}),
            json!({"action": "device.list", "deviceId": "dev-1", "path": ["."]}),
            json!({"action": "device.list", "deviceId": "dev-1", "path": {"dir": "."}}),
        ] {
            assert!(matches!(
                validate_list_args(&make_op("device.list", invalid_args)),
                Err(CoreError::Legacy { status: 400, .. })
            ));
        }

        // NUL byte in path fails with "路径无效".
        assert!(matches!(
            validate_list_args(&make_op(
                "device.list",
                json!({"action": "device.list", "deviceId": "dev-1", "path": "dir\0escape"}),
            )),
            Err(CoreError::Legacy {
                status: 400,
                message,
                ..
            }) if message == "路径无效"
        ));

        // Secret references and secretEnv are forbidden on list/read.
        for secret_args in [
            json!({"action": "device.list", "deviceId": "dev-1", "path": "sec_abcdefghijkl.token"}),
            json!({"action": "device.list", "deviceId": "dev-1", "path": ".", "secretEnv": {"A": "sec_abcdefghijkl.token"}}),
        ] {
            assert!(matches!(
                validate_list_args(&make_op("device.list", secret_args)),
                Err(CoreError::Legacy {
                    status: 400,
                    message,
                    ..
                }) if message == "该参数不支持密钥引用"
            ));
        }

        // Wrong action returns Forbidden.
        assert_eq!(
            validate_list_args(&make_op(
                "device.read",
                json!({"action": "device.read", "deviceId": "dev-1", "path": "a.txt"}),
            )),
            Err(CoreError::Forbidden)
        );

        // device.read requires a valid non-empty string path <= 4096 UTF-16 units.
        for valid in [
            json!({"action": "device.read", "deviceId": "dev-1", "path": "README.md"}),
            json!({"action": "device.read", "deviceId": "dev-1", "path": "~/notes/todo.txt"}),
            json!({"action": "device.read", "deviceId": "dev-1", "path": "a".repeat(MAX_PATH_UTF16)}),
            json!({"action": "device.read", "deviceId": "dev-1", "path": "😀".repeat(MAX_PATH_UTF16 / 2)}),
        ] {
            assert!(validate_read_args(&make_op("device.read", valid)).is_ok());
        }

        for invalid_args in [
            json!({"action": "device.read", "deviceId": "dev-1"}),
            json!({"action": "device.read", "deviceId": "dev-1", "path": null}),
            json!({"action": "device.read", "deviceId": "dev-1", "path": ""}),
            json!({"action": "device.read", "deviceId": "dev-1", "path": "   "}),
            json!({"action": "device.read", "deviceId": "dev-1", "path": "a".repeat(MAX_PATH_UTF16 + 1)}),
            json!({"action": "device.read", "deviceId": "dev-1", "path": "😀".repeat(MAX_PATH_UTF16 / 2 + 1)}),
            json!({"action": "device.read", "deviceId": "dev-1", "path": 42}),
            json!({"action": "device.read", "deviceId": "dev-1", "path": ["a.txt"]}),
        ] {
            assert!(matches!(
                validate_read_args(&make_op("device.read", invalid_args)),
                Err(CoreError::Legacy { status: 400, .. })
            ));
        }

        assert!(matches!(
            validate_read_args(&make_op(
                "device.read",
                json!({"action": "device.read", "deviceId": "dev-1", "path": "secret.txt\0.png"}),
            )),
            Err(CoreError::Legacy {
                status: 400,
                message,
                ..
            }) if message == "路径无效"
        ));

        assert!(matches!(
            validate_read_args(&make_op(
                "device.read",
                json!({"action": "device.read", "deviceId": "dev-1", "path": "{{secret:sec_abcdefghijkl.token}}"}),
            )),
            Err(CoreError::Legacy {
                status: 400,
                message,
                ..
            }) if message == "该参数不支持密钥引用"
        ));

        assert_eq!(
            validate_read_args(&make_op(
                "device.list",
                json!({"action": "device.list", "deviceId": "dev-1", "path": "."}),
            )),
            Err(CoreError::Forbidden)
        );
    }

    #[test]
    fn registry_binds_device_list_and_read_as_direct_task_tools() {
        let reg = Registry::new().unwrap();
        for name in ["device.list", "device.read"] {
            let rule = reg.rule(name).expect("registered tool rule");
            assert_eq!(rule.scope, ToolScope::Task);
            assert_eq!(rule.gate, ToolGate::Direct);
            assert!(rule.remote);
        }
    }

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
                    nonce: "device-files-fixture".into(),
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

    struct StubAttachmentAuth;
    impl Authorization for StubAttachmentAuth {
        fn recheck<'a>(&'a self, _: &'a WorkspaceContext, _: &'a Call) -> Pending<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    struct StubAttachmentRefs;
    impl References<PgRead, PgWrite> for StubAttachmentRefs {
        fn visible<'a>(
            &'a self,
            _: &'a mut PgRead,
            _: &'a Record,
            _: Option<&'a str>,
        ) -> Pending<'a, bool> {
            Box::pin(async { Ok(true) })
        }
        fn retained<'a>(&'a self, _: &'a mut PgWrite, _: &'a Record) -> Pending<'a, bool> {
            Box::pin(async { Ok(true) })
        }
        fn cli_bytes<'a>(&'a self, tx: &'a mut PgWrite) -> Pending<'a, i64> {
            Box::pin(tx.cli_bytes())
        }
        fn cli_object<'a>(&'a self, tx: &'a mut PgWrite, k: &'a str) -> Pending<'a, bool> {
            Box::pin(tx.cli_object(k))
        }
        fn tool<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Option<Tool>> {
            Box::pin(async { Ok(None) })
        }
        fn snapshot<'a>(
            &'a self,
            _: &'a mut PgRead,
            _: Option<&'a str>,
            _: &'a str,
        ) -> Pending<'a, Option<Snapshot>> {
            Box::pin(async { Ok(None) })
        }
    }

    struct FilesHarness {
        store: PgStore,
        ctx: WorkspaceContext,
        fence: core_domain::access::WriteFence,
        workspace: Arc<Workspace>,
        files: Arc<Files>,
        app: Arc<http::AppState>,
        auth: Arc<TestDeviceAuth>,
        addr: SocketAddr,
        stop: CancellationToken,
        server: tokio::task::JoinHandle<std::io::Result<()>>,
        run: Run,
    }

    impl FilesHarness {
        async fn start(db: &Database) -> Self {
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
            INSERT INTO app.user_sessions VALUES(app.current_wid(),'session-mac','personal','local-owner','native-v1',{until},NULL,1);
            INSERT INTO app.client_sessions VALUES(app.current_wid(),'session-mac','合成 MacBook',NULL);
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
            let ports = Arc::new(StubPorts {
                workspace: workspace.clone(),
            });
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
            let files = Arc::new(Files {
                key: WorkspaceCipher::from_root(&[42; 32], None).unwrap(),
                objects: None,
                root: None,
                auth: Arc::new(StubAttachmentAuth),
                references: Arc::new(StubAttachmentRefs),
            });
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
                .with_service_arc(files.clone())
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
                files,
                app,
                auth,
                addr,
                stop,
                server,
                run,
            }
        }

        async fn pair(
            &self,
            name: &str,
            session: Option<&str>,
            platform: &str,
        ) -> (String, String) {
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
        ) -> tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        > {
            self.connect_with(token, supported, false).await
        }

        async fn connect_with(
            &self,
            token: &str,
            supported: &[&str],
            computer: bool,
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
                "platform": "macos",
                "read": true,
                "exec": true,
                "computer": computer,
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

        async fn propose_tool(&self, db: &Database, action: &str, args: Value) -> (String, Reply) {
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
            let reply = tx
                .propose(&self.run, &intent, self.workspace.as_ref())
                .await
                .unwrap();
            tx.commit().await.unwrap();
            (id, reply)
        }

        async fn stage_broker_tool(
            &self,
            db: &Database,
            action: &str,
            args: Value,
        ) -> (String, core_store::postgres::Attempt, Operation, Outbound) {
            let (id, _) = self.propose_tool(db, action, args).await;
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
    async fn device_list_and_read_settle_dcp_results_and_unreadable_errors() {
        isolated(|db: Database| async move {
            let h = FilesHarness::start(&db).await;
            let (mac_id, mac_token) = h.pair("合成 MacBook", Some("session-mac"), "macos").await;
            let mut ws = h
                .connect(&mac_token, &["device.info", "device.list", "device.read"])
                .await;

            // 1. device.list with omitted path defaults to shared root and settles entries.
            let (list_id, attempt, op, outbound) = h
                .stage_broker_tool(
                    &db,
                    "device.list",
                    json!({"action": "device.list", "deviceId": mac_id}),
                )
                .await;
            let list_reply = async {
                let cmd = recv_json(&mut ws).await;
                assert_eq!(cmd["type"], "call");
                assert_eq!(cmd["callId"], list_id);
                assert_eq!(cmd["args"]["action"], "device.list");
                assert_eq!(cmd["args"]["deviceId"], mac_id);
                let body = json!({
                    "path": ".",
                    "entries": [
                        {"name": "notes.md", "directory": false, "link": false},
                        {"name": "src", "directory": true, "link": false}
                    ]
                });
                let wire = hash(&body.to_string());
                ws.send(Wire::text(
                    json!({
                        "type": "result",
                        "callId": list_id,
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
            let (dispatch, ()) = tokio::join!(outbound(call()), list_reply);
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
            let Reply::Result(saved) = read.lookup_tool(&h.run, &list_id).await.unwrap() else {
                panic!("expected device.list result");
            };
            assert_eq!(saved.outcome, ToolOutcome::Succeeded);
            assert_eq!(saved.result["path"], ".");
            assert_eq!(saved.result["entries"].as_array().unwrap().len(), 2);
            drop(read);

            // 2. device.read settles text content verbatim via D04/D08 original-call receipt.
            let (read_id, attempt, op, outbound) = h
                .stage_broker_tool(
                    &db,
                    "device.read",
                    json!({"action": "device.read", "deviceId": mac_id, "path": "notes.md"}),
                )
                .await;
            let read_reply = async {
                let cmd = recv_json(&mut ws).await;
                assert_eq!(cmd["type"], "call");
                assert_eq!(cmd["callId"], read_id);
                assert_eq!(cmd["args"]["path"], "notes.md");
                let body = json!({"path": "notes.md", "text": "hello world", "truncated": false});
                let wire = hash(&body.to_string());
                ws.send(Wire::text(
                    json!({
                        "type": "result",
                        "callId": read_id,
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
            let (dispatch, ()) = tokio::join!(outbound(call()), read_reply);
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
            let Reply::Result(saved) = read.lookup_tool(&h.run, &read_id).await.unwrap() else {
                panic!("expected device.read result");
            };
            assert_eq!(saved.outcome, ToolOutcome::Succeeded);
            assert_eq!(saved.result["text"], "hello world");
            assert_eq!(saved.result["truncated"], false);
            drop(read);

            // 3. Unreadable / oversized file error returned by device settles as ToolOutcome::Failed.
            let (err_id, attempt, op, outbound) = h
                .stage_broker_tool(
                    &db,
                    "device.read",
                    json!({"action": "device.read", "deviceId": mac_id, "path": "huge.bin"}),
                )
                .await;
            let err_reply = async {
                let cmd = recv_json(&mut ws).await;
                assert_eq!(cmd["type"], "call");
                assert_eq!(cmd["callId"], err_id);
                let body = json!({"error": "只支持 20 MB 以内的文件"});
                let wire = hash(&body.to_string());
                ws.send(Wire::text(
                    json!({
                        "type": "result",
                        "callId": err_id,
                        "argumentHash": cmd["argumentHash"],
                        "resultHash": wire,
                        "failed": true,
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
            let (dispatch, ()) = tokio::join!(outbound(call()), err_reply);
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
            let Reply::Result(saved) = read.lookup_tool(&h.run, &err_id).await.unwrap() else {
                panic!("expected failed device.read result");
            };
            assert_eq!(saved.outcome, ToolOutcome::Failed);
            assert_eq!(saved.result["error"], "只支持 20 MB 以内的文件");
            drop(read);

            // 4. Invalid NUL path and oversized path fail pre-send without touching DCP.
            let (_, nul_fail) = h
                .run_broker_tool(
                    &db,
                    "device.read",
                    json!({"action": "device.read", "deviceId": mac_id, "path": "a\0b.txt"}),
                )
                .await;
            assert_eq!(nul_fail.outcome, ToolOutcome::Failed);
            assert_eq!(nul_fail.result["error"], "路径无效");

            let (_, long_fail) = h
                .run_broker_tool(
                    &db,
                    "device.list",
                    json!({"action": "device.list", "deviceId": mac_id, "path": "a".repeat(MAX_PATH_UTF16 + 1)}),
                )
                .await;
            assert_eq!(long_fail.outcome, ToolOutcome::Failed);
            assert_eq!(long_fail.result["error"], "请输入有效内容（长度超出限制或为空）");

            let _ = ws.close(None).await;
            h.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn device_files_handle_offline_revoked_stale_generation_and_phone_targets() {
        isolated(|db: Database| async move {
            let h = FilesHarness::start(&db).await;
            let (mac_id, mac_token) = h.pair("合成 MacBook", Some("session-mac"), "macos").await;
            let mut ws = h
                .connect(&mac_token, &["device.info", "device.list", "device.read"])
                .await;

            // 1. Stale connection generation fails pre-send without touching DCP.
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
                    "device.read",
                    json!({"action": "device.read", "deviceId": mac_id, "path": "notes.md"}),
                )
                .await;
            assert_eq!(stale.outcome, ToolOutcome::Failed);

            // 2. Offline device with active local grant fails pre-send with offline error.
            let _ = ws.close(None).await;
            let gateway = h.app.service::<Gateway>().unwrap();
            gateway.close(&mac_id);
            for _ in 0..40 {
                if !gateway.online(&mac_id) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert!(!gateway.online(&mac_id));
            let (_, offline) = h
                .run_broker_tool(
                    &db,
                    "device.list",
                    json!({"action": "device.list", "deviceId": mac_id}),
                )
                .await;
            assert_eq!(offline.outcome, ToolOutcome::Failed);
            assert_eq!(
                offline.result["error"],
                "设备离线，请确认设备上的 NexBot 已登录并在线"
            );

            // 3. Revoking authorization after proposal rejects at dispatch recheck.
            let (revoked_id, _) = h
                .propose_tool(
                    &db,
                    "device.read",
                    json!({"action": "device.read", "deviceId": mac_id, "path": "notes.md"}),
                )
                .await;
            let mut tx = h.store.write(&h.ctx, &h.fence).await.unwrap();
            tx.revoke_device(&test_owner(), &mac_id, &Value::Null)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let mut tx = h.store.write(&h.ctx, &h.fence).await.unwrap();
            let attempt = tx
                .claim_due(TOOLS, 1)
                .await
                .unwrap()
                .pop()
                .expect("claimed revoked tool attempt");
            tx.commit().await.unwrap();
            let mut tx = h.store.write(&h.ctx, &h.fence).await.unwrap();
            let ready = tx
                .begin_effect(&attempt, h.workspace.as_ref())
                .await
                .unwrap();
            tx.commit().await.unwrap();
            assert!(ready.is_none());
            let mut read = h.store.read(&h.ctx).await.unwrap();
            let Reply::Result(rejected) = read.lookup_tool(&h.run, &revoked_id).await.unwrap()
            else {
                panic!("expected rejected result after device revocation");
            };
            assert_eq!(rejected.outcome, ToolOutcome::Rejected);
            assert_eq!(rejected.result["error"], "权限已变化，操作没有执行");
            drop(read);

            // 4. Proposal after revocation is rejected immediately.
            let (_, Reply::Result(after_revoke)) = h
                .propose_tool(
                    &db,
                    "device.list",
                    json!({"action": "device.list", "deviceId": mac_id}),
                )
                .await
            else {
                panic!("expected immediate rejection for revoked device");
            };
            assert_eq!(after_revoke.outcome, ToolOutcome::Rejected);

            // 5. Android phone with active shared grant is refused with "手机不支持电脑操作".
            let (phone_id, _) = h.pair("合成手机", None, "android").await;
            db.seed(
                &h.store,
                &h.ctx,
                &h.fence,
                &format!(
                    "INSERT INTO app.device_local_grants
                     SELECT wid,id,'shared',workspace_id,owner_user_id,1,'{{\"root\":\"shared\",\"info\":true,\"read\":false,\"phone\":true}}','active',1
                     FROM app.devices WHERE wid=app.current_wid() AND id='{phone_id}'"
                ),
            )
            .await;
            let (_, phone_fail) = h
                .run_broker_tool(
                    &db,
                    "device.read",
                    json!({"action": "device.read", "deviceId": phone_id, "path": "notes.md"}),
                )
                .await;
            assert_eq!(phone_fail.outcome, ToolOutcome::Failed);
            assert_eq!(phone_fail.result["error"], "手机不支持电脑操作");

            // 6. Device with scope.read=false is refused with Forbidden by prepare_dcp.
            let (no_read_id, _) = h.pair("无读权限节点", None, "linux").await;
            db.seed(
                &h.store,
                &h.ctx,
                &h.fence,
                &format!(
                    "INSERT INTO app.device_local_grants
                     SELECT wid,id,'shared',workspace_id,owner_user_id,1,'{{\"root\":\"shared\",\"info\":true,\"read\":false,\"exec\":false,\"computer\":false}}','active',1
                     FROM app.devices WHERE wid=app.current_wid() AND id='{no_read_id}'"
                ),
            )
            .await;
            let (_, _) = h
                .propose_tool(
                    &db,
                    "device.list",
                    json!({"action": "device.list", "deviceId": no_read_id}),
                )
                .await;
            let mut tx = h.store.write(&h.ctx, &h.fence).await.unwrap();
            let attempt = tx
                .claim_due(TOOLS, 1)
                .await
                .unwrap()
                .pop()
                .expect("no-read attempt");
            tx.commit().await.unwrap();
            let mut tx = h.store.write(&h.ctx, &h.fence).await.unwrap();
            let op = tx
                .begin_effect(&attempt, h.workspace.as_ref())
                .await
                .unwrap()
                .expect("no-read operation");
            let outbound = h.workspace.outbound(&mut tx, &op).await;
            assert!(matches!(outbound, Err(CoreError::Forbidden)));
            drop(tx);

            h.shutdown().await;
        })
        .await;
    }

    fn fixture_png() -> Vec<u8> {
        b"\x89PNG\r\n\x1a\nfixture-device-read-png".to_vec()
    }

    fn fixture_mp4() -> Vec<u8> {
        let mut bytes = vec![0, 0, 0, 20];
        bytes.extend_from_slice(b"ftypisom\0\0\0\0isom");
        bytes
    }

    #[tokio::test]
    async fn device_read_publishes_image_and_video_to_chat_idempotently_and_strips_video_bytes() {
        isolated(|db: Database| async move {
            let h = FilesHarness::start(&db).await;
            let (mac_id, mac_token) = h.pair("合成 MacBook", Some("session-mac"), "macos").await;
            let mut ws = h
                .connect(&mac_token, &["device.info", "device.list", "device.read"])
                .await;

            // 1. Succeeded PNG device.read persists D14 attachment, posts assistant chat message,
            //    binds chat_attachments.message_id, and preserves masked `images` for model reading.
            let png = fixture_png();
            let png_b64 = STANDARD.encode(&png);
            let (img_id, attempt, op, outbound) = h
                .stage_broker_tool(
                    &db,
                    "device.read",
                    json!({"action": "device.read", "deviceId": mac_id, "path": "docs/photo.png"}),
                )
                .await;
            let mut img_arg_hash = String::new();
            let mut img_wire = String::new();
            let img_body = json!({
                "path": "docs/photo.png",
                "mime": "image/png",
                "size": png.len(),
                "images": [{"type": "image", "mimeType": "image/png", "data": png_b64}],
            });
            let img_reply = async {
                let cmd = recv_json(&mut ws).await;
                assert_eq!(cmd["type"], "call");
                assert_eq!(cmd["callId"], img_id);
                img_arg_hash = cmd["argumentHash"].as_str().unwrap().to_owned();
                img_wire = hash(&img_body.to_string());
                let frame = json!({
                    "type": "result",
                    "callId": img_id,
                    "argumentHash": img_arg_hash,
                    "resultHash": img_wire,
                    "result": img_body,
                })
                .to_string();
                ws.send(Wire::text(frame)).await.unwrap();
                let ack = recv_json(&mut ws).await;
                assert_eq!(ack["type"], "ack");
                assert_eq!(ack["resultHash"], img_wire);
            };
            let (dispatch, ()) = tokio::join!(outbound(call()), img_reply);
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
            let Reply::Result(saved_img) = read.lookup_tool(&h.run, &img_id).await.unwrap() else {
                panic!("expected device.read image result");
            };
            assert_eq!(saved_img.outcome, ToolOutcome::Succeeded);
            assert_eq!(saved_img.result["images"][0]["data"], png_b64);

            let img_att_id = read
                .image_call_attachment("b", &img_id)
                .await
                .unwrap()
                .expect("published image attachment");
            let att_row = read.attachment(&img_att_id).await.unwrap().unwrap();
            assert_eq!(att_row.file.bot_id, "b");
            assert_eq!(att_row.file.name, "photo.png");
            assert_eq!(att_row.file.mime, "image/png");
            assert_eq!(att_row.session, "session-mac");
            assert!(att_row.message.is_some());
            let blob = read.attachment_blob(&img_att_id).await.unwrap();
            assert_eq!(h.files.bytes(blob, &att_row).await.unwrap(), png);
            drop(read);

            let (msg_content, msg_task, msg_conv): (String, Option<String>, Option<String>) =
                sqlx::query_as(
                    "SELECT content, task_id, conversation_id FROM app.message WHERE wid=$1 AND bot_id='b' AND source_key=$2",
                )
                .bind(db.wid)
                .bind(format!("image:{img_id}"))
                .fetch_one(&db.admin)
                .await
                .unwrap();
            assert_eq!(msg_content, format!("![photo.png](/api/attachments/{img_att_id})"));
            assert_eq!(msg_task.as_deref(), Some("task"));
            assert_eq!(msg_conv.as_deref(), Some("c"));

            // Replaying the exact same DCP result frame must stay idempotent (no duplicate message/attachment).
            ws.send(Wire::text(
                json!({
                    "type": "result",
                    "callId": img_id,
                    "argumentHash": img_arg_hash,
                    "resultHash": img_wire,
                    "result": img_body,
                })
                .to_string(),
            ))
            .await
            .unwrap();
            let dup_ack = recv_json(&mut ws).await;
            assert_eq!(dup_ack["type"], "ack");
            assert_eq!(dup_ack["resultHash"], img_wire);
            let att_count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.chat_attachments WHERE wid=$1 AND bot_id='b'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            let msg_count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.message WHERE wid=$1 AND bot_id='b' AND source_key=$2",
            )
            .bind(db.wid)
            .bind(format!("image:{img_id}"))
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(att_count, 1);
            assert_eq!(msg_count, 1);

            // 2. Succeeded MP4 device.read publishes attachment & chat message and strips raw video
            //    base64 from app.tool_calls.result_json (returning metadata + published: true).
            let mp4 = fixture_mp4();
            let mp4_b64 = STANDARD.encode(&mp4);
            let (vid_id, attempt, op, outbound) = h
                .stage_broker_tool(
                    &db,
                    "device.read",
                    json!({"action": "device.read", "deviceId": mac_id, "path": "clips/clip.mp4"}),
                )
                .await;
            let vid_reply = async {
                let cmd = recv_json(&mut ws).await;
                assert_eq!(cmd["type"], "call");
                assert_eq!(cmd["callId"], vid_id);
                let body = json!({
                    "path": "clips/clip.mp4",
                    "mime": "video/mp4",
                    "size": mp4.len(),
                    "videos": [{"type": "video", "mimeType": "video/mp4", "data": mp4_b64}],
                });
                let wire = hash(&body.to_string());
                ws.send(Wire::text(
                    json!({
                        "type": "result",
                        "callId": vid_id,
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
            let (dispatch, ()) = tokio::join!(outbound(call()), vid_reply);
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
            let Reply::Result(saved_vid) = read.lookup_tool(&h.run, &vid_id).await.unwrap() else {
                panic!("expected device.read video result");
            };
            let vid_att_id = read
                .image_call_attachment("b", &vid_id)
                .await
                .unwrap()
                .expect("published video attachment");
            drop(read);
            assert_eq!(saved_vid.outcome, ToolOutcome::Succeeded);
            assert_eq!(saved_vid.result["path"], "clips/clip.mp4");
            assert_eq!(saved_vid.result["mime"], "video/mp4");
            assert_eq!(saved_vid.result["attachmentId"], vid_att_id);
            assert_eq!(
                saved_vid.result["url"],
                format!("/api/attachments/{vid_att_id}")
            );
            assert_eq!(saved_vid.result["published"], true);
            assert!(saved_vid.result.get("videos").is_none());
            let raw_stored_json: String = sqlx::query_scalar(
                "SELECT result_json FROM app.tool_calls WHERE wid=$1 AND id=$2",
            )
            .bind(db.wid)
            .bind(&vid_id)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(!raw_stored_json.contains(&mp4_b64));
            assert!(!raw_stored_json.contains("\"videos\""));

            let _ = ws.close(None).await;
            h.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn device_read_publish_handles_quota_failure_vault_taint_failed_and_computer_screenshots()
    {
        isolated(|db: Database| async move {
            let h = FilesHarness::start(&db).await;
            let (mac_id, mac_token) = h.pair("合成 MacBook", Some("session-mac"), "macos").await;
            let mut ws = h
                .connect_with(
                    &mac_token,
                    &[
                        "device.info",
                        "device.list",
                        "device.read",
                        "device.computer",
                    ],
                    true,
                )
                .await;

            // 1. Attachment quota failure must NOT fail DCP settlement, resend command,
            //    insert an orphan message, retain video base64, or claim published: true.
            db.seed(
                &h.store,
                &h.ctx,
                &h.fence,
                "INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at)
                 VALUES(app.current_wid(),'quota-fill','b','session-mac','full.bin','application/octet-stream',209715200,1)",
            )
            .await;
            let mp4 = fixture_mp4();
            let mp4_b64 = STANDARD.encode(&mp4);
            let (q_id, attempt, op, outbound) = h
                .stage_broker_tool(
                    &db,
                    "device.read",
                    json!({"action": "device.read", "deviceId": mac_id, "path": "quota.mp4"}),
                )
                .await;
            let q_reply = async {
                let cmd = recv_json(&mut ws).await;
                assert_eq!(cmd["callId"], q_id);
                let body = json!({
                    "path": "quota.mp4",
                    "mime": "video/mp4",
                    "size": mp4.len(),
                    "videos": [{"type": "video", "mimeType": "video/mp4", "data": mp4_b64}],
                });
                let wire = hash(&body.to_string());
                ws.send(Wire::text(
                    json!({
                        "type": "result",
                        "callId": q_id,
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
            };
            let (dispatch, ()) = tokio::join!(outbound(call()), q_reply);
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
            let Reply::Result(saved_q) = read.lookup_tool(&h.run, &q_id).await.unwrap() else {
                panic!("expected quota-fallback video result");
            };
            assert_eq!(saved_q.outcome, ToolOutcome::Succeeded);
            assert_eq!(saved_q.result["path"], "quota.mp4");
            assert!(saved_q.result.get("videos").is_none());
            assert!(saved_q.result.get("published").is_none());
            assert!(saved_q.result.get("attachmentId").is_none());
            assert!(read.image_call_attachment("b", &q_id).await.unwrap().is_none());
            drop(read);
            db.seed(
                &h.store,
                &h.ctx,
                &h.fence,
                "DELETE FROM app.chat_attachments WHERE id='quota-fill'",
            )
            .await;

            // 2. Vault-tainted PNG is masked/dropped BEFORE publish (zero attachment/message).
            let mut tx = h.store.write(&h.ctx, &h.fence).await.unwrap();
            tx.vault_create(
                &h.workspace.vault,
                &json!({
                    "scene": "secret-check",
                    "form": {"fields": [{"label": "tok", "type": "password", "key": "token"}]},
                    "values": {"token": "VAULT-SECRET-EMBEDDED-1234"}
                }),
                "test",
                &Audit::app("test", None),
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();

            let mut tainted_png = fixture_png();
            tainted_png.extend_from_slice(b"VAULT-SECRET-EMBEDDED-1234");
            let tainted_b64 = STANDARD.encode(&tainted_png);
            let (taint_id, attempt, op, outbound) = h
                .stage_broker_tool(
                    &db,
                    "device.read",
                    json!({"action": "device.read", "deviceId": mac_id, "path": "secret.png"}),
                )
                .await;
            let taint_reply = async {
                let cmd = recv_json(&mut ws).await;
                assert_eq!(cmd["callId"], taint_id);
                let body = json!({
                    "path": "secret.png",
                    "mime": "image/png",
                    "size": tainted_png.len(),
                    "images": [{"type": "image", "mimeType": "image/png", "data": tainted_b64}],
                });
                let wire = hash(&body.to_string());
                ws.send(Wire::text(
                    json!({
                        "type": "result",
                        "callId": taint_id,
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
            };
            let (dispatch, ()) = tokio::join!(outbound(call()), taint_reply);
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
            let Reply::Result(saved_taint) = read.lookup_tool(&h.run, &taint_id).await.unwrap()
            else {
                panic!("expected tainted result");
            };
            assert_eq!(saved_taint.outcome, ToolOutcome::Succeeded);
            assert_eq!(saved_taint.result["images"], json!([]));
            assert!(read.image_call_attachment("b", &taint_id).await.unwrap().is_none());
            drop(read);

            // 3. Failed device.read receipt never publishes even if payload carries an image.
            let png = fixture_png();
            let png_b64 = STANDARD.encode(&png);
            let (fail_id, attempt, op, outbound) = h
                .stage_broker_tool(
                    &db,
                    "device.read",
                    json!({"action": "device.read", "deviceId": mac_id, "path": "err.png"}),
                )
                .await;
            let fail_reply = async {
                let cmd = recv_json(&mut ws).await;
                let body = json!({
                    "error": "读取失败",
                    "images": [{"type": "image", "mimeType": "image/png", "data": png_b64}],
                });
                let wire = hash(&body.to_string());
                ws.send(Wire::text(
                    json!({
                        "type": "result",
                        "callId": fail_id,
                        "argumentHash": cmd["argumentHash"],
                        "resultHash": wire,
                        "failed": true,
                        "result": body,
                    })
                    .to_string(),
                ))
                .await
                .unwrap();
                let ack = recv_json(&mut ws).await;
                assert_eq!(ack["type"], "ack");
            };
            let (dispatch, ()) = tokio::join!(outbound(call()), fail_reply);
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
            assert!(read.image_call_attachment("b", &fail_id).await.unwrap().is_none());
            drop(read);

            // 4. device.computer screenshots must NEVER be published to chat.
            let (comp_id, attempt, op, outbound) = h
                .stage_broker_tool(
                    &db,
                    "device.computer",
                    json!({
                        "action": "device.computer",
                        "deviceId": mac_id,
                        "operation": "get_window_state",
                        "parameters": {"pid": 100, "window_id": 200}
                    }),
                )
                .await;
            let comp_reply = async {
                let cmd = recv_json(&mut ws).await;
                assert_eq!(cmd["callId"], comp_id);
                let body = json!({
                    "pid": 100,
                    "window_id": 200,
                    "images": [{"type": "image", "mimeType": "image/png", "data": png_b64}],
                });
                let wire = hash(&body.to_string());
                ws.send(Wire::text(
                    json!({
                        "type": "result",
                        "callId": comp_id,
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
            };
            let (dispatch, ()) = tokio::join!(outbound(call()), comp_reply);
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

            let total_atts: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.chat_attachments WHERE wid=$1",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            let total_msgs: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.message WHERE wid=$1",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(total_atts, 0);
            assert_eq!(total_msgs, 0);

            let _ = ws.close(None).await;
            h.shutdown().await;
        })
        .await;
    }
}
