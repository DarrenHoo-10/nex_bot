use super::*;
use crate::postgres::PgStore;
use organizer::{Domain, Material, Receipt::*, Source, Sources};

fn source(id: &str) -> Source {
    Source {
        domain: if id.starts_with('l') {
            Domain::Library
        } else {
            Domain::Memory
        },
        id: id.into(),
        version: 7,
    }
}
fn material(s: &Source) -> Material {
    Material {
        instruction: if s.id == "forgot" {
            "旧说明"
        } else {
            "提取事实"
        }
        .into(),
        content: match s.id.as_str() {
            "large" => "页".repeat(27000),
            "medium" => "页".repeat(14000),
            _ => format!("保密材料-{}", s.id),
        },
    }
}
impl Sources<PgWrite> for Adapter {
    fn material<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        s: &'a Source,
    ) -> super::Pending<'a, Option<Material>> {
        Box::pin(async move {
            assert!(
                !s.id.starts_with("header-only-"),
                "submission must not need material"
            );
            assert_eq!(bot, "b");
            if s.version != 7 {
                return Ok(None);
            }
            let marker: String = sqlx::query_scalar(
                "SELECT intro FROM app.external_bots WHERE wid=$1 AND bot_id=$2",
            )
            .bind(tx.context().wid())
            .bind(bot)
            .fetch_one(tx.connection())
            .await
            .map_err(db_error)?;
            if marker == s.id {
                return Ok(None);
            }
            let mut m = material(s);
            if marker == "changed" && s.id == "edit" {
                m.content.push('改');
            }
            Ok(Some(m))
        })
    }
    fn current<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        s: &'a Source,
        digest: &'a str,
    ) -> super::Pending<'a, bool> {
        Box::pin(async move {
            let marker: String = sqlx::query_scalar(
                "SELECT intro FROM app.external_bots WHERE wid=$1 AND bot_id=$2",
            )
            .bind(tx.context().wid())
            .bind(bot)
            .fetch_one(tx.connection())
            .await
            .map_err(db_error)?;
            Ok(bot == "b"
                && s.version == 7
                && digest.len() == 64
                && marker != s.id
                && !(marker == "changed" && s.id == "edit"))
        })
    }
    fn apply<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        s: &'a Source,
        answer: &'a Value,
    ) -> super::Pending<'a, organizer::Check> {
        Box::pin(async move {
            assert_eq!(bot, "b");
            assert_eq!(s.version, 7);
            // Count committed business effects, including an attempted write
            // before validation, without retaining any part of the answer.
            sqlx::query("UPDATE app.external_bots SET checkin_every_minutes=coalesce(checkin_every_minutes,0)+1 WHERE wid=$1 AND bot_id=$2")
                .bind(tx.context().wid()).bind(bot).execute(tx.connection()).await.map_err(db_error)?;
            if answer["slow"] == true {
                tokio::time::sleep(std::time::Duration::from_millis(820)).await;
            }
            if answer["retry"] == true {
                return Err(CoreError::Busy);
            }
            Ok(if answer["good"] == true {
                organizer::Check::Applied
            } else if answer["gone"] == true {
                organizer::Check::Dropped
            } else if let Some(line) = answer["line"].as_u64() {
                organizer::Check::Correction {
                    code: organizer::ErrorCode::InvalidReference,
                    detail: format!("第 {line} 行的来源编号超出范围"),
                }
            } else {
                organizer::Check::Correction {
                    code: organizer::ErrorCode::MissingSource,
                    detail: "来源不存在".into(),
                }
            })
        })
    }
}

struct Desk<'a> {
    svc: Services<'a>,
    store: PgStore,
    job: WorkspaceContext,
    bot: WorkspaceContext,
    token: String,
    signal: String,
}
impl<'a> Desk<'a> {
    async fn setup(db: &Database, key: &'a VaultKey) -> Self {
        let (grant, svc, store) = seed(db, "muse", key).await;
        let job = context(db.wid, Principal::Job(organizer::JOB.into())).await;
        let bot = context(db.wid, Principal::ExternalBot("b".into())).await;
        let t = Self {
            svc,
            store,
            job,
            bot,
            token: sha(get(&grant, "token").unwrap()),
            signal: sha(get(&grant, "signalKey").unwrap()),
        };
        let mut tx = t.writer(&t.bot).await;
        tx.external_signal(&t.svc, &t.signal, false).await.unwrap();
        tx.commit().await.unwrap();
        t
    }
    async fn writer(&self, c: &WorkspaceContext) -> PgWrite {
        let fence = c.claim(&self.store, &call()).await.unwrap();
        self.store.write(c, &fence).await.unwrap()
    }
    async fn enqueue(&self, ids: &[&str]) {
        let mut tx = self.writer(&self.job).await;
        for id in ids {
            let s = source(id);
            assert_eq!(
                tx.organizer_enqueue(self.svc.port, "b", &s, &material(&s))
                    .await
                    .unwrap(),
                Pending
            );
        }
        tx.commit().await.unwrap();
    }
    async fn tick(&self, advance: bool) -> Option<String> {
        let mut tx = self.writer(&self.job).await;
        if advance {
            sqlx::query(
                "UPDATE app.organizer_state SET gather_at=0 WHERE gather_at IS NOT NULL AND wid=$1",
            )
            .bind(self.job.wid())
            .execute(tx.connection())
            .await
            .unwrap();
        }
        tx.organizer_tick(&self.svc).await.unwrap();
        let result = tx
            .organizer_unread("b")
            .await
            .unwrap()
            .map(|id| format!("task:{id}"));
        tx.commit().await.unwrap();
        result
    }
    async fn request(&self, op: Op, chat: &str, data: Value) -> Value {
        let mut tx = self.writer(&self.bot).await;
        let mut r = req(op, data);
        r.object = chat.to_owned();
        let response = json_response(tx.external_api(&self.svc, &self.token, &r).await.unwrap());
        tx.commit().await.unwrap();
        response
    }
    async fn read(&self, chat: &str) -> Value {
        self.request(Op::ReadChat, chat, Value::Null).await
    }
    async fn status(&self, id: &str) -> organizer::Receipt {
        self.store
            .read(&self.job)
            .await
            .unwrap()
            .organizer_receipt(&source(id))
            .await
            .unwrap()
            .unwrap()
    }
    async fn change(&self, sql: &str) {
        let mut tx = self.writer(&self.job).await;
        sqlx::query(sql).execute(tx.connection()).await.unwrap();
        tx.commit().await.unwrap();
    }
    async fn restart(&mut self, db: &Database) {
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1")
            .bind(db.wid).execute(&db.admin).await.unwrap();
        self.store = db.fresh_store().await;
        self.job.claim(&self.store, &call()).await.unwrap();
    }
}

#[tokio::test]
async fn gathered_inbox_survives_boot_and_wake_is_not_reissued() {
    isolated(|db|async move{
        let key=VaultKey::from_root(&[6;32],None).unwrap();
        let mut t=Desk::setup(&db,&key).await;
        t.change("UPDATE app.external_bots SET wake_status='active',wake_url='https://wake.example/chat',wake_secret_enc='fixture'").await;
        t.enqueue(&["library","two","two"]).await;
        assert!(t.tick(false).await.is_none());
        t.restart(&db).await;
        let chat=t.tick(true).await.unwrap();
        assert_eq!(chat.len(),17);
        t.restart(&db).await;
        assert_eq!(t.tick(false).await.as_ref(),Some(&chat));
        let inbox=t.request(Op::Inbox,"",Value::Null).await;
        assert_eq!(inbox["chats"],json!([{"chatId":chat,"kind":"task","name":"后台整理任务","unread":1}]));
        let mut tx=t.writer(&t.bot).await;
        let signal=tx.external_signal(&t.svc,&t.signal,true).await.unwrap();
        assert_eq!(signal["wake"],true);
        assert!(signal["token"].as_str().unwrap().ends_with(&chat[5..]));
        tx.commit().await.unwrap();
        let first=t.request(Op::ReadChat,&chat,json!({"limit":1})).await;
        assert_eq!(first["hasMore"],true);
        assert!(first.to_string().contains("共 2 件"));
        t.restart(&db).await;
        let rest=t.read(&chat).await;
        assert_eq!(rest["messages"][0]["seq"],2);
        assert_eq!(rest.to_string().matches("提取事实").count(),1);
        assert!(rest.to_string().contains("保密材料-two"));
        assert_eq!(t.read(&chat).await["messages"][0]["seq"],1);
        assert_eq!(t.request(Op::Inbox,"",Value::Null).await["idle"],true);
        let mut tx=t.writer(&t.job).await;
        let mut due=tx.claim_due(WAKE,10).await.unwrap();
        assert_eq!(due.len(),1);
        assert!(tx.external_dispatch(&t.svc,&due.pop().unwrap()).await.unwrap().is_none());
        tx.commit().await.unwrap();
    }).await;
}

#[tokio::test]
async fn batching_limits_and_cancel_next() {
    isolated(|db| async move {
        let key = VaultKey::from_root(&[6; 32], None).unwrap();
        let t = Desk::setup(&db, &key).await;
        t.enqueue(&["large", "medium", "medium2"]).await;
        let first = t.tick(false).await.unwrap();
        let mut body = String::new();
        loop {
            let v = t.read(&first).await;
            body.push_str(&v.to_string());
            if v["hasMore"] != true {
                break;
            }
        }
        assert!(body.contains("共 1 件"));
        assert_eq!(body.matches('页').count(), 27000);
        let mut tx = t.writer(&t.job).await;
        tx.organizer_cancel(Some(&source("large"))).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(t.status("large").await, RequestDropped);
        assert_eq!(t.status("medium").await, Pending);
        assert_eq!(t.read(&first).await["messages"], json!([]));
        t.enqueue(&["a", "b", "c", "d", "e", "f", "g", "h", "i"])
            .await;
        let next = t.tick(false).await.unwrap();
        assert_ne!(first, next);
        assert!(t.read(&next).await.to_string().contains("共 10 件"));
        let mut tx = t.writer(&t.job).await;
        tx.organizer_cancel(None).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(t.status("i").await, RequestDropped);
        assert_eq!(t.status("medium").await, RequestDropped);
        assert!(t.tick(true).await.is_none());
    })
    .await;
}

#[tokio::test]
async fn live_material_and_deletion_release_only_outstanding_requests() {
    isolated(|db| async move {
        let key = VaultKey::from_root(&[6; 32], None).unwrap();
        let t = Desk::setup(&db, &key).await;
        t.enqueue(&["forgot", "edit", "live"]).await;
        let chat = t.tick(true).await.unwrap();
        t.change("UPDATE app.external_bots SET intro='forgot'")
            .await;
        let page = t.read(&chat).await.to_string();
        assert!(!page.contains("旧说明") && !page.contains("保密材料-forgot"));
        assert!(page.contains("保密材料-live"));
        assert_eq!(t.status("forgot").await, RequestDropped);
        t.change("UPDATE app.external_bots SET intro='changed'")
            .await;
        assert!(!t.read(&chat).await.to_string().contains("保密材料-edit"));
        assert_eq!(t.status("edit").await, RequestDropped);
        t.enqueue(&["later"]).await;
        let owner = context(db.wid, Principal::User("local-owner".into())).await;
        let mut tx = t.writer(&owner).await;
        tx.external_owner(&t.svc, Op::Remove, &json!({"botId":"b"}))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(t.status("later").await, TaskUndelivered);
        assert_eq!(t.status("live").await, TaskUndelivered);
        assert_eq!(t.status("edit").await, RequestDropped);
        assert!(
            !t.store
                .read(&t.job)
                .await
                .unwrap()
                .organizer_available("b")
                .await
                .unwrap()
        );
    })
    .await;
}

#[tokio::test]
async fn expiration_backoff_and_rest_reset() {
    isolated(|db|async move{
        let key=VaultKey::from_root(&[6;32],None).unwrap();
        let t=Desk::setup(&db,&key).await;
        for (i,(outcome,minutes)) in [("missed",10),("quiet",30),("overdue",60),("missed",60)].into_iter().enumerate(){
            let id=format!("id{i}");
            t.enqueue(&[&id]).await;
            let chat=t.tick(true).await.unwrap();
            if outcome!="missed" {t.read(&chat).await;}
            t.change(match outcome{
                "missed"=>"UPDATE app.organizer_tasks SET created_at=created_at-720001 WHERE outcome IS NULL",
                "quiet"=>"UPDATE app.organizer_tasks SET created_at=created_at-600001,first_at=first_at-600001,last_at=last_at-600001 WHERE outcome IS NULL",
                _=>"UPDATE app.organizer_tasks SET created_at=created_at-1800001,first_at=first_at-1800001 WHERE outcome IS NULL"
            }).await;
            if i%2==0{assert!(t.tick(false).await.is_none())}
            assert_eq!(t.read(&chat).await["messages"],json!([]));
            assert_eq!(t.status(&id).await,TaskUndelivered);
            let mut tx=t.store.read(&t.job).await.unwrap();
            assert!(!tx.organizer_available("b").await.unwrap());
            let (report,delay):(Value,i64)=sqlx::query_as("SELECT report,rest_until-created_at-(report->>'tookMs')::bigint
              FROM app.organizer_tasks JOIN app.organizer_state USING(wid) WHERE id=$1")
                .bind(&chat[5..]).fetch_one(tx.connection()).await.unwrap();
            assert_eq!(delay,minutes*60000);
            assert_eq!(report["outcome"],outcome);
            assert_eq!(report["pickedUpMs"].is_null(),outcome=="missed");
            drop(tx);
            if i<3{t.change("UPDATE app.organizer_state SET rest_until=0").await}
        }
        let mut tx=t.writer(&t.job).await;
        tx.organizer_cancel(None).await.unwrap();
        assert!(tx.organizer_available("b").await.unwrap());
        tx.commit().await.unwrap();
    }).await;
}

#[tokio::test]
async fn same_bot_in_another_workspace_and_another_bot_cannot_access_a_task() {
    isolated(|db|async move{
        let key=VaultKey::from_root(&[6;32],None).unwrap();
        let t=Desk::setup(&db,&key).await;
        t.enqueue(&["live"]).await;
        let chat=t.tick(true).await.unwrap();
        t.change("INSERT INTO app.bots(wid,id,owner_user_id,status,name) VALUES(app.current_wid(),'second','local-owner','active','other')").await;
        t.change("INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at) VALUES(app.current_wid(),'second','dot',repeat('c',64),1,1)").await;
        let other:Uuid=sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        let job=context(other,Principal::Job(organizer::JOB.into())).await;
        let f=job.claim(&db.other,&call()).await.unwrap();
        db.other.activate().await.unwrap();
        db.seed(&db.other,&job,&f,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
            INSERT INTO app.bots(wid,id,owner_user_id,status,name) VALUES(app.current_wid(),'b','local-owner','active','same');
            INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at) VALUES(app.current_wid(),'b','dot',repeat('c',64),1,1)").await;
        let mut read=db.other.read(&job).await.unwrap();
        assert_eq!(read.organizer_receipt(&source("live")).await.unwrap(),None);
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.organizer_tasks").fetch_one(read.connection()).await.unwrap();
        assert_eq!(count,0);
        drop(read);
        for (store,wid,bot) in [(&db.other,other,"b"),(&t.store,db.wid,"second")]{
            let ctx=context(wid,Principal::ExternalBot(bot.into())).await;
            let f=ctx.claim(store,&call()).await.unwrap();
            let mut tx=store.write(&ctx,&f).await.unwrap();
            assert!(tx.organizer_receipt(&source("live")).await.is_err());
            assert!(tx.organizer_cancel(None).await.is_err());
            let mut request=req(Op::Inbox,json!({}));
            let digest="c".repeat(64);
            assert_eq!(json_response(tx.external_api(&t.svc,&digest,&request).await.unwrap())["idle"],true);
            request.object=chat.clone();
            request.op=Op::ReadChat;
            assert_eq!(json_response(tx.external_api(&t.svc,&digest,&request).await.unwrap())["messages"],json!([]));
            request.op=Op::SendChat;request.data=json!({"1":{"good":true}});assert_eq!(json_response(tx.external_api(&t.svc,&digest,&request).await.unwrap())["message"],"任务已结束，不用再交。");
            tx.commit().await.unwrap();
        }
        assert!(t.read(&chat).await.to_string().contains("保密材料-live"));
    }).await;
}

impl Desk<'_> {
    async fn send(&self, chat: &str, data: Value) -> Value {
        self.request(Op::SendChat, chat, data).await
    }
    async fn writes(&self) -> i64 {
        let mut tx = self.store.read(&self.job).await.unwrap();
        sqlx::query_scalar(
            "SELECT coalesce(checkin_every_minutes,0) FROM app.external_bots WHERE bot_id='b'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap()
    }
    async fn report(&self, chat: &str) -> Value {
        let mut tx = self.store.read(&self.job).await.unwrap();
        sqlx::query_scalar("SELECT report FROM app.organizer_tasks WHERE id=$1")
            .bind(&chat[5..])
            .fetch_one(tx.connection())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn correction_skip_replay_and_metadata_only_receipts() {
    isolated(|db| async move {
        let key = VaultKey::from_root(&[6; 32], None).unwrap();
        let mut t = Desk::setup(&db, &key).await;
        t.enqueue(&["library", "two", "three"]).await;
        let chat = t.tick(true).await.unwrap();
        let original = t.writes().await;
        let bad = json!({"opKey":"correction","text":"{\"2\":{\"bad\":\"保密回答\"}}"});
        let failed = t.send(&chat, bad.clone()).await;
        assert_eq!(failed["errors"], json!(["第 2 件：来源不存在"]));
        for _ in 0..3 {
            assert_eq!(t.send(&chat, bad.clone()).await, failed)
        }
        assert_eq!(t.writes().await, original);
        let answer = json!({"text":{"results":{"1":{"good":true,"text":"保密回答"}},"skip":3}});
        let ack = t.send(&chat, answer.clone()).await;
        assert_eq!(ack["remaining"], json!([2]));
        assert_eq!(t.status("three").await, TaskUndelivered);
        assert_eq!(t.status("library").await, Accepted);
        t.restart(&db).await;
        assert_eq!(t.send(&chat, answer.clone()).await, ack);
        let page = t.read(&chat).await.to_string();
        assert!(page.contains("保密材料-two"));
        assert!(!page.contains("保密材料-library") && !page.contains("保密材料-three"));
        let good = json!({"text":{"results":[{"id":2,"result":{"good":true}}]},"opKey":"new"});
        let done = t.send(&chat, good.clone()).await;
        assert_eq!(done["done"], true);
        assert_eq!(t.send(&chat, good).await, done);
        assert_eq!(t.send(&chat, answer).await, ack);
        assert_eq!(t.writes().await, original + 2);
        let report = t.report(&chat).await;
        assert_eq!(report["taskId"], chat[5..]);
        assert_eq!(report["outcome"], "done");
        assert_eq!(report["accepted"], 2);
        assert_eq!(report["skipped"], 1);
        assert_eq!(report["errors"], json!(["missing_source"]));
        assert!(report["pickedUpMs"].is_number());
        let mut tx = t.writer(&t.bot).await;
        let mut r = req(Op::SendChat, json!({"opKey":"new","text":{"skip":1}}));
        r.object = chat;
        assert!(matches!(
            tx.external_api(&t.svc, &t.token, &r).await,
            Err(CoreError::Conflict)
        ));
        drop(tx);
        let mut tx = t.store.read(&t.job).await.unwrap();
        for table in [
            "organizer_state",
            "organizer_tasks",
            "organizer_requests",
            "organizer_receipts",
        ] {
            let rows: Vec<String> =
                sqlx::query_scalar(&format!("SELECT to_jsonb(r)::text FROM app.{table} r"))
                    .fetch_all(tx.connection())
                    .await
                    .unwrap();
            assert!(!rows.is_empty());
            assert!(rows.iter().all(|row| !row.contains("保密")
                && !row.contains("提取事实")
                && !row.contains("来源不存在")
                && !row.contains("correction")));
        }
    })
    .await;
}

#[tokio::test]
async fn three_rejections_before_fallback_and_parse_errors_are_safe() {
    isolated(|db| async move {
        let key = VaultKey::from_root(&[6; 32], None).unwrap();
        let t = Desk::setup(&db, &key).await;
        t.enqueue(&["a", "b"]).await;
        let chat = t.tick(true).await.unwrap();
        let input = json!({"opKey":"bad-json","text":"{\n条目内容"});
        let malformed = t.send(&chat, input.clone()).await;
        assert_eq!(malformed["ok"], false);
        assert!(malformed["errors"][0].as_str().unwrap().contains("第 2 行"));
        let replay = t.send(&chat, input).await;
        assert_eq!(
            replay["errors"],
            json!(["提交内容无法解析：请检查 JSON 格式"])
        );
        assert!(!malformed.to_string().contains("条目内容"));
        for i in 1..=3 {
            let ack = t.send(&chat, json!({"1":{},"2":false})).await;
            assert_eq!(ack["done"], i == 3);
            assert_eq!(
                t.status("a").await,
                if i == 3 { TaskUndelivered } else { Pending }
            );
        }
        assert_eq!(
            t.report(&chat).await["errors"],
            json!(["invalid_json", "missing_source", "expected_object"])
        );
        assert!(
            !t.store
                .read(&t.job)
                .await
                .unwrap()
                .organizer_available("b")
                .await
                .unwrap()
        );
    })
    .await;
}

#[tokio::test]
async fn revoked_version_cancel_expiry_and_failed_commit_do_not_apply() {
    isolated(|db| async move {
        let key = VaultKey::from_root(&[6; 32], None).unwrap();
        let t = Desk::setup(&db, &key).await;
        t.enqueue(&["library", "edit", "forgot", "last"]).await;
        let chat = t.tick(true).await.unwrap();
        let original = t.writes().await;
        let mut tx = t.writer(&t.bot).await;
        let mut r = req(
            Op::SendChat,
            json!({"text":{"1":{"good":true},"2":{"retry":true}},"opKey":"retry"}),
        );
        r.object = chat.clone();
        assert!(matches!(
            tx.external_api(&t.svc, &t.token, &r).await,
            Err(CoreError::Busy)
        ));
        drop(tx);
        assert_eq!(t.status("library").await, Pending);
        assert_eq!(t.writes().await, original);
        let mut tx = t.writer(&t.job).await;
        tx.organizer_cancel(Some(&source("library"))).await.unwrap();
        tx.commit().await.unwrap();
        t.change("UPDATE app.external_bots SET intro='changed'")
            .await;
        let response = t
            .send(
                &chat,
                json!({"opKey":"retry","text":{"1":{"good":true},"2":{"good":true}}}),
            )
            .await;
        assert_eq!(response["remaining"], json!([3, 4]));
        assert_eq!(t.status("edit").await, RequestDropped);
        t.change("UPDATE app.external_bots SET intro='forgot'")
            .await;
        assert_eq!(
            t.send(&chat, json!({"3":{"good":true}})).await["remaining"],
            json!([4])
        );
        t.change("UPDATE app.organizer_tasks SET last_at=last_at-600001 WHERE outcome IS NULL")
            .await;
        let late = t.send(&chat, json!({"4":{"good":true}})).await;
        assert_eq!(late["message"], "任务已结束，不用再交。");
        assert_eq!(t.status("last").await, TaskUndelivered);
        assert_eq!(t.writes().await, original);
    })
    .await;
}

#[tokio::test]
async fn correction_details_never_reach_the_task_report_or_replay_record() {
    isolated(|db| async move {
        let key = VaultKey::from_root(&[6; 32], None).unwrap();
        let mut t = Desk::setup(&db, &key).await;
        t.enqueue(&["one"]).await;
        let chat = t.tick(true).await.unwrap();
        let body = json!({"opKey":"check-detail","text":{"1":{"line":579}}});
        let reply = t.send(&chat, body.clone()).await;
        assert_eq!(
            reply["errors"],
            json!(["第 1 件：第 579 行的来源编号超出范围"])
        );
        t.restart(&db).await;
        let replay = t.send(&chat, body).await;
        assert_eq!(
            replay["errors"],
            json!(["第 1 件：引用无效，请核对来源编号"])
        );
        assert_eq!(replay["remaining"], reply["remaining"]);
        let mut read = t.store.read(&t.job).await.unwrap();
        let (codes, tries, record): (Vec<String>, i32, Value) = sqlx::query_as(
            "SELECT t.errors,r.tries,a.ack FROM app.organizer_tasks t
              JOIN app.organizer_requests r ON (t.wid,t.id)=(r.wid,r.task_id)
              JOIN app.organizer_receipts a ON (t.wid,t.id)=(a.wid,a.task_id) WHERE t.id=$1",
        )
        .bind(&chat[5..])
        .fetch_one(read.connection())
        .await
        .unwrap();
        assert_eq!(tries, 1);
        assert_eq!(codes, ["invalid_reference"]);
        assert_eq!(
            record,
            json!({"remaining":[1],"issues":[[1,"invalid_reference"]]})
        );
        drop(read);
        assert_eq!(
            t.send(&chat, json!({"1":{"good":true}})).await["done"],
            true
        );
        assert_eq!(
            t.report(&chat).await["errors"],
            json!(["invalid_reference"])
        );
    })
    .await
}

#[tokio::test]
async fn source_withdrawn_during_validation_does_not_start_a_rest_period() {
    isolated(|db| async move {
        let key = VaultKey::from_root(&[6; 32], None).unwrap();
        let t = Desk::setup(&db, &key).await;
        t.enqueue(&["one"]).await;
        let chat = t.tick(true).await.unwrap();
        let before = t.writes().await;
        let reply = t.send(&chat, json!({"1":{"gone":true}})).await;
        assert_eq!(reply["done"], true);
        assert_eq!(t.writes().await, before);
        assert_eq!(t.status("one").await, RequestDropped);
        assert_eq!(t.report(&chat).await["outcome"], "dropped");
        assert!(
            t.store
                .read(&t.job)
                .await
                .unwrap()
                .organizer_available("b")
                .await
                .unwrap()
        );
    })
    .await
}

#[tokio::test]
async fn batch_ends_at_budget_and_unkeyed_continuation_skips_accepted_answers() {
    isolated(|db| async move {
        let key = VaultKey::from_root(&[6; 32], None).unwrap();
        let t = Desk::setup(&db, &key).await;
        t.enqueue(&["library", "two"]).await;
        let chat = t.tick(true).await.unwrap();
        let original = t.writes().await;
        let answers = json!({"text":{"1":{"slow":true,"good":true},"2":{"good":true}}});
        let partial = t.send(&chat, answers.clone()).await;
        assert_eq!(partial["remaining"], json!([2]));
        assert_eq!(t.writes().await, original + 1);
        assert_eq!(t.status("library").await, Accepted);
        assert_eq!(t.status("two").await, Pending);
        let done = t.send(&chat, answers.clone()).await;
        assert_eq!(done["done"], true);
        assert_eq!(t.send(&chat, answers).await, done);
        assert_eq!(t.writes().await, original + 2);
    })
    .await;
}

#[tokio::test]
async fn ten_submissions_do_not_reconstruct_the_materials() {
    isolated(|db| async move {
        let key = VaultKey::from_root(&[6; 32], None).unwrap();
        let t = Desk::setup(&db, &key).await;
        let names = (1..=10)
            .map(|i| format!("header-only-{i}"))
            .collect::<Vec<_>>();
        t.enqueue(&names.iter().map(String::as_str).collect::<Vec<_>>())
            .await;
        let chat = t.tick(true).await.unwrap();
        let mut answers = json!({});
        for n in 1..=10 {
            answers[n.to_string()] = json!({"good":true});
        }
        let before = t.writes().await;
        let start = std::time::Instant::now();
        assert_eq!(t.send(&chat, answers).await["done"], true);
        eprintln!("D22 ten submissions {:?}", start.elapsed());
        assert_eq!(t.writes().await, before + 10);
    })
    .await;
}

#[tokio::test]
async fn organizer_reads_share_a_snapshot_and_d06_removal_releases_the_queue() {
    isolated(|db| async move {
        let key = VaultKey::from_root(&[6; 32], None).unwrap();
        let t = Desk::setup(&db, &key).await;
        t.enqueue(&["live"]).await;
        let chat = t.tick(true).await.unwrap();
        t.enqueue(&["later"]).await;
        let owner = context(db.wid, Principal::User("local-owner".into())).await;
        let mut writer = t.writer(&owner).await;
        // Reading the inbox and the signal needs no write fence.
        let mut read = t.store.read(&t.bot).await.unwrap();
        let request = req(Op::Inbox, json!({}));
        let inbox = json_response(
            read.external_query(&EXTENDED, Some(&t.token), &request)
                .await
                .unwrap(),
        );
        assert_eq!(inbox["chats"][0]["chatId"], chat);
        let signal = read
            .external_signal_read(&EXTENDED, &t.signal)
            .await
            .unwrap();
        assert!(signal["token"].as_str().unwrap().ends_with(&chat[5..]));
        drop(read);
        assert!(writer.remove_external(t.svc.port, "b").await.unwrap());
        drop(writer);
        assert_eq!(t.status("live").await, Pending);
        assert_eq!(t.status("later").await, Pending);
        let mut writer = t.writer(&owner).await;
        assert!(writer.remove_external(t.svc.port, "b").await.unwrap());
        assert!(!writer.remove_external(t.svc.port, "b").await.unwrap());
        writer.commit().await.unwrap();
        assert_eq!(t.status("live").await, TaskUndelivered);
        assert_eq!(t.status("later").await, TaskUndelivered);
        let mut read = t.store.read(&t.bot).await.unwrap();
        assert!(
            read.external_query(&EXTENDED, Some(&t.token), &request)
                .await
                .is_err()
        );
        assert!(
            read.external_signal_read(&EXTENDED, &t.signal)
                .await
                .is_err()
        );
    })
    .await;
}

#[tokio::test]
async fn stopped_task_wake_releases_only_its_own_unsent_attempt() {
    isolated(|db| async move {
        let key = VaultKey::from_root(&[6; 32], None).unwrap();
        let t = Desk::setup(&db, &key).await;
        t.change("UPDATE app.external_bots SET wake_status='active',wake_url='https://wake.example/chat',wake_secret_enc='fixture'").await;
        t.enqueue(&["live"]).await;
        let chat = t.tick(true).await.unwrap();
        let worker = context(db.wid, Principal::Job(WAKE.into())).await;
        let fence = worker.claim(&t.store, &call()).await.unwrap();
        let claim = async || {
            let mut tx = t.writer(&worker).await;
            let a = tx.claim_due(WAKE, 1).await.unwrap().remove(0);
            let job = tx.external_dispatch(&t.svc, &a).await.unwrap().unwrap();
            assert!(job.raw.contains(&chat));
            assert!(tx.sending_external(&t.svc, &a, &job).await.unwrap());
            tx.commit().await.unwrap();
            (a, job)
        };
        let (old, _) = claim().await;
        let mut tx = t.writer(&worker).await;
        tx.release_unsent_external(&old, true).await.unwrap();
        tx.commit().await.unwrap();
        let (a, job) = claim().await;
        assert_ne!(old.attempt_id, a.attempt_id);
        for (attempt, sending) in [(&old, true), (&a, false)] {
            let mut tx = t.writer(&worker).await;
            assert_eq!(tx.release_unsent_external(attempt, sending).await, Err(CoreError::StaleFence));
        }
        let result = ExternalResult::Wake(&a, &job, None);
        for _ in 0..2 {
            t.store.register_result(&worker, &fence, &result).await.unwrap();
        }
        assert!(t.store.register_result(&worker, &fence, &ExternalResult::Wake(&a, &job, Some(204))).await.is_err());
        let mut tx = t.writer(&worker).await;
        assert_eq!(tx.release_unsent_external(&a, true).await, Err(CoreError::StaleFence));
        assert_eq!(tx.unknown_attempt(&a.key).await.unwrap(), Some(a.attempt_id));
        assert!(tx.claim_due(WAKE, 1).await.unwrap().is_empty());
    }).await;
}

#[tokio::test]
async fn concurrent_enqueue_and_withdraw_never_strands_gather_at() {
    isolated(|db| async move {
        let key = VaultKey::from_root(&[6; 32], None).unwrap();
        let t = Desk::setup(&db, &key).await;
        t.enqueue(&["first"]).await;
        let cancel_first = async {
            let mut tx = t.writer(&t.job).await;
            tx.organizer_cancel(Some(&source("first"))).await.unwrap();
            tx.commit().await.unwrap();
        };
        let enqueue_second = async {
            let mut tx = t.writer(&t.job).await;
            let s = source("second");
            assert_eq!(
                tx.organizer_enqueue(t.svc.port, "b", &s, &material(&s))
                    .await
                    .unwrap(),
                Pending
            );
            let advisory: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_locks WHERE pid=pg_backend_pid() AND locktype='advisory' AND granted",
            )
            .fetch_one(tx.connection())
            .await
            .unwrap();
            assert_eq!(advisory, 0);
            tx.commit().await.unwrap();
        };
        tokio::join!(cancel_first, enqueue_second);
        assert_eq!(t.status("first").await, RequestDropped);
        assert_eq!(t.status("second").await, Pending);
        let gather: Option<i64> =
            sqlx::query_scalar("SELECT gather_at FROM app.organizer_state WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert!(gather.is_some());

        // Self-healing fallback: even if gather_at is cleared externally while
        // a waiting request exists, organizer_tick restores the gather timer.
        t.change("UPDATE app.organizer_state SET gather_at=NULL")
            .await;
        assert!(t.tick(false).await.is_none());
        let healed: Option<i64> =
            sqlx::query_scalar("SELECT gather_at FROM app.organizer_state WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert!(healed.is_some());
        let chat = t.tick(true).await.unwrap();
        assert!(t.read(&chat).await.to_string().contains("保密材料-second"));
    })
    .await;
}

#[tokio::test]
async fn concurrent_disjoint_submissions_close_task_as_done() {
    isolated(|db| async move {
        let key = VaultKey::from_root(&[6; 32], None).unwrap();
        let t = Desk::setup(&db, &key).await;
        t.enqueue(&["one", "two"]).await;
        let chat = t.tick(true).await.unwrap();
        let before = t.writes().await;
        let body1 = json!({"opKey":"item-1","text":{"1":{"good":true}}});
        let body2 = json!({"opKey":"item-2","text":{"2":{"good":true}}});
        let (r1, r2) = tokio::join!(t.send(&chat, body1.clone()), t.send(&chat, body2.clone()));
        assert_eq!(r1["ok"], true);
        assert_eq!(r2["ok"], true);
        assert_ne!(r1["done"], r2["done"], "{r1} {r2}");
        assert!(r1["done"] == true || r2["done"] == true, "{r1} {r2}");
        assert_eq!(t.status("one").await, Accepted);
        assert_eq!(t.status("two").await, Accepted);
        let active: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.organizer_tasks WHERE outcome IS NULL")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(active, 0);
        let report = t.report(&chat).await;
        assert_eq!(report["outcome"], "done");
        assert_eq!(report["accepted"], 2);
        assert_eq!(t.writes().await, before + 2);
        assert_eq!(t.send(&chat, body1).await, r1);
        assert_eq!(t.send(&chat, body2).await, r2);
        assert_eq!(t.writes().await, before + 2);
    })
    .await;
}

#[tokio::test]
async fn concurrent_submit_and_cancel_closes_task_as_done_not_dropped() {
    isolated(|db| async move {
        let key = VaultKey::from_root(&[6; 32], None).unwrap();
        let t = Desk::setup(&db, &key).await;
        t.enqueue(&["one", "two"]).await;
        let chat = t.tick(true).await.unwrap();
        let submit = t.send(&chat, json!({"opKey":"only-1","text":{"1":{"good":true}}}));
        let cancel = async {
            let mut tx = t.writer(&t.job).await;
            tx.organizer_cancel(Some(&source("two"))).await.unwrap();
            tx.commit().await.unwrap();
        };
        let (reply, ()) = tokio::join!(submit, cancel);
        assert_eq!(reply["ok"], true);
        assert_eq!(t.status("one").await, Accepted);
        assert_eq!(t.status("two").await, RequestDropped);
        let active: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.organizer_tasks WHERE outcome IS NULL")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(active, 0);
        let report = t.report(&chat).await;
        assert_eq!(report["outcome"], "done");
        assert_eq!(report["accepted"], 1);
    })
    .await;
}
