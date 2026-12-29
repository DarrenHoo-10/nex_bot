use core_domain::{
    CoreError,
    access::WorkspaceContext,
    domains::{
        cli_environment::{Pending, calls::*},
        todos::{self, nex::*},
    },
    ports::Call,
};
use core_store::{
    Store, WriteTx,
    postgres::{PgRead, PgStore},
};
use serde_json::{Value, json};
use std::time::SystemTime;

pub trait Channel: Send + Sync {
    fn source<'a>(
        &'a self,
        tx: &'a mut PgRead,
        id: &'a str,
    ) -> Pending<'a, Option<(Value, String)>>;
}
pub struct NexTodos {
    pub store: PgStore,
    pub origin: String,
    pub channel: Box<dyn Channel>,
}
impl Commands for NexTodos {
    fn preview<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a Live,
        req: &'a Request<'_>,
        call: &'a Call,
    ) -> Pending<'a, Preview> {
        Box::pin(async move {
            authorize(ctx, live, req, call)?;
            if req.command != Command::Todo(Todo::Delete) {
                return Err(CoreError::Forbidden);
            }
            let input = DeleteInput::parse(req.args)?;
            let today = todos::today(SystemTime::now())?;
            let item = self
                .store
                .read(ctx)
                .await?
                .nex_todo_item(input.id, &today)
                .await?;
            if item["status"] == "running" && item["taskId"].is_string() {
                return Err(todos::conflict("请先停止执行"));
            }
            if let Some(expected) = input.expected_version
                && item["version"].as_i64() != Some(expected)
            {
                return Err(todos::conflict("待办已在其他设备更新，请刷新后重试"));
            }
            delete_preview(&item)
        })
    }
    fn execute<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a Live,
        req: &'a Request<'_>,
        receipt: &'a str,
        call: &'a Call,
    ) -> Pending<'a, Reply> {
        Box::pin(async move {
            authorize(ctx, live, req, call)?;
            let today = todos::today(SystemTime::now())?;
            match req.command {
                Command::Todo(Todo::List) => {
                    self.store
                        .read(ctx)
                        .await?
                        .nex_todo_list(&Filter::parse(req.args)?, &today)
                        .await
                }
                Command::Todo(Todo::Show) => {
                    let id = todo_id(req.args, "缺少待办 ID，用法: nex todo show <id>")?;
                    let mut tx = self.store.read(ctx).await?;
                    let item = tx.nex_todo_item(id, &today).await?;
                    let channel = self.channel.source(&mut tx, id).await?;
                    Ok(show(&today, item, channel))
                }
                Command::Todo(Todo::Create) => {
                    let input = CreateInput::parse(req.args)?;
                    let f = ctx.claim(&self.store, call).await?;
                    let mut tx = self.store.write(ctx, &f).await?;
                    tx.lock_workflow().await?;
                    if let Some(previous) = tx.cli_accept_command(req, receipt).await? {
                        drop(tx);
                        return self.replay(ctx, live, req, &previous, call).await;
                    }
                    let item = tx
                        .nex_todo_create(receipt, &input, &today, &req.actor())
                        .await?;
                    call.check()?;
                    tx.commit().await?;
                    Ok(created(&today, item))
                }
                Command::Todo(Todo::Update) => {
                    let input = UpdateInput::parse(req.args)?;
                    let f = ctx.claim(&self.store, call).await?;
                    let mut tx = self.store.write(ctx, &f).await?;
                    tx.lock_workflow().await?;
                    if let Some(previous) = tx.cli_accept_command(req, receipt).await? {
                        drop(tx);
                        return self.replay(ctx, live, req, &previous, call).await;
                    }
                    let item = tx.nex_todo_update(&input, &today, &req.actor()).await?;
                    call.check()?;
                    tx.commit().await?;
                    Ok(updated(&today, item))
                }
                Command::Todo(Todo::Done) => {
                    let input = DoneInput::parse(req.args)?;
                    let f = ctx.claim(&self.store, call).await?;
                    let mut tx = self.store.write(ctx, &f).await?;
                    tx.lock_workflow().await?;
                    if let Some(previous) = tx.cli_accept_command(req, receipt).await? {
                        drop(tx);
                        return self.replay(ctx, live, req, &previous, call).await;
                    }
                    let (item, already_done) =
                        tx.nex_todo_done(&input, &today, &req.actor()).await?;
                    call.check()?;
                    tx.commit().await?;
                    Ok(done(&today, item, already_done))
                }
                Command::Todo(Todo::Delete) => {
                    let input = DeleteInput::parse(req.args)?;
                    let (approved_id, approved_version) =
                        req.approved().ok_or(CoreError::Forbidden)?;
                    if approved_id != input.id {
                        return Err(CoreError::Forbidden);
                    }
                    let f = ctx.claim(&self.store, call).await?;
                    let mut tx = self.store.write(ctx, &f).await?;
                    tx.lock_workflow().await?;
                    if tx.cli_accept_command(req, receipt).await?.is_some() {
                        drop(tx);
                        return Ok(reply(Some("已完成".into()), None));
                    }
                    let title = tx
                        .nex_todo_delete(input.id, approved_version, &req.actor())
                        .await?;
                    call.check()?;
                    tx.commit().await?;
                    Ok(deleted(input.id, &title))
                }
                Command::Todo(Todo::LinuxCommand) => {
                    let f = ctx.claim(&self.store, call).await?;
                    let mut tx = self.store.write(ctx, &f).await?;
                    tx.lock_workflow().await?;
                    if let Some(previous) = tx.cli_accept_command(req, receipt).await? {
                        drop(tx);
                        return self.replay(ctx, live, req, &previous, call).await;
                    }
                    let pairing = tx.pairing_code("").await?;
                    let expires = pairing.expires();
                    tx.remember_linux_pairing(receipt, &req.key, live.generation, expires)
                        .await?;
                    call.check()?;
                    tx.commit().await?;
                    // Check the exact DCP generation and durable command before
                    // waiting, and again before disclosing the short-lived code.
                    let recheck = async || {
                        authorize(ctx, live, req, call)?;
                        let mut tx = self.store.read(ctx).await?;
                        if let core_domain::access::Principal::Device(device) = ctx.principal() {
                            tx.cli_environment_link(device, live.socket).await?;
                            if req.write_check().is_none() {
                                return Err(CoreError::Forbidden);
                            }
                        }
                        if tx.cli_command_receipt(req).await?
                            != core_store::domains::cli_environment::CommandReceipt::Committed(
                                receipt.to_owned(),
                            )
                            || tx
                                .previous_linux_pairing(receipt, &req.key, live.generation)
                                .await?
                                != expires
                        {
                            return Err(CoreError::Forbidden);
                        }
                        if let Some(check) = req.write_check() {
                            check()?
                        }
                        call.check()
                    };
                    recheck().await?;
                    let code =
                        crate::domains::devices::confirmed_pairing(&self.store, ctx, pairing, call)
                            .await?;
                    recheck().await?;
                    let command = linux_command(&self.origin, &code)?;
                    Ok(reply(
                        Some(command.clone()),
                        Some(json!({"command":command,"expiresAt":expires})),
                    ))
                }
                _ => Err(CoreError::Forbidden),
            }
        })
    }
    fn replay<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a Live,
        req: &'a Request<'_>,
        receipt: &'a str,
        call: &'a Call,
    ) -> Pending<'a, Reply> {
        Box::pin(async move {
            authorize(ctx, live, req, call)?;
            let mut tx = self.store.read(ctx).await?;
            if tx.cli_command_receipt(req).await?
                != core_store::domains::cli_environment::CommandReceipt::Committed(
                    receipt.to_owned(),
                )
            {
                return Err(CoreError::Forbidden);
            }
            let today = todos::today(SystemTime::now())?;
            match req.command {
                Command::Todo(Todo::Create) => {
                    let item = tx.nex_todo_item(receipt, &today).await?;
                    Ok(created(&today, item))
                }
                Command::Todo(Todo::Update) => {
                    let input = UpdateInput::parse(req.args)?;
                    let item = tx.nex_todo_item(input.id, &today).await?;
                    Ok(updated(&today, item))
                }
                Command::Todo(Todo::Done) => {
                    let input = DoneInput::parse(req.args)?;
                    let item = tx.nex_todo_item(input.id, &today).await?;
                    Ok(done(&today, item, false))
                }
                Command::Todo(Todo::Delete) => Ok(reply(Some("已完成".into()), None)),
                Command::Todo(Todo::LinuxCommand) => {
                    tx.previous_linux_pairing(receipt, &req.key, live.generation)
                        .await?;
                    Err(todos::invalid("一次性配对码已签发，请重新发起接入命令"))
                }
                _ => Err(CoreError::Forbidden),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::job_context;
    use super::*;
    use core_store::postgres::fixture::{Database, call, isolated};
    use uuid::Uuid;
    struct Source;
    impl Channel for Source {
        fn source<'a>(
            &'a self,
            _: &'a mut PgRead,
            _: &'a str,
        ) -> Pending<'a, Option<(Value, String)>> {
            Box::pin(async {
                Ok(Some((
                    json!({"channel":"group","chatId":"group"}),
                    "NexBot 群".into(),
                )))
            })
        }
    }
    #[tokio::test]
    async fn cli_filters_before_paging_and_linux_never_reissues() {
        async fn scenario(db: Database) {
            let ctx = job_context(db.wid).await;
            let store = db.store().await;
            let f = ctx.claim(&store, &call()).await.expect("claim");
            db.seed(&store,&ctx,&f,r#"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
            INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,title,undated,due_date,priority,status,steps_json,created_at,updated_at)
              VALUES(app.current_wid(),'a','personal','local-owner','old',false,'2001-01-01','高','review','[{"done":true,"text":"Check"}]',1,1),
              (app.current_wid(),'b','personal','local-owner','other',true,'','普通','todo','[]',2,2),
              (app.current_wid(),'c','personal','local-owner','done',true,'','普通','done','[]',3,3);"#).await;
            let cli = NexTodos {
                store,
                origin: "https://example.invalid/ignored".into(),
                channel: Box::new(Source),
            };
            let live = Live {
                key: "dev:pi:s".into(),
                socket: Uuid::new_v4(),
                generation: Uuid::new_v4(),
                stopped: false,
                live_in: "nexbot".into(),
                via: "rpc".into(),
                started_or_continued: true,
                project: None,
                group: GroupScope::Personal,
            };
            let send = async |command: &str, args: Value| {
                let value = json!({"type":"cli.todo.call","ref":"pi:s","command":command,"callId":"call","args":args});
                let req = Request::parse("dev", &value).expect("parse");
                cli.execute(&ctx, &live, &req, "receipt", &call()).await
            };
            let page = send("list", json!({"limit":1}))
                .await
                .expect("list")
                .data
                .expect("body");
            assert_eq!(page["counts"]["open"], 2);
            assert_eq!(page["filtered"], 2);
            assert_eq!(page["truncated"], true);
            assert_eq!(page["items"][0]["id"], "a");
            let filtered = send(
                "list",
                json!({"date":"overdue","owner":"我","query":"check","status":"review"}),
            )
            .await
            .expect("filters")
            .data
            .expect("data");
            assert_eq!(filtered["filtered"], 1);
            assert!(send("list", json!({"date":"2026-02-29"})).await.is_err());
            let detail = send("get", json!({"id":"a"})).await.expect("show");
            assert!(detail.text.expect("text").contains("[x] Check"));
            assert_eq!(
                detail.data.expect("item")["item"]["sourceChannel"]["chatId"],
                "group"
            );
            let current = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let ack = async |revoke: bool| {
                // An independent worker cannot see the new intent or take
                // this lock until CLI has committed its one-time receipt.
                loop {
                    let mut tx = cli.store.write(&ctx, &f).await.unwrap();
                    tx.lock_workflow().await.unwrap();
                    if let Some((attempt, op)) = tx.take_directory(None).await.unwrap() {
                        let core_domain::domains::devices::Auxiliary::PairDirectory {
                            registration,
                            ..
                        } = op
                        else {
                            panic!("pair")
                        };
                        let proof = registration.receipt(ctx.wid(), attempt.key.as_str(), true);
                        tx.commit().await.unwrap();
                        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                        let mut tx = cli.store.write(&ctx, &f).await.unwrap();
                        if revoke {
                            current.store(false, std::sync::atomic::Ordering::SeqCst);
                        }
                        tx.finish(&attempt, core_store::postgres::Outcome::Sent(&proof))
                            .await
                            .unwrap();
                        tx.commit().await.unwrap();
                        break;
                    }
                    drop(tx);
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            };
            let (linux, ()) = tokio::time::timeout(std::time::Duration::from_secs(6), async {
                tokio::join!(send("linux.command", json!({})), ack(false))
            })
            .await
            .unwrap();
            let linux = linux.expect("pair");
            assert!(linux.text.expect("command").starts_with("curl -fsSL 'https://example.invalid/api/client/linux/install.sh' | sh -s -- --code "));
            assert!(send("linux.command", json!({})).await.is_err());
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM app.device_pair_codes")
                    .fetch_one(&db.admin)
                    .await
                    .unwrap(),
                1
            );
            let value = json!({"type":"cli.todo.call","ref":"pi:s","command":"linux.command","callId":"second","args":{}});
            let mut request = Request::parse("dev", &value).unwrap();
            let live_flag = current.clone();
            request.bind_write_check(std::sync::Arc::new(move || {
                if live_flag.load(std::sync::atomic::Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err(SESSION_ENDED)
                }
            }));
            let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(6), async {
                let second = call();
                tokio::join!(
                    cli.execute(&ctx, &live, &request, "second-receipt", &second),
                    ack(true)
                )
            })
            .await
            .unwrap();
            assert!(result.is_err());
            current.store(true, std::sync::atomic::Ordering::SeqCst);
            assert!(
                cli.execute(&ctx, &live, &request, "second-receipt", &call())
                    .await
                    .is_err()
            );
            let mut tx = cli.store.write(&ctx, &f).await.unwrap();
            for _ in 2..20 {
                tx.pairing_code("").await.unwrap();
            }
            assert!(tx.pairing_code("").await.is_err());
            tx.commit().await.unwrap();
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM app.device_pair_codes")
                    .fetch_one(&db.admin)
                    .await
                    .unwrap(),
                20
            );
        }
        isolated(scenario).await;
    }

    #[tokio::test]
    async fn cli_write_commands_create_update_done_delete_and_replay() {
        struct ApproveAll;
        impl LiveSessions for ApproveAll {
            fn confirm<'a>(
                &'a self,
                _: &'a WorkspaceContext,
                _: &'a Live,
                card: Confirmation<'a>,
                _: &'a Call,
            ) -> Pending<'a, bool> {
                assert_eq!(card.tool, "nexbot:todo:confirm");
                assert!(card.preview.summary.starts_with("删除待办「"));
                Box::pin(async { Ok(true) })
            }
            fn lookup<'a>(
                &'a self,
                _: &'a WorkspaceContext,
                _: &'a str,
                _: Uuid,
            ) -> Pending<'a, Option<Live>> {
                Box::pin(async { Ok(None) })
            }
        }

        async fn scenario(db: Database) {
            let ctx = job_context(db.wid).await;
            let store = db.store().await;
            let f = ctx.claim(&store, &call()).await.expect("claim");
            db.seed(
                &store,
                &ctx,
                &f,
                r#"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,instructions,status,created_at,updated_at)
                  VALUES(app.current_wid(),'bot_dev','personal','local-owner','研发助手','', 'active', 1, 1);
                INSERT INTO app.conversations(wid,id,workspace_id,owner_user_id,bot_id,title,created_at,updated_at)
                  VALUES(app.current_wid(),'conv_1','personal','local-owner','bot_dev','t',1,1);
                INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
                  VALUES(app.current_wid(),'task_run','bot_dev','local-owner','conv_1','running',1,20);
                INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,title,bot_id,undated,due_date,priority,status,steps_json,task_id,created_at,updated_at)
                  VALUES(app.current_wid(),'todo_busy','personal','local-owner','执行中任务','bot_dev',true,'','高','running','[]','task_run',1,1);"#,
            )
            .await;
            let cli = NexTodos {
                store,
                origin: "https://example.invalid".into(),
                channel: Box::new(Source),
            };
            let live = Live {
                key: "dev:pi:s".into(),
                socket: Uuid::new_v4(),
                generation: Uuid::new_v4(),
                stopped: false,
                live_in: "nexbot".into(),
                via: "rpc".into(),
                started_or_continued: true,
                project: None,
                group: GroupScope::Personal,
            };
            let send = async |command: &str, call_id: &str, receipt: &str, args: Value| {
                let value = json!({"type":"cli.todo.call","ref":"pi:s","command":command,"callId":call_id,"args":args});
                let req = Request::parse("dev", &value).expect("parse");
                cli.execute(&ctx, &live, &req, receipt, &call()).await
            };

            // 1. Create with defaults and verify todo_events + sync_event + replay
            let created = send(
                "create",
                "c_create_1",
                "todo_created_1",
                json!({"title": "补齐写命令", "description": "Node 和 Rust 对齐", "owner": "研发助手", "priority": "高", "date": "2026-12-30"}),
            )
            .await
            .expect("create");
            let created_item = &created.data.as_ref().expect("data")["item"];
            assert_eq!(created_item["id"], "todo_created_1");
            assert_eq!(created_item["owner"], "bot_dev");
            assert_eq!(created_item["ownerName"], "研发助手");
            assert_eq!(created_item["priority"], "高");
            assert_eq!(created_item["status"], "todo");
            assert_eq!(created_item["date"], "2026-12-30");
            assert_eq!(created_item["version"], 1);
            assert!(created.text.as_deref().unwrap().contains("已创建待办：补齐写命令"));

            let replayed = send(
                "create",
                "c_create_1",
                "todo_created_1_retry",
                json!({"title": "补齐写命令", "description": "Node 和 Rust 对齐", "owner": "研发助手", "priority": "高", "date": "2026-12-30"}),
            )
            .await
            .expect("replay create");
            assert_eq!(
                replayed.data.as_ref().unwrap()["item"]["id"],
                "todo_created_1"
            );

            // 2. Update fields + date undated + status + invalid update rejections
            assert!(
                send("update", "c_upd_bad1", "r_upd_bad1", json!({"todoId": "todo_created_1"}))
                    .await
                    .is_err()
            );
            assert!(
                send(
                    "update",
                    "c_upd_bad2",
                    "r_upd_bad2",
                    json!({"todoId": "todo_busy", "title": "不应修改"})
                )
                .await
                .is_err()
            );
            assert!(
                send(
                    "update",
                    "c_upd_bad3",
                    "r_upd_bad3",
                    json!({"todoId": "todo_created_1", "title": "版本错", "expectedVersion": 99})
                )
                .await
                .is_err()
            );

            let updated = send(
                "update",
                "c_upd_1",
                "r_upd_1",
                json!({"todoId": "todo_created_1", "title": "补齐写命令v2", "date": "undated", "owner": "me", "status": "review", "expectedVersion": 1}),
            )
            .await
            .expect("update");
            let updated_item = &updated.data.as_ref().unwrap()["item"];
            assert_eq!(updated_item["title"], "补齐写命令v2");
            assert_eq!(updated_item["date"], "");
            assert_eq!(updated_item["owner"], "me");
            assert_eq!(updated_item["status"], "review");
            assert_eq!(updated_item["version"], 2);

            // 3. Done transitions to done, second done is idempotent without bumping version
            assert!(
                send("done", "c_done_busy", "r_done_busy", json!({"todoId": "todo_busy"}))
                    .await
                    .is_err()
            );
            let first_done = send(
                "done",
                "c_done_1",
                "r_done_1",
                json!({"todoId": "todo_created_1"}),
            )
            .await
            .expect("done");
            assert_eq!(first_done.data.as_ref().unwrap()["alreadyDone"], false);
            assert_eq!(first_done.data.as_ref().unwrap()["item"]["status"], "done");
            assert_eq!(first_done.data.as_ref().unwrap()["item"]["version"], 3);

            let second_done = send(
                "done",
                "c_done_2",
                "r_done_2",
                json!({"todoId": "todo_created_1"}),
            )
            .await
            .expect("idempotent done");
            assert_eq!(second_done.data.as_ref().unwrap()["alreadyDone"], true);
            assert_eq!(second_done.data.as_ref().unwrap()["item"]["version"], 3);

            // 4. Delete requires confirmation card; unapproved delete is Forbidden; running todo fails preview
            let unapproved_del = json!({"type":"cli.todo.call","ref":"pi:s","command":"delete","callId":"c_del_no","args":{"todoId":"todo_created_1"}});
            let unapproved_req = Request::parse("dev", &unapproved_del).unwrap();
            assert!(
                cli.execute(&ctx, &live, &unapproved_req, "r_del_no", &call())
                    .await
                    .is_err()
            );

            let busy_del = json!({"type":"cli.todo.call","ref":"pi:s","command":"delete","callId":"c_del_busy","args":{"todoId":"todo_busy"}});
            let busy_req = Request::parse("dev", &busy_del).unwrap();
            assert!(cli.preview(&ctx, &live, &busy_req, &call()).await.is_err());

            let del_frame = json!({"type":"cli.todo.call","ref":"pi:s","command":"delete","callId":"c_del_ok","args":{"todoId":"todo_created_1","expectedVersion":3}});
            let mut del_req = Request::parse("dev", &del_frame).unwrap();
            del_req
                .confirm(&ctx, &live, "del_confirm_key", &cli, &ApproveAll, &call())
                .await
                .expect("confirm");
            let del_reply = cli
                .execute(&ctx, &live, &del_req, "r_del_ok", &call())
                .await
                .expect("delete");
            assert_eq!(del_reply.data.as_ref().unwrap()["deleted"], true);
            assert_eq!(del_reply.data.as_ref().unwrap()["id"], "todo_created_1");

            // Verify todo_events and sync_event were recorded
            let event_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM app.todo_events WHERE wid=$1 AND todo_id='todo_created_1'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(event_count, 3);
            let sync_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM app.sync_event WHERE wid=$1 AND kind='state'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(sync_count > 0);
        }
        isolated(scenario).await;
    }
}
