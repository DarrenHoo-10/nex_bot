use core_domain::{
    CoreError, Result,
    access::WorkspaceContext,
    domains::{
        cli_environment::{Pending, calls::*},
        todos::nex::{authorize, reply},
        vault::{self, VaultKey, fields, string, version},
    },
    ports::Call,
};
use core_store::{
    Store, WriteTx,
    domains::vault::{
        CardLookup,
        nex::{Outcome, target},
    },
    postgres::PgStore,
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use time::OffsetDateTime;
use tokio::time::{Instant, sleep_until};

pub struct NexSecrets {
    pub store: PgStore,
    pub key: Arc<VaultKey>,
    pub hub: Option<crate::domains::cli_sessions::Hub>,
}

fn iso(time: &Value) -> Result<String> {
    let Some(ms) = time.as_i64().filter(|n| *n != 0) else {
        return Ok("无".into());
    };
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .map_err(|_| CoreError::Internal)?
        .format(time::macros::format_description!(
            "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z"
        ))
        .map_err(|_| CoreError::Internal)
}
fn summary(item: &Value, detail: bool) -> Result<String> {
    let mut names = vec![];
    for field in fields(&item["form"])? {
        let key = string(field, "key")?;
        let kind = string(field, "type")?;
        names.push(if detail {
            format!(
                "{key}({}, {kind}{})",
                string(field, "label")?,
                if field["required"] == true {
                    ", 必填"
                } else {
                    ""
                }
            )
        } else {
            format!("{key}({kind})")
        });
    }
    let title = format!(
        "{}  v{}  {}",
        string(item, "id")?,
        item["version"],
        string(item, "scene")?
    );
    Ok(if detail {
        format!(
            "{title}\n字段：{}\n最近使用：{}",
            names.join("、"),
            iso(&item["lastUsedAt"])?
        )
    } else {
        format!("{title}  [{}]", names.join(", "))
    })
}
fn response(op: Secret, item: Value) -> Result<Reply> {
    if op == Secret::Delete && item["scene"].is_null() {
        return Ok(reply(Some("已完成".into()), Some(json!({"item":item}))));
    }
    let scene = string(&item, "scene")?;
    if matches!(op, Secret::Request | Secret::Reveal) {
        let id = string(&item, "requestId")?;
        let mut data = json!({"requestId":id,"status":"pending","scene":scene});
        let text = if op == Secret::Request {
            data["update"] = item["update"].clone();
            format!("已在 NexBot 发起填写卡「{scene}」（{id}），填写完成后将自动通知当前会话。")
        } else {
            format!("已在 NexBot 发起查看卡「{scene}」（{id}），由用户在应用中查看。")
        };
        return Ok(reply(Some(text), Some(data)));
    }
    let id = string(&item, "id")?;
    let text = match op {
        Secret::Put => format!("已保存「{scene}」（{id}，v{}）", item["version"]),
        Secret::Rename => format!("已重命名为「{scene}」（{id}，v{}）", item["version"]),
        Secret::Delete => format!("已删除「{scene}」（{id}），30 天内可在设置页恢复。"),
        Secret::Show => summary(&item, true)?,
        _ => return Err(CoreError::Forbidden),
    };
    Ok(reply(Some(text), Some(json!({"item":item}))))
}

impl NexSecrets {
    async fn wait(
        &self,
        ctx: &WorkspaceContext,
        req: &Request<'_>,
        rid: &str,
        until: Instant,
        call: &Call,
    ) -> Result<Reply> {
        let end = call.deadline.min(until);
        let mut notices = self.store.subscribe();
        loop {
            let card=async{
                let mut read=self.store.read(ctx).await?;
                let card=read.vault_card(CardLookup::Id(rid)).await?.ok_or(CoreError::NotFound)?;
                match card["status"].as_str(){
                    Some("pending")=>Ok(None),
                    Some("provided")=>{
                        let id=string(&card,"itemId")?;
                        let item=read.vault_item(id,true).await?;
                        let scene=string(&item,"scene")?;
                        let names=fields(&item["form"])?.iter().map(|f|string(f,"key")).collect::<Result<Vec<_>>>()?;
                        Ok(Some(reply(Some(format!("已保存「{scene}」（{id}，v{}）",item["version"])),
                            Some(json!({"status":"provided","requestId":rid,"itemId":id,"scene":scene,"version":item["version"],"fields":names})))))
                    }
                    Some("dismissed")=>{
                        let mut out=reply(None,Some(json!({"status":"dismissed","requestId":rid})));
                        out.error=Some("用户取消了密钥填写".into());
                        Ok(Some(out))
                    }
                    _=>Err(vault::error(409,"该卡片已处理或已失效")),
                }
            }.await;
            match card {
                Ok(Some(mut out)) => {
                    let (ctx, store, session, id) = (
                        ctx.clone(),
                        self.store.clone(),
                        req.key.clone(),
                        rid.to_owned(),
                    );
                    out.undelivered = Some(Box::new(move || {
                        // Process death is covered by the durable 30s deadline.
                        tokio::spawn(async move {
                            let deadline = Call {
                                deadline: Instant::now() + Duration::from_secs(2),
                                cancel: Default::default(),
                            };
                            let f = ctx.claim(&store, &deadline).await?;
                            let mut tx = store.write(&ctx, &f).await?;
                            tx.release_cli_wait(&session, &id).await?;
                            tx.commit().await?;
                            Ok::<(), CoreError>(())
                        });
                    }));
                    return Ok(out);
                }
                Ok(None) | Err(CoreError::Busy) => {}
                Err(e) => return Err(e),
            }
            if Instant::now() >= end {
                return Err(vault::error(408, "等待用户填写超时"));
            }
            tokio::select! {
                _=call.cancel.cancelled()=>return Err(CoreError::Busy),
                _=sleep_until(end.min(Instant::now()+Duration::from_millis(500)))=>{},
                _=notices.recv()=>{},
            }
        }
    }
    async fn finish(
        &self,
        ctx: &WorkspaceContext,
        req: &Request<'_>,
        op: Secret,
        out: Outcome,
        call: &Call,
    ) -> Result<Reply> {
        match out {
            Outcome::Material(data) => Ok(reply(None, Some(data))),
            Outcome::Saved(v) => response(op, v),
            Outcome::Waiting(id, until) => self.wait(ctx, req, &id, until, call).await,
            Outcome::Ack => Ok(reply(None, None)),
            Outcome::Replay(_) => Err(CoreError::Internal),
        }
    }
}
impl Commands for NexSecrets {
    fn preview<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a Live,
        req: &'a Request<'_>,
        call: &'a Call,
    ) -> Pending<'a, Preview> {
        Box::pin(async move {
            authorize(ctx, live, req, call)?;
            let id = target(req);
            let item = self.store.read(ctx).await?.vault_item(id, true).await?;
            let scene = string(&item, "scene")?;
            let (label, detail) = match req.command {
                Command::Secret(Secret::Delete) => {
                    ("删除", "删除后将移入最近删除，30 天内可在设置页恢复。")
                }
                Command::Secret(Secret::Put) => {
                    ("更新", "由当前 NexAgent 会话发起的密钥更新请求。")
                }
                _ => return Err(CoreError::Forbidden),
            };
            Ok(Preview {
                snapshot: None,
                id: id.into(),
                version: version(&item["version"])?,
                summary: format!("{label}密钥「{scene}」（{id}）"),
                detail: detail.into(),
            })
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
            let Command::Secret(op) = req.command else {
                return Err(CoreError::Forbidden);
            };
            if op == Secret::List {
                let query = req.args["query"].as_str().unwrap_or("").trim();
                let mut rows = self.store.read(ctx).await?.vault_list(query).await?;
                let items = rows["items"].take();
                let lines = items
                    .as_array()
                    .ok_or(CoreError::Internal)?
                    .iter()
                    .map(|item| summary(item, false))
                    .collect::<Result<Vec<_>>>()?;
                let text = if !lines.is_empty() {
                    lines.join("\n")
                } else if query.is_empty() {
                    "暂无已保存的密钥。".into()
                } else {
                    format!("没有匹配「{query}」的密钥。")
                };
                return Ok(reply(Some(text), Some(json!({"items":items}))));
            }
            if op == Secret::Show {
                let item = self
                    .store
                    .read(ctx)
                    .await?
                    .vault_detail(target(req))
                    .await?;
                if !item["deletedAt"].is_null() {
                    return Err(vault::error(404, "密钥已删除"));
                }
                return response(op, item);
            }
            let f = ctx.claim(&self.store, call).await?;
            let mut tx = self.store.write(ctx, &f).await?;
            let outcome = tx.nex_vault_write(&self.key, live, req, receipt).await?;
            if let Outcome::Replay(prior) = outcome {
                drop(tx);
                return self.replay(ctx, live, req, &prior, call).await;
            }
            call.check()?;
            tx.commit().await?;
            if matches!(op, Secret::Request | Secret::Reveal)
                && let Some(hub) = &self.hub
            {
                let _ = hub.sync_vault_cli_requests().await;
            }
            self.finish(ctx, req, op, outcome, call).await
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
            let Command::Secret(op) = req.command else {
                return Err(CoreError::Forbidden);
            };
            let value = self
                .store
                .read(ctx)
                .await?
                .nex_vault_replay(live, req, receipt)
                .await?;
            self.finish(ctx, req, op, value, call).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::todos::tests::job_context;
    use core_store::{
        domains::vault::Decision,
        postgres::fixture::{Database, call, isolated},
    };
    use serde_json::json;
    use uuid::Uuid;
    struct Confirm(std::sync::Mutex<Live>);
    impl Confirm {
        fn current(live: &Live) -> Arc<Self> {
            Arc::new(Self(std::sync::Mutex::new(session(
                live.socket,
                live.generation,
            ))))
        }
        fn bind(self: &Arc<Self>, req: &mut Request<'_>, live: &Live) {
            let sessions = self.clone();
            let key = req.key.clone();
            let (socket, generation) = (live.socket, live.generation);
            req.bind_write_check(Arc::new(move || {
                sessions
                    .is_current(&key, socket, generation)
                    .then_some(())
                    .ok_or(SESSION_ENDED)
            }));
        }
        fn rotate(&self) {
            self.0.lock().expect("rotate").generation = Uuid::new_v4();
        }
    }
    impl LiveSessions for Confirm {
        fn is_current(&self, key: &str, socket: Uuid, generation: Uuid) -> bool {
            let live = self.0.lock().expect("session");
            live.allows(key, socket) && live.generation == generation
        }
        fn confirm<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            live: &'a Live,
            card: Confirmation<'a>,
            _: &'a Call,
        ) -> Pending<'a, bool> {
            Box::pin(async move {
                assert!(!card.preview.summary.contains("fixture-value"));
                Ok(self.is_current(&live.key, live.socket, live.generation))
            })
        }
        fn lookup<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a str,
            _: Uuid,
        ) -> Pending<'a, Option<Live>> {
            Box::pin(async { Err(CoreError::Forbidden) })
        }
    }
    fn session(socket: Uuid, generation: Uuid) -> Live {
        Live {
            key: "dev:pi:s".into(),
            socket,
            generation,
            stopped: false,
            live_in: "nexbot".into(),
            via: "rpc".into(),
            started_or_continued: true,
            project: None,
            group: GroupScope::Personal,
        }
    }

    #[tokio::test]
    async fn vault_write_waiting_for_receipt_rejects_a_rotated_session_without_a_receipt() {
        use core_store::domains::cli_environment::CommandReceipt;
        async fn scenario(db: Database) {
            let ctx = job_context(db.wid).await;
            let store = db.store().await;
            let f = ctx.claim(&store, &call()).await.expect("claim");
            db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());").await;
            let cli = NexSecrets {
                store,
                key: Arc::new(VaultKey::from_root(&[5; 32], None).expect("key")),
                hub: None,
            };
            let socket = Uuid::new_v4();
            let generation = Uuid::new_v4();
            let live = session(socket, generation);
            let current = Confirm::current(&live);
            let frame = json!({"type":"cli.secret.call","ref":"pi:s","command":"put","callId":"queued",
                "args":{"scene":"Queued","fields":[{"key":"p","type":"password","label":"PIN"}],"values":{"p":"fixture-value"}}});
            let mut req = Request::parse("dev", &frame).expect("parse");
            assert_eq!(
                cli.execute(&ctx, &live, &req, "queued", &call())
                    .await
                    .err(),
                Some(SESSION_ENDED)
            );
            current.bind(&mut req, &live);
            let mut hold = db.admin.begin().await.unwrap();
            sqlx::query("LOCK TABLE app.inbound_receipt IN SHARE MODE")
                .execute(&mut *hold)
                .await
                .unwrap();
            let rotate = async {
                tokio::time::timeout(Duration::from_secs(1), async {
                    while !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM pg_locks
                        WHERE locktype='relation' AND relation='app.inbound_receipt'::regclass AND NOT granted AND database=(SELECT oid FROM pg_database WHERE datname=current_database()))")
                        .fetch_one(&db.admin).await.expect("waiters") {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                }).await.expect("writer queued");
                current.rotate();
                hold.commit().await.expect("release");
            };
            let request_call = call();
            let (result, ()) = tokio::join!(
                cli.execute(&ctx, &live, &req, "queued", &request_call),
                rotate
            );
            assert_eq!(result.err(), Some(SESSION_ENDED));

            // A rotation after the business write must also roll back its receipt.
            let live = session(socket, current.0.lock().expect("new session").generation);
            current.bind(&mut req, &live);
            let mut tx = cli.store.write(&ctx, &f).await.expect("second writer");
            assert!(matches!(
                tx.nex_vault_write(&cli.key, &live, &req, "queued").await,
                Ok(Outcome::Saved(_))
            ));
            current.rotate();
            assert_eq!(tx.commit().await.err(), Some(SESSION_ENDED));
            let mut read = cli.store.read(&ctx).await.expect("check rollback");
            assert!(matches!(
                read.cli_command_receipt(&req).await.expect("receipt"),
                CommandReceipt::Missing
            ));
            assert_eq!(
                read.vault_list("").await.expect("no item")["items"],
                json!([])
            );
        }
        isolated(scenario).await;
    }

    #[tokio::test]
    async fn cli_approval_once_material_not_replayed_and_fill_ack() {
        async fn scenario(db: Database) {
            let ctx = job_context(db.wid).await;
            let store = db.store().await;
            let f = ctx.claim(&store, &call()).await.expect("claim");
            db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());").await;
            let live = session(Uuid::new_v4(), Uuid::new_v4());
            let cli = NexSecrets {
                store,
                key: Arc::new(VaultKey::from_root(&[5; 32], None).expect("key")),
                hub: None,
            };
            let confirm = Confirm::current(&live);
            let frame = |op: &str, r: &str, args: Value| json!({"type":"cli.secret.call","ref":"pi:s","command":op,"callId":r,"args":args});
            let send = async |op: &str, r: &str, args: Value| {
                let value = frame(op, r, args);
                let mut req = Request::parse("dev", &value).expect("parse");
                if !req.command.read_only() {
                    confirm.bind(&mut req, &live);
                }
                cli.execute(&ctx, &live, &req, r, &call()).await
            };
            let fields = json!([{"key":"p","type":"password","label":"PIN"}]);
            let input = json!({"scene":"Fixture","values":{"p":"fixture-value"},"fields":fields});
            let put = send("put", "p", input.clone())
                .await
                .expect("put")
                .data
                .expect("item");
            let id = &put["item"]["id"];
            assert!(!put.to_string().contains("fixture-value"));
            assert_eq!(
                send("put", "p", input)
                    .await
                    .expect("replay")
                    .data
                    .expect("item")["item"]["id"],
                *id
            );
            assert!(matches!(
                send("put", "p", json!({"scene":"changed"})).await,
                Err(CoreError::InputMismatch)
            ));
            for op in ["list", "show", "reveal"] {
                let result = send(op, op, json!({"id":id})).await.expect("safe metadata");
                assert!(
                    !result
                        .data
                        .expect("data")
                        .to_string()
                        .contains("fixture-value")
                );
            }
            let mat = json!({"itemId":id,"fields":["p"]});
            let material = send("material", "m", mat.clone())
                .await
                .expect("material")
                .data
                .expect("data");
            assert_eq!(material["values"]["p"], "fixture-value");
            assert_eq!(material["mask"][0]["label"], "Fixture·PIN");
            assert!(send("material", "m", mat).await.is_err());
            let del = frame("delete", "delete", json!({"id":id,"version":1}));
            let mut req = Request::parse("dev", &del).expect("delete");
            confirm.bind(&mut req, &live);
            assert!(
                cli.execute(&ctx, &live, &req, "delete", &call())
                    .await
                    .is_err()
            );
            req.confirm(&ctx, &live, "delete", &cli, &*confirm, &call())
                .await
                .expect("approved");
            send(
                "rename",
                "rename",
                json!({"id":id,"scene":"New","version":1}),
            )
            .await
            .expect("rename");
            assert!(matches!(
                cli.execute(&ctx, &live, &req, "delete", &call()).await,
                Err(CoreError::Conflict)
            ));
            let del = frame("delete", "confirmed", json!({"id":id,"version":2}));
            let mut del_req = Request::parse("dev", &del).expect("request");
            del_req
                .confirm(&ctx, &live, "confirmed", &cli, &*confirm, &call())
                .await
                .expect("approve deletion");
            confirm.bind(&mut del_req, &live);
            cli.execute(&ctx, &live, &del_req, "confirmed", &call())
                .await
                .expect("delete");
            let replayed = cli
                .replay(&ctx, &live, &del_req, "confirmed", &call())
                .await
                .expect("lost response")
                .data
                .expect("metadata");
            let item = &replayed["item"];
            assert_eq!(item["id"], *id);
            assert_eq!(item["version"], 3);
            assert!(item["deletedAt"].is_i64());
            assert_eq!(item.as_object().expect("metadata only").len(), 3);
            db.seed(&cli.store,&ctx,&f,"UPDATE app.vault_items SET deleted_at=NULL,version=version+1 WHERE wid=app.current_wid()").await;
            assert!(matches!(
                cli.replay(&ctx, &live, &del_req, "confirmed", &call())
                    .await,
                Err(CoreError::Conflict)
            ));

            let timed = frame(
                "request",
                "timed",
                json!({"scene":"Waiting","fields":fields,"wait":true,"timeoutMs":1000}),
            );
            let mut timed_req = Request::parse("dev", &timed).expect("request");
            confirm.bind(&mut timed_req, &live);
            let mut tx = cli.store.write(&ctx, &f).await.expect("issue");
            tx.nex_vault_write(&cli.key, &live, &timed_req, "timed")
                .await
                .expect("timed");
            tx.commit().await.expect("issued");
            tokio::time::sleep(Duration::from_millis(550)).await;
            let started = Instant::now();
            let result = cli.replay(&ctx, &live, &timed_req, "timed", &call()).await;
            assert_eq!(result.err(), Some(vault::error(408, "等待用户填写超时")));
            assert!(started.elapsed() < Duration::from_millis(950));
            assert_eq!(
                cli.replay(&ctx, &live, &timed_req, "timed", &call())
                    .await
                    .err(),
                Some(vault::error(408, "等待用户填写超时"))
            );
            let mut tx = cli.store.write(&ctx, &f).await.expect("fill");
            let fill = frame(
                "request",
                "fill",
                json!({"scene":"Second","fields":fields,"wait":true}),
            );
            let mut request = Request::parse("dev", &fill).expect("request");
            confirm.bind(&mut request, &live);
            let Outcome::Waiting(rid, _) = tx
                .nex_vault_write(&cli.key, &live, &request, "fill")
                .await
                .expect("issue")
            else {
                panic!("wait")
            };
            tx.commit().await.expect("pending");
            let outcome = cli
                .store
                .read(&ctx)
                .await
                .expect("read")
                .nex_vault_replay(&live, &request, "fill")
                .await
                .expect("same wait");
            assert!(
                matches!(outcome,Outcome::Waiting(ref id,until) if *id==rid && until>Instant::now())
            );
            let mut tx = cli.store.write(&ctx, &f).await.expect("fill");
            tx.vault_decide(
                &cli.key,
                &rid,
                Decision::Submit,
                &json!({"values":{"p":"fixture-value"}}),
                "user",
                None,
            )
            .await
            .expect("decide");
            tx.commit().await.expect("saved");
            let answer = cli
                .replay(&ctx, &live, &request, "fill", &call())
                .await
                .expect("reply");
            let data = answer.data.expect("provided");
            assert_eq!(data["fields"], json!(["p"]));
            assert!(!data.to_string().contains("fixture-value"));
            send("ack", "ack", json!({"requestId":rid}))
                .await
                .expect("ack");
        }
        isolated(scenario).await
    }
}
