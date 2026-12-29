#![cfg(feature = "test-support")]
use core_store::{
    Store, WriteTx,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};
use std::time::Duration;

#[tokio::test]
async fn workflow_transactions_queue_per_workspace() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        // The very first write of a new owner is exclusive by design.
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let mut first = store.write(&ctx, &fence).await.expect("first");
        first.lock_workflow().await.expect("lock");
        first.lock_workflow().await.expect("again");
        let (waiter, scope, permit) = (store.clone(), ctx.clone(), fence.clone());
        let second = tokio::spawn(async move {
            let mut tx = waiter.write(&scope, &permit).await.expect("second");
            tx.lock_workflow().await.expect("queued");
            WriteTx::commit(tx).await.expect("commit");
        });
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!second.is_finished());
        // A write that does not change workflow state is not held up.
        let plain = store.write(&ctx, &fence).await.expect("plain");
        WriteTx::commit(plain).await.expect("plain commit");
        WriteTx::commit(first).await.expect("release");
        tokio::time::timeout(Duration::from_secs(5), second)
            .await
            .expect("released")
            .expect("second");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn workflow_after_business_lock_names_the_table() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        let mut tx = store.write(&ctx, &fence).await.expect("write");
        tx.claim_due("fixture", 1).await.expect("lock outbox");
        let panic = tokio::spawn(async move { tx.lock_workflow().await })
            .await
            .expect_err("late lock should panic")
            .into_panic();
        assert_eq!(
            panic.downcast_ref::<String>().expect("diagnostic"),
            "lock_workflow() must precede row locks on app.outbox"
        );
    })
    .await;
}
