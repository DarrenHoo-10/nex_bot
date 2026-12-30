use super::*;
use crate::{
    WriteTx,
    events::{Change, Cursor},
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};
use core_domain::CoreError;
use std::sync::Arc;

async fn setup(db: &Database) -> (PgStore, WorkspaceContext, WriteFence) {
    let store = db.store().await;
    let (ctx, _) = workspace(db.wid, 1);
    let fence = ctx.claim(&store, &call()).await.unwrap();
    db.seed(
        &store,
        &ctx,
        &fence,
        "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
    )
    .await;
    (store, ctx, fence)
}

async fn change(tx: &mut PgWrite, key: &str) {
    sqlx::query("INSERT INTO app.user_preferences VALUES(app.current_wid(),$1,'{}',1,0)")
        .bind(key)
        .execute(tx.connection())
        .await
        .unwrap();
}

async fn counts(db: &Database) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT cursor_value,revision,(SELECT count(*) FROM control.sync_outbox WHERE wid=$1)
        FROM app.sync_head WHERE wid=$1",
    )
    .bind(db.wid)
    .fetch_one(&db.admin)
    .await
    .unwrap()
}

#[tokio::test]
async fn list_pending_coalesces_commits_and_never_skips_an_older_xid() {
    isolated(|db| async move {
        let (store, ctx, fence) = setup(&db).await;
        assert!(!store.has_pending_sync(&ctx).await.unwrap());
        let mut wake = store.watch_sync_outbox();
        let mut published = store.watch_sync();
        let mut notices = store.subscribe();
        let mut late = store.write(&ctx, &fence).await.unwrap();
        change(&mut late, "late").await;
        // An abandoned savepoint must not turn this into an ordered receipt.
        late.begin_item().await.unwrap();
        late.append_event(Change {
            kind: "state".into(),
            created_ms: 1,
        })
        .await
        .unwrap();
        late.end_item(Err::<(), _>(CoreError::Conflict))
            .await
            .unwrap()
            .unwrap_err();
        let mut failed = store.write(&ctx, &fence).await.unwrap();
        change(&mut failed, "rollback").await;
        failed.check_before_commit(Arc::new(|| Err(CoreError::Conflict)));
        assert!(matches!(failed.commit().await, Err(CoreError::Conflict)));
        assert!(!wake.has_changed().unwrap());

        for key in ["one", "two"] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            change(&mut tx, key).await;
            change(&mut tx, &format!("{key}-also")).await;
            assert_eq!(tx.commit().await.unwrap().cursor, None);
        }
        assert!(wake.has_changed().unwrap());
        wake.borrow_and_update();
        assert!(!published.has_changed().unwrap());
        assert!(notices.try_recv().is_err());
        assert_eq!(counts(&db).await, (0, 0, 2));
        assert!(store.has_pending_sync(&ctx).await.unwrap());

        // Losing a publisher after allocation must roll back both the cursor
        // and its claims. A replacement must publish the same rows once.
        let mut failed = store.write(&ctx, &fence).await.unwrap();
        let claimed: i32 = sqlx::query_scalar("SELECT control.publish_sync()")
            .fetch_one(failed.connection())
            .await
            .unwrap();
        assert_eq!(claimed, 2);
        failed.check_before_commit(Arc::new(|| Err(CoreError::Conflict)));
        assert!(matches!(
            failed.commit_sync().await,
            Err(CoreError::Conflict)
        ));
        assert!(!published.has_changed().unwrap());
        assert_eq!(counts(&db).await, (0, 0, 2));

        assert!(!store.publish_sync(&ctx, &fence).await.unwrap());
        assert_eq!(counts(&db).await, (1, 1, 0));
        assert!(!store.has_pending_sync(&ctx).await.unwrap());
        assert_eq!(*published.borrow_and_update(), Some(Cursor(1)));
        assert_eq!(notices.try_recv().unwrap().cursor, Some(Cursor(1)));
        assert!(!wake.has_changed().unwrap());
        assert!(!store.publish_sync(&ctx, &fence).await.unwrap());
        assert!(!published.has_changed().unwrap());
        assert!(notices.try_recv().is_err());

        assert_eq!(late.commit().await.unwrap().cursor, None);
        assert!(wake.has_changed().unwrap());
        assert_eq!(counts(&db).await, (1, 1, 1));
        store.release().await.unwrap();
        let next = db.fresh_store().await;
        let f = ctx.claim(&next, &call()).await.unwrap();
        assert!(next.has_pending_sync(&ctx).await.unwrap());
        assert!(!next.publish_sync(&ctx, &f).await.unwrap());
        assert_eq!(counts(&db).await, (2, 2, 0));
        assert_eq!(*next.watch_sync().borrow(), Some(Cursor(2)));
        db.phase("RUST_ACTIVE").await;
        assert_eq!(
            next.has_pending_sync(&ctx).await,
            Err(CoreError::StaleFence)
        );
        assert!(next.revoked().is_cancelled());
    })
    .await;
}

#[tokio::test]
async fn privacy_and_ordered_events_are_atomic_and_retention_cannot_bridge_a_gap() {
    isolated(|db| async move {
        let (store, ctx, fence) = setup(&db).await;
        let wake = store.watch_sync_outbox();
        let mut retention = store.write(&ctx, &fence).await.unwrap();
        retention
            .record_call_retention(&["task".into()])
            .await
            .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        change(&mut tx, "privacy").await;
        for _ in 0..2 {
            sqlx::query("SELECT control.mark_sync_privacy()")
                .execute(tx.connection())
                .await
                .unwrap();
        }
        for kind in ["a", "b"] {
            sqlx::query("SELECT app.emit(app.current_wid(),$1,1)")
                .bind(kind)
                .execute(tx.connection())
                .await
                .unwrap();
        }
        assert_eq!(tx.commit().await.unwrap().cursor, Some(Cursor(3)));
        assert!(matches!(retention.commit().await, Err(CoreError::Busy)));
        let kinds: Vec<String> = sqlx::query_scalar("SELECT kind FROM app.sync_event ORDER BY seq")
            .fetch_all(&db.admin)
            .await
            .unwrap();
        assert_eq!(kinds, ["a", "b", "state"]);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        sqlx::query("SELECT control.mark_sync_privacy()")
            .execute(tx.connection())
            .await
            .unwrap();
        assert_eq!(tx.commit().await.unwrap().cursor, Some(Cursor(4)));
        let snapshot = store
            .read(&ctx)
            .await
            .unwrap()
            .sync_head("a", "a", 1)
            .await
            .unwrap()
            .reconnect(Some(3));
        assert_eq!(snapshot.privacy_epoch, 2);
        assert_eq!(snapshot.reset, Some(true));
        assert!(snapshot.call_retention.is_none());
        assert!(!wake.has_changed().unwrap());
        assert_eq!(counts(&db).await, (4, 4, 0));
    })
    .await;
}

#[tokio::test]
async fn removals_are_visible_before_pending_refreshes_and_expire_at_their_own_boundary() {
    isolated(|db| async move {
        let (store, ctx, fence) = setup(&db).await;
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.users VALUES(app.current_wid(),'gone','active')",
        )
        .await;
        sqlx::query(
            "CREATE TRIGGER fixture_removal AFTER DELETE ON app.users
            FOR EACH ROW EXECUTE FUNCTION app.removed_event('agent')",
        )
        .execute(&db.admin)
        .await
        .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        change(&mut tx, "queued").await;
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        change(&mut tx, "delete").await;
        sqlx::query("DELETE FROM app.users WHERE wid=app.current_wid() AND id='gone'")
            .execute(tx.connection())
            .await
            .unwrap();
        assert_eq!(tx.commit().await.unwrap().cursor, Some(Cursor(1)));
        assert_eq!(counts(&db).await, (1, 1, 1));
        let at: i64 =
            sqlx::query_scalar("SELECT created_ms FROM app.sync_event WHERE wid=$1 AND seq=1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let fresh = store
            .read(&ctx)
            .await
            .unwrap()
            .sync_head("a", "a", at)
            .await
            .unwrap()
            .reconnect(Some(0));
        assert_eq!(fresh.privacy_epoch, 1);
        assert_eq!(fresh.removed[0].ids, ["gone"]);
        assert_eq!(fresh.reset, Some(false));
        store.publish_sync(&ctx, &fence).await.unwrap();
        for (after, reset) in [(0, true), (1, false)] {
            let expired = store
                .read(&ctx)
                .await
                .unwrap()
                .sync_head("a", "a", at + 600000)
                .await
                .unwrap()
                .reconnect(Some(after));
            assert_eq!(expired.cursor, 2);
            assert_eq!(expired.privacy_epoch, 1);
            assert_eq!(expired.reset, Some(reset));
        }
    })
    .await;
}

#[tokio::test]
async fn only_runtime_can_publish_and_no_login_can_edit_the_queue() {
    isolated(|db| async move {
        for (pool, runtime) in [
            (&db.runtime, true),
            (&db.import, false),
            (&db.shadow, false),
            (&db.edge, false),
        ] {
            let access: (bool, bool, bool, bool, bool, bool) = sqlx::query_as(
                "SELECT has_function_privilege('control.sync_pending()','EXECUTE'),
                        has_function_privilege('control.publish_sync()','EXECUTE'),
                        has_function_privilege('control.finish_sync(uuid,boolean)','EXECUTE'),
                        has_function_privilege('control.mark_sync_privacy()','EXECUTE'),
                        has_function_privilege('control.apply_sync(xid8,uuid)','EXECUTE'),
                        has_table_privilege('control.sync_outbox','SELECT,INSERT,UPDATE,DELETE,TRUNCATE')",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!(access, (runtime, runtime, runtime, runtime, false, false));
        }
    })
    .await;
}
