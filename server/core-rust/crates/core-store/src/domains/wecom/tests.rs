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
             SELECT app.current_wid(),i::text,app.current_wid(),'c-'||i::text,1 FROM generate_series(1,101) i;
             INSERT INTO control.wecom_registry VALUES(app.current_wid(),'verified',app.current_wid(),'c-verified',NULL);",
        ).await;
        // Duplicate (wid, target_wid, connector_id) with a second BotID MUST be rejected by wecom_registry_connector.
        let mut dup_tx = store.write(&ctx, &fence).await.unwrap();
        let dup_err = sqlx::query(
            "INSERT INTO control.wecom_registry(wid,wecom_bot_id,target_wid,connector_id,expires_at)
             VALUES($1,'dup-bot',$1,'c-verified',NULL)",
        )
        .bind(db.wid)
        .execute(dup_tx.connection())
        .await
        .map_err(db_error)
        .unwrap_err();
        assert_eq!(dup_err, CoreError::Conflict);
        drop(dup_tx);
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
        // Re-claiming within the original 15-minute window succeeds without extending expiry.
        reg(other, "claim", "recent", "temp").await.unwrap();
        let expiry_after_reclaim = sqlx::query_scalar::<_, i64>(
            "SELECT expires_at FROM control.wecom_registry WHERE wecom_bot_id='recent'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(expiry_after_reclaim, expiry);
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
        // Same entity MUST NOT refresh after expiry; a genuinely new connector UUID succeeds.
        assert_eq!(
            reg(other, "available", "recent", "temp").await,
            Err(expired())
        );
        assert_eq!(reg(other, "claim", "recent", "temp").await, Err(expired()));
        assert_eq!(
            reg(other, "dial", "recent", "temp").await,
            Err(CoreError::NotFound)
        );
        reg(other, "claim", "recent", "temp-new").await.unwrap();
        reg(other, "dial", "recent", "temp-new").await.unwrap();
        // Cutover-skipped expired entity cannot revive, while a new entity claims independently.
        assert_eq!(
            reg(other, "available", "expired", "expired").await,
            Err(expired())
        );
        assert_eq!(
            reg(other, "claim", "expired", "expired").await,
            Err(expired())
        );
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
        // Live approval publication works after the historical scan has
        // sealed its checkpoint. An aborted attempt releases its unique key.
        let mut staged = store.write(&ctx, &fence).await.unwrap();
        sqlx::query("DELETE FROM app.wecom_queue WHERE wid=$1 AND kind='approval'")
            .bind(db.wid)
            .execute(staged.connection())
            .await
            .unwrap();
        staged.commit().await.unwrap();
        let mut aborted = store.write(&ctx, &fence).await.unwrap();
        aborted
            .queue_wecom_approval("local", "local")
            .await
            .unwrap();
        drop(aborted);
        let mut delivery = store.write(&ctx, &fence).await.unwrap();
        assert!(delivery.wecom_pending("c", "").await.unwrap().is_empty());
        delivery
            .queue_wecom_approval("local", "local")
            .await
            .unwrap();
        delivery
            .queue_wecom_approval("local", "local")
            .await
            .unwrap();
        delivery
            .queue_wecom_approval("foreign", "foreign")
            .await
            .unwrap();
        assert_eq!(
            delivery.wecom_pending("c", "").await.unwrap(),
            [json!("local")]
        );
        delivery.commit().await.unwrap();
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
        tx.queue_wecom_answer("late", "root", false).await.unwrap();
        tx.queue_wecom_answer("late", "root", false).await.unwrap();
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
        assert!(!tx.wecom_new_candidates(false).await.unwrap());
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
async fn cutover_install_enforces_cross_account_uniqueness_no_replay_resurrection_and_atomic_enroll_release()
 {
    use std::collections::{BTreeMap, BTreeSet};

    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let primary: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let legacy = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
             VALUES($1,'legacy-wecom','legacy-wecom','core')",
        )
        .bind(legacy)
        .execute(&db.admin)
        .await
        .unwrap();
        let expected: BTreeSet<Uuid> = [primary, legacy].into();
        let at = now();
        let reg = |bot: &str, connector: &str, created_at: i64, verified: bool| Registration {
            bot: bot.into(),
            connector: connector.into(),
            created_at,
            verified,
        };

        // Cross-account verified+verified, verified+unexpired, and unexpired+unexpired
        // must all roll back atomically without marking wecom_cutover ready.
        for bad in [
            Inventory {
                cut_id: db.cut,
                cut_epoch: 1,
                accounts: BTreeMap::from([
                    (primary, vec![reg("w-dup", "c1", 1, true)]),
                    (legacy, vec![reg("w-dup", "c2", 2, true)]),
                ]),
            },
            Inventory {
                cut_id: db.cut,
                cut_epoch: 1,
                accounts: BTreeMap::from([
                    (primary, vec![reg("w-dup", "c1", 1, true)]),
                    (legacy, vec![reg("w-dup", "c2", at - 10_000, false)]),
                ]),
            },
            Inventory {
                cut_id: db.cut,
                cut_epoch: 1,
                accounts: BTreeMap::from([
                    (primary, vec![reg("w-dup", "c1", at - 10_000, false)]),
                    (legacy, vec![reg("w-dup", "c2", at - 20_000, false)]),
                ]),
            },
        ] {
            let err = store
                .write(&ctx, &fence)
                .await
                .unwrap()
                .install_wecom_inventory(&expected, &bad)
                .await
                .unwrap_err();
            assert_eq!(err, invalid(DUPLICATE));
            assert!(
                !store
                    .read(&ctx)
                    .await
                    .unwrap()
                    .wecom_inventory_ready(db.cut, 1)
                    .await
                    .unwrap()
            );
        }

        // Future unverified created_at must be rejected without rewriting or
        // marking control.wecom_cutover ready.
        let future_unverified = Inventory {
            cut_id: db.cut,
            cut_epoch: 1,
            accounts: BTreeMap::from([
                (primary, vec![reg("w-future", "c-f", at + 60_000, false)]),
                (legacy, vec![]),
            ]),
        };
        assert_eq!(
            store
                .write(&ctx, &fence)
                .await
                .unwrap()
                .install_wecom_inventory(&expected, &future_unverified)
                .await,
            Err(CoreError::Invalid)
        );
        assert!(
            !store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_inventory_ready(db.cut, 1)
                .await
                .unwrap()
        );

        // Valid cutover: expired provisional on legacy yields to verified on primary;
        // legacy holds its own verified bot.
        let valid = Inventory {
            cut_id: db.cut,
            cut_epoch: 1,
            accounts: BTreeMap::from([
                (primary, vec![reg("w-shared", "c-p", 1, true)]),
                (
                    legacy,
                    vec![
                        reg("w-shared", "c-stale", at - WINDOW - 1_000, false),
                        reg("w-legacy", "c-l", 2, true),
                    ],
                ),
            ]),
        };
        store
            .write(&ctx, &fence)
            .await
            .unwrap()
            .install_wecom_inventory(&expected, &valid)
            .await
            .unwrap();

        // Release primary's bot, then replay the exact original manifest:
        // must succeed WITHOUT resurrecting the released bot.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.wecom_registry(primary, "release", "w-shared", "c-p")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        store
            .write(&ctx, &fence)
            .await
            .unwrap()
            .install_wecom_inventory(&expected, &valid)
            .await
            .unwrap();
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_verified(primary, "")
                .await
                .unwrap()
                .is_empty()
        );

        // Replacing with an empty manifest for the same cut must fail InputMismatch.
        let empty_replacement = Inventory {
            cut_id: db.cut,
            cut_epoch: 1,
            accounts: BTreeMap::from([(primary, vec![]), (legacy, vec![])]),
        };
        assert_eq!(
            store
                .write(&ctx, &fence)
                .await
                .unwrap()
                .install_wecom_inventory(&expected, &empty_replacement)
                .await,
            Err(CoreError::InputMismatch)
        );

        // Atomic new-account enrollment into control.wecom_participant.
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO control.users(wid,id,display_name,status,created_at)
               VALUES(app.current_wid(),'local-owner','Owner','active',1);
             INSERT INTO control.external_identities(wid,id,user_id,protocol,issuer,subject,status,created_at)
               VALUES(app.current_wid(),'ext-1','local-owner','native-v1','http://127.0.0.1:9','primary-subject','active',1);
             INSERT INTO control.identity_provider(wid,id,type,base_url,display_name,external_identity_id,connected,version)
               VALUES(app.current_wid(),1,'nex-user','http://127.0.0.1:9','Test','ext-1',true,1);",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let newbie = tx
            .enroll_legacy("http://127.0.0.1:9", "new-subject", primary)
            .await
            .unwrap();
        assert!(tx.wecom_has_participant(newbie).await.unwrap());
        tx.commit().await.unwrap();
        // New account can immediately claim a released bot.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.wecom_registry(newbie, "claim", "w-shared", "c-new")
            .await
            .unwrap();
        tx.wecom_registry(newbie, "verify", "w-shared", "c-new")
            .await
            .unwrap();
        tx.commit().await.unwrap();

        // Unknown/isolated deletion must NOT release wecom_registry and must
        // block registry mutations with Busy until resolved.
        let del_id = Uuid::new_v4();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.start_identity_effect(&del_id.to_string(), "delete", &newbie.to_string())
            .await
            .unwrap();
        tx.finish_identity_effect(&del_id.to_string(), "unknown")
            .await
            .unwrap();
        assert_eq!(
            tx.wecom_release_deleted_account(newbie, del_id)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            tx.wecom_registry(newbie, "release", "w-shared", "c-new")
                .await,
            Err(CoreError::Busy)
        );
        tx.commit().await.unwrap();
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_deleted_pending(Uuid::nil(), 32)
                .await
                .unwrap()
                .is_empty()
        );

        // Confirming deletion makes it eligible for release only after caller
        // confirms N stopped, and blocks future claims with Forbidden.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.confirm_deleted(del_id, newbie, "confirmed-upstream")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_deleted_pending(Uuid::nil(), 32)
                .await
                .unwrap(),
            vec![(newbie, del_id)]
        );
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_deleted_pending(newbie, 32)
                .await
                .unwrap()
                .is_empty()
        );
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(
            tx.wecom_registry(newbie, "claim", "w-other", "c-other")
                .await,
            Err(CoreError::Forbidden)
        );
        assert_eq!(
            tx.wecom_release_deleted_account(newbie, del_id)
                .await
                .unwrap(),
            1
        );
        tx.commit().await.unwrap();
        assert!(
            !store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_has_registry_rows(newbie)
                .await
                .unwrap()
        );
        // Another account can now claim the released BotID.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.wecom_registry(primary, "claim", "w-shared", "c-p2")
            .await
            .unwrap();
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn enroll_legacy_without_wecom_cutover_succeeds_for_isolated_fixtures() {
    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let primary: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO control.users(wid,id,display_name,status,created_at)
               VALUES(app.current_wid(),'local-owner','Owner','active',1);
             INSERT INTO control.external_identities(wid,id,user_id,protocol,issuer,subject,status,created_at)
               VALUES(app.current_wid(),'ext-1','local-owner','native-v1','http://127.0.0.1:9','primary-subject','active',1);
             INSERT INTO control.identity_provider(wid,id,type,base_url,display_name,external_identity_id,connected,version)
               VALUES(app.current_wid(),1,'nex-user','http://127.0.0.1:9','Test','ext-1',true,1);",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let target = tx
            .enroll_legacy("http://127.0.0.1:9", "isolated-subject", primary)
            .await
            .unwrap();
        assert!(!tx.wecom_has_participant(target).await.unwrap());
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn bridge_fencing_idempotency_w_isolation_and_post_delete_tombstone() {
    use std::collections::{BTreeMap, BTreeSet};

    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let primary: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let legacy = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
             VALUES($1,'legacy-bridge','legacy-bridge','core')",
        )
        .bind(legacy)
        .execute(&db.admin)
        .await
        .unwrap();

        let at = now();
        let prov_created = at - 5_000;
        let expected = BTreeSet::from([primary, legacy]);
        let manifest = Inventory {
            cut_id: db.cut,
            cut_epoch: 1,
            accounts: BTreeMap::from([
                (
                    primary,
                    vec![Registration {
                        bot: "bot-p".into(),
                        connector: "c-p".into(),
                        created_at: 1,
                        verified: true,
                    }],
                ),
                (
                    legacy,
                    vec![
                        Registration {
                            bot: "bot-l-ver".into(),
                            connector: "c-l-ver".into(),
                            created_at: 1,
                            verified: true,
                        },
                        Registration {
                            bot: "bot-l-prov".into(),
                            connector: "c-l-prov".into(),
                            created_at: prov_created,
                            verified: false,
                        },
                    ],
                ),
            ]),
        };
        store
            .write(&ctx, &fence)
            .await
            .unwrap()
            .install_wecom_inventory(&expected, &manifest)
            .await
            .unwrap();

        let mk_op =
            |action: BridgeAction, bot: &str, conn: &str, generation: i64, created_at: i64| {
                BridgeOp {
                    op_id: Uuid::new_v4(),
                    action,
                    bot_id: bot.into(),
                    connector_id: conn.into(),
                    generation,
                    created_at,
                    after: (action == BridgeAction::Verified).then(String::new),
                }
            };

        // 1) Cutover gen=0 -> N gen=1 strict same-subject transition.
        let held_ver = store
            .read(&ctx)
            .await
            .unwrap()
            .wecom_bridge_read(
                legacy,
                mk_op(BridgeAction::Held, "bot-l-ver", "c-l-ver", 1, 1),
            )
            .await
            .unwrap();
        assert_eq!(
            held_ver.payload,
            AckPayload::Lease {
                verified: true,
                expires_at: None
            }
        );

        let claim_ver_op = mk_op(BridgeAction::Claim, "bot-l-ver", "c-l-ver", 1, 1);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let res = tx
            .wecom_bridge_write(legacy, claim_ver_op.clone())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            res.payload,
            AckPayload::Lease {
                verified: true,
                expires_at: None
            }
        );

        // Provisional gen=0 -> gen=1 with future createdAt clamps to <= old_exp.
        let claim_prov_op =
            mk_op(BridgeAction::Claim, "bot-l-prov", "c-l-prov", 1, at + 60_000);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let res = tx
            .wecom_bridge_write(legacy, claim_prov_op.clone())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            res.payload,
            AckPayload::Lease {
                verified: false,
                expires_at: Some(prov_created + WINDOW)
            }
        );

        // 2) W (generation=0) cannot modify, cancel, release, verify, or spoof N's gen>=1 rows.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(tx.wecom_registry(primary, "claim", "bot-l-ver", "c-x").await.is_err());
        assert!(tx.wecom_registry(legacy, "verify", "bot-l-prov", "c-l-prov").await.is_err());
        tx.wecom_registry(legacy, "cancel", "bot-l-prov", "c-l-prov")
            .await
            .unwrap();
        tx.wecom_registry(legacy, "release", "bot-l-ver", "c-l-ver")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert!(read.wecom_check_registry(legacy, "held", "bot-l-ver", "c-l-ver").await.is_err());
        assert!(read.wecom_check_registry(primary, "available", "bot-l-ver", "c-x").await.is_err());
        let ver_page = read
            .wecom_bridge_read(legacy, mk_op(BridgeAction::Verified, "", "", 0, 0))
            .await
            .unwrap();
        assert_eq!(
            ver_page.payload,
            AckPayload::Verified {
                items: vec![["bot-l-ver".into(), "c-l-ver".into()]],
                has_more: false,
            }
        );
        drop(read);

        // 3) Replay same opId (same params -> ok; different params -> conflict);
        // different claim opId on same generation -> conflict.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let replay_ok = tx
            .wecom_bridge_write(legacy, claim_ver_op.clone())
            .await
            .unwrap();
        assert_eq!(
            replay_ok.payload,
            AckPayload::Lease {
                verified: true,
                expires_at: None
            }
        );
        let mut tampered_op = claim_ver_op.clone();
        tampered_op.bot_id = "bot-other".into();
        assert_eq!(
            tx.wecom_bridge_write(legacy, tampered_op).await.unwrap().payload,
            AckPayload::Error(AckError::Conflict)
        );
        let dup_gen_claim = mk_op(BridgeAction::Claim, "bot-l-ver", "c-l-ver", 1, 1);
        assert_eq!(
            tx.wecom_bridge_write(legacy, dup_gen_claim).await.unwrap().payload,
            AckPayload::Error(AckError::Conflict)
        );
        tx.commit().await.unwrap();

        // 4) Verify gen=1 -> cancel(gen=1) keeps verified -> advance to gen=2 ->
        // old gen=1 verify/cancel/release/dial/held are all rejected as stale.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let verified = tx
            .wecom_bridge_write(
                legacy,
                mk_op(BridgeAction::Verify, "bot-l-prov", "c-l-prov", 1, prov_created),
            )
            .await
            .unwrap();
        assert_eq!(
            verified.payload,
            AckPayload::Lease {
                verified: true,
                expires_at: None
            }
        );
        // cancel never deletes a verified lease.
        assert_eq!(
            tx.wecom_bridge_write(
                legacy,
                mk_op(BridgeAction::Cancel, "bot-l-prov", "c-l-prov", 1, prov_created),
            )
            .await
            .unwrap()
            .payload,
            AckPayload::Empty
        );
        let gen2 = tx
            .wecom_bridge_write(
                legacy,
                mk_op(BridgeAction::Claim, "bot-l-prov", "c-l-prov", 2, prov_created),
            )
            .await
            .unwrap();
        assert_eq!(
            gen2.payload,
            AckPayload::Lease {
                verified: true,
                expires_at: None
            }
        );
        for old_action in [
            BridgeAction::Verify,
            BridgeAction::Cancel,
            BridgeAction::Release,
        ] {
            assert_eq!(
                tx.wecom_bridge_write(
                    legacy,
                    mk_op(old_action, "bot-l-prov", "c-l-prov", 1, prov_created),
                )
                .await
                .unwrap()
                .payload,
                AckPayload::Error(AckError::Stale)
            );
        }
        tx.commit().await.unwrap();
        for old_read in [BridgeAction::Dial, BridgeAction::Held] {
            assert_eq!(
                store
                    .read(&ctx)
                    .await
                    .unwrap()
                    .wecom_bridge_read(
                        legacy,
                        mk_op(old_read, "bot-l-prov", "c-l-prov", 1, prov_created),
                    )
                    .await
                    .unwrap()
                    .payload,
                AckPayload::Error(AckError::Stale)
            );
        }

        // 5) Out-of-order release(gen=5) before delayed claim(gen=5) fences claim as stale.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(
            tx.wecom_bridge_write(
                legacy,
                mk_op(BridgeAction::Release, "bot-ooo", "c-ooo", 5, at - 1_000),
            )
            .await
            .unwrap()
            .payload,
            AckPayload::Empty
        );
        assert_eq!(
            tx.wecom_bridge_write(
                legacy,
                mk_op(BridgeAction::Claim, "bot-ooo", "c-ooo", 5, at - 1_000),
            )
            .await
            .unwrap()
            .payload,
            AckPayload::Error(AckError::Stale)
        );
        tx.commit().await.unwrap();

        // 6) Expiry + ACK-time live re-check + no refresh on retry.
        let exp_op = mk_op(BridgeAction::Claim, "bot-exp", "c-exp", 1, at - 2_000);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(tx.wecom_bridge_write(legacy, exp_op.clone()).await.unwrap().is_ok());
        tx.commit().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE control.wecom_registry SET expires_at=1 WHERE wecom_bot_id='bot-exp'",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        // Replaying the original claim opId after expiry MUST return Expired (not ok).
        assert_eq!(
            tx.wecom_bridge_write(legacy, exp_op).await.unwrap().payload,
            AckPayload::Error(AckError::Expired)
        );
        // Retrying with gen=2 and an expired createdAt MUST return Expired.
        assert_eq!(
            tx.wecom_bridge_write(
                legacy,
                mk_op(BridgeAction::Claim, "bot-exp", "c-exp", 2, at - WINDOW - 1_000),
            )
            .await
            .unwrap()
            .payload,
            AckPayload::Error(AckError::Expired)
        );
        tx.commit().await.unwrap();

        // 7) Bounded receipt pruning preserves live claim_op_id receipts and fences.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(!tx.wecom_prune_receipts(at + 60_000).await.unwrap());
        tx.commit().await.unwrap();
        let old_claim: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM control.wecom_op_receipt WHERE wid=$1 AND op_id=$2)",
        )
        .bind(db.wid)
        .bind(claim_prov_op.op_id)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(!old_claim);
        let kept_live: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM control.wecom_op_receipt WHERE wid=$1 AND op_id=$2)",
        )
        .bind(db.wid)
        .bind(claim_ver_op.op_id)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(kept_live);
        let fence_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.wecom_connector_fence WHERE wid=$1",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(fence_count >= 3);

        // Edge role cannot DELETE connector fence or UPDATE receipts (RBAC).
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(
            sqlx::query("DELETE FROM control.wecom_connector_fence WHERE wid=$1")
                .bind(db.wid)
                .execute(tx.connection())
                .await
                .is_err()
        );
        drop(tx);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let denied = sqlx::query("UPDATE control.wecom_op_receipt SET ok=false WHERE wid=$1")
            .bind(db.wid)
            .execute(tx.connection())
            .await
            .unwrap_err();
        assert_eq!(denied.as_database_error().unwrap().code().as_deref(), Some("42501"));
        drop(tx);

        // 8) Confirmed deletion releases registry rows, preserves fence, and denies late ops.
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO control.users(wid,id,display_name,status,created_at)
                   VALUES(app.current_wid(),'local-owner','Owner','active',1);
                 INSERT INTO control.external_identities(wid,id,user_id,protocol,issuer,subject,status,created_at)
                   VALUES(app.current_wid(),'ext-1','local-owner','native-v1','http://127.0.0.1:9','primary-sub','active',1);
                 INSERT INTO control.identity_provider(wid,id,type,base_url,display_name,external_identity_id,connected,version)
                   VALUES(app.current_wid(),1,'nex-user','http://127.0.0.1:9','Test','ext-1',true,1);
                 INSERT INTO control.identity(wid,issuer,subject,target_wid,verified_at,version)
                   VALUES(app.current_wid(),'http://127.0.0.1:9','legacy-bridge-sub','{legacy}',clock_timestamp(),1);"
            ),
        )
        .await;
        let del = Uuid::new_v4();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.start_identity_effect(&del.to_string(), "delete", &legacy.to_string())
            .await
            .unwrap();
        tx.finish_identity_effect(&del.to_string(), "unknown")
            .await
            .unwrap();
        tx.confirm_deleted(del, legacy, "confirmed-bridge")
            .await
            .unwrap();
        assert!(tx.wecom_release_deleted_account(legacy, del).await.unwrap() >= 2);
        tx.commit().await.unwrap();

        let fence_after_del: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.wecom_connector_fence WHERE wid=$1 AND target_wid=$2",
        )
        .bind(db.wid)
        .bind(legacy)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(fence_after_del >= 3);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(
            tx.wecom_bridge_write(
                legacy,
                mk_op(BridgeAction::Claim, "bot-late", "c-late", 1, at),
            )
            .await
            .unwrap()
            .payload,
            AckPayload::Error(AckError::Denied)
        );
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn wecom_revalidate_ack_chunk_distinguishes_live_permits_from_immutable_receipts() {
    use core_domain::domains::wecom::{
        AckError, AckPayload, BridgeAction, BridgeOp, Inventory, WINDOW, now,
    };
    use std::collections::{BTreeMap, BTreeSet};

    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let primary = Uuid::new_v4();
        let legacy = Uuid::new_v4();
        for (idx, wid) in [primary, legacy].into_iter().enumerate() {
            sqlx::query(
                "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
                 VALUES($1,$2,$2,'core')",
            )
            .bind(wid)
            .bind(format!("reval-ws-{idx}"))
            .execute(&db.admin)
            .await
            .unwrap();
        }
        store
            .write(&ctx, &fence)
            .await
            .unwrap()
            .install_wecom_inventory(
                &BTreeSet::from([primary, legacy]),
                &Inventory {
                    cut_id: db.cut,
                    cut_epoch: 1,
                    accounts: BTreeMap::from([(primary, vec![]), (legacy, vec![])]),
                },
            )
            .await
            .unwrap();

        let at = now();
        let mk_op = |action, bot: &str, conn: &str, generation, created_at| BridgeOp {
            op_id: Uuid::new_v4(),
            action,
            bot_id: bot.into(),
            connector_id: conn.into(),
            generation,
            created_at,
            after: None,
        };

        // 1) Legitimate `claim -> verify` on the same live generation preserves
        //    claim's historical provisional receipt alongside verify's verified receipt.
        let op_claim = mk_op(BridgeAction::Claim, "bot-cv", "conn-cv", 1, at - 5_000);
        let op_verify = mk_op(BridgeAction::Verify, "bot-cv", "conn-cv", 1, at - 5_000);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let res_claim = tx
            .wecom_bridge_write(legacy, op_claim.clone())
            .await
            .unwrap();
        let res_verify = tx
            .wecom_bridge_write(legacy, op_verify.clone())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let reval_cv = store
            .read(&ctx)
            .await
            .unwrap()
            .wecom_revalidate_ack_chunk(legacy, &fence, vec![res_claim.clone(), res_verify.clone()])
            .await
            .unwrap();
        assert_eq!(reval_cv[0], res_claim);
        assert!(matches!(
            reval_cv[0].payload,
            AckPayload::Lease {
                verified: false,
                expires_at: Some(_)
            }
        ));
        assert_eq!(
            reval_cv[1].payload,
            AckPayload::Lease {
                verified: true,
                expires_at: None
            }
        );

        // 2) Same connector/generation: `dial`/`held` succeeded BEFORE `release`,
        //    then `release` committed -> revalidation MUST downgrade `dial` and `held`
        //    to `stale` while preserving `release`'s immutable `ok: true` receipt.
        let op_dial = mk_op(BridgeAction::Dial, "bot-cv", "conn-cv", 1, at - 5_000);
        let op_held = mk_op(BridgeAction::Held, "bot-cv", "conn-cv", 1, at - 5_000);
        let op_release = mk_op(BridgeAction::Release, "bot-cv", "conn-cv", 1, at - 5_000);
        let res_dial = store
            .read(&ctx)
            .await
            .unwrap()
            .wecom_bridge_read(legacy, op_dial)
            .await
            .unwrap();
        let res_held = store
            .read(&ctx)
            .await
            .unwrap()
            .wecom_bridge_read(legacy, op_held)
            .await
            .unwrap();
        assert!(res_dial.is_ok() && res_held.is_ok());
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let res_release = tx.wecom_bridge_write(legacy, op_release).await.unwrap();
        tx.commit().await.unwrap();

        let reval_rel = store
            .read(&ctx)
            .await
            .unwrap()
            .wecom_revalidate_ack_chunk(
                legacy,
                &fence,
                vec![res_dial, res_held, res_claim, res_verify, res_release],
            )
            .await
            .unwrap();
        assert_eq!(reval_rel[0].payload, AckPayload::Error(AckError::Stale));
        assert_eq!(reval_rel[1].payload, AckPayload::Error(AckError::Stale));
        assert_eq!(reval_rel[2].payload, AckPayload::Error(AckError::Stale));
        assert_eq!(reval_rel[3].payload, AckPayload::Error(AckError::Stale));
        assert_eq!(reval_rel[4].payload, AckPayload::Empty);

        // 3) Provisional claim expires before ACK -> downgraded to `expired`.
        let op_exp = mk_op(
            BridgeAction::Claim,
            "bot-exp2",
            "conn-exp2",
            1,
            at - WINDOW + 60_000,
        );
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let res_exp = tx.wecom_bridge_write(legacy, op_exp).await.unwrap();
        tx.commit().await.unwrap();
        assert!(res_exp.is_ok());
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let expired = sqlx::query(
            "UPDATE control.wecom_registry SET expires_at=$2 WHERE wid=$1 AND wecom_bot_id='bot-exp2'",
        )
        .bind(db.wid)
        .bind(at - 1_000)
        .execute(tx.connection())
        .await
        .unwrap();
        assert_eq!(expired.rows_affected(), 1);
        tx.commit().await.unwrap();
        let reval_exp = store
            .read(&ctx)
            .await
            .unwrap()
            .wecom_revalidate_ack_chunk(legacy, &fence, vec![res_exp])
            .await
            .unwrap();
        assert_eq!(reval_exp[0].payload, AckPayload::Error(AckError::Expired));

        // 4) Writer lease loss (`control.authority` taken over by another boot)
        //    MUST fail pre-ACK revalidation with `StaleFence`.
        db.phase("RUST_ACTIVE").await;
        let mut db = db;
        db.permit.revoked = Default::default();
        let successor = db.edge_store().await;
        let next = ctx.claim(&successor, &call()).await.unwrap();
        assert_ne!(next.owner_boot(), fence.owner_boot());
        assert!(next.epoch() > fence.epoch());
        assert!(matches!(store.read(&ctx).await, Err(CoreError::StaleFence)));
        // Only the new owner can open a read snapshot after takeover.
        let mut read = successor.read(&ctx).await.unwrap();
        read.wecom_revalidate_ack_chunk(legacy, &next, vec![])
            .await
            .unwrap();
        let err = read
            .wecom_revalidate_ack_chunk(legacy, &fence, vec![])
            .await
            .unwrap_err();
        assert_eq!(err, CoreError::StaleFence);
    })
    .await;
}

#[tokio::test]
async fn bridge_first_write_serialization_prevents_empty_fence_races_and_op_replay_conflicts() {
    use core_domain::domains::wecom::{AckError, AckPayload, BridgeAction, BridgeOp};
    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let primary = Uuid::new_v4();
        let legacy: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        sqlx::query(
            "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
             VALUES($1,'primary-ser','legacy-ser','public-ser')",
        )
        .bind(primary)
        .execute(&db.admin)
        .await
        .unwrap();
        let manifest = Inventory {
            cut_id: db.cut,
            cut_epoch: 1,
            accounts: [(primary, vec![]), (legacy, vec![])].into(),
        };
        store
            .write(&ctx, &fence)
            .await
            .unwrap()
            .install_wecom_inventory(&[primary, legacy].into(), &manifest)
            .await
            .unwrap();
        let at = now();
        let mk_op = |op_id, action, bot: &str, conn: &str, generation, created_at| BridgeOp {
            op_id,
            action,
            bot_id: bot.into(),
            connector_id: conn.into(),
            generation,
            created_at,
            after: None,
        };
        let run_op = |target, op: BridgeOp| {
            let (store, ctx, fence) = (&store, &ctx, &fence);
            async move {
                let mut tx = store.write(ctx, fence).await?;
                let res = tx.wecom_bridge_write(target, op).await?;
                tx.commit().await?;
                Ok::<_, CoreError>(res)
            }
        };

        // 1) Empty fence: concurrent first `claim(gen=1)` + `release(gen=1)` on same connector.
        let claim1 = mk_op(Uuid::new_v4(), BridgeAction::Claim, "bot-r1", "conn-r1", 1, at);
        let rel1 = mk_op(Uuid::new_v4(), BridgeAction::Release, "bot-r1", "conn-r1", 1, at);
        let (r_claim, r_rel) = tokio::join!(run_op(legacy, claim1), run_op(legacy, rel1));
        let r_claim = r_claim.unwrap();
        let r_rel = r_rel.unwrap();
        assert!(r_rel.is_ok());
        // Either release ran first (claim -> stale) or claim ran first and release cleared it.
        if !r_claim.is_ok() {
            assert_eq!(r_claim.payload, AckPayload::Error(AckError::Stale));
        }
        let live_r1: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.wecom_registry
             WHERE wid=$1 AND target_wid=$2 AND connector_id='conn-r1'",
        )
        .bind(db.wid)
        .bind(legacy)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(live_r1, 0, "first claim+release race must never leave a live row");

        // 2) Empty fence: concurrent first `claim(botA, conn-r2)` + `claim(botB, conn-r2)`.
        let c_a = mk_op(Uuid::new_v4(), BridgeAction::Claim, "bot-r2-a", "conn-r2", 1, at);
        let c_b = mk_op(Uuid::new_v4(), BridgeAction::Claim, "bot-r2-b", "conn-r2", 1, at);
        let (ra, rb) = tokio::join!(run_op(legacy, c_a), run_op(legacy, c_b));
        let ra = ra.unwrap();
        let rb = rb.unwrap();
        assert_ne!(ra.is_ok(), rb.is_ok(), "exactly one bot may win conn-r2");
        let loser = if ra.is_ok() { rb } else { ra };
        assert_eq!(loser.payload, AckPayload::Error(AckError::Mismatch));
        let live_r2: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.wecom_registry
             WHERE wid=$1 AND target_wid=$2 AND connector_id='conn-r2'",
        )
        .bind(db.wid)
        .bind(legacy)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(live_r2, 1);

        // 3) Concurrent replay of the SAME opId: identical params -> idempotent single receipt;
        //    mutated params with DIFFERENT connector_id -> deterministic Conflict without
        //    touching the second connector.
        let same_id = Uuid::new_v4();
        let op_same = mk_op(same_id, BridgeAction::Claim, "bot-r3", "conn-r3", 1, at - 5_000);
        let (s1, s2) = tokio::join!(run_op(legacy, op_same.clone()), run_op(legacy, op_same));
        let s1 = s1.unwrap();
        let s2 = s2.unwrap();
        assert!(s1.is_ok() && s2.is_ok());
        assert_eq!(s1.payload, s2.payload);

        let tamper_id = Uuid::new_v4();
        let good_op = mk_op(tamper_id, BridgeAction::Claim, "bot-r4a", "conn-r4a", 1, at);
        let bad_op = mk_op(tamper_id, BridgeAction::Claim, "bot-r4b", "conn-r4b", 1, at);
        let (t1, t2) = tokio::join!(run_op(legacy, good_op), run_op(legacy, bad_op));
        let t1 = t1.unwrap();
        let t2 = t2.unwrap();
        assert_ne!(t1.is_ok(), t2.is_ok());
        let bad_res = if t1.is_ok() { t2 } else { t1 };
        assert_eq!(bad_res.payload, AckPayload::Error(AckError::Conflict));
        let untouched_conn = if bad_res.op.connector_id == "conn-r4b" {
            "conn-r4b"
        } else {
            "conn-r4a"
        };
        let untouched_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.wecom_connector_fence
             WHERE wid=$1 AND target_wid=$2 AND connector_id=$3",
        )
        .bind(db.wid)
        .bind(legacy)
        .bind(untouched_conn)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(untouched_count, 0, "tampered opId must not touch the other connector");

        // 4) Two different connectors racing on the same new BotID -> unique constraint + recheck
        //    gives deterministic Conflict (never raw 23505).
        let x1 = mk_op(Uuid::new_v4(), BridgeAction::Claim, "bot-shared", "conn-x1", 1, at);
        let x2 = mk_op(Uuid::new_v4(), BridgeAction::Claim, "bot-shared", "conn-x2", 1, at);
        let (rx1, rx2) = tokio::join!(run_op(legacy, x1), run_op(legacy, x2));
        let rx1 = rx1.unwrap();
        let rx2 = rx2.unwrap();
        assert_ne!(rx1.is_ok(), rx2.is_ok());
        let x_loser = if rx1.is_ok() { rx2 } else { rx1 };
        assert_eq!(x_loser.payload, AckPayload::Error(AckError::Conflict));

        // 5) W gen=0 and N gen=1 interleaving on the same BotID (and same connector).
        let w_claim = async {
            let mut tx = store.write(&ctx, &fence).await?;
            tx.wecom_registry(primary, "claim", "bot-wn", "conn-wn-w")
                .await?;
            tx.commit().await?;
            Ok::<_, CoreError>(())
        };
        let n_claim = run_op(
            legacy,
            mk_op(Uuid::new_v4(), BridgeAction::Claim, "bot-wn", "conn-wn-n", 1, at),
        );
        let (rw, rn) = tokio::join!(w_claim, n_claim);
        let rn = rn.unwrap();
        match rw {
            Ok(()) => assert_eq!(rn.payload, AckPayload::Error(AckError::Conflict)),
            Err(err) => {
                assert!(rn.is_ok());
                assert_eq!(err, invalid(DUPLICATE));
            }
        }

        // 6) Waiting on lock past expiry rejects via post-lock fresh clock_timestamp().
        let mut holder = store.write(&ctx, &fence).await.unwrap();
        holder
            .lock_wecom_conn(db.cut, 1, legacy, "conn-wait-exp")
            .await
            .unwrap();
        let almost_expired_created = now() - WINDOW + 80;
        let waiter_op = mk_op(
            Uuid::new_v4(),
            BridgeAction::Claim,
            "bot-wait-exp",
            "conn-wait-exp",
            1,
            almost_expired_created,
        );
        let waiter = tokio::spawn({
            let store = store.clone();
            let ctx = ctx.clone();
            let fence = fence.clone();
            async move {
                let mut tx = store.write(&ctx, &fence).await?;
                let res = tx.wecom_bridge_write(legacy, waiter_op).await?;
                tx.commit().await?;
                Ok::<_, CoreError>(res)
            }
        });
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        holder.commit().await.unwrap();
        let waiter_res = waiter.await.unwrap().unwrap();
        assert_eq!(waiter_res.payload, AckPayload::Error(AckError::Expired));

        // 7) True lock timeout (>200ms) returns CoreError::Busy and rolls back cleanly.
        let mut blocker = store.write(&ctx, &fence).await.unwrap();
        blocker
            .lock_wecom_conn(db.cut, 1, legacy, "conn-timeout")
            .await
            .unwrap();
        let timed_out = run_op(
            legacy,
            mk_op(
                Uuid::new_v4(),
                BridgeAction::Claim,
                "bot-timeout",
                "conn-timeout",
                1,
                now(),
            ),
        )
        .await;
        assert_eq!(timed_out, Err(CoreError::Busy));
        blocker.commit().await.unwrap();
        let leaked_rows: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.wecom_registry WHERE wid=$1 AND wecom_bot_id='bot-timeout'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(leaked_rows, 0);

        // 8) 0684 trigger & CHECK invariants: immutable wecom_bot_id / provisional_expires_at /
        //    composite key and zero-gen cannot carry positive-gen active_claim_op_id.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        for sql in [
            "UPDATE control.wecom_connector_fence SET wecom_bot_id='tampered' WHERE wid=$1 AND connector_id='conn-r3'",
            "UPDATE control.wecom_connector_fence SET provisional_expires_at=9999999999999 WHERE wid=$1 AND connector_id='conn-r3'",
            "UPDATE control.wecom_connector_fence SET connector_id='conn-renamed' WHERE wid=$1 AND connector_id='conn-r3'",
        ] {
            let err = sqlx::query(sql)
                .bind(db.wid)
                .execute(tx.connection())
                .await
                .map_err(db_error)
                .unwrap_err();
            assert_eq!(err, CoreError::Forbidden, "immutable fence check failed: {sql}");
            tx = store.write(&ctx, &fence).await.unwrap();
        }
        let zero_gen_active_err = sqlx::query(
            "INSERT INTO control.wecom_connector_fence
                (wid,cut_id,cut_epoch,target_wid,connector_id,wecom_bot_id,provisional_expires_at,max_generation,released_generation,active_claim_op_id,updated_at)
             VALUES($1,$2,1,$3,'conn-bad-zero','bot-bad-zero',100,0,0,$4,1)",
        )
        .bind(db.wid)
        .bind(db.cut)
        .bind(legacy)
        .bind(Uuid::new_v4())
        .execute(tx.connection())
        .await;
        assert!(zero_gen_active_err.is_err());

        // 9) Post-lock StaleFence check: lease stolen while waiting on L2 lock aborts write.
        let mut stale_holder = store.write(&ctx, &fence).await.unwrap();
        stale_holder
            .lock_wecom_conn(db.cut, 1, legacy, "conn-stale-wait")
            .await
            .unwrap();
        let stale_waiter = tokio::spawn({
            let store = store.clone();
            let ctx = ctx.clone();
            let fence = fence.clone();
            async move {
                let mut tx = store.write(&ctx, &fence).await?;
                let res = tx
                    .wecom_bridge_write(
                        legacy,
                        mk_op(
                            Uuid::new_v4(),
                            BridgeAction::Claim,
                            "bot-stale-wait",
                            "conn-stale-wait",
                            1,
                            now(),
                        ),
                    )
                    .await?;
                tx.commit().await?;
                Ok::<_, CoreError>(res)
            }
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        sqlx::query(
            "UPDATE control.authority SET owner_boot=gen_random_uuid(), epoch=epoch+1 WHERE wid=$1",
        )
        .bind(db.wid)
        .execute(&db.admin)
        .await
        .unwrap();
        drop(stale_holder);
        assert_eq!(stale_waiter.await.unwrap(), Err(CoreError::StaleFence));
    })
    .await;
}

#[tokio::test]
async fn bridge_wrong_bot_mismatch_and_strict_held_generation_cleanup() {
    use core_domain::domains::wecom::{AckError, AckPayload, AckResult, BridgeAction, BridgeOp};
    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let primary = Uuid::new_v4();
        let legacy: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        sqlx::query(
            "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
             VALUES($1,'primary-gen','legacy-gen','public-gen')",
        )
        .bind(primary)
        .execute(&db.admin)
        .await
        .unwrap();
        let at = now();
        let manifest = Inventory {
            cut_id: db.cut,
            cut_epoch: 1,
            accounts: [
                (
                    primary,
                    vec![Registration {
                        bot: "bot-other-owner".into(),
                        connector: "conn-p-owner".into(),
                        created_at: 1,
                        verified: true,
                    }],
                ),
                (
                    legacy,
                    vec![
                        Registration {
                            bot: "bot-g0-ver".into(),
                            connector: "conn-g0-ver".into(),
                            created_at: 1,
                            verified: true,
                        },
                        Registration {
                            bot: "bot-g0-rel".into(),
                            connector: "conn-g0-rel".into(),
                            created_at: at - 5_000,
                            verified: false,
                        },
                        Registration {
                            bot: "bot-g0-take".into(),
                            connector: "conn-g0-take".into(),
                            created_at: 1,
                            verified: true,
                        },
                    ],
                ),
            ]
            .into(),
        };
        store
            .write(&ctx, &fence)
            .await
            .unwrap()
            .install_wecom_inventory(&[primary, legacy].into(), &manifest)
            .await
            .unwrap();
        let mk_op = |action, bot: &str, conn: &str, generation, created_at| BridgeOp {
            op_id: Uuid::new_v4(),
            action,
            bot_id: bot.into(),
            connector_id: conn.into(),
            generation,
            created_at,
            after: None,
        };
        let write_op = |op: BridgeOp| {
            let (store, ctx, fence) = (&store, &ctx, &fence);
            async move {
                let mut tx = store.write(ctx, fence).await.unwrap();
                let res = tx.wecom_bridge_write(legacy, op).await.unwrap();
                tx.commit().await.unwrap();
                res
            }
        };
        let read_op = |op: BridgeOp| {
            let (store, ctx) = (&store, &ctx);
            async move {
                store
                    .read(ctx)
                    .await
                    .unwrap()
                    .wecom_bridge_read(legacy, op)
                    .await
                    .unwrap()
            }
        };

        // 1) Live positive-gen holder (`bot-real@conn-real, gen=1` verified).
        let claim1 = mk_op(BridgeAction::Claim, "bot-real", "conn-real", 1, at - 2_000);
        assert!(write_op(claim1.clone()).await.is_ok());
        assert!(
            write_op(mk_op(BridgeAction::Verify, "bot-real", "conn-real", 1, at - 2_000))
                .await
                .is_ok()
        );

        // Wrong-BotID write ops MUST return Mismatch and leave registry + fence + active_claim_op_id intact.
        for wrong in [
            mk_op(BridgeAction::Cancel, "bot-wrong", "conn-real", 1, at),
            mk_op(BridgeAction::Cancel, "bot-wrong", "conn-real", 2, at),
            mk_op(BridgeAction::Release, "bot-wrong", "conn-real", 1, at),
            mk_op(BridgeAction::Release, "bot-wrong", "conn-real", 2, at),
            mk_op(BridgeAction::Verify, "bot-wrong", "conn-real", 1, at),
            mk_op(BridgeAction::Claim, "bot-wrong", "conn-real", 2, at),
        ] {
            let res = write_op(wrong.clone()).await;
            assert_eq!(res.payload, AckPayload::Error(AckError::Mismatch));
            // Failed receipt was recorded and replays deterministically as Mismatch.
            assert_eq!(
                write_op(wrong).await.payload,
                AckPayload::Error(AckError::Mismatch)
            );
        }
        // Wrong-BotID read ops and chunk revalidation MUST also return Mismatch.
        for wrong_read in [
            mk_op(BridgeAction::Available, "bot-wrong", "conn-real", 1, at),
            mk_op(BridgeAction::Held, "bot-wrong", "conn-real", 1, at),
            mk_op(BridgeAction::Dial, "bot-wrong", "conn-real", 1, at),
        ] {
            assert_eq!(
                read_op(wrong_read).await.payload,
                AckPayload::Error(AckError::Mismatch)
            );
        }
        let fake_wrong_claim = AckResult::ok_lease(
            mk_op(BridgeAction::Claim, "bot-wrong", "conn-real", 1, at),
            false,
            Some(at + WINDOW),
        );
        let reval_wrong = store
            .read(&ctx)
            .await
            .unwrap()
            .wecom_revalidate_ack_chunk(legacy, &fence, vec![fake_wrong_claim])
            .await
            .unwrap();
        assert_eq!(reval_wrong[0].payload, AckPayload::Error(AckError::Mismatch));

        // Verify real holder's fence, pointer, and live verified lease are completely untouched.
        let (f_bot, f_max, f_rel, f_active): (String, i64, i64, Option<Uuid>) = sqlx::query_as(
            "SELECT wecom_bot_id, max_generation, released_generation, active_claim_op_id
             FROM control.wecom_connector_fence
             WHERE wid=$1 AND target_wid=$2 AND connector_id='conn-real'",
        )
        .bind(db.wid)
        .bind(legacy)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(f_bot, "bot-real");
        assert_eq!((f_max, f_rel, f_active), (1, 0, Some(claim1.op_id)));
        assert!(
            read_op(mk_op(BridgeAction::Held, "bot-real", "conn-real", 1, at))
                .await
                .is_ok()
        );

        // 2) Same-entity positive-gen strict cleanup:
        //    - matching-gen cancel on verified = ok_empty with ZERO fence/pointer/row change
        //    - higher-gen cancel/release (gen=2 > held gen=1) = Mismatch with ZERO change
        assert_eq!(
            write_op(mk_op(BridgeAction::Cancel, "bot-real", "conn-real", 1, at))
                .await
                .payload,
            AckPayload::Empty
        );
        for hi_action in [BridgeAction::Cancel, BridgeAction::Release] {
            assert_eq!(
                write_op(mk_op(hi_action, "bot-real", "conn-real", 2, at))
                    .await
                    .payload,
                AckPayload::Error(AckError::Mismatch)
            );
        }
        let (f_max2, f_rel2, f_active2): (i64, i64, Option<Uuid>) = sqlx::query_as(
            "SELECT max_generation, released_generation, active_claim_op_id
             FROM control.wecom_connector_fence
             WHERE wid=$1 AND target_wid=$2 AND connector_id='conn-real'",
        )
        .bind(db.wid)
        .bind(legacy)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!((f_max2, f_rel2, f_active2), (1, 0, Some(claim1.op_id)));

        // Advance to gen=2 -> lower-gen (gen=1) release/cancel = Stale, matching gen=2 release succeeds.
        assert!(
            write_op(mk_op(BridgeAction::Claim, "bot-real", "conn-real", 2, at))
                .await
                .is_ok()
        );
        for lo_action in [BridgeAction::Cancel, BridgeAction::Release] {
            assert_eq!(
                write_op(mk_op(lo_action, "bot-real", "conn-real", 1, at))
                    .await
                    .payload,
                AckPayload::Error(AckError::Stale)
            );
        }
        assert_eq!(
            write_op(mk_op(BridgeAction::Release, "bot-real", "conn-real", 2, at))
                .await
                .payload,
            AckPayload::Empty
        );
        let real_left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.wecom_registry WHERE wid=$1 AND wecom_bot_id='bot-real'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(real_left, 0);

        // 3) Cutover gen=0 rows:
        //    - Wrong bot -> Mismatch (zero change)
        //    - Arbitrary high gen (gen=2) -> Mismatch (cannot clear gen=0 by higher number)
        //    - Fixed wire gen=1 cancel on verified gen=0 -> ok_empty, row untouched
        //    - Fixed wire gen=1 release on gen=0 -> succeeds and sets max=released=1
        //    - First N takeover (claim gen=1) on gen=0 -> succeeds (not mis-killed by zero-gen fence)
        assert_eq!(
            write_op(mk_op(BridgeAction::Release, "bot-wrong", "conn-g0-ver", 1, 1))
                .await
                .payload,
            AckPayload::Error(AckError::Mismatch)
        );
        for high_g0 in [
            mk_op(BridgeAction::Release, "bot-g0-ver", "conn-g0-ver", 2, 1),
            mk_op(BridgeAction::Cancel, "bot-g0-rel", "conn-g0-rel", 2, at - 5_000),
            mk_op(BridgeAction::Release, "bot-g0-rel", "conn-g0-rel", 3, at - 5_000),
        ] {
            assert_eq!(
                write_op(high_g0).await.payload,
                AckPayload::Error(AckError::Mismatch)
            );
        }
        assert_eq!(
            write_op(mk_op(BridgeAction::Cancel, "bot-g0-ver", "conn-g0-ver", 1, 1))
                .await
                .payload,
            AckPayload::Empty
        );
        // Verified gen=0 row MUST still exist at generation=0.
        let g0_ver_gen: i64 = sqlx::query_scalar(
            "SELECT generation FROM control.wecom_registry WHERE wid=$1 AND wecom_bot_id='bot-g0-ver'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(g0_ver_gen, 0);

        assert_eq!(
            write_op(mk_op(BridgeAction::Release, "bot-g0-rel", "conn-g0-rel", 1, at - 5_000))
                .await
                .payload,
            AckPayload::Empty
        );
        assert!(
            write_op(mk_op(BridgeAction::Claim, "bot-g0-take", "conn-g0-take", 1, 1))
                .await
                .is_ok()
        );

        // 4) Path N3: releasing a dead/absent connector for `bot-other-owner` sets legacy's
        //    anti-late-claim fence WITHOUT disturbing primary's live ownership of `bot-other-owner`.
        assert_eq!(
            write_op(mk_op(BridgeAction::Release, "bot-other-owner", "conn-n3-dead", 4, at))
                .await
                .payload,
            AckPayload::Empty
        );
        let owner_still_primary: Uuid = sqlx::query_scalar(
            "SELECT target_wid FROM control.wecom_registry WHERE wid=$1 AND wecom_bot_id='bot-other-owner'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(owner_still_primary, primary);
        assert_eq!(
            write_op(mk_op(BridgeAction::Claim, "bot-other-owner", "conn-n3-dead", 4, at))
                .await
                .payload,
            AckPayload::Error(AckError::Stale)
        );
    })
    .await;
}

#[tokio::test]
async fn permanent_entity_deadline_pins_expiry_across_sweep_cutover_takeover_and_verified_null() {
    use core_domain::domains::wecom::{AckError, AckPayload, BridgeAction, BridgeOp};
    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let primary = Uuid::new_v4();
        let legacy: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        sqlx::query(
            "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
             VALUES($1,'primary-exp','legacy-exp','public-exp')",
        )
        .bind(primary)
        .execute(&db.admin)
        .await
        .unwrap();
        let at = now();
        let manifest = Inventory {
            cut_id: db.cut,
            cut_epoch: 1,
            accounts: [
                (
                    primary,
                    vec![
                        // Already-expired provisional on W (skipped from registry, pinned on fence).
                        Registration {
                            bot: "bot-w-cut-exp".into(),
                            connector: "conn-w-cut-exp".into(),
                            created_at: at - WINDOW,
                            verified: false,
                        },
                        // Near-expiry provisional on W whose real deadline will pass shortly.
                        Registration {
                            bot: "bot-w-real-exp".into(),
                            connector: "conn-w-real-exp".into(),
                            created_at: at - WINDOW + 90,
                            verified: false,
                        },
                        // Verified cutover import on W (`provisional_expires_at = NULL`).
                        Registration {
                            bot: "bot-w-ver-null".into(),
                            connector: "conn-w-ver-null".into(),
                            created_at: 1,
                            verified: true,
                        },
                    ],
                ),
                (
                    legacy,
                    vec![
                        // Already-expired provisional on N (skipped from registry, pinned on fence).
                        Registration {
                            bot: "bot-n-cut-exp".into(),
                            connector: "conn-n-cut-exp".into(),
                            created_at: at - WINDOW,
                            verified: false,
                        },
                        // Near-expiry provisional on N whose real deadline will pass shortly.
                        Registration {
                            bot: "bot-n-real-exp".into(),
                            connector: "conn-n-real-exp".into(),
                            created_at: at - WINDOW + 90,
                            verified: false,
                        },
                        // Verified cutover import on N (`provisional_expires_at = NULL`).
                        Registration {
                            bot: "bot-n-ver-null".into(),
                            connector: "conn-n-ver-null".into(),
                            created_at: 1,
                            verified: true,
                        },
                    ],
                ),
            ]
            .into(),
        };
        store
            .write(&ctx, &fence)
            .await
            .unwrap()
            .install_wecom_inventory(&[primary, legacy].into(), &manifest)
            .await
            .unwrap();

        let mk_op = |action, bot: &str, conn: &str, generation, created_at| BridgeOp {
            op_id: Uuid::new_v4(),
            action,
            bot_id: bot.into(),
            connector_id: conn.into(),
            generation,
            created_at,
            after: None,
        };
        let n_write = |op: BridgeOp| {
            let (store, ctx, fence) = (&store, &ctx, &fence);
            async move {
                let mut tx = store.write(ctx, fence).await.unwrap();
                let res = tx.wecom_bridge_write(legacy, op).await.unwrap();
                tx.commit().await.unwrap();
                res
            }
        };
        let w_reg = |target, action: &'static str, bot: &'static str, conn: &'static str| {
            let (store, ctx, fence) = (&store, &ctx, &fence);
            async move {
                let mut tx = store.write(ctx, fence).await?;
                tx.wecom_registry(target, action, bot, conn).await?;
                tx.commit().await?;
                Ok::<_, CoreError>(())
            }
        };

        // 1) Cutover-skipped expired entities: NOT in wecom_registry, permanently pinned in fence.
        for bot in ["bot-w-cut-exp", "bot-n-cut-exp"] {
            let in_reg: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM control.wecom_registry WHERE wid=$1 AND wecom_bot_id=$2",
            )
            .bind(db.wid)
            .bind(bot)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(in_reg, 0);
        }
        assert_eq!(
            w_reg(primary, "available", "bot-w-cut-exp", "conn-w-cut-exp").await,
            Err(expired())
        );
        assert_eq!(
            w_reg(primary, "claim", "bot-w-cut-exp", "conn-w-cut-exp").await,
            Err(expired())
        );
        assert_eq!(
            n_write(mk_op(
                BridgeAction::Claim,
                "bot-n-cut-exp",
                "conn-n-cut-exp",
                1,
                now(),
            ))
            .await
            .payload,
            AckPayload::Error(AckError::Expired)
        );
        // Legitimate new entities for those BotIDs succeed independently.
        w_reg(primary, "claim", "bot-w-cut-exp", "conn-w-cut-new")
            .await
            .unwrap();
        assert!(
            n_write(mk_op(
                BridgeAction::Claim,
                "bot-n-cut-exp",
                "conn-n-cut-new",
                1,
                now(),
            ))
            .await
            .is_ok()
        );

        // 2) Valid N first claim arriving already expired (`created_at + WINDOW <= at`) MUST
        //    persist its pinned deadline fact so gen=2 with fresh createdAt cannot revive it.
        let first_exp_at = now() - WINDOW;
        assert_eq!(
            n_write(mk_op(
                BridgeAction::Claim,
                "bot-n-first-exp",
                "conn-n-first-exp",
                1,
                first_exp_at,
            ))
            .await
            .payload,
            AckPayload::Error(AckError::Expired)
        );
        assert_eq!(
            n_write(mk_op(
                BridgeAction::Claim,
                "bot-n-first-exp",
                "conn-n-first-exp",
                2,
                now(),
            ))
            .await
            .payload,
            AckPayload::Error(AckError::Expired)
        );

        // 3) Within original window, N re-claim (gen=1 -> gen=2) preserves original deadline without extending.
        let win_created = now() - 20_000;
        let first_win = n_write(mk_op(
            BridgeAction::Claim,
            "bot-n-win",
            "conn-n-win",
            1,
            win_created,
        ))
        .await;
        let AckPayload::Lease {
            verified: false,
            expires_at: Some(orig_exp),
        } = first_win.payload
        else {
            panic!("expected provisional lease");
        };
        let second_win = n_write(mk_op(
            BridgeAction::Claim,
            "bot-n-win",
            "conn-n-win",
            2,
            now(),
        ))
        .await;
        assert_eq!(
            second_win.payload,
            AckPayload::Lease {
                verified: false,
                expires_at: Some(orig_exp),
            }
        );

        // 4) Real deadline expiry (without manual expires_at=1): wait past the real deadline,
        //    verify rejection BEFORE sweep, AFTER wecom_expire sweep, AND AFTER another account
        //    legitimately takes over and releases the BotID.
        tokio::time::sleep(std::time::Duration::from_millis(140)).await;
        // Before sweep:
        assert_eq!(
            w_reg(primary, "available", "bot-w-real-exp", "conn-w-real-exp").await,
            Err(expired())
        );
        assert_eq!(
            w_reg(primary, "claim", "bot-w-real-exp", "conn-w-real-exp").await,
            Err(expired())
        );
        assert_eq!(
            n_write(mk_op(
                BridgeAction::Claim,
                "bot-n-real-exp",
                "conn-n-real-exp",
                1,
                now(),
            ))
            .await
            .payload,
            AckPayload::Error(AckError::Expired)
        );
        // Sweep expired rows via wecom_expire:
        let mut sweep_tx = store.write(&ctx, &fence).await.unwrap();
        sweep_tx.wecom_expire().await.unwrap();
        sweep_tx.commit().await.unwrap();
        // After sweep: original expired entities STILL rejected.
        assert_eq!(
            w_reg(primary, "claim", "bot-w-real-exp", "conn-w-real-exp").await,
            Err(expired())
        );
        assert_eq!(
            n_write(mk_op(
                BridgeAction::Claim,
                "bot-n-real-exp",
                "conn-n-real-exp",
                2,
                now(),
            ))
            .await
            .payload,
            AckPayload::Error(AckError::Expired)
        );
        // Another account legitimately claims `bot-n-real-exp` and then releases it ->
        // original expired entity STILL cannot revive!
        w_reg(primary, "claim", "bot-n-real-exp", "conn-takeover-w")
            .await
            .unwrap();
        w_reg(primary, "release", "bot-n-real-exp", "conn-takeover-w")
            .await
            .unwrap();
        assert_eq!(
            n_write(mk_op(
                BridgeAction::Claim,
                "bot-n-real-exp",
                "conn-n-real-exp",
                3,
                now(),
            ))
            .await
            .payload,
            AckPayload::Error(AckError::Expired)
        );

        // 5) Verified cutover imports (`provisional_expires_at = NULL`): once released (no live row),
        //    they CANNOT be treated as a fresh provisional lease or permanent proof!
        w_reg(primary, "release", "bot-w-ver-null", "conn-w-ver-null")
            .await
            .unwrap();
        assert_eq!(
            w_reg(primary, "available", "bot-w-ver-null", "conn-w-ver-null").await,
            Err(expired())
        );
        assert_eq!(
            w_reg(primary, "claim", "bot-w-ver-null", "conn-w-ver-null").await,
            Err(expired())
        );
        assert_eq!(
            n_write(mk_op(
                BridgeAction::Release,
                "bot-n-ver-null",
                "conn-n-ver-null",
                1,
                1,
            ))
            .await
            .payload,
            AckPayload::Empty
        );
        assert_eq!(
            n_write(mk_op(
                BridgeAction::Claim,
                "bot-n-ver-null",
                "conn-n-ver-null",
                2,
                now(),
            ))
            .await
            .payload,
            AckPayload::Error(AckError::Stale)
        );
    })
    .await;
}

#[tokio::test]
async fn wecom_state_preserves_expired_error_and_allows_disable_delete() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = chat::context(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let key = WorkspaceCipher::from_root(&[7u8; 32], None).unwrap();
        let secret = key.encrypt("synthetic").unwrap();
        let seed = format!(
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
             INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
             INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name)
               VALUES(app.current_wid(),'b-exp','personal','local-owner','active','Bot');
             INSERT INTO app.personal_connectors(wid,id,workspace_id,owner_user_id,kind,name,enabled,version,url,transport,created_at)
               VALUES(app.current_wid(),'c-exp-ui','personal','local-owner','wecom','WeCom',1,1,'{ENDPOINT}','http',1);
             INSERT INTO app.personal_wecom_apps(wid,connector_id,wecom_bot_id,bot_secret,bot_id,connection,error,created_at)
               VALUES(app.current_wid(),'c-exp-ui','bot-exp-ui','{secret}','b-exp','error','{EXPIRED}',1);"
        );
        db.seed(&store, &ctx, &fence, &seed).await;
        let state_view = store
            .read(&ctx)
            .await
            .unwrap()
            .wecom_state(&key)
            .await
            .unwrap();
        assert_eq!(state_view["apps"][0]["error"], EXPIRED);

        // Disabling an expired connector locally succeeds without hitting G registry.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.wecom_disable(
            "c-exp-ui",
            &json!({"id":"c-exp-ui","version":1,"enabled":false}),
            &key,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let after_disable = store
            .read(&ctx)
            .await
            .unwrap()
            .wecom_app("c-exp-ui")
            .await
            .unwrap();
        assert_eq!(after_disable["enabled"], false);
        assert_eq!(after_disable["connection"], "disabled");

        // Deleting an expired connector locally succeeds and queues durable release.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.wecom_change(
            "delete",
            "c-exp-ui",
            &json!({"id":"c-exp-ui","version":after_disable["version"]}),
            &key,
            &chat::Chat,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_app("c-exp-ui")
                .await
                .is_err()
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

        let row = store
            .read(&ctx)
            .await
            .unwrap()
            .wecom_app("c")
            .await
            .unwrap();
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

        // A late publication on the forgotten task cannot enter the queue.
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id,task_id)
             VALUES(app.current_wid(),'ans_forget_late','personal','b','local-owner',90,'assistant','message','answer:f2','PRIVATE',90,'conv','t_forget')",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.queue_wecom_answer("ans_forget_late", "t_forget", false)
            .await
            .unwrap();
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

#[tokio::test]
async fn ancestor_forget_dequeues_descendants_and_delivery_check_preserves_transient_failures() {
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
        INSERT INTO app.conversations(wid,id,workspace_id,owner_user_id,bot_id,title,status,created_at)
          VALUES(app.current_wid(),'conv_root','personal','local-owner','b','root','open',1),
                (app.current_wid(),'conv_job','personal','local-owner','b','job','open',2),
                (app.current_wid(),'conv_a2a','personal','local-owner','b','a2a','open',3),
                (app.current_wid(),'conv_keep','personal','local-owner','b','keep','open',4);
        INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at,workspace_id)
          VALUES(app.current_wid(),'t_root','b','local-owner','conv_root','succeeded',1,50,2,'personal'),
                (app.current_wid(),'t_job','b','local-owner','conv_job','succeeded',3,50,4,'personal'),
                (app.current_wid(),'t_a2a','b','local-owner','conv_a2a','running',5,50,NULL,'personal'),
                (app.current_wid(),'t_keep','b','local-owner','conv_keep','succeeded',6,50,7,'personal');
        INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,origin_task_id,title,brief_json,source_key,created_at)
          VALUES(app.current_wid(),'job1','b','conv_job','t_root','bg','{}','job:1',3);
        INSERT INTO app.a2a_messages(wid,id,call_id,parent_task_id,sender_bot_id,receiver_bot_id,child_conversation_id,child_task_id,root_task_id,depth,status,payload,created_at)
          VALUES(app.current_wid(),'a2a1','a2a_call','t_root','b','b','conv_a2a','t_a2a','t_root',1,'running','{}',5);
        INSERT INTO app.personal_connectors(wid,id,workspace_id,owner_user_id,kind,name,enabled,version,url,transport,created_at)
          VALUES(app.current_wid(),'c','personal','local-owner','wecom','test',1,1,'wss://example.test','http',1);
        INSERT INTO app.personal_wecom_apps(wid,connector_id,wecom_bot_id,bot_secret,bot_id,connection,created_at,owner_userid)
          VALUES(app.current_wid(),'c','w','fixture','b','connected',1,'u');
        INSERT INTO app.personal_wecom_task_origins(wid,task_id,connector_id,bot_id,receiver_generation,chat_id,chat_type,sender_userid)
          VALUES(app.current_wid(),'t_root','c','b',1,'u','single','u'),
                (app.current_wid(),'t_keep','c','b',1,'u','single','u');
        INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
          VALUES(app.current_wid(),'run1','t_job','personal','local-owner','conv_job','b','run1',1,'worker','model',1,'m','active',1);
        INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,authorization_snapshot_json,created_at)
          VALUES(app.current_wid(),'call_job','t_job','run1','personal','local-owner','conv_job','b','run1','e1','p1','run','1','device','d','{}','{}',repeat('a',64),'awaiting_approval','{}',1),
                (app.current_wid(),'call_a2a','t_a2a','run1','personal','local-owner','conv_a2a','b','run1','e2','p2','run','1','device','d','{}','{}',repeat('b',64),'awaiting_approval','{}',2),
                (app.current_wid(),'call_keep','t_keep','run1','personal','local-owner','conv_keep','b','run1','e3','p3','run','1','device','d','{}','{}',repeat('c',64),'awaiting_approval','{}',3),
                (app.current_wid(),'call_exp','t_keep','run1','personal','local-owner','conv_keep','b','run1','e4','p4','run','1','device','d','{}','{}',repeat('d',64),'awaiting_approval','{}',4);
        INSERT INTO app.approvals(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,status,created_at,expires_at)
          VALUES(app.current_wid(),'appr_job','call_job','personal','local-owner',repeat('a',64),1,'pending',1,9000000000000),
                (app.current_wid(),'appr_a2a','call_a2a','personal','local-owner',repeat('b',64),1,'pending',2,9000000000000),
                (app.current_wid(),'appr_keep','call_keep','personal','local-owner',repeat('c',64),1,'pending',3,9000000000000),
                (app.current_wid(),'appr_exp','call_exp','personal','local-owner',repeat('d',64),1,'pending',4,1);
        INSERT INTO app.approval_reviews
          VALUES(app.current_wid(),'rev_keep','NexBot','appr_keep',decode('00','hex'),1,1,9000000000000);
        INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id,task_id)
          VALUES(app.current_wid(),'ans_job','personal','b','local-owner',1,'assistant','result','job-report:rep1','JOB_SECRET',10,'conv_job','t_job'),
                (app.current_wid(),'ans_keep','personal','b','local-owner',2,'assistant','message','answer:k1','LIVE_TEXT',11,'conv_keep','t_keep');
        INSERT INTO app.agent_job_reports(wid,id,job_id,task_id,state,summary,automatic,message_id,created_at)
          VALUES(app.current_wid(),'rep1','job1','t_job','ready','ok',1,'ans_job',10);
        INSERT INTO app.personal_wecom_outbound(wid,source_key,wecom_bot_id,chat_id,answer_id,created_at,state,retry_at,receiver_generation)
          VALUES(app.current_wid(),'answer:ans_keep','w','u','ans_keep',11,'retry',0,1);";
        db.seed(&store, &ctx, &fence, seed).await;

        let row = store
            .read(&ctx)
            .await
            .unwrap()
            .wecom_app("c")
            .await
            .unwrap();
        let r = Receiver::from_row(&row).unwrap();
        let vault = core_domain::domains::vault::VaultKey::from_root(&[7; 32], None).unwrap();

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.queue_wecom_answer("ans_job", "t_job", true)
            .await
            .unwrap();
        tx.queue_wecom_answer("ans_keep", "t_keep", false)
            .await
            .unwrap();
        tx.queue_wecom_approval("appr_job", "call_job")
            .await
            .unwrap();
        tx.queue_wecom_approval("appr_a2a", "call_a2a")
            .await
            .unwrap();
        tx.queue_wecom_approval("appr_keep", "call_keep")
            .await
            .unwrap();
        tx.queue_wecom_approval("appr_exp", "call_exp")
            .await
            .unwrap();
        tx.commit().await.unwrap();

        // Forgetting the ancestor origin task immediately dequeues descendant
        // job-report answers and job/A2A approvals via wecom_dequeue_forgotten.
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.memory_forgotten_tasks(wid,task_id) VALUES(app.current_wid(),'t_root')",
        )
        .await;
        let remaining: Vec<(String, String)> =
            sqlx::query_as("SELECT kind,id FROM app.wecom_queue WHERE wid=$1 ORDER BY kind,id")
                .bind(db.wid)
                .fetch_all(&db.admin)
                .await
                .unwrap();
        assert_eq!(
            remaining,
            [
                ("answer".into(), "ans_keep".into()),
                ("approval".into(), "appr_exp".into()),
                ("approval".into(), "appr_keep".into()),
            ]
        );

        // Simulate concurrent enqueue committing after ancestor forget:
        // stale rows stay visible to scanners, wecom_check_delivery marks them
        // PermanentInvalid, and wecom_dequeue_invalid removes only them.
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.wecom_queue(wid,kind,id,connector_id,generation,created_at,position)
             VALUES(app.current_wid(),'answer','ans_job','c',1,10,1),
                   (app.current_wid(),'approval','appr_job','c',1,1,1)",
        )
        .await;
        let answers = store
            .read(&ctx)
            .await
            .unwrap()
            .wecom_answers("c", (0, 0))
            .await
            .unwrap();
        let ans_job = answers.iter().find(|v| v["id"] == "ans_job").unwrap();
        let ans_keep = answers.iter().find(|v| v["id"] == "ans_keep").unwrap();
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_pending("c", "")
                .await
                .unwrap()
                .contains(&json!("appr_job"))
        );

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(
            tx.wecom_check_delivery(&r, "t_job", Some(ans_job))
                .await
                .unwrap(),
            WecomDeliveryCheck::PermanentInvalid
        );
        assert_eq!(
            tx.wecom_check_delivery(&r, "t_job", None).await.unwrap(),
            WecomDeliveryCheck::PermanentInvalid
        );
        assert!(
            tx.wecom_dequeue_invalid(&r, "answer", "ans_job")
                .await
                .unwrap()
        );
        assert!(
            tx.wecom_dequeue_invalid(&r, "approval", "appr_job")
                .await
                .unwrap()
        );

        // Temporary failures must NEVER be classified PermanentInvalid:
        // 1. Stale message snapshot (content edited while still live) -> Defer.
        let mut stale_content = ans_keep.clone();
        stale_content["content"] = json!("OLDER_TEXT");
        assert_eq!(
            tx.wecom_check_delivery(&r, "t_keep", Some(&stale_content))
                .await
                .unwrap(),
            WecomDeliveryCheck::Defer
        );
        // 2. Stale receiver version -> Err (receiver changed, not permanent).
        let mut stale_receiver = r.clone();
        stale_receiver.version = 999;
        assert!(
            tx.wecom_check_delivery(&stale_receiver, "t_keep", Some(ans_keep))
                .await
                .is_err()
        );
        // 3. Approval hidden by active auto-approval review -> not missing.
        assert_eq!(
            tx.wecom_approval("appr_keep", &vault).await,
            Err(CoreError::NotFound)
        );
        assert!(!tx.wecom_approval_missing("appr_keep").await.unwrap());

        // Maintenance prunes permanently expired approvals while preserving
        // retryable live answers and actively reviewed live approvals.
        tx.wecom_maintain(false).await.unwrap();
        tx.commit().await.unwrap();

        let after_maintain: Vec<(String, String)> =
            sqlx::query_as("SELECT kind,id FROM app.wecom_queue WHERE wid=$1 ORDER BY kind,id")
                .bind(db.wid)
                .fetch_all(&db.admin)
                .await
                .unwrap();
        assert_eq!(
            after_maintain,
            [
                ("answer".into(), "ans_keep".into()),
                ("approval".into(), "appr_keep".into()),
            ]
        );
    }
    isolated(scenario).await;
}
