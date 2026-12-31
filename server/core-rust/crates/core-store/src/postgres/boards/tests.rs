use super::*;
use serde_json::json;

fn post(board: &mut Board, id: &str) {
    board
        .write(
            &BoardActor::Owner,
            id,
            &json!({"action":"post","kind":"finding","summary":id}),
            now_ms(),
        )
        .unwrap();
}

#[test]
fn isolated_scopes_share_no_snapshot_or_writer() {
    let cache = Cache::default();
    let group = BoardScope::Group("x".into());
    let own = cache.slot(&group).unwrap();
    let others = [
        cache
            .slot(&BoardScope::Work {
                group_id: "x".into(),
                work_id: "x".into(),
            })
            .unwrap(),
        cache
            .slot(&BoardScope::Work {
                group_id: "other".into(),
                work_id: "x".into(),
            })
            .unwrap(),
        cache.slot(&BoardScope::Team("x".into())).unwrap(),
        Cache::default().slot(&group).unwrap(),
    ];
    let _permit = own.reserve().unwrap();
    assert_eq!(
        cache.slot(&group).unwrap().reserve().unwrap_err(),
        CoreError::Busy
    );
    for other in others {
        assert!(other.reserve().is_ok());
        assert!(!Arc::ptr_eq(&own, &other));
    }
}

#[test]
fn a_burst_is_coalesced_and_late_ack_does_not_drop_a_newer_write() {
    let cache = Cache::default();
    let scope = BoardScope::Group("g".into());
    let slot = cache.slot(&scope).unwrap();
    assert!(
        slot.value
            .set(RwLock::new(Snapshot::new(Board::default())))
            .is_ok()
    );
    let mut data = Board::default();
    for i in 1..=10 {
        post(&mut data, &i.to_string());
        cache.install(scope.clone(), &slot, Snapshot::new(data.clone()));
    }
    assert_eq!(cache.index().dirty.len(), 1);
    let first = cache.batch(std::slice::from_ref(&scope)).unwrap();
    assert_eq!(first.rows.len(), 1);
    assert_eq!(first.rows[0]["version"], 10);
    post(&mut data, "newer");
    cache.install(scope.clone(), &slot, Snapshot::new(data));
    cache.confirm(&first);
    assert!(cache.index().dirty.contains_key(&scope));
    let second = cache.batch(std::slice::from_ref(&scope)).unwrap();
    assert_eq!(second.rows[0]["version"], 11);
    cache.confirm(&second);
    assert!(cache.index().dirty.is_empty());
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn stale_lease_snapshot_cannot_replace_a_dirty_reassignment() {
    use crate::{
        Store, WriteTx,
        postgres::fixture::{call, isolated},
        test_support::workspace,
    };
    isolated(|db| async move {
        let mut store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
             INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at)
             VALUES(app.current_wid(),'g','g','{}',1,0,0,1)",
        )
        .await;
        let scope = BoardScope::Group("g".into());
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let task = tx
            .board_write(
                &scope,
                &BoardActor::Owner,
                "new",
                &json!({"action":"post","kind":"task","summary":"work"}),
            )
            .await
            .unwrap();
        let claim = json!({"action":"claim","entryId":task["entry"]["id"],"expectedVersion":1});
        tx.board_write(&scope, &BoardActor::Member("a".into()), "claim", &claim)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        store.flush_boards().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.board_write(
            &scope,
            &BoardActor::Owner,
            "finish",
            &json!({"action":"resolve","entryId":task["entry"]["id"],"expectedVersion":2}),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.board_release_bot("g", "a").await.unwrap();
        tx.commit().await.unwrap();
        store.flush_boards().await.unwrap();
        store.boards = Arc::default();
        let mut tx = store.read(&ctx).await.unwrap();
        let view = tx
            .board_list(&scope, &json!({"includeClosed":true}))
            .await
            .unwrap();
        assert_eq!(view["entries"][0]["status"], "done");
    })
    .await
}

#[tokio::test]
async fn ambiguous_withdrawal_invalidates_hot_and_dirty_records() {
    let cache = Arc::new(Cache::default());
    let scope = BoardScope::Group("one".into());
    let slot = cache.slot(&scope).unwrap();
    assert!(
        slot.value
            .set(RwLock::new(Snapshot::new(Board::default())))
            .is_ok()
    );
    let mut board = Board::default();
    post(&mut board, "obsolete");
    cache.install(scope.clone(), &slot, Snapshot::new(board));
    cache.privacy_epoch.store(1, Ordering::Release);
    let edits = Edits {
        cleaned: HashSet::from(["one".to_string()]),
        privacy: Some(Arc::new(Privacy {
            cache: cache.clone(),
            _flush: cache.flush.clone().lock_owned().await,
            uncertain: Mutex::default(),
        })),
        ..Edits::default()
    };
    edits.committing();
    drop(edits);
    assert!(cache.index().dirty.is_empty());
    assert!(cache.slot(&scope).unwrap().current().is_none());
    assert_eq!(cache.privacy_epoch.load(Ordering::Acquire), 2);
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn commit_rollback_flush_cold_load_and_forget() {
    use crate::{
        Store, WriteTx,
        postgres::fixture::{call, isolated},
        test_support::workspace,
    };
    isolated(|db| async move {
        let mut store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
             INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at)
             VALUES(app.current_wid(),'g','g','{}',1,0,0,1)",
        )
        .await;
        let scope = BoardScope::Work {
            group_id: "g".into(),
            work_id: "r".into(),
        };
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let input =
            json!({"sourceMessageId":"m","action":"post","kind":"finding","summary":"from m"});
        tx.begin_item().await.unwrap();
        tx.board_write(&scope, &BoardActor::Owner, "op", &input)
            .await
            .unwrap();
        tx.end_item(Err::<(), _>(CoreError::Invalid))
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(
            tx.board_list(&scope, &json!({})).await.unwrap()["boardSeq"],
            0
        );
        tx.board_write(&scope, &BoardActor::Owner, "op", &input)
            .await
            .unwrap();
        assert!(!store.has_dirty_boards());
        tx.commit().await.unwrap();
        assert!(store.has_dirty_boards());
        assert!(store.take_board_notice().is_some());
        assert!(store.take_board_notice().is_none());
        store.flush_boards().await.unwrap();
        assert!(!store.has_dirty_boards());
        store.boards = Arc::default();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(
            tx.board_prompt(&scope, 800)
                .await
                .unwrap()
                .contains("from m")
        );
        tx.board_forget_messages("g", &["m".to_owned()])
            .await
            .unwrap();
        tx.commit().await.unwrap();
        store.boards = Arc::default();
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(read.board_prompt(&scope, 800).await.unwrap(), "");
    })
    .await
}
