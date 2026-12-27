use super::*;
use core_domain::domains::routines as routine;
impl routine::Runtime<PgWrite> for Partners {
    fn ensure<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, ()> {
        Box::pin(async move { tx.lock_bot(bot).await.map(|_| ()) })
    }
    fn start<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: routine::Work<'a>,
    ) -> Pending<'a, routine::Admission> {
        Box::pin(async { Err(CoreError::Invalid) })
    }
    fn evidence<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, routine::Evidence> {
        Box::pin(async { Err(CoreError::Invalid) })
    }
    fn cancel<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'static str) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Invalid) })
    }
    fn report<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Invalid) })
    }
    fn audit<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'static str,
        _: &'a str,
        _: Value,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn receipts_keep_only_scrubbed_messages_and_a_blocked_phase_revisits_after_dependencies() {
    isolated(retire_chat).await;
}
async fn retire_chat(db: Database) {
    use core_store::domains::conversations::{Publication, Submission, fixture::Local};
    use core_wire::domains::conversations::{History, Selection};
    memory::install(&db).await;
    let (state, ctx, fence, partners) = state(&db).await;
    let store = state.store().unwrap();
    let app = crate::http::router(&[ROUTES], state.clone());
    let bot = create(&app, "with history").await;
    let mut tx = store.write(&ctx, &fence).await.unwrap();
    tx.lock_workflow().await.unwrap();
    let incoming = tx
        .send_chat(
            Submission {
                bot: &bot,
                content: "sensitive input",
                client: "input",
                session: "owner",
                options: Default::default(),
                queued_model: None,
            },
            &Local,
        )
        .await
        .unwrap();
    let task = incoming.task_id.as_deref().unwrap();
    let room = &incoming.conversation_id;
    tx.change_bot_skill(
        &bot,
        "tool",
        &json!({"action":"skill.create","title":"sample","content":"sensitive tool"}),
    )
    .await
    .unwrap();
    tx.publish_chat(Publication {
        bot: &bot,
        role: "assistant",
        kind: "message",
        content: "sensitive reply",
        source: "reply",
        task: Some(task),
        conversation: Some(room),
        sender: None,
    })
    .await
    .unwrap();
    tx.configure_routine(partners.as_ref(),&json!({"botId":bot,"name":"daily","prompt":"sensitive routine","scheduleKind":"interval","intervalMinutes":5}),"UTC").await.unwrap();
    tx.commit().await.unwrap();
    db.seed(store,&ctx,&fence,&format!("
      INSERT INTO app.personal_connectors(wid,id,name,url,transport,kind,created_at)
        VALUES(app.current_wid(),'private','test','','http','feishu',1),(app.current_wid(),'shared','test','','http','feishu',1);
      INSERT INTO app.personal_feishu_apps(wid,connector_id,app_id,brand,app_secret,bot_id,created_at)
        VALUES(app.current_wid(),'private','private-app','feishu','fixture','{bot}',1);
      INSERT INTO app.feishu_shared_apps(wid,connector_id,app_id,brand,bot_id,created_at)
        VALUES(app.current_wid(),'shared','shared-app','feishu','{bot}',1);
      INSERT INTO app.feishu_reply_cursors VALUES(app.current_wid(),'{bot}',1);
      INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at)
        SELECT wid,'run','{task}',workspace_id,owner_user_id,conversation_id,bot_id,id,1,'worker','model',1,'a','ended',1,2 FROM app.runtime_sessions WHERE bot_id='{bot}';
      INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,result_json,result_hash,created_at)
        SELECT wid,'tool',task_id,id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,'assistant','call','skill.create','1','memory','target','[1]','[2]',repeat('a',64),'succeeded','[3]',repeat('b',64),1 FROM app.task_runs;
      INSERT INTO app.conversation_note_items(wid,conversation_id,id,seq,bot_id,kind,text,task_id,created_at,updated_at)
        VALUES(app.current_wid(),'{room}','note',1,'{bot}','fact','sensitive note','{task}',1,1);
      UPDATE app.tasks SET status='succeeded',ended_at=created_at+1 WHERE id='{task}';
      INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,deleted_ms)
        VALUES(app.current_wid(),'anchor','{bot}','local-owner',99,'user','message','anchor','[已遗忘]',1,2);")).await;
    db.seed(store, &ctx, &fence, &memory::seed(&bot)).await;
    memory::assert_visible(&db, true).await;
    let ticket = preview(&app, &bot, "delete").await;
    assert_eq!(ticket["counts"]["messages"], 2);
    let mut read = store.read(&ctx).await.unwrap();
    let visible = read
        .chat_messages(
            History {
                bot: bot.clone(),
                ..Default::default()
            },
            &Local,
        )
        .await
        .unwrap();
    assert_eq!(visible["messages"].as_array().unwrap().len(), 2);
    assert_eq!(
        read.search_chat("已遗忘", None, &Local).await.unwrap()["results"],
        json!([])
    );
    drop(read);
    let mut tx = store.write(&ctx, &fence).await.unwrap();
    assert!(
        tx.message_action(
            "export",
            Selection {
                bot_id: Some(bot.clone()),
                message_ids: vec!["anchor".into()],
                ..Default::default()
            },
            &Local
        )
        .await
        .is_err()
    );
    drop(tx);
    let mut writer = db.runtime.begin().await.unwrap();
    sqlx::query("SELECT set_config('app.wid',$1,true)")
        .bind(db.wid.to_string())
        .execute(&mut *writer)
        .await
        .unwrap();
    sqlx::query("SELECT control.bind_writer($1,1,$2,1)")
        .bind(db.cut)
        .bind(fence.owner_boot())
        .execute(&mut *writer)
        .await
        .unwrap();
    let blocked = sqlx::query("DELETE FROM app.message WHERE wid=$1 AND id=$2")
        .bind(db.wid)
        .bind(&incoming.message_id)
        .execute(&mut *writer)
        .await
        .unwrap_err();
    assert_eq!(
        blocked.as_database_error().unwrap().code().as_deref(),
        Some("23503")
    );
    writer.rollback().await.unwrap();
    // A separate dependency holds D07 for one pass after D08 has completed.
    sqlx::raw_sql("CREATE TABLE app.hold_input(wid uuid,id text,FOREIGN KEY(wid,id) REFERENCES app.conversation_inputs(wid,id));
        INSERT INTO app.hold_input SELECT wid,id FROM app.conversation_inputs").execute(&db.admin).await.unwrap();
    assert_eq!(execute(&app, &ticket, "erase").await.0, 202);
    let cleaners = domain_cleaners(&partners, true);
    let mut blocked = 0;
    for pass in 0..2 {
        for _ in 0..40 {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let Some(work) = tx.next_cleanup().await.unwrap() else {
                break;
            };
            match tx.clean_bot(&cleaners, &work).await {
                Ok(()) => {
                    tx.commit().await.unwrap();
                }
                Err(e) => {
                    assert_eq!(e, CoreError::Internal);
                    blocked += 1;
                    drop(tx);
                    let mut retry = store.write(&ctx, &fence).await.unwrap();
                    retry.retry_cleanup(&work).await.unwrap();
                    retry.commit().await.unwrap();
                }
            }
        }
        let op = store
            .read(&ctx)
            .await
            .unwrap()
            .bot_operation("erase", partners.as_ref())
            .await
            .unwrap();
        if pass == 0 {
            assert_eq!(op.status, "needs_retry");
            let deferred:Vec<String>=sqlx::query_scalar("SELECT deferred_steps FROM app.bot_lifecycle_operations WHERE id='erase' AND phase='references'").fetch_one(&db.admin).await.unwrap();
            assert_eq!(deferred, ["messages:0"]);
            sqlx::query("DELETE FROM app.hold_input")
                .execute(&db.admin)
                .await
                .unwrap();
            db.seed(
                store,
                &ctx,
                &fence,
                "UPDATE app.bot_lifecycle_operations SET retry_at=0 WHERE id='erase'",
            )
            .await;
        } else {
            assert_eq!(op.status, "completed");
        }
    }
    assert_eq!(blocked, 1);
    memory::assert_visible(&db, false).await;
    let clean:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.input_receipt r JOIN app.message m ON (m.wid,m.id)=(r.wid,r.message_id) WHERE m.content='[已遗忘]' AND m.deleted_ms IS NOT NULL)
        AND NOT EXISTS(SELECT FROM app.personal_feishu_apps) AND NOT EXISTS(SELECT FROM app.feishu_shared_apps)
        AND NOT EXISTS(SELECT FROM app.feishu_reply_cursors) AND NOT EXISTS(SELECT FROM app.personal_connectors WHERE kind='feishu')
        AND (SELECT count(*) FROM app.feishu_cleanup WHERE app_id IN ('private-app','shared-app'))=2
        AND NOT EXISTS(SELECT FROM app.chat_visible) AND NOT EXISTS(SELECT FROM app.chat_inbox)
        AND NOT EXISTS(SELECT FROM app.conversation_note_items) AND NOT EXISTS(SELECT FROM app.bot_skills)
        AND NOT EXISTS(SELECT FROM app.transcript) AND NOT EXISTS(SELECT FROM app.conversation_inputs)
        AND EXISTS(SELECT FROM app.tool_calls WHERE result_json='null' AND arguments_json='{}')
        AND EXISTS(SELECT FROM app.agent_routines WHERE enabled=0 AND deleted_at IS NOT NULL)").fetch_one(&db.admin).await.unwrap();
    assert!(clean);
    let mut read = store.read(&ctx).await.unwrap();
    assert!(
        read.chat_messages(
            History {
                bot: bot.clone(),
                ..Default::default()
            },
            &Local
        )
        .await
        .is_err()
    );
    assert_eq!(
        read.search_chat("sensitive", None, &Local).await.unwrap()["results"],
        json!([])
    );
    assert!(read.transcript(room).await.is_err());
}

struct FreshBridge;
#[allow(unused_variables)]
impl core_domain::domains::runtime::TaskModels<PgWrite> for FreshBridge {
    fn task_model<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
        _: &'a Value,
    ) -> Pending<'a, core_domain::domains::runtime::TaskModel> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
}
#[allow(unused_variables)]
impl core_domain::domains::runtime::ToolResultMask<PgWrite> for FreshBridge {
    fn mask_result<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a mut core_wire::content::ToolResult,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}
impl<T> core_domain::domains::runtime::ToolRecheck<T> for FreshBridge {
    fn recheck<'a>(
        &'a self,
        _: &'a mut T,
        _: &'a core_domain::domains::runtime::Operation,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}
#[allow(unused_variables)]
impl core_domain::domains::runtime::Dependencies<PgWrite> for FreshBridge {
    fn run_options<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a core_domain::domains::runtime::Candidate,
    ) -> Pending<'a, core_domain::domains::runtime::RunOptions> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn permit<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a core_domain::domains::runtime::Run,
        _: core_wire::runner::v1::Purpose,
        _: &'a str,
        _: u32,
    ) -> Pending<'a, core_domain::domains::runtime::Permit> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn sanitize<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a core_domain::domains::runtime::Run,
        _: &'a mut core_domain::session::v1::Snapshot,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn visible<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a core_domain::domains::runtime::Run,
        text: &'a str,
    ) -> Pending<'a, String> {
        Box::pin(async move { Ok(text.into()) })
    }
    fn authorize<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a core_domain::domains::runtime::Run,
        _: &'a core_domain::domains::runtime::Intent,
    ) -> Pending<'a, core_domain::domains::runtime::Authorization> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn approval<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a core_domain::domains::runtime::Operation,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn dispatch<'a>(
        &'a self,
        _: &'a core_domain::domains::runtime::Operation,
        _: &'a Call,
    ) -> Pending<'a, core_domain::domains::runtime::Dispatch> {
        Box::pin(async { Ok(core_domain::domains::runtime::Dispatch::Unknown) })
    }
    fn media<'a>(
        &'a self,
        _: &'a core_domain::domains::runtime::Run,
        _: &'a str,
        _: u64,
        _: u32,
        _: &'a Call,
    ) -> Pending<'a, (String, bool)> {
        Box::pin(async { Err(CoreError::NotFound) })
    }
    fn context<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a core_domain::domains::runtime::Run,
        _: &'a [String],
    ) -> Pending<'a, core_wire::runner::v1::HandoverInfo> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn activate<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a core_domain::domains::runtime::Run,
        _: &'a core_wire::runner::v1::Compact,
        _: &'a str,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async { Ok(None) })
    }
    fn ended<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn retention<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
    ) -> Pending<'a, core_domain::domains::runtime::Retention> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
}
impl core_store::domains::runtime::bridge::Admission for FreshBridge {
    fn profile<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
    ) -> Pending<'a, Option<core_domain::domains::groups::Bot>> {
        Box::pin(async move {
            match tx.lock_bot(bot).await {
                Ok(profile) => Ok(Some(core_domain::domains::groups::Bot {
                    name: profile.name,
                    external: false,
                    ready: profile.status == "active",
                })),
                Err(_) => Ok(None),
            }
        })
    }
    fn available<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Ok(true) })
    }
}
impl<T> core_store::domains::runtime::bridge::JobFacts<T> for FreshBridge {
    fn job_state<'a>(
        &'a self,
        _: &'a mut T,
        _: &'a str,
        _: Option<&'a str>,
        _: Option<&'a str>,
    ) -> Pending<'a, (bool, bool, bool)> {
        Box::pin(async { Ok((false, false, false)) })
    }
}
#[allow(unused_variables)]
impl core_store::domains::runtime::bridge::Jobs for FreshBridge {
    fn recruit<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a Value,
        _: &'a str,
        _: &'a Value,
        _: &'a str,
    ) -> Pending<'a, (String, String)> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn release<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn free<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, Option<String>> {
        Box::pin(async { Ok(None) })
    }
    fn split_card<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async { Ok(None) })
    }
    fn device_hint<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, String> {
        Box::pin(async { Ok(String::new()) })
    }
}
#[allow(unused_variables)]
impl core_store::domains::runtime::bridge::GroupState for FreshBridge {
    fn membership<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
        _: Option<i64>,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn dispatch<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'static str,
        _: Value,
    ) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn erase<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: bool) -> Pending<'a, Vec<String>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn cleanup<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn public_prose(&self, content: &str) -> String {
        content.into()
    }
    fn mime(&self, _: &[u8]) -> Result<String> {
        Ok("text/plain".into())
    }
    fn read_file(&self, _: &str, _: &str, _: &str) -> Result<Value> {
        Err(CoreError::MissingService)
    }
}
#[allow(unused_variables)]
impl core_store::domains::runtime::bridge::TodoServices for FreshBridge {
    fn start_todo_job<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: core_domain::domains::todos::Run<'a>,
    ) -> Pending<'a, String> {
        Box::pin(async move {
            let bridge = fresh_bridge();
            tx.start_todo_job(&bridge, run).await
        })
    }
    fn stop_todo_job<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'static str,
    ) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn channel<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
    ) -> Pending<'a, Option<(Value, String)>> {
        Box::pin(async { Ok(None) })
    }
    fn propagate<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: Option<&'a core_domain::domains::todos::Tool<'a>>,
        _: &'a [String],
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn feishu<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a core_domain::domains::todos::Tool<'a>,
    ) -> Pending<'a, (Vec<String>, Vec<String>)> {
        Box::pin(async { Ok((vec![], vec![])) })
    }
}
fn fresh_bridge() -> core_store::domains::runtime::bridge::Bridge<FreshBridge> {
    core_store::domains::runtime::bridge::Bridge {
        chat: Arc::new(core_store::domains::conversations::fixture::Local),
        ports: Arc::new(FreshBridge),
        adjacent: FreshBridge,
    }
}

#[tokio::test]
async fn new_and_reset_bots_work_without_prior_chat_and_ensure_is_idempotent() {
    use core_domain::domains::{routines::Runtime as _, vault::VaultKey};
    use core_domain::legacy_crypto::WorkspaceCipher;
    use core_store::domains::{conversations::fixture::Local, groups::Services as GroupServices};

    isolated(|db| async move {
        let (state, ctx, fence, _) = state(&db).await;
        let store = state.store().unwrap();
        let app = crate::http::router(&[ROUTES], state.clone());
        let bridge = fresh_bridge();

        let exercise_without_chat = |bot: String, tag: &'static str| {
            let store = store.clone();
            let ctx = ctx.clone();
            let fence = fence.clone();
            let bridge = fresh_bridge();
            let cipher = WorkspaceCipher::from_workspace_key(&[12; 32]).unwrap();
            let vault_key = VaultKey::from_root(&[11; 32], None).unwrap();
            let admin = db.admin.clone();
            async move {
                let inbox_count: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM app.inbox WHERE bot_id=$1 AND owner_id='local-owner' AND workspace_id='personal'",
                )
                .bind(&bot)
                .fetch_one(&admin)
                .await
                .unwrap();
                assert_eq!(inbox_count, 1, "{tag}: create/replace_bot must create inbox");

                let mut tx = store.write(&ctx, &fence).await.unwrap();
                // 1. Configure routine directly without chatting (uses real Bridge::ensure).
                tx.configure_routine(
                    &bridge,
                    &json!({
                        "botId": bot,
                        "name": format!("plan-{tag}"),
                        "prompt": "check",
                        "scheduleKind": "interval",
                        "intervalMinutes": 5
                    }),
                    "UTC",
                )
                .await
                .unwrap();
                // Repeated ensure / lock_inbox never duplicates app.inbox.
                bridge.ensure(&mut tx, &bot).await.unwrap();
                bridge.ensure(&mut tx, &bot).await.unwrap();

                // 2. Save todo assigned to bot and launch its background job (writes app.agent_jobs -> app.inbox).
                let todo = tx
                    .save_todo(
                        &bridge,
                        &json!({
                            "id": format!("todo-{tag}"),
                            "version": 0,
                            "title": format!("待办-{tag}"),
                            "owner": bot,
                            "date": null,
                            "priority": "普通",
                            "steps": []
                        }),
                        "2026-12-27",
                    )
                    .await
                    .unwrap();
                let started = tx
                    .act_todo(
                        &bridge,
                        &json!({
                            "id": todo["id"],
                            "version": todo["version"],
                            "action": "start",
                            "clientId": format!("start-{tag}")
                        }),
                        "2026-12-27",
                    )
                    .await
                    .unwrap();
                assert_eq!(started["status"], "running");

                // 3. Bind channel (WeCom is the implemented channel in this baseline; D19 Feishu is stubbed).
                tx.wecom_change(
                    "save",
                    &format!("wecom-{tag}"),
                    &json!({
                        "botId": bot,
                        "name": format!("企微-{tag}"),
                        "wecomBotId": format!("wc-{tag}"),
                        "secret": "test-secret"
                    }),
                    &cipher,
                    &Local,
                )
                .await
                .unwrap();

                // 4. Join a group without prior chat.
                let group_svc = GroupServices {
                    port: &bridge,
                    key: &vault_key,
                };
                let group = tx
                    .group_command(
                        &group_svc,
                        "create",
                        &json!({
                            "name": format!("群-{tag}"),
                            "memberIds": [bot],
                            "clientId": format!("group-{tag}")
                        }),
                    )
                    .await
                    .unwrap();
                assert!(group["id"].as_str().is_some_and(|s| !s.is_empty()));
                tx.commit().await.unwrap();

                let count_after: i64 =
                    sqlx::query_scalar("SELECT count(*) FROM app.inbox WHERE bot_id=$1")
                        .bind(&bot)
                        .fetch_one(&admin)
                        .await
                        .unwrap();
                assert_eq!(count_after, 1, "{tag}: inbox must never duplicate");
            }
        };

        // Case A: brand-new bot created via POST /api/bots.
        let fresh = create(&app, "fresh-no-chat").await;
        exercise_without_chat(fresh, "fresh").await;

        // Case B: replacement bot created by reset_memory (replace_bot).
        let to_reset = create(&app, "reset-no-chat").await;
        let ticket = preview(&app, &to_reset, "reset_memory").await;
        let (code, executed) = execute(&app, &ticket, "reset-op").await;
        assert_eq!(code, 202);
        let replacement = executed["replacementId"]
            .as_str()
            .expect("replacement bot id")
            .to_owned();
        exercise_without_chat(replacement, "reset").await;

        // Case C: legacy bot row lacking app.inbox — Bridge::ensure backfills it
        // in workflow -> bot -> inbox order and stays idempotent on repeat calls.
        db.seed(
            store,
            &ctx,
            &fence,
            "INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,status)
             VALUES(app.current_wid(),'legacy-no-inbox','personal','local-owner','Legacy','active')",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        for name in ["first", "second"] {
            tx.configure_routine(
                &bridge,
                &json!({
                    "botId": "legacy-no-inbox",
                    "name": name,
                    "prompt": "check",
                    "scheduleKind": "interval",
                    "intervalMinutes": 5
                }),
                "UTC",
            )
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        let legacy_inboxes: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.inbox WHERE bot_id='legacy-no-inbox'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(legacy_inboxes, 1);
    })
    .await;
}

#[tokio::test]
async fn bot_deletion_cleans_jobs_before_todos_in_a_single_pass() {
    struct OrderCleaner {
        owner: CleanupOwner,
        order: Arc<std::sync::Mutex<Vec<CleanupOwner>>>,
    }
    impl Cleaner<PgWrite> for OrderCleaner {
        fn clean<'a>(&'a self, tx: &'a mut PgWrite, page: Cleanup<'a>) -> Pending<'a, Page> {
            Box::pin(async move {
                self.order.lock().unwrap().push(self.owner);
                core_store::domains::bots::fixture::FixtureCleaner(self.owner)
                    .clean(tx, page)
                    .await
            })
        }
        fn verify<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, bool> {
            Box::pin(async { Ok(true) })
        }
    }

    let tasks_owners = Phase::Tasks.owners();
    let d12_pos = tasks_owners
        .iter()
        .position(|o| *o == CleanupOwner::D12)
        .expect("D12 in Phase::Tasks");
    let d10_pos = tasks_owners
        .iter()
        .position(|o| *o == CleanupOwner::D10)
        .expect("D10 in Phase::Tasks");
    assert!(d12_pos < d10_pos, "D12 must run before D10");

    isolated(|db| async move {
        let (state, ctx, fence, partners) = state(&db).await;
        let store = state.store().unwrap();
        let app = crate::http::router(&[ROUTES], state.clone());
        let bot = create(&app, "todo-job-bot").await;
        let bridge = fresh_bridge();

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.save_todo(
            &bridge,
            &json!({
                "id": "todo-job-1",
                "version": 0,
                "title": "带后台作业的待办",
                "owner": bot,
                "date": null,
                "priority": "普通",
                "steps": []
            }),
            "2026-12-27",
        )
        .await
        .unwrap();
        let task_id = tx
            .start_todo_job(
                &bridge,
                core_domain::domains::todos::Run {
                    todo_id: "todo-job-1",
                    bot_id: &bot,
                    session: "owner",
                    title: "带后台作业的待办",
                    prompt: "execute".into(),
                    feedback: "",
                    source_key: "todo-job:delete-order".into(),
                    client_key: "todo:delete-order".into(),
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        db.seed(
            store,
            &ctx,
            &fence,
            &format!(
                "UPDATE app.tasks SET status='succeeded',ended_at=created_at+1 WHERE id='{task_id}';
                 INSERT INTO app.job_archive_batches(wid,id,bot_id,request_key,argument_hash,source,action,result_json,created_at)
                   VALUES(app.current_wid(),'batch-1','{bot}','req-1','hash','manual','archive','{{}}',1);"
            ),
        )
        .await;

        let ticket = preview(&app, &bot, "delete").await;
        assert_eq!(execute(&app, &ticket, "clean-jobs-before-todos").await.0, 202);

        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut domains = std::collections::BTreeSet::new();
        let mut phase = Phase::References;
        loop {
            domains.extend(phase.owners().iter().copied());
            if phase == Phase::Finish {
                break;
            }
            phase = Phase::parse(phase.next()).unwrap();
        }
        let cleaners = Cleaners::new(domains.into_iter().map(|d| {
            let cleaner: Arc<dyn Cleaner<PgWrite>> = match d {
                CleanupOwner::D10 | CleanupOwner::D12 => Arc::new(OrderCleaner {
                    owner: d,
                    order: order.clone(),
                }),
                CleanupOwner::D07 | CleanupOwner::D08 | CleanupOwner::D11 => {
                    Arc::new(core_store::domains::bots::fixture::FixtureCleaner(d))
                }
                _ => partners.clone(),
            };
            (d, cleaner)
        }))
        .unwrap();

        let mut blocked = Vec::new();
        for _ in 0..40 {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let Some(work) = tx.next_cleanup().await.unwrap() else {
                break;
            };
            match tx.clean_bot(&cleaners, &work).await {
                Ok(()) => {
                    tx.commit().await.unwrap();
                }
                Err(err) => {
                    blocked.push(format!("{err:?}"));
                    drop(tx);
                    let mut retry = store.write(&ctx, &fence).await.unwrap();
                    retry.retry_cleanup(&work).await.unwrap();
                    retry.commit().await.unwrap();
                }
            }
        }

        assert!(
            blocked.is_empty(),
            "jobs must clean before todos with zero retries, got: {blocked:?}"
        );
        let deferred: Vec<String> = sqlx::query_scalar(
            "SELECT deferred_steps FROM app.bot_lifecycle_operations WHERE id='clean-jobs-before-todos'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(deferred.is_empty(), "expected no deferred steps, got {deferred:?}");
        let op = store
            .read(&ctx)
            .await
            .unwrap()
            .bot_operation("clean-jobs-before-todos", partners.as_ref())
            .await
            .unwrap();
        assert_eq!(op.status, "completed");
        assert_eq!(*order.lock().unwrap(), vec![CleanupOwner::D12, CleanupOwner::D10]);
        let remains: (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM app.agent_jobs WHERE bot_id=$1),
                    (SELECT count(*) FROM app.job_archive_batches WHERE bot_id=$1),
                    (SELECT count(*) FROM app.todos WHERE bot_id=$1)",
        )
        .bind(&bot)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(remains, (0, 0, 0));
    })
    .await;
}

#[tokio::test]
async fn bot_deletion_cleans_private_library_books_and_releases_organizer_while_detaching_shared_books()
 {
    isolated(|db| async move {
        memory::install(&db).await;
        let (state, ctx, fence, partners) = state(&db).await;
        let store = state.store().unwrap();
        let app = crate::http::router(&[ROUTES], state.clone());
        let bot = create(&app, "lib-bot").await;
        let other = create(&app, "other-bot").await;

        let req_key = "a".repeat(64);
        let req_hash = "b".repeat(64);
        let receipt = "c".repeat(64);
        let mat_hash = "d".repeat(64);
        let ins_hash = "e".repeat(64);
        db.seed(
            store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,bot_id,cover,index_document_id,status,version,created_at,updated_at)
                 VALUES
                   (app.current_wid(),'priv-book','personal','local-owner','secret-book','机密笔记','私有简介','bot','{bot}','emoji','doc-idx','active',1,1,1),
                   (app.current_wid(),'shared-book','personal','local-owner','team-guide','团队手册','共享知识','workspace','{bot}',NULL,NULL,'active',1,1,1),
                   (app.current_wid(),'other-book','personal','local-owner','other-book','他人私有','他人简介','bot','{other}',NULL,'other-idx','active',1,1,1);
                 INSERT INTO app.kb_links(wid,from_document_id,to_document_id,book_id,link_text,kind)
                 VALUES
                   (app.current_wid(),'doc-idx','doc-2','priv-book','ref','ref'),
                   (app.current_wid(),'s-1','s-2','shared-book','keep','ref'),
                   (app.current_wid(),'other-idx','o-2','other-book','keep','ref');
                 INSERT INTO app.library_reading(wid,chapter_id,book_id,saved,opened_at)
                 VALUES
                   (app.current_wid(),'ch-priv','priv-book',true,1),
                   (app.current_wid(),'ch-shared','shared-book',true,1),
                   (app.current_wid(),'ch-other','other-book',true,1);
                 INSERT INTO app.library_command_receipts(wid,receipt,request_hash,created_at)
                 VALUES(app.current_wid(),'{receipt}','{req_hash}',1);
                 INSERT INTO app.library_command_results(wid,receipt,ciphertext)
                 VALUES(app.current_wid(),'{receipt}','secret-cipher');
                 INSERT INTO app.library_command_refs(wid,receipt,book_id,document_id)
                 VALUES(app.current_wid(),'{receipt}','priv-book','');
                 INSERT INTO app.organizer_state(wid,serial) VALUES(app.current_wid(),2) ON CONFLICT DO NOTHING;
                 INSERT INTO app.organizer_tasks(wid,id,bot_id,created_at,last_at)
                 VALUES(app.current_wid(),'0123456789ab','{bot}',1,1);
                 INSERT INTO app.organizer_requests(wid,serial,bot_id,domain,source_id,version,material_hash,instruction_hash,parts,tokens,status,task_id,item)
                 VALUES
                   (app.current_wid(),1,'{bot}','library','src-open',1,'{mat_hash}','{ins_hash}',1,10,'open','0123456789ab',1),
                   (app.current_wid(),2,'{bot}','memory','src-wait',1,'{mat_hash}','{ins_hash}',1,10,'waiting',NULL,NULL);"
            ),
        )
        .await;

        let ticket = preview(&app, &bot, "delete").await;
        assert_eq!(execute(&app, &ticket, "clean-d26").await.0, 202);

        // Seed staged library_actions after the retirement privacy_epoch bump so we
        // directly exercise LibraryCleanup erasing only the retired bot's actions.
        db.seed(
            store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.library_actions(wid,request_key,started,actions,documents,turns)
                 VALUES
                   (app.current_wid(),'{req_key}',1,'secret-action',ARRAY['doc-idx'],ARRAY[]::text[]),
                   (app.current_wid(),'{req_hash}',2,'other-action',ARRAY['other-idx'],ARRAY[]::text[]);"
            ),
        )
        .await;

        let cleaners = domain_cleaners(&partners, true);
        for _ in 0..40 {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let Some(work) = tx.next_cleanup().await.unwrap() else {
                break;
            };
            tx.clean_bot(&cleaners, &work).await.unwrap();
            tx.commit().await.unwrap();
        }

        let op = store
            .read(&ctx)
            .await
            .unwrap()
            .bot_operation("clean-d26", partners.as_ref())
            .await
            .unwrap();
        assert_eq!(op.status, "completed");

        // Private book is marked deleted and metadata scrubbed.
        let priv_row: (String, String, String, String, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT status,title,description,slug,cover,index_document_id
                 FROM app.kb_books WHERE id='priv-book'",
            )
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(priv_row.0, "deleted");
        assert_eq!(priv_row.1, "[已遗忘]");
        assert_eq!(priv_row.2, "");
        assert!(priv_row.3.starts_with("redacted-"), "slug={}", priv_row.3);
        assert_eq!(priv_row.4, None);
        assert_eq!(priv_row.5, None);

        // Private derived tables and open organizer entries are completely empty.
        let priv_leftovers: (i64, i64, i64, i64, i64, i64) = sqlx::query_as(
            "SELECT
                (SELECT count(*) FROM app.kb_links WHERE book_id='priv-book'),
                (SELECT count(*) FROM app.library_reading WHERE book_id='priv-book'),
                (SELECT count(*) FROM app.library_actions WHERE documents && ARRAY['doc-idx']),
                (SELECT count(*) FROM app.library_command_results WHERE receipt=$2),
                (SELECT count(*) FROM app.organizer_tasks WHERE bot_id=$1 AND outcome IS NULL),
                (SELECT count(*) FROM app.organizer_requests WHERE bot_id=$1 AND status IN ('waiting','open'))",
        )
        .bind(&bot)
        .bind(&receipt)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(priv_leftovers, (0, 0, 0, 0, 0, 0));

        // Workspace-shared book stays active with content intact and only bot_id detached.
        let shared_row: (String, String, String, Option<String>, i64, i64) = sqlx::query_as(
            "SELECT status,title,description,bot_id,
                    (SELECT count(*) FROM app.kb_links WHERE book_id='shared-book'),
                    (SELECT count(*) FROM app.library_reading WHERE book_id='shared-book')
             FROM app.kb_books WHERE id='shared-book'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            shared_row,
            ("active".into(), "团队手册".into(), "共享知识".into(), None, 1, 1)
        );

        // Unrelated bot's private book and derived rows are untouched.
        let other_row: (String, String, i64, i64, i64) = sqlx::query_as(
            "SELECT status,title,
                    (SELECT count(*) FROM app.kb_links WHERE book_id='other-book'),
                    (SELECT count(*) FROM app.library_reading WHERE book_id='other-book'),
                    (SELECT count(*) FROM app.library_actions WHERE documents && ARRAY['other-idx'])
             FROM app.kb_books WHERE id='other-book'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(other_row, ("active".into(), "他人私有".into(), 1, 1, 1));
    })
    .await;
}

#[tokio::test]
async fn feishu_tool_results_are_purged_on_revoke_forget_and_bot_deletion_but_preserved_while_active()
 {
    use core_store::domains::conversations::{Submission, fixture::Local};

    isolated(|db| async move {
        memory::install(&db).await;
        let (state, ctx, fence, partners) = state(&db).await;
        let store = state.store().unwrap();
        let app = crate::http::router(&[ROUTES], state.clone());
        let bot_keep = create(&app, "feishu-keep").await;
        let bot_active = create(&app, "feishu-active").await;
        let bot_del = create(&app, "feishu-del").await;

        let mut created_turns = Vec::new();
        for (bot, client, finish) in [
            (&bot_keep, "fs-keep-settled", true),
            (&bot_keep, "fs-rev-settled", true),
            (&bot_keep, "fs-forget", true),
            (&bot_keep, "fs-rev-unsettled", false),
            (&bot_active, "fs-active", false),
            (&bot_del, "fs-del", true),
        ] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.lock_workflow().await.unwrap();
            let res = tx
                .send_chat(
                    Submission {
                        bot,
                        content: client,
                        client,
                        session: "owner",
                        options: Default::default(),
                        queued_model: None,
                    },
                    &Local,
                )
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let task_id = res.task_id.clone().expect("task id");
            if finish {
                db.seed(
                    store,
                    &ctx,
                    &fence,
                    &format!(
                        "UPDATE app.tasks SET status='succeeded',ended_at=created_at+1 WHERE id='{task_id}'"
                    ),
                )
                .await;
            }
            created_turns.push((res.message_id, task_id));
        }

        let (_, t_keep_settled) = created_turns.remove(0);
        let (msg_rev_settled, t_rev_settled) = created_turns.remove(0);
        let (_, t_forget) = created_turns.remove(0);
        let (msg_rev_unsettled, t_rev_unsettled) = created_turns.remove(0);
        let (_, t_active) = created_turns.remove(0);
        let (_, t_del) = created_turns.remove(0);

        // Seed task runs + tool calls covering:
        // - call-inflight (executing, result_json NULL) on open t_active
        // - call-settled (executing -> succeeded) on unrevoked t_keep_settled
        // - call-rev-settled (succeeded) & call-rev-unsettled (executing, result_json NULL!)
        // - call-forget (succeeded)
        // - call-del (succeeded) & call-del-orphan (pre-scrubbed retention_stage=2) on bot_del
        db.seed(
            store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at)
                 SELECT wid,'run-'||t.id,t.id,t.workspace_id,t.owner_user_id,t.conversation_id,t.bot_id,
                        (SELECT id FROM app.runtime_sessions rs WHERE rs.wid=t.wid AND rs.conversation_id=t.conversation_id LIMIT 1),
                        1,'worker','model',1,'m','ended',1,2
                 FROM app.tasks t WHERE t.id IN ('{t_active}','{t_keep_settled}','{t_rev_settled}','{t_rev_unsettled}','{t_forget}','{t_del}');
                 INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,result_json,result_hash,created_at,retention_stage)
                 SELECT wid,'call-inflight',task_id,id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,'a','p1','feishu_manage','1','connector','c','{{}}','{{\"tool\":\"feishu\"}}',repeat('a',64),'executing',NULL,NULL,1,0 FROM app.task_runs WHERE task_id='{t_active}'
                 UNION ALL
                 SELECT wid,'call-settled',task_id,id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,'a','p2','feishu_manage','1','connector','c','{{}}','{{\"tool\":\"feishu\"}}',repeat('a',64),'executing',NULL,NULL,2,0 FROM app.task_runs WHERE task_id='{t_keep_settled}'
                 UNION ALL
                 SELECT wid,'call-rev-settled',task_id,id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,'a','p3','feishu_manage','1','connector','c','{{}}','{{\"tool\":\"feishu\"}}',repeat('a',64),'succeeded','{{\"ok\":true}}',repeat('b',64),3,0 FROM app.task_runs WHERE task_id='{t_rev_settled}'
                 UNION ALL
                 SELECT wid,'call-rev-unsettled',task_id,id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,'a','p4','feishu_manage','1','connector','c','{{}}','{{\"tool\":\"feishu\"}}',repeat('a',64),'executing',NULL,NULL,4,0 FROM app.task_runs WHERE task_id='{t_rev_unsettled}'
                 UNION ALL
                 SELECT wid,'call-forget',task_id,id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,'a','p5','feishu_manage','1','connector','c','{{}}','{{\"tool\":\"feishu\"}}',repeat('a',64),'succeeded','{{\"ok\":true}}',repeat('b',64),5,0 FROM app.task_runs WHERE task_id='{t_forget}'
                 UNION ALL
                 SELECT wid,'call-del',task_id,id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,'a','p6','feishu_manage','1','connector','c','{{}}','{{\"tool\":\"feishu\"}}',repeat('a',64),'succeeded','{{\"ok\":true}}',repeat('b',64),6,0 FROM app.task_runs WHERE task_id='{t_del}'
                 UNION ALL
                 SELECT wid,'call-del-orphan',task_id,id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,'a','p7','feishu_manage','1','connector','c','{{}}','{{}}',repeat('a',64),'succeeded','null',repeat('b',64),7,2 FROM app.task_runs WHERE task_id='{t_del}';"
            ),
        )
        .await;

        // Write cached Feishu tool results for all 7 calls.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        for call in [
            "call-inflight",
            "call-settled",
            "call-rev-settled",
            "call-rev-unsettled",
            "call-forget",
            "call-del",
            "call-del-orphan",
        ] {
            tx.feishu_save_result(call, &"f".repeat(64), &json!({"secret": call}))
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();

        // 1. Normal execution transitions (executing -> succeeded with result_json)
        // must NOT prematurely drop feishu_tool_results.
        db.seed(
            store,
            &ctx,
            &fence,
            "UPDATE app.tool_calls SET status='succeeded',result_json='{\"ok\":true}',result_hash=repeat('c',64) WHERE id='call-settled';
             UPDATE app.tool_calls SET version=version+1 WHERE id='call-inflight';",
        )
        .await;
        let active_kept: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.feishu_tool_results WHERE call_id IN ('call-inflight','call-settled')",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            active_kept, 2,
            "normal executing/settled calls must keep results"
        );

        // 2. Revoke BOTH the settled call's message and the unsettled executing call's message.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.revoke_chat(
            &bot_keep,
            &[msg_rev_settled, msg_rev_unsettled],
            false,
            &Local,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        loop {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let more = tx.drain_erasure().await.unwrap();
            tx.commit().await.unwrap();
            if !more {
                break;
            }
        }
        let revoked_left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.feishu_tool_results WHERE call_id IN ('call-rev-settled','call-rev-unsettled')",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            revoked_left, 0,
            "revoked settled and unsettled calls must be purged"
        );

        // 3. Forget a task via memory_forgotten_tasks (D27 forget path).
        db.seed(
            store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.memory_forgotten_tasks(wid,task_id) VALUES(app.current_wid(),'{t_forget}')"
            ),
        )
        .await;
        let forgotten_left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.feishu_tool_results WHERE call_id='call-forget'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            forgotten_left, 0,
            "forgotten task feishu result must be purged"
        );

        // 4. Delete bot_del (covers both trigger on D08 scrub and FeishuCleanup::clean for pre-scrubbed orphan).
        let ticket = preview(&app, &bot_del, "delete").await;
        assert_eq!(execute(&app, &ticket, "clean-feishu-results").await.0, 202);
        let cleaners = domain_cleaners(&partners, true);
        for _ in 0..40 {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let Some(work) = tx.next_cleanup().await.unwrap() else {
                break;
            };
            tx.clean_bot(&cleaners, &work).await.unwrap();
            tx.commit().await.unwrap();
        }
        let op = store
            .read(&ctx)
            .await
            .unwrap()
            .bot_operation("clean-feishu-results", partners.as_ref())
            .await
            .unwrap();
        assert_eq!(op.status, "completed");

        let remaining: Vec<String> = sqlx::query_scalar(
            "SELECT call_id FROM app.feishu_tool_results ORDER BY call_id",
        )
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            remaining,
            vec!["call-inflight".to_string(), "call-settled".to_string()],
            "only normal active/settled calls must survive"
        );
    })
    .await;
}
