use super::*;
mod chat;
use crate::{
    Store, WriteTx,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};
#[tokio::test]
async fn global_registration() {
    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let other: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert!(
            !store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_inventory_ready(db.cut, 1)
                .await
                .unwrap()
        );
        let manifest = Inventory {
            cut_id: db.cut,
            cut_epoch: 1,
            accounts: [(db.wid, vec![]), (other, vec![])].into(),
        };
        store
            .write(&ctx, &fence)
            .await
            .unwrap()
            .install_wecom_inventory(&[db.wid, other].into(), &manifest)
            .await
            .unwrap();
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_inventory_ready(db.cut, 1)
                .await
                .unwrap()
        );
        let register = |target, action| {
            let store = &store;
            let ctx = &ctx;
            let fence = &fence;
            async move {
                let mut tx = store.write(ctx, fence).await?;
                tx.wecom_registry(target, action, "w", "c").await?;
                tx.commit().await?;
                Ok::<_, CoreError>(())
            }
        };
        let (a, b) = tokio::join!(register(db.wid, "claim"), register(other, "claim"));
        assert_ne!(a.is_ok(), b.is_ok());
        let (winner, loser) = if a.is_ok() {
            (db.wid, other)
        } else {
            (other, db.wid)
        };
        register(winner, "verify").await.unwrap();
        register(winner, "cancel").await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        read.wecom_check_registry(&fence, winner, "held", "w", "c")
            .await
            .unwrap();
        assert!(
            read.wecom_check_registry(&fence, loser, "available", "w", "c")
                .await
                .is_err()
        );
        drop(read);
        register(loser, "release").await.unwrap();
        assert!(register(loser, "claim").await.is_err());
        register(winner, "release").await.unwrap();
        register(loser, "claim").await.unwrap();
        register(loser, "cancel").await.unwrap();
        register(winner, "claim").await.unwrap();
    })
    .await
}
#[tokio::test]
async fn generation_dedupe_recovery() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = chat::context(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let seed="INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
        INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
        INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name) VALUES(app.current_wid(),'a','personal','local-owner','active','first'),(app.current_wid(),'b','personal','local-owner','active','second');
        INSERT INTO app.personal_connectors(wid,id,workspace_id,owner_user_id,kind,name,enabled,version,url,transport,created_at) VALUES(app.current_wid(),'c','personal','local-owner','wecom','test',1,1,'wss://example.test','http',1);
        INSERT INTO app.personal_wecom_apps(wid,connector_id,wecom_bot_id,bot_secret,bot_id,connection,created_at,owner_userid) VALUES(app.current_wid(),'c','w','fixture','a','connected',1,'u');";
        db.seed(&store, &ctx, &fence, seed).await;
        let key = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
        let row = store
            .read(&ctx)
            .await
            .unwrap()
            .wecom_app("c")
            .await
            .unwrap();
        assert_eq!(row["bot_name"], "first");
        let r = Receiver::from_row(&row).unwrap();
        assert!(db.other.read(&ctx).await.is_err());
        let mut msg=Incoming::parse(&json!({"body":{"aibotid":"w","from":{"userid":"wrong"},"chattype":"single","msgid":"m","msgtype":"text","text":{"content":"hello"}}}),"w","").unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(tx.wecom_receive(&r, &msg, &key).await.is_err());
        msg.sender = "u".into();
        msg.chat = "u".into();
        let Intake::Claim(token) = tx.wecom_receive(&r, &msg, &key).await.unwrap() else {
            panic!("expected lease")
        };
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let published = tx
            .wecom_accept(&r, &msg, &token, &msg.content, "fixture", &chat::Chat)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(matches!(
            tx.wecom_receive(&r, &msg, &key).await.unwrap(),
            Intake::Ignore
        ));
        let mut messages = sqlx::query_as::<_, (String, String)>(
            "SELECT id,task_id FROM app.message WHERE bot_id='a' AND content='hello'",
        )
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(messages.len(), 1);
        let (message, task) = messages.pop().unwrap();
        assert_eq!(message, published);
        assert_eq!(tx.wecom_authorization(&task).await.unwrap(), Some(true));
        let send = || Outgoing {
            key: "answer:m",
            answer: Some("m"),
            chat: "u",
            card: false,
        };
        let Reservation::New(first) = tx.wecom_reserve(&r, send()).await.unwrap() else {
            panic!()
        };
        tx.wecom_receipt("answer:m", first, Outcome::NotSent)
            .await
            .unwrap();
        let Reservation::New(attempt) = tx.wecom_reserve(&r, send()).await.unwrap() else {
            panic!("reserve")
        };
        assert_ne!(attempt, first);
        assert!(
            tx.wecom_receipt("answer:m", first, Outcome::Sent(None))
                .await
                .is_err()
        );
        tx.commit().await.unwrap();
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1")
            .bind(db.wid).execute(&db.admin).await.unwrap();
        let store = db.fresh_store().await;
        let next = ctx.claim(&store, &call()).await.unwrap();
        assert!(next.epoch() > fence.epoch());
        assert!(store.write(&ctx, &fence).await.is_err());
        let fence = next;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.wecom_maintain(true).await.unwrap();
        assert!(matches!(
            tx.wecom_reserve(&r, send()).await.unwrap(),
            Reservation::Blocked
        ));
        assert!(
            tx.wecom_receipt("answer:m", attempt, Outcome::Sent(None))
                .await
                .is_err()
        );
        tx.commit().await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT state FROM app.personal_wecom_outbound")
                .fetch_one(&db.admin)
                .await
                .unwrap(),
            "unknown"
        );
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let other = || Outgoing {
            key: "answer:other",
            answer: Some("other"),
            chat: "u",
            card: false,
        };
        let Reservation::New(second) = tx.wecom_reserve(&r, other()).await.unwrap() else {
            panic!()
        };
        tx.wecom_receipt("answer:other", second, Outcome::Unknown)
            .await
            .unwrap();
        assert!(matches!(
            tx.wecom_reserve(&r, other()).await.unwrap(),
            Reservation::Blocked
        ));
        tx.wecom_receipt("answer:other", second, Outcome::Sent(None))
            .await
            .unwrap();
        assert!(matches!(
            tx.wecom_reserve(&r, other()).await.unwrap(),
            Reservation::Sent
        ));
        tx.commit().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.personal_wecom_apps SET bot_id='b' WHERE connector_id='c'",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, Value>(
                "SELECT to_jsonb(reason) FROM app.wecom_closed WHERE attempt=$1"
            )
            .bind(attempt)
            .fetch_optional(tx.connection())
            .await
            .unwrap(),
            Some(json!("replaced"))
        );
        assert_eq!(
            sqlx::query_scalar::<_, Value>(
                "SELECT to_jsonb(state) FROM app.personal_wecom_outbound WHERE attempt_id=$1"
            )
            .bind(attempt)
            .fetch_optional(tx.connection())
            .await
            .unwrap(),
            Some(json!("closed"))
        );
        let latest = tx.wecom_app("c").await.unwrap();
        assert_eq!(latest["receiver_generation"], 2);
        assert_eq!(latest["version"], 2);
        assert!(tx.wecom_receive(&r, &msg, &key).await.is_err());
        assert!(tx.wecom_status(&r, "connected", None).await.is_err());
        assert!(tx.wecom_reserve(&r, send()).await.is_err());
        assert!(tx.wecom_allowed(&r, &task, None).await.is_err());
        assert_eq!(tx.wecom_authorization(&task).await.unwrap(), Some(false));
        assert!(tx.wecom_answers("c", (0, 0)).await.unwrap().is_empty());
        tx.commit().await.unwrap();
        for (version, enabled) in [(2, false), (3, true)] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.wecom_change(
                "toggle",
                "c",
                &json!({"enabled":enabled,"version":version}),
                &key,
                &chat::Chat,
            )
            .await
            .unwrap();
            let row = tx.wecom_app("c").await.unwrap();
            assert_eq!(row["enabled"], enabled);
            assert_eq!(row["version"], version + 1);
            tx.commit().await.unwrap();
        }
        let current = Receiver::from_row(
            &store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_app("c")
                .await
                .unwrap(),
        )
        .unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.bots SET workspace_id='other' WHERE id='b'",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(tx.wecom_app("c").await.is_err());
        assert!(tx.wecom_status(&current, "connected", None).await.is_err());
        assert!(tx.wecom_live(&current).await.is_err());
        tx.commit().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "DELETE FROM app.personal_wecom_apps WHERE connector_id='c'",
        )
        .await;
        let releases = store
            .read(&ctx)
            .await
            .unwrap()
            .wecom_releases(now())
            .await
            .unwrap();
        assert_eq!(releases, [("c".to_string(), "w".to_string())]);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.wecom_release_result("c", "other", true).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_releases(now())
                .await
                .unwrap(),
            releases
        );
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        for i in 0..6 {
            let before = now();
            tx.wecom_release_result("c", "w", false).await.unwrap();
            let due = sqlx::query_scalar::<_, i64>("SELECT due_at FROM app.wecom_releases")
                .fetch_one(tx.connection())
                .await
                .unwrap();
            if i < 5 {
                assert!(due >= before + (15000_i64 << i))
            } else {
                assert_eq!(due, i64::MAX)
            }
        }
        tx.commit().await.unwrap();
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_releases(now())
                .await
                .unwrap()
                .is_empty()
        );
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(!tx.wecom_retry_release("other").await.unwrap());
        assert!(tx.wecom_retry_release("w").await.unwrap());
        tx.commit().await.unwrap();
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_releases(now())
                .await
                .unwrap(),
            releases
        );
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.wecom_release_result("c", "w", true).await.unwrap();
        tx.commit().await.unwrap();
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_releases(now())
                .await
                .unwrap()
                .is_empty()
        );
        let tomb = store
            .read(&ctx)
            .await
            .unwrap()
            .wecom_origin(&task)
            .await
            .unwrap()
            .unwrap();
        assert!(tomb["chat_id"].is_null() && tomb["sender_userid"].is_null());
    }
    isolated(scenario).await
}

#[tokio::test]
async fn registration_expiry_resumes_without_releasing_verified_bots() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO control.wecom_registry
             SELECT app.current_wid(),i::text,app.current_wid(),'c',1 FROM generate_series(1,101) i;
             INSERT INTO control.wecom_registry VALUES(app.current_wid(),'verified',app.current_wid(),'c',NULL);",
        ).await;
        for more in [true, false] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert_eq!(tx.wecom_expire().await.unwrap(), more);
            tx.commit().await.unwrap();
        }
        let bots =
            sqlx::query_scalar::<_, String>("SELECT wecom_bot_id FROM control.wecom_registry")
                .fetch_all(&db.admin)
                .await
                .unwrap();
        assert_eq!(bots, ["verified"]);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn cutover_is_atomic_and_cannot_steal_another_accounts_connection() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let other: Uuid = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        let expected = [db.wid, other].into();
        let reg = |target, op, bot: &'static str, id: &'static str| {
            let (store, ctx, fence) = (&store, &ctx, &fence);
            async move {
                let mut tx = store.write(ctx, fence).await?;
                tx.wecom_registry(target, op, bot, id).await?;
                tx.commit().await?;
                Ok::<_, CoreError>(())
            }
        };
        let item = |bot: &str, id: &str, created_at, verified| Registration {
            bot: bot.into(),
            connector: id.into(),
            created_at,
            verified,
        };
        let mut snapshot = Inventory {
            cut_id: db.cut,
            cut_epoch: 1,
            accounts: [(db.wid, vec![])].into(),
        };
        assert!(reg(db.wid, "claim", "occupied", "primary").await.is_err());
        assert!(
            store
                .write(&ctx, &fence)
                .await
                .unwrap()
                .install_wecom_inventory(&expected, &snapshot)
                .await
                .is_err()
        );

        let created = now() - 5000;
        snapshot.accounts.insert(
            other,
            vec![
                item("occupied", "old", 1, true),
                item("expired", "expired", 1, false),
                item("recent", "temp", created, false),
            ],
        );
        snapshot
            .accounts
            .insert(db.wid, vec![item("occupied", "primary", created, false)]);
        assert!(
            store
                .write(&ctx, &fence)
                .await
                .unwrap()
                .install_wecom_inventory(&expected, &snapshot)
                .await
                .is_err()
        );
        assert!(reg(other, "claim", "occupied", "old").await.is_err());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM control.wecom_registry")
                .fetch_one(&db.admin)
                .await
                .unwrap(),
            0
        );
        snapshot.accounts.insert(db.wid, vec![]);
        snapshot.cut_epoch = 2;
        assert!(
            store
                .write(&ctx, &fence)
                .await
                .unwrap()
                .install_wecom_inventory(&expected, &snapshot)
                .await
                .is_err()
        );
        snapshot.cut_epoch = 1;
        let setup = || async {
            store
                .write(&ctx, &fence)
                .await
                .unwrap()
                .install_wecom_inventory(&expected, &snapshot)
                .await
        };
        let (first, second) = tokio::join!(setup(), setup());
        first.unwrap();
        second.unwrap();

        assert!(reg(Uuid::new_v4(), "claim", "fresh", "bad").await.is_err());
        reg(other, "held", "occupied", "old").await.unwrap();
        reg(other, "dial", "recent", "temp").await.unwrap();
        assert!(reg(other, "held", "recent", "temp").await.is_err());
        assert!(reg(db.wid, "claim", "recent", "new").await.is_err());
        let expiry = sqlx::query_scalar::<_, i64>(
            "SELECT expires_at FROM control.wecom_registry WHERE wecom_bot_id='recent'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(expiry, created + WINDOW);
        reg(db.wid, "claim", "expired", "new").await.unwrap();
        for op in ["claim", "held", "dial", "verify"] {
            assert!(reg(db.wid, op, "occupied", "primary").await.is_err());
        }
        reg(db.wid, "release", "occupied", "primary").await.unwrap();
        reg(other, "held", "occupied", "old").await.unwrap();
        reg(other, "release", "occupied", "old").await.unwrap();
        setup().await.unwrap();
        assert!(reg(other, "held", "occupied", "old").await.is_err());
        reg(db.wid, "claim", "occupied", "primary").await.unwrap();
        reg(db.wid, "verify", "occupied", "primary").await.unwrap();
        reg(other, "release", "occupied", "old").await.unwrap();
        assert!(reg(other, "verify", "occupied", "old").await.is_err());
        reg(db.wid, "held", "occupied", "primary").await.unwrap();
    }
    isolated(scenario).await
}
