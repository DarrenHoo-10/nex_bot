//! D16 vault production wiring: session identity verification (with finance
//! restriction and device name lookup), durable wakeup routing (local bots,
//! external bots, CLI workbench), and DCP `nex secret` command registration.
use super::*;
use crate::domains::cli_environment::dcp;
use core_domain::domains::{
    cli_environment::calls::Family,
    identity::TTL,
    vault::{self, Identity, SessionInfo, Sessions},
};
use core_store::{Store, domains::runtime::bridge::Workspace};
use std::collections::hash_map::Entry;
use tokio::time::Instant;

struct VaultSessions {
    auth: Arc<WorkspaceAuth>,
    store: PgStore,
    shutdown: CancellationToken,
}

async fn session_info(store: &PgStore, ctx: &WorkspaceContext) -> Result<SessionInfo> {
    let session = vault::owner(ctx, false)?.to_owned();
    let mut tx = store.read(ctx).await?;
    if tx.is_finance_session(&session).await? {
        return Ok(SessionInfo {
            finance: true,
            device: None,
        });
    }
    let device = tx.client_session_name(&session).await?;
    Ok(SessionInfo {
        finance: false,
        device,
    })
}

impl Sessions for VaultSessions {
    fn verify<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<SessionInfo>> + Send + 'a>> {
        Box::pin(async move {
            let session = vault::owner(ctx, false)?.to_owned();
            if self
                .store
                .read(ctx)
                .await?
                .is_finance_session(&session)
                .await?
            {
                return Ok(SessionInfo {
                    finance: true,
                    device: None,
                });
            }
            let call = Call {
                deadline: Instant::now() + Duration::from_millis(TTL as u64),
                cancel: self.shutdown.child_token(),
            };
            self.auth.recheck(ctx, &call).await?;
            session_info(&self.store, ctx).await
        })
    }
}

pub(super) fn install(state: http::AppState, auth: Arc<WorkspaceAuth>) -> Result<http::AppState> {
    let store = state.store()?.clone();
    let shutdown = state.shutdown.clone();
    let ports = state.service::<Arc<Workspace>>()?;
    Ok(state
        .with_service(Identity(Box::new(VaultSessions {
            auth,
            store,
            shutdown,
        })))
        .with_service(domains::vault::Wakeups(Box::new(ports.bridge()))))
}

pub(super) fn register_commands(state: &http::AppState, router: &mut dcp::Router) -> Result<()> {
    let store = state.store()?.clone();
    let key = state.service::<VaultKey>()?;
    let Entry::Vacant(slot) = router.providers.entry(Family::Secret) else {
        return Err(CoreError::Conflict);
    };
    slot.insert(Arc::new(domains::vault::nex::NexSecrets { store, key }));
    Ok(())
}

/// Assistant tool handlers for `secret.list`, `secret.request`, `secret.reveal`,
/// `secret.rename`, and `secret.delete`. Plaintext secret values are never
/// opened, logged, published to chat, or returned in tool results.
pub(super) async fn execute_tool(req: &super::tools_a::ToolCall<'_>) -> Result<serde_json::Value> {
    use core_store::{
        WriteTx,
        domains::{
            conversations::Publication,
            vault::{Audit, Edit},
        },
    };
    use serde_json::json;

    let store = req.state.store()?;
    let key = req.state.service::<VaultKey>()?;
    let actor = format!("bot:{}", req.bot);
    match req.action {
        "secret.list" => {
            let query = req.args["query"].as_str().unwrap_or("");
            let mut list = store.read(req.ctx).await?.vault_list(query).await?;
            Ok(json!({"items": list["items"].take()}))
        }
        "secret.request" => {
            if store
                .read(req.ctx)
                .await?
                .is_external_channel_task(req.task, req.conversation)
                .await?
            {
                return Ok(json!({"blocked": "external_channel"}));
            }
            let mut payload = json!({
                "conversationId": req.conversation,
                "toolCallId": req.call_id,
            });
            if let Some(id) = req.args.get("secretId").filter(|v| !v.is_null()) {
                payload["itemId"] = id.clone();
            }
            if let Some(scene) = req.args.get("scene") {
                payload["scene"] = scene.clone();
            }
            if let Some(fields) = req.args.get("fields").filter(|v| !v.is_null()) {
                payload["form"] = json!({"fields": fields});
            }
            if let Some(ver) = req.args.get("expectedVersion").filter(|v| !v.is_null()) {
                payload["expectedVersion"] = ver.clone();
            }
            let mut tx = store.write(req.ctx, req.fence).await?;
            tx.lock_workflow().await?;
            let created = tx.vault_issue(&actor, false, &payload).await?;
            let rid = created["requestId"]
                .as_str()
                .ok_or(CoreError::Internal)?
                .to_owned();
            let scene = created["card"]["scene"]
                .as_str()
                .ok_or(CoreError::Internal)?
                .to_owned();
            let update = created["card"]["update"].clone();
            let content = format!("请填写「{scene}」");
            let source = format!("secret:{rid}");
            let message_id = tx
                .publish_chat(Publication {
                    bot: req.bot,
                    role: "assistant",
                    kind: "message",
                    content: &content,
                    source: &source,
                    task: Some(req.task),
                    conversation: Some(req.conversation),
                    sender: None,
                })
                .await?;
            tx.vault_attach(&rid, Some(&message_id), None).await?;
            tx.commit().await?;
            Ok(json!({
                "requestId": rid,
                "status": "pending",
                "scene": scene,
                "update": update,
            }))
        }
        "secret.reveal" => {
            if store
                .read(req.ctx)
                .await?
                .is_external_channel_task(req.task, req.conversation)
                .await?
            {
                return Ok(json!({"blocked": "external_channel"}));
            }
            let secret_id = vault::item_id(req.args["secretId"].as_str().unwrap_or(""))?;
            let mut tx = store.write(req.ctx, req.fence).await?;
            tx.lock_workflow().await?;
            let created = tx
                .vault_issue(
                    &actor,
                    true,
                    &json!({
                        "itemId": secret_id,
                        "conversationId": req.conversation,
                        "toolCallId": req.call_id,
                    }),
                )
                .await?;
            let rid = created["requestId"]
                .as_str()
                .ok_or(CoreError::Internal)?
                .to_owned();
            let scene = created["card"]["scene"]
                .as_str()
                .ok_or(CoreError::Internal)?
                .to_owned();
            let content = format!("查看「{scene}」");
            let source = format!("secret:{rid}");
            let message_id = tx
                .publish_chat(Publication {
                    bot: req.bot,
                    role: "assistant",
                    kind: "message",
                    content: &content,
                    source: &source,
                    task: Some(req.task),
                    conversation: Some(req.conversation),
                    sender: None,
                })
                .await?;
            tx.vault_attach(&rid, Some(&message_id), None).await?;
            tx.commit().await?;
            Ok(json!({
                "requestId": rid,
                "status": "pending",
                "scene": scene,
            }))
        }
        "secret.rename" => {
            let id = req.args["secretId"].as_str().unwrap_or("");
            let mut tx = store.write(req.ctx, req.fence).await?;
            let item = tx
                .vault_edit(
                    &key,
                    id,
                    Edit::Rename,
                    req.args,
                    &Audit::app(&actor, Some(req.call_id)),
                )
                .await?;
            tx.commit().await?;
            Ok(json!({"id": item["id"], "scene": item["scene"], "version": item["version"]}))
        }
        "secret.delete" => {
            let id = req.args["secretId"].as_str().unwrap_or("");
            vault::version(&req.args["expectedVersion"])?;
            let mut tx = store.write(req.ctx, req.fence).await?;
            let item = tx
                .vault_edit(
                    &key,
                    id,
                    Edit::Delete,
                    req.args,
                    &Audit::app(&actor, Some(req.call_id)),
                )
                .await?;
            tx.commit().await?;
            Ok(json!({"deleted": true, "id": item["id"], "version": item["version"]}))
        }
        _ => Err(CoreError::Invalid),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::{
        access::{Grant, GrantVerifier, Principal, Session, Verification},
        domains::external_bots::{Op, Request as ExtRequest, Response as ExtResponse},
        ports::Authorize,
    };
    use core_store::{
        WriteTx,
        domains::vault::Decision,
        postgres::fixture::{Database, call, isolated},
    };
    use core_wire::internal::{RouteTarget, Target};
    use serde_json::json;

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
            "POST /api/secrets".into(),
            "/api/secrets",
        )
        .unwrap();
        let proof = key.sign(&env).unwrap();
        TestGrant {
            wid,
            principal,
            session: session.map(str::to_owned),
        }
        .check(proof.signed(), "POST", RouteId("/api/secrets"), &call())
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn session_info_reads_device_and_flags_finance_sessions() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = ctx_for(db.wid, Principal::Job("workspace".into()), None).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            db.seed(
                &store,
                &job,
                &fence,
                "INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
                 INSERT INTO app.user_sessions(wid,id,workspace_id,user_id,protocol,expires_at,version)
                     VALUES(app.current_wid(),'sess-mac','personal','local-owner','native-v1',9999999999999,1);
                 INSERT INTO app.client_sessions(wid,session_id,name) VALUES(app.current_wid(),'sess-mac','MacBook');
                 INSERT INTO app.stock_finance_bindings(wid,instance_id,issuer,subject,grant_id,lease,expires_at,connector_id)
                     VALUES(app.current_wid(),'inst-1','https://issuer.invalid','sub-1','grant-1','lease-1',9999999999999,'conn-1');
                 INSERT INTO app.stock_finance_sessions(wid,session_id,instance_id,grant_id,lease)
                     VALUES(app.current_wid(),'sess-fin','inst-1','grant-1','lease-1');",
            )
            .await;

            let owner_mac = ctx_for(
                db.wid,
                Principal::User("local-owner".into()),
                Some("sess-mac"),
            )
            .await;
            let info = session_info(&store, &owner_mac).await.unwrap();
            assert!(!info.finance);
            assert_eq!(info.device.as_deref(), Some("MacBook"));

            let owner_web = ctx_for(
                db.wid,
                Principal::User("local-owner".into()),
                Some("sess-web"),
            )
            .await;
            let info = session_info(&store, &owner_web).await.unwrap();
            assert!(!info.finance);
            assert_eq!(info.device, None);

            let owner_fin = ctx_for(
                db.wid,
                Principal::User("local-owner".into()),
                Some("sess-fin"),
            )
            .await;
            let info = session_info(&store, &owner_fin).await.unwrap();
            assert!(info.finance);
            assert!(vault::owner(&owner_fin, info.finance).is_err());
        })
        .await;
    }

    #[tokio::test]
    async fn wakeups_route_local_external_and_cli_and_external_bot_secret_writes_work() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = ctx_for(db.wid, Principal::Job("workspace".into()), None).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let root = [7u8; 32];
            let cipher = WorkspaceCipher::from_root(&root, None).unwrap();
            let vault_key = VaultKey::from_root(&root, None).unwrap();
            let api_key = cipher.encrypt("fixture-key").unwrap();
            let token_hash = core_domain::domains::external_bots::sha("fixture-ext-token");
            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                     INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status,model_connection_id)
                         VALUES(app.current_wid(),'b-local','personal','local-owner','Local','active','conn1'),
                               (app.current_wid(),'b-ext','personal','local-owner','Ext','active',NULL);
                     INSERT INTO app.external_bots(wid,bot_id,workspace_id,owner_user_id,platform,token_hash,created_at,updated_at)
                         VALUES(app.current_wid(),'b-ext','personal','local-owner','muse','{token_hash}',1,1);
                     INSERT INTO app.secrets(wid,id,ciphertext) VALUES(app.current_wid(),'model:conn1','{api_key}');
                     INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,provider_id,display_name,endpoint,credential_ref,default_model,status,created_at,version,is_default)
                         VALUES(app.current_wid(),'conn1','personal','local-owner','openai','Test','https://example.invalid','model:conn1','gpt-test','active',1,1,true);
                     INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,hidden,first_seen_at,updated_at)
                         VALUES(app.current_wid(),'dev1:claude:sess1','dev1','claude','sess1','/tmp/cfg','/tmp/work','Demo','idle',1,0,1,1);"
                ),
            )
            .await;

            struct NoBots;
            impl core_domain::domains::bots::Links<core_store::postgres::PgWrite> for NoBots {
                fn authorize<'a>(
                    &'a self,
                    _: &'a mut core_store::postgres::PgWrite,
                    _: core_domain::domains::bots::Action,
                    _: Option<&'a str>,
                ) -> core_domain::domains::sync_push::Pending<'a, core_domain::domains::bots::Access>
                {
                    Box::pin(async { Err(CoreError::Forbidden) })
                }
                fn update<'a>(
                    &'a self,
                    _: &'a mut core_store::postgres::PgWrite,
                    _: &'a str,
                    _: core_domain::domains::bots::Update<'a>,
                ) -> core_domain::domains::sync_push::Pending<'a, ()> {
                    Box::pin(async { Err(CoreError::Forbidden) })
                }
                fn approval_version<'a>(
                    &'a self,
                    _: &'a mut core_store::postgres::PgWrite,
                    _: &'a str,
                ) -> core_domain::domains::sync_push::Pending<'a, i64> {
                    Box::pin(async { Ok(0) })
                }
                fn inspect<'a>(
                    &'a self,
                    _: &'a mut core_store::postgres::PgWrite,
                    _: &'a str,
                ) -> core_domain::domains::sync_push::Pending<'a, core_domain::domains::bots::Impact>
                {
                    Box::pin(async { Err(CoreError::MissingService) })
                }
                fn reserve_object<'a>(
                    &'a self,
                    _: &'a mut core_store::postgres::PgWrite,
                    _: &'a str,
                    _: &'a str,
                ) -> core_domain::domains::sync_push::Pending<'a, bool> {
                    Box::pin(async { Ok(false) })
                }
            }
            let ws = Workspace {
                bots: Arc::new(NoBots),
                tools: Arc::new(super::tools::Registry::new().unwrap()),
                origin: "http://127.0.0.1:8799".into(),
                devices: Default::default(),
                public_core: "core".into(),
                workspace_core: "personal".into(),
                cipher: Arc::new(cipher),
                vault: Arc::new(vault_key.clone()),
                zone: "Asia/Shanghai".into(),
            };
            let bridge = ws.bridge();

            // External bot requests a fill card -> card attaches to DM message -> owner submits -> wakeup delivers to external bot.
            let ext_ctx = ctx_for(db.wid, Principal::ExternalBot("b-ext".into()), None).await;
            let mut tx = store.write(&ext_ctx, &fence).await.unwrap();
            let svc = core_store::domains::external_bots::Services {
                port: &bridge,
                key: &vault_key,
                origin: &ws.origin,
                groups: Some(&bridge),
            };
            let ExtResponse::Json(requested) = tx
                .external_api(
                    &svc,
                    &token_hash,
                    &ExtRequest {
                        op: Op::RequestSecret,
                        object: String::new(),
                        sub: String::new(),
                        data: json!({
                            "scene": "External API",
                            "fields": [{"key": "token", "label": "Token", "type": "password"}]
                        }),
                    },
                )
                .await
                .unwrap()
            else {
                panic!("expected json");
            };
            let rid = requested["requestId"].as_str().unwrap().to_owned();
            tx.commit().await.unwrap();

            // Owner submits secret value; plaintext must never leak to vault_wakeups or DM message.
            let mut tx = store.write(&job, &fence).await.unwrap();
            let submitted = tx
                .vault_decide(
                    &vault_key,
                    &rid,
                    Decision::Submit,
                    &json!({"values": {"token": "fixture-secret-val"}}),
                    "sess-1",
                    Some("MacBook"),
                )
                .await
                .unwrap();
            let item_id = submitted["itemId"].as_str().unwrap().to_owned();

            // Also queue local-bot and CLI wakeups.
            let local_conv = tx.main_conversation("b-local").await.unwrap();
            let local_req = tx
                .vault_issue(
                    "bot:b-local",
                    false,
                    &json!({
                        "scene": "Local API",
                        "form": {"fields": [{"key": "k", "label": "Key", "type": "password"}]},
                        "conversationId": local_conv,
                    }),
                )
                .await
                .unwrap();
            tx.vault_decide(
                &vault_key,
                local_req["requestId"].as_str().unwrap(),
                Decision::Dismiss,
                &json!({}),
                "sess-1",
                None,
            )
            .await
            .unwrap();
            let cli_req = tx
                .vault_issue(
                    "cli:dev1:claude:sess1",
                    false,
                    &json!({
                        "scene": "CLI API",
                        "form": {"fields": [{"key": "k", "label": "Key", "type": "password"}]},
                    }),
                )
                .await
                .unwrap();
            tx.vault_decide(
                &vault_key,
                cli_req["requestId"].as_str().unwrap(),
                Decision::Dismiss,
                &json!({}),
                "sess-1",
                None,
            )
            .await
            .unwrap();

            tx.vault_drain(&bridge).await.unwrap();
            tx.commit().await.unwrap();

            let delivered: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.vault_wakeups WHERE wid=$1 AND status='delivered'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(delivered, 3);

            let cli_queued: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.cli_agent_outbox WHERE wid=$1 AND session_key='dev1:claude:sess1'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(cli_queued, 1);

            let ext_msg: String = sqlx::query_scalar(
                "SELECT content FROM app.message WHERE wid=$1 AND bot_id='b-ext' AND source_key=$2",
            )
            .bind(db.wid)
            .bind(format!("secret-submit:{rid}"))
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(!ext_msg.contains("fixture-secret-val"));

            // External bot reveal, rename, and delete work without returning plaintext.
            let mut tx = store.write(&ext_ctx, &fence).await.unwrap();
            let ExtResponse::Json(reveal) = tx
                .external_api(
                    &svc,
                    &token_hash,
                    &ExtRequest {
                        op: Op::Reveal,
                        object: item_id.clone(),
                        sub: String::new(),
                        data: json!({}),
                    },
                )
                .await
                .unwrap()
            else {
                panic!("expected json");
            };
            assert_eq!(reveal["status"], "pending");
            assert!(!reveal.to_string().contains("fixture-secret-val"));

            let ExtResponse::Json(renamed) = tx
                .external_api(
                    &svc,
                    &token_hash,
                    &ExtRequest {
                        op: Op::Rename,
                        object: item_id.clone(),
                        sub: String::new(),
                        data: json!({"scene": "Renamed API", "expectedVersion": 1}),
                    },
                )
                .await
                .unwrap()
            else {
                panic!("expected json");
            };
            assert_eq!(renamed["scene"], "Renamed API");
            assert_eq!(renamed["version"], 2);

            let ExtResponse::Json(deleted) = tx
                .external_api(
                    &svc,
                    &token_hash,
                    &ExtRequest {
                        op: Op::DeleteSecret,
                        object: item_id,
                        sub: String::new(),
                        data: json!({"expectedVersion": 2}),
                    },
                )
                .await
                .unwrap()
            else {
                panic!("expected json");
            };
            assert_eq!(deleted["deleted"], true);
            assert_eq!(deleted["version"], 3);
            tx.commit().await.unwrap();
        })
        .await;
    }
}
