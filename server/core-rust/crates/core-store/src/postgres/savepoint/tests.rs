use super::*;
use crate::{
    Store, WriteTx,
    events::{Effect, EffectKey, InputScope},
    postgres::{
        PgStore,
        fixture::{Database, call, isolated},
    },
    test_support::workspace,
};
use core_domain::access::{WorkspaceContext, WriteFence};
use std::{
    future::{Future, poll_fn},
    pin::pin,
    task::Poll,
    time::Instant,
};

const HEAD: &str =
    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())";

async fn open(db: &Database) -> (PgStore, WorkspaceContext, WriteFence) {
    let store = db.store().await;
    let ctx = workspace(db.wid, 1).0;
    let fence = ctx.claim(&store, &call()).await.expect("claim");
    db.seed(&store, &ctx, &fence, HEAD).await;
    (store, ctx, fence)
}
async fn run(tx: &mut PgWrite, sql: &str) -> Result<()> {
    sqlx::query(sql)
        .execute(&mut *tx.sql)
        .await
        .map_err(db_error)?;
    Ok(())
}
async fn post(tx: &mut PgWrite, db: &Database, event: &str) -> Result<EffectKey> {
    tx.enqueue(Effect {
        wid: db.wid,
        key: EffectKey::new("post", event, "recipient", 0)?,
        kind: "post".into(),
        payload_ref: "ref".into(),
        due_ms: 1,
    })
    .await
}

#[tokio::test]
async fn a_failed_item_does_not_switch_off_the_transaction_limit() {
    isolated(|db| async move {
        let (store, ctx, fence) = open(&db).await;
        // With a statement error, and with an error from our own code.
        for sql in ["SELECT 1/0", "SELECT 1"] {
            let mut tx = store.write(&ctx, &fence).await.expect("write");
            let start = Instant::now();
            run(&mut tx, "SELECT pg_sleep(0.5)").await.expect("work");
            tx.begin_item().await.expect("item");
            let result = run(&mut tx, sql)
                .await
                .and(Err::<(), _>(CoreError::Invalid));
            assert!(tx.end_item(result).await.expect("undo").is_err());
            let limited = async {
                run(&mut tx, "SELECT pg_sleep(1.2)").await?;
                run(&mut tx, "SELECT pg_sleep(1.2)").await
            }
            .await;
            assert_eq!(limited, Err(CoreError::Busy));
            // The time spent before the item still counts.
            assert!(start.elapsed() < WRITE_LIMIT + Duration::from_millis(400));
        }
    })
    .await;
}

#[tokio::test]
async fn an_undone_item_leaves_nothing_behind_and_its_siblings_commit() {
    isolated(|db| async move {
        let (store, ctx, fence) = open(&db).await;
        let mut tx = store.write(&ctx, &fence).await.expect("write");
        tx.begin_item().await.expect("first");
        let first = post(&mut tx, &db, "first").await;
        let first = tx.end_item(first).await.expect("keep").expect("first");

        // Reserves an input it never completes: would block the whole commit.
        tx.begin_item().await.expect("second");
        let key = InputKey {
            scope: InputScope::Conversation(uuid::Uuid::new_v4().to_string()),
            client_id: "client".into(),
        };
        tx.reserve_input(key, RequestHash::of(b"input"))
            .await
            .expect("reserve");
        post(&mut tx, &db, "second").await.expect("second");
        tx.notify_on_commit("second");
        assert_eq!(
            tx.end_item(Err::<(), _>(CoreError::Conflict)).await,
            Ok(Err(CoreError::Conflict))
        );

        // An outer failure also undoes an inner item that was kept.
        tx.begin_item().await.expect("outer");
        tx.begin_item().await.expect("inner");
        let inner = post(&mut tx, &db, "inner").await;
        assert!(tx.end_item(inner).await.expect("inner").is_ok());
        assert!(
            tx.end_item(Err::<(), _>(CoreError::Invalid))
                .await
                .expect("outer")
                .is_err()
        );

        let mut notices = store.subscribe();
        let done = tx.commit().await.expect("commit");
        assert!(done.effects.len() == 1 && done.effects[0] == first);
        assert!(notices.try_recv().is_err());
        let stored: Vec<String> = sqlx::query_scalar("SELECT effect_key FROM app.outbox")
            .fetch_all(&db.admin)
            .await
            .expect("outbox");
        assert_eq!(stored, [first.as_str()]);
    })
    .await;
}

#[tokio::test]
async fn rollback_discards_only_nested_commit_checks() {
    isolated(|db| async move {
        let (store, ctx, fence) = open(&db).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let signal = called.clone();
        tx.check_before_commit(std::sync::Arc::new(move || {
            signal.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }));
        tx.begin_item().await.unwrap();
        tx.begin_item().await.unwrap();
        tx.check_before_commit(std::sync::Arc::new(|| Err(CoreError::Conflict)));
        tx.end_item(Ok(())).await.unwrap().unwrap();
        tx.end_item(Err::<(), _>(CoreError::Invalid))
            .await
            .unwrap()
            .unwrap_err();
        tx.commit().await.unwrap();
        assert!(called.load(std::sync::atomic::Ordering::SeqCst));
    })
    .await;
}

#[tokio::test]
async fn a_rolled_back_item_does_not_consume_the_observed_quota_revision() {
    use crate::postgres::capacity::Budget;
    isolated(|db| async move {
        let (store, ctx, fence) = open(&db).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let first = Budget::ApprovalSlots.observe(&mut tx).await.unwrap();
        tx.begin_item().await.unwrap();
        Budget::ApprovalSlots
            .observe(&mut tx)
            .await
            .unwrap()
            .reserve(&mut tx)
            .await
            .unwrap();
        tx.end_item(Err::<(), _>(CoreError::Invalid))
            .await
            .unwrap()
            .unwrap_err();
        first.reserve(&mut tx).await.unwrap();
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn stale_quota_observation_loses_without_blocking_an_independent_budget() {
    use crate::postgres::capacity::Budget;
    isolated(|db| async move {
        let (store, ctx, fence) = open(&db).await;
        let mut a = store.write(&ctx, &fence).await.unwrap();
        let mut b = store.write(&ctx, &fence).await.unwrap();
        let stale = Budget::ApprovalSlots.observe(&mut b).await.unwrap();
        Budget::ApprovalSlots
            .observe(&mut a)
            .await
            .unwrap()
            .reserve(&mut a)
            .await
            .unwrap();
        Budget::VaultSlots
            .observe(&mut b)
            .await
            .unwrap()
            .reserve(&mut b)
            .await
            .unwrap();
        a.commit().await.unwrap();
        assert_eq!(stale.reserve(&mut b).await, Err(CoreError::Busy));
    })
    .await;
}

#[tokio::test]
async fn a_batch_stops_early_and_never_commits_an_open_item() {
    isolated(|db| async move {
        let (store, ctx, fence) = open(&db).await;
        let mut tx = store.write(&ctx, &fence).await.expect("write");
        for count in 0..BATCH_BUSY {
            assert!(!tx.batch_full(), "{count}");
            tx.begin_item().await.expect("item");
            let result = Err::<(), _>(CoreError::Busy);
            assert!(tx.end_item(result).await.expect("undo").is_err());
        }
        assert!(tx.batch_full());
        // Losing the lease ends the batch, it is not an item's own failure.
        tx.begin_item().await.expect("item");
        assert_eq!(
            tx.end_item(Err::<(), _>(CoreError::StaleFence)).await,
            Err(CoreError::StaleFence)
        );
        // Its rows are still there, so nobody may commit by mistake.
        assert_eq!(tx.begin_item().await, Err(CoreError::Internal));
        assert!(matches!(tx.commit().await, Err(CoreError::Internal)));

        let mut tx = store.write(&ctx, &fence).await.expect("write");
        assert_eq!(tx.end_item(Ok(())).await, Err(CoreError::Internal));
        drop(tx);

        let mut tx = store.write(&ctx, &fence).await.expect("write");
        tx.begin_item().await.expect("item");
        assert!(!tx.batch_full());
        run(&mut tx, "SELECT pg_sleep(0.85)").await.expect("work");
        assert!(tx.batch_full());
        assert!(matches!(tx.commit().await, Err(CoreError::Internal)));
    })
    .await;
}

#[tokio::test]
async fn a_cancelled_end_never_commits_the_failed_item() {
    isolated(|db| async move {
        let (store, ctx, fence) = open(&db).await;
        let mut cancelled = false;
        // Poll once, so that it stops while waiting for the server. A quick
        // server can answer within that poll. Then start over.
        for _ in 0..200 {
            let mut tx = store.write(&ctx, &fence).await.expect("write");
            tx.begin_item().await.expect("item");
            post(&mut tx, &db, "failed").await.expect("row");
            cancelled = {
                let mut end = pin!(tx.end_item(Err::<(), _>(CoreError::Invalid)));
                poll_fn(|cx| Poll::Ready(end.as_mut().poll(cx).is_pending())).await
            };
            if cancelled {
                assert!(matches!(tx.commit().await, Err(CoreError::Internal)));
                break;
            }
        }
        assert!(cancelled);
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM app.outbox")
            .fetch_one(&db.admin)
            .await
            .expect("outbox");
        assert_eq!(rows, 0);
    })
    .await;
}

#[tokio::test]
async fn one_busy_item_counts_once_and_waiting_for_a_connection_is_free() {
    isolated(|db| async move {
        let store = db.single_store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        let mut tx = store.write(&ctx, &fence).await.expect("write");
        for _ in 0..3 {
            tx.begin_item().await.expect("nested");
        }
        for _ in 0..3 {
            let result = tx.end_item(Err::<(), _>(CoreError::Busy)).await;
            assert_eq!(result, Ok(Err(CoreError::Busy)));
        }
        assert_eq!(tx.mode.busy, 1);
        assert!(!tx.batch_full());

        // The pool's only connection is taken for longer than a batch may run.
        let hold = async {
            tokio::time::sleep(BATCH_TIME + Duration::from_millis(200)).await;
            drop(tx);
        };
        let (next, ()) = tokio::join!(store.write(&ctx, &fence), hold);
        let mut next = next.expect("waited");
        assert!(!next.batch_full());
        next.begin_item().await.expect("item");
        let failed = run(&mut next, "SELECT 1/0").await;
        assert!(next.end_item(failed).await.expect("undo").is_err());
        run(&mut next, "SELECT pg_sleep(1.2)")
            .await
            .expect("most of the limit is left");
    })
    .await;
}
