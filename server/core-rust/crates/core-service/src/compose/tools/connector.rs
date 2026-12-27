use super::*;
use core_domain::domains::{
    connectors::{Answer, CHANGED},
    todos::{invalid, text},
};
use core_store::{Store, WriteTx, domains::connectors::Services as ConnectorServices};

pub(super) const ENTRIES: &[Entry] = &[
    local("connector.list", Task, Direct, list_connectors),
    local("connector.tools", Task, Direct, list_tools),
    stateful("connector.call", Task, Direct, prepare_call),
];

fn github_monitor_capability() -> Value {
    json!({
        "name": "GitHub 仓库监视与 Webhook 推送",
        "description": "主工作区和账号独立工作区都可接收 GitHub 创建 PR 等事件。通过 connector.tools 查询 GitHub 连接器的 monitor.list/create/deliveries 和 github.webhook.list/create/ping，分别管理本地监视、注册仓库回调和核对实际投递。界面也可在添加监视时选择「同时生成 Webhook」。",
    })
}

fn list_connectors<'a>(
    _: &'a Workspace,
    tx: &'a mut PgWrite,
    _: ToolContext<'a>,
) -> Pending<'a, Value> {
    Box::pin(async move {
        let connectors = tx.assistant_connectors().await?;
        Ok(json!({"connectors": connectors}))
    })
}

fn list_tools<'a>(
    _: &'a Workspace,
    tx: &'a mut PgWrite,
    c: ToolContext<'a>,
) -> Pending<'a, Value> {
    Box::pin(async move {
        let args = json!(c.operation.args);
        let id = text(&args["connectorId"], 100)?;
        let row = tx.assistant_connector(id).await?;
        let mut out = json!({
            "connectorId": row["id"],
            "connectorVersion": row["version"],
            "tools": row["tools"],
        });
        if row["provider"] == "github" {
            out["productCapabilities"] = json!([github_monitor_capability()]);
        }
        Ok(out)
    })
}

enum Plan {
    Ready(Value),
    Fail(CoreError),
    Gmail {
        args: Value,
    },
    Feishu {
        id: String,
        version: i64,
        other_group: bool,
        tool: String,
        params: Value,
    },
}

/// Validates connector version and tool membership inside the locked transaction,
/// handles pure DB GitHub monitor reads immediately, and runs Gmail/Feishu I/O
/// outside the transaction after commit without ever auto-retrying `unknown`.
fn prepare_call<'a>(
    svc: &'a Services,
    _: &'a Workspace,
    tx: &'a mut PgWrite,
    op: &'a Operation,
) -> Pending<'a, Outbound> {
    Box::pin(async move {
        let call_id = op.call_id.clone();
        let task = op.task.clone();
        let args = json!(op.args);
        let plan = match async {
            let id = text(&args["connectorId"], 100)?.to_owned();
            let tool = text(&args["tool"], 200)?.to_owned();
            let row = tx.assistant_connector(&id).await?;
            let version = row["version"].as_i64().ok_or(CoreError::Internal)?;
            if args["connectorVersion"].as_i64() != Some(version) {
                return Err(invalid(CHANGED));
            }
            let has_tool = row["tools"]
                .as_array()
                .is_some_and(|list| list.iter().any(|item| item["name"] == tool));
            if !has_tool {
                return Err(invalid("连接器未提供此工具"));
            }
            let params = args.get("parameters").cloned().unwrap_or_else(|| json!({}));
            if !params.is_object() || params.to_string().len() > 32_000 {
                return Err(invalid("连接器参数无效或过大"));
            }
            let kind = row["kind"].as_str().unwrap_or("mcp");
            let provider = row["provider"].as_str().unwrap_or("mcp");
            if provider == "gmail" {
                return Ok(Plan::Gmail { args });
            }
            if kind == "feishu" {
                let other_group = tx
                    .wecom_origin(&task)
                    .await?
                    .is_some_and(|o| o["chat_type"] == "group");
                return Ok(Plan::Feishu {
                    id,
                    version,
                    other_group,
                    tool,
                    params,
                });
            }
            if kind == "stock-finance" {
                return Err(missing("D21 stock-finance connector.call"));
            }
            if provider == "github" {
                let raw = match tool.as_str() {
                    "monitor.list" => {
                        let repo = params["repo"].as_str();
                        let bot = params["botId"].as_str();
                        let monitors = tx.assistant_connector_monitors(&id, repo, bot).await?;
                        let structured = json!({"monitors": monitors});
                        json!({"structured": structured, "text": structured.to_string(), "isError": false})
                    }
                    "monitor.deliveries" => {
                        let mid = text(&params["monitorId"], 100)?;
                        let items = tx.monitor_history(&id, mid).await?;
                        let structured = json!({"deliveries": items});
                        json!({"structured": structured, "text": structured.to_string(), "isError": false})
                    }
                    _ => return Err(missing("D17 GitHub connector.call")),
                };
                let masked = tx.vault_masks(&svc.vault).await?.mask_deep(&raw).0;
                return Ok(Plan::Ready(masked));
            }
            Err(missing("D17 MCP tools/call"))
        }
        .await
        {
            Ok(p) => p,
            Err(e) => Plan::Fail(e),
        };
        let svc = svc.clone();
        let send: Outbound = Box::new(move |call| {
            Box::pin(async move {
                call.check()?;
                let raw = match plan {
                    Plan::Ready(v) => return Ok(delivered(call_id, v)),
                    Plan::Fail(e) => return Ok(failed(call_id, e)),
                    Plan::Gmail { args } => {
                        let Some(conn_svc) = svc.connectors.upgrade() else {
                            return Ok(failed(call_id, CoreError::MissingService));
                        };
                        let c_svc = ConnectorServices {
                            port: &*conn_svc.port,
                            key: &svc.vault,
                            config: &conn_svc.config,
                        };
                        let fence = match svc.job.claim(&svc.store, &call).await {
                            Ok(f) => f,
                            Err(_) => return Ok(Dispatch::NotExecuted),
                        };
                        let mut notices = svc.store.subscribe();
                        let until = call
                            .deadline
                            .min(tokio::time::Instant::now() + Duration::from_secs(55));
                        let mut queued = false;
                        loop {
                            if call.cancel.is_cancelled() || svc.shutdown.is_cancelled() {
                                return Ok(if queued {
                                    Dispatch::Unknown
                                } else {
                                    Dispatch::NotExecuted
                                });
                            }
                            let step = async {
                                let mut tx = svc.store.write(&svc.job, &fence).await?;
                                let answer =
                                    tx.gmail_call(&c_svc, &task, &call_id, &args).await?;
                                tx.commit().await?;
                                Ok::<_, CoreError>(answer)
                            }
                            .await;
                            match step {
                                Ok(Answer::Done(v)) => break v,
                                Ok(Answer::Pending(_) | Answer::Refresh(_)) => {
                                    queued = true;
                                    if tokio::time::Instant::now() >= until {
                                        return Ok(Dispatch::Unknown);
                                    }
                                    tokio::select! {
                                        _ = tokio::time::sleep(Duration::from_millis(300)) => {}
                                        _ = call.cancel.cancelled() => return Ok(Dispatch::Unknown),
                                        _ = svc.shutdown.cancelled() => return Ok(Dispatch::Unknown),
                                        _ = notices.recv() => {}
                                    }
                                }
                                Err(CoreError::UnknownEffect) => return Ok(Dispatch::Unknown),
                                Err(CoreError::Busy | CoreError::Timeout) if !queued => {
                                    return Ok(Dispatch::NotExecuted);
                                }
                                Err(CoreError::Busy | CoreError::Timeout) => {
                                    return Ok(Dispatch::Unknown);
                                }
                                Err(e) => return Ok(failed(call_id, e)),
                            }
                        }
                    }
                    Plan::Feishu {
                        id,
                        version,
                        other_group,
                        tool,
                        params,
                    } => {
                        let Some(feishu) = svc.feishu.as_ref().and_then(std::sync::Weak::upgrade)
                        else {
                            return Ok(failed(call_id, missing("D19 feishu")));
                        };
                        let fence = match svc.job.claim(&svc.store, &call).await {
                            Ok(f) => f,
                            Err(_) => return Ok(Dispatch::NotExecuted),
                        };
                        match feishu
                            .feishu_call(
                                domains::feishu::ToolCall {
                                    store: &svc.store,
                                    context: &svc.job,
                                    fence: &fence,
                                    connector: &id,
                                    task: &task,
                                    version,
                                    other_group,
                                    operation: &tool,
                                    parameters: &params,
                                },
                                &call_id,
                                &svc.files,
                            )
                            .await
                        {
                            Ok(v) => v,
                            Err(CoreError::UnknownEffect) => return Ok(Dispatch::Unknown),
                            Err(e) => return Ok(failed(call_id, e)),
                        }
                    }
                };
                let masked = match async {
                    let mut read = svc.store.read(&svc.job).await?;
                    Ok::<_, CoreError>(read.vault_masks(&svc.vault).await?.mask_deep(&raw).0)
                }
                .await
                {
                    Ok(v) => v,
                    Err(e) => return Ok(failed(call_id, e)),
                };
                Ok(delivered(call_id, masked))
            })
        });
        Ok(send)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::{
        access::{Grant, GrantVerifier, Principal, Verification},
        domains::attachments::{Authorization, Record, References, Snapshot, Tool},
        ports::Authorize,
    };
    use core_store::postgres::{
        PgRead,
        fixture::{Database, call, isolated},
    };
    use core_wire::internal::{RouteTarget, Target};

    struct JobOnly(Uuid);
    impl GrantVerifier for JobOnly {
        async fn verify(&self, v: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(v.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::Job("workspace".into()),
                Default::default(),
                1,
                None,
            ))
        }
    }

    async fn job_ctx(wid: Uuid) -> WorkspaceContext {
        let key = Key::new(&random::<32>().unwrap()).unwrap();
        let target = RouteTarget {
            wid,
            target: Target::Workspace,
        };
        let env = envelope(
            target,
            1,
            Uuid::new_v4(),
            None,
            "LOCAL /tools".into(),
            "/tools",
        )
        .unwrap();
        let proof = key.sign(&env).unwrap();
        JobOnly(wid)
            .check(proof.signed(), "LOCAL", RouteId("/tools"), &call())
            .await
            .unwrap()
    }

    struct StubRefs;
    impl Authorization for StubRefs {
        fn recheck<'a>(&'a self, _: &'a WorkspaceContext, _: &'a Call) -> Pending<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    impl References<PgRead, PgWrite> for StubRefs {
        fn visible<'a>(&'a self, _: &'a mut PgRead, _: &'a Record, _: Option<&'a str>) -> Pending<'a, bool> { Box::pin(async { Ok(false) }) }
        fn retained<'a>(&'a self, _: &'a mut PgWrite, _: &'a Record) -> Pending<'a, bool> { Box::pin(async { Ok(true) }) }
        fn cli_bytes<'a>(&'a self, tx: &'a mut PgWrite) -> Pending<'a, i64> { Box::pin(tx.cli_bytes()) }
        fn cli_object<'a>(&'a self, tx: &'a mut PgWrite, k: &'a str) -> Pending<'a, bool> { Box::pin(tx.cli_object(k)) }
        fn tool<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Option<Tool>> { Box::pin(async { Ok(None) }) }
        fn snapshot<'a>(&'a self, _: &'a mut PgRead, _: Option<&'a str>, _: &'a str) -> Pending<'a, Option<Snapshot>> { Box::pin(async { Ok(None) }) }
    }

    #[tokio::test]
    async fn connector_list_tools_and_call_enforce_version_and_named_gaps() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = job_ctx(db.wid).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let root = [15u8; 32];
            let vault = Arc::new(VaultKey::from_root(&root, None).unwrap());
            let refs = Arc::new(StubRefs);
            let files = Arc::new(domains::attachments::Files {
                key: WorkspaceCipher::from_root(&root, None).unwrap(),
                objects: None,
                root: None,
                auth: refs.clone(),
                references: refs,
            });
            let reg = Registry::new().unwrap();
            reg.bind_services(Services {
                store: store.clone(),
                shutdown: CancellationToken::new(),
                job: job.clone(),
                files,
                connectors: std::sync::Weak::new(),
                feishu: None,
                vault: vault.clone(),
            })
            .unwrap();

            db.seed(
                &store,
                &job,
                &fence,
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                 INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status)
                     VALUES(app.current_wid(),'b1','personal','local-owner','Helper','active');
                 INSERT INTO app.personal_connectors(wid,id,name,url,transport,provider,account,kind,enabled,version,credential,tools_json,created_at)
                     VALUES(app.current_wid(),'gh1','GitHub','https://api.github.com','http','github','octo','mcp',1,2,'enc','[{\"name\":\"monitor.list\"},{\"name\":\"monitor.deliveries\"}]',1),
                           (app.current_wid(),'mcp1','Demo MCP','https://mcp.invalid','http','mcp',NULL,'mcp',1,1,NULL,'[{\"name\":\"echo\"}]',1);
                 INSERT INTO app.personal_connector_monitors(wid,id,connector_id,bot_id,name,repos_json,ci_mode,muted_repos_json,ignore_branches_json,delivery,enabled,interval_seconds,created_at)
                     VALUES(app.current_wid(),'mon1','gh1','b1','Watch','[\"org/repo\"]','mine','[]','[]','notify',1,300,1);
                 INSERT INTO app.personal_connector_deliveries(wid,monitor_id,fingerprint,kind,summary,delivered_at)
                     VALUES(app.current_wid(),'mon1','fp1','pr','PR #1',100);",
            )
            .await;

            struct NoBots;
            impl core_domain::domains::bots::AttachmentStatus<PgWrite> for NoBots {
                fn attachment_status<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, core_domain::domains::bots::AttachmentState> { Box::pin(async { Err(CoreError::MissingService) }) }
            }
            impl core_domain::domains::bots::Links<PgWrite> for NoBots {
                fn authorize<'a>(&'a self, _: &'a mut PgWrite, _: core_domain::domains::bots::Action, _: Option<&'a str>) -> Pending<'a, core_domain::domains::bots::Access> { Box::pin(async { Err(CoreError::Forbidden) }) }
                fn update<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: core_domain::domains::bots::Update<'a>) -> Pending<'a, ()> { Box::pin(async { Err(CoreError::Forbidden) }) }
                fn approval_version<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, i64> { Box::pin(async { Ok(0) }) }
                fn inspect<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, core_domain::domains::bots::Impact> { Box::pin(async { Err(CoreError::MissingService) }) }
                fn reserve_object<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, bool> { Box::pin(async { Ok(false) }) }
            }
            let ws = Workspace {
                bots: Arc::new(NoBots),
                tools: Arc::new(Registry::new().unwrap()),
                origin: "http://127.0.0.1:8799".into(),
                devices: Default::default(),
                public_core: "core".into(),
                workspace_core: "personal".into(),
                cipher: Arc::new(WorkspaceCipher::from_root(&root, None).unwrap()),
                vault,
                zone: "Asia/Shanghai".into(),
            };

            let make_op = |id: &str, action: &str, args: Value| Operation {
                call_id: id.into(),
                task: "t1".into(),
                action: action.into(),
                args: args.as_object().cloned().unwrap(),
                hash: "a".repeat(64),
                target: "gh1".into(),
                version: 1,
            };

            let mut tx = store.write(&job, &fence).await.unwrap();
            let list_op = make_op("c1", "connector.list", json!({"action": "connector.list"}));
            let listed = reg
                .local(&ws, &mut tx, ToolContext { operation: &list_op, bot: "b1".into(), conversation: "c1".into(), session: "s".into(), private: true })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(listed.result["connectors"].as_array().unwrap().len(), 2);

            let tools_op = make_op("c2", "connector.tools", json!({"action": "connector.tools", "connectorId": "gh1"}));
            let tools = reg
                .local(&ws, &mut tx, ToolContext { operation: &tools_op, bot: "b1".into(), conversation: "c1".into(), session: "s".into(), private: true })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(tools.result["connectorVersion"], 2);
            assert!(tools.result["productCapabilities"].is_array());

            let call_op = make_op("c3", "connector.call", json!({"action": "connector.call", "connectorId": "gh1", "connectorVersion": 2, "tool": "monitor.list", "parameters": {"repo": "org/repo"}}));
            let send = reg.outbound(&ws, &mut tx, &call_op).await.unwrap().unwrap();
            let stale_op = make_op("c4", "connector.call", json!({"action": "connector.call", "connectorId": "gh1", "connectorVersion": 1, "tool": "monitor.list"}));
            let send_stale = reg.outbound(&ws, &mut tx, &stale_op).await.unwrap().unwrap();
            let mcp_op = make_op("c5", "connector.call", json!({"action": "connector.call", "connectorId": "mcp1", "connectorVersion": 1, "tool": "echo"}));
            let send_mcp = reg.outbound(&ws, &mut tx, &mcp_op).await.unwrap().unwrap();
            tx.commit().await.unwrap();

            let Dispatch::Delivered(ok) = send(call()).await.unwrap() else { panic!("expected delivered") };
            assert_eq!(ok.outcome, ToolOutcome::Succeeded);
            assert_eq!(ok.result["structured"]["monitors"][0]["id"], "mon1");

            let Dispatch::Delivered(stale) = send_stale(call()).await.unwrap() else { panic!("expected failed") };
            assert_eq!(stale.outcome, ToolOutcome::Failed);

            let Dispatch::Delivered(mcp) = send_mcp(call()).await.unwrap() else { panic!("expected named error") };
            assert_eq!(mcp.outcome, ToolOutcome::Failed);
            assert_eq!(mcp.result["code"], "domain_unavailable");
        })
        .await;
    }
}
