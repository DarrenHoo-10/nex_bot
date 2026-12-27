use super::*;
use core_domain::domains::vault;
use core_store::domains::{
    conversations::Publication,
    vault::{Audit, Edit},
};

pub(super) const ENTRIES: &[Entry] = &[
    local("secret.list", Task, Direct, run),
    local("secret.request", Task, Direct, run),
    local("secret.reveal", Task, Direct, run),
    local("secret.rename", Task, Direct, run),
    local("secret.delete", Task, ToolGate::Standard, run),
];

/// Runs `secret.*` inside the caller's locked transaction.
/// Plaintext secret values are never opened, logged, published to chat, or returned.
fn run<'a>(w: &'a Workspace, tx: &'a mut PgWrite, c: ToolContext<'a>) -> Pending<'a, Value> {
    Box::pin(async move {
        let op = c.operation;
        let args = json!(op.args);
        let actor = format!("bot:{}", c.bot);
        match op.action.as_str() {
            "secret.list" => {
                let query = args["query"].as_str().unwrap_or("");
                let mut list = tx.vault_list(query).await?;
                Ok(json!({"items": list["items"].take()}))
            }
            "secret.request" => {
                if tx
                    .is_external_channel_task(&op.task, &c.conversation)
                    .await?
                {
                    return Ok(json!({"blocked": "external_channel"}));
                }
                let mut payload = json!({
                    "conversationId": c.conversation,
                    "toolCallId": op.call_id,
                });
                if let Some(id) = args.get("secretId").filter(|v| !v.is_null()) {
                    payload["itemId"] = id.clone();
                }
                if let Some(scene) = args.get("scene") {
                    payload["scene"] = scene.clone();
                }
                if let Some(fields) = args.get("fields").filter(|v| !v.is_null()) {
                    payload["form"] = json!({"fields": fields});
                }
                if let Some(ver) = args.get("expectedVersion").filter(|v| !v.is_null()) {
                    payload["expectedVersion"] = ver.clone();
                }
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
                        bot: &c.bot,
                        role: "assistant",
                        kind: "message",
                        content: &content,
                        source: &source,
                        task: Some(&op.task),
                        conversation: Some(&c.conversation),
                        sender: None,
                    })
                    .await?;
                tx.vault_attach(&rid, Some(&message_id), None).await?;
                Ok(json!({
                    "requestId": rid,
                    "status": "pending",
                    "scene": scene,
                    "update": update,
                }))
            }
            "secret.reveal" => {
                if tx
                    .is_external_channel_task(&op.task, &c.conversation)
                    .await?
                {
                    return Ok(json!({"blocked": "external_channel"}));
                }
                let secret_id = vault::item_id(args["secretId"].as_str().unwrap_or(""))?;
                let created = tx
                    .vault_issue(
                        &actor,
                        true,
                        &json!({
                            "itemId": secret_id,
                            "conversationId": c.conversation,
                            "toolCallId": op.call_id,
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
                        bot: &c.bot,
                        role: "assistant",
                        kind: "message",
                        content: &content,
                        source: &source,
                        task: Some(&op.task),
                        conversation: Some(&c.conversation),
                        sender: None,
                    })
                    .await?;
                tx.vault_attach(&rid, Some(&message_id), None).await?;
                Ok(json!({
                    "requestId": rid,
                    "status": "pending",
                    "scene": scene,
                }))
            }
            "secret.rename" => {
                let id = args["secretId"].as_str().unwrap_or("");
                let item = tx
                    .vault_edit(
                        &w.vault,
                        id,
                        Edit::Rename,
                        &args,
                        &Audit::app(&actor, Some(&op.call_id)),
                    )
                    .await?;
                Ok(json!({"id": item["id"], "scene": item["scene"], "version": item["version"]}))
            }
            "secret.delete" => {
                let id = args["secretId"].as_str().unwrap_or("");
                vault::version(&args["expectedVersion"])?;
                let item = tx
                    .vault_edit(
                        &w.vault,
                        id,
                        Edit::Delete,
                        &args,
                        &Audit::app(&actor, Some(&op.call_id)),
                    )
                    .await?;
                Ok(json!({"deleted": true, "id": item["id"], "version": item["version"]}))
            }
            _ => Err(CoreError::Invalid),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::{
        access::{Grant, GrantVerifier, Principal, Verification},
        ports::Authorize,
    };
    use core_store::{
        Store, WriteTx,
        domains::vault::Decision,
        postgres::fixture::{Database, call, isolated},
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

    fn test_workspace(root: &[u8; 32]) -> Workspace {
        struct NoBots;
        impl core_domain::domains::bots::AttachmentStatus<PgWrite> for NoBots {
            fn attachment_status<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, core_domain::domains::bots::AttachmentState> { Box::pin(async { Err(CoreError::MissingService) }) }
        }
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
        Workspace {
            bots: Arc::new(NoBots),
            tools: Arc::new(Registry::new().unwrap()),
            origin: "http://127.0.0.1:8799".into(),
            devices: Default::default(),
            public_core: "core".into(),
            workspace_core: "personal".into(),
            cipher: Arc::new(WorkspaceCipher::from_root(root, None).unwrap()),
            vault: Arc::new(VaultKey::from_root(root, None).unwrap()),
            zone: "Asia/Shanghai".into(),
        }
    }

    fn op(call_id: &str, task: &str, action: &str, args: Value) -> Operation {
        Operation {
            call_id: call_id.into(),
            task: task.into(),
            action: action.into(),
            args: args.as_object().cloned().unwrap(),
            hash: "a".repeat(64),
            target: "b1".into(),
            version: 1,
        }
    }

    #[tokio::test]
    async fn secret_tools_block_external_channels_and_never_leak_plaintext() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = job_ctx(db.wid).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let root = [12u8; 32];
            let ws = test_workspace(&root);
            let reg = Registry::new().unwrap();
            assert_eq!(reg.rule("secret.delete").unwrap().gate, ToolGate::Standard);

            db.seed(
                &store,
                &job,
                &fence,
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
                     VALUES(app.current_wid(),'app1','chat1','m1','p2p','u1','t-ext',1,'routed','c-ext');",
            )
            .await;

            let req_op = op(
                "c1",
                "t-priv",
                "secret.request",
                json!({
                    "action": "secret.request",
                    "scene": "Demo Service",
                    "fields": [{"key": "api_key", "label": "API Key", "type": "password"}],
                }),
            );
            let mut tx = store.write(&job, &fence).await.unwrap();
            let requested = reg
                .local(
                    &ws,
                    &mut tx,
                    ToolContext {
                        operation: &req_op,
                        bot: "b1".into(),
                        conversation: "c-priv".into(),
                        session: "sess-1".into(),
                        private: true,
                    },
                )
                .await
                .unwrap()
                .unwrap();
            let rid = requested.result["requestId"].as_str().unwrap().to_owned();

            let ext_op = op(
                "c2",
                "t-ext",
                "secret.request",
                json!({
                    "action": "secret.request",
                    "scene": "Blocked",
                    "fields": [{"key": "k", "label": "Key", "type": "password"}],
                }),
            );
            let blocked = reg
                .local(
                    &ws,
                    &mut tx,
                    ToolContext {
                        operation: &ext_op,
                        bot: "b1".into(),
                        conversation: "c-ext".into(),
                        session: "sess-1".into(),
                        private: false,
                    },
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(blocked.result, json!({"blocked": "external_channel"}));

            let submitted = tx
                .vault_decide(
                    &ws.vault,
                    &rid,
                    Decision::Submit,
                    &json!({"values": {"api_key": "fixture-secret-plaintext"}}),
                    "sess-1",
                    None,
                )
                .await
                .unwrap();
            let sid = submitted["itemId"].as_str().unwrap().to_owned();

            let reveal_op = op(
                "c3",
                "t-priv",
                "secret.reveal",
                json!({"action": "secret.reveal", "secretId": sid}),
            );
            let revealed = reg
                .local(
                    &ws,
                    &mut tx,
                    ToolContext {
                        operation: &reveal_op,
                        bot: "b1".into(),
                        conversation: "c-priv".into(),
                        session: "sess-1".into(),
                        private: true,
                    },
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(revealed.result["status"], "pending");
            assert!(!revealed.result.to_string().contains("fixture-secret-plaintext"));

            let list_op = op("c4", "t-priv", "secret.list", json!({"action": "secret.list"}));
            let listed = reg
                .local(
                    &ws,
                    &mut tx,
                    ToolContext {
                        operation: &list_op,
                        bot: "b1".into(),
                        conversation: "c-priv".into(),
                        session: "sess-1".into(),
                        private: true,
                    },
                )
                .await
                .unwrap()
                .unwrap();
            assert!(!listed.result.to_string().contains("fixture-secret-plaintext"));

            let rename_op = op(
                "c5",
                "t-priv",
                "secret.rename",
                json!({"action": "secret.rename", "secretId": sid, "expectedVersion": 1, "scene": "Renamed"}),
            );
            let renamed = reg
                .local(
                    &ws,
                    &mut tx,
                    ToolContext {
                        operation: &rename_op,
                        bot: "b1".into(),
                        conversation: "c-priv".into(),
                        session: "sess-1".into(),
                        private: true,
                    },
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(renamed.result["version"], 2);

            let del_op = op(
                "c6",
                "t-priv",
                "secret.delete",
                json!({"action": "secret.delete", "secretId": sid, "expectedVersion": 2}),
            );
            let deleted = reg
                .local(
                    &ws,
                    &mut tx,
                    ToolContext {
                        operation: &del_op,
                        bot: "b1".into(),
                        conversation: "c-priv".into(),
                        session: "sess-1".into(),
                        private: true,
                    },
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(deleted.result["deleted"], true);
            tx.commit().await.unwrap();

            let leaked: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.message WHERE wid=$1 AND content LIKE '%fixture-secret-plaintext%'",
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
