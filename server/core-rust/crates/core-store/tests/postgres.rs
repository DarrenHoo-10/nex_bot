#![cfg(feature = "test-support")]
use core_domain::CoreError;
use core_store::{
    ReadTx, Store, WriteTx,
    events::*,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};
use sqlx::Executor;
use uuid::Uuid;

const HEAD: &str =
    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())";
#[tokio::test]
async fn rls_and_pool_cleanup() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &fence, HEAD).await;
        let other: Uuid = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .expect("second workspace");
        let foreign = workspace(other, 1).0;
        let other_fence = foreign
            .claim(&db.other, &call())
            .await
            .expect("second lease");
        db.seed(&db.other, &foreign, &other_fence, HEAD).await;
        db.seed(
            &db.other,
            &foreign,
            &other_fence,
            "INSERT INTO app.users VALUES(app.current_wid(),'other','active')",
        )
        .await;
        assert!(matches!(
            store.read(&foreign).await,
            Err(CoreError::Forbidden)
        ));
        assert!(matches!(
            store.write(&ctx, &other_fence).await,
            Err(CoreError::Forbidden)
        ));
        let mut forged = db.runtime.begin().await.expect("connection");
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(ctx.wid().to_string())
            .execute(&mut *forged)
            .await
            .expect("own wid");
        assert!(
            forged
                .execute("INSERT INTO app.users VALUES(app.current_wid(),'test','active')")
                .await
                .is_err()
        );
        forged.rollback().await.expect("guarded");
        let mut cross = db.runtime.begin().await.expect("scoped");
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(ctx.wid().to_string())
            .execute(&mut *cross)
            .await
            .expect("own wid");
        sqlx::query("SELECT control.bind_writer($1,1,$2,1)")
            .bind(db.cut)
            .bind(fence.owner_boot())
            .execute(&mut *cross)
            .await
            .expect("fenced");
        let fk = cross
            .execute("INSERT INTO app.bots VALUES(app.current_wid(),'id','other','active')")
            .await
            .expect_err("foreign user");
        assert_eq!(
            fk.as_database_error().and_then(|e| e.code()).as_deref(),
            Some("23503")
        );
        cross
            .rollback()
            .await
            .expect("no cross-workspace reference");
        drop(store.read(&ctx).await.expect("cancel read"));
        drop(store.write(&ctx, &fence).await.expect("cancel write"));
        store
            .write(&ctx, &fence)
            .await
            .expect("write")
            .commit()
            .await
            .expect("commit");
        let mut tx = db.runtime.begin().await.expect("connection");
        let empty: bool = sqlx::query_scalar(
            "SELECT app.current_wid() IS NULL AND NOT EXISTS (SELECT FROM app.sync_head)",
        )
        .fetch_one(&mut *tx)
        .await
        .expect("no context");
        assert!(empty);
        let limited:bool=sqlx::query_scalar("SELECT NOT has_table_privilege('app.sync_head','TRUNCATE')
            AND NOT has_schema_privilege('app','CREATE') AND NOT has_database_privilege(current_database(),'TEMP')")
            .fetch_one(&mut *tx).await.expect("limited privileges");
        assert!(limited);
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(other.to_string())
            .execute(&mut *tx)
            .await
            .expect("override");
        let visible:bool=sqlx::query_scalar("SELECT control.allowed(app.current_wid(),ARRAY['runtime']) OR EXISTS(SELECT FROM app.sync_head)")
            .fetch_one(&mut *tx).await.expect("pinned");
        assert!(!visible);
        assert!(
            tx.execute("INSERT INTO app.users VALUES(app.current_wid(),'forged','active')")
                .await
                .is_err()
        );
        assert!(db.runtime.execute("TRUNCATE app.sync_head").await.is_err());
        assert!(
            db.runtime
                .execute("CREATE TABLE app.forbidden(id int)")
                .await
                .is_err()
        );
        assert!(
            db.runtime
                .execute("SELECT * FROM control.principal")
                .await
                .is_err()
        );
    }
    isolated(scenario).await;
}

const DATA:&str="
INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
INSERT INTO app.bots VALUES(app.current_wid(),'b','local-owner','active');
INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'c','b','local-owner','open');
INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
VALUES(app.current_wid(),'t','b','local-owner','c','queued',1,100);
INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'b','local-owner');
INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,content,created_ms,source_key)
VALUES(app.current_wid(),'m','b','local-owner',1,'user','message','',1,'key');";

#[tokio::test]
async fn input_replay_and_crash_recovery() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, HEAD).await;
        db.seed(&store, &ctx, &f, DATA).await;
        let key = InputKey {
            scope: InputScope::Bot("b".into()),
            client_id: "x".into(),
        };
        let hash = RequestHash::of(b"fixture");
        let receipt = InputReceipt {
            task_id: None,
            conversation_id: "c".into(),
            message_id: Some("m".into()),
        };
        let mut tx = store.write(&ctx, &f).await.expect("write");
        assert!(matches!(
            tx.reserve_input(key.clone(), hash).await,
            Ok(ReceiptState::Reserved)
        ));
        tx.complete_input(&key, receipt.clone())
            .await
            .expect("topic without task");
        let conversation = InputKey {
            scope: InputScope::Conversation("c".into()),
            client_id: "x".into(),
        };
        tx.reserve_input(conversation.clone(), hash)
            .await
            .expect("distinct scope");
        tx.complete_input(
            &conversation,
            InputReceipt {
                task_id: Some("t".into()),
                conversation_id: "c".into(),
                message_id: None,
            },
        )
        .await
        .expect("conversation");
        assert_eq!(tx.accept_delivery("hook", "id", hash, "a").await, Ok(None));
        let effect = Effect {
            wid: db.wid,
            key: EffectKey::new("post", "id", "b", 0).expect("key"),
            kind: "post".into(),
            payload_ref: "ref".into(),
            due_ms: 1,
        };
        tx.enqueue(effect.clone()).await.expect("intent");
        tx.commit().await.expect("lost ack");
        let mut tx = store.write(&ctx, &f).await.expect("retry");
        assert!(
            tx.reserve_input(key.clone(), hash).await.expect("replay")
                == ReceiptState::Replay(receipt)
        );
        assert_eq!(
            tx.accept_delivery("hook", "id", hash, "b").await,
            Ok(Some("a".into()))
        );
        assert!(matches!(
            tx.reserve_input(key, RequestHash::of(b"other")).await,
            Err(CoreError::InputMismatch)
        ));
        assert!(matches!(
            tx.accept_delivery("hook", "id", RequestHash::of(b"other"), "b")
                .await,
            Err(CoreError::InputMismatch)
        ));
        let attempt = tx
            .claim_due("post", 1)
            .await
            .expect("claim")
            .pop()
            .expect("due");
        tx.commit().await.expect("claim");
        let mut tx = store.write(&ctx, &f).await.expect("begin");
        tx.sending(&attempt).await.expect("sending");
        tx.commit().await.expect("crash");
        db.admin.execute("UPDATE control.authority SET lease_until=clock_timestamp()-interval '1 second' WHERE owner_boot IS NOT NULL").await.expect("expire");
        assert!(matches!(
            store.renew(&ctx, &f).await,
            Err(CoreError::StaleFence)
        ));
        let next = db.store().await;
        let new = ctx.claim(&next, &call()).await.expect("takeover");
        assert!(new.epoch() > f.epoch());
        assert!(matches!(
            store.write(&ctx, &f).await,
            Err(CoreError::StaleFence)
        ));
        let mut tx = next.write(&ctx, &new).await.expect("recovery");
        assert_eq!(tx.recover_effects().await, Ok(0));
        assert_eq!(
            tx.effect_state(&effect.key).await,
            Ok(Some(EffectState::Unknown))
        );
        assert!(matches!(
            tx.enqueue(effect).await,
            Err(CoreError::UnknownEffect)
        ));
        assert!(tx.claim_due("post", 1).await.expect("no retry").is_empty());
        assert!(
            tx.finish(&attempt, core_store::postgres::Outcome::Sent("ack"))
                .await
                .is_err()
        );
        tx.commit().await.expect("commit");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn ordered_events_notify_only_after_commit() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, HEAD).await;
        let mut notices = store.subscribe();
        let mut cancelled = store.write(&ctx, &f).await.expect("cancel");
        cancelled
            .append_event(Change {
                kind: "lost".into(),
                created_ms: 1,
            })
            .await
            .expect("append");
        cancelled.notify_on_commit("rolled_back");
        drop(cancelled);
        let mut a = store.write(&ctx, &f).await.expect("a");
        let mut b = store.write(&ctx, &f).await.expect("b");
        a.notify_on_commit("todos");
        assert_eq!(
            a.append_event(Change {
                kind: "a".into(),
                created_ms: 2
            })
            .await,
            Ok(Cursor(1))
        );
        assert!(notices.try_recv().is_err());
        let later = tokio::spawn(async move {
            b.append_event(Change {
                kind: "b".into(),
                created_ms: 1,
            })
            .await
            .expect("b");
            b.commit().await.expect("b commit").cursor
        });
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(!later.is_finished());
        assert_eq!(
            store.read(&ctx).await.expect("read").cursor().await,
            Ok(Cursor(0))
        );
        assert_eq!(a.commit().await.expect("a commit").cursor, Cursor(1));
        assert_eq!(later.await.expect("later"), Cursor(2));
        assert!(
            (0..3)
                .map(|_| notices.try_recv().expect("notice"))
                .any(|n| n.topic == "todos" && n.cursor == Cursor(1))
        );
        let kinds: Vec<String> = sqlx::query_scalar("SELECT kind FROM app.sync_event ORDER BY seq")
            .fetch_all(&db.admin)
            .await
            .expect("order");
        assert_eq!(kinds, ["a", "b"]);
        store.renew(&ctx, &f).await.expect("renew");
        let mut tx = store.write(&ctx, &f).await.expect("before revoke");
        tx.append_event(Change {
            kind: "stale".into(),
            created_ms: 2,
        })
        .await
        .expect("local event");
        db.permit.revoked.cancel();
        assert!(matches!(tx.commit().await, Err(CoreError::StaleFence)));
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn edge_uses_private_control_tables_and_revision() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.expect("claim edge");
        assert!(db.edge.execute("SELECT * FROM app.users").await.is_err());
        assert!(
            db.runtime
                .execute("SELECT * FROM control.identity")
                .await
                .is_err()
        );
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO control.identity(wid,issuer,subject,target_wid,verified_at,version)
            VALUES(app.current_wid(),'id','user',app.current_wid(),clock_timestamp(),1)",
        )
        .await;
        let tx = store.write(&ctx, &f).await.expect("write");
        assert_eq!(tx.commit().await.expect("commit").cursor, Cursor(1));
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn common_triggers_rollback_and_record_only_ids() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, HEAD).await;
        db.seed(&store, &ctx, &f, DATA).await;
        db.admin
            .execute(
                "CREATE TRIGGER message_removed AFTER UPDATE OF deleted_ms ON app.message
           FOR EACH ROW WHEN (OLD.deleted_ms IS NULL AND NEW.deleted_ms IS NOT NULL)
           EXECUTE FUNCTION app.removed_event('agent');
           CREATE TRIGGER privacy AFTER UPDATE OF content ON app.message FOR EACH ROW
           WHEN (OLD.content IS DISTINCT FROM NEW.content) EXECUTE FUNCTION app.privacy_event();",
            )
            .await
            .expect("install domain triggers");
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.message SET deleted_ms=1,content='[已遗忘]' WHERE wid=app.current_wid();
          INSERT INTO app.user_preferences VALUES(app.current_wid(),'k','{}',1,1)",
        )
        .await;
        let data:(i64,i64,String)=sqlx::query_as("SELECT h.cursor_value,h.privacy_epoch,r.removed_id FROM app.sync_head h JOIN app.removal r USING(wid)")
            .fetch_one(&db.admin).await.expect("event data");
        assert_eq!(data, (2, 1, "m".to_owned()));
        let mut tx = db.runtime.begin().await.expect("fixture");
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(db.wid.to_string())
            .execute(&mut *tx)
            .await
            .expect("wid");
        sqlx::query("SELECT control.bind_writer($1,1,$2,1)")
            .bind(db.cut)
            .bind(f.owner_boot())
            .execute(&mut *tx)
            .await
            .expect("writer");
        tx.execute("DELETE FROM app.message WHERE wid=app.current_wid(); UPDATE app.user_preferences SET version=version+1 WHERE wid=app.current_wid()").await.expect("rollback");
        tx.rollback().await.expect("undo");
        assert_eq!(
            store.read(&ctx).await.expect("snapshot").cursor().await,
            Ok(Cursor(2))
        );
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn sqlx_binds_and_decodes_timestamptz_and_jsonb() {
    use sqlx::types::{Json, time::OffsetDateTime};
    isolated(|db| async move {
        let expected = (OffsetDateTime::UNIX_EPOCH, Json(serde_json::json!({"v":1})));
        let actual: (OffsetDateTime, Json<serde_json::Value>) =
            sqlx::query_as("SELECT $1::timestamptz, $2::jsonb")
                .bind(expected.0)
                .bind(&expected.1)
                .fetch_one(&db.runtime)
                .await
                .expect("typed round trip");
        assert_eq!(actual, expected);
    })
    .await;
}
