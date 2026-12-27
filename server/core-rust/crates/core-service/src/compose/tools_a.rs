//! Assistant tool action handlers for wiring track A:
//! `attachment.read`, `image.models`, `image.generate`, `secret.*`, and `connector.*`.
//! Ready to plug into the shared `compose/tools/` execution framework once merged.
use super::*;
use core_domain::access::WriteFence;
use serde_json::Value;

pub const ACTIONS: &[&str] = &[
    "attachment.read",
    "image.models",
    "image.generate",
    "secret.list",
    "secret.request",
    "secret.reveal",
    "secret.rename",
    "secret.delete",
    "connector.list",
    "connector.tools",
    "connector.call",
];

pub struct ToolCall<'a> {
    pub state: &'a http::AppState,
    pub ctx: &'a WorkspaceContext,
    pub fence: &'a WriteFence,
    pub call: &'a Call,
    pub bot: &'a str,
    pub conversation: &'a str,
    pub task: &'a str,
    pub call_id: &'a str,
    pub action: &'a str,
    pub args: &'a Value,
}

pub fn handles(action: &str) -> bool {
    ACTIONS.contains(&action)
}

pub async fn execute(req: &ToolCall<'_>) -> Result<Value> {
    if req.action == "attachment.read" {
        return super::attachments::execute_tool(req).await;
    }
    if req.action.starts_with("image.") {
        return super::models::execute_tool(req).await;
    }
    if req.action.starts_with("secret.") {
        return super::vault::execute_tool(req).await;
    }
    if req.action.starts_with("connector.") {
        return super::connectors::execute_tool(req).await;
    }
    Err(CoreError::Invalid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use core_domain::{
        access::{Grant, GrantVerifier, Principal, Session, Verification},
        domains::attachments::{Authorization, Record, References, Snapshot, Tool, upload},
        ports::Authorize,
    };
    use core_store::{
        Store, WriteTx,
        domains::vault::Decision,
        postgres::{
            PgRead, PgWrite,
            fixture::{Database, call, isolated},
        },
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
            "POST /tools".into(),
            "/tools",
        )
        .unwrap();
        let proof = key.sign(&env).unwrap();
        TestGrant {
            wid,
            principal,
            session: session.map(str::to_owned),
        }
        .check(proof.signed(), "POST", RouteId("/tools"), &call())
        .await
        .unwrap()
    }

    struct RealAttachRefs;
    impl Authorization for RealAttachRefs {
        fn recheck<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a Call,
        ) -> core_domain::domains::sync_push::Pending<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    impl References<PgRead, PgWrite> for RealAttachRefs {
        fn visible<'a>(
            &'a self,
            tx: &'a mut PgRead,
            row: &'a Record,
            bot: Option<&'a str>,
        ) -> core_domain::domains::sync_push::Pending<'a, bool> {
            Box::pin(super::super::attachments::visible(tx, row, bot))
        }
        fn retained<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            row: &'a Record,
        ) -> core_domain::domains::sync_push::Pending<'a, bool> {
            Box::pin(super::super::attachments::retained(tx, row))
        }
        fn cli_bytes<'a>(
            &'a self,
            tx: &'a mut PgWrite,
        ) -> core_domain::domains::sync_push::Pending<'a, i64> {
            Box::pin(tx.cli_bytes())
        }
        fn cli_object<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            key: &'a str,
        ) -> core_domain::domains::sync_push::Pending<'a, bool> {
            Box::pin(tx.cli_object(key))
        }
        fn tool<'a>(
            &'a self,
            tx: &'a mut PgRead,
            id: &'a str,
        ) -> core_domain::domains::sync_push::Pending<'a, Option<Tool>> {
            Box::pin(super::super::attachments::tool(tx, id))
        }
        fn snapshot<'a>(
            &'a self,
            tx: &'a mut PgRead,
            bot: Option<&'a str>,
            path: &'a str,
        ) -> core_domain::domains::sync_push::Pending<'a, Option<Snapshot>> {
            Box::pin(super::super::attachments::snapshot(tx, bot, path))
        }
    }

    fn build_state(store: PgStore, root: &[u8; 32]) -> http::AppState {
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
        let refs = Arc::new(RealAttachRefs);
        let files = domains::attachments::Files {
            key: WorkspaceCipher::from_root(root, None).unwrap(),
            objects: None,
            root: None,
            auth: refs.clone(),
            references: refs,
        };
        let vault = VaultKey::from_root(root, None).unwrap();
        http::AppState::new(
            CancellationToken::new(),
            http::Config {
                core_id: "core".into(),
                now: std::time::SystemTime::now,
            },
            store,
            Arc::new(NoAuth),
        )
        .with_service(files)
        .with_service(vault)
    }

    #[tokio::test]
    async fn secret_attachment_image_and_connector_tools_enforce_contracts() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = ctx_for(db.wid, Principal::Job("workspace".into()), None).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let root = [11u8; 32];
            let state = build_state(store.clone(), &root);
            let cipher = WorkspaceCipher::from_root(&root, None).unwrap();
            let vault_key = VaultKey::from_root(&root, None).unwrap();
            let api_key = cipher.encrypt("fixture-model-key").unwrap();

            db.seed(
                &store,
                &job,
                &fence,
                &format!(
                    "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                     INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                     INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status)
                         VALUES(app.current_wid(),'b1','personal','local-owner','Helper','active');
                     INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,title,status,created_at)
                         VALUES(app.current_wid(),'c-priv','b1','local-owner','personal','Private','open',1),
                               (app.current_wid(),'c-ext','b1','local-owner','personal','Feishu','open',1);
                     INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,authorized_session_id)
                         VALUES(app.current_wid(),'t-priv','b1','local-owner','c-priv','running',1,1,9999999999999,'sess-1'),
                               (app.current_wid(),'t-ext','b1','local-owner','c-ext','running',1,1,9999999999999,'sess-1');
                     INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,task_id,created_at,state,conversation_id)
                         VALUES(app.current_wid(),'app1','chat1','m1','p2p','u1','t-ext',1,'routed','c-ext');
                     INSERT INTO app.secrets(wid,id,ciphertext) VALUES(app.current_wid(),'model:c1','{api_key}');
                     INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,enabled,is_default,version)
                         VALUES(app.current_wid(),'c1','personal','local-owner','OpenAI','openai','https://example.invalid','model:c1','gpt-test','active',1,true,true,1);
                     INSERT INTO app.image_model_selections(wid,provider,endpoint,models_json,version)
                         VALUES(app.current_wid(),'openai','https://example.invalid','[\"gpt-image-1\"]',1);
                     INSERT INTO app.personal_connectors(wid,id,name,url,transport,provider,account,kind,enabled,version,credential,tools_json,created_at)
                         VALUES(app.current_wid(),'gh1','GitHub','https://api.github.com','http','github','octo','mcp',1,2,'enc','[{{\"name\":\"monitor.list\"}},{{\"name\":\"monitor.deliveries\"}},{{\"name\":\"github.issue.list\"}}]',1),
                               (app.current_wid(),'mcp1','Demo MCP','https://mcp.invalid','http','mcp',NULL,'mcp',1,1,NULL,'[{{\"name\":\"echo\"}}]',1);
                     INSERT INTO app.personal_connector_monitors(wid,id,connector_id,bot_id,name,repos_json,ci_mode,muted_repos_json,ignore_branches_json,delivery,enabled,interval_seconds,created_at)
                         VALUES(app.current_wid(),'mon1','gh1','b1','Watch','[\"org/repo\"]','mine','[]','[]','notify',1,300,1);
                     INSERT INTO app.personal_connector_deliveries(wid,monitor_id,fingerprint,kind,summary,delivered_at)
                         VALUES(app.current_wid(),'mon1','fp1','pr','PR #1',100);"
                ),
            )
            .await;

            // 1. Secret tools: create -> submit -> list/reveal (never leaks plaintext) -> external channel blocked -> rename -> delete.
            let c = call();
            let req_args = json!({
                "scene": "Demo Service",
                "fields": [{"key": "api_key", "label": "API Key", "type": "password"}],
            });
            let requested = execute(&ToolCall {
                state: &state,
                ctx: &job,
                fence: &fence,
                call: &c,
                bot: "b1",
                conversation: "c-priv",
                task: "t-priv",
                call_id: "call-sec-req",
                action: "secret.request",
                args: &req_args,
            })
            .await
            .unwrap();
            let rid = requested["requestId"].as_str().unwrap().to_owned();
            assert_eq!(requested["status"], "pending");

            // External channel blocks secret.request and secret.reveal.
            let blocked = execute(&ToolCall {
                state: &state,
                ctx: &job,
                fence: &fence,
                call: &c,
                bot: "b1",
                conversation: "c-ext",
                task: "t-ext",
                call_id: "call-sec-ext",
                action: "secret.request",
                args: &req_args,
            })
            .await
            .unwrap();
            assert_eq!(blocked, json!({"blocked": "external_channel"}));

            let mut tx = store.write(&job, &fence).await.unwrap();
            let submitted = tx
                .vault_decide(
                    &vault_key,
                    &rid,
                    Decision::Submit,
                    &json!({"values": {"api_key": "fixture-super-secret-value"}}),
                    "sess-1",
                    None,
                )
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let secret_id = submitted["itemId"].as_str().unwrap().to_owned();

            // secret.list and secret.reveal MUST NEVER contain plaintext!
            let listed = execute(&ToolCall {
                state: &state,
                ctx: &job,
                fence: &fence,
                call: &c,
                bot: "b1",
                conversation: "c-priv",
                task: "t-priv",
                call_id: "call-sec-list",
                action: "secret.list",
                args: &json!({}),
            })
            .await
            .unwrap();
            assert!(!listed.to_string().contains("fixture-super-secret-value"));
            assert_eq!(listed["items"][0]["id"], secret_id);

            let reveal_args = json!({"secretId": secret_id});
            let revealed = execute(&ToolCall {
                state: &state,
                ctx: &job,
                fence: &fence,
                call: &c,
                bot: "b1",
                conversation: "c-priv",
                task: "t-priv",
                call_id: "call-sec-reveal",
                action: "secret.reveal",
                args: &reveal_args,
            })
            .await
            .unwrap();
            assert_eq!(revealed["status"], "pending");
            assert!(!revealed.to_string().contains("fixture-super-secret-value"));

            let reveal_blocked = execute(&ToolCall {
                state: &state,
                ctx: &job,
                fence: &fence,
                call: &c,
                bot: "b1",
                conversation: "c-ext",
                task: "t-ext",
                call_id: "call-sec-reveal-ext",
                action: "secret.reveal",
                args: &reveal_args,
            })
            .await
            .unwrap();
            assert_eq!(reveal_blocked, json!({"blocked": "external_channel"}));

            // 2. attachment.read redacts stored vault secrets from text attachments and denies forgotten ones.
            let files_key = WorkspaceCipher::from_root(&root, None).unwrap();
            let text_up = upload(
                &json!({
                    "botId": "b1",
                    "name": "note.txt",
                    "data": STANDARD.encode("token=fixture-super-secret-value ok"),
                }),
                &files_key,
            )
            .unwrap();
            let text_id = text_up.file.id.clone();
            let mut tx = store.write(&job, &fence).await.unwrap();
            tx.save_attachment(text_up, "sess-1", 0, None).await.unwrap();
            let msg_id = tx
                .publish_chat(core_store::domains::conversations::Publication {
                    bot: "b1",
                    role: "user",
                    kind: "message",
                    content: &format!("[note.txt](/api/attachments/{text_id})"),
                    source: "u-attach-1",
                    task: Some("t-priv"),
                    conversation: Some("c-priv"),
                    sender: None,
                })
                .await
                .unwrap();
            tx.bind_attachments(std::slice::from_ref(&text_id), "b1", "sess-1", &msg_id)
                .await
                .unwrap();
            tx.commit().await.unwrap();

            let read = execute(&ToolCall {
                state: &state,
                ctx: &job,
                fence: &fence,
                call: &c,
                bot: "b1",
                conversation: "c-priv",
                task: "t-priv",
                call_id: "call-att-read",
                action: "attachment.read",
                args: &json!({"attachmentId": text_id}),
            })
            .await
            .unwrap();
            assert_eq!(read["name"], "note.txt");
            assert_eq!(read["truncated"], false);
            assert!(!read["text"].as_str().unwrap().contains("fixture-super-secret-value"));

            // Rename & delete secret.
            let renamed = execute(&ToolCall {
                state: &state,
                ctx: &job,
                fence: &fence,
                call: &c,
                bot: "b1",
                conversation: "c-priv",
                task: "t-priv",
                call_id: "call-sec-rename",
                action: "secret.rename",
                args: &json!({"secretId": secret_id, "expectedVersion": 1, "scene": "Renamed Service"}),
            })
            .await
            .unwrap();
            assert_eq!(renamed["version"], 2);

            let deleted = execute(&ToolCall {
                state: &state,
                ctx: &job,
                fence: &fence,
                call: &c,
                bot: "b1",
                conversation: "c-priv",
                task: "t-priv",
                call_id: "call-sec-del",
                action: "secret.delete",
                args: &json!({"secretId": secret_id, "expectedVersion": 2}),
            })
            .await
            .unwrap();
            assert_eq!(deleted["deleted"], true);

            // 3. image.models lists configured openai image models.
            let models = execute(&ToolCall {
                state: &state,
                ctx: &job,
                fence: &fence,
                call: &c,
                bot: "b1",
                conversation: "c-priv",
                task: "t-priv",
                call_id: "call-img-models",
                action: "image.models",
                args: &json!({}),
            })
            .await
            .unwrap();
            assert_eq!(models["models"][0]["model"], "gpt-image-1");

            // 4. connector.list / connector.tools / connector.call (version check, monitor reads, named 503 for MCP).
            let conns = execute(&ToolCall {
                state: &state,
                ctx: &job,
                fence: &fence,
                call: &c,
                bot: "b1",
                conversation: "c-priv",
                task: "t-priv",
                call_id: "call-conn-list",
                action: "connector.list",
                args: &json!({}),
            })
            .await
            .unwrap();
            assert_eq!(conns["connectors"].as_array().unwrap().len(), 2);

            let tools = execute(&ToolCall {
                state: &state,
                ctx: &job,
                fence: &fence,
                call: &c,
                bot: "b1",
                conversation: "c-priv",
                task: "t-priv",
                call_id: "call-conn-tools",
                action: "connector.tools",
                args: &json!({"connectorId": "gh1"}),
            })
            .await
            .unwrap();
            assert_eq!(tools["connectorVersion"], 2);
            assert!(tools["productCapabilities"].is_array());

            let mon_list = execute(&ToolCall {
                state: &state,
                ctx: &job,
                fence: &fence,
                call: &c,
                bot: "b1",
                conversation: "c-priv",
                task: "t-priv",
                call_id: "call-mon-list",
                action: "connector.call",
                args: &json!({
                    "connectorId": "gh1",
                    "connectorVersion": 2,
                    "tool": "monitor.list",
                    "parameters": {"repo": "org/repo"},
                }),
            })
            .await
            .unwrap();
            assert_eq!(mon_list["structured"]["monitors"][0]["id"], "mon1");

            let mon_del = execute(&ToolCall {
                state: &state,
                ctx: &job,
                fence: &fence,
                call: &c,
                bot: "b1",
                conversation: "c-priv",
                task: "t-priv",
                call_id: "call-mon-del",
                action: "connector.call",
                args: &json!({
                    "connectorId": "gh1",
                    "connectorVersion": 2,
                    "tool": "monitor.deliveries",
                    "parameters": {"monitorId": "mon1"},
                }),
            })
            .await
            .unwrap();
            assert_eq!(mon_del["structured"]["deliveries"][0]["summary"], "PR #1");

            // Version mismatch rejected.
            let stale = execute(&ToolCall {
                state: &state,
                ctx: &job,
                fence: &fence,
                call: &c,
                bot: "b1",
                conversation: "c-priv",
                task: "t-priv",
                call_id: "call-conn-stale",
                action: "connector.call",
                args: &json!({
                    "connectorId": "gh1",
                    "connectorVersion": 1,
                    "tool": "monitor.list",
                }),
            })
            .await
            .unwrap_err();
            assert!(matches!(stale, CoreError::Legacy { status: 400, .. }));

            // Unimplemented MCP tools/call fails closed with named 503.
            let mcp_err = execute(&ToolCall {
                state: &state,
                ctx: &job,
                fence: &fence,
                call: &c,
                bot: "b1",
                conversation: "c-priv",
                task: "t-priv",
                call_id: "call-mcp",
                action: "connector.call",
                args: &json!({
                    "connectorId": "mcp1",
                    "connectorVersion": 1,
                    "tool": "echo",
                }),
            })
            .await
            .unwrap_err();
            assert!(matches!(
                mcp_err,
                CoreError::Legacy {
                    status: 503,
                    code: Some("domain_unavailable"),
                    ..
                }
            ));

            let leaked: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.message WHERE wid=$1 AND content LIKE '%fixture-super-secret-value%'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(leaked, 0);
        })
        .await;
    }
}
