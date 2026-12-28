//! Authorized Android phone control (`device.phone`) over the existing DCP
//! gateway, D08 private-owner broker authorization, and D04 receipt settlement.
//!
//! Aligns with Node `server/personal-os/phone.ts` and `policy.ts`:
//! - Strict operation whitelist (`list_apps`, `open_app`, `get_state`,
//!   `screenshot`, `tap`, `long_press`, `input_text`, `scroll`, `swipe`,
//!   `back`, `home`) with exact parameter keys; no raw coordinates, arbitrary
//!   intents, shell input, or secret references.
//! - Observation binding: every screen-dependent action requires a 16-char
//!   lowercase hex `snapshot` from `get_state`, and node actions require an
//!   integer `node` in `1..=150`.
//! - Privacy, phone local grant, active phone login session, connection
//!   generation, screen resource lease, single-dispatch fencing, and
//!   no-replay-on-unknown are enforced across D08 and D04.
use super::super::*;
use super::session;
use core_domain::domains::devices::{bad, device_secret_refs};

const MAX_RISK_REASON_CHARS: usize = 500;
const MAX_PACKAGE_NAME_LEN: usize = 200;
const MAX_INPUT_TEXT_CHARS: usize = 500;
const MAX_NODE_INDEX: i64 = 150;

pub(super) fn prepare<'a>(
    services: &'a DeviceServices,
    workspace: &'a Workspace,
    tx: &'a mut PgWrite,
    op: &'a Operation,
) -> Pending<'a, Outbound> {
    if op.action != "device.phone" {
        return Box::pin(async { Err(CoreError::Forbidden) });
    }
    session::prepare_dcp(services, workspace, tx, op, validate_args)
}

fn bad_owned(message: String) -> CoreError {
    CoreError::Legacy {
        status: 400,
        message: message.into(),
        code: None,
    }
}

fn required_fields(operation: &str) -> Option<&'static [&'static str]> {
    Some(match operation {
        "list_apps" | "get_state" => &[],
        "open_app" => &["packageName"],
        "screenshot" | "back" | "home" => &["snapshot"],
        "tap" | "long_press" => &["snapshot", "node"],
        "input_text" => &["snapshot", "node", "text"],
        "scroll" => &["snapshot", "node", "direction"],
        "swipe" => &["snapshot", "direction"],
        _ => return None,
    })
}

fn valid_snapshot(raw: &str) -> bool {
    raw.len() == 16
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn valid_node(value: &Value) -> bool {
    if let Some(n) = value.as_i64() {
        (1..=MAX_NODE_INDEX).contains(&n)
    } else if let Some(f) = value.as_f64() {
        f.is_finite() && f.fract() == 0.0 && (1.0..=MAX_NODE_INDEX as f64).contains(&f)
    } else {
        false
    }
}

fn valid_package_name(raw: &str) -> bool {
    if raw.len() > MAX_PACKAGE_NAME_LEN {
        return false;
    }
    let mut count = 0usize;
    for segment in raw.split('.') {
        let bytes = segment.as_bytes();
        if bytes.is_empty()
            || !bytes[0].is_ascii_alphabetic()
            || !bytes
                .iter()
                .all(|&b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return false;
        }
        count += 1;
    }
    count >= 2
}

fn forbidden_text_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
}

pub(super) fn validate_args(op: &Operation) -> Result<()> {
    if op.args.keys().any(|key| {
        !matches!(
            key.as_str(),
            "action" | "deviceId" | "operation" | "parameters" | "risk" | "riskReason"
        )
    }) {
        return Err(bad("手机操作不接受额外参数"));
    }

    let operation = op
        .args
        .get("operation")
        .and_then(Value::as_str)
        .ok_or_else(|| bad("不支持的手机操作"))?;
    let required = required_fields(operation).ok_or_else(|| bad("不支持的手机操作"))?;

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

    let empty = serde_json::Map::new();
    let params = match op.args.get("parameters") {
        None => &empty,
        Some(Value::Object(map)) => map,
        Some(_) => return Err(bad("手机操作参数无效")),
    };
    if params.keys().any(|k| !required.contains(&k.as_str()))
        || required.iter().any(|k| !params.contains_key(*k))
    {
        return Err(if required.is_empty() {
            bad_owned(format!("{operation} 不需要 parameters"))
        } else {
            bad_owned(format!(
                "{operation} 的 parameters 需包含且仅包含 {}",
                required.join("、")
            ))
        });
    }

    if required.contains(&"snapshot")
        && !params
            .get("snapshot")
            .and_then(Value::as_str)
            .is_some_and(valid_snapshot)
    {
        return Err(bad("请先用 get_state 获取当前手机页面"));
    }
    if required.contains(&"node") && !params.get("node").is_some_and(valid_node) {
        return Err(bad("控件编号无效"));
    }
    if operation == "open_app"
        && !params
            .get("packageName")
            .and_then(Value::as_str)
            .is_some_and(valid_package_name)
    {
        return Err(bad("请使用 list_apps 返回的包名"));
    }
    if operation == "input_text"
        && !params.get("text").and_then(Value::as_str).is_some_and(|s| {
            s.encode_utf16().count() <= MAX_INPUT_TEXT_CHARS && !s.chars().any(forbidden_text_char)
        })
    {
        return Err(bad("请输入不超过 500 字的单行普通文本"));
    }
    if operation == "scroll"
        && !matches!(
            params.get("direction").and_then(Value::as_str),
            Some("forward" | "backward")
        )
    {
        return Err(bad("滚动方向应为 forward 或 backward"));
    }
    if operation == "swipe"
        && !matches!(
            params.get("direction").and_then(Value::as_str),
            Some("up" | "down" | "left" | "right")
        )
    {
        return Err(bad("滑动方向应为 up、down、left 或 right"));
    }

    let raw = Value::Object(op.args.clone());
    if raw.to_string().contains("{{secret:") || !device_secret_refs(&raw).is_empty() {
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
        domains::runtime::{Reply, ToolReceipt},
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
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };
    use tokio::time::timeout;
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{Message as Wire, client::IntoClientRequest},
    };
    use tokio_util::sync::CancellationToken;

    const SNAPSHOT: &str = "1234567890abcdef";

    fn phone_op(args: Value) -> Operation {
        Operation {
            call_id: "phone-1".into(),
            task: "task-1".into(),
            action: "device.phone".into(),
            args: args.as_object().unwrap().clone(),
            hash: "h".into(),
            target: "phone-dev".into(),
            version: 1,
        }
    }

    #[test]
    fn validate_args_enforces_phone_whitelist_observation_binding_and_rejects_forbidden_inputs() {
        for (operation, parameters) in [
            ("list_apps", None),
            ("list_apps", Some(json!({}))),
            ("get_state", None),
            ("get_state", Some(json!({}))),
            ("screenshot", Some(json!({"snapshot": SNAPSHOT}))),
            (
                "open_app",
                Some(json!({"packageName": "org.example.notes"})),
            ),
            ("tap", Some(json!({"snapshot": SNAPSHOT, "node": 1}))),
            (
                "long_press",
                Some(json!({"snapshot": SNAPSHOT, "node": 150})),
            ),
            (
                "input_text",
                Some(json!({"snapshot": SNAPSHOT, "node": 2, "text": "明天见 🌤️"})),
            ),
            (
                "input_text",
                Some(json!({"snapshot": SNAPSHOT, "node": 2, "text": ""})),
            ),
            (
                "scroll",
                Some(json!({"snapshot": SNAPSHOT, "node": 1, "direction": "backward"})),
            ),
            (
                "scroll",
                Some(json!({"snapshot": SNAPSHOT, "node": 1, "direction": "forward"})),
            ),
            (
                "swipe",
                Some(json!({"snapshot": SNAPSHOT, "direction": "up"})),
            ),
            (
                "swipe",
                Some(json!({"snapshot": SNAPSHOT, "direction": "down"})),
            ),
            (
                "swipe",
                Some(json!({"snapshot": SNAPSHOT, "direction": "left"})),
            ),
            (
                "swipe",
                Some(json!({"snapshot": SNAPSHOT, "direction": "right"})),
            ),
            ("back", Some(json!({"snapshot": SNAPSHOT}))),
            ("home", Some(json!({"snapshot": SNAPSHOT}))),
        ] {
            let mut body = json!({
                "action": "device.phone",
                "deviceId": "phone-dev",
                "operation": operation,
                "risk": "standard",
                "riskReason": "ordinary phone step",
            });
            if let Some(params) = parameters {
                body["parameters"] = params;
            }
            assert!(
                validate_args(&phone_op(body)).is_ok(),
                "failed for {operation}"
            );
        }

        // Unsupported operations, arbitrary intents, raw coordinates, extra keys, bad snapshot/node/text/direction.
        let invalid_cases = [
            json!({"operation": "constructor"}),
            json!({"operation": "shell"}),
            json!({"operation": "get_state", "command": "ignored"}),
            json!({"operation": "get_state", "parameters": null}),
            json!({"operation": "get_state", "parameters": []}),
            json!({"operation": "list_apps", "parameters": {"extra": true}}),
            json!({"operation": "open_app", "parameters": {"packageName": "https://example.invalid/"}}),
            json!({"operation": "open_app", "parameters": {"packageName": "org"}}),
            json!({"operation": "open_app", "parameters": {"packageName": "org..bad"}}),
            json!({"operation": "open_app", "parameters": {"packageName": "org.1bad"}}),
            json!({"operation": "open_app", "parameters": {"packageName": "org.example", "intent": "anything"}}),
            json!({"operation": "tap", "parameters": {"snapshot": SNAPSHOT, "x": 20, "y": 30}}),
            json!({"operation": "screenshot"}),
            json!({"operation": "back", "parameters": {"snapshot": "old"}}),
            json!({"operation": "back", "parameters": {"snapshot": "1234567890ABCDEF"}}),
            json!({"operation": "swipe", "parameters": {"snapshot": SNAPSHOT, "direction": "forward"}}),
            json!({"operation": "scroll", "parameters": {"snapshot": SNAPSHOT, "node": 1, "direction": "up"}}),
            json!({"operation": "tap", "parameters": {"snapshot": SNAPSHOT, "node": 0}}),
            json!({"operation": "tap", "parameters": {"snapshot": SNAPSHOT, "node": -1}}),
            json!({"operation": "tap", "parameters": {"snapshot": SNAPSHOT, "node": 1.5}}),
            json!({"operation": "tap", "parameters": {"snapshot": SNAPSHOT, "node": 151}}),
            json!({"operation": "tap", "parameters": {"snapshot": SNAPSHOT, "node": "1"}}),
            json!({"operation": "input_text", "parameters": {"snapshot": SNAPSHOT, "node": 1, "text": "a\nb"}}),
            json!({"operation": "input_text", "parameters": {"snapshot": SNAPSHOT, "node": 1, "text": "a\u{202e}b"}}),
            json!({"operation": "input_text", "parameters": {"snapshot": SNAPSHOT, "node": 1, "text": "a\u{2066}b"}}),
            json!({"operation": "input_text", "parameters": {"snapshot": SNAPSHOT, "node": 1, "text": "a\u{2028}b"}}),
            json!({"operation": "input_text", "parameters": {"snapshot": SNAPSHOT, "node": 1, "text": "x".repeat(501)}}),
            json!({"operation": "list_apps", "risk": "high"}),
            json!({"operation": "list_apps", "riskReason": "r".repeat(MAX_RISK_REASON_CHARS + 1)}),
            json!({"operation": "input_text", "parameters": {"snapshot": SNAPSHOT, "node": 1, "text": "{{secret:sec_abcdefghijkl.token}}"}}),
            json!({"operation": "input_text", "parameters": {"snapshot": SNAPSHOT, "node": 1, "text": "sec_abcdefghijkl.token"}}),
        ];
        for mut case in invalid_cases {
            let obj = case.as_object_mut().unwrap();
            obj.insert("action".into(), json!("device.phone"));
            obj.insert("deviceId".into(), json!("phone-dev"));
            assert!(
                validate_args(&phone_op(case.clone())).is_err(),
                "accepted {case}"
            );
        }
    }

    struct PhoneAuth {
        wid: Uuid,
        tokens: Mutex<HashMap<String, String>>,
    }

    impl PhoneAuth {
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

    impl http::RequestAuth for PhoneAuth {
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
                    nonce: "device-phone-fixture".into(),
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

    struct PhonePorts {
        workspace: Arc<Workspace>,
        phone_active: AtomicBool,
    }

    impl Identity for PhonePorts {
        fn owner<'a>(&'a self, _: &'a WorkspaceContext, _: &'a Call) -> Pending<'a, Login> {
            Box::pin(async { Ok(Login::default()) })
        }
        fn phone_active<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a str,
            _: &'a Call,
        ) -> Pending<'a, bool> {
            let active = self.phone_active.load(Ordering::SeqCst);
            Box::pin(async move { Ok(active) })
        }
    }

    impl FinanceSessions<PgWrite> for PhonePorts {
        fn has_session<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
            Box::pin(async { Ok(false) })
        }
    }

    impl Views<PgRead, PgWrite> for PhonePorts {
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

    impl WakePort<PgRead> for PhonePorts {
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

    impl AuxiliaryPort for PhonePorts {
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

    impl Updates for PhonePorts {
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
        registry: Arc<Registry>,
        ports: Arc<PhonePorts>,
        _app: Arc<http::AppState>,
        auth: Arc<PhoneAuth>,
        addr: SocketAddr,
        stop: CancellationToken,
        server: tokio::task::JoinHandle<std::io::Result<()>>,
        run: Run,
    }

    impl Harness {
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
            INSERT INTO app.user_sessions VALUES(app.current_wid(),'session','personal','local-owner','native-v1',{until},NULL,1);
            INSERT INTO app.client_sessions VALUES(app.current_wid(),'session','合成 Android',NULL);
            INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','local-owner','active');
            INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id) VALUES(app.current_wid(),'b','local-owner','personal') ON CONFLICT DO NOTHING;
            INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,approval_mode,version)
              VALUES(app.current_wid(),'b','personal','local-owner','{{"inheritDefaults":true}}','ask',1);
            INSERT INTO app.agent_approval_settings(wid,bot_id,mode,version)
              VALUES(app.current_wid(),'b','standard',1);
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
            let auth = Arc::new(PhoneAuth::new(db.wid));
            let ports = Arc::new(PhonePorts {
                workspace: workspace.clone(),
                phone_active: AtomicBool::new(true),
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
                registry,
                ports,
                _app: app,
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
            platform: &str,
            session: Option<&str>,
        ) -> (String, String) {
            let mut tx = self.store.write(&self.ctx, &self.fence).await.unwrap();
            let paired = tx
                .pair_device(&owner(), name, session, platform, None, &[])
                .await
                .unwrap();
            tx.commit().await.unwrap();
            self.auth.register(&paired.token, &paired.device_id);
            (paired.device_id, paired.token)
        }

        async fn connect_phone(
            &self,
            token: &str,
            policy_version: i64,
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
                "platform": "android",
                "phone": true,
                "policyVersion": policy_version,
                "read": true,
                "exec": true,
                "computer": true,
                "identity": {
                    "hostname": "synth-android",
                    "os": "android",
                    "supported": ["device.exec", "device.computer", "secret-material"],
                }
            });
            ws.send(Wire::text(hello.to_string())).await.unwrap();
            let bound = recv_json(&mut ws).await;
            assert_eq!(bound["type"], "bound");
            ws
        }

        async fn connect_linux(
            &self,
            token: &str,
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
                "platform": "linux",
                "policyVersion": 1,
                "read": true,
                "exec": true,
                "computer": false,
                "identity": {
                    "hostname": "synth-linux",
                    "os": "linux",
                    "supported": ["device.info", "device.exec"],
                }
            });
            ws.send(Wire::text(hello.to_string())).await.unwrap();
            let bound = recv_json(&mut ws).await;
            assert_eq!(bound["type"], "bound");
            ws
        }

        async fn propose_phone(&self, db: &Database, args: Value) -> (String, Reply) {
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
                action: "device.phone".into(),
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
                .expect("remote phone operation");
            let outbound = self
                .workspace
                .outbound(&mut tx, &op)
                .await
                .unwrap()
                .expect("phone outbound");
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
    async fn phone_dispatches_authorized_actions_with_real_receipt_and_enforces_privacy_and_revocation()
     {
        isolated(|db: Database| async move {
            let h = Harness::start(&db).await;
            let rule = h.registry.rule("device.phone").unwrap();
            assert_eq!((rule.scope, rule.gate), (ToolScope::Private, ToolGate::Direct));

            let (phone_id, phone_token) = h.pair("合成 Android", "android", Some("session")).await;
            let mut phone_ws = h.connect_phone(&phone_token, 7).await;

            // 1) Authorized observation (`list_apps`) dispatches and settles real receipt.
            let (id1, reply1) = h
                .propose_phone(
                    &db,
                    json!({
                        "action": "device.phone",
                        "deviceId": phone_id,
                        "operation": "list_apps",
                    }),
                )
                .await;
            assert!(matches!(reply1, Reply::Pending(PendingState::Executing)));
            let (attempt1, op1, outbound1) = h.claim_and_prepare().await;
            let peer1 = async {
                let cmd = recv_json(&mut phone_ws).await;
                assert_eq!(cmd["type"], "call");
                assert_eq!(cmd["callId"], id1);
                assert_eq!(cmd["localPolicyVersion"], 7);
                assert_eq!(cmd["args"]["operation"], "list_apps");
                let body = json!({"apps": [{"name": "便签", "packageName": "org.example.notes"}]});
                let wire = hash(&body.to_string());
                phone_ws
                    .send(Wire::text(
                        json!({
                            "type": "result",
                            "callId": id1,
                            "argumentHash": cmd["argumentHash"],
                            "resultHash": wire,
                            "result": body,
                        })
                        .to_string(),
                    ))
                    .await
                    .unwrap();
                let ack = recv_json(&mut phone_ws).await;
                assert_eq!(ack["type"], "ack");
                assert_eq!(ack["resultHash"], wire);
            };
            let (dispatch1, ()) = tokio::join!(outbound1(call()), peer1);
            let dispatch1 = dispatch1.unwrap();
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
                panic!("expected committed list_apps result");
            };
            assert_eq!(res1.outcome, ToolOutcome::Succeeded);
            assert_eq!(res1.result["apps"][0]["packageName"], "org.example.notes");
            drop(read);

            // 2) Observation-bound gesture (`tap`) acquires the screen lease and returns real receipt.
            let (id2, reply2) = h
                .propose_phone(
                    &db,
                    json!({
                        "action": "device.phone",
                        "deviceId": phone_id,
                        "operation": "tap",
                        "parameters": {"snapshot": SNAPSHOT, "node": 2},
                    }),
                )
                .await;
            assert!(matches!(reply2, Reply::Pending(PendingState::Executing)));
            let (attempt2, op2, outbound2) = h.claim_and_prepare().await;
            let peer2 = async {
                let cmd = recv_json(&mut phone_ws).await;
                assert_eq!(cmd["type"], "call");
                assert_eq!(cmd["callId"], id2);
                assert_eq!(cmd["args"]["operation"], "tap");
                assert_eq!(cmd["args"]["parameters"]["snapshot"], SNAPSHOT);
                assert_eq!(cmd["args"]["parameters"]["node"], 2);
                let body = json!({"ok": true, "confirmed": true});
                let wire = hash(&body.to_string());
                phone_ws
                    .send(Wire::text(
                        json!({
                            "type": "result",
                            "callId": id2,
                            "argumentHash": cmd["argumentHash"],
                            "resultHash": wire,
                            "result": body,
                        })
                        .to_string(),
                    ))
                    .await
                    .unwrap();
                let ack = recv_json(&mut phone_ws).await;
                assert_eq!(ack["type"], "ack");
            };
            let (dispatch2, ()) = tokio::join!(outbound2(call()), peer2);
            let dispatch2 = dispatch2.unwrap();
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
            let lease_task: String = sqlx::query_scalar(
                "SELECT task_id FROM app.device_resource_leases WHERE wid=$1 AND device_id=$2 AND resource='screen'",
            )
            .bind(db.wid)
            .bind(&phone_id)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(lease_task, "task");

            // 3) Targeting a non-phone computer fails pre-send without touching DCP.
            let (linux_id, linux_token) = h.pair("合成 Linux", "linux", None).await;
            let mut linux_ws = h.connect_linux(&linux_token).await;
            let (id3, reply3) = h
                .propose_phone(
                    &db,
                    json!({
                        "action": "device.phone",
                        "deviceId": linux_id,
                        "operation": "list_apps",
                    }),
                )
                .await;
            assert!(matches!(reply3, Reply::Pending(PendingState::Executing)));
            let (attempt3, op3, outbound3) = h.claim_and_prepare().await;
            let dispatch3 = outbound3(call()).await.unwrap();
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
            let mut read = h.store.read(&h.ctx).await.unwrap();
            let Reply::Result(res3) = read.lookup_tool(&h.run, &id3).await.unwrap() else {
                panic!("expected pre-send rejection for non-phone device");
            };
            assert_eq!(res3.outcome, ToolOutcome::Failed);
            assert_eq!(res3.result["error"], "请在 Android 客户端的设置 → 设备中授权手机控制");
            drop(read);

            // 4) Non-owner/system input violates privacy restriction and is rejected at proposal.
            db.seed(
                &h.store,
                &h.ctx,
                &h.fence,
                r#"INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,task_id,sender_session_id,client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
                   VALUES(app.current_wid(),'i2','personal','local-owner','b','c','task','session','client-2',2,'steer','{"role":"system"}',repeat('b',64),'accepted',101)"#,
            )
            .await;
            let (_, reply4) = h
                .propose_phone(
                    &db,
                    json!({
                        "action": "device.phone",
                        "deviceId": phone_id,
                        "operation": "get_state",
                    }),
                )
                .await;
            let Reply::Result(res4) = reply4 else {
                panic!("expected privacy rejection for system input");
            };
            assert_eq!(res4.outcome, ToolOutcome::Rejected);

            // 5) Revoking the phone login session rejects dispatch pre-send.
            db.seed(
                &h.store,
                &h.ctx,
                &h.fence,
                r#"INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,task_id,sender_session_id,client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
                   VALUES(app.current_wid(),'i3','personal','local-owner','b','c','task','session','client-3',3,'steer','{"text":"resume"}',repeat('c',64),'accepted',102)"#,
            )
            .await;
            h.ports.phone_active.store(false, Ordering::SeqCst);
            let (id5, reply5) = h
                .propose_phone(
                    &db,
                    json!({
                        "action": "device.phone",
                        "deviceId": phone_id,
                        "operation": "get_state",
                    }),
                )
                .await;
            assert!(matches!(reply5, Reply::Pending(PendingState::Executing)));
            let (attempt5, op5, outbound5) = h.claim_and_prepare().await;
            let dispatch5 = outbound5(call()).await.unwrap();
            h.store
                .register_result(
                    &h.ctx,
                    &h.fence,
                    &ToolReceipt {
                        attempt: &attempt5,
                        operation: &op5,
                        result: &dispatch5,
                        mask: h.workspace.as_ref(),
                    },
                )
                .await
                .unwrap();
            let mut read = h.store.read(&h.ctx).await.unwrap();
            let Reply::Result(res5) = read.lookup_tool(&h.run, &id5).await.unwrap() else {
                panic!("expected pre-send rejection after phone session revocation");
            };
            assert_eq!(res5.outcome, ToolOutcome::Failed);
            assert_eq!(res5.result["error"], "手机未授权或登录已失效");
            drop(read);

            let _ = linux_ws.close(None).await;
            let _ = phone_ws.close(None).await;
            h.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn phone_rejects_stale_connection_and_never_replays_unknown_after_send() {
        isolated(|db: Database| async move {
            let h = Harness::start(&db).await;

            // 1) Stale connection generation is rejected pre-send without reaching DCP.
            let (stale_id, stale_token) = h.pair("旧连接手机", "android", Some("session")).await;
            let mut stale_ws = h.connect_phone(&stale_token, 3).await;
            db.seed(
                &h.store,
                &h.ctx,
                &h.fence,
                &format!("UPDATE app.devices SET connection=gen_random_uuid() WHERE id='{stale_id}'"),
            )
            .await;
            let (id1, reply1) = h
                .propose_phone(
                    &db,
                    json!({
                        "action": "device.phone",
                        "deviceId": stale_id,
                        "operation": "get_state",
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
                panic!("expected pre-send rejection for stale phone connection");
            };
            assert_eq!(res1.outcome, ToolOutcome::Failed);
            drop(read);
            let _ = stale_ws.close(None).await;

            // 2) Disconnect after DCP send settles as unknown and must NEVER auto-replay.
            let until = now_ms() + 300_000;
            db.seed(
                &h.store,
                &h.ctx,
                &h.fence,
                &format!(
                    "INSERT INTO app.user_sessions VALUES(app.current_wid(),'session-2','personal','local-owner','native-v1',{until},NULL,1);
                     INSERT INTO app.client_sessions VALUES(app.current_wid(),'session-2','合成手机二号',NULL);"
                ),
            )
            .await;
            let (live_id, live_token) = h.pair("在线手机", "android", Some("session-2")).await;
            let mut live_ws = h.connect_phone(&live_token, 4).await;
            let (id2, reply2) = h
                .propose_phone(
                    &db,
                    json!({
                        "action": "device.phone",
                        "deviceId": live_id,
                        "operation": "tap",
                        "parameters": {"snapshot": SNAPSHOT, "node": 1},
                    }),
                )
                .await;
            assert!(matches!(reply2, Reply::Pending(PendingState::Executing)));
            let (attempt2, op2, outbound2) = h.claim_and_prepare().await;
            let drop_after_recv = async {
                let cmd = recv_json(&mut live_ws).await;
                assert_eq!(cmd["type"], "call");
                assert_eq!(cmd["callId"], id2);
                drop(live_ws);
            };
            let (dispatch2, ()) = tokio::join!(outbound2(call()), drop_after_recv);
            let dispatch2 = dispatch2.unwrap();
            assert!(matches!(dispatch2, Dispatch::Unknown));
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
            let status2: String =
                sqlx::query_scalar("SELECT status FROM app.tool_calls WHERE wid=$1 AND id=$2")
                    .bind(db.wid)
                    .bind(&id2)
                    .fetch_one(&db.admin)
                    .await
                    .unwrap();
            assert_eq!(status2, "unknown");
            let mut tx = h.store.write(&h.ctx, &h.fence).await.unwrap();
            tx.lock_workflow().await.unwrap();
            tx.recover_effects().await.unwrap();
            assert!(tx.claim_due(TOOLS, 1).await.unwrap().is_empty());
            tx.commit().await.unwrap();

            h.shutdown().await;
        })
        .await;
    }
}
