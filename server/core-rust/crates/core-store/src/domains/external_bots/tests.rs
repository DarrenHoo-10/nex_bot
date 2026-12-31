use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{Database, call, isolated},
};
use core_domain::domains::todos::Pending;
use core_domain::{
    access::{Grant, GrantVerifier, Session, SignedEnvelope, Verification, WorkspaceContext},
    ports::{Authorize, Call},
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
struct Owner(Uuid, Principal);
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
            matches!(self.1, Principal::User(_)).then_some(Session {
                id: "owner".into(),
                version: 1,
            }),
        ))
    }
}
async fn context(wid: Uuid, principal: Principal) -> WorkspaceContext {
    let owner = matches!(principal, Principal::User(_));
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: owner.then_some("owner".into()),
        session_version: owner.then_some(1),
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "test".into(),
    })
    .expect("request");
    Owner(wid, principal)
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
        .expect("authorized")
}

mod desk;
struct Adapter {
    strict: bool,
}
const BASIC: Adapter = Adapter { strict: true };
const EXTENDED: Adapter = Adapter { strict: false };
impl<T: Send> MailReader<T> for Adapter {
    fn unread<'a>(&'a self, _: &'a mut T, _: &'a str, after: i64) -> Pending<'a, Unread> {
        assert_eq!(after, 0);
        Box::pin(async { Ok(Unread { count: 0, seq: 0 }) })
    }
}
impl Mail<PgWrite> for Adapter {
    fn read<'a>(
        &'a self,
        _: &'a mut PgWrite,
        bot: &'a str,
        _: i64,
        _: i64,
    ) -> Pending<'a, Vec<DmMessage>> {
        Box::pin(async move {
            Ok(vec![DmMessage {
                bot_id: bot.into(),
                topic: None,
                seq: 1,
                role: DmRole::User,
                id: "msg".into(),
                content: "hello".into(),
                created_at: 42,
                source_key: None,
                sender_bot_id: None,
                files: vec![DmFile {
                    id: "file".into(),
                    name: "file".into(),
                    mime: "text/plain".into(),
                    size: 10,
                }],
            }])
        })
    }
    fn visible<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async { Ok(Some("visible".into())) })
    }
    fn intervening<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: i64) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn published<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        source: &'a str,
    ) -> Pending<'a, Option<Published>> {
        Box::pin(async move {
            Ok(source.ends_with(":duplicate").then(|| Published {
                message_id: "prev".into(),
                conversation_id: "dm".into(),
                seq: 1,
                duplicate: true,
            }))
        })
    }
    fn attachment_name<'a>(
        &'a self,
        _: &'a mut PgWrite,
        bot: &'a str,
        session: &'a str,
        id: &'a str,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async move {
            assert_eq!(bot, "b");
            assert_eq!(session, "ext-bot:b");
            Ok((id == "file").then(|| "a[b]".into()))
        })
    }
    fn publish<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        m: Publish<'a>,
    ) -> Pending<'a, Published> {
        Box::pin(async move {
            assert_eq!(m.session, Some("ext-bot:b"));
            assert_eq!(m.content, "text\n\n[a_b_](/api/attachments/file)");
            Ok(Published {
                message_id: "m".into(),
                conversation_id: "dm".into(),
                seq: 2,
                duplicate: false,
            })
        })
    }
    fn return_mail<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: ReturnMail<'a>,
    ) -> Pending<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn start_mail<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Pending<'a, Started> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}
impl<T: Send> ExternalReader<T> for Adapter {
    fn device<'a>(&'a self, _: &'a mut T, id: &'a str) -> Pending<'a, Option<Device>> {
        Box::pin(async move {
            if self.strict {
                assert_eq!(id, "device");
            }
            assert!(matches!(id, "device" | "busy-device"));
            Ok(Some(Device {
                online: true,
                calls: i64::from(id == "busy-device"),
                sessions: 0,
                running: 0,
            }))
        })
    }
    fn group_workers<'a>(&'a self, _: &'a mut T, roots: &'a [String]) -> Pending<'a, Vec<String>> {
        Box::pin(async move {
            Ok(if roots.iter().any(|r| r == "lead") {
                vec!["team-worker".into(), "ops-worker".into()]
            } else {
                vec![]
            })
        })
    }
    fn resource<'a>(&'a self, _: &'a mut T, r: Resource<'a>) -> Pending<'a, Response> {
        Box::pin(async move {
            if self.strict {
                assert_eq!(r.operation, Op::Todos);
            }
            assert_eq!(r.actor.id, "b");
            assert!(r.input.get("botId").is_none());
            Ok(Response::Json(match r.operation {
                Op::Todos => json!({"todos":[]}),
                Op::Memory | Op::EditMemory => {
                    if r.operation == Op::EditMemory {
                        assert_eq!(r.input["sourceKind"], "external_bot");
                        assert_eq!(r.input["sourceRef"], "ext-bot:b");
                        assert_eq!(r.input["excludeBotScope"], true);
                    }
                    match r.object {
                        "absent" => json!({"scope":"workspace"}),
                        "private" => json!({"scope":"bot","sensitivity":"normal"}),
                        "missing" => json!({"sensitivity":"normal"}),
                        _ => json!({"id":r.object,"scope":"project","sensitivity":"normal"}),
                    }
                }
                Op::Sessions => {
                    let all = ["lead", "team-worker", "ops-worker"]
                        .into_iter()
                        .map(str::to_string)
                        .chain((0..44).map(|n| format!("session{n}")))
                        .filter(|k| !r.excluded_sessions.contains(k))
                        .collect::<Vec<_>>();
                    json!({"total":all.len(),"sessions":all.iter().take(40).map(|k|json!({"key":k})).collect::<Vec<_>>()})
                }
                Op::Session | Op::SendCli | Op::Interrupt => json!({"key":r.object}),
                Op::Recall | Op::Search | Op::RequestSecret | Op::Rename | Op::DeleteSecret => {
                    r.input.clone()
                }
                _ => return Err(CoreError::Forbidden),
            }))
        })
    }
    fn result<'a>(&'a self, _: &'a mut T, _: &'a Bot, _: &'a str) -> Pending<'a, Response> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}
impl Runtime<PgWrite> for Adapter {
    fn organizer(&self, _domain: organizer::Domain) -> Option<&dyn organizer::Sources<PgWrite>> {
        Some(self)
    }
    fn directory<'a>(&'a self, _: &'a mut PgWrite, v: Directory<'a>) -> Pending<'a, ()> {
        Box::pin(async move {
            match v {
                Directory::Code { digest, .. } => assert_eq!(digest.len(), 64),
                Directory::Bind { token, .. } => assert_eq!(token.len(), 64),
                Directory::Revoke(id) => assert_eq!(id, "b"),
            }
            Ok(())
        })
    }
    fn lifecycle<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        v: Lifecycle<'a>,
    ) -> Pending<'a, Option<Created>> {
        Box::pin(async move {
            match v {
                Lifecycle::Pair(info) => {
                    if info.rebind.is_none() {
                        sqlx::query("INSERT INTO app.bots(wid,id,owner_user_id,status,name) VALUES(app.current_wid(),'b','local-owner','active',$1)").bind(info.name).execute(tx.connection()).await.map_err(db_error)?;
                    }
                    Ok(Some(Created {
                        id: "b".into(),
                        read: 0,
                        install: None,
                    }))
                }
                Lifecycle::Remove(id) => {
                    assert_eq!(id, "b");
                    Ok(None)
                }
                _ => Err(CoreError::Forbidden),
            }
        })
    }
    fn machine<'a>(
        &'a self,
        _: &'a mut PgWrite,
        hash: &'a str,
    ) -> Pending<'a, Option<(String, String)>> {
        Box::pin(async move {
            assert_eq!(hash, sha("test-device"));
            Ok(Some(("device".into(), "fixture".into())))
        })
    }
}
fn json_response(r: Response) -> Value {
    if let Response::Json(v) = r {
        v
    } else {
        panic!("expected JSON")
    }
}
fn req(op: Op, data: Value) -> Request {
    Request {
        op,
        data,
        object: String::new(),
        sub: String::new(),
    }
}
async fn seed<'a>(
    db: &Database,
    platform: &str,
    key: &'a VaultKey,
) -> (Value, Services<'a>, crate::postgres::PgStore) {
    let ctx = context(db.wid, Principal::User("local-owner".into())).await;
    let store = db.store().await;
    let f = ctx.claim(&store, &call()).await.expect("claim");
    assert!(db.other.write(&ctx, &f).await.is_err());
    db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version) VALUES(app.current_wid(),'device','personal','local-owner','test','linux','1','bound','{}',1,1);").await;
    let svc = Services {
        key,
        port: &EXTENDED,
        origin: "https://test.example",
        groups: None,
    };
    let mut tx = store.write(&ctx, &f).await.expect("tx");
    let code = json_response(
        tx.external_owner(&svc, Op::PairStart, &json!({"platform":platform}))
            .await
            .expect("start"),
    );
    assert!(tx.external_pair(&svc, &code).await.is_err());
    tx.commit().await.expect("save");
    let pair = context(db.wid, Principal::Callback("external.pair".into())).await;
    let run = async || {
        let mut tx = store.write(&pair, &f).await?;
        let out = tx.external_pair(&svc, &code).await?;
        tx.commit().await?;
        Ok::<_, CoreError>(out)
    };
    let (a, b) = tokio::join!(run(), run());
    assert_ne!(a.is_ok(), b.is_ok());
    (a.or(b).expect("one pair"), svc, store)
}
#[tokio::test]
async fn board_notice_cannot_consume_an_unread_owner_message() {
    isolated(|db| async move {
        let key=VaultKey::from_root(&[7;32],None).unwrap();
        let (grant,svc,store)=seed(&db,"muse",&key).await;
        let svc=Services{port:&BASIC,..svc};
        let bot=context(db.wid,Principal::ExternalBot("b".into())).await;
        let token=sha(get(&grant,"token").unwrap());
        let f=bot.claim(&store,&call()).await.unwrap();
        db.seed(&store,&bot,&f,"
          INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at)
            VALUES(app.current_wid(),'g','group','{}',1,0,0,0);
          INSERT INTO app.group_members(wid,group_id,bot_id,position,manager,external_join)
            VALUES(app.current_wid(),'g','b',1,0,0);
          INSERT INTO app.group_roots VALUES(app.current_wid(),'root',0,0,'s',0);
          INSERT INTO app.group_messages(wid,id,group_id,root_id,author,content,mentions,route,note,created_at,return_pending)
            VALUES(app.current_wid(),'original','g','root','owner','original text','[]','quiet','',1,0);
          INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,task_id,
              external_unread,attempt,board_ready_at,board_entry_ids)
            VALUES(app.current_wid(),'notice','g','root','original','b','board','running','','ext:1:notice',1,0,1,ARRAY['x']);
        ").await;
        let mut tx=store.write(&bot,&f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let inbox=req(Op::Inbox,json!({}));
        let before=json_response(tx.external_api(&svc,&token,&inbox).await.unwrap());
        assert_eq!(before["chats"].as_array().unwrap().iter().find(|v|v["chatId"]=="group:g").unwrap()["unread"],2);
        let mut r=req(Op::ReadChat,json!({"limit":1}));
        r.object="group:g".into();
        let page=json_response(tx.external_api(&svc,&token,&r).await.unwrap());
        assert_eq!(page["messages"][0]["messageId"],"original");
        assert_eq!(page["messages"][0]["text"],"original text");
        assert_eq!(page["hasMore"],true);
        let after=json_response(tx.external_api(&svc,&token,&inbox).await.unwrap());
        assert_eq!(after["chats"].as_array().unwrap().iter().find(|v|v["chatId"]=="group:g").unwrap()["unread"],1);
        tx.commit().await.unwrap();
    }).await;
}

#[tokio::test]
async fn pairing_signal_group_rejoin_and_revoke() {
    async fn scenario(db: Database) {
        let key = VaultKey::from_root(&[9; 32], None).expect("key");
        let (grant, svc, store) = seed(&db, "muse", &key).await;
        let svc = Services {
            port: &BASIC,
            ..svc
        };
        let token = sha(get(&grant, "token").expect("token"));
        let signal = sha(get(&grant, "signalKey").expect("signal"));
        let bot = context(db.wid, Principal::ExternalBot("b".into())).await;
        let f = bot.claim(&store, &call()).await.expect("claim");
        let mut tx = store.write(&bot, &f).await.expect("tx");
        tx.lock_workflow().await.expect("multiple operations");
        assert!(tx.external_signal(&svc, &token, false).await.is_err());
        assert!(
            tx.external_api(&svc, &signal, &req(Op::Me, Value::Null))
                .await
                .is_err()
        );
        assert!(
            tx.external_api(&svc, &token, &req(Op::Remove, Value::Null))
                .await
                .is_err()
        );
        assert_eq!(
            tx.external_signal(&svc, &signal, false)
                .await
                .expect("idle"),
            json!({"wake":false,"token":"","seq":0})
        );
        let me = json_response(
            tx.external_api(&svc, &token, &req(Op::Me, Value::Null))
                .await
                .expect("me"),
        );
        assert!(me.get("token").is_none() && me.get("signalKey").is_none());
        assert!(
            tx.external_api(&svc, &token, &req(Op::Todos, json!({"botId":"spoof"})))
                .await
                .is_ok()
        );
        tx.commit().await.expect("saved");
        db.seed(&store,&bot,&f,"INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at) VALUES(app.current_wid(),'g','group','{}',1,0,0,0);
 INSERT INTO app.group_roots VALUES(app.current_wid(),'root',0,0,'s',0);
 INSERT INTO app.group_messages(wid,id,group_id,root_id,author,content,mentions,route,note,created_at,return_pending)
 VALUES(app.current_wid(),'old','g','root','owner','hidden','[]','quiet','',1,0);
 INSERT INTO app.group_members(wid,group_id,bot_id,position,manager,external_join) VALUES(app.current_wid(),'g','b',1,0,0);
 INSERT INTO app.group_messages(wid,id,group_id,root_id,author,content,mentions,route,note,created_at,return_pending)
 VALUES(app.current_wid(),'new','g','root','owner','visible','[]','quiet','',2,0);").await;
        let mut tx = store.write(&bot, &f).await.expect("tx");
        tx.lock_workflow().await.expect("signal and read");
        assert_eq!(
            tx.external_signal(&svc, &signal, true)
                .await
                .expect("unread")["wake"],
            true
        );
        let mut r = req(Op::ReadChat, json!({}));
        r.object = "group:g".into();
        let history = json_response(tx.external_api(&svc, &token, &r).await.expect("page"));
        assert_eq!(history["messages"][0]["text"], "visible");
        assert_eq!(history["messages"][0]["messageId"], "new");
        assert!(history["messages"][0].get("workId").is_none());
        assert_eq!(history["messages"].as_array().expect("page").len(), 1);
        assert_eq!(
            tx.external_signal(&svc, &signal, true).await.expect("read")["wake"],
            false
        );
        tx.commit().await.expect("page");
        db.seed(&store,&bot,&f,"DELETE FROM app.group_members WHERE wid=app.current_wid();INSERT INTO app.group_members(wid,group_id,bot_id,position,manager,external_join) VALUES(app.current_wid(),'g','b',1,0,0);").await;
        let mut tx = store.write(&bot, &f).await.expect("tx");
        assert_eq!(
            json_response(tx.external_api(&svc, &token, &r).await.expect("rejoin"))["messages"],
            json!([])
        );
        tx.commit().await.expect("done");
        let owner = context(db.wid, Principal::User("local-owner".into())).await;
        let mut tx = store.write(&owner, &f).await.expect("tx");
        let code = json_response(
            tx.external_owner(&svc, Op::PairStart, &json!({"platform":"muse","botId":"b"}))
                .await
                .expect("code"),
        );
        tx.commit().await.expect("saved");
        let pair = context(db.wid, Principal::Callback("external.pair".into())).await;
        let mut tx = store.write(&pair, &f).await.expect("tx");
        let rebound = tx.external_pair(&svc, &code).await.expect("rebind");
        tx.commit().await.expect("done");
        let mut tx = store.write(&bot, &f).await.expect("tx");
        tx.lock_workflow().await.expect("multiple operations");
        assert!(tx.external_signal(&svc, &signal, true).await.is_err());
        assert!(tx.external_api(&svc, &token, &r).await.is_err());
        tx.commit().await.expect("finish");
        let mut tx = store.write(&owner, &f).await.expect("tx");
        tx.external_owner(&svc, Op::Remove, &json!({"botId":"b"}))
            .await
            .expect("remove");
        tx.commit().await.expect("revoked");
        let mut tx = store.write(&bot, &f).await.expect("tx");
        assert!(
            tx.external_signal(&svc, &sha(get(&rebound, "signalKey").expect("key")), true)
                .await
                .is_err()
        );
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn device_hold_handover_unknown_and_delegation_correlation() {
    async fn scenario(db: Database) {
        let key = VaultKey::from_root(&[9; 32], None).expect("key");
        let (grant, svc, store) = seed(&db, "grok", &key).await;
        let svc = Services {
            port: &BASIC,
            ..svc
        };
        let token = sha(get(&grant, "token").expect("token"));
        assert!(grant.get("signalKey").is_none());
        let bot = context(db.wid, Principal::ExternalBot("b".into())).await;
        let operator = context(db.wid, Principal::User("local-owner".into())).await;
        let device = context(db.wid, Principal::Device("device".into())).await;
        let f = bot.claim(&store, &call()).await.expect("fence");
        let mut tx = store.write(&bot, &f).await.expect("request");
        tx.external_api(
            &svc,
            &token,
            &req(Op::Link, json!({"machineId":"Test-Device"})),
        )
        .await
        .expect("link");
        let Response::Pending(ticket) = tx
            .external_api(
                &svc,
                &token,
                &req(Op::SetWake, json!({"url":"https://test.example/hook"})),
            )
            .await
            .expect("candidate")
        else {
            panic!("expected ticket")
        };
        tx.commit().await.expect("save");
        let mut tx = store.write(&operator, &f).await.expect("dispatch");
        tx.lock_workflow().await.expect("claim before dispatch");
        let a = tx.claim_due(WAKE, 1).await.expect("due").remove(0);
        tx.commit().await.expect("claimed");
        let mut sweep = store.write(&operator, &f).await.expect("sweep");
        sweep.lock_workflow().await.expect("workflow before bot");
        sweep.ext_row("b").await.expect("bot");
        let mut tx = store.write(&operator, &f).await.expect("dispatch");
        let job = {
            let mut dispatch = std::pin::pin!(tx.external_dispatch(&svc, &a));
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(65), &mut dispatch)
                    .await
                    .is_err()
            );
            // Without the workflow lock the dispatcher already owns the wake
            // row while it is blocked on the bot held by sweep.
            sqlx::query("SELECT FROM app.external_wakes WHERE wid=$1 AND id=$2 FOR UPDATE NOWAIT")
                .bind(db.wid)
                .bind(&ticket)
                .fetch_one(sweep.connection())
                .await
                .expect("no inverted wake lock");
            sweep.commit().await.expect("release");
            dispatch.await.expect("material").expect("live")
        };
        assert!(
            tx.sending_external(&svc, &a, &job)
                .await
                .expect("preflight")
        );
        tx.commit().await.expect("send");
        let mut a = a;
        let reply = ExternalResult::Wake(&a, &job, Some(204));
        store
            .register_result(&operator, &f, &reply)
            .await
            .expect("confirmed");
        let cursor = async || {
            let mut read = store.read(&operator).await.expect("snapshot");
            sqlx::query_scalar::<_, i64>("SELECT cursor_value FROM app.sync_head WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(read.connection())
                .await
                .expect("cursor")
        };
        let once = cursor().await;
        store
            .register_result(&operator, &f, &reply)
            .await
            .expect("repeat");
        assert_eq!(
            store
                .register_result(&operator, &f, &ExternalResult::Wake(&a, &job, Some(503)))
                .await,
            Err(CoreError::Conflict)
        );
        a.attempt_id = Uuid::new_v4();
        assert_eq!(
            store
                .register_result(&operator, &f, &ExternalResult::Wake(&a, &job, Some(204)))
                .await,
            Err(CoreError::StaleFence)
        );
        assert_eq!(
            cursor().await,
            once,
            "replay or conflict emitted another event"
        );
        let mut tx = store.write(&operator, &f).await.expect("finish");
        assert_eq!(
            tx.wake_result(&ticket, None)
                .await
                .expect("lookup")
                .expect("settled")["ok"],
            true
        );
        tx.commit().await.expect("finish wake");
        let mut tx = store.write(&operator, &f).await.expect("hold");
        tx.external_owner(&svc, Op::Wake, &json!({"deviceId":"device"}))
            .await
            .expect("hold");
        tx.commit().await.expect("enqueued");
        let mut tx = store.write(&operator, &f).await.expect("dispatch");
        tx.lock_workflow().await.expect("claim before dispatch");
        let a = tx.claim_due(WAKE, 1).await.expect("due").remove(0);
        let job = tx
            .external_dispatch(&svc, &a)
            .await
            .expect("material")
            .expect("live");
        assert!(tx.sending_external(&svc, &a, &job).await.expect("sent"));
        tx.commit().await.expect("crash");
        let hold: Value = serde_json::from_str(&job.raw).expect("wire");
        let lease =
            json!({"lease":hold["leaseId"],"seq":hold["leaseSeq"],"startedAt":hold["startedAt"]});
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1").bind(db.wid).execute(&db.admin).await.expect("expire");
        let store = db.fresh_store().await;
        let f = device.claim(&store, &call()).await.expect("claim");
        let mut tx = store.write(&device, &f).await.expect("status");
        tx.lock_workflow().await.expect("order");
        sqlx::query("UPDATE app.external_holds SET state=state-'pending' WHERE wid=$1")
            .bind(db.wid)
            .execute(tx.connection())
            .await
            .expect("pending window expired");
        let wrong = json!({"lease":id(),"seq":hold["leaseSeq"],"startedAt":1});
        let unrecognized = tx
            .external_hold_status(&BASIC, "device", &wrong)
            .await
            .expect("wrong lease");
        assert!(unrecognized["latestLeaseId"].is_null());
        let mut lease = lease;
        lease["startedAt"] = json!(1);
        let info = tx
            .external_hold_status(&BASIC, "device", &lease)
            .await
            .expect("adopt");
        assert_eq!(info["latestLeaseId"], lease["lease"]);
        assert_eq!(info["release"], false);
        let old = json!({"lease":id(),"seq":1,"startedAt":1});
        assert_eq!(
            tx.external_hold_status(&BASIC, "device", &old)
                .await
                .expect("old")["superseded"],
            true
        );
        tx.commit().await.expect("ack");
        let mut tx = store.write(&operator, &f).await.expect("recovery");
        tx.lock_workflow().await.expect("recover and release");
        tx.recover_effects().await.expect("recover");
        assert!(tx.unknown_attempt(&a.key).await.expect("unknown").is_some());
        let ack: bool = sqlx::query_scalar(
            "SELECT result->>'acknowledged'='true' FROM app.external_wakes WHERE wid=$1 AND id=$2",
        )
        .bind(db.wid)
        .bind(&a.payload_ref)
        .fetch_one(tx.connection())
        .await
        .expect("acknowledged");
        assert!(ack);
        assert!(tx.claim_due(WAKE, 2).await.expect("no replay").is_empty());
        let reply = json_response(
            tx.external_owner(&svc, Op::Sleep, &json!({"deviceId":"device"}))
                .await
                .expect("sleep"),
        );
        assert_eq!(reply["state"], "releasing");

        sqlx::query("INSERT INTO app.external_bot_delegations(wid,call_id,bot_id,sender_id,conversation_id,session_id,message_id,message_seq,created_at)
 SELECT app.current_wid(),'call'||n,'b','sender','conv','session','m'||n,n,floor(extract(epoch from clock_timestamp())*1000) FROM generate_series(1,2) n")
 .execute(tx.connection()).await.expect("pending");
        for reference in ["invalid", "m2", "m2"] {
            tx.match_external_reply(&BASIC, "b", "reply", &json!({"replyTo":reference}))
                .await
                .expect("assign")
        }
        assert!(
            tx.take_external_reply(&BASIC, "call1", "b")
                .await
                .expect("no fifo")
                .is_none()
        );
        assert!(
            tx.take_external_reply(&BASIC, "call2", "b")
                .await
                .expect("take")
                .is_some()
        );
        assert!(
            tx.take_external_reply(&BASIC, "call2", "b")
                .await
                .expect("replay")
                .is_none()
        );
        tx.match_external_reply(&BASIC, "b", "fifo", &json!({"replyToSeq":null}))
            .await
            .expect("null reference");
        assert!(
            tx.take_external_reply(&BASIC, "call1", "b")
                .await
                .expect("fifo")
                .is_some()
        );
        tx.commit().await.expect("close");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn external_wait_cannot_read_forgotten_summary_before_or_after_scrub() {
    use crate::domains::conversations::fixture::Local;
    isolated(|db|async move {
        let key=VaultKey::from_root(&[9;32],None).unwrap();
        let (grant,_,store)=seed(&db,"muse",&key).await;
        let token=sha(get(&grant,"token").unwrap());
        let bot=context(db.wid,Principal::ExternalBot("b".into())).await;
        let owner=context(db.wid,Principal::User("local-owner".into())).await;
        let fence=owner.claim(&store,&call()).await.unwrap();
        let mut tx=store.write(&owner,&fence).await.unwrap();
        let conv=tx.main_conversation("b").await.unwrap();
        tx.commit().await.unwrap();
        db.seed(&store,&owner,&fence,&format!("INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at,workspace_id,result_summary)
            VALUES(app.current_wid(),'t','b','local-owner','{conv}','succeeded',1,3,2,'personal','PRIVATE');
            INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,task_id,created_ms,conversation_id)
            SELECT app.current_wid(),'m'||i,'personal','b','local-owner',i,'assistant','message','PRIVATE','source'||i,'t',100,'{conv}'
            FROM generate_series(1,65) i")).await;
        let mut tx=store.write(&bot,&fence).await.unwrap();
        assert_eq!(tx.external_task_wait(&token,"t").await.unwrap()["result"],"PRIVATE");
        tx.commit().await.unwrap();
        let mut tx=store.write(&owner,&fence).await.unwrap();
        tx.revoke_chat("b",&["m1".into()],true,&Local).await.unwrap();
        tx.commit().await.unwrap();
        for pending in [true,false] {
            let present:bool=sqlx::query_scalar("SELECT result_summary IS NOT NULL FROM app.tasks WHERE id='t'")
                .fetch_one(&db.admin).await.unwrap();
            assert_eq!(present,pending);
            let mut tx=store.write(&bot,&fence).await.unwrap();
            assert!(tx.external_task_wait(&token,"t").await.is_err());
            tx.commit().await.unwrap();
            if pending {
                for _ in 0..4 {
                    let mut tx=store.write(&owner,&fence).await.unwrap();
                    let moved=tx.drain_erasure().await.unwrap();
                    tx.commit().await.unwrap();
                    if !moved {break}
                }
            }
        }
    }).await;
}

#[path = "review_tests.rs"]
mod review_tests;
