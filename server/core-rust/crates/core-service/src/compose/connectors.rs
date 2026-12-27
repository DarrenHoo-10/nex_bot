//! D17 connector callbacks (`deliver`, `audit`, `finance_test`) for the
//! workspace composition root. Network I/O for D21 Stock tests runs outside
//! any database transaction via `domains::finance::test_connector`.
use super::*;
use core_domain::domains::{
    connectors::{Client, Config, Delivery, owner as connector_owner},
    finance,
    identity::Pending,
    routines,
};
use core_store::{
    ReadTx,
    domains::{
        conversations::Publication,
        identity::{ConnectorEvents, ConnectorLinks},
        runtime::bridge::{Admission, Workspace},
    },
    postgres::PgWrite,
};
use serde_json::{Value, json};

#[derive(Clone)]
pub(super) struct Dependencies {
    state: http::AppState,
    workspace: Arc<Workspace>,
}

pub(super) fn dependencies(state: &http::AppState) -> Result<Dependencies> {
    let workspace = state.service::<Arc<Workspace>>()?.as_ref().clone();
    Ok(Dependencies {
        state: state.clone(),
        workspace,
    })
}

fn config_from(origin: String, mut env: impl FnMut(&str) -> Option<String>) -> Result<Config> {
    let mut read = |name: &str| {
        env(name)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let google = match (
        read("NEX_GOOGLE_CLIENT_ID"),
        read("NEX_GOOGLE_CLIENT_SECRET"),
        read("NEX_GOOGLE_REDIRECT_URI"),
    ) {
        (None, None, None) => None,
        (Some(id), Some(secret), Some(redirect)) => Some(Client {
            id,
            secret,
            redirect: Some(redirect),
        }),
        _ => {
            eprintln!(
                "D17 Google OAuth requires NEX_GOOGLE_CLIENT_ID, NEX_GOOGLE_CLIENT_SECRET and NEX_GOOGLE_REDIRECT_URI"
            );
            return Err(CoreError::MissingService);
        }
    };
    let github = match (
        read("NEX_GITHUB_CLIENT_ID"),
        read("NEX_GITHUB_CLIENT_SECRET"),
    ) {
        (None, None) => None,
        (Some(id), Some(secret)) => Some(Client {
            id,
            secret,
            redirect: None,
        }),
        _ => {
            eprintln!(
                "D17 GitHub OAuth requires both NEX_GITHUB_CLIENT_ID and NEX_GITHUB_CLIENT_SECRET"
            );
            return Err(CoreError::MissingService);
        }
    };
    Ok(Config {
        origin,
        google,
        github,
        allow_private: false,
    })
}

pub(super) fn config(origin: String) -> Result<Config> {
    config_from(origin, |name| std::env::var(name).ok())
}

pub(super) fn install(
    state: http::AppState,
    origin: String,
    auth: Arc<WorkspaceAuth>,
) -> Result<http::AppState> {
    let cfg = config(origin)?;
    let links = ConnectorLinks {
        events: dependencies(&state)?,
        auth,
    };
    Ok(state.with_service(domains::connectors::Connectors::new(cfg, Box::new(links))))
}

fn github_monitor_capability() -> Value {
    json!({
        "name": "GitHub 仓库监视与 Webhook 推送",
        "description": "主工作区和账号独立工作区都可接收 GitHub 创建 PR 等事件。通过 connector.tools 查询 GitHub 连接器的 monitor.list/create/deliveries 和 github.webhook.list/create/ping，分别管理本地监视、注册仓库回调和核对实际投递。界面也可在添加监视时选择「同时生成 Webhook」。",
    })
}

/// Assistant tool handlers for `connector.list`, `connector.tools`, and `connector.call`.
/// Delegates Gmail calls to D17's outbox state machine, Feishu calls to D19, and GitHub
/// monitor reads to D17; fails closed with named errors for unimplemented provider runners.
pub(super) async fn execute_tool(req: &super::tools_a::ToolCall<'_>) -> Result<Value> {
    use core_domain::domains::{
        connectors::{Answer, CHANGED},
        todos::{invalid, text},
    };
    use core_store::{Store, WriteTx, domains::connectors::Services};

    let store = req.state.store()?;
    let vault = req.state.service::<VaultKey>()?;
    match req.action {
        "connector.list" => {
            let connectors = store.read(req.ctx).await?.assistant_connectors().await?;
            Ok(json!({"connectors": connectors}))
        }
        "connector.tools" => {
            let id = text(&req.args["connectorId"], 100)?;
            let row = store.read(req.ctx).await?.assistant_connector(id).await?;
            let mut out = json!({
                "connectorId": row["id"],
                "connectorVersion": row["version"],
                "tools": row["tools"],
            });
            if row["provider"] == "github" {
                out["productCapabilities"] = json!([github_monitor_capability()]);
            }
            Ok(out)
        }
        "connector.call" => {
            let id = text(&req.args["connectorId"], 100)?;
            let tool = text(&req.args["tool"], 200)?;
            let row = store.read(req.ctx).await?.assistant_connector(id).await?;
            let version = row["version"].as_i64().ok_or(CoreError::Internal)?;
            if req.args["connectorVersion"].as_i64() != Some(version) {
                return Err(invalid(CHANGED));
            }
            let has_tool = row["tools"]
                .as_array()
                .is_some_and(|list| list.iter().any(|item| item["name"] == tool));
            if !has_tool {
                return Err(invalid("连接器未提供此工具"));
            }
            let params = req
                .args
                .get("parameters")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let kind = row["kind"].as_str().unwrap_or("mcp");
            let provider = row["provider"].as_str().unwrap_or("mcp");

            let raw = if provider == "gmail" {
                let conn_svc = req.state.service::<domains::connectors::Connectors>()?;
                let svc = Services {
                    port: &*conn_svc.port,
                    key: &vault,
                    config: &conn_svc.config,
                };
                let mut notices = store.subscribe();
                let until = req
                    .call
                    .deadline
                    .min(tokio::time::Instant::now() + Duration::from_secs(55));
                loop {
                    req.call.check()?;
                    let mut tx = store.write(req.ctx, req.fence).await?;
                    let answer = tx.gmail_call(&svc, req.task, req.call_id, req.args).await?;
                    tx.commit().await?;
                    match answer {
                        Answer::Done(v) => break v,
                        Answer::Pending(_) | Answer::Refresh(_) => {
                            if tokio::time::Instant::now() >= until {
                                return Err(CoreError::Timeout);
                            }
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_millis(300)) => {}
                                _ = req.call.cancel.cancelled() => return Err(CoreError::Busy),
                                _ = req.state.shutdown.cancelled() => return Err(CoreError::StaleFence),
                                _ = notices.recv() => {}
                            }
                        }
                    }
                }
            } else if kind == "feishu" {
                let feishu = req
                    .state
                    .optional_service::<domains::feishu::Feishu>()
                    .ok_or_else(|| missing("D19 feishu"))?;
                let files = req.state.service::<domains::attachments::Files>()?;
                feishu
                    .feishu_call(
                        domains::feishu::ToolCall {
                            store,
                            context: req.ctx,
                            fence: req.fence,
                            connector: id,
                            task: req.task,
                            version,
                            other_group: false,
                            operation: tool,
                            parameters: &params,
                        },
                        req.call_id,
                        &files,
                    )
                    .await?
            } else if kind == "stock-finance" {
                return Err(missing("D21 stock-finance connector.call"));
            } else if provider == "github" {
                match tool {
                    "monitor.list" => {
                        let repo = params["repo"].as_str();
                        let bot = params["botId"].as_str();
                        let monitors = store
                            .read(req.ctx)
                            .await?
                            .assistant_connector_monitors(id, repo, bot)
                            .await?;
                        let structured = json!({"monitors": monitors});
                        json!({"structured": structured, "text": structured.to_string(), "isError": false})
                    }
                    "monitor.deliveries" => {
                        let mid = text(&params["monitorId"], 100)?;
                        let items = store.read(req.ctx).await?.monitor_history(id, mid).await?;
                        let structured = json!({"deliveries": items});
                        json!({"structured": structured, "text": structured.to_string(), "isError": false})
                    }
                    _ => return Err(missing("D17 GitHub connector.call")),
                }
            } else {
                return Err(missing("D17 MCP tools/call"));
            };

            let masks = store.read(req.ctx).await?.vault_masks(&vault).await?;
            Ok(masks.mask_deep(&raw).0)
        }
        _ => Err(CoreError::Invalid),
    }
}

impl ConnectorEvents for Dependencies {
    fn deliver<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        event: Delivery<'a>,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            let masked = tx
                .vault_redact(&self.workspace.vault, event.content)
                .await?;
            if event.task {
                if let Some(existing) = tx.task_by_source(event.source).await? {
                    return Ok(Some(existing));
                }
                let Some(profile) = self.workspace.profile(tx, event.bot).await? else {
                    return Err(CoreError::NotFound);
                };
                if profile.external {
                    return Err(CoreError::Forbidden);
                }
                if !profile.ready {
                    return Err(CoreError::Busy);
                }
                let title = format!("例行任务：{}", event.title);
                let prompt = format!("按用户配置的例行任务执行：{}\n{masked}", event.title);
                let bridge = self.workspace.bridge();
                return match routines::Runtime::start(
                    &bridge,
                    tx,
                    routines::Work {
                        bot: event.bot,
                        name: &title,
                        prompt: &prompt,
                        source: event.source,
                        expires: None,
                    },
                )
                .await?
                {
                    routines::Admission::Started(task) => Ok(Some(task)),
                    routines::Admission::Busy | routines::Admission::Failed => Err(CoreError::Busy),
                };
            }
            let conv = tx.main_conversation(event.bot).await?;
            tx.publish_chat(Publication {
                bot: event.bot,
                role: "assistant",
                kind: "result",
                content: &masked,
                source: event.source,
                task: None,
                conversation: Some(&conv),
                sender: None,
            })
            .await?;
            Ok(None)
        })
    }

    fn audit<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        action: &'static str,
        id: &'a str,
    ) -> Pending<'a, ()> {
        Box::pin(tx.audit_run(action, "connector", id, json!({})))
    }

    fn finance_test<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
        version: i64,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            // Validate binding and permissions in this transaction without network I/O;
            // the HTTP handler delegates the actual Stock request to D21 after COMMIT.
            let service = self
                .state
                .optional_service::<domains::finance::Finance>()
                .ok_or_else(|| missing("D21 finance / Stock"))?;
            let session = connector_owner(tx.context())?.id.clone();
            if tx.is_finance_session(&session).await? {
                return Err(finance::error(403, finance::FORBIDDEN));
            }
            let binding = tx.finance_binding(&service.stock.instance).await?;
            if !binding
                .as_ref()
                .is_some_and(|row| row["connector_id"] == id && row["version"] == version)
            {
                return Err(finance::error(409, "请刷新已启用的金融连接器"));
            }
            Ok(json!({"__financeTest":{"id":id,"version":version}}))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::{
        access::{Grant, GrantVerifier, Principal, Session, Verification},
        ports::Authorize,
    };
    use core_store::{
        Store, WriteTx,
        postgres::fixture::{Database, call, isolated},
    };
    use core_wire::internal::{RouteTarget, Target};

    struct TestGrant {
        wid: Uuid,
        principal: Principal,
        session: Option<String>,
    }
    impl GrantVerifier for TestGrant {
        async fn verify(&self, v: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(v.grant(
                RouteTarget {
                    wid: self.wid,
                    target: Target::Workspace,
                },
                self.principal.clone(),
                Default::default(),
                1,
                self.session.as_ref().map(|id| Session {
                    id: id.clone(),
                    version: 1,
                }),
            ))
        }
    }

    async fn ctx_for(wid: Uuid, principal: Principal, session: Option<&str>) -> WorkspaceContext {
        let key = Key::new(&random::<32>().unwrap()).unwrap();
        let target = RouteTarget {
            wid,
            target: Target::Workspace,
        };
        let env = envelope(
            target,
            1,
            Uuid::new_v4(),
            session.map(|id| (id.to_owned(), 1)),
            "POST /api/connectors/test".into(),
            "/api/connectors/test",
        )
        .unwrap();
        let proof = key.sign(&env).unwrap();
        TestGrant {
            wid,
            principal,
            session: session.map(str::to_owned),
        }
        .check(
            proof.signed(),
            "POST",
            RouteId("/api/connectors/test"),
            &call(),
        )
        .await
        .unwrap()
    }

    fn test_deps(store: PgStore, cipher: WorkspaceCipher, vault: VaultKey) -> Dependencies {
        struct NoBots;
        impl core_domain::domains::bots::Links<PgWrite> for NoBots {
            fn authorize<'a>(
                &'a self,
                _: &'a mut PgWrite,
                _: core_domain::domains::bots::Action,
                _: Option<&'a str>,
            ) -> Pending<'a, core_domain::domains::bots::Access> {
                Box::pin(async { Err(CoreError::Forbidden) })
            }
            fn update<'a>(
                &'a self,
                _: &'a mut PgWrite,
                _: &'a str,
                _: core_domain::domains::bots::Update<'a>,
            ) -> Pending<'a, ()> {
                Box::pin(async { Err(CoreError::Forbidden) })
            }
            fn approval_version<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, i64> {
                Box::pin(async { Ok(0) })
            }
            fn inspect<'a>(
                &'a self,
                _: &'a mut PgWrite,
                _: &'a str,
            ) -> Pending<'a, core_domain::domains::bots::Impact> {
                Box::pin(async { Err(CoreError::MissingService) })
            }
            fn reserve_object<'a>(
                &'a self,
                _: &'a mut PgWrite,
                _: &'a str,
                _: &'a str,
            ) -> Pending<'a, bool> {
                Box::pin(async { Ok(false) })
            }
        }
        let ws = Arc::new(Workspace {
            bots: Arc::new(NoBots),
            tools: Arc::new(super::tools::Registry::new().unwrap()),
            origin: "http://127.0.0.1:8799".into(),
            devices: Default::default(),
            public_core: "core".into(),
            workspace_core: "personal".into(),
            cipher: Arc::new(cipher),
            vault: Arc::new(vault),
            zone: "Asia/Shanghai".into(),
        });
        struct NoAuth;
        impl http::RequestAuth for NoAuth {
            fn authorize<'a>(
                &'a self,
                _: RouteId,
                _: &'a axum::http::request::Parts,
                _: &'a Call,
            ) -> futures_util::future::BoxFuture<'a, Result<WorkspaceContext>> {
                Box::pin(async { Err(CoreError::Unauthorized) })
            }
        }
        let state = http::AppState::new(
            CancellationToken::new(),
            http::Config {
                core_id: "core".into(),
                now: std::time::SystemTime::now,
            },
            store,
            Arc::new(NoAuth),
        )
        .with_service(ws.clone());
        Dependencies {
            state,
            workspace: ws,
        }
    }

    #[tokio::test]
    async fn deliver_deduplicates_task_and_notify_and_writes_audit() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = ctx_for(db.wid, Principal::Job("workspace".into()), None).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let root = [9u8; 32];
            let cipher = WorkspaceCipher::from_root(&root, None).unwrap();
            let vault = VaultKey::from_root(&root, None).unwrap();
            let api_key = cipher.encrypt("fixture-key").unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                    INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                    INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status,model_connection_id)
                        VALUES(app.current_wid(),'b1','personal','local-owner','Helper','active','conn1');
                    INSERT INTO app.secrets(wid,id,ciphertext) VALUES(app.current_wid(),'model:conn1','{api_key}');
                    INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,provider_id,display_name,endpoint,credential_ref,default_model,status,created_at,version,is_default)
                        VALUES(app.current_wid(),'conn1','personal','local-owner','openai','Test','https://example.invalid','model:conn1','gpt-test','active',1,1,true);
                    INSERT INTO app.personal_connectors(wid,id,name,url,transport,provider,enabled,created_at)
                        VALUES(app.current_wid(),'gh1','GitHub','https://api.github.com','http','github',1,1);
                    INSERT INTO app.personal_connector_monitors(wid,id,connector_id,bot_id,name,repos_json,ci_mode,muted_repos_json,ignore_branches_json,delivery,enabled,interval_seconds,secret_enc,created_at)
                        VALUES(app.current_wid(),'mon1','gh1','b1','Watch','[\"org/repo\"]','mine','[]','[]','notify',1,300,'enc',1);"
                ),
            )
            .await;

            let deps = test_deps(store.clone(), cipher, vault);
            let mut tx = store.write(&job, &fence).await.unwrap();
            let first = deps
                .deliver(
                    &mut tx,
                    Delivery {
                        bot: "b1",
                        source: "github-monitor:mon1:fp-task",
                        title: "GitHub 新 PR",
                        content: "PR #1 opened",
                        task: true,
                    },
                )
                .await
                .unwrap()
                .unwrap();
            let second = deps
                .deliver(
                    &mut tx,
                    Delivery {
                        bot: "b1",
                        source: "github-monitor:mon1:fp-task",
                        title: "GitHub 新 PR",
                        content: "PR #1 opened",
                        task: true,
                    },
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(first, second);

            deps.audit(&mut tx, "connector.save", "gh1").await.unwrap();
            tx.commit().await.unwrap();

            // Webhook callback principal must also be able to deliver notify events to its own bot.
            let hook = ctx_for(
                db.wid,
                Principal::Callback("github.hook:mon1".into()),
                None,
            )
            .await;
            let mut tx = store.write(&hook, &fence).await.unwrap();
            assert!(
                deps.deliver(
                    &mut tx,
                    Delivery {
                        bot: "b1",
                        source: "github-monitor:mon1:fp-notify",
                        title: "GitHub 提及",
                        content: "Mentioned in issue",
                        task: false,
                    },
                )
                .await
                .unwrap()
                .is_none()
            );
            assert!(
                deps.deliver(
                    &mut tx,
                    Delivery {
                        bot: "b1",
                        source: "github-monitor:mon1:fp-notify",
                        title: "GitHub 提及",
                        content: "Mentioned in issue",
                        task: false,
                    },
                )
                .await
                .unwrap()
                .is_none()
            );
            tx.commit().await.unwrap();

            let msg_count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.message WHERE wid=$1 AND source_key='github-monitor:mon1:fp-notify'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(msg_count, 1);

            let audit_count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.audit_records WHERE wid=$1 AND action='connector.save' AND entity_type='connector' AND entity_id='gh1'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(audit_count, 1);

            // Without D21 Finance installed, finance_test fails closed with a named error.
            let owner = ctx_for(
                db.wid,
                Principal::User("local-owner".into()),
                Some("sess-1"),
            )
            .await;
            let mut tx = store.write(&owner, &fence).await.unwrap();
            let err = deps.finance_test(&mut tx, "fin1", 1).await.unwrap_err();
            assert!(matches!(
                err,
                CoreError::Legacy {
                    status: 503,
                    code: Some("domain_unavailable"),
                    ..
                }
            ));
        })
        .await
    }

    #[test]
    fn oauth_config_accepts_empty_or_complete_and_fails_closed_on_partial() {
        let empty = config_from("https://example.invalid".into(), |_| None).unwrap();
        assert!(empty.google.is_none());
        assert!(empty.github.is_none());
        assert!(!empty.allow_private);

        let full = config_from("https://example.invalid".into(), |k| {
            Some(
                match k {
                    "NEX_GOOGLE_CLIENT_ID" => "gid",
                    "NEX_GOOGLE_CLIENT_SECRET" => "gsec",
                    "NEX_GOOGLE_REDIRECT_URI" => "https://example.invalid/cb",
                    "NEX_GITHUB_CLIENT_ID" => "ghid",
                    "NEX_GITHUB_CLIENT_SECRET" => "ghsec",
                    _ => return None,
                }
                .into(),
            )
        })
        .unwrap();
        assert_eq!(full.google.as_ref().unwrap().id, "gid");
        assert_eq!(full.github.as_ref().unwrap().id, "ghid");

        let partial_google = config_from("https://example.invalid".into(), |k| {
            (k == "NEX_GOOGLE_CLIENT_ID").then(|| "only-id".into())
        });
        assert!(matches!(partial_google, Err(CoreError::MissingService)));

        let partial_github = config_from("https://example.invalid".into(), |k| {
            (k == "NEX_GITHUB_CLIENT_SECRET").then(|| "only-sec".into())
        });
        assert!(matches!(partial_github, Err(CoreError::MissingService)));
    }
}
