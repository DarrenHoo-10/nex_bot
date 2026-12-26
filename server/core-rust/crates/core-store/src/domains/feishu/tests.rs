use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};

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
 INSERT INTO app.personal_feishu_apps(wid,connector_id,app_id,brand,owner_open_id,app_secret,bot_id,created_at) VALUES(app.current_wid(),'connector','a','feishu','alice','secret','bot',1);
 INSERT INTO app.feishu_destinations(wid,app_id,chat_id,chat_type,actor_open_id) VALUES(app.current_wid(),'a','c','p2p','alice')";
#[tokio::test]
async fn lost_response_never_changes_uuid() {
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
        assert_eq!(
            (retry.part.uuid.as_str(), retry.part.part),
            (a.part.uuid.as_str(), 0)
        );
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
use crate::postgres::PgRead;
use core_domain::domains::conversations::{BotModel, Change, Pending};
use core_domain::domains::identity::envelope;
use core_wire::domains::conversations::{Selection, Sent};
use core_wire::internal::{RouteTarget, Target};
struct Fixture;
impl Hooks<PgWrite, PgRead> for Fixture {
    fn check_connector<'a>(&'a self, _: &'a mut PgRead, _: &'a str, _: i64) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn connector<'a>(&'a self, _: &'a mut PgWrite, _: Connector<'a>) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn session<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, String> {
        Box::pin(async { Ok("fixture".into()) })
    }
    fn pending<'a>(&'a self, _: &'a mut PgWrite, _: usize) -> Pending<'a, Vec<Approval>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn decide<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a Value) -> Pending<'a, Value> {
        Box::pin(async { Ok(json!({"ok":true})) })
    }
    fn report_topic<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a Report,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Pending<'a, String> {
        Box::pin(async { Ok("conv".into()) })
    }
}
struct Local;
#[allow(unused_variables)]
impl core_domain::domains::conversations::Hooks<PgRead, PgWrite> for Local {
    fn selection<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, Value> {
        Box::pin(async move { Ok(json!({"model":"loopback","botDefault":true})) })
    }
    fn model<'a>(&'a self, tx: &'a mut PgRead, bot: &'a str) -> Pending<'a, Option<BotModel>> {
        Box::pin(async move { Ok(None) })
    }
    fn sync<'a>(&'a self, tx: &'a mut PgRead) -> Pending<'a, Value> {
        Box::pin(async move { Ok(json!({"cursor":tx.cursor().await?.0})) })
    }
    fn references<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        ids: &'a [String],
    ) -> Pending<'a, String> {
        Box::pin(async move { Ok(String::new()) })
    }
    fn change<'a>(&'a self, tx: &'a mut PgWrite, change: Change<'a>) -> Pending<'a, ()> {
        Box::pin(async move { Ok(()) })
    }
    fn destinations<'a>(&'a self, tx: &'a mut PgRead) -> Pending<'a, Vec<Value>> {
        Box::pin(async move { Ok(vec![]) })
    }
    fn episode<'a>(
        &'a self,
        tx: &'a mut PgRead,
        bot: &'a str,
        id: &'a str,
    ) -> Pending<'a, Option<Value>> {
        Box::pin(async move { Ok(None) })
    }
    fn mark_topic<'a>(&'a self, tx: &'a mut PgWrite, conversation: &'a str) -> Pending<'a, bool> {
        Box::pin(async move { Ok(true) })
    }
    fn remove_topic<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        conversation: &'a str,
    ) -> Pending<'a, Value> {
        Box::pin(async move { Ok(json!({"deleted":true})) })
    }
    fn remove_image<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        message: &'a str,
        attachment: &'a str,
    ) -> Pending<'a, Value> {
        Box::pin(async move { Err(CoreError::MissingService) })
    }
    fn group_execution<'a>(&'a self, tx: &'a mut PgRead, conv: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn external<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn external_input<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        content: &'a str,
        client: &'a str,
    ) -> Pending<'a, Sent> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn groups<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        action: &'a str,
        selection: &'a Selection,
    ) -> Pending<'a, Value> {
        Box::pin(async move { Err(CoreError::MissingService) })
    }
    fn copy_files<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        source: &'a str,
        target: &'a str,
        content: &'a str,
    ) -> Pending<'a, String> {
        Box::pin(async move { Ok(content.into()) })
    }
}

#[tokio::test]
async fn signed_receiver_ack_retry_and_topic_cursor() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
 INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'bot','fixture','active')").await;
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
        tx.feishu_published();
        tx.commit().await.unwrap();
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
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn interrupted_refresh_is_not_replayed() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let cipher = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let grant = json!({"accessToken":"old","refreshToken":"refresh","expiresAt":now()+2000,"refreshExpiresAt":now()+86400000,"scope":["doc"]});
        let encoded = cipher.encrypt_json(&grant).unwrap();
        sqlx::query("UPDATE app.personal_feishu_apps SET user_token=$2 WHERE wid=$1")
            .bind(db.wid)
            .bind(&encoded)
            .execute(tx.connection())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(
            tx.feishu_user_access("a", "owner", true, &cipher)
                .await
                .is_err()
        );
        let Access::Refresh { attempt, .. } = tx
            .feishu_user_access("a", "owner", false, &cipher)
            .await
            .unwrap()
        else {
            panic!()
        };
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(matches!(
            tx.feishu_user_access("a", "owner", false, &cipher).await,
            Err(CoreError::Busy)
        ));
        tx.feishu_refresh_result("a", attempt, &cipher, Err(CoreError::StaleFence))
            .await
            .unwrap();
        let Access::Refresh { attempt, .. } = tx
            .feishu_user_access("a", "owner", false, &cipher)
            .await
            .unwrap()
        else {
            panic!()
        };
        tx.feishu_refresh_result("a", attempt, &cipher, Err(CoreError::UnknownEffect))
            .await
            .unwrap();
        assert!(
            tx.feishu_user_access("a", "owner", false, &cipher)
                .await
                .is_err()
        );
        assert!(
            tx.feishu_refresh_result("a", attempt, &cipher, Ok(&grant))
                .await
                .is_err()
        );
        tx.feishu_manage(
            "user-auth/start",
            &json!({"id":"connector"}),
            &cipher,
            None,
            &Fixture,
        )
        .await
        .unwrap();
        let flow = tx.claim_feishu_flow(&cipher).await.unwrap().unwrap();
        tx.settle_feishu_flow(
            &flow,
            Ok(Step::Authorized {
                actor: "alice".into(),
                grant: json!({"accessToken":"new","expiresAt":now()+600000,"scope":[]}),
            }),
            None,
            &cipher,
            None,
            &Fixture,
        )
        .await
        .unwrap();
        assert!(matches!(
            tx.feishu_user_access("a", "owner", false, &cipher).await,
            Ok(Access::Ready(_))
        ));
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.feishu_closed_effects WHERE kind='refresh'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(count, 1);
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
