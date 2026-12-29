//! `device.computer` GUI operation broker wiring (B3).
//!
//! Reuses A1 target-session authorization, D09 approval/remembered rules,
//! D04/D08 single-dispatch DCP execution, D16 secret injection & media-safe
//! masking, and adds Core-side argument restrictions, live socket generation
//! rechecks, and fresh observation enforcement before dispatching GUI writes.
use super::super::*;
use super::session;
use core_domain::{
    access::WorkspaceContext,
    domains::{
        conversations::Pending,
        devices::{
            bad,
            computer::{ObservationNeed, validate_computer_args},
        },
        runtime::{Dispatch, Operation, Outbound},
    },
};
use core_store::{ReadTx, Store, domains::runtime::bridge::Workspace, postgres::PgWrite};
use serde_json::Value;

enum ComputerPlan {
    Execute {
        ctx: WorkspaceContext,
        epoch: u64,
        auth: session::CallAuth,
        target: session::ResolvedTarget,
        observation: ObservationNeed,
        op: Operation,
    },
    Fail(CoreError),
}

fn is_business_preflight_error(err: &CoreError) -> bool {
    matches!(
        err,
        CoreError::Legacy {
            status: 400 | 404,
            ..
        }
    )
}

pub(super) fn prepare<'a>(
    services: &'a DeviceServices,
    workspace: &'a Workspace,
    tx: &'a mut PgWrite,
    op: &'a Operation,
) -> Pending<'a, Outbound> {
    Box::pin(async move {
        if op.action != "device.computer" {
            return Err(CoreError::Forbidden);
        }
        let ctx = tx.context().clone();
        services.check_context(&ctx)?;
        let epoch = tx.fence().epoch();
        let auth = session::verify_call_session(workspace, tx, op, epoch).await?;
        let app = services.app()?;
        let gateway = app.service::<domains::devices::Gateway>()?;
        let owner = gateway.owner.clone();

        let plan = match async {
            let device_id = session::target_device_id(op)?;
            let args = Value::Object(op.args.clone());
            let parsed = validate_computer_args(&args)?;
            let target = session::resolve_target_device(
                tx,
                &owner,
                &device_id,
                session::TargetRequirement::DcpAction("device.computer"),
            )
            .await?;

            if !matches!(parsed.observation, ObservationNeed::None) {
                let socket = target
                    .connection
                    .filter(|_| session::verify_live_connection(&gateway, &target))
                    .ok_or_else(|| bad("设备连接已中断或已重连，请重新观察当前屏幕后再操作"))?;
                let policy_version = target
                    .local_policy_version
                    .ok_or_else(|| bad("设备未连接或未提供本地授权"))?;
                tx.verify_computer_observation(
                    &auth.conversation,
                    &device_id,
                    socket,
                    policy_version,
                    &parsed.observation,
                )
                .await?;
            } else if target.connection.is_some()
                && !session::verify_live_connection(&gateway, &target)
            {
                return Err(bad("设备连接已变化，请稍后重试"));
            }

            Ok::<_, CoreError>(ComputerPlan::Execute {
                ctx,
                epoch,
                auth,
                target,
                observation: parsed.observation,
                op: session::clone_operation(op),
            })
        }
        .await
        {
            Ok(plan) => plan,
            Err(err) if is_business_preflight_error(&err) => ComputerPlan::Fail(err),
            Err(err) => return Err(err),
        };

        let services = services.clone();
        let workspace = workspace.clone();
        let call_id = op.call_id.clone();
        let send: Outbound = Box::new(move |call| {
            Box::pin(async move {
                let ComputerPlan::Execute {
                    ctx,
                    epoch,
                    auth,
                    target,
                    observation,
                    op,
                } = plan
                else {
                    let ComputerPlan::Fail(err) = plan else {
                        unreachable!()
                    };
                    return Ok(failed(call_id, err));
                };
                if call.cancel.is_cancelled() || services.shutdown.is_cancelled() {
                    return Ok(Dispatch::NotExecuted);
                }
                let app = match services.app() {
                    Ok(app) => app,
                    Err(_) => return Ok(Dispatch::NotExecuted),
                };
                let gateway = match app.service::<domains::devices::Gateway>() {
                    Ok(gateway) => gateway,
                    Err(_) => return Ok(Dispatch::NotExecuted),
                };
                {
                    let mut read = match services.store.read(&ctx).await {
                        Ok(read) => read,
                        Err(_) => return Ok(Dispatch::NotExecuted),
                    };
                    match session::verify_call_session(&workspace, &mut read, &op, epoch).await {
                        Ok(current) if current == auth => {}
                        _ => return Ok(Dispatch::NotExecuted),
                    }
                    let current = match session::resolve_target_device(
                        &mut read,
                        &gateway.owner,
                        &op.target,
                        session::TargetRequirement::DcpAction("device.computer"),
                    )
                    .await
                    {
                        Ok(target) => target,
                        Err(err) if is_business_preflight_error(&err) => {
                            return Ok(failed(op.call_id, err));
                        }
                        Err(_) => return Ok(Dispatch::NotExecuted),
                    };
                    if current.local_policy_version != target.local_policy_version {
                        return Ok(failed(
                            op.call_id,
                            bad("设备本地权限版本已变化，请重新观察后再操作"),
                        ));
                    }
                    if !matches!(observation, ObservationNeed::None) {
                        let Some(socket) = current.connection.filter(|_| {
                            current.connection == target.connection
                                && session::verify_live_connection(&gateway, &current)
                        }) else {
                            return Ok(failed(
                                op.call_id,
                                bad("设备连接已中断或已重连，请重新观察当前屏幕后再操作"),
                            ));
                        };
                        let Some(policy_version) = current.local_policy_version else {
                            return Ok(failed(op.call_id, bad("设备未连接或未提供本地授权")));
                        };
                        match read
                            .verify_computer_observation(
                                &auth.conversation,
                                &op.target,
                                socket,
                                policy_version,
                                &observation,
                            )
                            .await
                        {
                            Ok(()) => {}
                            Err(err) if is_business_preflight_error(&err) => {
                                return Ok(failed(op.call_id, err));
                            }
                            Err(_) => return Ok(Dispatch::NotExecuted),
                        }
                    } else if current.connection.is_some()
                        && !session::verify_live_connection(&gateway, &current)
                    {
                        return Ok(failed(op.call_id, bad("设备连接已变化，请稍后重试")));
                    }
                }
                let fence = match ctx.claim(&services.store, &call).await {
                    Ok(fence) if fence.epoch() == epoch => fence,
                    _ => return Ok(Dispatch::NotExecuted),
                };
                session::dispatch_dcp_call(&app, &ctx, &fence, &op, &call).await
            })
        });
        Ok(send)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::devices::{Gateway, Ports, ROUTES};
    use base64::{Engine, engine::general_purpose::STANDARD};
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

    struct DeviceAuth {
        wid: Uuid,
        tokens: Mutex<HashMap<String, String>>,
    }
    impl DeviceAuth {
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
    impl http::RequestAuth for DeviceAuth {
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
                    nonce: "computer-fixture".into(),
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
            Box::pin(async { Ok(json!({"ok": true})) })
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
            Box::pin(async { Ok(WakeAck::Rejected("unused".into())) })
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
            Box::pin(async { Ok(json!({"ok": true})) })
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

    struct ComputerHarness {
        store: PgStore,
        ctx: WorkspaceContext,
        fence: core_domain::access::WriteFence,
        workspace: Arc<Workspace>,
        _app: Arc<http::AppState>,
        auth: Arc<DeviceAuth>,
        addr: SocketAddr,
        stop: CancellationToken,
        server: tokio::task::JoinHandle<std::io::Result<()>>,
        run: Run,
    }

    impl ComputerHarness {
        async fn start(db: &Database, approval_mode: &str) -> Self {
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
                INSERT INTO app.client_sessions VALUES(app.current_wid(),'session-mac','MacBook',NULL);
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
                  VALUES(app.current_wid(),'task','b','local-owner','c','running',1,{until},'personal',1,'session-mac');
                INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key) VALUES(app.current_wid(),'task','b','owner','owner-task:task');
                INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
                  VALUES(app.current_wid(),'run','task','personal','local-owner','c','b','runtime',1,'worker','conn',1,'model','active',1);
                INSERT INTO app.session_event(wid,conversation_id,seq,event_id,schema_version,kind,payload,created_ms)
                  VALUES(app.current_wid(),'c',0,'root',1,'session_start','{{"model":"mock"}}',0);
                INSERT INTO app.session_branch VALUES(app.current_wid(),'c','main','root','root');
                INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,model,pending_input_ids) VALUES(app.current_wid(),'c',0,'root','mock','{{}}');
                INSERT INTO app.run_lease(wid,conversation_id,run_id,generation,task_id,runtime_id,owner_epoch,checkpoint_id,through,deadline_ms,created_ms)
                  VALUES(app.current_wid(),'c','run',1,'task','runtime',{},'cp',0,{until},1);"#,
                    fence.epoch()
                ),
            )
            .await;

            let auth = Arc::new(DeviceAuth::new(db.wid));
            let ports = Arc::new(StubPorts {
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
                auth,
                addr,
                stop,
                server,
                run,
            }
        }

        async fn pair(&self, name: &str, platform: &str) -> (String, String) {
            let mut tx = self.store.write(&self.ctx, &self.fence).await.unwrap();
            let paired = tx
                .pair_device(&owner(), name, Some("session-mac"), platform, None, &[])
                .await
                .unwrap();
            tx.commit().await.unwrap();
            self.auth.register(&paired.token, &paired.device_id);
            (paired.device_id, paired.token)
        }

        async fn connect(
            &self,
            token: &str,
            policy_version: i64,
            computer: bool,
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
                "policyVersion": policy_version,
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

        async fn propose_call(&self, db: &Database, args: Value) -> (String, Reply) {
            let id = Uuid::new_v4().to_string();
            let proposal = ToolCall {
                call_id: id.clone(),
                provider_id: id.clone(),
                name: "computer_use".into(),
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
                action: "device.computer".into(),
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

        async fn claim_ready(&self) -> (core_store::postgres::Attempt, Operation, Outbound) {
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
                .expect("computer outbound");
            tx.commit().await.unwrap();
            (attempt, op, outbound)
        }

        async fn settle_and_lookup(
            &self,
            id: &str,
            attempt: &core_store::postgres::Attempt,
            op: &Operation,
            dispatch: &Dispatch,
        ) -> core_wire::runner::v1::ToolResult {
            let receipt = ToolReceipt {
                attempt,
                operation: op,
                result: dispatch,
                mask: self.workspace.as_ref(),
            };
            self.store
                .register_result(&self.ctx, &self.fence, &receipt)
                .await
                .unwrap();
            let mut read = self.store.read(&self.ctx).await.unwrap();
            let Reply::Result(saved) = read.lookup_tool(&self.run, id).await.unwrap() else {
                panic!("expected committed tool result for {id}");
            };
            saved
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
    async fn computer_observation_image_return_generation_recheck_and_unknown_no_retry() {
        isolated(|db: Database| async move {
            let h = ComputerHarness::start(&db, "full").await;
            let (dev_id, token) = h.pair("合成 Mac", "macos").await;
            let mut ws = h
                .connect(&token, 1, true, &["device.info", "device.computer"])
                .await;

            // 1. Write without prior observation is rejected pre-dispatch without hitting DCP.
            let (unobs_id, _) = h
                .propose_call(
                    &db,
                    json!({
                        "action": "device.computer",
                        "deviceId": dev_id,
                        "operation": "click",
                        "parameters": {"pid": 100, "window_id": 200, "x": 12, "y": 34}
                    }),
                )
                .await;
            let (att, op, out) = h.claim_ready().await;
            let dispatch = out(call()).await.unwrap();
            let unobs = h.settle_and_lookup(&unobs_id, &att, &op, &dispatch).await;
            assert_eq!(unobs.outcome, ToolOutcome::Failed);
            assert!(
                unobs.result["error"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("get_window_state")
            );

            // 2. Observe window via get_window_state with a >512KB image: real result & Media ref survive intact.
            let (obs_id, _) = h
                .propose_call(
                    &db,
                    json!({
                        "action": "device.computer",
                        "deviceId": dev_id,
                        "operation": "get_window_state",
                        "parameters": {"pid": 100, "window_id": 200}
                    }),
                )
                .await;
            let (att, op, out) = h.claim_ready().await;
            let big_png = vec![0x89_u8; 450 * 1024];
            let big_b64 = STANDARD.encode(&big_png);
            assert!(big_b64.len() > 512 * 1024);
            let reply_obs = async {
                let cmd = recv_json(&mut ws).await;
                assert_eq!(cmd["type"], "call");
                assert_eq!(cmd["callId"], obs_id);
                let body = json!({
                    "text": "Window ready",
                    "structured": {"pid": 100, "window_id": 200, "snapshot_id": "snap-live-1"},
                    "images": [{"type": "image", "mimeType": "image/png", "data": big_b64}],
                    "isError": false,
                });
                let wire = hash(&body.to_string());
                ws.send(Wire::text(
                    json!({
                        "type": "result",
                        "callId": obs_id,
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
            let (dispatch, ()) = tokio::join!(out(call()), reply_obs);
            let obs = h
                .settle_and_lookup(&obs_id, &att, &op, &dispatch.unwrap())
                .await;
            assert_eq!(obs.outcome, ToolOutcome::Succeeded);
            assert_eq!(obs.result["structured"]["snapshot_id"], "snap-live-1");
            assert!(obs.result.get("images").is_none());
            assert_eq!(obs.media.len(), 1);
            assert_eq!(obs.media[0].attachment_ref, format!("tool-image:{obs_id}:0"));
            assert_eq!(obs.media[0].mime, "image/png");
            let mut read = h.store.read(&h.ctx).await.unwrap();
            let loaded_bytes = read
                .computer_tool_image("c", "b", &obs_id, 0)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(loaded_bytes, big_png);
            drop(read);

            // 3. Window click succeeds on the same live socket generation and local policy version.
            let (click_id, _) = h
                .propose_call(
                    &db,
                    json!({
                        "action": "device.computer",
                        "deviceId": dev_id,
                        "operation": "click",
                        "parameters": {"element_token": "snap-live-1:7", "pid": 100, "window_id": 200}
                    }),
                )
                .await;
            let (att, op, out) = h.claim_ready().await;
            let reply_click = async {
                let cmd = recv_json(&mut ws).await;
                assert_eq!(cmd["callId"], click_id);
                let body = json!({"text": "clicked", "structured": {"ok": true}, "images": [], "isError": false});
                let wire = hash(&body.to_string());
                ws.send(Wire::text(
                    json!({
                        "type": "result",
                        "callId": click_id,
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
            let (dispatch, ()) = tokio::join!(out(call()), reply_click);
            let clicked = h
                .settle_and_lookup(&click_id, &att, &op, &dispatch.unwrap())
                .await;
            assert_eq!(clicked.outcome, ToolOutcome::Succeeded);
            assert_eq!(clicked.result["text"], "clicked");

            // 4. Reconnect (new socket generation) invalidates the earlier observation for writes.
            let _ = ws.close(None).await;
            let mut ws2 = h
                .connect(&token, 1, true, &["device.info", "device.computer"])
                .await;
            let (stale_id, _) = h
                .propose_call(
                    &db,
                    json!({
                        "action": "device.computer",
                        "deviceId": dev_id,
                        "operation": "click",
                        "parameters": {"pid": 100, "window_id": 200, "x": 12, "y": 34}
                    }),
                )
                .await;
            let (att, op, out) = h.claim_ready().await;
            let dispatch = out(call()).await.unwrap();
            let stale = h.settle_and_lookup(&stale_id, &att, &op, &dispatch).await;
            assert_eq!(stale.outcome, ToolOutcome::Failed);
            assert!(
                stale.result["error"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("get_window_state")
            );

            // 5. Unknown device response stays Unknown and is never re-dispatched.
            let (unk_id, _) = h
                .propose_call(
                    &db,
                    json!({
                        "action": "device.computer",
                        "deviceId": dev_id,
                        "operation": "launch_app",
                        "parameters": {"name": "Notes"}
                    }),
                )
                .await;
            let (att, op, out) = h.claim_ready().await;
            let reply_unknown = async {
                let cmd = recv_json(&mut ws2).await;
                assert_eq!(cmd["callId"], unk_id);
                ws2.send(Wire::text(
                    json!({"type": "unknown", "callId": unk_id}).to_string(),
                ))
                .await
                .unwrap();
            };
            let (dispatch, ()) = tokio::join!(out(call()), reply_unknown);
            let dispatch = dispatch.unwrap();
            assert!(matches!(dispatch, Dispatch::Unknown));
            let receipt = ToolReceipt {
                attempt: &att,
                operation: &op,
                result: &dispatch,
                mask: h.workspace.as_ref(),
            };
            h.store
                .register_result(&h.ctx, &h.fence, &receipt)
                .await
                .unwrap();
            let mut read = h.store.read(&h.ctx).await.unwrap();
            let Reply::Result(unk_res) = read.lookup_tool(&h.run, &unk_id).await.unwrap() else {
                panic!("expected unknown result");
            };
            assert_eq!(unk_res.outcome, ToolOutcome::Unknown);

            let _ = ws2.close(None).await;
            h.shutdown().await;
        })
        .await;
    }

    #[tokio::test]
    async fn computer_approval_secret_injection_masking_and_restrictions() {
        isolated(|db: Database| async move {
            let h = ComputerHarness::start(&db, "standard").await;
            let (dev_id, token) = h.pair("办公 Mac", "macos").await;
            let mut ws = h
                .connect(
                    &token,
                    1,
                    true,
                    &["device.info", "device.computer", "secret-material"],
                )
                .await;

            // Create a vault secret to test injection + image drop masking.
            let mut tx = h.store.write(&h.ctx, &h.fence).await.unwrap();
            let created = tx
                .vault_create(
                    &h.workspace.vault,
                    &json!({
                        "scene": "GUI Login",
                        "form": {"fields": [{"key": "pass", "label": "Pass", "type": "password"}]},
                        "values": {"pass": "gui-secret-value-42"},
                    }),
                    "user",
                    &Audit::app("user", None),
                )
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let sec_id = created["id"].as_str().unwrap().to_owned();

            // 1. Forbidden operation and disabled computer device fail at proposal without creating approvals.
            let (_, bad_op) = h
                .propose_call(
                    &db,
                    json!({
                        "action": "device.computer",
                        "deviceId": dev_id,
                        "operation": "run_script"
                    }),
                )
                .await;
            assert!(matches!(
                bad_op,
                Reply::Result(r) if r.outcome == ToolOutcome::Failed
            ));

            // 2. Read operation (`get_window_state`) executes directly even in `standard` mode.
            let (obs_id, obs_reply) = h
                .propose_call(
                    &db,
                    json!({
                        "action": "device.computer",
                        "deviceId": dev_id,
                        "operation": "get_window_state",
                        "parameters": {"pid": 55, "window_id": 66}
                    }),
                )
                .await;
            assert!(matches!(obs_reply, Reply::Pending(PendingState::Executing)));
            let (att, op, out) = h.claim_ready().await;
            let reply_obs = async {
                let cmd = recv_json(&mut ws).await;
                let body = json!({
                    "text": "ok",
                    "structured": {"pid": 55, "window_id": 66, "snapshot_id": "snap-sec-1"},
                    "images": [],
                    "isError": false
                });
                let wire = hash(&body.to_string());
                ws.send(Wire::text(
                    json!({
                        "type": "result",
                        "callId": obs_id,
                        "argumentHash": cmd["argumentHash"],
                        "resultHash": wire,
                        "result": body,
                    })
                    .to_string(),
                ))
                .await
                .unwrap();
                let _ = recv_json(&mut ws).await;
            };
            let (dispatch, ()) = tokio::join!(out(call()), reply_obs);
            h.settle_and_lookup(&obs_id, &att, &op, &dispatch.unwrap())
                .await;

            // 3. Write with secret template parks for approval in `standard` mode; approving injects secret_material and masks result.
            let (type_id, type_reply) = h
                .propose_call(
                    &db,
                    json!({
                        "action": "device.computer",
                        "deviceId": dev_id,
                        "operation": "type_text",
                        "risk": "dangerous",
                        "riskReason": "submit password",
                        "parameters": {
                            "pid": 55,
                            "window_id": 66,
                            "text": format!("{{{{secret:{sec_id}.pass}}}}")
                        }
                    }),
                )
                .await;
            assert!(matches!(type_reply, Reply::Pending(PendingState::Approval)));
            let (apr_id, apr_hash): (String, String) = sqlx::query_as(
                "SELECT id, argument_hash FROM app.approvals WHERE wid=$1 AND tool_call_id=$2",
            )
            .bind(db.wid)
            .bind(&type_id)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            let mut tx = h.store.write(&h.ctx, &h.fence).await.unwrap();
            let bridge = h.workspace.bridge();
            assert_eq!(
                tx.decide_approval(
                    &bridge,
                    &Decision {
                        id: &apr_id,
                        hash: &apr_hash,
                        allow: true,
                        remember: true,
                        discuss: false,
                        session: "session-mac",
                        via: Via::Owner,
                    },
                )
                .await
                .err(),
                Some(CoreError::Forbidden)
            );
            tx.decide_approval(
                &bridge,
                &Decision {
                    id: &apr_id,
                    hash: &apr_hash,
                    allow: true,
                    remember: false,
                    discuss: false,
                    session: "session-mac",
                    via: Via::Owner,
                },
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();

            let (att, op, out) = h.claim_ready().await;
            let tainted_b64 = STANDARD.encode(b"leaked gui-secret-value-42");
            let reply_type = async {
                let cmd = recv_json(&mut ws).await;
                assert_eq!(cmd["callId"], type_id);
                assert_eq!(cmd["secretMaterial"]["text"], "gui-secret-value-42");
                let body = json!({
                    "text": "typed gui-secret-value-42",
                    "structured": {"ok": true},
                    "images": [{"type": "image", "mimeType": "image/png", "data": tainted_b64}],
                    "isError": false
                });
                let wire = hash(&body.to_string());
                ws.send(Wire::text(
                    json!({
                        "type": "result",
                        "callId": type_id,
                        "argumentHash": cmd["argumentHash"],
                        "resultHash": wire,
                        "result": body,
                    })
                    .to_string(),
                ))
                .await
                .unwrap();
                let _ = recv_json(&mut ws).await;
            };
            let (dispatch, ()) = tokio::join!(out(call()), reply_type);
            let typed = h
                .settle_and_lookup(&type_id, &att, &op, &dispatch.unwrap())
                .await;
            assert_eq!(typed.outcome, ToolOutcome::Succeeded);
            assert!(!typed.result.to_string().contains("gui-secret-value-42"));
            assert!(typed.media.is_empty());

            let _ = ws.close(None).await;
            h.shutdown().await;
        })
        .await;
    }
}
