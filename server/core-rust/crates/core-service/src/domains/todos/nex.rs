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
        _: &'a WorkspaceContext,
        _: &'a Live,
        _: &'a Request<'_>,
        _: &'a Call,
    ) -> Pending<'a, Preview> {
        Box::pin(async { Err(CoreError::Forbidden) })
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
                    let id = ["todoId", "id"]
                        .iter()
                        .find_map(|k| {
                            req.args[*k]
                                .as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        })
                        .ok_or_else(|| todos::invalid("缺少待办 ID，用法: nex todo show <id>"))?;
                    let mut tx = self.store.read(ctx).await?;
                    let item = tx.nex_todo_item(id, &today).await?;
                    let channel = self.channel.source(&mut tx, id).await?;
                    Ok(show(&today, item, channel))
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
            if req.command != Command::Todo(Todo::LinuxCommand) {
                return Err(CoreError::Forbidden);
            }
            let mut tx = self.store.read(ctx).await?;
            if tx.cli_command_receipt(req).await?
                != core_store::domains::cli_environment::CommandReceipt::Committed(
                    receipt.to_owned(),
                )
            {
                return Err(CoreError::Forbidden);
            }
            tx.previous_linux_pairing(receipt, &req.key, live.generation)
                .await?;
            Err(todos::invalid("一次性配对码已签发，请重新发起接入命令"))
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
}
