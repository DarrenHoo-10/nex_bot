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
