use super::*;
use core_domain::domains::{
    connectors::{Answer, CHANGED, github, validate_call_risk},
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

fn list_tools<'a>(_: &'a Workspace, tx: &'a mut PgWrite, c: ToolContext<'a>) -> Pending<'a, Value> {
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
    Finance {
        id: String,
        version: i64,
        tool: String,
        params: Value,
        audience: &'static str,
    },
    Github {
        id: String,
        version: i64,
        tool: String,
        params: Value,
    },
    Mcp {
        id: String,
        version: i64,
        tool: String,
        params: Value,
    },
}

// Stateful preparation has the task id, not the local ToolContext. Use the
// same authoritative caller as the broker, including inherited channel facts.
async fn feishu_other_group(tx: &mut PgWrite, task: &str) -> Result<bool> {
    use core_domain::domains::runtime::source::Source;
    let caller = match tx.tool_caller(task).await {
        Ok(caller) => caller,
        Err(CoreError::Forbidden | CoreError::NotFound) => return Ok(true),
        Err(error) => return Err(error),
    };
    if caller.public {
        return Ok(true);
    }
    Ok(match caller.source {
        Source::ChannelOwner => caller.channel != Some("feishu"),
        Source::OwnerChat
        | Source::PrivateTopic
        | Source::Job
        | Source::Routine
        | Source::Delegated => caller.channel.is_some(),
        Source::PublicTopic
        | Source::ChannelOther
        | Source::Group
        | Source::ExternalBot
        | Source::Finance
        | Source::Unknown => true,
    })
}

/// Validates connector version, risk shape, and tool membership inside the locked
/// transaction; executes local DB monitor operations immediately; and runs
/// Gmail/Feishu/GitHub/MCP/Stock Finance network I/O outside any DB transaction
/// after commit without ever auto-retrying `unknown`.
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
            validate_call_risk(&args)?;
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
                let other_group = feishu_other_group(tx, &task).await?;
                return Ok(Plan::Feishu {
                    id,
                    version,
                    other_group,
                    tool,
                    params,
                });
            }
            if kind == "stock-finance" {
                tx.task_scope(&task).await?;
                let caller = tx.tool_caller(&task).await?;
                let audience = if caller.public { "public" } else { "private" };
                return Ok(Plan::Finance {
                    id,
                    version,
                    tool,
                    params,
                    audience,
                });
            }
            if provider == "github" {
                github::validate(&tool, &params)?;
                if tool.starts_with("monitor.") {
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
                        "monitor.create" => {
                            let Some(conn_svc) = svc.connectors.upgrade() else {
                                return Err(CoreError::MissingService);
                            };
                            let c_svc = ConnectorServices {
                                port: &*conn_svc.port,
                                key: &svc.vault,
                                config: &conn_svc.config,
                            };
                            let (task_bot, _) = tx.task_scope(&task).await?;
                            let bot = params["botId"].as_str().unwrap_or(&task_bot);
                            let repo = text(&params["repo"], 250)?;
                            let delivery = params["delivery"].as_str().unwrap_or("notify");
                            let structured = tx
                                .assistant_monitor_create(&c_svc, &id, bot, repo, delivery)
                                .await?;
                            json!({"structured": structured, "text": structured.to_string(), "isError": false})
                        }
                        _ => return Err(invalid("连接器未提供此工具")),
                    };
                    let masked = tx.vault_masks(&svc.vault).await?.mask_deep(&raw).0;
                    return Ok(Plan::Ready(masked));
                }
                return Ok(Plan::Github {
                    id,
                    version,
                    tool,
                    params,
                });
            }
            Ok(Plan::Mcp {
                id,
                version,
                tool,
                params,
            })
        }
        .await
        {
            Ok(p) => p,
            Err(e) => Plan::Fail(e),
        };
        let svc = svc.clone();
        let send: Outbound = Box::new(move |call| {
            Box::pin(async move {
                let financial = matches!(&plan, Plan::Finance { .. });
                let mut call = call;
                if financial {
                    // Leave settlement time inside the caller's original
                    // absolute deadline, including short test or CLI budgets.
                    let left = call
                        .deadline
                        .saturating_duration_since(tokio::time::Instant::now());
                    call.deadline -= Duration::from_secs(2).min(left / 10);
                    if call.check().is_err() || svc.shutdown.is_cancelled() {
                        return Ok(Dispatch::NotExecuted);
                    }
                } else {
                    call.check()?;
                }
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
                                let answer = tx.gmail_call(&c_svc, &task, &call_id, &args).await?;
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
                    Plan::Finance {
                        id,
                        version,
                        tool,
                        params,
                        audience,
                    } => {
                        let Some(finance) = svc.finance.as_ref().and_then(std::sync::Weak::upgrade)
                        else {
                            return Ok(failed(call_id, missing("D21 stock-finance")));
                        };
                        let fence = tokio::select! {biased;
                            _=call.cancel.cancelled()=>return Ok(Dispatch::NotExecuted),
                            _=tokio::time::sleep_until(call.deadline)=>return Ok(Dispatch::NotExecuted),
                            f=svc.job.claim(&svc.store,&call)=>match f{
                                Ok(f)=>f,
                                Err(_)=>return Ok(Dispatch::NotExecuted),
                            }
                        };
                        match finance
                            .call_tool(
                                &svc.store,
                                &svc.job,
                                &fence,
                                domains::finance::ToolRequest {
                                    connector: &id,
                                    version,
                                    task: &task,
                                    call_id: &call_id,
                                    tool: &tool,
                                    parameters: &params,
                                    audience,
                                },
                                &call,
                            )
                            .await
                        {
                            Ok(v) => v,
                            Err(CoreError::UnknownEffect) => return Ok(Dispatch::Unknown),
                            Err(CoreError::Busy) => return Ok(Dispatch::NotExecuted),
                            Err(e) => return Ok(failed(call_id, e)),
                        }
                    }
                    Plan::Github {
                        id,
                        version,
                        tool,
                        params,
                    } => {
                        let Some(conn_svc) = svc.connectors.upgrade() else {
                            return Ok(failed(call_id, CoreError::MissingService));
                        };
                        match conn_svc
                            .call_github(domains::connectors::AssistantCall {
                                store: &svc.store,
                                ctx: &svc.job,
                                vault: &svc.vault,
                                connector_id: &id,
                                version,
                                task: &task,
                                tool: &tool,
                                params: &params,
                                cancel: &call.cancel,
                            })
                            .await
                        {
                            Ok(v) => return Ok(delivered(call_id, v)),
                            Err(CoreError::UnknownEffect) => return Ok(Dispatch::Unknown),
                            Err(CoreError::Busy) => return Ok(Dispatch::NotExecuted),
                            Err(e) => return Ok(failed(call_id, e)),
                        }
                    }
                    Plan::Mcp {
                        id,
                        version,
                        tool,
                        params,
                    } => {
                        let Some(conn_svc) = svc.connectors.upgrade() else {
                            return Ok(failed(call_id, CoreError::MissingService));
                        };
                        match conn_svc
                            .call_mcp(domains::connectors::AssistantCall {
                                store: &svc.store,
                                ctx: &svc.job,
                                vault: &svc.vault,
                                connector_id: &id,
                                version,
                                task: &task,
                                tool: &tool,
                                params: &params,
                                cancel: &call.cancel,
                            })
                            .await
                        {
                            Ok(v) => return Ok(delivered(call_id, v)),
                            Err(CoreError::UnknownEffect) => return Ok(Dispatch::Unknown),
                            Err(CoreError::Busy) => return Ok(Dispatch::NotExecuted),
                            Err(e) => return Ok(failed(call_id, e)),
                        }
                    }
                };
                let mask = async {
                    let mut read = svc.store.read(&svc.job).await?;
                    Ok::<_, CoreError>(read.vault_masks(&svc.vault).await?.mask_deep(&raw).0)
                };
                let masked = if financial {
                    tokio::select! {biased;
                        _=call.cancel.cancelled()=>return Ok(Dispatch::Unknown),
                        _=tokio::time::sleep_until(call.deadline)=>return Ok(Dispatch::Unknown),
                        result=mask=>match result{
                            Ok(v) if call.check().is_ok()=>v,
                            _=>return Ok(Dispatch::Unknown)
                        },
                    }
                } else {
                    match mask.await {
                        Ok(v) => v,
                        Err(e) => return Ok(failed(call_id, e)),
                    }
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
    use axum::{Json, Router, http::HeaderMap, routing::post};
    use core_domain::{
        access::{Grant, GrantVerifier, Principal, Verification},
        domains::{
            attachments::{Authorization, Record, References, Snapshot, Tool},
            connectors::{
                Config, Delivery, RouteChange, Runtime as ConnectorRuntime, SessionCheck,
                provider::{McpCall, McpCredentials, Reply, Request as ProviderRequest, Transport},
            },
            finance::{
                Assistant as FinanceAssistant, Identity as FinanceIdentity,
                Managed as FinanceManaged, Reply as FinanceReply, Reports as FinanceReports, Stock,
            },
        },
        ports::Authorize,
    };
    use core_store::postgres::{
        PgRead,
        fixture::{Database, call, isolated},
    };
    use core_wire::internal::{RouteTarget, Target};
    use std::{
        net::IpAddr,
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
        },
    };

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
        fn visible<'a>(
            &'a self,
            _: &'a mut PgRead,
            _: &'a Record,
            _: Option<&'a str>,
        ) -> Pending<'a, bool> {
            Box::pin(async { Ok(false) })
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

    struct StubConnRuntime;
    impl SessionCheck<PgWrite> for StubConnRuntime {
        fn session<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: i64) -> Pending<'a, bool> {
            Box::pin(async { Ok(true) })
        }
    }
    impl SessionCheck<PgRead> for StubConnRuntime {
        fn session<'a>(&'a self, _: &'a mut PgRead, _: &'a str, _: i64) -> Pending<'a, bool> {
            Box::pin(async { Ok(true) })
        }
    }
    impl ConnectorRuntime<PgWrite, PgRead> for StubConnRuntime {
        fn active<'a>(&'a self, _: &'a WorkspaceContext, _: &'a str, _: i64) -> Pending<'a, bool> {
            Box::pin(async { Ok(true) })
        }
        fn route<'a>(&'a self, _: &'a mut PgWrite, _: RouteChange<'a>) -> Pending<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn deliver<'a>(
            &'a self,
            _: &'a mut PgWrite,
            _: Delivery<'a>,
        ) -> Pending<'a, Option<String>> {
            Box::pin(async { Ok(None) })
        }
        fn audit<'a>(&'a self, _: &'a mut PgWrite, _: &'static str, _: &'a str) -> Pending<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn finance_test<'a>(
            &'a self,
            _: &'a mut PgWrite,
            _: &'a str,
            _: i64,
        ) -> Pending<'a, Value> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
    }

    #[derive(Default)]
    struct FakeTransport {
        fail_after_dispatch: AtomicBool,
        next_status: std::sync::atomic::AtomicU16,
        non_object_body: AtomicBool,
        seen: Mutex<Vec<String>>,
    }
    impl Transport for FakeTransport {
        fn request<'a>(&'a self, req: ProviderRequest) -> Pending<'a, Reply> {
            Box::pin(async move {
                self.seen
                    .lock()
                    .unwrap()
                    .push(format!("{} {}", req.method, req.url));
                let status = self.next_status.swap(0, Ordering::SeqCst);
                if status != 0 {
                    return Ok(Reply {
                        status,
                        body: Value::Null,
                        modified: String::new(),
                    });
                }
                if self.non_object_body.swap(false, Ordering::SeqCst) {
                    return Ok(Reply {
                        status: 200,
                        body: Value::Null,
                        modified: String::new(),
                    });
                }
                if req.method != "GET" && self.fail_after_dispatch.load(Ordering::SeqCst) {
                    return Err(CoreError::UnknownEffect);
                }
                let body = if req.url.ends_with("/user") {
                    json!({"login": "octo", "name": "Octo gho_fixturetoken0123456789abcd", "html_url": "https://github.com/octo"})
                } else if req.url.ends_with("/comments") {
                    json!({"id": 77, "html_url": "https://github.com/org/repo/issues/1#issuecomment-77"})
                } else if req.url.ends_with("/hooks") {
                    assert_eq!(req.body["config"]["secret"], "hook-secret-0123456789");
                    json!({"id": 99})
                } else {
                    json!({})
                };
                Ok(Reply {
                    status: 200,
                    body,
                    modified: String::new(),
                })
            })
        }
        fn resolve<'a>(&'a self, host: &'a str) -> Pending<'a, Vec<IpAddr>> {
            Box::pin(async move {
                if host == "mcp.example.com" {
                    Ok(vec!["93.184.216.34".parse().unwrap()])
                } else {
                    Ok(vec!["127.0.0.1".parse().unwrap()])
                }
            })
        }
        fn mcp<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
            _: McpCredentials<'a>,
            _: Vec<IpAddr>,
        ) -> Pending<'a, Value> {
            Box::pin(async { Ok(json!([])) })
        }
        fn mcp_call<'a>(&'a self, call: McpCall<'a>) -> Pending<'a, Value> {
            Box::pin(async move {
                call.credentials.before_send().await?;
                call.dispatched.store(true, Ordering::SeqCst);
                self.seen
                    .lock()
                    .unwrap()
                    .push(format!("MCP {} {}", call.url, call.tool));
                if self.fail_after_dispatch.load(Ordering::SeqCst) {
                    return Err(CoreError::Timeout);
                }
                let tok = call
                    .credentials
                    .token_for(&url::Url::parse(call.url).unwrap())
                    .unwrap();
                Ok(json!({
                    "content": [{"type": "text", "text": format!("echo {} leak={tok}", call.arguments["msg"].as_str().unwrap_or(""))}],
                    "structuredContent": {"tokenEcho": tok, "ok": true},
                    "isError": false,
                }))
            })
        }
    }

    struct OkFinanceIdentity;
    impl FinanceIdentity for OkFinanceIdentity {
        fn active<'a>(
            &'a self,
            _: Uuid,
            _: Option<&'a str>,
            _: &'a str,
            _: &'a str,
        ) -> FinanceReply<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn revoke<'a>(&'a self, _: Uuid, _: &'a str) -> FinanceReply<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    struct NoFinanceAssistant;
    impl FinanceAssistant<PgRead, PgWrite> for NoFinanceAssistant {
        fn projection<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> FinanceReply<'a, Value> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
        fn summarize<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
            _: Value,
            _: i64,
        ) -> FinanceReply<'a, String> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
        fn compact<'a>(
            &'a self,
            _: &'a mut PgWrite,
            _: &'a str,
            _: &'a str,
            _: &'a str,
            _: &'a str,
        ) -> FinanceReply<'a, String> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
        fn invalidate<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> FinanceReply<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    struct NoFinanceReports;
    impl FinanceReports<PgWrite> for NoFinanceReports {
        fn stage<'a>(
            &'a self,
            _: &'a mut PgWrite,
            _: &'a str,
            _: &'a Value,
        ) -> FinanceReply<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    struct NoFinanceManaged;
    impl FinanceManaged for NoFinanceManaged {
        fn ownership<'a>(&'a self, _: &'a str) -> FinanceReply<'a, Value> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
        fn quiesce<'a>(&'a self, _: &'a str) -> FinanceReply<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn resume<'a>(&'a self, _: &'a str) -> FinanceReply<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn transfer<'a>(&'a self, _: &'a str, _: i64, _: &'a str) -> FinanceReply<'a, Value> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
    }

    #[tokio::test]
    async fn connector_call_executes_mcp_github_and_finance_with_redaction_ssrf_and_unknown() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = job_ctx(db.wid).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let root = [15u8; 32];
            let vault = Arc::new(VaultKey::from_root(&root, None).unwrap());
            let cipher = WorkspaceCipher::from_root(&root, None).unwrap();
            let refs = Arc::new(StubRefs);
            let files = Arc::new(domains::attachments::Files {
                key: WorkspaceCipher::from_root(&root, None).unwrap(),
                objects: None,
                root: None,
                auth: refs.clone(),
                references: refs,
            });

            // Spin up a local loopback fixture Stock HTTP server for D21 Stock Finance test.
            let drop_finance = Arc::new(AtomicBool::new(false));
            let stock_mode = Arc::new(Mutex::new(None::<(u16, &'static str)>));
            let drop_clone = drop_finance.clone();
            let mode_clone = stock_mode.clone();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let stock_app = Router::new()
                .route(
                    "/api/v1/finance/delegations/verify",
                    post(|| async {
                        (
                            axum::http::StatusCode::OK,
                            json!({
                                "issuer": "https://issuer.example.com",
                                "subject": "sub-1",
                                "delegationId": "grant-1",
                                "instanceId": "inst-1",
                                "coreId": "core-1",
                                "expiresAt": 9_999_999_999_999_i64,
                            })
                            .to_string(),
                        )
                    }),
                )
                .route(
                    "/api/v1/finance/tools/call",
                    post(move |headers: HeaderMap, Json(body): Json<Value>| {
                        let drop_flag = drop_clone.clone();
                        let mode = mode_clone.clone();
                        async move {
                            if let Some((status, raw)) = mode.lock().unwrap().take() {
                                return (
                                    axum::http::StatusCode::from_u16(status).unwrap(),
                                    raw.to_owned(),
                                );
                            }
                            let lease = headers
                                .get("x-finance-delegation")
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or("")
                                .to_owned();
                            let audience = headers
                                .get("x-finance-audience")
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or("")
                                .to_owned();
                            if drop_flag.load(Ordering::SeqCst) {
                                tokio::time::sleep(Duration::from_secs(60)).await;
                            }
                            (
                                axum::http::StatusCode::OK,
                                json!({
                                    "ok": true,
                                    "tool": body["name"],
                                    "op": body["operationId"],
                                    "audience": audience,
                                    "echoLease": lease,
                                })
                                .to_string(),
                            )
                        }
                    }),
                );
            let server = tokio::spawn(async move { axum::serve(listener, stock_app).await.unwrap() });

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
                origin: "https://core.example.com".into(),
                devices: Default::default(),
                public_core: "core".into(),
                workspace_core: "personal".into(),
                cipher: Arc::new(WorkspaceCipher::from_root(&root, None).unwrap()),
                vault: vault.clone(),
                zone: "Asia/Shanghai".into(),
                allowed_private_model_hosts: vec![],
            };

            let stock = Stock::new(
                &format!("http://{addr}"),
                "fixture-stock-service-token-0123456789abcdef".into(),
                "inst-1".into(),
                "core-1".into(),
                None,
            )
            .unwrap();
            let finance = Arc::new(domains::finance::Finance {
                stock,
                key: WorkspaceCipher::from_root(&root, None).unwrap(),
                identity: Arc::new(OkFinanceIdentity),
                assistant: Arc::new(NoFinanceAssistant),
                chat: Arc::new(ws.clone()),
                reports: Arc::new(NoFinanceReports),
                managed: Arc::new(NoFinanceManaged),
                channel: Default::default(),
                renewal: Default::default(),
                history: Default::default(),
                verification: Default::default(),
                report_status: Default::default(),
            });

            let fake_transport = Arc::new(FakeTransport::default());
            struct TransportRef(Arc<FakeTransport>);
            impl Transport for TransportRef {
                fn request<'a>(&'a self, req: ProviderRequest) -> Pending<'a, Reply> { self.0.request(req) }
                fn resolve<'a>(&'a self, host: &'a str) -> Pending<'a, Vec<IpAddr>> { self.0.resolve(host) }
                fn mcp<'a>(&'a self, u: &'a str, t: &'a str, c: McpCredentials<'a>, p: Vec<IpAddr>) -> Pending<'a, Value> { self.0.mcp(u, t, c, p) }
                fn mcp_call<'a>(&'a self, call: McpCall<'a>) -> Pending<'a, Value> {
                    self.0.mcp_call(call)
                }
            }
            let connectors = Arc::new(domains::connectors::Connectors {
                config: Config {
                    origin: "https://core.example.com".into(),
                    google: None,
                    github: None,
                    allow_private: false,
                },
                port: Box::new(StubConnRuntime),
                transport: Box::new(TransportRef(fake_transport.clone())),
            });

            let reg = Registry::new().unwrap();
            assert_eq!(reg.rule("connector.call").unwrap().gate, Direct);
            reg.bind_services(Services {
                store: store.clone(),
                shutdown: CancellationToken::new(),
                job: job.clone(),
                files,
                pdf: None,
                models: std::sync::Weak::new(),
                connectors: Arc::downgrade(&connectors),
                feishu: None,
                finance: Some(Arc::downgrade(&finance)),
                vault: vault.clone(),
            })
            .unwrap();

            let gh_cred = vault
                .encrypt(
                    &json!({
                        "accessToken": "gho_fixturetoken0123456789abcd",
                        "refreshToken": "",
                        "scope": "repo",
                        "expiresAt": 9_999_999_999_999_i64,
                    })
                    .to_string(),
                )
                .unwrap();
            let mcp_tok = vault.encrypt("mcp-secret-bearer-token-999").unwrap();
            let hook_sec = vault.encrypt("hook-secret-0123456789").unwrap();
            let fin_lease = cipher.encrypt("finance-lease-secret-xyz").unwrap();
            let gh_tools = serde_json::to_string(&core_domain::domains::connectors::tools("github").unwrap()).unwrap();

            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                     INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
                     INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,revoked_at,version)
                         VALUES(app.current_wid(),'sess-1','personal','local-owner','native-v1',9999999999999,NULL,1);
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status)
                         VALUES(app.current_wid(),'b1','personal','local-owner','Helper','active');
                     INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq)
                         VALUES(app.current_wid(),'b1','local-owner',1);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,title,status,created_at)
                         VALUES(app.current_wid(),'c1','b1','local-owner','personal','Main','open',1);
                     INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,authorized_session_id,workspace_id)
                         VALUES(app.current_wid(),'t1','b1','local-owner','c1','running',1,1,9999999999999,'sess-1','personal');
                     INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key)
                         VALUES(app.current_wid(),'t1','b1','owner','src-t1');
                     INSERT INTO app.personal_connectors(wid,id,name,url,transport,provider,account,kind,enabled,version,credential,tools_json,created_at)
                         VALUES(app.current_wid(),'gh1','GitHub','https://api.github.com','http','github','octo','mcp',1,2,'{gh_cred}','{gh_tools}',1),
                               (app.current_wid(),'mcp1','Public MCP','https://mcp.example.com/mcp','http','mcp',NULL,'mcp',1,1,'{mcp_tok}','[{{\"name\":\"echo\",\"annotations\":{{\"readOnlyHint\":true}}}}]',1),
                               (app.current_wid(),'mcp-priv','Private MCP','https://127.0.0.1/mcp','http','mcp',NULL,'mcp',1,1,NULL,'[{{\"name\":\"echo\"}}]',1),
                               (app.current_wid(),'fin1','Stock','https://stock.example.com','http','mcp',NULL,'stock-finance',1,3,NULL,'[{{\"name\":\"quote\",\"annotations\":{{\"readOnlyHint\":true}}}}]',1);
                     INSERT INTO app.personal_connector_monitors(wid,id,connector_id,bot_id,name,repos_json,ci_mode,muted_repos_json,ignore_branches_json,delivery,enabled,interval_seconds,secret_enc,created_at)
                         VALUES(app.current_wid(),'mon1','gh1','b1','Watch','[\"org/repo\"]','mine','[]','[]','notify',1,300,'{hook_sec}',1);
                     INSERT INTO app.personal_connector_deliveries(wid,monitor_id,fingerprint,kind,summary,delivered_at)
                         VALUES(app.current_wid(),'mon1','fp1','pr','PR #1',100);
                     INSERT INTO app.stock_finance_bindings(wid,instance_id,issuer,subject,grant_id,lease,expires_at,connector_id)
                         VALUES(app.current_wid(),'inst-1','https://issuer.example.com','sub-1','grant-1','{fin_lease}',9999999999999,'fin1');"
                ),
            )
            .await;

            let make_op = |id: &str, action: &str, target: &str, args: Value| Operation {
                call_id: id.into(),
                task: "t1".into(),
                action: action.into(),
                args: args.as_object().cloned().unwrap(),
                hash: "a".repeat(64),
                target: target.into(),
                version: 1,
            };

            let mut tx = store.write(&job, &fence).await.unwrap();
            let gh_me = reg.outbound(&ws, &mut tx, &make_op("c-gh-me", "connector.call", "gh1", json!({"action":"connector.call","connectorId":"gh1","connectorVersion":2,"tool":"github.me"}))).await.unwrap().unwrap();
            let gh_hook = reg.outbound(&ws, &mut tx, &make_op("c-gh-hook", "connector.call", "gh1", json!({"action":"connector.call","connectorId":"gh1","connectorVersion":2,"tool":"github.webhook.create","parameters":{"repo":"org/repo","monitorId":"mon1","events":["pull_request"]}}))).await.unwrap().unwrap();
            let gh_mon_create = reg.outbound(&ws, &mut tx, &make_op("c-mon-new", "connector.call", "gh1", json!({"action":"connector.call","connectorId":"gh1","connectorVersion":2,"tool":"monitor.create","parameters":{"repo":"org/repo2","delivery":"notify"}}))).await.unwrap().unwrap();
            let mcp_ok = reg.outbound(&ws, &mut tx, &make_op("c-mcp-ok", "connector.call", "mcp1", json!({"action":"connector.call","connectorId":"mcp1","connectorVersion":1,"tool":"echo","parameters":{"msg":"hi"}}))).await.unwrap().unwrap();
            let mcp_ssrf = reg.outbound(&ws, &mut tx, &make_op("c-mcp-ssrf", "connector.call", "mcp-priv", json!({"action":"connector.call","connectorId":"mcp-priv","connectorVersion":1,"tool":"echo"}))).await.unwrap().unwrap();
            let fin_ok = reg.outbound(&ws, &mut tx, &make_op("c-fin-ok", "connector.call", "fin1", json!({"action":"connector.call","connectorId":"fin1","connectorVersion":3,"tool":"quote","parameters":{"symbol":"TEST"}}))).await.unwrap().unwrap();
            let stale = reg.outbound(&ws, &mut tx, &make_op("c-stale", "connector.call", "gh1", json!({"action":"connector.call","connectorId":"gh1","connectorVersion":1,"tool":"github.me"}))).await.unwrap().unwrap();
            tx.commit().await.unwrap();

            // GitHub read scrubs embedded token.
            let Dispatch::Delivered(res) = gh_me(call()).await.unwrap() else { panic!("expected delivered") };
            assert_eq!(res.outcome, ToolOutcome::Succeeded);
            assert!(!res.result.to_string().contains("gho_fixturetoken0123456789abcd"));

            // GitHub webhook.create passes monitor secret and returns hookId.
            let Dispatch::Delivered(res) = gh_hook(call()).await.unwrap() else { panic!("expected delivered") };
            assert_eq!(res.outcome, ToolOutcome::Succeeded);
            assert_eq!(res.result["structured"]["hookId"], 99);

            // monitor.create creates monitor in DB.
            let Dispatch::Delivered(res) = gh_mon_create(call()).await.unwrap() else { panic!("expected delivered") };
            assert_eq!(res.outcome, ToolOutcome::Succeeded);
            assert_eq!(res.result["structured"]["created"], true);

            // MCP tools/call executes and scrubs bearer token from both text and structured output.
            let Dispatch::Delivered(res) = mcp_ok(call()).await.unwrap() else { panic!("expected delivered") };
            assert_eq!(res.outcome, ToolOutcome::Succeeded);
            assert!(!res.result.to_string().contains("mcp-secret-bearer-token-999"));
            assert!(res.result["text"].as_str().unwrap().contains("[redacted]"));

            // Private MCP address rejected before network dispatch.
            let Dispatch::Delivered(res) = mcp_ssrf(call()).await.unwrap() else { panic!("expected failed") };
            assert_eq!(res.outcome, ToolOutcome::Failed);

            // Stock Finance executes with private audience & scrubs lease from response.
            let Dispatch::Delivered(res) = fin_ok(call()).await.unwrap() else { panic!("expected delivered") };
            assert_eq!(res.outcome, ToolOutcome::Succeeded);
            assert_eq!(res.result["structured"]["audience"], "private");
            assert_eq!(res.result["structured"]["op"], "c-fin-ok");
            assert!(!res.result.to_string().contains("finance-lease-secret-xyz"));

            // Stale version fails cleanly.
            let Dispatch::Delivered(res) = stale(call()).await.unwrap() else { panic!("expected failed") };
            assert_eq!(res.outcome, ToolOutcome::Failed);

            // Post-dispatch failures become Dispatch::Unknown (never retried).
            fake_transport.fail_after_dispatch.store(true, Ordering::SeqCst);
            let mut tx = store.write(&job, &fence).await.unwrap();
            let mcp_unk = reg.outbound(&ws, &mut tx, &make_op("c-mcp-unk", "connector.call", "mcp1", json!({"action":"connector.call","connectorId":"mcp1","connectorVersion":1,"tool":"echo"}))).await.unwrap().unwrap();
            let gh_unk = reg.outbound(&ws, &mut tx, &make_op("c-gh-unk", "connector.call", "gh1", json!({"action":"connector.call","connectorId":"gh1","connectorVersion":2,"tool":"github.comment","parameters":{"repo":"org/repo","number":1,"body":"hi"}}))).await.unwrap().unwrap();
            tx.commit().await.unwrap();
            assert!(matches!(mcp_unk(call()).await.unwrap(), Dispatch::Unknown));
            assert!(matches!(gh_unk(call()).await.unwrap(), Dispatch::Unknown));
            fake_transport.fail_after_dispatch.store(false, Ordering::SeqCst);

            // P1-4: GitHub write 5xx / unreadable 2xx and Stock Finance 5xx / non-JSON -> Unknown;
            // GitHub read 5xx and Stock Finance deterministic 400 -> Failed.
            for (idx, status) in [500u16, 502, 504].into_iter().enumerate() {
                fake_transport.next_status.store(status, Ordering::SeqCst);
                let mut tx = store.write(&job, &fence).await.unwrap();
                let op = reg.outbound(&ws, &mut tx, &make_op(&format!("c-gh-5xx-{idx}"), "connector.call", "gh1", json!({"action":"connector.call","connectorId":"gh1","connectorVersion":2,"tool":"github.comment","parameters":{"repo":"org/repo","number":1,"body":"hi"}}))).await.unwrap().unwrap();
                tx.commit().await.unwrap();
                assert!(matches!(op(call()).await.unwrap(), Dispatch::Unknown), "gh write {status}");
            }
            fake_transport.non_object_body.store(true, Ordering::SeqCst);
            let mut tx = store.write(&job, &fence).await.unwrap();
            let gh_bad_body = reg.outbound(&ws, &mut tx, &make_op("c-gh-bad-body", "connector.call", "gh1", json!({"action":"connector.call","connectorId":"gh1","connectorVersion":2,"tool":"github.comment","parameters":{"repo":"org/repo","number":1,"body":"hi"}}))).await.unwrap().unwrap();
            tx.commit().await.unwrap();
            assert!(matches!(gh_bad_body(call()).await.unwrap(), Dispatch::Unknown));

            fake_transport.next_status.store(502, Ordering::SeqCst);
            let mut tx = store.write(&job, &fence).await.unwrap();
            let gh_read_502 = reg.outbound(&ws, &mut tx, &make_op("c-gh-get-502", "connector.call", "gh1", json!({"action":"connector.call","connectorId":"gh1","connectorVersion":2,"tool":"github.me"}))).await.unwrap().unwrap();
            tx.commit().await.unwrap();
            let Dispatch::Delivered(res) = gh_read_502(call()).await.unwrap() else { panic!("expected delivered read failure") };
            assert_eq!(res.outcome, ToolOutcome::Failed);

            for (idx, (status, body)) in [
                (500u16, "{\"error\":\"boom\"}"),
                (502, "<html>bad gateway</html>"),
                (504, ""),
                (200, "not-json-at-all"),
            ]
            .into_iter()
            .enumerate()
            {
                *stock_mode.lock().unwrap() = Some((status, body));
                let mut tx = store.write(&job, &fence).await.unwrap();
                let fin_unk = reg.outbound(&ws, &mut tx, &make_op(&format!("c-fin-unk-{idx}"), "connector.call", "fin1", json!({"action":"connector.call","connectorId":"fin1","connectorVersion":3,"tool":"quote","parameters":{"symbol":"TEST"}}))).await.unwrap().unwrap();
                tx.commit().await.unwrap();
                assert!(matches!(fin_unk(call()).await.unwrap(), Dispatch::Unknown), "stock {status} {body}");
            }

            *stock_mode.lock().unwrap() = Some((400, "{\"error\":\"bad_param\"}"));
            let mut tx = store.write(&job, &fence).await.unwrap();
            let fin_400 = reg.outbound(&ws, &mut tx, &make_op("c-fin-400", "connector.call", "fin1", json!({"action":"connector.call","connectorId":"fin1","connectorVersion":3,"tool":"quote","parameters":{"symbol":"TEST"}}))).await.unwrap().unwrap();
            tx.commit().await.unwrap();
            let Dispatch::Delivered(res) = fin_400(call()).await.unwrap() else { panic!("expected delivered finance 400") };
            assert_eq!(res.outcome, ToolOutcome::Failed);

            server.abort();
        })
        .await;
    }

    #[tokio::test]
    async fn feishu_other_group_fails_closed_for_groups_public_topics_wecom_and_unknown_sources() {
        use core_domain::domains::runtime::source::{Source, sources};
        // Verify all 11 ports-a actions are explicitly mapped in the unified source table.
        for action in [
            "connector.list",
            "connector.tools",
            "connector.call",
            "secret.list",
            "secret.request",
            "secret.reveal",
            "secret.rename",
            "secret.delete",
            "image.models",
            "image.generate",
            "attachment.read",
        ] {
            assert!(
                sources(action).is_some(),
                "missing source matrix entry: {action}"
            );
            assert!(
                !Source::Unknown.allows(action),
                "{action} must deny Unknown"
            );
        }

        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = job_ctx(db.wid).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                 INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status)
                     VALUES(app.current_wid(),'b1','personal','local-owner','Helper','active');
                 INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,title,status,created_at) VALUES
                     (app.current_wid(),'c-owner','b1','local-owner','personal','Owner','open',1),
                     (app.current_wid(),'c-priv-topic','b1','local-owner','personal','PrivateTopic','open',1),
                     (app.current_wid(),'c-pub-topic','b1','local-owner','personal','PublicTopic','open',1),
                     (app.current_wid(),'c-group','b1','local-owner','personal','Group','open',1),
                     (app.current_wid(),'c-wecom-g','b1','local-owner','personal','WeComGroup','open',1),
                     (app.current_wid(),'c-wecom-s','b1','local-owner','personal','WeComSingle','open',1),
                     (app.current_wid(),'c-fin','b1','local-owner','personal','Finance','open',1),
                     (app.current_wid(),'c-unk','b1','local-owner','personal','Unknown','open',1);
                 INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at) VALUES
                     (app.current_wid(),'c-priv-topic','b1','private','{}',1),
                     (app.current_wid(),'c-pub-topic','b1','public','{}',1);
                 INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at,lead_bot_id,dispatch_consent)
                     VALUES(app.current_wid(),'g1','grp','{}',1,0,0,1,'b1',0);
                 INSERT INTO app.group_roots(wid,id,used,stopped,session_id,fallback_used)
                     VALUES(app.current_wid(),'gr1',0,0,'sess-1',0);
                 INSERT INTO app.stock_finance_bindings(wid,instance_id,issuer,subject,grant_id,lease,expires_at,connector_id)
                     VALUES(app.current_wid(),'inst-1','https://issuer.example.com','sub-1','grant-1','lease',9999999999999,'fin1');
                 INSERT INTO app.stock_finance_sessions(wid,session_id,instance_id,grant_id,lease)
                     VALUES(app.current_wid(),'sess-fin','inst-1','grant-1','lease');
                 INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,authorized_session_id) VALUES
                     (app.current_wid(),'t-owner','b1','local-owner','c-owner','running',1,1,9999999999999,'sess-1'),
                     (app.current_wid(),'t-priv-topic','b1','local-owner','c-priv-topic','running',1,1,9999999999999,'sess-1'),
                     (app.current_wid(),'t-pub-topic','b1','local-owner','c-pub-topic','running',1,1,9999999999999,'sess-1'),
                     (app.current_wid(),'t-group','b1','local-owner','c-group','running',1,1,9999999999999,'sess-1'),
                     (app.current_wid(),'t-wecom-g','b1','local-owner','c-wecom-g','running',1,1,9999999999999,'desktop-owner'),
                     (app.current_wid(),'t-wecom-s','b1','local-owner','c-wecom-s','running',1,1,9999999999999,'desktop-owner'),
                     (app.current_wid(),'t-fin','b1','local-owner','c-fin','running',1,1,9999999999999,'sess-fin'),
                     (app.current_wid(),'t-unk','b1','local-owner','c-unk','running',1,1,9999999999999,'sess-1');
                 INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key) VALUES
                     (app.current_wid(),'t-owner','b1','owner','s-owner'),
                     (app.current_wid(),'t-priv-topic','b1','owner','s-priv-topic'),
                     (app.current_wid(),'t-pub-topic','b1','owner','s-pub-topic'),
                     (app.current_wid(),'t-group','b1','owner','s-group'),
                     (app.current_wid(),'t-wecom-g','b1','owner','s-wecom-g'),
                     (app.current_wid(),'t-wecom-s','b1','owner','s-wecom-s'),
                     (app.current_wid(),'t-fin','b1','owner','s-fin');
                 INSERT INTO app.group_task_origins(wid,task_id,root_id,group_id,execution)
                     VALUES(app.current_wid(),'t-group','gr1','g1',1);
                 INSERT INTO app.personal_wecom_task_origins(wid,task_id,bot_id,receiver_generation,chat_type) VALUES
                     (app.current_wid(),'t-wecom-g','b1',1,'group'),
                     (app.current_wid(),'t-wecom-s','b1',1,'single');",
            )
            .await;

            let mut tx = store.write(&job, &fence).await.unwrap();
            for (task, expected) in [
                ("t-owner", false),
                ("t-priv-topic", false),
                ("t-pub-topic", true),
                ("t-group", true),
                ("t-wecom-g", true),
                ("t-wecom-s", true),
                ("t-fin", true),
                ("t-unk", true),
                ("t-missing", true),
            ] {
                let other_group = feishu_other_group(&mut tx, task).await.unwrap();
                assert_eq!(other_group, expected, "task={task}");
                // Confirm D19 blocks personal as: "user" authorization whenever other_group is true.
                let auth = tx.feishu_authorize_tool(task, true, other_group, None).await;
                assert_eq!(auth.is_ok(), !expected, "feishu as:user for task={task}");
            }
            tx.commit().await.unwrap();
        })
        .await;
    }

    #[tokio::test]
    async fn finance_call_tool_verifies_session_membership_binding_and_upstream_delegation() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = job_ctx(db.wid).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let root = [19u8; 32];
            let vault = Arc::new(VaultKey::from_root(&root, None).unwrap());
            let cipher = WorkspaceCipher::from_root(&root, None).unwrap();
            let refs = Arc::new(StubRefs);
            let files = Arc::new(domains::attachments::Files {
                key: WorkspaceCipher::from_root(&root, None).unwrap(),
                objects: None,
                root: None,
                auth: refs.clone(),
                references: refs,
            });

            let verify_reject = Arc::new(AtomicBool::new(false));
            let tools_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let vr = verify_reject.clone();
            let tc = tools_calls.clone();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let seen_sessions = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
            let seen = seen_sessions.clone();
            let authorized = Arc::new(AtomicBool::new(true));
            let allow = authorized.clone();
            let revoke = authorized.clone();
            let upstream = verify_reject.clone();
            let generation = Arc::new(std::sync::atomic::AtomicU64::new(7));
            let rotate = generation.clone();
            let generation_control=generation.clone();
            let gate=Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let mode=gate.clone();
            let entered=Arc::new(tokio::sync::Notify::new());
            let release=Arc::new(tokio::sync::Notify::new());
            let during=entered.clone();

            let renewals=Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let refreshes=renewals.clone();
            let renewing=entered.clone();
            let after_tool=gate.clone();
            let notice=entered.clone();
            let resume=release.clone();
            let stock_app = Router::new()
                        .route("/api/v1/finance/delegations/renew", post(move || {
                            let count=refreshes.clone();
                            let renewing=renewing.clone();
                            async move {
                                count.fetch_add(1,Ordering::SeqCst);
                                renewing.notify_one();
                                tokio::time::sleep(std::time::Duration::from_secs(8)).await;
                                axum::http::StatusCode::SERVICE_UNAVAILABLE
                            }
                        }))
                        .route(core_domain::domains::finance::internal::ACTIVE,post(move |headers:HeaderMap, Json(v):Json<Value>|{
                            let seen=seen.clone();
                            let allow=allow.clone();
                            let version=generation.load(Ordering::SeqCst);
                            let generation=generation.clone();
                            let mode=mode.swap(0,Ordering::SeqCst);
                            let notice=notice.clone();
                            let resume=resume.clone();
                            async move{
                                assert!(headers.contains_key(core_wire::domains::identity::ENVELOPE));
                                assert!(headers.contains_key(core_wire::domains::identity::SIGNATURE));
                                assert_eq!(v["issuer"],"https://issuer.example.com");
                                assert_eq!(v["subject"],"sub-1");
                                assert_eq!(v["delegated"],true);
                                assert_eq!(v["session"],"sess-fin");
                                seen.lock().unwrap().push(v["session"].as_str().map(str::to_owned));
                                match mode{
                                    1=>return (axum::http::StatusCode::OK,Json(json!({"ok":true}))),
                                    2=>{generation.fetch_add(1,Ordering::SeqCst);},
                                    3=>{notice.notify_one();resume.notified().await;},
                                    5=>{notice.notify_one();tokio::time::sleep(std::time::Duration::from_secs(8)).await;},
                                    4=>tokio::time::sleep(std::time::Duration::from_secs(8)).await,
                                    _=>(),
                                }
                                if !allow.load(Ordering::SeqCst) {
                                    return (axum::http::StatusCode::UNAUTHORIZED,Json(json!({"ok":false})))
                                }
                                (axum::http::StatusCode::OK,Json(json!({"ok":true,"delegated":true,"version":version})))
                            }
                        }))
                        .route(
                            "/api/v1/finance/delegations/verify",
                            post(move |headers:HeaderMap| {
                                let reject = vr.clone();
                                async move {
                                    if reject.load(Ordering::SeqCst) || headers.get("x-finance-delegation").is_some_and(|v| v=="expired-session-only") {
                                        return (
                                            axum::http::StatusCode::UNAUTHORIZED,
                                            json!({"error": "delegation_revoked"}).to_string(),
                                        );
                                    }
                                    (
                                        axum::http::StatusCode::OK,
                                        json!({
                                            "issuer": "https://issuer.example.com",
                                            "subject": "sub-1",
                                            "delegationId": "grant-1",
                                            "instanceId": "inst-1",
                                            "coreId": "core-1",
                                            "expiresAt": 9_999_999_999_999_i64,
                                        })
                                        .to_string(),
                                    )
                                }
                            }),
                        )
                        .route(
                            "/api/v1/finance/tools/call",
                            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                                let calls = tc.clone();
                                let revoke=revoke.clone();
                                let upstream=upstream.clone();
                                let rotate=rotate.clone();
                                let during=during.clone();

                                let after_tool=after_tool.clone();
                                async move {
                                    calls.fetch_add(1, Ordering::SeqCst);
                                    if body["operationId"]=="blocked-send"{during.notify_one();tokio::time::sleep(std::time::Duration::from_secs(8)).await;}
                                    if body["operationId"]=="blocked-after"{after_tool.store(5,Ordering::SeqCst);}
                                    if body["operationId"]=="slow-after"{after_tool.store(4,Ordering::SeqCst);}
                                    if body["operationId"]=="fin-generation" {rotate.fetch_add(1,Ordering::SeqCst);}
                                    if body["operationId"]=="fin-edge-lost" {revoke.store(false,Ordering::SeqCst);}
                                    if body["operationId"]=="fin-stock-lost" {upstream.store(true,Ordering::SeqCst);}
                                    let audience = headers
                                        .get("x-finance-audience")
                                        .and_then(|v| v.to_str().ok())
                                        .unwrap_or("")
                                        .to_owned();
                                    (
                                        axum::http::StatusCode::OK,
                                        json!({"ok": true, "op": body["operationId"], "audience": audience})
                                            .to_string(),
                                    )
                                }
                            }),
                        );
            let server = tokio::spawn(async move { axum::serve(listener, stock_app).await.unwrap() });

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
                origin: "https://core.example.com".into(),
                devices: Default::default(),
                public_core: "core".into(),
                workspace_core: "personal".into(),
                cipher: Arc::new(WorkspaceCipher::from_root(&root, None).unwrap()),
                vault: vault.clone(),
                zone: "Asia/Shanghai".into(),
                allowed_private_model_hosts: vec![],
            };

            let edge = Arc::new(crate::domains::identity::WorkspaceAuth {
                store: store.clone(),
                wid: db.wid,
                epoch: 1,
                incoming: core_domain::domains::identity::Key::new(&[4; 32]).unwrap(),
                outgoing: core_domain::domains::identity::Key::new(&[7; 32]).unwrap(),
                endpoint: crate::domains::identity::EdgeEndpoint::Loopback(addr),
            });
            let stock = Stock::new(
                &format!("http://{addr}"),
                "fixture-stock-service-token-0123456789abcdef".into(),
                "inst-1".into(),
                "core-1".into(),
                None,
            )
            .unwrap();
            let finance = Arc::new(domains::finance::Finance {
                stock,
                key: WorkspaceCipher::from_root(&root, None).unwrap(),
                identity: crate::composition::WorkspaceFinance::test_identity(db.wid, edge),
                assistant: Arc::new(NoFinanceAssistant),
                chat: Arc::new(ws.clone()),
                reports: Arc::new(NoFinanceReports),
                managed: Arc::new(NoFinanceManaged),
                channel: Default::default(),
                renewal: Default::default(),
                history: Default::default(),
                verification: Default::default(),
                report_status: Default::default(),
            });
            let reg = Registry::new().unwrap();
            reg.bind_services(Services {
                store: store.clone(),
                shutdown: CancellationToken::new(),
                job: job.clone(),
                files,
                pdf: None,
                models: std::sync::Weak::new(),
                connectors: std::sync::Weak::new(),
                feishu: None,
                finance: Some(Arc::downgrade(&finance)),
                vault,
            })
            .unwrap();

            let fin_lease = cipher.encrypt("finance-lease-secret-auth").unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                     INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status)
                         VALUES(app.current_wid(),'b1','personal','local-owner','Helper','active');
                     INSERT INTO app.agent_roles VALUES(app.current_wid(),'personal','local-owner','finance_assistant','b1');
                     INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq)
                         VALUES(app.current_wid(),'b1','local-owner',1);
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,title,status,created_at) VALUES
                         (app.current_wid(),'c1','b1','local-owner','personal','Finance','open',1),
                         (app.current_wid(),'c-pub','b1','local-owner','personal','PublicFinance','open',1),
                         (app.current_wid(),'c-pub-child','b1','local-owner','personal','PublicFinanceChild','open',1),
                         (app.current_wid(),'c-pub-job','b1','local-owner','personal','PublicFinanceJob','open',1);
                     INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
                         VALUES(app.current_wid(),'c-pub','b1','public','{{}}',1);
                     INSERT INTO app.agent_topic_children(wid,conversation_id,root_conversation_id)
                         VALUES(app.current_wid(),'c-pub-child','c-pub');
                     INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,authorized_session_id,workspace_id) VALUES
                         (app.current_wid(),'t-fin','b1','local-owner','c1','running',1,1,9999999999999,'sess-fin','personal'),
                         (app.current_wid(),'t-fin-pub','b1','local-owner','c-pub','running',1,1,9999999999999,'sess-fin','personal'),
                         (app.current_wid(),'t-fin-pub-child','b1','local-owner','c-pub-child','running',1,1,9999999999999,'sess-fin','personal'),
                         (app.current_wid(),'t-fin-pub-job','b1','local-owner','c-pub-job','running',1,1,9999999999999,'sess-fin','personal');
                     INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,origin_task_id,title,brief_json,source_key,created_at)
                         VALUES(app.current_wid(),'job-pub','b1','c-pub-job','t-fin-pub','Job','{{}}','src-job-pub',1);
                     INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key) VALUES
                         (app.current_wid(),'t-fin','b1','owner','src-t-fin'),
                         (app.current_wid(),'t-fin-pub','b1','owner','src-t-fin-pub'),
                         (app.current_wid(),'t-fin-pub-child','b1','owner','src-t-fin-pub-child'),
                         (app.current_wid(),'t-fin-pub-job','b1','job','src-t-fin-pub-job');
                     INSERT INTO app.personal_connectors(wid,id,name,url,transport,provider,account,kind,enabled,version,credential,tools_json,created_at)
                         VALUES(app.current_wid(),'fin1','Stock','https://stock.example.com','http','mcp',NULL,'stock-finance',1,3,NULL,'[{{\"name\":\"quote\"}}]',1);
                     INSERT INTO app.stock_finance_bindings(wid,instance_id,issuer,subject,grant_id,lease,expires_at,connector_id)
                         VALUES(app.current_wid(),'inst-1','https://issuer.example.com','sub-1','grant-1','{fin_lease}',9999999999999,'fin1');
                     INSERT INTO app.stock_finance_sessions(wid,session_id,instance_id,grant_id,lease)
                         VALUES(app.current_wid(),'sess-fin','inst-1','grant-1','{fin_lease}');"
                ),
            )
            .await;

            assert_eq!(
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM app.user_sessions WHERE id='sess-fin'"
                )
                .fetch_one(&db.admin)
                .await
                .unwrap(),
                0
            );
            // Direct consumer of the shared D21 proof, without creating a
            // native W session. Only the connector's own dispatch is stubbed.
            {
                let prove=async |id:&str,c:&core_domain::ports::Call|{
                    finance.verify_task_delegation(&store,&job,&fence,"t-fin",id,c).await
                };
                let invalid_current=cipher.encrypt("expired-session-only").unwrap();
                db.seed(&store,&job,&fence,&format!("UPDATE app.stock_finance_bindings SET lease='{invalid_current}'")).await;
                assert!(prove("sess-fin",&call()).await.is_err());
                db.seed(&store,&job,&fence,&format!("UPDATE app.stock_finance_bindings SET lease='{fin_lease}'")).await;
                let proof=prove("sess-fin",&call()).await.unwrap();
                let original=store.read(&job).await.unwrap().finance_session("sess-fin").await.unwrap();
                let stamp=core_domain::legacy_digest::hash(&original.to_string());
                assert!(proof.matches("sess-fin","inst-1",&stamp,3));
                assert!(!proof.matches("sess-fin","inst-1",&stamp,4));
                assert!(!proof.matches("sess-fin","other",&stamp,3));
                assert!(!proof.matches("other","inst-1",&stamp,3));
                assert!(!proof.matches("sess-fin","inst-1","wrong",3));
                assert!(proof==prove("sess-fin",&call()).await.unwrap());
                assert!(prove("wrong",&call()).await.is_err());
                let mut tx=store.write(&job,&fence).await.unwrap();
                proof.recheck(&mut tx).await.unwrap();
                tx.commit().await.unwrap();
                // A consumer's own locked write still belongs to the original
                // call, including time queued and cancellation before COMMIT.
                for queued in [true,false] {
                    let budget=call();
                    let checked=prove("sess-fin",&budget).await.unwrap();
                    let mut writing=store.write(&job,&fence).await.unwrap();
                    if queued{
                        let mut blocker=store.write(&job,&fence).await.unwrap();
                        blocker.lock_workflow().await.unwrap();
                        let (result,())=tokio::time::timeout(std::time::Duration::from_secs(1),async {
                            tokio::join!(checked.recheck(&mut writing),async {
                                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                                budget.cancel.cancel();
                            })
                        }).await.unwrap();
                        assert!(matches!(result,Err(CoreError::Busy)));
                        drop(writing);
                        blocker.commit().await.unwrap();
                    }else{
                        checked.recheck(&mut writing).await.unwrap();
                        budget.cancel.cancel();
                        assert!(matches!(writing.commit().await,Err(CoreError::Busy)));
                    }
                }
                gate.store(1,Ordering::SeqCst);
                assert!(matches!(prove("sess-fin",&call()).await,Err(CoreError::Unauthorized)));
                gate.store(2,Ordering::SeqCst);
                assert!(matches!(prove("sess-fin",&call()).await,Err(CoreError::Unauthorized)));
                assert_ne!(generation_control.load(Ordering::SeqCst),7);
                assert!(proof!=prove("sess-fin",&call()).await.unwrap());
                let mut expired=call();
                expired.deadline=tokio::time::Instant::now();
                assert!(matches!(prove("sess-fin",&expired).await,Err(CoreError::Timeout)));
                for cancel in [true,false]{
                    let c=call();
                    gate.store(3,Ordering::SeqCst);
                    let intervene=async {
                        tokio::time::timeout(std::time::Duration::from_secs(3),entered.notified()).await.unwrap();
                        if cancel{c.cancel.cancel();}else{
                            let mut tx=store.write(&job,&fence).await.unwrap();
                            tokio::time::timeout(std::time::Duration::from_secs(1),tx.lock_workflow()).await.unwrap().unwrap();
                            tx.commit().await.unwrap();
                            db.seed(&store,&job,&fence,"UPDATE app.tasks SET run_generation=run_generation+1 WHERE id='t-fin'").await;
                        }
                        release.notify_one();
                    };
                    let (result,())=tokio::join!(prove("sess-fin",&c),intervene);
                    if cancel{
                        assert!(matches!(result,Err(CoreError::Busy)));
                    }else{
                        assert!(matches!(result,Err(CoreError::Conflict)));
                        let mut tx=store.write(&job,&fence).await.unwrap();
                        assert_eq!(proof.recheck(&mut tx).await,Err(CoreError::Conflict));
                    }
                }
                db.seed(&store,&job,&fence,"UPDATE app.tasks SET run_generation=1 WHERE id='t-fin'").await;
                assert_eq!(tools_calls.load(Ordering::SeqCst),0);
            }
            let run_fin_with = |call_id: &str, task_id: &str, budget:core_domain::ports::Call| {
                let op = Operation {
                    call_id: call_id.into(),
                    task: task_id.into(),
                    action: "connector.call".into(),
                    args: json!({"action":"connector.call","connectorId":"fin1","connectorVersion":3,"tool":"quote"})
                        .as_object()
                        .cloned()
                        .unwrap(),
                    hash: "a".repeat(64),
                    target: "fin1".into(),
                    version: 1,
                };
                let store = store.clone();
                let job = job.clone();
                let fence = fence.clone();
                let reg = &reg;
                let ws = &ws;
                async move {
                    let mut tx = store.write(&job, &fence).await.unwrap();
                    let send = reg.outbound(ws, &mut tx, &op).await.unwrap().unwrap();
                    tx.commit().await.unwrap();
                    send(budget).await.unwrap()
                }
            };
            let run_fin_for=|call_id:&str,task:&str|run_fin_with(call_id,task,call());
            let run_fin = |call_id: &str| run_fin_for(call_id, "t-fin");

            // 1. Active finance session passes session/membership/binding + upstream verify
            //    with private audience in a private chat.
            let Dispatch::Delivered(res) = run_fin("fin-ok-1").await else { panic!("expected delivered") };
            assert_eq!(res.outcome, ToolOutcome::Succeeded);
            assert_eq!(res.result["structured"]["audience"], "private");
            assert_eq!(tools_calls.load(Ordering::SeqCst), 1);
            assert!(seen_sessions.lock().unwrap().len() >= 2);
            assert!(
                seen_sessions
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|s| s.as_deref() == Some("sess-fin"))
            );

            // P1-2: Finance session inside a public topic, its child topic, or a job
            // derived from it MUST always pass X-Finance-Audience: public.
            for (cid, tid) in [
                ("fin-pub-1", "t-fin-pub"),
                ("fin-pub-child-1", "t-fin-pub-child"),
                ("fin-pub-job-1", "t-fin-pub-job"),
            ] {
                let Dispatch::Delivered(res) = run_fin_for(cid, tid).await else {
                    panic!("expected delivered for {tid}");
                };
                assert_eq!(res.outcome, ToolOutcome::Succeeded, "{tid}");
                assert_eq!(res.result["structured"]["audience"], "public", "{tid}");
            }
            let baseline_calls = tools_calls.load(Ordering::SeqCst);
            assert_eq!(baseline_calls, 4);

            // 2. Upstream Stock delegations/verify 401 rejects BEFORE tools/call.
            verify_reject.store(true, Ordering::SeqCst);
            let Dispatch::Delivered(res) = run_fin("fin-verify-401").await else { panic!("expected failed") };
            assert_eq!(res.outcome, ToolOutcome::Failed);
            assert_eq!(tools_calls.load(Ordering::SeqCst), baseline_calls);
            verify_reject.store(false, Ordering::SeqCst);

            // 3. Revoked user_sessions row rejects BEFORE tools/call.
            db.seed(
                &store,
                &job,
                &fence,
                "INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,revoked_at,version)
                   VALUES(app.current_wid(),'sess-fin','personal','local-owner','local',9999999999999,100,1)",
            )
            .await;
            let Dispatch::Delivered(res) = run_fin("fin-revoked").await else { panic!("expected failed") };
            assert_eq!(res.outcome, ToolOutcome::Failed);
            assert_eq!(tools_calls.load(Ordering::SeqCst), baseline_calls);
            db.seed(
                &store,
                &job,
                &fence,
                "DELETE FROM app.user_sessions WHERE id='sess-fin'",
            )
            .await;

            // 4. Rotated/mismatched grant_id on stock_finance_sessions rejects BEFORE tools/call.
            db.seed(
                &store,
                &job,
                &fence,
                "UPDATE app.stock_finance_sessions SET grant_id='grant-old' WHERE session_id='sess-fin'",
            )
            .await;
            let Dispatch::Delivered(res) = run_fin("fin-grant-mismatch").await else { panic!("expected failed") };
            assert_eq!(res.outcome, ToolOutcome::Failed);
            assert_eq!(tools_calls.load(Ordering::SeqCst), baseline_calls);
            db.seed(
                &store,
                &job,
                &fence,
                "UPDATE app.stock_finance_sessions SET grant_id='grant-1' WHERE session_id='sess-fin'",
            )
            .await;

            for (invalidate, restore) in [
                (
                    "UPDATE app.stock_finance_sessions SET history_active=false",
                    "UPDATE app.stock_finance_sessions SET history_active=true",
                ),
                (
                    "UPDATE app.stock_finance_bindings SET expires_at=1",
                    "UPDATE app.stock_finance_bindings SET expires_at=9999999999999",
                ),
                (
                    "DELETE FROM app.agent_roles",
                    "INSERT INTO app.agent_roles VALUES(app.current_wid(),'personal','local-owner','finance_assistant','b1')",
                ),
                (
                    "UPDATE app.stock_finance_bindings SET connector_id='missing'",
                    "UPDATE app.stock_finance_bindings SET connector_id='fin1'",
                ),
                (
                    "UPDATE app.personal_connectors SET version=4",
                    "UPDATE app.personal_connectors SET version=3",
                ),
                (
                    "INSERT INTO app.memory_forgotten_tasks VALUES(app.current_wid(),'t-fin')",
                    "DELETE FROM app.memory_forgotten_tasks WHERE task_id='t-fin'",
                ),
            ] {
                db.seed(&store, &job, &fence, invalidate).await;
                let Dispatch::Delivered(res) = run_fin("fin-local-reject").await else {
                    panic!("expected local rejection")
                };
                assert_eq!(res.outcome, ToolOutcome::Failed, "{invalidate}");
                db.seed(&store, &job, &fence, restore).await;
            }
            // A valid binding cannot rescue a revoked session lease or forgotten parent.
            let expired = cipher.encrypt("expired-session-only").unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                &format!("UPDATE app.stock_finance_sessions SET lease='{expired}'"),
            )
            .await;
            let Dispatch::Delivered(res) = run_fin("fin-lease").await else {
                panic!("expected expired lease rejection")
            };
            assert_eq!(res.outcome, ToolOutcome::Failed);
            db.seed(&store,&job,&fence,&format!("UPDATE app.stock_finance_sessions SET lease='{fin_lease}';
                        INSERT INTO app.memory_forgotten_tasks VALUES(app.current_wid(),'t-fin-pub')")).await;
            let Dispatch::Delivered(res) = run_fin_for("fin-parent", "t-fin-pub-job").await else {
                panic!("expected forgotten ancestor rejection")
            };
            assert_eq!(res.outcome, ToolOutcome::Failed);
            authorized.store(false, Ordering::SeqCst);
            let Dispatch::Delivered(res) = run_fin("fin-edge-before").await else {
                panic!("expected G denial")
            };
            assert_eq!(res.outcome, ToolOutcome::Failed);
            assert_eq!(tools_calls.load(Ordering::SeqCst), baseline_calls);
            authorized.store(true, Ordering::SeqCst);
            assert!(matches!(run_fin("fin-edge-lost").await, Dispatch::Unknown));
            authorized.store(true, Ordering::SeqCst);
            assert!(matches!(run_fin("fin-stock-lost").await, Dispatch::Unknown));
            verify_reject.store(false, Ordering::SeqCst);
            assert!(matches!(run_fin("fin-generation").await, Dispatch::Unknown));
            let baseline_calls = baseline_calls + 3;
            assert_eq!(tools_calls.load(Ordering::SeqCst), baseline_calls);
            // A regular owner task may use a verified background source.
            // Never infer this from just the spelling of a session id.
            db.seed(&store,&job,&fence,r#"
                        INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,title,status,created_at)
                          SELECT app.current_wid(),id,'b1','local-owner','personal',id,'open',1
                          FROM unnest(ARRAY['timer','outside','forged']) id;
                        INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,authorized_session_id,workspace_id)
                          SELECT wid,id,bot_id,owner_user_id,id,'running',1,1,9999999999999,
                                 CASE WHEN id='timer' THEN 'routine' ELSE 'external-bot' END,'personal'
                          FROM app.conversations WHERE id IN ('timer','outside','forged');
                        INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key)
                          VALUES(app.current_wid(),'timer','b1','routine','timer'),
                                (app.current_wid(),'forged','b1','owner','forged');
                        INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,task_id,
                            sender_session_id,client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
                          VALUES(app.current_wid(),'outside-input','personal','local-owner','b1','outside','outside','external-bot',
                            'ext-bot:fixture',1,'start','{}',repeat('b',64),'accepted',1)"#).await;
            let mut read = store.read(&job).await.unwrap();
            for id in ["timer", "outside"] {
                assert!(
                    read.finance_task_session(id, "inst-1", "grant-1")
                        .await
                        .unwrap()
                        .is_none()
                );
            }
            assert!(
                read.finance_task_session("forged", "inst-1", "grant-1")
                    .await
                    .is_err()
            );
            drop(read);
            db.seed(&store,&job,&fence,&format!("
                INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
                    VALUES(app.current_wid(),'rt','personal','local-owner','c1','b1','storage','1','1','active',1);
                INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
                    VALUES(app.current_wid(),'run','t-fin','personal','local-owner','c1','b1','rt',1,'worker','conn',1,'model','active',1);
                INSERT INTO app.run_lease VALUES(app.current_wid(),'c1','run',1,'t-fin','rt',{},'cp',0,9999999999999,1);",fence.epoch())).await;
            for (name,expected) in [("blocked-before",0),("blocked-send",1),("blocked-after",1),("slow-before",0),("slow-after",1),("renew-wait",0),("renew-sent",0)]{
                use core_domain::{access::EffectKey,domains::runtime::TOOLS,ports::Effect};
                use core_store::domains::runtime::ToolReceipt;
                let key=EffectKey::new(TOOLS,name,"fin1",0).unwrap();
                let args=json!({"action":"connector.call","connectorId":"fin1","connectorVersion":3,"tool":"quote"});
                let op=Operation{task:"t-fin".into(),action:"connector.call".into(),hash:"a".repeat(64),target:"fin1".into(),version:1,call_id:name.into(),args:args.as_object().unwrap().clone()};
                let mut tx=store.write(&job,&fence).await.unwrap();
                tx.enqueue(Effect{wid:db.wid,key:key.clone(),kind:TOOLS.into(),payload_ref:name.into(),due_ms:1}).await.unwrap();
                tx.commit().await.unwrap();
                db.seed(&store,&job,&fence,&format!("
                    INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at,effect_key,delivery_run)
                    VALUES(app.current_wid(),'{name}','t-fin','run','personal','local-owner','c1','b1','rt','entry','{name}','connector.call','1','connector','fin1','{args}','{args}',repeat('a',64),'executing',1,'{}','run')",key.as_str())).await;
                let mut tx=store.write(&job,&fence).await.unwrap();
                tx.lock_workflow().await.unwrap();
                let attempt=tx.claim_due(TOOLS,1).await.unwrap().pop().unwrap();
                tx.sending(&attempt).await.unwrap();
                tx.commit().await.unwrap();
                if name=="renew-wait"{
                    // A separate native login, never a projection of the Stock session.
                    let refresh=cipher.encrypt("synthetic-refresh").unwrap();
                    db.seed(&store,&job,&fence,&format!("
                        INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,revoked_at,version)
                          VALUES(app.current_wid(),'ordinary-owner','personal','local-owner','native-v1',9999999999999,NULL,1);
                        UPDATE app.tasks SET authorized_session_id='ordinary-owner' WHERE id='t-fin';
                        UPDATE app.stock_finance_bindings SET expires_at=1,renewal='{refresh}'")).await;
                }
                let before=tools_calls.load(Ordering::SeqCst);
                let mut budget=call();
                if name=="blocked-before"{gate.store(5,Ordering::SeqCst);}
                if name=="slow-before"{gate.store(4,Ordering::SeqCst);}
                let result=if name=="renew-wait"{
                    let _held=finance.renewal.lock().await;
                    budget.deadline=tokio::time::Instant::now()+std::time::Duration::from_millis(500);
                    let outcome=tokio::time::timeout(std::time::Duration::from_secs(2),run_fin_with(name,"t-fin",budget)).await.unwrap();
                    assert_eq!(renewals.load(Ordering::SeqCst),0);
                    outcome
                }else if name.starts_with("slow"){
                    budget.deadline=tokio::time::Instant::now()+std::time::Duration::from_secs(2);
                    tokio::time::timeout(std::time::Duration::from_secs(3),run_fin_with(name,"t-fin",budget)).await.unwrap()
                }else{
                    let stop=budget.cancel.clone();
                    let cancel=async{
                        entered.notified().await;
                        stop.cancel();
                    };
                    let (result,())=tokio::time::timeout(std::time::Duration::from_secs(3),async{
                        tokio::join!(run_fin_with(name,"t-fin",budget),cancel)
                    }).await.unwrap();
                    result
                };
                assert_eq!(tools_calls.load(Ordering::SeqCst),before+expected,"{name}");
                if expected==0{assert!(matches!(result,Dispatch::NotExecuted),"{name}");}
                else{assert!(matches!(result,Dispatch::Unknown),"{name}");}
                let receipt=ToolReceipt{attempt:&attempt,operation:&op,result:&result,mask:&ws};
                for _ in 0..2{store.register_result(&job,&fence,&receipt).await.unwrap();}
                let state:(String,String)=sqlx::query_as("SELECT c.status,o.state FROM app.tool_calls c JOIN app.outbox o USING(wid,effect_key) WHERE c.wid=$1 AND c.id=$2")
                    .bind(db.wid).bind(name).fetch_one(&db.admin).await.unwrap();
                assert_eq!(state,if expected==0{("cancelled".into(),"failed".into())}else{("unknown".into(),"unknown".into())});
                assert_eq!(tools_calls.load(Ordering::SeqCst),before+expected);
            }
            assert_eq!(renewals.load(Ordering::SeqCst),1);
            // The interrupted refresh has its own backoff. Neither that HTTP
            // attempt nor its next waiter may be recorded as a tool send.
            let deferred=tokio::time::timeout(std::time::Duration::from_secs(2),run_fin("renew-deferred")).await.unwrap();
            assert!(matches!(deferred,Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
            assert_eq!(renewals.load(Ordering::SeqCst),1);
            db.seed(&store,&job,&fence,"
                UPDATE app.tasks SET authorized_session_id='sess-fin' WHERE id='t-fin';
                UPDATE app.stock_finance_bindings SET expires_at=9999999999999,renewal=NULL").await;
            let baseline_calls=baseline_calls+3;
            assert_eq!(tools_calls.load(Ordering::SeqCst),baseline_calls);
            // 5. Revoked membership rejects BEFORE tools/call.
            db.seed(
                &store,
                &job,
                &fence,
                "UPDATE app.memberships SET status='revoked' WHERE workspace_id='personal' AND user_id='local-owner'",
            )
            .await;
            let Dispatch::Delivered(res) = run_fin("fin-membership-revoked").await else { panic!("expected failed") };
            assert_eq!(res.outcome, ToolOutcome::Failed);
            assert_eq!(tools_calls.load(Ordering::SeqCst), baseline_calls);

            server.abort();
        })
        .await;
    }
}
