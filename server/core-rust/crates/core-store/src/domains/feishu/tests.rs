use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};

mod batches;

fn reply(part: i64) -> Intent<'static> {
    Intent {
        source: "reply:abc",
        app: "a",
        chat: "c",
        conversation: "conv",
        actor: "alice",
        audience: "private",
        root: None,
        target: None,
        job: None,
        subscription: None,
        kind: None,
        scenario: "conversation",
        inline: false,
        part,
        content: json!({"text":"test"}).to_string(),
        msg_type: "text",
    }
}
const SEED:&str="INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
 INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
 INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'bot','fixture','active');
 INSERT INTO app.personal_connectors(wid,id,name,url,transport,kind,created_at) VALUES(app.current_wid(),'connector','test','','http','feishu',1);
 INSERT INTO app.personal_feishu_apps(wid,connector_id,app_id,brand,owner_open_id,app_secret,bot_id,created_at) VALUES(app.current_wid(),'connector','a','feishu','alice','secret','bot',1);
 INSERT INTO app.feishu_destinations(wid,app_id,chat_id,chat_type,actor_open_id) VALUES(app.current_wid(),'a','c','p2p','alice')";
#[tokio::test]
async fn only_confirmed_non_delivery_rotates_uuid() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        for i in 0..2 {
            assert!(tx.enqueue_feishu(&reply(i)).await.unwrap());
            assert!(!tx.enqueue_feishu(&reply(i)).await.unwrap());
        }
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let a = tx.claim_feishu_part().await.unwrap().unwrap();
        assert_eq!(a.part.part, 0);
        let mut other = store.write(&ctx, &f).await.unwrap();
        assert!(other.claim_feishu_part().await.unwrap().is_none());
        other.commit().await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.settle_feishu(&a, &transport::unknown()).await.unwrap();
        assert_eq!(
            tx.settle_feishu(&a, &transport::unknown()).await,
            Err(CoreError::StaleFence)
        );
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.recover_feishu_parts().await.unwrap();
        assert!(tx.claim_feishu_part().await.unwrap().is_none());
        let current = tx.feishu_part(&a.part.id).await.unwrap();
        assert_eq!(current.state, "unknown");
        let mut r = Reconcile {
            id: current.id.clone(),
            action: "not_delivered".into(),
            message_id: None,
            evidence: "checked upstream".into(),
            confirmed_not_delivered: false,
        };
        assert!(tx.reconcile_feishu(&current, &r, "owner").await.is_err());
        r.confirmed_not_delivered = true;
        tx.reconcile_feishu(&current, &r, "owner").await.unwrap();
        assert!(tx.reconcile_feishu(&current, &r, "owner").await.is_err());
        let retry = tx.claim_feishu_part().await.unwrap().unwrap();
        assert_eq!(current.uuid, a.part.uuid);
        assert_ne!(retry.part.uuid, a.part.uuid);
        assert_eq!(retry.part.part, 0);
        assert!(Uuid::parse_str(&retry.part.uuid).is_ok());
        let saved: String = sqlx::query_scalar(
            "SELECT previous_uuid FROM app.feishu_delivery_reconciliations WHERE part_id=$1",
        )
        .bind(&a.part.id)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(saved, a.part.uuid);
        assert!(tx.settle_feishu(&a, &transport::unknown()).await.is_err());
        tx.settle_feishu(
            &retry,
            &Outcome {
                state: "sent".into(),
                message_id: Some("om_first".into()),
                evidence: None,
            },
        )
        .await
        .unwrap();
        let second = tx.claim_feishu_part().await.unwrap().unwrap();
        assert_eq!(second.part.root_id.as_deref(), Some("om_first"));
        assert_eq!(second.part.part, 1);
        tx.commit().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.feishu_delivery_parts SET started_at=1 WHERE state='sending'",
        )
        .await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.recover_feishu_parts().await.unwrap();
        assert!(tx.claim_feishu_part().await.unwrap().is_none());
        assert_eq!(
            tx.feishu_part(&second.part.id).await.unwrap().state,
            "unknown"
        );
        tx.commit().await.unwrap();
        let rows = store
            .read(&ctx)
            .await
            .unwrap()
            .feishu_deliveries()
            .await
            .unwrap();
        let parts = rows["parts"].as_array().unwrap();
        assert_eq!(
            parts.iter().find(|p| p["part"] == 0).unwrap()["reconciliation"][0]["actor"],
            "owner"
        );
        assert_eq!(
            parts.iter().find(|p| p["part"] == 1).unwrap()["state"],
            "needs_reconciliation"
        );
    }
    isolated(scenario).await
}
#[tokio::test]
async fn groups_subscriptions_and_stickers() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.feishu_group_settings(wid,app_id,chat_id,updated_at) VALUES(app.current_wid(),'a','g',1)").await;
        let mut t = store.write(&ctx, &f).await.unwrap();
        let config = json!({"id":"connector","chatId":"g","version":1,"trigger":"jev","context":" only g ","jevConfig":{"banterEnabled":false}});
        let g = t.save_feishu_group(&config, true).await.unwrap();
        assert_eq!(g["claimed"], true);
        assert_eq!(g["context"], "only g");
        assert_eq!(g["jevConfig"]["banterEnabled"], false);
        assert!(t.save_feishu_group(&config, true).await.is_err());
        let settings = t
            .save_feishu_defaults(&json!({"config":{"shortAckMaxLen":20}}), false)
            .await
            .unwrap();
        assert_eq!(settings["config"]["shortAckMaxLen"], 10);
        let mut rule =
            json!({"instanceId":"finance","appId":"a","chatId":"g","kinds":["day","day"]});
        assert!(t.feishu_subscribe(&rule).await.is_err());
        rule["audience"] = "public".into();
        assert_eq!(t.feishu_subscribe(&rule).await.unwrap()["version"], 1);
        assert!(t.feishu_subscribe(&rule).await.is_err());
        let v = json!({"name":"hello","tags":"Foo，foo、bar","data":"iVBORw0KGgo="});
        let s = t.feishu_sticker("create", &v).await.unwrap();
        assert_eq!(s["sticker"]["tags"], json!(["Foo", "bar"]));
        assert_eq!(
            t.feishu_sticker("create", &v).await.unwrap()["created"],
            false
        );
        let key = value(&s["sticker"]["id"]);
        assert_eq!(t.feishu_image(key).await.unwrap().1, "image/png");
        t.feishu_sticker("delete", &json!({"id":key}))
            .await
            .unwrap();
        assert!(t.feishu_image(key).await.is_err());
        t.commit().await.unwrap();
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .feishu_subscriptions()
                .await
                .unwrap()[0]["kinds"],
            json!(["day"])
        );
    }
    isolated(scenario).await
}
use crate::domains::conversations::fixture::Local;
use crate::postgres::PgRead;
use core_domain::domains::conversations::Pending;
use core_domain::domains::identity::envelope;
use core_wire::internal::{RouteTarget, Target};
struct Fixture;
impl Hooks<PgWrite, PgRead> for Fixture {
    fn check_connector<'a>(&'a self, _: &'a mut PgRead, _: &'a str, _: i64) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn connector<'a>(&'a self, tx: &'a mut PgWrite, op: Connector<'a>) -> Pending<'a, ()> {
        Box::pin(async move {
            tx.lock_workflow().await?;
            match op {
                Connector::Create { id, .. } => {
                    sqlx::query("INSERT INTO app.personal_connectors(wid,id,name,url,transport,kind,created_at) VALUES(app.current_wid(),$1,'fixture','','http','feishu',1)")
                        .bind(id).execute(tx.connection()).await.map_err(db_error)?;
                }
                Connector::Delete { id, .. } => {
                    sqlx::query(
                        "DELETE FROM app.personal_connectors WHERE wid=app.current_wid() AND id=$1",
                    )
                    .bind(id)
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
                }
                _ => {}
            }
            Ok(())
        })
    }
    fn session<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, String> {
        Box::pin(async { Ok("fixture".into()) })
    }
    fn pending<'a>(&'a self, _: &'a mut PgWrite, _: usize) -> Pending<'a, Vec<Approval>> {
        Box::pin(async {
            Ok(vec![Approval {
                id: "approval".into(),
                digest: "digest".into(),
                task: "delegated".into(),
                label: "review synthetic-label".into(),
                app_only: false,
            }])
        })
    }
    fn decide<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a Value) -> Pending<'a, Value> {
        Box::pin(async { Ok(json!({"ok":true})) })
    }
    fn report_topic<'a>(
        &'a self,
        _: &'a mut PgWrite,
        report: &'a Report,
        bot: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Pending<'a, String> {
        if report.instance_id == "shared-fixture" {
            assert_eq!(bot, "shared-bot");
        }
        Box::pin(async { Ok("conv".into()) })
    }
}
#[tokio::test]
async fn signed_receiver_ack_retry_and_topic_cursor() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let vault = VaultKey::from_root(&[3; 32], None).unwrap();
        let scope = Scope {
            app_id: "shared".into(),
            actor_open_id: "alice".into(),
            tenant_key: "t".into(),
            chat_id: "chat".into(),
            group: false,
            binding_version: 4,
            identity_version: 1,
        };
        let dest = RouteTarget {
            wid: db.wid,
            target: Target::Workspace,
        };
        let mut d = Delivery {
            source_key: source(&scope, "message", "m"),
            destination: dest,
            scope,
            message_id: "m".into(),
            kind: "message".into(),
            event: json!({"sender":{"tenant_key":"t","sender_type":"user","sender_id":{"open_id":"alice"}},"message":{"chat_type":"p2p","chat_id":"chat","message_id":"m","message_type":"text","content":json!({"text":"how?"}).to_string()}}),
            digest: String::new(),
        };
        d.digest = digest(&d);
        let nonce = || {
            envelope(
                dest,
                1,
                Uuid::new_v4(),
                None,
                format!("POST {RECEIVE}"),
                RECEIVE,
            )
            .unwrap()
        };
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        // A crash after inserting the receipt must roll back the nonce and
        // message too. Reusing that exact request must then succeed.
        let first_env = nonce();
        sqlx::query("INSERT INTO app.personal_feishu_messages(wid,message_id,app_id,chat_id,chat_type,sender_open_id,created_at,state,payload,attempts,binding)
           VALUES(app.current_wid(),'earlier','shared','chat','p2p','alice',1,'pending','{}',9,$1),
                 (app.current_wid(),'other','shared','other','p2p','alice',2,'parked','{}',10,$1)")
            .bind(json!(d.scope)).execute(tx.connection()).await.unwrap();
        let (earlier, _) = tx.feishu_next_inbound().await.unwrap().unwrap();
        tx.feishu_inbound_failure(&earlier, false).await.unwrap();
        assert!(tx.feishu_next_inbound().await.unwrap().is_none());
        let rolled_back = tx
            .accept_feishu(Some(&first_env), &d, &Fixture)
            .await
            .unwrap();
        let (recovered, _) = tx.feishu_next_inbound().await.unwrap().unwrap();
        assert_eq!(recovered.message_id, "earlier");
        assert_eq!(recovered.attempts, 0);
        let other: String = sqlx::query_scalar(
            "SELECT state FROM app.personal_feishu_messages WHERE message_id='other'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(other, "parked");
        tx.resume_feishu_inbound().await.unwrap();
        let remaining: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.personal_feishu_messages WHERE state='parked'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(remaining, 0);
        drop(tx);
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let receipts: i64 = sqlx::query_scalar("SELECT count(*) FROM app.feishu_receipts")
            .fetch_one(tx.connection())
            .await
            .unwrap();
        assert_eq!(receipts, 0);
        assert!(tx.feishu_next_inbound().await.unwrap().is_none());
        let first = tx
            .accept_feishu(Some(&first_env), &d, &Fixture)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(
            tx.accept_feishu(Some(&first_env), &d, &Fixture)
                .await
                .is_err()
        );
        assert_eq!(rolled_back.receipt_id, first.receipt_id);
        let second = tx
            .accept_feishu(Some(&nonce()), &d, &Fixture)
            .await
            .unwrap();
        assert_eq!(first.receipt_id, second.receipt_id);
        for (binding, identity, actor) in [(3, 1, "alice"), (4, 0, "alice"), (4, 1, "other")] {
            let mut delayed = d.clone();
            delayed.scope.binding_version = binding;
            delayed.scope.identity_version = identity;
            delayed.scope.actor_open_id = actor.into();
            delayed.message_id = "delayed".into();
            delayed.event["message"]["message_id"] = "delayed".into();
            delayed.event["sender"]["sender_id"]["open_id"] = actor.into();
            delayed.source_key = source(&delayed.scope, "message", "delayed");
            delayed.digest = digest(&delayed);
            assert!(matches!(
                tx.accept_feishu(Some(&nonce()), &delayed, &Fixture).await,
                Err(CoreError::Forbidden)
            ));
        }
        assert!(tx.feishu_binding("shared", "chat").await.unwrap().as_ref() == Some(&d.scope));
        let mut forged = d.clone();
        forged.destination.wid = Uuid::new_v4();
        forged.digest = digest(&forged);
        assert!(
            tx.accept_feishu(Some(&nonce()), &forged, &Fixture)
                .await
                .is_err()
        );
        tx.commit().await.unwrap();
        let (msg, _) = store
            .read(&ctx)
            .await
            .unwrap()
            .feishu_next_inbound()
            .await
            .unwrap()
            .unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.route_feishu(&msg, Some(("bot", "robot")), None, &Fixture, &Local)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(tx.feishu_next_inbound().await.unwrap().is_none());
        tx.lock_workflow().await.unwrap();
        tx.drain_chat(&Local).await.unwrap();
        tx.commit().await.unwrap();
        let (task, conv): (String, String) = sqlx::query_as(
            "SELECT task_id,conversation_id FROM app.agent_topic_inputs WHERE client_id=$1",
        )
        .bind(first.receipt_id)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let mut notices = store.subscribe();
        tx.publish_chat(crate::domains::conversations::Publication {
            bot: "bot",
            role: "assistant",
            kind: "message",
            content: &"x".repeat(3510),
            source: "answer",
            task: Some(&task),
            conversation: Some(&conv),
            sender: None,
        })
        .await
        .unwrap();
        let placeholder = Intent {
            source: "placeholder:shared:chat:m",
            app: "shared",
            chat: "chat",
            conversation: &conv,
            ..reply(0)
        };
        assert!(tx.enqueue_feishu(&placeholder).await.unwrap());
        let pending = tx.claim_feishu_part().await.unwrap().unwrap();
        tx.settle_feishu(&pending, &transport::unknown())
            .await
            .unwrap();
        assert!(notices.try_recv().is_err());
        tx.commit().await.unwrap();
        assert!(
            std::iter::from_fn(|| notices.try_recv().ok())
                .any(|n| n.topic == PUBLISH && n.wid == db.wid)
        );
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(tx.feishu_publish_batch(&vault).await.unwrap());
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(!tx.feishu_publish_batch(&vault).await.unwrap());
        assert!(tx.claim_feishu_part().await.unwrap().is_none());
        let parked: (String, i64) =
            sqlx::query_as("SELECT waiting_for,next_at FROM app.feishu_reply_waiting")
                .fetch_one(tx.connection())
                .await
                .unwrap();
        assert_eq!(parked, (pending.part.id.clone(), i64::MAX));
        let placeholder = tx.feishu_close_candidate(&pending.part.id).await.unwrap();
        let close = Reconcile {
            id: pending.part.id.clone(),
            action: "cancel".into(),
            message_id: None,
            evidence: "close old placeholder".into(),
            confirmed_not_delivered: false,
        };
        tx.reconcile_feishu(&placeholder, &close, "owner")
            .await
            .unwrap();
        tx.feishu_waiting(&vault).await.unwrap();
        let p = tx.claim_feishu_part().await.unwrap().unwrap();
        assert_eq!(
            p.part.uuid,
            &part_key("reply:answer", "shared", "chat", 0)[..32]
        );
        assert!(p.part.binding == Some(d.scope));
        tx.commit().await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM app.feishu_delivery_parts WHERE source_key='reply:answer'"
            )
            .fetch_one(&db.admin)
            .await
            .unwrap(),
            2
        );
    }
    isolated(scenario).await
}

#[tokio::test]
async fn registration_expiry_cancel_and_owner_check() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let cipher = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let input = json!({"botId":"bot"});
        tx.feishu_manage("register/start", &input, &cipher, None, &Fixture)
            .await
            .unwrap();
        assert!(
            tx.feishu_manage("register/start", &input, &cipher, None, &Fixture)
                .await
                .is_err()
        );
        let flow = tx.claim_feishu_flow(&cipher).await.unwrap().unwrap();
        let token = oauth::scan_token().unwrap();
        let wait = || Step::Wait {
            payload: json!({"code":"synthetic"}),
            url: Some("https://accounts.feishu.cn/qr".into()),
            until: now() + 60000,
            delay: 5000,
        };
        tx.settle_feishu_flow(&flow, Ok(wait()), Some(&token), &cipher, None, &Fixture)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.read(&ctx).await.unwrap();
        assert_eq!(
            tx.feishu_scan(&token).await.unwrap().as_deref(),
            Some("https://accounts.feishu.cn/qr")
        );
        assert!(tx.feishu_scan("expired").await.unwrap().is_none());
        assert_eq!(
            tx.feishu_flow_state(&cipher).await.unwrap()["job"]["scanPath"],
            format!("/feishu/s/{token}")
        );
        drop(tx);
        db.seed(&store, &ctx, &f, "UPDATE app.feishu_flows SET expires_at=1")
            .await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(tx.feishu_scan(&token).await.unwrap().is_none());
        tx.feishu_manage("register/cancel", &json!({}), &cipher, None, &Fixture)
            .await
            .unwrap();
        tx.settle_feishu_flow(&flow, Ok(wait()), Some(&token), &cipher, None, &Fixture)
            .await
            .unwrap();
        assert!(tx.feishu_scan(&token).await.unwrap().is_none());
        tx.feishu_manage(
            "user-auth/start",
            &json!({"id":"connector"}),
            &cipher,
            None,
            &Fixture,
        )
        .await
        .unwrap();
        let auth = tx.claim_feishu_flow(&cipher).await.unwrap().unwrap();
        tx.settle_feishu_flow(
            &auth,
            Ok(Step::Authorized {
                actor: "other".into(),
                grant: json!({"expiresAt":now()+5000,"scope":[]}),
            }),
            None,
            &cipher,
            None,
            &Fixture,
        )
        .await
        .unwrap();
        assert_eq!(
            tx.feishu_flow_state(&cipher).await.unwrap()["userAuth"]["stage"],
            "error"
        );
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn group_scope_delivery_tools_and_late_gateway_receipt() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.feishu_destinations(wid,app_id,chat_id,actor_open_id,chat_type) VALUES(app.current_wid(),'a','g','alice','group');
 INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,task_id,created_at,state,conversation_id) VALUES(app.current_wid(),'a','g','m','group','member','task',1,'routed','conv')").await;
        let vault = VaultKey::from_root(&[8; 32], None).unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        assert_eq!(
            tx.feishu_origin("task").await.unwrap().unwrap()["chat_id"],
            "g"
        );
        assert!(
            tx.feishu_authorize_tool("task", true, false, None)
                .await
                .is_err()
        );
        tx.feishu_authorize_tool("task", false, false, Some(("a", "g")))
            .await
            .unwrap();
        assert!(
            tx.feishu_authorize_tool("task", false, false, Some(("a", "c")))
                .await
                .is_err()
        );
        let args = json!({"operation":"upsert","appId":"a","chatId":"g","audience":"public","kinds":["news"],"instanceId":"i"});
        assert!(
            tx.feishu_delivery_tool("task", false, "sub", &args)
                .await
                .is_err()
        );
        let sub = tx
            .feishu_delivery_tool("owner", false, "sub", &args)
            .await
            .unwrap();
        assert_eq!(
            sub,
            tx.feishu_delivery_tool("owner", false, "sub", &args)
                .await
                .unwrap()
        );
        let report:Report=serde_json::from_value(json!({"instanceId":"i","reportId":"r","version":"v","kind":"news","views":[{"audience":"private","content":"secret","verified":true},{"audience":"public","content":"news","verified":true}]})).unwrap();
        assert_eq!(
            tx.feishu_report(&report, &vault, &Fixture).await.unwrap()["queued"],
            1
        );
        assert_eq!(
            tx.feishu_report(&report, &vault, &Fixture).await.unwrap()["queued"],
            0
        );
        let part = tx.claim_feishu_part().await.unwrap().unwrap();
        assert!(!part.part.content.contains("secret"));
        tx.settle_feishu(
            &part,
            &Outcome {
                state: "sent".into(),
                message_id: Some("om_report".into()),
                evidence: None,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let action = tx
            .feishu_action(
                "task",
                "act",
                "a",
                "feishu_send",
                &json!({"content":"hello"}),
                &vault,
            )
            .await
            .unwrap();
        assert_eq!(action["sourceKey"], "tool:act");
        assert!(
            tx.feishu_action(
                "task",
                "act",
                "a",
                "feishu_send",
                &json!({"content":"forged"}),
                &vault
            )
            .await
            .is_err()
        );
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let scope = Scope {
            app_id: "shared".into(),
            actor_open_id: "alice".into(),
            tenant_key: "t".into(),
            chat_id: "g2".into(),
            group: true,
            binding_version: 1,
            identity_version: 1,
        };
        let dest = RouteTarget {
            wid: db.wid,
            target: Target::Workspace,
        };
        let mut d = Delivery {
            source_key: source(&scope, "claim", "m"),
            destination: dest,
            scope,
            message_id: "m".into(),
            kind: "claim".into(),
            event: json!({}),
            digest: String::new(),
        };
        d.digest = digest(&d);
        let env = envelope(
            dest,
            1,
            Uuid::new_v4(),
            None,
            format!("POST {RECEIVE}"),
            RECEIVE,
        )
        .unwrap();
        tx.accept_feishu(Some(&env), &d, &Fixture).await.unwrap();
        let intent = Intent {
            source: "reply:shared",
            app: "shared",
            chat: "g2",
            audience: "public",
            ..reply(0)
        };
        tx.enqueue_feishu(&intent).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let first = tx.claim_feishu_part().await.unwrap().unwrap();
        assert_eq!(first.part.source_key, "tool:act");
        tx.settle_feishu(&first, &transport::unknown())
            .await
            .unwrap();
        let a = tx.claim_feishu_part().await.unwrap().unwrap();
        assert_eq!(a.part.app_id, "shared");
        tx.settle_feishu(&a, &transport::unknown()).await.unwrap();
        tx.commit().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.feishu_delivery_parts SET next_at=0 WHERE state='unknown'",
        )
        .await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let p = tx.feishu_lookup_due().await.unwrap().unwrap();
        let mut last = tx.feishu_next_lookup().await.unwrap().unwrap();
        for _ in 1..8 {
            assert!(tx.feishu_lookup_due().await.unwrap().is_none());
            sqlx::query("UPDATE app.feishu_delivery_parts SET next_at=0 WHERE state='unknown'")
                .execute(tx.connection())
                .await
                .unwrap();
            let again = tx.feishu_lookup_due().await.unwrap().unwrap();
            assert_eq!(again.uuid, p.uuid);
            tx.feishu_accept_lookup(&again, &transport::unknown())
                .await
                .unwrap();
            if let Some(next) = tx.feishu_next_lookup().await.unwrap() {
                assert!(next > last);
                last = next;
            }
        }
        assert!(tx.feishu_next_lookup().await.unwrap().is_none());
        assert!(tx.claim_feishu_part().await.unwrap().is_none());
        assert_eq!(tx.feishu_part(&p.id).await.unwrap().state, "unknown");
        let response = Outcome {
            state: "sent".into(),
            message_id: Some("om_gateway".into()),
            evidence: Some("delivery-1".into()),
        };
        let mut stale = p.clone();
        stale.attempts -= 1;
        tx.feishu_accept_lookup(&stale, &response).await.unwrap();
        assert_eq!(tx.feishu_part(&p.id).await.unwrap().state, "unknown");
        tx.feishu_accept_lookup(&p, &response).await.unwrap();
        tx.feishu_accept_lookup(&p, &response).await.unwrap();
        assert_eq!(tx.feishu_part(&p.id).await.unwrap().state, "sent");
        let mut rejected = intent;
        rejected.source = "reply:rejected";
        tx.enqueue_feishu(&rejected).await.unwrap();
        let a = tx.claim_feishu_part().await.unwrap().unwrap();
        tx.settle_feishu(&a, &transport::unknown()).await.unwrap();
        let before = tx.feishu_part(&a.part.id).await.unwrap();
        let closed = Outcome {
            state: "failed".into(),
            message_id: None,
            evidence: Some("gateway_rejected".into()),
        };
        tx.feishu_accept_lookup(&before, &closed).await.unwrap();
        assert_eq!(tx.feishu_part(&before.id).await.unwrap().state, "failed");
        assert!(tx.claim_feishu_part().await.unwrap().is_none());
        // The gateway may lose the initial HTTP response. Do not send
        // another card until it confirms that the original patch failed.
        let card = Intent {
            source: "reply:shared-card",
            target: Some("om_placeholder"),
            msg_type: "interactive",
            ..rejected
        };
        tx.enqueue_feishu(&card).await.unwrap();
        let send = tx.claim_feishu_part().await.unwrap().unwrap();
        tx.settle_feishu(&send, &transport::unknown())
            .await
            .unwrap();
        let part = tx.feishu_part(&send.part.id).await.unwrap();
        assert_eq!(part.state, "unknown");
        assert!(tx.claim_feishu_part().await.unwrap().is_none());
        tx.commit().await.unwrap();
        let refused = Outcome {
            state: "failed".into(),
            message_id: None,
            evidence: Some("api:230011".into()),
        };
        for _ in 0..2 {
            let ack = store
                .register_result(&ctx, &f, &Confirmation::Lookup(&part, &refused))
                .await
                .unwrap();
            assert_eq!(ack["state"], "pending");
        }
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let alternate = tx.claim_feishu_part().await.unwrap().unwrap();
        assert_eq!(alternate.part.operation, "send");
        assert_ne!(
            request(&alternate.part).source_key,
            request(&part).source_key
        );
        assert_ne!(alternate.part.uuid, part.uuid);
        assert!(alternate.part.binding == part.binding);
        tx.settle_feishu(&alternate, &response).await.unwrap();
        assert!(tx.claim_feishu_part().await.unwrap().is_none());
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn interrupted_refresh_keeps_grant_and_retries_after_backoff() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let cipher = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
        let grant = json!({"accessToken":"old","refreshToken":"refresh","expiresAt":now()+2000,"refreshExpiresAt":now()+86400000,"scope":["doc"]});
        let encoded = cipher.encrypt_json(&grant).unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        sqlx::query("UPDATE app.personal_feishu_apps SET user_token=$1")
            .bind(&encoded)
            .execute(tx.connection())
            .await
            .unwrap();
        assert!(
            tx.feishu_user_access("a", "owner", true, &cipher)
                .await
                .is_err()
        );
        let Access::Refresh { attempt: first, .. } = tx
            .feishu_user_access("a", "owner", false, &cipher)
            .await
            .unwrap()
        else {
            panic!()
        };
        tx.commit().await.unwrap();

        // Another caller observes the same outstanding exchange.
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(
            matches!(tx.feishu_user_access("a","owner",false,&cipher).await,Ok(Access::Wait(id)) if id==first)
        );
        assert!(
            tx.feishu_refresh_observation("a", first, &cipher)
                .await
                .unwrap()
                .is_none()
        );
        sqlx::query("UPDATE app.personal_feishu_apps SET refresh_at=1")
            .execute(tx.connection())
            .await
            .unwrap();
        tx.feishu_maintenance().await.unwrap();
        assert_eq!(
            tx.feishu_refresh_observation("a", first, &cipher).await,
            Err(CoreError::Busy)
        );
        for failure in [
            CoreError::UnknownEffect,
            CoreError::Timeout,
            CoreError::Busy,
        ] {
            assert!(matches!(
                tx.feishu_user_access("a", "owner", false, &cipher).await,
                Err(CoreError::Busy)
            ));
            sqlx::query("UPDATE app.personal_feishu_apps SET refresh_at=refresh_at-6000")
                .execute(tx.connection())
                .await
                .unwrap();
            let Access::Refresh { attempt, token } = tx
                .feishu_user_access("a", "owner", false, &cipher)
                .await
                .unwrap()
            else {
                panic!()
            };
            assert!(token == "refresh");
            tx.feishu_refresh_result("a", attempt, &cipher, Err(failure))
                .await
                .unwrap();
            let stored: String =
                sqlx::query_scalar("SELECT user_token FROM app.personal_feishu_apps")
                    .fetch_one(tx.connection())
                    .await
                    .unwrap();
            assert!(stored == encoded);
        }
        sqlx::query("UPDATE app.personal_feishu_apps SET refresh_at=1")
            .execute(tx.connection())
            .await
            .unwrap();
        let Access::Refresh { attempt, .. } = tx
            .feishu_user_access("a", "owner", false, &cipher)
            .await
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(
            tx.feishu_refresh_result("a", first, &cipher, Ok(&grant))
                .await,
            Err(CoreError::StaleFence)
        );
        tx.commit().await.unwrap();
        let mut follower = store.write(&ctx, &f).await.unwrap();
        assert!(
            matches!(follower.feishu_user_access("a","owner",false,&cipher).await,Ok(Access::Wait(id)) if id==attempt)
        );
        follower.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let fresh = json!({"accessToken":"new","refreshToken":"rotated","expiresAt":now()+600000,"scope":[]});
        tx.feishu_refresh_result("a", attempt, &cipher, Ok(&fresh))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let observed = store
            .read(&ctx)
            .await
            .unwrap()
            .feishu_refresh_observation("a", attempt, &cipher)
            .await
            .unwrap();
        assert!(observed.as_deref() == Some("new"));

        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(
            matches!(tx.feishu_access_for_request("a","owner",false,&cipher,Some("old")).await,Ok(Access::Ready(v)) if v=="new")
        );
        let Access::Refresh { attempt, .. } = tx
            .feishu_access_for_request("a", "owner", false, &cipher, Some("new"))
            .await
            .unwrap()
        else {
            panic!()
        };
        tx.feishu_refresh_result("a", attempt, &cipher, Err(CoreError::Unauthorized))
            .await
            .unwrap();
        assert_eq!(
            tx.feishu_refresh_observation("a", attempt, &cipher).await,
            Err(CoreError::Unauthorized)
        );
        let cleared: bool = sqlx::query_scalar(
            "SELECT user_token IS NULL AND refresh_state='denied' FROM app.personal_feishu_apps",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert!(cleared);
        let audited:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.feishu_closed_effects WHERE kind='refresh' AND operation_id=$1)").bind(first.to_string()).fetch_one(tx.connection()).await.unwrap();
        assert!(audited);
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn due_part_plan_ignores_ten_thousand_sent_rows() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        for i in 0..20 {
            if i % 4 == 0 {
                store.renew(&ctx, &f).await.unwrap();
            }
            db.seed(&store,&ctx,&f,&format!("INSERT INTO app.feishu_delivery_parts(wid,id,source_key,app_id,chat_id,conversation_id,content,part,uuid,state,created_at) SELECT app.current_wid(),i::text,'s'||i,'a','c','conv','{{}}',0,'uuid'||i,'sent',i FROM generate_series({},{}) i",i*500+1,(i+1)*500)).await;
        }
        sqlx::query("ANALYZE app.feishu_delivery_parts")
            .execute(&db.admin)
            .await
            .unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let plan=sqlx::query_scalar::<_,String>("EXPLAIN SELECT id FROM app.feishu_delivery_parts WHERE wid=$1 AND state='pending' AND next_at<=$2 ORDER BY next_at,created_at,part,id LIMIT 1 FOR UPDATE SKIP LOCKED").bind(db.wid).bind(now()).fetch_all(tx.connection()).await.unwrap().join(" ");
        assert!(plan.contains("feishu_queue"), "{plan}");
        assert!(tx.claim_feishu_part().await.unwrap().is_none());
    }
    isolated(scenario).await
}

#[tokio::test]
async fn image_upload_then_revocation_and_card_replay() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,task_id,created_at,state,conversation_id) VALUES(app.current_wid(),'a','c','m','p2p','alice','task',1,'routed','conv')").await;
        let vault = VaultKey::from_root(&[7; 32], None).unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let sticker = tx
            .feishu_sticker("create", &json!({"name":"icon","data":"iVBORw0KGgo="}))
            .await
            .unwrap();
        tx.feishu_action(
            "task",
            "stick",
            "a",
            "feishu_sticker",
            &json!({"sticker_id":sticker["sticker"]["id"]}),
            &vault,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let upload = tx.claim_feishu_part().await.unwrap().unwrap();
        assert_eq!(upload.part.msg_type, "upload_image");
        assert_ne!(request(&upload.part).uuid, upload.part.uuid);
        tx.settle_feishu(
            &upload,
            &Outcome {
                state: "sent".into(),
                message_id: Some("img_x".into()),
                evidence: None,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.feishu_destinations SET enabled=0",
        )
        .await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(tx.claim_feishu_part().await.unwrap().is_none());
        assert_eq!(
            tx.feishu_part(&upload.part.id).await.unwrap().state,
            "cancelled"
        );
        tx.commit().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.feishu_destinations SET enabled=1",
        )
        .await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let approval = Approval {
            id: "approval".into(),
            digest: "hash".into(),
            task: "task".into(),
            label: "ok".into(),
            app_only: false,
        };
        tx.enqueue_feishu(&Intent {
            source: "approval:approval",
            content: card("ok", Some(&approval)),
            msg_type: "interactive",
            ..reply(0)
        })
        .await
        .unwrap();
        let click = tx.claim_feishu_part().await.unwrap().unwrap();
        tx.settle_feishu(
            &click,
            &Outcome {
                state: "sent".into(),
                message_id: Some("om_card".into()),
                evidence: None,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let scope = Scope {
            app_id: "a".into(),
            tenant_key: "t".into(),
            chat_id: "c".into(),
            actor_open_id: "alice".into(),
            group: false,
            binding_version: 0,
            identity_version: 0,
        };
        let mut d = Delivery {
            source_key: source(&scope, "card", "card:1"),
            destination: RouteTarget {
                wid: db.wid,
                target: Target::Workspace,
            },
            scope,
            message_id: "card:1".into(),
            kind: "card".into(),
            event: json!({"context":{"open_message_id":"om_card"},"operator":{"open_id":"alice"},"action":{"value":{"kind":"approval","id":"approval","hash":"hash","decision":"allow"}}}),
            digest: String::new(),
        };
        d.digest = digest(&d);
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let first = tx.accept_feishu(None, &d, &Fixture).await.unwrap();
        let second = tx.accept_feishu(None, &d, &Fixture).await.unwrap();
        assert_eq!(first.receipt_id, second.receipt_id);
        d.event["action"]["value"]["hash"] = "forged".into();
        d.digest = digest(&d);
        assert!(matches!(
            tx.accept_feishu(None, &d, &Fixture).await,
            Err(CoreError::InputMismatch)
        ));
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn owner_close_unblocks_only_the_affected_reply() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        for i in 0..3 {
            assert!(tx.enqueue_feishu(&reply(i)).await.unwrap());
        }
        let a = tx.claim_feishu_part().await.unwrap().unwrap();
        tx.settle_feishu(&a, &transport::unknown()).await.unwrap();
        assert!(tx.claim_feishu_part().await.unwrap().is_none());
        assert!(tx.claim_feishu_part().await.unwrap().is_none());
        assert_eq!(tx.feishu_next_send().await.unwrap(), i64::MAX);
        let m = Intent {
            source: "independent",
            ..reply(0)
        };
        assert!(tx.enqueue_feishu(&m).await.unwrap());
        let other = tx.claim_feishu_part().await.unwrap().unwrap();
        assert_eq!(other.part.source_key, "independent");
        tx.settle_feishu(&other, &transport::before_send(&CoreError::Timeout))
            .await
            .unwrap();
        let other = tx.feishu_part(&other.part.id).await.unwrap();
        assert_eq!(other.state, "pending");
        assert!(other.first_post_at.is_none());
        let close = Reconcile {
            id: a.part.id.clone(),
            action: "cancel".into(),
            message_id: None,
            evidence: "owner closed".into(),
            confirmed_not_delivered: false,
        };
        sqlx::query("UPDATE app.feishu_destinations SET enabled=0")
            .execute(tx.connection())
            .await
            .unwrap();
        sqlx::query("UPDATE app.feishu_destinations SET actor_open_id='new-owner'")
            .execute(tx.connection())
            .await
            .unwrap();
        let listed = tx.feishu_deliveries().await.unwrap();
        assert_eq!(listed["parts"], json!([]));
        assert_eq!(listed["unresolvedIds"], json!([close.id]));
        let prior = tx.feishu_close_candidate(&close.id).await.unwrap();
        tx.reconcile_feishu(&prior, &close, "owner").await.unwrap();
        let current = tx.feishu_close_candidate(&close.id).await.unwrap();
        tx.reconcile_feishu(&current, &close, "owner")
            .await
            .unwrap();
        assert_eq!(current.state, "cancelled");
        assert!(tx.settle_feishu(&a, &transport::unknown()).await.is_err());
        tx.commit().await.unwrap();
        let counts:(i64,i64,i64)=sqlx::query_as("SELECT count(*) FILTER(WHERE state='cancelled'),count(*) FILTER(WHERE state='pending'),(SELECT count(*) FROM app.feishu_delivery_reconciliations WHERE action='cancel') FROM app.feishu_delivery_parts").fetch_one(&db.admin).await.unwrap();
        assert_eq!(counts, (3, 1, 1));
    }
    isolated(scenario).await
}

#[tokio::test]
async fn stale_profiles_and_flows_require_explicit_restart() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let cipher = WorkspaceCipher::from_root(&[5; 32], None).unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.feishu_queue_profile("bot").await.unwrap();
        let (_, _, _, revision) = tx.feishu_claim_profile().await.unwrap().unwrap();
        tx.feishu_recover_profile().await.unwrap();
        assert_eq!(
            tx.feishu_app("connector").await.unwrap()["profile_status"],
            "sending"
        );
        sqlx::query("UPDATE app.personal_feishu_apps SET profile_started_at=1")
            .execute(tx.connection())
            .await
            .unwrap();
        tx.feishu_maintenance().await.unwrap();
        tx.feishu_queue_profile("bot").await.unwrap();
        assert!(tx.feishu_claim_profile().await.unwrap().is_none());
        assert_eq!(
            tx.feishu_app("connector").await.unwrap()["profile_status"],
            "unknown"
        );
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.feishu_manage(
            "receiver",
            &json!({"id":"connector","version":1,"botId":"bot"}),
            &cipher,
            None,
            &Fixture,
        )
        .await
        .unwrap();
        let (_, _, _, new) = tx.feishu_claim_profile().await.unwrap().unwrap();
        assert!(new > revision);
        tx.feishu_profile_finish("connector", revision, "publication")
            .await
            .unwrap();
        assert_eq!(
            tx.feishu_app("connector").await.unwrap()["profile_status"],
            "sending"
        );
        let v = json!({"botId":"bot"});
        tx.feishu_manage("register/start", &v, &cipher, None, &Fixture)
            .await
            .unwrap();
        let first = tx.claim_feishu_flow(&cipher).await.unwrap().unwrap();
        tx.settle_feishu_flow(
            &first,
            Err(CoreError::UnknownEffect),
            None,
            &cipher,
            None,
            &Fixture,
        )
        .await
        .unwrap();
        assert!(tx.claim_feishu_flow(&cipher).await.unwrap().is_none());
        assert!(
            value(&tx.feishu_flow_state(&cipher).await.unwrap()["job"]["error"])
                .contains("结果不明")
        );
        tx.feishu_manage("register/start", &v, &cipher, None, &Fixture)
            .await
            .unwrap();
        let next = tx.claim_feishu_flow(&cipher).await.unwrap().unwrap();
        assert_ne!(first.generation, next.generation);
        tx.feishu_manage("register/cancel", &json!({}), &cipher, None, &Fixture)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM app.feishu_closed_effects")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(count, 3);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn group_cache_reads_do_not_schedule_or_lock() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.feishu_connect_state("a", "connected", None)
            .await
            .unwrap();
        tx.feishu_group_page(
            "a",
            &[json!({"chat_id":"group","name":"test"})],
            Some(&["group".into()]),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        for _ in 0..5 {
            tx.feishu_group_refresh_result("a", false).await.unwrap();
        }
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(
            read.feishu_next_group_refresh().await.unwrap().unwrap().1,
            0
        );
        assert!(read.feishu_group_cache("a").await.unwrap() > now());
        assert_eq!(
            read.feishu_groups("connector", None, true)
                .await
                .unwrap()
                .len(),
            1
        );
        drop(read);
        assert!(tx.feishu_next_group_refresh().await.unwrap().is_none());
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

async fn private_input(tx: &mut PgWrite, id: &str, kind: &str, data: Value, media: Media) {
    tx.lock_workflow().await.unwrap();
    let payload=json!({"message":{"message_type":kind,"parent_id":media.parent.as_ref().map(|_|"previous"),"content":data.to_string()}}).to_string();
    sqlx::query("INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,created_at,state,payload) VALUES(app.current_wid(),'a','c',$1,'p2p','alice',1,'pending',$2)").bind(id).bind(&payload).execute(tx.connection()).await.unwrap();
    let (x, _) = tx.feishu_next_inbound().await.unwrap().unwrap();
    assert_eq!(x.message_id, id);
    tx.route_feishu_media(&x, None, None, &Fixture, &Local, media)
        .await
        .unwrap();
    tx.route_feishu(&x, None, None, &Fixture, &Local)
        .await
        .unwrap();
}
#[tokio::test]
async fn private_window_expires_and_quoted_images_bind_once() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        private_input(
            &mut tx,
            "start",
            "text",
            json!({"text":"存表情包"}),
            Media::default(),
        )
        .await;
        let until: i64 = sqlx::query_scalar("SELECT ingest_until FROM app.feishu_destinations")
            .fetch_one(tx.connection())
            .await
            .unwrap();
        assert!((now() + 295000..=now() + 300000).contains(&until));
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let image = json!({"base64":"iVBORw0KGgo=","mime":"image/png"});
        private_input(
            &mut tx,
            "inside",
            "image",
            json!({"image_key":"k"}),
            Media {
                sticker: Some(image.clone()),
                ..Default::default()
            },
        )
        .await;
        private_input(
            &mut tx,
            "native",
            "sticker",
            json!({"file_key":"f"}),
            Media::default(),
        )
        .await;
        assert_eq!(tx.feishu_stickers(None).await.unwrap().len(), 2);
        sqlx::query("UPDATE app.feishu_destinations SET ingest_until=1")
            .execute(tx.connection())
            .await
            .unwrap();
        let cipher = WorkspaceCipher::from_workspace_key(&[6; 32]).unwrap();
        let files = |key: &str, quoted: bool| ChatImage {
            key: key.into(),
            quoted,
            object: None,
            upload: core_domain::domains::attachments::upload(
                &json!({"botId":"bot","name":format!("{key}.png"),"data":image["base64"]}),
                &cipher,
            )
            .unwrap(),
        };
        let media = Media {
            images: vec![files("a", false), files("b", false), files("q", true)],
            parent: Some(
                json!({"msg_type":"image","body":{"content":json!({"image_key":"q"}).to_string()}}),
            ),
            ..Default::default()
        };
        private_input(
            &mut tx,
            "post",
            "post",
            json!({"content":[[{"tag":"img","image_key":"a"},{"tag":"img","image_key":"b"}]]}),
            media,
        )
        .await;
        private_input(
            &mut tx,
            "outside",
            "image",
            json!({"image_key":"other"}),
            Media {
                images: vec![files("other", false)],
                sticker: Some(image.clone()),
                ..Default::default()
            },
        )
        .await;
        let links:Vec<String>=sqlx::query_scalar("SELECT m.content FROM app.chat_visible m JOIN app.chat_attachments a ON m.id=a.message_id ORDER BY m.seq").fetch_all(tx.connection()).await.unwrap();
        assert_eq!(links.len(), 4);
        assert!(links[0].starts_with("> 引用消息：[q.png]("));
        assert_eq!(links[0].matches("/api/attachments/").count(), 3);
        assert!(links[3].starts_with("[other.png]"));
        assert_eq!(tx.feishu_stickers(None).await.unwrap().len(), 2);
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}
const PERSONAL: &str = "INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,task_id,created_at,state,conversation_id) VALUES(app.current_wid(),'a','c','m','p2p','alice','task',1,'routed','conv')";
#[tokio::test]
async fn progress_edits_are_coalesced_and_final_wins() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store, &ctx, &f, PERSONAL).await;
        let vault = VaultKey::from_root(&[1; 32], None).unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let initial = Intent {
            source: "placeholder:a:c:m",
            msg_type: "interactive",
            content: card("处理中", None),
            ..reply(0)
        };
        assert!(tx.enqueue_feishu(&initial).await.unwrap());
        let p = tx.claim_feishu_part().await.unwrap().unwrap();
        let sent = Outcome {
            state: "sent".into(),
            message_id: Some("om_card".into()),
            evidence: None,
        };
        tx.settle_feishu(&p, &sent).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(tx.feishu_progress("task", "first", &vault).await.unwrap());
        assert!(!tx.feishu_progress("task", "first", &vault).await.unwrap());
        assert!(tx.feishu_progress("task", "second", &vault).await.unwrap());
        let p = tx.claim_feishu_part().await.unwrap().unwrap();
        assert!(p.part.content.contains("second") && p.part.content.contains("正在继续处理"));
        assert_eq!(p.part.operation, "patch");
        assert!(
            tx.enqueue_feishu(&Intent {
                source: "reply:final",
                target: Some("om_card"),
                ..reply(0)
            })
            .await
            .unwrap()
        );
        assert!(tx.claim_feishu_part().await.unwrap().is_none());
        tx.settle_feishu(&p, &transport::unknown()).await.unwrap();
        assert!(!tx.feishu_progress("task", "stale", &vault).await.unwrap());
        sqlx::query("UPDATE app.feishu_delivery_parts SET next_at=0 WHERE state='pending'")
            .execute(tx.connection())
            .await
            .unwrap();
        assert_eq!(
            tx.claim_feishu_part()
                .await
                .unwrap()
                .unwrap()
                .part
                .source_key,
            "reply:final"
        );
        assert!(!tx.feishu_send_allowed(&p.part).await.unwrap());
        tx.commit().await.unwrap();
    })
    .await
}
#[tokio::test]
async fn management_receipts_variants_and_all_destinations() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store, &ctx, &f, PERSONAL).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.feishu_group_settings(wid,app_id,chat_id,updated_at) VALUES(app.current_wid(),'a','g',1);
        INSERT INTO app.feishu_destinations(wid,app_id,chat_id,chat_type,actor_open_id) SELECT app.current_wid(),'a','g'||i,'group','alice' FROM generate_series(1,1001) i").await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let s = tx
            .feishu_sticker("create", &json!({"name":"yes","data":"iVBORw0KGgo="}))
            .await
            .unwrap();
        let sid = &s["sticker"]["id"];
        let vault = VaultKey::from_root(&[2; 32], None).unwrap();
        for (tool, arg) in [
            (
                "feishu_sticker_manage",
                json!({"operation":"update","sticker_id":sid,"usage_hint":"ok"}),
            ),
            (
                "feishu_group_config",
                json!({"operation":"update_defaults","jev_config":{"aliases":["foo"]}}),
            ),
            (
                "feishu_group_config",
                json!({"operation":"update_group","chat_id":"g","trigger":"jev","reply_in_thread":true}),
            ),
        ] {
            let m = Management {
                task: "task",
                other_group: false,
                connector: "connector",
                tool,
                args: &arg,
                configured: true,
            };
            let key = value(&arg["operation"]);
            let v = tx.feishu_manage_write(key, &m).await.unwrap();
            assert_eq!(v, tx.feishu_manage_write(key, &m).await.unwrap());
            assert_eq!(v["ok"], true);
        }
        tx.feishu_members("a", "g", &json!({"ou_a":"A","ou_b":"B"}))
            .await
            .unwrap();
        assert!(!tx.feishu_need_members("a", "g").await.unwrap());
        let incoming=Inbound{app_id:"a".into(),chat_id:"g".into(),chat_type:"group".into(),sender_open_id:"ou_a".into(),message_id:"new".into(),payload:json!({"message":{"message_type":"image","content":json!({"image_key":"image"}).to_string()}}).to_string(),binding:None,attempts:0};
        let input = tx.feishu_judge_input(&incoming).await.unwrap().unwrap();
        assert_eq!(input["currentMessage"]["sender"], "A");
        assert_eq!(input["currentMessage"]["has_image"], true);
        assert_eq!(input["skipJudge"], false);
        for (tool, arg) in [
            ("feishu_sticker", json!({"query":"yes"})),
            ("feishu_send", json!({"format":"card","content":"hi"})),
            ("feishu_react", json!({"emoji_type":"OK"})),
            ("feishu_silence", json!({"reason":"ack"})),
        ] {
            let v = tx
                .feishu_action("task", tool, "a", tool, &arg, &vault)
                .await
                .unwrap();
            assert_eq!(
                v,
                tx.feishu_action("task", tool, "a", tool, &arg, &vault)
                    .await
                    .unwrap()
            );
        }
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert!(
            read.feishu_destinations()
                .await
                .unwrap()
                .as_array()
                .unwrap()
                .len()
                > 1000
        );
        for (tool, op) in [
            ("feishu_sticker_manage", "list"),
            ("feishu_group_config", "get"),
            ("feishu_group_config", "decisions"),
        ] {
            let arg = json!({"operation":op});
            let mut m = Management {
                task: "task",
                other_group: false,
                connector: "connector",
                tool,
                args: &arg,
                configured: true,
            };
            let v = read.feishu_manage_read(&m).await.unwrap();
            if op == "get" {
                assert_eq!(v["groups"][0]["trigger"], "jev")
            }
            if op == "list" {
                assert_eq!(v["stickers"][0]["usageHint"], "ok")
            }
            m.other_group = true;
            assert!(read.feishu_manage_read(&m).await.is_err())
        }
        drop(read);
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let arg = json!({"operation":"delete","sticker_id":sid});
        let m = Management {
            task: "task",
            other_group: false,
            connector: "connector",
            tool: "feishu_sticker_manage",
            args: &arg,
            configured: true,
        };
        tx.feishu_manage_write("delete", &m).await.unwrap();
        tx.feishu_manage_write("delete", &m).await.unwrap();
        assert!(tx.feishu_stickers(None).await.unwrap().is_empty());
    }
    isolated(scenario).await
}

#[tokio::test]
async fn chat_sticker_and_download_are_scoped_and_receipted() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        use crate::domains::conversations::Submission;
        use core_domain::domains::attachments::upload;
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let cipher = WorkspaceCipher::from_workspace_key(&[6; 32]).unwrap();
        let raw = "iVBORw0KGgo=";
        let fixture = || {
            upload(
                &json!({"name":"test.png","data":raw,"botId":"bot"}),
                &cipher,
            )
            .unwrap()
        };
        let picture = fixture();
        let file = picture.file.id.clone();
        tx.save_attachment(picture, "fixture", 0, None)
            .await
            .unwrap();
        let sent = tx
            .send_chat(
                Submission {
                    bot: "bot",
                    session: "fixture",
                    content: &format!("存入表情包 [test.png](/api/attachments/{file})"),
                    client: "sticker-input",
                    queued_model: None,
                    options: Default::default(),
                },
                &Local,
            )
            .await
            .unwrap();
        tx.bind_attachments(
            std::slice::from_ref(&file),
            "bot",
            "fixture",
            &sent.message_id,
        )
        .await
        .unwrap();
        let task = sent.task_id.unwrap();
        let args = json!({"attachmentId":file});
        let result = tx
            .feishu_chat_sticker(&task, "save", &args, raw)
            .await
            .unwrap();
        assert_eq!(result["name"], "test");
        assert_eq!(
            tx.feishu_chat_sticker(&task, "save", &args, raw)
                .await
                .unwrap(),
            result
        );
        assert!(tx.feishu_sticker_source("other", &file).await.is_err());
        let image = || ChatImage {
            key: "img".into(),
            quoted: false,
            upload: fixture(),
            object: None,
        };
        let result = tx
            .feishu_tool_image(&task, "fetch", "digest", image(), 0)
            .await
            .unwrap();
        assert_eq!(
            result,
            tx.feishu_tool_image(&task, "fetch", "digest", image(), 0)
                .await
                .unwrap()
        );
        assert!(
            tx.feishu_tool_image(&task, "fetch", "changed", image(), 0)
                .await
                .is_err()
        );
        assert!(
            tx.feishu_sticker_source(&task, value(&result["attachmentId"]))
                .await
                .is_err()
        );
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.chat_attachments WHERE message_id IS NOT NULL",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(count, 2);
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn custom_profile_bytes_and_stale_generation() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.bot_appearance(wid,bot_id,appearance_json) VALUES(app.current_wid(),'bot','{\"kind\":\"custom\",\"id\":\"avatar_fixture\"}')").await;
        let cipher = WorkspaceCipher::from_workspace_key(&[3; 32]).unwrap();
        let data = cipher.encrypt("iVBORw0KGgo=").unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        sqlx::query("INSERT INTO app.bot_custom_avatars(wid,id,workspace_id,owner_user_id,mime,size,ciphertext,created_at)
            VALUES(app.current_wid(),'avatar_fixture','personal','local-owner','image/png',8,$1,1)").bind(data).execute(tx.connection()).await.unwrap();
        tx.feishu_queue_profile("bot").await.unwrap();
        let (id, _, bot, revision) = tx.feishu_claim_profile().await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        let (mime, bytes) = read
            .feishu_custom_avatar(&bot, &cipher)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(bytes, b"\x89PNG\r\n\x1a\n");
        assert!(
            read.feishu_custom_avatar("other", &cipher)
                .await
                .unwrap()
                .is_none()
        );
        drop(read);
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.feishu_profile_finish(&id, revision, "publication")
            .await
            .unwrap();
        tx.feishu_queue_profile("bot").await.unwrap();
        let _ = tx.feishu_profile_finish(&id, revision, "error").await;
        let status = tx.feishu_app(&id).await.unwrap();
        assert_eq!(status["profile_status"], "pending");
        assert_eq!(status["profile_revision"], revision + 1);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn shared_rotation_requires_gateway_proof_and_rejects_stale_lookup() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let scope = Scope {
            app_id: "shared".into(),
            actor_open_id: "alice".into(),
            tenant_key: "tenant".into(),
            chat_id: "chat".into(),
            group: false,
            identity_version: 1,
            binding_version: 3,
        };
        sqlx::query("INSERT INTO app.feishu_destinations(wid,app_id,chat_id,actor_open_id,chat_type,binding) VALUES(app.current_wid(),'shared','chat','alice','p2p',$1)").bind(json!(scope)).execute(tx.connection()).await.unwrap();
        tx.enqueue_feishu(&Intent {
            app: "shared",
            chat: "chat",
            ..reply(0)
        })
        .await
        .unwrap();
        let a = tx.claim_feishu_part().await.unwrap().unwrap();
        tx.settle_feishu(&a, &transport::unknown()).await.unwrap();
        let p = tx.feishu_part(&a.part.id).await.unwrap();
        let r = Reconcile {
            id: p.id.clone(),
            action: "not_delivered".into(),
            evidence: "checked".into(),
            message_id: None,
            confirmed_not_delivered: true,
        };
        assert!(tx.reconcile_feishu(&p, &r, "owner").await.is_err());
        let replacement = Uuid::new_v4().to_string();
        tx.reconcile_feishu_decision(&p, &r, "owner", Some(replacement.clone()))
            .await
            .unwrap();
        tx.feishu_accept_lookup(
            &p,
            &Outcome {
                state: "sent".into(),
                message_id: Some("om_old".into()),
                evidence: None,
            },
        )
        .await
        .unwrap();
        let fresh = tx.claim_feishu_part().await.unwrap().unwrap();
        assert_eq!(request(&fresh.part).uuid, replacement);
        let visible = tx.feishu_deliveries().await.unwrap();
        assert_eq!(
            visible["parts"][0]["reconciliation"][0]["previous_uuid"],
            p.uuid
        );
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn expired_pending_is_immediately_reconcilable() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.enqueue_feishu(&reply(0)).await.unwrap();
        sqlx::query("UPDATE app.feishu_delivery_parts SET first_post_at=1,attempts=1,post_tracking_version=1").execute(tx.connection()).await.unwrap();
        tx.commit().await.unwrap();
        let list = store
            .read(&ctx)
            .await
            .unwrap()
            .feishu_deliveries()
            .await
            .unwrap();
        let id = value(&list["parts"][0]["id"]);
        assert_eq!(list["unresolvedIds"], json!([id]));
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.expire_feishu_part(id).await.unwrap();
        let part = tx.feishu_close_candidate(id).await.unwrap();
        let decision: Reconcile =
            serde_json::from_value(json!({"id":id,"action":"cancel","evidence":"owner closed"}))
                .unwrap();
        tx.reconcile_feishu(&part, &decision, "local-owner")
            .await
            .unwrap();
        assert!(tx.feishu_deliveries().await.unwrap()["unresolvedIds"] == json!([]));
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}
#[tokio::test]
async fn parked_private_inbound_probes_twice_and_excludes_strangers() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        sqlx::query("INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,created_at,state,payload,attempts)
            VALUES(app.current_wid(),'a','c','m','p2p','stranger',1,'pending','{}',9)").execute(tx.connection()).await.unwrap();
        for attempt in 9..=11 {
            let (msg, _) = tx.feishu_next_inbound().await.unwrap().unwrap();
            assert_eq!(msg.attempts, attempt);
            tx.feishu_inbound_failure(&msg, false).await.unwrap();
            tx.probe_feishu_inbound().await.unwrap();
            assert!(tx.feishu_next_inbound().await.unwrap().is_none());
            sqlx::query("UPDATE app.personal_feishu_messages SET next_at=0")
                .execute(tx.connection())
                .await
                .unwrap();
            tx.probe_feishu_inbound().await.unwrap();
        }
        assert!(tx.feishu_next_inbound().await.unwrap().is_none());
        tx.resume_feishu_inbound().await.unwrap();
        let (msg, _) = tx.feishu_next_inbound().await.unwrap().unwrap();
        tx.route_feishu(&msg, None, None, &Fixture, &Local)
            .await
            .unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM app.feishu_chat_history")
            .fetch_one(tx.connection())
            .await
            .unwrap();
        assert_eq!(count, 0);
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn deleted_inline_topic_jev_names_and_avatar_digest() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"UPDATE app.bots SET name='Assistant' WHERE id='bot';
 UPDATE app.personal_feishu_apps SET bot_name='AppName';
 INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'gone','bot','fixture','deleted');
 INSERT INTO app.feishu_destinations(wid,app_id,chat_id,chat_type,actor_open_id) VALUES(app.current_wid(),'a','g','group','alice');
 INSERT INTO app.feishu_group_settings(wid,app_id,chat_id,updated_at,trigger,conversation_id,avatar_url) VALUES(app.current_wid(),'a','g',1,'jev','gone','avatar');
 INSERT INTO app.feishu_topic_aliases(wid,app_id,chat_id,alias,conversation_id,root_id) VALUES(app.current_wid(),'a','g','root','gone','root')").await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let mut q = Query {
            id: "connector".into(),
            chat: "g".into(),
            ..Default::default()
        };
        assert!(tx.feishu_avatar_url(&q).await.unwrap().is_none());
        q.v = Some(hash("avatar")[..16].into());
        assert_eq!(
            tx.feishu_avatar_url(&q).await.unwrap().as_deref(),
            Some("avatar")
        );
        for (id, name) in [("first", "Assistant"), ("second", "AppName")] {
            let payload = json!({"message":{"message_type":"text","root_id":"root","content":json!({"text":format!("{name}, hello")}).to_string()}});
            sqlx::query("INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,created_at,payload) VALUES(app.current_wid(),'a','g',$1,'group','alice',1,$2)").bind(id).bind(payload.to_string()).execute(tx.connection()).await.unwrap();
            let (msg, _) = tx.feishu_next_inbound().await.unwrap().unwrap();
            let input = tx.feishu_judge_input(&msg).await.unwrap().unwrap();
            assert_eq!(input["currentMessage"]["addressed_explicitly"], true);
            tx.route_feishu(&msg, None, Some((&input, None)), &Fixture, &Local)
                .await
                .unwrap();
        }
        let topics:Vec<String>=sqlx::query_scalar("SELECT DISTINCT conversation_id FROM app.personal_feishu_messages WHERE state='routed'").fetch_all(tx.connection()).await.unwrap();
        assert_eq!(topics.len(), 1);
        assert_ne!(topics[0], "gone");
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn shared_report_identity_and_disabled_private_destination() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let vault = VaultKey::from_root(&[5; 32], None).unwrap();
        let scope = Scope {
            app_id: "shared".into(),
            tenant_key: "t".into(),
            actor_open_id: "alice".into(),
            chat_id: "chat".into(),
            group: false,
            binding_version: 1,
            identity_version: 1,
        };
        sqlx::query("INSERT INTO app.feishu_shared_apps VALUES(app.current_wid(),'shared-id','shared','feishu','shared-bot','robot',1)").execute(tx.connection()).await.unwrap();
        sqlx::query("INSERT INTO app.feishu_destinations(wid,app_id,chat_id,chat_type,actor_open_id,binding) VALUES(app.current_wid(),'shared','chat','p2p','alice',$1)").bind(json!(scope)).execute(tx.connection()).await.unwrap();
        for (app, chat) in [("a", "c"), ("shared", "chat")] {
            tx.feishu_subscribe(
                &json!({"appId":app,"chatId":chat,"instanceId":"shared-fixture","kinds":["daily"]}),
            )
            .await
            .unwrap();
        }
        sqlx::query("UPDATE app.personal_feishu_apps SET connection='disabled'")
            .execute(tx.connection())
            .await
            .unwrap();
        let r=serde_json::from_value(json!({"instanceId":"shared-fixture","reportId":"r","version":"v","kind":"daily","views":[{"audience":"private","verified":true,"content":"daily"}]})).unwrap();
        assert_eq!(
            tx.feishu_report(&r, &vault, &Fixture).await.unwrap()["queued"],
            1
        );
        let send = tx.claim_feishu_part().await.unwrap().unwrap();
        assert_eq!(send.part.app_id, "shared");
        tx.settle_feishu(
            &send,
            &Outcome {
                state: "sent".into(),
                message_id: Some("om_done".into()),
                evidence: None,
            },
        )
        .await
        .unwrap();
        let sender: String = sqlx::query_scalar(
            "SELECT sender_open_id FROM app.feishu_chat_history WHERE message_id='om_done'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(sender, "robot");
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}
#[tokio::test]
async fn job_reports_follow_origin_and_masked_delegated_approval_is_app_only() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'other','fixture','active');
 INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'bot','fixture'),(app.current_wid(),'other','fixture');
 INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES
    (app.current_wid(),'source-topic','bot','fixture','open'),
    (app.current_wid(),'child','other','fixture','open'),
    (app.current_wid(),'background','bot','fixture','open');
 INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at) VALUES
    (app.current_wid(),'origin','bot','fixture','source-topic','running',1,100),
    (app.current_wid(),'delegated','other','fixture','child','running',1,100),
    (app.current_wid(),'job-task','bot','fixture','background','running',1,100);
 INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key) VALUES
    (app.current_wid(),'origin','bot','owner','owner-task:origin'),
    (app.current_wid(),'job-task','bot','job','job:job-task');
 INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,origin_task_id,title,brief_json,source_key,created_at) VALUES(app.current_wid(),'job','bot','background','origin','label','{}','job-key',1);
 INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,created_at,task_id,state,conversation_id) VALUES(app.current_wid(),'a','c','m','p2p','alice',1,'origin','routed','source-topic');
 INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
 VALUES(app.current_wid(),'run','job-task','personal','fixture','background','bot','runtime',1,'worker','connection',1,'model','active',1);
 INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
 VALUES(app.current_wid(),'call','job-task','run','personal','fixture','background','bot','runtime','entry','provider','delegate','1','connector','other','{}','{}',repeat('a',64),'executing',1);
 INSERT INTO app.a2a_messages(wid,id,call_id,parent_task_id,sender_bot_id,receiver_bot_id,child_conversation_id,child_task_id,root_task_id,depth,status,payload,created_at)
 VALUES(app.current_wid(),'delegate','call','job-task','bot','other','child','delegated','job-task',1,'running','{}',1)").await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let vault = VaultKey::from_root(&[5; 32], None).unwrap();
        let values = core_domain::domains::vault::merge(
            &json!({"fields":[{"key":"sample","label":"sample","type":"text"}]}),
            &json!({"sample":"synthetic-label"}),
            None,
        )
        .unwrap();
        sqlx::query("INSERT INTO app.secrets VALUES(app.current_wid(),'vault:item',$1)")
            .bind(vault.seal("item", &values).unwrap())
            .execute(tx.connection())
            .await
            .unwrap();
        sqlx::query("INSERT INTO app.vault_items(wid,id,workspace_id,owner_user_id,scene,form_json,secret_ref,created_by,created_at,updated_at) VALUES(app.current_wid(),'item','personal','local-owner','test','{}','vault:item','fixture',1,1)").execute(tx.connection()).await.unwrap();
        assert!(
            tx.feishu_source("delegated", false)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            tx.feishu_origin("delegated").await.unwrap().unwrap()["task_id"],
            "origin"
        );
        assert_eq!(tx.scan_feishu_approvals(&Fixture, &vault).await.unwrap(), 1);
        let card: String = sqlx::query_scalar(
            "SELECT content FROM app.feishu_delivery_parts WHERE source_key='approval:approval'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert!(
            card.contains("应用内处理")
                && !card.contains("synthetic-label")
                && !card.contains("actions")
        );
        tx.publish_chat(crate::domains::conversations::Publication {
            bot: "bot",
            role: "assistant",
            kind: "message",
            content: "report",
            source: "job-report:fixture",
            task: Some("job-task"),
            conversation: Some("background"),
            sender: None,
        })
        .await
        .unwrap();
        tx.feishu_publish_batch(&vault).await.unwrap();
        let chat:String=sqlx::query_scalar("SELECT chat_id FROM app.feishu_delivery_parts WHERE source_key='reply:job-report:fixture'").fetch_one(tx.connection()).await.unwrap();
        assert_eq!(chat, "c");
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn deletion_revokes_immediately_and_drains_bounded_history() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let cipher = WorkspaceCipher::from_root(&[9; 32], None).unwrap();
        db.seed(&store,&ctx,&f,"UPDATE app.personal_feishu_apps SET app_id='cli_test';
            UPDATE app.feishu_destinations SET app_id='cli_test';
            INSERT INTO app.feishu_users SELECT app.current_wid(),'cli_test',i::text,'fixture',1 FROM generate_series(1,170) i;
            INSERT INTO app.feishu_users VALUES(app.current_wid(),'other','keep','fixture',1)").await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let intent = Intent {
            app: "cli_test",
            ..reply(0)
        };
        tx.enqueue_feishu(&intent).await.unwrap();
        let send = tx.claim_feishu_part().await.unwrap().unwrap();
        tx.settle_feishu(&send, &transport::unknown())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.feishu_manage(
            "delete",
            &json!({"id":"connector","version":1}),
            &cipher,
            None,
            &Fixture,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(tx.feishu_private_ids().await.unwrap().is_empty());
        assert_eq!(tx.feishu_destinations().await.unwrap(), json!([]));
        assert!(!tx.feishu_send_allowed(&send.part).await.unwrap());
        let save = json!({"appId":"cli_test","appSecret":"synthetic","botId":"bot"});
        assert!(
            tx.feishu_manage("save", &save, &cipher, None, &Fixture)
                .await
                .is_err()
        );
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM app.feishu_users")
            .fetch_one(tx.connection())
            .await
            .unwrap();
        assert_eq!(count, 171);
        tx.commit().await.unwrap();
        let mut remaining = count;
        for _ in 0..20 {
            let mut tx = store.write(&ctx, &f).await.unwrap();
            let more = tx.feishu_maintenance().await.unwrap();
            let n: i64 = sqlx::query_scalar("SELECT count(*) FROM app.feishu_users")
                .fetch_one(tx.connection())
                .await
                .unwrap();
            assert!((0..=64).contains(&(remaining - n)));
            remaining = n;
            tx.commit().await.unwrap();
            if !more {
                break;
            }
        }
        assert_eq!(remaining, 1);
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let closed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.feishu_closed_effects WHERE kind='delivery' AND operation_id=$1)").bind(&send.part.id).fetch_one(tx.connection()).await.unwrap();
        assert!(closed);
        tx.feishu_manage("save", &save, &cipher, None, &Fixture)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn send_registration_exhaustion_preserves_intent_then_replays_exactly_once() {
    use crate::postgres::registration::{Registration, sealed};
    // Force a transient failure *after* writing the result inside each attempt.
    struct Busy<'a>(SendResult<'a>);
    impl sealed::Sealed for Busy<'_> {}
    impl Registration for Busy<'_> {
        type Output = ();
        async fn record(&self, tx: &mut PgWrite) -> Result<()> {
            self.0.record(tx).await?;
            Err(CoreError::Busy)
        }
    }
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.enqueue_feishu(&reply(0)).await.unwrap();
        let a = tx.claim_feishu_part().await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let outcome = Outcome {
            state: "sent".into(),
            message_id: Some("om_reply".into()),
            evidence: None,
        };
        let busy = Busy(SendResult {
            attempt: &a,
            outcome: &outcome,
        });
        assert_eq!(
            store.register_result(&ctx, &f, &busy).await,
            Err(CoreError::UnknownEffect)
        );
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert_eq!(tx.feishu_part(&a.part.id).await.unwrap().state, "sending");
        assert!(tx.claim_feishu_part().await.unwrap().is_none());
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM app.feishu_chat_history")
            .fetch_one(tx.connection())
            .await
            .unwrap();
        assert_eq!(rows, 0);
        sqlx::query("UPDATE app.feishu_delivery_parts SET started_at=1 WHERE id=$1")
            .bind(&a.part.id)
            .execute(tx.connection())
            .await
            .unwrap();
        tx.recover_feishu_parts().await.unwrap();
        assert_eq!(tx.feishu_part(&a.part.id).await.unwrap().state, "unknown");
        tx.commit().await.unwrap();
        store.register_result(&ctx, &f, &busy.0).await.unwrap();
        let cursor = store.read(&ctx).await.unwrap().cursor().await.unwrap();
        store.register_result(&ctx, &f, &busy.0).await.unwrap();
        let other = Outcome {
            message_id: Some("om_different".into()),
            ..outcome.clone()
        };
        assert_eq!(
            store
                .register_result(
                    &ctx,
                    &f,
                    &SendResult {
                        attempt: &a,
                        outcome: &other
                    }
                )
                .await,
            Err(CoreError::Conflict)
        );
        assert!(store.read(&ctx).await.unwrap().cursor().await.unwrap() == cursor);
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM app.feishu_chat_history")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(rows, 1);
    })
    .await
}

#[tokio::test]
async fn confirmed_rotation_and_lookup_replay_one_audit_per_decision() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let scope = Scope {
            app_id: "shared".into(),
            actor_open_id: "alice".into(),
            tenant_key: "t".into(),
            chat_id: "direct".into(),
            group: false,
            identity_version: 1,
            binding_version: 3,
        };
        sqlx::query("INSERT INTO app.feishu_destinations(wid,app_id,chat_id,actor_open_id,chat_type,binding) VALUES(app.current_wid(),'shared','direct','alice','p2p',$1)").bind(json!(scope)).execute(tx.connection()).await.unwrap();
        tx.enqueue_feishu(&Intent {
            app: "shared",
            chat: "direct",
            ..reply(0)
        })
        .await
        .unwrap();
        let a = tx.claim_feishu_part().await.unwrap().unwrap();
        tx.settle_feishu(&a, &transport::unknown()).await.unwrap();
        let p = tx.feishu_part(&a.part.id).await.unwrap();
        tx.commit().await.unwrap();
        let decision = Reconcile {
            id: p.id.clone(),
            action: "not_delivered".into(),
            confirmed_not_delivered: true,
            evidence: "owner verified".into(),
            message_id: None,
        };
        let uuid = id();
        let rotate = Confirmation::Decision {
            part: &p,
            actor: "local-owner",
            decision: &decision,
            replacement: Some(&uuid),
        };
        let first = store.register_result(&ctx, &f, &rotate).await.unwrap();
        assert_eq!(
            store.register_result(&ctx, &f, &rotate).await.unwrap(),
            first
        );
        assert_eq!(first["state"], "pending");
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let next = tx.claim_feishu_part().await.unwrap().unwrap();
        assert_eq!(next.part.uuid, uuid);
        tx.settle_feishu(&next, &transport::unknown())
            .await
            .unwrap();
        let current = tx.feishu_part(&a.part.id).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            store.register_result(&ctx, &f, &rotate).await,
            Err(CoreError::StaleFence)
        );
        let o = Outcome {
            state: "sent".into(),
            message_id: Some("om_delivered".into()),
            evidence: None,
        };
        let lookup = Confirmation::Lookup(&current, &o);
        let result = store.register_result(&ctx, &f, &lookup).await.unwrap();
        assert_eq!(result["state"], "sent");
        assert_eq!(
            store.register_result(&ctx, &f, &lookup).await.unwrap(),
            result
        );
        let other = Outcome {
            message_id: Some("om_forged".into()),
            ..o
        };
        assert_eq!(
            store
                .register_result(&ctx, &f, &Confirmation::Lookup(&current, &other))
                .await,
            Err(CoreError::Conflict)
        );
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM app.feishu_delivery_reconciliations")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(n, 2);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn connector_registration_fences_each_poll_and_applies_one_grant() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let cipher = WorkspaceCipher::from_root(&[9; 32], None).unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.feishu_manage(
            "register/start",
            &json!({"botId":"bot"}),
            &cipher,
            None,
            &Fixture,
        )
        .await
        .unwrap();
        let first = tx.claim_feishu_flow(&cipher).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let wait = FlowResult {
            flow: &first,
            step: Ok(Step::Wait {
                payload: json!({"code":"fixture"}),
                url: None,
                until: now() + 60000,
                delay: 0,
            }),
            token: None,
            cipher: &cipher,
            shared: None,
            hooks: &Fixture,
        };
        store.register_result(&ctx, &f, &wait).await.unwrap();
        store.register_result(&ctx, &f, &wait).await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let second = tx.claim_feishu_flow(&cipher).await.unwrap().unwrap();
        assert_eq!(first.generation, second.generation);
        assert_ne!(first.attempt, second.attempt);
        tx.commit().await.unwrap();
        assert_eq!(
            store.register_result(&ctx, &f, &wait).await,
            Err(CoreError::StaleFence)
        );
        let mut tx = store.write(&ctx, &f).await.unwrap();
        sqlx::query("UPDATE app.feishu_flows SET next_at=0 WHERE kind='register'")
            .execute(tx.connection())
            .await
            .unwrap();
        assert!(tx.claim_feishu_flow(&cipher).await.unwrap().is_none());
        tx.commit().await.unwrap();
        let create = FlowResult {
            flow: &second,
            step: Ok(Step::Registered {
                app: "cli_fixture".into(),
                secret: "sample".into(),
                brand: "feishu".into(),
                owner: Some("alice".into()),
            }),
            token: None,
            cipher: &cipher,
            shared: None,
            hooks: &Fixture,
        };
        store.register_result(&ctx, &f, &create).await.unwrap();
        let cursor = store.read(&ctx).await.unwrap().cursor().await.unwrap();
        store.register_result(&ctx, &f, &create).await.unwrap();
        assert!(store.read(&ctx).await.unwrap().cursor().await.unwrap() == cursor);
        assert_eq!(
            store
                .register_result(
                    &ctx,
                    &f,
                    &FlowResult {
                        step: Err(CoreError::UnknownEffect),
                        ..create
                    }
                )
                .await,
            Err(CoreError::Conflict)
        );
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.feishu_manage(
            "user-auth/start",
            &json!({"id":"connector"}),
            &cipher,
            None,
            &Fixture,
        )
        .await
        .unwrap();
        let auth = tx.claim_feishu_flow(&cipher).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let grant =
            json!({"accessToken":"old","expiresAt":now(),"refreshToken":"saved","scope":[]});
        let authorized = FlowResult {
            flow: &auth,
            step: Ok(Step::Authorized {
                actor: "alice".into(),
                grant,
            }),
            token: None,
            cipher: &cipher,
            shared: None,
            hooks: &Fixture,
        };
        store.register_result(&ctx, &f, &authorized).await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let Access::Refresh { attempt, .. } = tx
            .feishu_user_access("a", "owner", false, &cipher)
            .await
            .unwrap()
        else {
            panic!()
        };
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        sqlx::query("UPDATE app.personal_feishu_apps SET refresh_at=1 WHERE app_id='a'")
            .execute(tx.connection())
            .await
            .unwrap();
        tx.feishu_maintenance().await.unwrap();
        tx.commit().await.unwrap();
        let fresh = json!({"accessToken":"new","refreshToken":"changed","expiresAt":now()+700000,"scope":[]});
        let result = RefreshResult {
            app: "a",
            attempt,
            cipher: &cipher,
            grant: Ok(&fresh),
        };
        store.register_result(&ctx, &f, &result).await.unwrap();
        let cursor = store.read(&ctx).await.unwrap().cursor().await.unwrap();
        store.register_result(&ctx, &f, &authorized).await.unwrap();
        store.register_result(&ctx, &f, &result).await.unwrap();
        assert_eq!(
            store
                .register_result(
                    &ctx,
                    &f,
                    &RefreshResult {
                        grant: Err(CoreError::Unauthorized),
                        ..result
                    }
                )
                .await,
            Err(CoreError::Conflict)
        );
        let mut read = store.read(&ctx).await.unwrap();
        assert!(read.cursor().await.unwrap() == cursor);
        assert!(
            read.feishu_cached_access("a", "owner", false, &cipher)
                .await
                .unwrap()
                .as_deref()
                == Some("new")
        );
    }
    isolated(scenario).await
}

#[tokio::test]
async fn private_socket_and_profile_results_are_generation_bound() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let attempt = Uuid::new_v4();
        tx.claim_private_socket("a", attempt, false).await.unwrap();
        tx.feishu_queue_profile("bot").await.unwrap();
        let (connector, _, _, revision) = tx.feishu_claim_profile().await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        sqlx::query("UPDATE app.personal_feishu_apps SET profile_started_at=1 WHERE app_id='a'")
            .execute(tx.connection())
            .await
            .unwrap();
        tx.feishu_recover_profile().await.unwrap();
        assert_eq!(
            tx.feishu_app("connector").await.unwrap()["profile_status"],
            "unknown"
        );
        tx.commit().await.unwrap();
        let profile = ProfileResult {
            connector: &connector,
            revision,
            response: Ok(0),
        };
        let info = json!({"open_id":"robot"});
        let socket = PrivateSocketResult {
            app: "a",
            attempt,
            status: "connected",
            bot: Some(&info),
        };
        store.register_result(&ctx, &f, &profile).await.unwrap();
        store.register_result(&ctx, &f, &socket).await.unwrap();
        let cursor = store.read(&ctx).await.unwrap().cursor().await.unwrap();
        store.register_result(&ctx, &f, &profile).await.unwrap();
        store.register_result(&ctx, &f, &socket).await.unwrap();
        assert!(store.read(&ctx).await.unwrap().cursor().await.unwrap() == cursor);
        assert_eq!(
            store
                .register_result(
                    &ctx,
                    &f,
                    &ProfileResult {
                        response: Ok(210021),
                        ..profile
                    }
                )
                .await,
            Err(CoreError::Conflict)
        );
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.claim_private_socket("a", Uuid::new_v4(), false)
            .await
            .unwrap();
        tx.feishu_queue_profile("bot").await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            store.register_result(&ctx, &f, &profile).await,
            Err(CoreError::StaleFence)
        );
        assert_eq!(
            store.register_result(&ctx, &f, &socket).await,
            Err(CoreError::StaleFence)
        );
    })
    .await
}

#[tokio::test]
async fn private_dial_requires_a_live_lease_for_managed_apps_even_after_restart() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let claim = |leased| {
            let store = &store;
            let ctx = &ctx;
            let f = &f;
            async move {
                let mut tx = store.write(ctx, f).await.unwrap();
                tx.claim_private_socket("a", Uuid::new_v4(), leased).await
            }
        };
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.finance_receipts(wid,operation,attempt,claim_epoch,state,created_at)
            VALUES(app.current_wid(),'channel:another:1:core',gen_random_uuid(),1,'unknown',1)",
        )
        .await;
        claim(false).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.finance_receipts(wid,operation,attempt,claim_epoch,state,created_at)
            VALUES(app.current_wid(),'channel:a:2:core',gen_random_uuid(),1,'sending',2)",
        )
        .await;
        for state in ["sending", "unknown"] {
            db.seed(&store,&ctx,&f,&format!("UPDATE app.finance_receipts SET state='{state}' WHERE effect_object='channel:a'")).await;
            for lease in [false, true] {
                assert_eq!(claim(lease).await, Err(CoreError::UnknownEffect));
            }
        }
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.finance_receipts SET state='sent' WHERE effect_object='channel:a'",
        )
        .await;
        assert_eq!(claim(false).await, Err(CoreError::Forbidden));
        claim(true).await.unwrap();
        db.seed(&store,&ctx,&f,"DELETE FROM app.finance_receipts WHERE effect_object='channel:a';
            INSERT INTO app.finance_closed VALUES(app.current_wid(),gen_random_uuid(),'channel:a:3:stock','unknown','cancelled',3)").await;
        assert_eq!(claim(false).await, Err(CoreError::Forbidden));
    }
    isolated(scenario).await
}

#[tokio::test]
async fn deleted_feishu_topic_purges_chat_history_and_preserves_unrouted_and_other_chat_entries() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id,next_seq) VALUES(app.current_wid(),'bot','fixture','personal',1) ON CONFLICT DO NOTHING;
             INSERT INTO app.feishu_destinations(wid,app_id,chat_id,chat_type,actor_open_id) VALUES(app.current_wid(),'a','g','group','alice');
             INSERT INTO app.personal_connectors(wid,id,name,url,transport,kind,created_at) VALUES(app.current_wid(),'connector-2','test2','','http','feishu',1);
             INSERT INTO app.personal_feishu_apps(wid,connector_id,app_id,brand,owner_open_id,app_secret,bot_id,created_at) VALUES(app.current_wid(),'connector-2','a2','feishu','alice','secret2','bot',1);
             INSERT INTO app.feishu_destinations(wid,app_id,chat_id,chat_type,actor_open_id) VALUES(app.current_wid(),'a2','c','p2p','alice');",
        )
        .await;

        let dm_payload = json!({
            "sender": {"tenant_key": "t", "sender_type": "user", "sender_id": {"open_id": "alice"}},
            "message": {"chat_type": "p2p", "chat_id": "c", "message_id": "om_secret", "message_type": "text", "content": json!({"text": "秘密口令-ALPHA-999"}).to_string()}
        });
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        sqlx::query(
            "INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,created_at,payload)
             VALUES(app.current_wid(),'a','c','om_secret','p2p','alice',1,$1)",
        )
        .bind(dm_payload.to_string())
        .execute(tx.connection())
        .await
        .unwrap();
        let (msg, _) = tx.feishu_next_inbound().await.unwrap().unwrap();
        tx.route_feishu(&msg, None, None, &Fixture, &Local)
            .await
            .unwrap();
        let conv_dm: String = sqlx::query_scalar(
            "SELECT conversation_id FROM app.personal_feishu_messages WHERE app_id='a' AND chat_id='c' AND message_id='om_secret'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();

        // Outbound bot reply in the same DM topic lands in feishu_chat_history.
        tx.enqueue_feishu(&Intent {
            source: "reply:dm-ans-1",
            app: "a",
            chat: "c",
            conversation: &conv_dm,
            content: json!({"text": "秘密回复-BETA-888"}).to_string(),
            ..reply(0)
        })
        .await
        .unwrap();
        let part = tx.claim_feishu_part().await.unwrap().unwrap();
        tx.settle_feishu(
            &part,
            &Outcome {
                state: "sent".into(),
                message_id: Some("om_bot_dm".into()),
                evidence: None,
            },
        )
        .await
        .unwrap();

        // Keep one in-flight outbound part for the same topic to verify late settlement after delete.
        tx.enqueue_feishu(&Intent {
            source: "reply:dm-ans-late",
            app: "a",
            chat: "c",
            conversation: &conv_dm,
            content: json!({"text": "晚到的已删话题回复"}).to_string(),
            ..reply(0)
        })
        .await
        .unwrap();
        let late_part = tx.claim_feishu_part().await.unwrap().unwrap();

        // Unrelated history: same message_id in another app, plus an unrouted group chat message.
        sqlx::query(
            "INSERT INTO app.feishu_chat_history(wid,app_id,chat_id,message_id,sender_open_id,sender_name,text_content,created_at) VALUES
             (app.current_wid(),'a2','c','om_secret','alice','Alice','其他应用同名消息',2),
             (app.current_wid(),'a','g','om_unrouted','bob','Bob','普通未路由群聊',3)",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,created_at,state)
             VALUES(app.current_wid(),'a','g','om_unrouted','group','bob',3,'ignored')",
        )
        .execute(tx.connection())
        .await
        .unwrap();

        let before = tx
            .feishu_visible_prompt_history("a", "c", "om_new", 10)
            .await
            .unwrap();
        assert_eq!(before.len(), 2);

        // Delete the DM topic: cached inbound & outbound history entries must be purged synchronously.
        tx.delete_topic("bot", &conv_dm, &Local).await.unwrap();
        let after_dm = tx
            .feishu_visible_prompt_history("a", "c", "om_new", 10)
            .await
            .unwrap();
        assert!(after_dm.is_empty());

        let dm_rows: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.feishu_chat_history WHERE app_id='a' AND chat_id='c'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(dm_rows, 0);

        // Same message_id in another app and unrouted group chat history remain intact.
        let other_app = tx
            .feishu_visible_prompt_history("a2", "c", "om_new", 10)
            .await
            .unwrap();
        assert_eq!(other_app.len(), 1);
        assert_eq!(other_app[0].5, "其他应用同名消息");

        let unrouted = tx
            .feishu_visible_prompt_history("a", "g", "om_new", 10)
            .await
            .unwrap();
        assert_eq!(unrouted.len(), 1);
        assert_eq!(unrouted[0].5, "普通未路由群聊");

        // Late outbound settlement for the deleted topic must not repopulate feishu_chat_history.
        tx.settle_feishu(
            &late_part,
            &Outcome {
                state: "sent".into(),
                message_id: Some("om_bot_late".into()),
                evidence: None,
            },
        )
        .await
        .unwrap();
        let after_late: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.feishu_chat_history WHERE app_id='a' AND chat_id='c'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(after_late, 0);
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn feishu_history_read_filter_hides_deleted_revoked_and_forgotten_entries_in_prompt_and_judge()
 {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id,next_seq) VALUES(app.current_wid(),'bot','fixture','personal',10) ON CONFLICT DO NOTHING;
             INSERT INTO app.feishu_destinations(wid,app_id,chat_id,chat_type,actor_open_id) VALUES(app.current_wid(),'a','g','group','alice');
             INSERT INTO app.feishu_group_settings(wid,app_id,chat_id,name,trigger,in_group,jev_config_json,version,updated_at) VALUES(app.current_wid(),'a','g','研发群','jev',1,'{\"jevContextCount\":10}',1,1);
             INSERT INTO app.conversations(wid,id,workspace_id,owner_user_id,bot_id,title,status,created_at) VALUES
                 (app.current_wid(),'conv-open','personal','fixture','bot','Open','open',1),
                 (app.current_wid(),'conv-del','personal','fixture','bot','[已遗忘]','deleted',1);
             INSERT INTO app.tasks(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,status,created_at,deadline_at) VALUES
                 (app.current_wid(),'t-open','personal','fixture','bot','conv-open','succeeded',1,100),
                 (app.current_wid(),'t-for','personal','fixture','bot','conv-open','succeeded',2,100),
                 (app.current_wid(),'t-tool-for','personal','fixture','bot','conv-open','succeeded',3,100);
             INSERT INTO app.memory_forgotten_tasks(wid,task_id) VALUES
                 (app.current_wid(),'t-for'),
                 (app.current_wid(),'t-tool-for');
             INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,task_id,conversation_id,created_ms,deleted_ms) VALUES
                 (app.current_wid(),'m-open','bot','fixture',1,'user','message','agent-input:bot:client-open','正常已路由消息','t-open','conv-open',10,NULL),
                 (app.current_wid(),'m-revoked','bot','fixture',2,'assistant','message','ans-revoked','已撤回回复','t-open','conv-open',11,50);
             INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,task_id,conversation_id,client_id,created_at,state) VALUES
                 (app.current_wid(),'a','g','om_unrouted','group','bob',NULL,NULL,NULL,1,'ignored'),
                 (app.current_wid(),'a','g','om_open','group','alice','t-open','conv-open','client-open',2,'routed'),
                 (app.current_wid(),'a','g','om_del','group','alice',NULL,'conv-del',NULL,3,'routed'),
                 (app.current_wid(),'a','g','om_for','group','alice','t-for','conv-open',NULL,4,'routed');
             INSERT INTO app.feishu_delivery_parts(wid,id,source_key,app_id,chat_id,conversation_id,content,part,message_id,uuid,state,created_at) VALUES
                 (app.current_wid(),'p-revoked','reply:ans-revoked','a','g','conv-open','{\"text\":\"已撤回回复\"}',0,'om_revoked_reply','u1','sent',5),
                 (app.current_wid(),'p-tool','tool:call-for','a','g','conv-open','{\"text\":\"遗忘工具消息\"}',0,'om_tool_for','u2','sent',6);
             INSERT INTO app.feishu_task_actions(wid,id,task_id,app_id,chat_id,action,message_id,created_at) VALUES
                 (app.current_wid(),'call-for','t-tool-for','a','g','send','om_tool_for',6);
             INSERT INTO app.feishu_chat_history(wid,app_id,chat_id,message_id,sender_open_id,sender_name,is_bot,text_content,created_at) VALUES
                 (app.current_wid(),'a','g','om_unrouted','bob','Bob',0,'未路由群聊正文',1),
                 (app.current_wid(),'a','g','om_open','alice','Alice',0,'正常已路由消息',2),
                 (app.current_wid(),'a','g','om_del','alice','Alice',0,'已删话题残留正文',3),
                 (app.current_wid(),'a','g','om_for','alice','Alice',0,'已遗忘任务正文',4),
                 (app.current_wid(),'a','g','om_revoked_reply','bot','助手',1,'已撤回回复',5),
                 (app.current_wid(),'a','g','om_tool_for','bot','助手',1,'遗忘工具消息',6);",
        )
        .await;

        let mut tx = store.write(&ctx, &f).await.unwrap();
        let prompt_ids: Vec<String> = tx
            .feishu_visible_prompt_history("a", "g", "om_curr", 10)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.0)
            .collect();
        assert_eq!(prompt_ids, vec!["om_open", "om_unrouted"]);

        let incoming = Inbound {
            app_id: "a".into(),
            chat_id: "g".into(),
            chat_type: "group".into(),
            sender_open_id: "bob".into(),
            message_id: "om_curr".into(),
            payload: json!({"message": {"message_type": "text", "content": json!({"text": "新消息"}).to_string()}}).to_string(),
            binding: None,
            attempts: 0,
        };
        let judge = tx.feishu_judge_input(&incoming).await.unwrap().unwrap();
        let judge_texts: Vec<&str> = judge["recentMessages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["text"].as_str())
            .collect();
        assert_eq!(judge_texts, vec!["未路由群聊正文", "正常已路由消息"]);

        // Revoking the single open message purges its history cache entry while keeping unrouted chat.
        tx.revoke_chat("bot", &["m-open".into()], true, &Local)
            .await
            .unwrap();
        let remaining: Vec<String> = tx
            .feishu_visible_prompt_history("a", "g", "om_curr", 10)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.0)
            .collect();
        assert_eq!(remaining, vec!["om_unrouted"]);
        let open_cached: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.feishu_chat_history WHERE app_id='a' AND chat_id='g' AND message_id='om_open'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(open_cached, 0);
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}
