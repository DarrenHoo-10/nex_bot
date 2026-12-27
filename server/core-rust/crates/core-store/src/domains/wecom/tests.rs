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
        assert_eq!(
            read.wecom_verified(winner, "").await.unwrap(),
            [("w".to_string(), "c".to_string())]
        );
        assert!(read.wecom_verified(loser, "").await.unwrap().is_empty());
        for op in ["held", "dial", "available"] {
            read.wecom_check_registry(winner, op, "w", "c")
                .await
                .unwrap();
        }
        assert_eq!(
            read.wecom_check_registry(Uuid::new_v4(), "held", "w", "c")
                .await,
            Err(CoreError::Forbidden)
        );
        assert!(
            read.wecom_check_registry(loser, "available", "w", "c")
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
async fn broken_binding_code_only_hides_the_affected_code() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = chat::context(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let key = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
        let good = key.encrypt("123456").unwrap();
        let secret = key.encrypt("synthetic").unwrap();
        let seed=format!("INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
         INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
         INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name) VALUES(app.current_wid(),'a','personal','local-owner','active','first'),(app.current_wid(),'b','personal','local-owner','active','second');
         INSERT INTO app.personal_connectors(wid,id,workspace_id,owner_user_id,kind,name,enabled,version,url,transport,created_at)
           SELECT app.current_wid(),x,'personal','local-owner','wecom',x,1,1,'wss://example.test','http',1 FROM unnest(ARRAY['a','b']) x;
         INSERT INTO app.personal_wecom_apps(wid,connector_id,wecom_bot_id,bot_secret,bot_id,connection,created_at,bind_code,bind_expires_at)
           VALUES(app.current_wid(),'a','w1','{secret}','a','idle',1,'broken',9999999999999),
                 (app.current_wid(),'b','w2','{secret}','b','idle',2,'{good}',9999999999999);");
        db.seed(&store, &ctx, &fence, &seed).await;
        let mut read = store.read(&ctx).await.unwrap();
        let list = read.wecom_state(&key).await.unwrap();
        let apps = list["apps"].as_array().unwrap();
        assert_eq!(apps.len(), 2);
        assert!(apps[0]["bindCode"].is_null() && apps[0]["bindExpiresAt"].is_null());
        assert_eq!(apps[0]["error"], "绑定码不可用，请重新生成");
        assert_eq!(apps[1]["bindCode"], "123456");
        assert_eq!(apps[1]["bindExpiresAt"], 9999999999999_i64);
        assert!(!list.to_string().contains("broken"));
        let raw = read.wecom_app("a").await.unwrap();
        assert_eq!(raw["bind_code"], "broken");
        assert_eq!(raw["bot_secret"], secret);
    }
    isolated(scenario).await;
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
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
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
        tx.commit().await.unwrap();
        let receipt = |outcome| ChannelResult::Receipt {
            key: "answer:other",
            attempt: second,
            outcome,
        };
        for _ in 0..2 {
            store
                .register_result(&ctx, &fence, &receipt(Outcome::Unknown))
                .await
                .unwrap();
        }
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(matches!(
            tx.wecom_reserve(&r, other()).await.unwrap(),
            Reservation::Blocked
        ));
        tx.commit().await.unwrap();
        for _ in 0..2 {
            store
                .register_result(&ctx, &fence, &receipt(Outcome::Sent(Some("ack".into()))))
                .await
                .unwrap();
        }
        assert_eq!(
            store
                .register_result(
                    &ctx,
                    &fence,
                    &receipt(Outcome::Sent(Some("different".into())))
                )
                .await,
            Err(CoreError::Conflict)
        );
        let mut tx = store.write(&ctx, &fence).await.unwrap();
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
            let current = Receiver::from_row(&row).unwrap();
            assert!(!tx.wecom_confirm_claim(&r).await.unwrap());
            assert_eq!(tx.wecom_app("c").await.unwrap()["request_claim"], enabled);
            assert_eq!(tx.wecom_confirm_claim(&current).await.unwrap(), enabled);
            assert!(!tx.wecom_confirm_claim(&current).await.unwrap());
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
        for _ in 0..2 {
            store
                .register_result(&ctx, &fence, &ChannelResult::Connected(&current))
                .await
                .unwrap();
        }
        assert!(
            store
                .register_result(&ctx, &fence, &ChannelResult::Connected(&r))
                .await
                .is_err()
        );
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'fixture-owner','active');
             UPDATE app.bots SET owner_user_id='fixture-owner' WHERE id='b'",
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
            .wecom_releases(now(), &[])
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
                .wecom_releases(now(), &[])
                .await
                .unwrap(),
            releases
        );
        let rejected = ChannelResult::Release {
            connector: "c",
            bot: "w",
            through: now(),
            acknowledged: false,
        };
        for _ in 0..2 {
            store
                .register_result(&ctx, &fence, &rejected)
                .await
                .unwrap();
        }
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let failures: i32 = sqlx::query_scalar("SELECT failures FROM app.wecom_releases")
            .fetch_one(tx.connection())
            .await
            .unwrap();
        assert_eq!(failures, 1);
        for i in 1..6 {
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
                .wecom_releases(now(), &[])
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
                .wecom_releases(now(), &[])
                .await
                .unwrap(),
            releases
        );
        let released = ChannelResult::Release {
            connector: "c",
            bot: "w",
            through: now(),
            acknowledged: true,
        };
        for _ in 0..2 {
            store
                .register_result(&ctx, &fence, &released)
                .await
                .unwrap();
        }
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_releases(now(), &[])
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

        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO control.wecom_registry(wid,wecom_bot_id,target_wid,connector_id)
             VALUES(app.current_wid(),'obsolete',app.current_wid(),'former')",
        )
        .await;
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
            sqlx::query_scalar::<_, String>("SELECT wecom_bot_id FROM control.wecom_registry")
                .fetch_all(&db.admin)
                .await
                .unwrap(),
            ["obsolete"]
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
        assert_eq!(
            reg(db.wid, "dial", "obsolete", "former").await,
            Err(CoreError::NotFound)
        );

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
        db.seed(&store,&ctx,&fence,"UPDATE control.wecom_registry SET expires_at=floor(extract(epoch FROM clock_timestamp())*1000)::bigint+20000 WHERE wecom_bot_id='recent'").await;
        assert_eq!(
            reg(other, "dial", "recent", "temp").await,
            Err(CoreError::Busy)
        );
        assert_eq!(
            reg(db.wid, "dial", "recent", "new").await,
            Err(invalid(DUPLICATE))
        );
        assert!(reg(db.wid, "claim", "recent", "new").await.is_err());
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE control.wecom_registry SET expires_at=1 WHERE wecom_bot_id='recent'",
        )
        .await;
        assert_eq!(
            reg(other, "dial", "recent", "temp").await,
            Err(CoreError::NotFound)
        );
        reg(other, "claim", "recent", "temp").await.unwrap();
        reg(other, "dial", "recent", "temp").await.unwrap();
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

#[tokio::test]
async fn incremental_queue_isolates_receivers_and_excludes_active_reviews() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = chat::context(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
        INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
        INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name) VALUES(app.current_wid(),'b','personal','local-owner','active','first'),(app.current_wid(),'separate','personal','local-owner','active','second');
        INSERT INTO app.personal_wecom_apps(wid,connector_id,wecom_bot_id,bot_secret,bot_id,connection,created_at,owner_userid)
        VALUES(app.current_wid(),'c','w','fixture','b','connected',1,'u'),(app.current_wid(),'c2','w2','fixture','b','disabled',1,'u');
        INSERT INTO app.personal_wecom_task_origins(wid,task_id,connector_id,bot_id,receiver_generation,chat_id,chat_type,sender_userid)
        VALUES(app.current_wid(),'root','c','b',1,'u','single','u');
        INSERT INTO app.conversations(wid,id,workspace_id,owner_user_id,bot_id,title,status,created_at)
        VALUES(app.current_wid(),'topic','personal','local-owner','b','topic','open',1);
        INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at,workspace_id)
        SELECT app.current_wid(),i,'b','local-owner','topic','succeeded',1,10,4,'personal' FROM unnest(ARRAY['root','unrelated']) i;
        INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
        VALUES(app.current_wid(),'run','root','personal','local-owner','topic','b','run',1,'worker','model',1,'m','active',1);
        INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,authorization_snapshot_json,created_at)
        SELECT app.current_wid(),i,CASE WHEN i='local' THEN 'root' ELSE 'unrelated' END,'run','personal','local-owner','topic','b','run','entry',i,'run','1','device','d','{}','{}',repeat('a',64),'awaiting_approval','{}',1 FROM unnest(ARRAY['local','foreign']) i;
        INSERT INTO app.approvals(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,status,created_at,expires_at)
        SELECT wid,id,id,workspace_id,owner_user_id,argument_hash,1,'pending',1,9000000000000 FROM app.tool_calls;
        INSERT INTO app.approval_reviews VALUES(app.current_wid(),'r','NexBot','local',decode('00','hex'),1,1,9000000000000);
        INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'b','local-owner'),(app.current_wid(),'separate','local-owner');
        INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms)
        SELECT app.current_wid(),i::text,'b','local-owner',i,'assistant','result','job-report:'||i,'unrelated',i FROM generate_series(1,129) i;
        INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,task_id)
        VALUES(app.current_wid(),'answer','b','local-owner',130,'assistant','message','answer:test','direct',1,'root');
        INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,title,brief_json,source_key,created_at)
        VALUES(app.current_wid(),'j','b','topic','background','{}','test',1);
        INSERT INTO app.agent_job_reports(wid,id,job_id,task_id,state,summary,automatic,message_id,created_at)
        VALUES(app.current_wid(),'1','j','unrelated','ready','test',1,'1',1);
        UPDATE app.message SET task_id='unrelated' WHERE id='1';").await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(tx.wecom_collect(false).await.unwrap());
        assert!(!tx.wecom_collect(false).await.unwrap());
        assert!(!tx.wecom_collect(true).await.unwrap());
        tx.commit().await.unwrap();
        let key = core_domain::domains::vault::VaultKey::from_root(&[7; 32], None).unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert!(!read.wecom_new_candidates(true).await.unwrap());
        assert!(!read.wecom_new_candidates(false).await.unwrap());
        assert!(read.wecom_pending("c", "").await.unwrap().is_empty());
        assert!(read.wecom_approval("local", &key).await.is_err());
        let answers = read.wecom_answers("c", (0, 0)).await.unwrap();
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0]["id"], "answer");
        assert!(read.wecom_answers("c2", (0, 0)).await.unwrap().is_empty());
        drop(read);
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.approval_reviews SET deadline=0",
        )
        .await;
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(read.wecom_pending("c", "").await.unwrap(), [json!("local")]);
        assert!(read.wecom_pending("c2", "").await.unwrap().is_empty());
        assert!(read.wecom_approval("local", &key).await.unwrap().1["card"].is_object());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM app.wecom_queue")
                .fetch_one(&db.admin)
                .await
                .unwrap(),
            2
        );
        drop(read);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        // Two publishers allocate ids in order but commit in reverse.
        let insert="INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,task_id)
                    VALUES(app.current_wid(),$1,$3,'local-owner',$2,'assistant','message','answer:'||$1,'new',1,$4)";
        sqlx::query(insert)
            .bind("late")
            .bind(131_i64)
            .bind("b")
            .bind(Some("root"))
            .execute(tx.connection())
            .await
            .unwrap();
        let mut second = store.write(&ctx, &fence).await.unwrap();
        sqlx::query(insert)
            .bind("early")
            .bind(132_i64)
            .bind("separate")
            .bind(None::<&str>)
            .execute(second.connection())
            .await
            .unwrap();
        second.commit().await.unwrap();
        let mut collector = store.write(&ctx, &fence).await.unwrap();
        collector.wecom_collect(false).await.unwrap();
        collector.commit().await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(tx.wecom_new_candidates(false).await.unwrap());
        tx.wecom_collect(false).await.unwrap();
        assert_eq!(tx.wecom_answers("c", (0, 0)).await.unwrap().len(), 2);
        assert!(!tx.wecom_reconcile("w2", "c2").await.unwrap());
        assert!(tx.wecom_reconcile("orphan", "missing").await.unwrap());
        assert!(!tx.wecom_reconcile("orphan", "missing").await.unwrap());
        tx.commit().await.unwrap();
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_releases(now(), &["missing".into()])
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_releases(now(), &[])
                .await
                .unwrap(),
            [("missing".into(), "orphan".into())]
        );
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn forgotten_answer_is_hidden_and_dequeued_while_other_messages_deliver() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = chat::context(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let seed = "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
        INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
        INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name)
          VALUES(app.current_wid(),'b','personal','local-owner','active','bot');
        INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq)
          VALUES(app.current_wid(),'b','local-owner',200);
        INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
          VALUES(app.current_wid(),'conv','b','local-owner','open');
        INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
          VALUES(app.current_wid(),'t_forget','b','local-owner','conv','succeeded',1,50,2),
                (app.current_wid(),'t_keep','b','local-owner','conv','succeeded',3,50,4);
        INSERT INTO app.personal_connectors(wid,id,workspace_id,owner_user_id,kind,name,enabled,version,url,transport,created_at)
          VALUES(app.current_wid(),'c','personal','local-owner','wecom','test',1,1,'wss://example.test','http',1);
        INSERT INTO app.personal_wecom_apps(wid,connector_id,wecom_bot_id,bot_secret,bot_id,connection,created_at,owner_userid)
          VALUES(app.current_wid(),'c','w','fixture','b','connected',1,'u');
        INSERT INTO app.personal_wecom_task_origins(wid,task_id,connector_id,bot_id,receiver_generation,chat_id,chat_type,sender_userid)
          VALUES(app.current_wid(),'t_forget','c','b',1,'u','single','u'),
                (app.current_wid(),'t_keep','c','b',1,'u','single','u');
        INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id,task_id)
          VALUES(app.current_wid(),'ans_forget','personal','b','local-owner',1,'assistant','message','answer:f1','PRIVATE',10,'conv','t_forget'),
                (app.current_wid(),'ans_keep','personal','b','local-owner',2,'assistant','message','answer:k1','PUBLIC',11,'conv','t_keep'),
                (app.current_wid(),'ans_retry','personal','b','local-owner',3,'assistant','message','answer:k2','RETRY_OK',12,'conv','t_keep');
        INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id,task_id)
          SELECT app.current_wid(),'pad'||i,'personal','b','local-owner',10+i,'assistant','message','pad:'||i,'PRIVATE',20+i,'conv','t_forget'
          FROM generate_series(1,66) i;
        INSERT INTO app.personal_wecom_outbound(wid,source_key,wecom_bot_id,chat_id,answer_id,created_at,state,retry_at,receiver_generation)
          VALUES(app.current_wid(),'answer:ans_retry','w','u','ans_retry',12,'retry',0,1);";
        db.seed(&store, &ctx, &fence, seed).await;

        let row = store.read(&ctx).await.unwrap().wecom_app("c").await.unwrap();
        let r = Receiver::from_row(&row).unwrap();

        // Collect before forget: forgotten candidate, normal answer, and retryable answer are all queued.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(!tx.wecom_collect(false).await.unwrap());
        tx.commit().await.unwrap();
        assert!(
            !store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_new_candidates(false)
                .await
                .unwrap()
        );
        let before = store
            .read(&ctx)
            .await
            .unwrap()
            .wecom_answers("c", (0, 0))
            .await
            .unwrap();
        assert_eq!(before.len(), 3);
        assert!(json!(before).to_string().contains("PRIVATE"));

        // Forget t_forget (>64 messages keeps erasure pending and PRIVATE in app.message).
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let job = tx
            .forget_chat(
                "b",
                &["t_forget".into()],
                &[],
                &["ans_forget".into()],
                &crate::domains::conversations::fixture::Local,
            )
            .await
            .unwrap()
            .expect("queued erasure job");
        tx.commit().await.unwrap();

        let pending: (bool, i64, i64) = sqlx::query_as(
            "SELECT completed_at IS NULL,
                    (SELECT count(*) FROM app.chat_erase_batch WHERE job_id=$1),
                    (SELECT count(*) FROM app.message WHERE content='PRIVATE')
             FROM app.message_deletion_jobs WHERE id=$1",
        )
        .bind(&job)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(pending.0 && pending.1 > 0 && pending.2 >= 67);

        // Forgotten row is already dequeued from wecom_queue and unreadable via wecom_answers.
        let queued_ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM app.wecom_queue WHERE wid=$1 AND kind='answer' ORDER BY id",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(queued_ids, ["ans_keep", "ans_retry"]);

        // An uncollected answer on the forgotten task is also skipped by wecom_collect.
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id,task_id)
             VALUES(app.current_wid(),'ans_forget_late','personal','b','local-owner',90,'assistant','message','answer:f2','PRIVATE',90,'conv','t_forget')",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(!tx.wecom_collect(false).await.unwrap());
        tx.commit().await.unwrap();
        assert!(
            !store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_new_candidates(false)
                .await
                .unwrap()
        );
        let queued_after_collect: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM app.wecom_queue WHERE wid=$1 AND kind='answer' ORDER BY id",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(queued_after_collect, ["ans_keep", "ans_retry"]);

        // Even if a stale queue entry existed for ans_forget, wecom_answers still hides it.
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.wecom_queue(wid,kind,id,connector_id,generation,created_at,position)
             VALUES(app.current_wid(),'answer','ans_forget','c',1,10,1) ON CONFLICT DO NOTHING",
        )
        .await;
        let visible = store
            .read(&ctx)
            .await
            .unwrap()
            .wecom_answers("c", (0, 0))
            .await
            .unwrap();
        assert_eq!(visible.len(), 2);
        assert!(!json!(visible).to_string().contains("PRIVATE"));
        assert_eq!(visible[0]["id"], "ans_keep");
        assert_eq!(visible[1]["id"], "ans_retry");

        // Remove the injected stale entry, then verify both normal and retryable answers still deliver and drain the queue.
        db.seed(
            &store,
            &ctx,
            &fence,
            "DELETE FROM app.wecom_queue WHERE kind='answer' AND id='ans_forget'",
        )
        .await;
        for row in &visible {
            let id = row["id"].as_str().unwrap();
            let key = format!("answer:{id}");
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.wecom_allowed(&r, "t_keep", Some(row)).await.unwrap();
            let Reservation::New(attempt) = tx
                .wecom_reserve(
                    &r,
                    Outgoing {
                        key: &key,
                        chat: "u",
                        card: false,
                        answer: Some(id),
                    },
                )
                .await
                .unwrap()
            else {
                panic!("expected fresh reservation for {id}");
            };
            tx.commit().await.unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.wecom_receipt(&key, attempt, Outcome::Sent(Some(format!("ack:{id}"))))
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        let remaining: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.wecom_queue WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(remaining, 0);
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_answers("c", (0, 0))
                .await
                .unwrap()
                .is_empty()
        );
    }
    isolated(scenario).await;
}
