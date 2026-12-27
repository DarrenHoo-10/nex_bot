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
        use core_domain::domains::runtime::source::Source;
        let op = c.operation;
        let args = json!(op.args);
        let actor = format!("bot:{}", c.bot);
        let caller = tx.tool_caller(&op.task).await?;
        if !caller.source.allows(op.action.as_str()) {
            if matches!(op.action.as_str(), "secret.request" | "secret.reveal")
                && matches!(
                    caller.source,
                    Source::PublicTopic
                        | Source::ChannelOwner
                        | Source::ChannelOther
                        | Source::ExternalBot
                )
            {
                return Ok(json!({"blocked": "external_channel"}));
            }
            return Err(CoreError::Forbidden);
        }
        match op.action.as_str() {
            "secret.list" => {
                let query = args["query"].as_str().unwrap_or("");
                let mut list = tx.vault_list(query).await?;
                Ok(json!({"items": list["items"].take()}))
            }
            "secret.request" => {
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
                let status = created["status"].as_str().unwrap_or("pending").to_owned();
                let scene = created["card"]["scene"]
                    .as_str()
                    .ok_or(CoreError::Internal)?
                    .to_owned();
                let update = created["card"]["update"].clone();
                let reused = created["reused"] == true;
                let reusable = created["reusable"] != false;
                let attached = created["attached"] == true;
                if status == "pending" && reusable && (!reused || !attached) {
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
                }
                Ok(json!({
                    "requestId": rid,
                    "status": status,
                    "scene": scene,
                    "update": update,
                }))
            }
            "secret.reveal" => {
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
                let status = created["status"].as_str().unwrap_or("pending").to_owned();
                let scene = created["card"]["scene"]
                    .as_str()
                    .ok_or(CoreError::Internal)?
                    .to_owned();
                let reused = created["reused"] == true;
                let reusable = created["reusable"] != false;
                let attached = created["attached"] == true;
                if status == "pending" && reusable && (!reused || !attached) {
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
                }
                Ok(json!({
                    "requestId": rid,
                    "status": status,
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
            fn attachment_status<'a>(
                &'a self,
                _: &'a mut PgWrite,
                _: &'a str,
                _: &'a str,
            ) -> Pending<'a, core_domain::domains::bots::AttachmentState> {
                Box::pin(async { Err(CoreError::MissingService) })
            }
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
            allowed_private_model_hosts: vec![],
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
                 INSERT INTO app.runtime_sessions(wid,id,conversation_id,bot_id,owner_user_id,workspace_id,storage_key,sdk_version,format_version,status,created_at)
                     VALUES(app.current_wid(),'rs1','c-priv','b1','local-owner','personal','k1','1','1','active',1);
                 INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at)
                     VALUES(app.current_wid(),'run1','t-priv','personal','local-owner','c-priv','b1','rs1',1,'w1','mc1',1,'gpt-test','active',1,NULL);
                 INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at,delivery_run) VALUES
                     (app.current_wid(),'c1','t-priv','run1','personal','local-owner','c-priv','b1','rs1','e1','p1','secret.request','1','connector','b1','{}','{}',repeat('a',64),'executing',1,'run1'),
                     (app.current_wid(),'c3','t-priv','run1','personal','local-owner','c-priv','b1','rs1','e2','p2','secret.reveal','1','connector','b1','{}','{}',repeat('b',64),'executing',1,'run1');
                 INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key)
                     VALUES(app.current_wid(),'t-priv','b1','owner','src-priv'),
                           (app.current_wid(),'t-ext','b1','owner','src-ext');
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
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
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
source: core_domain::domains::runtime::source::Source::ChannelOther,
public: true,
channel: Some("feishu"),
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
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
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
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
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
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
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
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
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

    #[tokio::test]
    async fn secret_request_and_reveal_are_idempotent_by_tool_call_id_and_block_group_and_finance()
    {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = job_ctx(db.wid).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let root = [19u8; 32];
            let ws = test_workspace(&root);
            let reg = Registry::new().unwrap();

            db.seed(
                &store,
                &job,
                &fence,
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                 INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status) VALUES
                     (app.current_wid(),'b1','personal','local-owner','Helper','active'),
                     (app.current_wid(),'b2','personal','local-owner','Other','active');
                 INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,title,status,created_at) VALUES
                     (app.current_wid(),'c-priv','b1','local-owner','personal','Private','open',1),
                     (app.current_wid(),'c-priv-2','b1','local-owner','personal','Private2','open',1),
                     (app.current_wid(),'c-group','b1','local-owner','personal','Group','open',1),
                     (app.current_wid(),'c-fin','b1','local-owner','personal','Finance','open',1);
                 INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at,lead_bot_id,dispatch_consent)
                     VALUES(app.current_wid(),'g1','grp','{}',1,0,0,1,'b1',0);
                 INSERT INTO app.group_roots(wid,id,used,stopped,session_id,fallback_used)
                     VALUES(app.current_wid(),'gr1',0,0,'sess-1',0);
                 INSERT INTO app.stock_finance_bindings(wid,instance_id,issuer,subject,grant_id,lease,expires_at,connector_id)
                     VALUES(app.current_wid(),'inst-1','https://issuer.example.com','sub-1','grant-1','lease',9999999999999,'fin1');
                 INSERT INTO app.stock_finance_sessions(wid,session_id,instance_id,grant_id,lease)
                     VALUES(app.current_wid(),'sess-fin','inst-1','grant-1','lease');
                 INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,authorized_session_id) VALUES
                     (app.current_wid(),'t-priv','b1','local-owner','c-priv','running',1,1,9999999999999,'sess-1'),
                     (app.current_wid(),'t-group','b1','local-owner','c-group','running',1,1,9999999999999,'sess-1'),
                     (app.current_wid(),'t-fin','b1','local-owner','c-fin','running',1,1,9999999999999,'sess-fin');
                 INSERT INTO app.runtime_sessions(wid,id,conversation_id,bot_id,owner_user_id,workspace_id,storage_key,sdk_version,format_version,status,created_at)
                     VALUES(app.current_wid(),'rs1','c-priv','b1','local-owner','personal','k1','1','1','active',1);
                 INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at)
                     VALUES(app.current_wid(),'run1','t-priv','personal','local-owner','c-priv','b1','rs1',1,'w1','mc1',1,'gpt-test','active',1,NULL);
                 INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at,delivery_run) VALUES
                     (app.current_wid(),'dup-req','t-priv','run1','personal','local-owner','c-priv','b1','rs1','e1','p1','secret.request','1','connector','b1','{}','{}',repeat('a',64),'executing',1,'run1'),
                     (app.current_wid(),'dup-rev','t-priv','run1','personal','local-owner','c-priv','b1','rs1','e2','p2','secret.reveal','1','connector','b1','{}','{}',repeat('b',64),'executing',1,'run1'),
                     (app.current_wid(),'dup-upd','t-priv','run1','personal','local-owner','c-priv','b1','rs1','e3','p3','secret.request','1','connector','b1','{}','{}',repeat('c',64),'executing',1,'run1');
                 INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key) VALUES
                     (app.current_wid(),'t-priv','b1','owner','src-priv'),
                     (app.current_wid(),'t-group','b1','owner','src-group'),
                     (app.current_wid(),'t-fin','b1','owner','src-fin');
                 INSERT INTO app.group_task_origins(wid,task_id,root_id,group_id,execution)
                     VALUES(app.current_wid(),'t-group','gr1','g1',1);",
            )
            .await;

            let req_op = op(
                "dup-req",
                "t-priv",
                "secret.request",
                json!({
                    "action": "secret.request",
                    "scene": "Idempotent Demo",
                    "fields": [{"key": "token", "label": "Token", "type": "password"}],
                }),
            );
            let mut tx = store.write(&job, &fence).await.unwrap();
            let first = reg
                .local(
                    &ws,
                    &mut tx,
                    ToolContext {
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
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
            let second = reg
                .local(
                    &ws,
                    &mut tx,
                    ToolContext {
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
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
            let rid = first.result["requestId"].as_str().unwrap().to_owned();
            assert_eq!(second.result["requestId"], rid);

            // P1-3: Reusing the same toolCallId with mismatched requester, conversation,
            // scene, fields, or kind must return InputMismatch.
            let diff_scene = op(
                "dup-req",
                "t-priv",
                "secret.request",
                json!({
                    "action": "secret.request",
                    "scene": "Different Scene",
                    "fields": [{"key": "token", "label": "Token", "type": "password"}],
                }),
            );
            let diff_fields = op(
                "dup-req",
                "t-priv",
                "secret.request",
                json!({
                    "action": "secret.request",
                    "scene": "Idempotent Demo",
                    "fields": [{"key": "other", "label": "Other", "type": "password"}],
                }),
            );
            assert_eq!(
                reg.local(
                    &ws,
                    &mut tx,
                    ToolContext {
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
                        operation: &diff_scene,
                        bot: "b1".into(),
                        conversation: "c-priv".into(),
                        session: "sess-1".into(),
                        private: true,
                    },
                )
                .await
                .err(),
                Some(CoreError::InputMismatch)
            );
            assert_eq!(
                reg.local(
                    &ws,
                    &mut tx,
                    ToolContext {
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
                        operation: &diff_fields,
                        bot: "b1".into(),
                        conversation: "c-priv".into(),
                        session: "sess-1".into(),
                        private: true,
                    },
                )
                .await
                .err(),
                Some(CoreError::InputMismatch)
            );
            assert_eq!(
                reg.local(
                    &ws,
                    &mut tx,
                    ToolContext {
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
                        operation: &req_op,
                        bot: "b2".into(),
                        conversation: "c-priv".into(),
                        session: "sess-1".into(),
                        private: true,
                    },
                )
                .await
                .err(),
                Some(CoreError::InputMismatch)
            );
            assert_eq!(
                reg.local(
                    &ws,
                    &mut tx,
                    ToolContext {
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
                        operation: &req_op,
                        bot: "b1".into(),
                        conversation: "c-priv-2".into(),
                        session: "sess-1".into(),
                        private: true,
                    },
                )
                .await
                .err(),
                Some(CoreError::InputMismatch)
            );

            let submitted = tx
                .vault_decide(
                    &ws.vault,
                    &rid,
                    Decision::Submit,
                    &json!({"values": {"token": "fixture-secret-idempotent-value"}}),
                    "sess-1",
                    None,
                )
                .await
                .unwrap();
            let sid = submitted["itemId"].as_str().unwrap().to_owned();

            // Reusing dup-req for a different kind (secret.reveal) returns InputMismatch.
            let wrong_kind = op(
                "dup-req",
                "t-priv",
                "secret.reveal",
                json!({"action": "secret.reveal", "secretId": sid}),
            );
            assert_eq!(
                reg.local(
                    &ws,
                    &mut tx,
                    ToolContext {
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
                        operation: &wrong_kind,
                        bot: "b1".into(),
                        conversation: "c-priv".into(),
                        session: "sess-1".into(),
                        private: true,
                    },
                )
                .await
                .err(),
                Some(CoreError::InputMismatch)
            );

            // Replaying a terminal (provided) card returns its current status and NEVER
            // republishes a chat message even if message_id was detached/cleared.
            tx.commit().await.unwrap();
            sqlx::query("UPDATE app.vault_requests SET message_id=NULL WHERE wid=$1 AND id=$2")
                .bind(db.wid)
                .bind(&rid)
                .execute(&db.admin)
                .await
                .unwrap();
            sqlx::query("DELETE FROM app.message WHERE wid=$1 AND source_key=$2")
                .bind(db.wid)
                .bind(format!("secret:{rid}"))
                .execute(&db.admin)
                .await
                .unwrap();
            let mut tx = store.write(&job, &fence).await.unwrap();
            let after_submit = reg
                .local(
                    &ws,
                    &mut tx,
                    ToolContext {
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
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
            assert_eq!(after_submit.result["requestId"], rid);
            assert_eq!(after_submit.result["status"], "provided");

            // Update card verifies item_id and expectedVersion on toolCallId hit.
            let upd_op = op(
                "dup-upd",
                "t-priv",
                "secret.request",
                json!({
                    "action": "secret.request",
                    "secretId": sid,
                    "expectedVersion": 1,
                }),
            );
            let upd1 = reg
                .local(
                    &ws,
                    &mut tx,
                    ToolContext {
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
                        operation: &upd_op,
                        bot: "b1".into(),
                        conversation: "c-priv".into(),
                        session: "sess-1".into(),
                        private: true,
                    },
                )
                .await
                .unwrap()
                .unwrap();
            let upd_bad_ver = op(
                "dup-upd",
                "t-priv",
                "secret.request",
                json!({
                    "action": "secret.request",
                    "secretId": sid,
                    "expectedVersion": 2,
                }),
            );
            assert_eq!(
                reg.local(
                    &ws,
                    &mut tx,
                    ToolContext {
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
                        operation: &upd_bad_ver,
                        bot: "b1".into(),
                        conversation: "c-priv".into(),
                        session: "sess-1".into(),
                        private: true,
                    },
                )
                .await
                .err(),
                Some(CoreError::InputMismatch)
            );
            let upd_bad_item = op(
                "dup-upd",
                "t-priv",
                "secret.request",
                json!({
                    "action": "secret.request",
                    "secretId": "00000000-0000-0000-0000-000000000000",
                    "expectedVersion": 1,
                }),
            );
            assert_eq!(
                reg.local(
                    &ws,
                    &mut tx,
                    ToolContext {
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
                        operation: &upd_bad_item,
                        bot: "b1".into(),
                        conversation: "c-priv".into(),
                        session: "sess-1".into(),
                        private: true,
                    },
                )
                .await
                .err(),
                Some(CoreError::InputMismatch)
            );
            assert!(upd1.result["requestId"].as_str().is_some());

            // Replaying secret.reveal with the same toolCallId returns the same card and never duplicates rows/messages.
            let rev_op = op(
                "dup-rev",
                "t-priv",
                "secret.reveal",
                json!({"action": "secret.reveal", "secretId": sid}),
            );
            let rev1 = reg
                .local(
                    &ws,
                    &mut tx,
                    ToolContext {
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
                        operation: &rev_op,
                        bot: "b1".into(),
                        conversation: "c-priv".into(),
                        session: "sess-1".into(),
                        private: true,
                    },
                )
                .await
                .unwrap()
                .unwrap();
            let rev2 = reg
                .local(
                    &ws,
                    &mut tx,
                    ToolContext {
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
                        operation: &rev_op,
                        bot: "b1".into(),
                        conversation: "c-priv".into(),
                        session: "sess-1".into(),
                        private: true,
                    },
                )
                .await
                .unwrap()
                .unwrap();
            let rev_id = rev1.result["requestId"].as_str().unwrap().to_owned();
            assert_eq!(rev2.result["requestId"], rev_id);
            assert!(!rev1.result.to_string().contains("fixture-secret-idempotent-value"));

            // Dismissing the reveal card and replaying returns status='dismissed' without republishing.
            tx.vault_decide(
                &ws.vault,
                &rev_id,
                Decision::Dismiss,
                &json!({}),
                "sess-1",
                None,
            )
            .await
            .unwrap();
            let rev_after = reg
                .local(
                    &ws,
                    &mut tx,
                    ToolContext {
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
                        operation: &rev_op,
                        bot: "b1".into(),
                        conversation: "c-priv".into(),
                        session: "sess-1".into(),
                        private: true,
                    },
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(rev_after.result["requestId"], rev_id);
            assert_eq!(rev_after.result["status"], "dismissed");

            // Native group and stock-finance tasks are forbidden for secret.request and secret.reveal.
            for (tid, cid) in [("t-group", "c-group"), ("t-fin", "c-fin")] {
                let grp_req = op(
                    &format!("blk-req-{tid}"),
                    tid,
                    "secret.request",
                    json!({
                        "action": "secret.request",
                        "scene": "Blocked",
                        "fields": [{"key": "k", "label": "K", "type": "password"}],
                    }),
                );
                let err = reg
                    .local(
                        &ws,
                        &mut tx,
                        ToolContext {
source: if tid=="t-group" { core_domain::domains::runtime::source::Source::Group } else { core_domain::domains::runtime::source::Source::Finance },
public: tid == "t-group",
channel: None,
                            operation: &grp_req,
                            bot: "b1".into(),
                            conversation: cid.into(),
                            session: "sess-1".into(),
                            private: false,
                        },
                    )
                    .await
                    .err()
                    .unwrap();
                assert_eq!(err, CoreError::Forbidden);

                let grp_rev = op(
                    &format!("blk-rev-{tid}"),
                    tid,
                    "secret.reveal",
                    json!({"action": "secret.reveal", "secretId": sid}),
                );
                let err = reg
                    .local(
                        &ws,
                        &mut tx,
                        ToolContext {
source: if tid=="t-group" { core_domain::domains::runtime::source::Source::Group } else { core_domain::domains::runtime::source::Source::Finance },
public: tid == "t-group",
channel: None,
                            operation: &grp_rev,
                            bot: "b1".into(),
                            conversation: cid.into(),
                            session: "sess-1".into(),
                            private: false,
                        },
                    )
                    .await
                    .err()
                    .unwrap();
                assert_eq!(err, CoreError::Forbidden);
            }
            tx.commit().await.unwrap();

            for (call_id, req_id, expected_msgs) in [
                ("dup-req", rid.as_str(), 0i64),
                ("dup-rev", rev_id.as_str(), 1i64),
            ] {
                let req_count: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM app.vault_requests WHERE wid=$1 AND tool_call_id=$2",
                )
                .bind(db.wid)
                .bind(call_id)
                .fetch_one(&db.admin)
                .await
                .unwrap();
                assert_eq!(req_count, 1, "vault_requests count for {call_id}");

                let msg_count: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM app.message WHERE wid=$1 AND source_key=$2",
                )
                .bind(db.wid)
                .bind(format!("secret:{req_id}"))
                .fetch_one(&db.admin)
                .await
                .unwrap();
                assert_eq!(msg_count, expected_msgs, "message count for {call_id}");
            }

            // Verify (wid, tool_call_id) unique index rejects duplicate newly created rows (with request_hash).
            let mut conn = db.admin.begin().await.unwrap();
            sqlx::query("SELECT set_config('app.wid', $1::text, true)")
                .bind(db.wid)
                .execute(&mut *conn)
                .await
                .unwrap();
            let dup_err = sqlx::query(
                "INSERT INTO app.vault_requests(wid,id,kind,scene,form_json,requester,tool_call_id,status,created_at,expires_at,request_hash)
                 VALUES($1,'dup-id','fill','x','{\"fields\":[]}'::jsonb,'bot:b1','dup-req','pending',1,9999999999999,'hash-dup')",
            )
            .bind(db.wid)
            .execute(&mut *conn)
            .await
            .expect_err("unique index on (wid, tool_call_id) must reject duplicate hashed rows");
            assert_eq!(
                dup_err.as_database_error().and_then(|e| e.code()).as_deref(),
                Some("23505")
            );
        })
        .await;
    }

    #[tokio::test]
    async fn vault_request_tool_call_index_excludes_empty_string_and_legacy_null_hash() {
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
                 INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,title,status,created_at)
                     VALUES(app.current_wid(),'c1','b1','local-owner','personal','Main','open',1);
                 INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,authorized_session_id)
                     VALUES(app.current_wid(),'t1','b1','local-owner','c1','running',1,1,9999999999999,'sess-1');
                 INSERT INTO app.runtime_sessions(wid,id,conversation_id,bot_id,owner_user_id,workspace_id,storage_key,sdk_version,format_version,status,created_at)
                     VALUES(app.current_wid(),'rs1','c1','b1','local-owner','personal','k1','1','1','active',1);
                 INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at)
                     VALUES(app.current_wid(),'run1','t1','personal','local-owner','c1','b1','rs1',1,'w1','mc1',1,'gpt-test','active',1,NULL);
                 INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at,delivery_run) VALUES
                     (app.current_wid(),'','t1','run1','personal','local-owner','c1','b1','rs1','e0','p0','secret.request','1','connector','b1','{}','{}',repeat('0',64),'executing',1,'run1'),
                     (app.current_wid(),'tc-legacy-dup','t1','run1','personal','local-owner','c1','b1','rs1','e1','p1','secret.request','1','connector','b1','{}','{}',repeat('1',64),'executing',1,'run1'),
                     (app.current_wid(),'tc-unique-1','t1','run1','personal','local-owner','c1','b1','rs1','e2','p2','secret.request','1','connector','b1','{}','{}',repeat('2',64),'executing',1,'run1');
                 INSERT INTO app.vault_requests(wid,id,kind,scene,form_json,requester,tool_call_id,status,created_at,expires_at,request_hash) VALUES
                     (app.current_wid(),'empty-1','fill','x','{\"fields\":[]}'::jsonb,'bot:b1','','pending',1,9999999999999,'h-e1'),
                     (app.current_wid(),'empty-2','fill','x','{\"fields\":[]}'::jsonb,'bot:b1','','pending',1,9999999999999,'h-e2'),
                     (app.current_wid(),'null-1','fill','x','{\"fields\":[]}'::jsonb,'bot:b1',NULL,'pending',1,9999999999999,'h-n1'),
                     (app.current_wid(),'null-2','fill','x','{\"fields\":[]}'::jsonb,'bot:b1',NULL,'pending',1,9999999999999,'h-n2'),
                     (app.current_wid(),'legacy-dup-1','fill','x','{\"fields\":[]}'::jsonb,'bot:b1','tc-legacy-dup','superseded',1,9999999999999,NULL),
                     (app.current_wid(),'legacy-dup-2','fill','x','{\"fields\":[]}'::jsonb,'bot:b1','tc-legacy-dup','provided',2,9999999999999,NULL),
                     (app.current_wid(),'real-1','fill','x','{\"fields\":[]}'::jsonb,'bot:b1','tc-unique-1','pending',1,9999999999999,'h-r1');",
            )
            .await;

            let mut conn = db.admin.begin().await.unwrap();
            sqlx::query("SELECT set_config('app.wid', $1::text, true)")
                .bind(db.wid)
                .execute(&mut *conn)
                .await
                .unwrap();
            let err = sqlx::query(
                "INSERT INTO app.vault_requests(wid,id,kind,scene,form_json,requester,tool_call_id,status,created_at,expires_at,request_hash)
                 VALUES($1,'real-2','fill','x','{\"fields\":[]}'::jsonb,'bot:b1','tc-unique-1','pending',1,9999999999999,'h-r2')",
            )
            .bind(db.wid)
            .execute(&mut *conn)
            .await
            .expect_err("duplicate non-empty tool_call_id with request_hash must violate vault_request_tool_call");
            assert_eq!(
                err.as_database_error().and_then(|e| e.code()).as_deref(),
                Some("23505")
            );
        })
        .await;
    }

    #[tokio::test]
    async fn vault_issue_request_hash_idempotency_and_legacy_rows() {
        isolated(|db: Database| async move {
            let store = db.store().await;
            let job = job_ctx(db.wid).await;
            let fence = job.claim(&store, &call()).await.unwrap();
            let root = [18u8; 32];
            let ws = test_workspace(&root);
            let reg = Registry::new().unwrap();

            db.seed(
                &store,
                &job,
                &fence,
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                 INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status)
                     VALUES(app.current_wid(),'b1','personal','local-owner','Helper','active');
                 INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq)
                     VALUES(app.current_wid(),'b1','local-owner',1);
                 INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,title,status,created_at)
                     VALUES(app.current_wid(),'c-priv','b1','local-owner','personal','Private','open',1);
                 INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,authorized_session_id)
                     VALUES(app.current_wid(),'t-priv','b1','local-owner','c-priv','running',1,1,9999999999999,'sess-1');
                 INSERT INTO app.runtime_sessions(wid,id,conversation_id,bot_id,owner_user_id,workspace_id,storage_key,sdk_version,format_version,status,created_at)
                     VALUES(app.current_wid(),'rs1','c-priv','b1','local-owner','personal','k1','1','1','active',1);
                 INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at)
                     VALUES(app.current_wid(),'run1','t-priv','personal','local-owner','c-priv','b1','rs1',1,'w1','mc1',1,'gpt-test','active',1,NULL);
                 INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at,delivery_run) VALUES
                     (app.current_wid(),'tc-legacy','t-priv','run1','personal','local-owner','c-priv','b1','rs1','e0','p0','secret.request','1','connector','b1','{}','{}',repeat('0',64),'executing',1,'run1'),
                     (app.current_wid(),'tc-create','t-priv','run1','personal','local-owner','c-priv','b1','rs1','e1','p1','secret.request','1','connector','b1','{}','{}',repeat('1',64),'executing',1,'run1'),
                     (app.current_wid(),'tc-upd-omit','t-priv','run1','personal','local-owner','c-priv','b1','rs1','e2','p2','secret.request','1','connector','b1','{}','{}',repeat('2',64),'executing',1,'run1'),
                     (app.current_wid(),'tc-upd-custom','t-priv','run1','personal','local-owner','c-priv','b1','rs1','e3','p3','secret.request','1','connector','b1','{}','{}',repeat('3',64),'executing',1,'run1'),
                     (app.current_wid(),'tc-cli','t-priv','run1','personal','local-owner','c-priv','b1','rs1','e4','p4','secret.request','1','connector','b1','{}','{}',repeat('4',64),'executing',1,'run1');
                 INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key)
                     VALUES(app.current_wid(),'t-priv','b1','owner','src-priv');
                 INSERT INTO app.vault_requests(wid,id,kind,scene,form_json,requester,conversation_id,tool_call_id,status,created_at,expires_at,request_hash)
                     VALUES(app.current_wid(),'legacy-req','fill','Legacy Imported','{\"fields\":[{\"key\":\"k\",\"label\":\"K\",\"type\":\"password\"}]}'::jsonb,'bot:b1','c-priv','tc-legacy','pending',1,9999999999999,NULL);",
            )
            .await;

            fn ctx(operation: &Operation) -> ToolContext<'_> {
                ToolContext {
source: core_domain::domains::runtime::source::Source::OwnerChat,
public: false,
channel: None,
                    operation,
                    bot: "b1".into(),
                    conversation: "c-priv".into(),
                    session: "sess-1".into(),
                    private: true,
                }
            }

            let mut tx = store.write(&job, &fence).await.unwrap();

            // 1. Create card -> submitted (provided, item_id backfilled, expected_version=NULL)
            //    -> retrying same toolCallId with secretId omitting scene/fields MUST fail InputMismatch.
            let create_op = op(
                "tc-create",
                "t-priv",
                "secret.request",
                json!({
                    "action": "secret.request",
                    "scene": "Hash Demo",
                    "fields": [{"key": "token", "label": "Token", "type": "password"}],
                }),
            );
            let created = reg
                .local(&ws, &mut tx, ctx(&create_op))
                .await
                .unwrap()
                .unwrap();
            let create_rid = created.result["requestId"].as_str().unwrap().to_owned();
            let submitted = tx
                .vault_decide(
                    &ws.vault,
                    &create_rid,
                    Decision::Submit,
                    &json!({"values": {"token": "fixture-hash-secret"}}),
                    "sess-1",
                    None,
                )
                .await
                .unwrap();
            let sid = submitted["itemId"].as_str().unwrap().to_owned();

            let switch_to_update = op(
                "tc-create",
                "t-priv",
                "secret.request",
                json!({
                    "action": "secret.request",
                    "secretId": sid,
                }),
            );
            assert_eq!(
                reg.local(&ws, &mut tx, ctx(&switch_to_update)).await.err(),
                Some(CoreError::InputMismatch)
            );

            // 2. Pending update card omitting scene/fields -> target item renamed while pending
            //    -> retrying with the SAME parameters MUST succeed (no false InputMismatch).
            let upd_omit = op(
                "tc-upd-omit",
                "t-priv",
                "secret.request",
                json!({
                    "action": "secret.request",
                    "secretId": sid,
                    "expectedVersion": 1,
                }),
            );
            let u1 = reg
                .local(&ws, &mut tx, ctx(&upd_omit))
                .await
                .unwrap()
                .unwrap();
            let u1_rid = u1.result["requestId"].as_str().unwrap().to_owned();
            tx.vault_edit(
                &ws.vault,
                &sid,
                Edit::Rename,
                &json!({"scene": "Renamed While Pending", "expectedVersion": 1}),
                &Audit::app("user:sess-1", None),
            )
            .await
            .unwrap();
            let u2 = reg
                .local(&ws, &mut tx, ctx(&upd_omit))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(u2.result["requestId"], u1_rid);
            assert_eq!(u2.result["status"], "pending");

            // 3. Update card with custom scene/fields -> dismissed & target soft-deleted
            //    -> retrying with omitted scene/fields MUST fail InputMismatch.
            let upd_custom = op(
                "tc-upd-custom",
                "t-priv",
                "secret.request",
                json!({
                    "action": "secret.request",
                    "secretId": sid,
                    "scene": "Custom Update Scene",
                    "fields": [{"key": "token", "label": "New Token", "type": "password"}],
                    "expectedVersion": 2,
                }),
            );
            let uc = reg
                .local(&ws, &mut tx, ctx(&upd_custom))
                .await
                .unwrap()
                .unwrap();
            let uc_rid = uc.result["requestId"].as_str().unwrap().to_owned();
            tx.vault_decide(&ws.vault, &uc_rid, Decision::Dismiss, &json!({}), "sess-1", None)
                .await
                .unwrap();
            tx.vault_edit(
                &ws.vault,
                &sid,
                Edit::Delete,
                &json!({"expectedVersion": 2}),
                &Audit::app("user:sess-1", None),
            )
            .await
            .unwrap();
            let upd_custom_omit = op(
                "tc-upd-custom",
                "t-priv",
                "secret.request",
                json!({
                    "action": "secret.request",
                    "secretId": sid,
                    "expectedVersion": 2,
                }),
            );
            assert_eq!(
                reg.local(&ws, &mut tx, ctx(&upd_custom_omit)).await.err(),
                Some(CoreError::InputMismatch)
            );
            let uc_replay = reg
                .local(&ws, &mut tx, ctx(&upd_custom))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(uc_replay.result["requestId"], uc_rid);
            assert_eq!(uc_replay.result["status"], "dismissed");

            // 4. cliRequestId is included in request_hash.
            let cli_payload = json!({
                "scene": "CLI Hash",
                "form": {"fields": [{"key": "k", "label": "K", "type": "password"}]},
                "cliRequestId": "cli-1",
                "toolCallId": "tc-cli",
            });
            let c1 = tx.vault_issue("cli:dev1:s1", false, &cli_payload).await.unwrap();
            let c2 = tx.vault_issue("cli:dev1:s1", false, &cli_payload).await.unwrap();
            assert_eq!(c1["requestId"], c2["requestId"]);
            assert_eq!(
                tx.vault_issue(
                    "cli:dev1:s1",
                    false,
                    &json!({
                        "scene": "CLI Hash",
                        "form": {"fields": [{"key": "k", "label": "K", "type": "password"}]},
                        "cliRequestId": "cli-2",
                        "toolCallId": "tc-cli",
                    }),
                )
                .await
                .err(),
                Some(CoreError::InputMismatch)
            );

            // 5. Legacy imported row without request_hash returns current status and NEVER
            //    republishes a chat message even though status='pending' and message_id IS NULL.
            let legacy_op = op(
                "tc-legacy",
                "t-priv",
                "secret.request",
                json!({
                    "action": "secret.request",
                    "scene": "Different Scene On Retry",
                    "fields": [{"key": "other", "label": "Other", "type": "password"}],
                }),
            );
            let legacy_res = reg
                .local(&ws, &mut tx, ctx(&legacy_op))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(legacy_res.result["requestId"], "legacy-req");
            assert_eq!(legacy_res.result["status"], "pending");
            tx.commit().await.unwrap();

            let legacy_msgs: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.message WHERE wid=$1 AND source_key='secret:legacy-req'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(legacy_msgs, 0);
            let legacy_msg_id: Option<String> = sqlx::query_scalar(
                "SELECT message_id FROM app.vault_requests WHERE wid=$1 AND id='legacy-req'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(legacy_msg_id, None);
        })
        .await;
    }
}
