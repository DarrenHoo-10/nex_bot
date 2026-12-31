use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{Database, call, isolated},
};
use core_domain::{
    access::{Grant, GrantVerifier, Session, SignedEnvelope, Verification, WorkspaceContext},
    ports::{Authorize, Call},
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
struct Owner(Uuid, Principal, bool);
impl GrantVerifier for Owner {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            self.1.clone(),
            Default::default(),
            1,
            self.2.then_some(Session {
                id: "owner".into(),
                version: 1,
            }),
        ))
    }
}
async fn context(wid: Uuid) -> WorkspaceContext {
    principal(wid, Principal::User("local-owner".into()), true)
        .await
        .expect("owner")
}
async fn principal(wid: Uuid, actor: Principal, session: bool) -> Result<WorkspaceContext> {
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: session.then(|| "owner".into()),
        session_version: session.then_some(1),
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "test".into(),
    })
    .expect("request");
    Owner(wid, actor, session)
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: b"fixture",
            },
            "POST",
            RouteId("/fixture"),
            &call(),
        )
        .await
}
const SEED:&str="INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','local-owner','active'),(app.current_wid(),'c','personal','local-owner','active'),(app.current_wid(),'d','personal','local-owner','active');";

use core_domain::domains::todos::Pending;
use std::sync::atomic::{AtomicI64, Ordering};

#[derive(Default)]
struct Adapter {
    boundary: AtomicI64,
    starts: AtomicI64,
    recovered: AtomicI64,
    dispatch_inputs: std::sync::Mutex<Vec<(String, String)>>,
}
impl<M: Send> Reader<PgTx<M>> for Adapter {
    fn bot<'a>(&'a self, _: &'a mut PgTx<M>, b: &'a str) -> Pending<'a, Bot> {
        Box::pin(async move {
            Ok(Bot {
                name: b.into(),
                external: b == "d",
                ready: true,
            })
        })
    }
    fn joined<'a>(&'a self, _: &'a mut PgTx<M>, _: &'a str, _: &'a str) -> Pending<'a, i64> {
        Box::pin(async move { Ok(self.boundary.load(Ordering::Relaxed)) })
    }
}
impl Runtime<PgWrite> for Adapter {
    fn pending_answers<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        group: &'a str,
    ) -> Pending<'a, Vec<PendingAnswer>> {
        Box::pin(async move {
            let rows:Vec<(String,String)>=sqlx::query_as("SELECT id,quote_id FROM app.group_messages WHERE wid=$1 AND group_id=$2 AND content='pending answer'").bind(tx.context().wid()).bind(group).fetch_all(tx.connection()).await.map_err(db_error)?;
            Ok(rows
                .into_iter()
                .map(|(answer, message)| PendingAnswer {
                    id: "dispatch".into(),
                    bot: "b".into(),
                    message,
                    answer,
                })
                .collect())
        })
    }
    fn membership<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        bot: &'a str,
        joined: Option<i64>,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            if bot == "d" {
                self.boundary.store(joined.unwrap_or(-1), Ordering::Relaxed)
            }
            Ok(())
        })
    }
    fn ancestors<'a>(&'a self, _: &'a mut PgWrite, t: &'a str) -> Pending<'a, Vec<String>> {
        Box::pin(async move { Ok(vec![t.into()]) })
    }
    fn start<'a>(&'a self, tx: &'a mut PgWrite, work: Delivery<'a>) -> Pending<'a, Admission> {
        Box::pin(async move {
            assert!(!work.content.is_empty());
            if work.dispatch.is_some() {
                self.dispatch_inputs
                    .lock()
                    .unwrap()
                    .push((work.bot.into(), work.content.clone()));
            }
            if work.message["content"] == "busy item" {
                return Err(CoreError::Busy);
            }
            if work.message["content"] == "bad item" {
                sqlx::query("SELECT 1/0")
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
            }
            let conversation = work
                .conversation
                .map(str::to_owned)
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            let wid = tx.context().wid();
            sqlx::query("INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES($1,$2,$3,'local-owner','open') ON CONFLICT DO NOTHING")
            .bind(wid).bind(&conversation).bind(work.bot).execute(tx.connection()).await.map_err(db_error)?;
            sqlx::query("INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at) VALUES($1,$2,$3,'local-owner',$4,'running',1,100)")
            .bind(wid).bind(&work.source).bind(work.bot).bind(&conversation).execute(tx.connection()).await.map_err(db_error)?;
            self.starts.fetch_add(1, Ordering::Relaxed);
            Ok(Admission::Started {
                conversation,
                task: work.source,
            })
        })
    }
    fn task<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str, op: &'static str) -> Pending<'a, ()> {
        Box::pin(async move {
            if op == "cancel" {
                sqlx::query("UPDATE app.tasks SET status='cancelled',ended_at=5 WHERE wid=$1 AND id=$2 AND ended_at IS NULL").bind(tx.context().wid()).bind(task).execute(tx.connection()).await.map_err(db_error)?;
            } else {
                if op == "recover" {
                    self.recovered.fetch_add(1, Ordering::Relaxed);
                }
                assert!(matches!(op, "recover" | "resume"))
            }
            Ok(())
        })
    }
    fn dispatch<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        group: &'a str,
        op: &'static str,
        info: Value,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            match op {
                "claim-review" | "review-active" | "current-review" | "validate-followup" => {
                    tx.team_group_dispatch(group, op, &info).await
                }
                _ => Ok(matches!(op, "stop" | "transfer")),
            }
        })
    }
    fn erase<'a>(&'a self, _: &'a mut PgWrite, g: &'a str, _: bool) -> Pending<'a, Vec<String>> {
        Box::pin(async move { Ok(vec![format!("cleanup:{g}")]) })
    }
    fn cleanup<'a>(&'a self, _: &'a mut PgWrite, id: &'a str) -> Pending<'a, bool> {
        Box::pin(async move { Ok(id.starts_with("cleanup:")) })
    }
    fn audit<'a>(
        &'a self,
        _: &'a mut PgWrite,
        op: &'static str,
        _: &'a str,
        _: Value,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            assert!(op.starts_with("group."));
            Ok(())
        })
    }
    fn public_prose(&self, content: &str) -> String {
        content
            .replace("private-session", "[filtered]")
            .trim()
            .to_owned()
    }
    fn mime(&self, b: &[u8]) -> Result<String> {
        if b == b"test" {
            Ok("text/plain".into())
        } else {
            Err(CoreError::Invalid)
        }
    }
    fn read_file(&self, name: &str, _: &str, base64: &str) -> Result<Value> {
        assert!(base64 == "dGVzdA==");
        Ok(json!({"name":name}))
    }
}
async fn complete(tx: &mut PgWrite, svc: &Services<'_>, stage: &str) -> String {
    let task:String=sqlx::query_scalar("UPDATE app.tasks t SET status='succeeded',result_summary='answer',ended_at=5
        FROM app.group_deliveries d WHERE t.wid=$1 AND t.wid=d.wid AND d.task_id=t.id AND d.stage=$2 AND d.status='running' RETURNING t.id")
        .bind(tx.context().wid()).bind(stage).fetch_one(tx.connection()).await.expect("running");
    tx.settle_group(svc, &task).await.expect("settle");
    sqlx::query_scalar("SELECT id FROM app.group_messages WHERE wid=$1 AND source_task=$2")
        .bind(tx.context().wid())
        .bind(task)
        .fetch_one(tx.connection())
        .await
        .expect("reply")
}
#[tokio::test]
async fn discussion_replay_restart_and_transfer() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &fence, SEED).await;
        assert!(db.other.write(&ctx, &fence).await.is_err());
        let p = Adapter::default();
        let key = VaultKey::from_root(&[1; 32], None).expect("key");
        let svc = Services {
            port: &p,
            key: &key,
        };
        let denied = crate::test_support::workspace(db.wid, 1).0;
        assert!(
            store
                .write(&denied, &fence)
                .await
                .expect("tx")
                .group_command(&svc, "list", &json!({}))
                .await
                .is_err()
        );
        let mut tx = store.write(&ctx, &fence).await.expect("tx");
        let g = tx
            .group_command(
                &svc,
                "create",
                &json!({"name":"test","clientId":"g","memberIds":["b","c"]}),
            )
            .await
            .expect("create");
        let id = get(&g, "id").expect("id");
        tx.commit().await.expect("save");
        let send = async || {
            let mut tx = store.write(&ctx, &fence).await?;
            let msg = tx
                .group_command(
                    &svc,
                    "send",
                    &json!({"groupId":id,"clientId":"one","discuss":"opinion","content":"ask"}),
                )
                .await?;
            tx.commit().await?;
            Ok::<_, CoreError>(msg)
        };
        let (a, b) = tokio::join!(send(), send());
        assert_eq!(a.expect("send"), b.expect("replay"));
        {
            let mut discard = store.write(&ctx, &fence).await.expect("discard");
            discard
                .group_command(
                    &svc,
                    "send",
                    &json!({"groupId":id,"clientId":"rolled-back","content":"gap"}),
                )
                .await
                .expect("consume a number");
            // The dropped transaction discards the message, leaving a sequence gap.
        }
        let mut tx = store.write(&ctx, &fence).await.expect("tx");
        assert!(
            tx.group_command(
                &svc,
                "send",
                &json!({"groupId":id,"clientId":"one","content":"wrong"})
            )
            .await
            .is_err()
        );
        tx.drain_groups(&svc, false).await.expect("start");
        let task: String = sqlx::query_scalar(
            "SELECT task_id FROM app.group_deliveries WHERE wid=$1 AND stage='opinion'",
        )
        .bind(db.wid)
        .fetch_one(tx.connection())
        .await
        .expect("task");
        assert!(
            tx.check_group_tool(&p, &task, "device.exec", &json!({}))
                .await
                .is_err()
        );
        complete(&mut tx, &svc, "opinion").await;
        tx.commit().await.expect("before restart");
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1").bind(db.wid).execute(&db.admin).await.expect("expire");
        let store = db.fresh_store().await;
        let fence = ctx.claim(&store, &call()).await.expect("takeover");
        let mut tx = store.write(&ctx, &fence).await.expect("restarted");
        for _ in 0..2 {
            tx.drain_groups(&svc, true).await.expect("recover");
        }
        assert_eq!(p.starts.load(Ordering::Relaxed), 2);
        let summary = complete(&mut tx, &svc, "summary").await;
        let quote: Value = sqlx::query_scalar(
            "SELECT to_jsonb(m) FROM app.group_messages m WHERE wid=$1 AND id=$2",
        )
        .bind(db.wid)
        .bind(&summary)
        .fetch_one(tx.connection())
        .await
        .expect("summary");
        let mut fresh = quote.clone();
        fresh["quote_id"] = quote["id"].clone();
        fresh["route"] = json!("discuss");
        let room = tx.room(&p, id).await.expect("room");
        let material = tx
            .group_material(
                &key,
                &room,
                &fresh,
                room.member("b").expect("lead"),
                "summary",
                (0, None),
            )
            .await
            .expect("fresh");
        assert!(!material.contains("上一轮意见："));
        let mut data = json!({"groupId":id,"clientId":"second","discuss":"respond","quoteId":summary,"content":"one more"});
        let second = tx
            .group_command(&svc, "send", &data)
            .await
            .expect("respond");
        data["clientId"] = json!("third");
        assert_eq!(
            tx.group_command(&svc, "send", &data)
                .await
                .expect("duplicate tap"),
            second
        );
        tx.drain_groups(&svc, false).await.expect("responders");
        tx.group_command(
            &svc,
            "update",
            &json!({"groupId":id,"clientId":"lead","version":1,"leadId":"c"}),
        )
        .await
        .expect("transfer");
        tx.group_command(
            &svc,
            "stop",
            &json!({"groupId":id,"clientId":"stop","messageId":second["id"]}),
        )
        .await
        .expect("stop");
        tx.drain_groups(&svc, true).await.expect("recheck");
        let history = tx
            .group_command(&svc, "history", &json!({"groupId":id}))
            .await
            .expect("history");
        assert_eq!(history["messages"].as_array().expect("messages").len(), 4);
        let rows = &history["messages"];
        let seq = num(&rows[1], "seq").expect("second");
        assert!(seq > num(&rows[0], "seq").expect("first") + 1);
        let through = tx
            .group_command(
                &svc,
                "history",
                &json!({"groupId":id,"through":rows[1]["id"]}),
            )
            .await
            .expect("inclusive history");
        assert_eq!(through["messages"], json!([rows[0], rows[1]]));
        let before = tx
            .group_command(&svc, "history", &json!({"groupId":id,"before":seq}))
            .await
            .expect("exclusive history");
        assert_eq!(before["messages"], json!([rows[0]]));
        assert_eq!(history["group"]["leadId"], "c");
        assert_eq!(p.starts.load(Ordering::Relaxed), 3);
        tx.commit().await.expect("done");
    }
    isolated(scenario).await;
}
#[tokio::test]
async fn external_join_files_consent_and_handoff_charges() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &fence, SEED).await;
        assert!(db.other.write(&ctx, &fence).await.is_err());
        let p = Adapter::default();
        let key = VaultKey::from_root(&[1; 32], None).expect("key");
        let svc = Services {
            port: &p,
            key: &key,
        };
        let mut tx = store.write(&ctx, &fence).await.expect("tx");
        let g = tx
            .group_command(
                &svc,
                "create",
                &json!({"name":"test","clientId":"g","memberIds":["b","c"]}),
            )
            .await
            .expect("create");
        let id = get(&g, "id").expect("id");
        let file = tx
            .group_command(
                &svc,
                "upload",
                &json!({"groupId":id,"name":"f","data":"dGVzdA=="}),
            )
            .await
            .expect("upload");
        let msg = tx
            .group_command(
                &svc,
                "send",
                &json!({"groupId":id,"clientId":"q","content":"before","fileIds":[file["id"]]}),
            )
            .await
            .expect("send");
        let query = json!({"groupId":id,"attachmentId":file["id"]});
        assert_eq!(
            tx.group_command(&svc, "file", &query).await.expect("read")["name"],
            "f"
        );
        sqlx::query("UPDATE app.native_groups SET dispatch_consent=1 WHERE wid=$1")
            .bind(db.wid)
            .execute(tx.connection())
            .await
            .expect("allow");
        tx.group_command(
            &svc,
            "update",
            &json!({"groupId":id,"version":1,"clientId":"add","memberIds":["b","c","d"]}),
        )
        .await
        .expect("add");
        let outsider = Actor {
            session: "ext-bot:d",
            bot: Some("d"),
            task: None,
            operation: None,
        };
        assert!(
            tx.handle_group(&svc, "file", &query, &outsider)
                .await
                .is_err()
        );
        let hist = tx
            .handle_group(&svc, "history", &query, &outsider)
            .await
            .expect("history");
        assert_eq!(hist["messages"], json!([]));
        assert!(tx.room(&p, id).await.expect("room").raw["dispatch_consent"].is_null());
        tx.drain_groups(&svc, false).await.expect("start");
        let task: String = sqlx::query_scalar(
            "SELECT task_id FROM app.group_deliveries WHERE wid=$1 AND stage='reply'",
        )
        .bind(db.wid)
        .fetch_one(tx.connection())
        .await
        .expect("task");
        assert!(matches!(
            tx.check_group_tool(&p, &task, "cli.start", &json!({}))
                .await
                .expect("wait"),
            ToolPermission::ConsentRequired(_)
        ));
        tx.group_command(
            &svc,
            "dispatch-consent",
            &json!({"groupId":id,"allow":true}),
        )
        .await
        .expect("allow");
        for i in [1, 1, 2, 3, 4] {
            tx.group_tool(&svc,&json!({"task_id":task,"id":format!("call:{i}"),"bot_id":"b","tool_name":"group.send"}),
            &json!({"groupId":id,"content":"relay","mentions":["c"]}),"owner").await.expect("handoff");
        }
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.group_handoffs WHERE wid=$1 AND root_id=$2",
        )
        .bind(db.wid)
        .bind(get(&msg, "rootId").expect("root"))
        .fetch_one(tx.connection())
        .await
        .expect("count");
        assert_eq!(count, 3);
        tx.group_command(
            &svc,
            "stop",
            &json!({"groupId":id,"clientId":"stop","messageId":msg["id"]}),
        )
        .await
        .expect("stop");
        tx.drain_groups(&svc, true).await.expect("resume");
        assert_eq!(p.starts.load(Ordering::Relaxed), 1);
        let delete = json!({"groupId":id,"version":2,"clientId":"delete"});
        for _ in 0..2 {
            tx.group_command(&svc, "delete", &delete)
                .await
                .expect("delete");
        }
        tx.commit().await.expect("done");
    }
    isolated(scenario).await;
}
#[tokio::test]
async fn external_ticket_retirement_and_withdrawal() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &fence, SEED).await;
        assert!(db.other.write(&ctx, &fence).await.is_err());
        let p = Adapter::default();
        let key = VaultKey::from_root(&[3; 32], None).expect("key");
        let svc = Services {
            port: &p,
            key: &key,
        };
        let mut tx = store.write(&ctx, &fence).await.expect("tx");
        let room = tx
            .group_command(
                &svc,
                "create",
                &json!({"name":"test","clientId":"ext","memberIds":["b","c","d"]}),
            )
            .await
            .expect("create");
        let id = get(&room, "id").expect("room");
        let msg = tx
            .group_command(
                &svc,
                "send",
                &json!({"groupId":id,"mentions":["d"],"content":"notice","clientId":"notify"}),
            )
            .await
            .expect("message");
        tx.drain_groups(&svc, false).await.expect("enqueue");
        tx.commit().await.expect("commit");
        let mut tx = store.write(&ctx, &fence).await.expect("tx");
        let mut due = tx.claim_due("groups.external", 5).await.expect("claim");
        assert_eq!(due.len(), 1);
        let a = due.remove(0);
        assert_eq!(
            tx.external_group_material(&svc, &a.payload_ref, &a.key)
                .await
                .expect("read"),
            "notice"
        );
        tx.bind_group_session("session", id).await.expect("label");
        tx.retire_group_lead(&p, "b").await.expect("retire");
        sqlx::query("UPDATE app.bots SET status='archived' WHERE wid=$1 AND id='b'")
            .bind(db.wid)
            .execute(tx.connection())
            .await
            .expect("inactive");
        let room = tx
            .group_command(&svc, "get", &json!({"groupId":id}))
            .await
            .expect("view");
        assert_eq!(room["leadId"], "c");
        assert_eq!(room["version"], 2);
        let message = get(&msg, "id").expect("message");
        sqlx::query("UPDATE app.group_messages SET deleted_at=100 WHERE wid=$1 AND id=$2")
            .bind(db.wid)
            .bind(message)
            .execute(tx.connection())
            .await
            .expect("withdraw");
        tx.group_messages_deleted(&p, id, &[message.into()])
            .await
            .expect("invalidation");
        assert!(
            tx.external_group_material(&svc, &a.payload_ref, &a.key)
                .await
                .is_err()
        );
        tx.drain_groups(&svc, true).await.expect("cleanup");
        tx.commit().await.expect("commit");
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1").bind(db.wid).execute(&db.admin).await.expect("expire");
        let store = db.fresh_store().await;
        let fence = ctx.claim(&store, &call()).await.expect("takeover");
        let mut tx = store.write(&ctx, &fence).await.expect("new writer");
        tx.drain_groups(&svc, true).await.expect("restart");
        assert!(
            tx.external_group_material(&svc, &a.payload_ref, &a.key)
                .await
                .is_err()
        );
        let history = tx
            .group_command(&svc, "history", &json!({"groupId":id}))
            .await
            .expect("history");
        assert_eq!(history["messages"], json!([]));
        tx.commit().await.expect("done");
    }
    isolated(scenario).await;
}

#[path = "board_tests.rs"]
mod board_tests;
#[path = "review_tests.rs"]
mod review_tests;
#[path = "routing_tests.rs"]
mod routing_tests;
