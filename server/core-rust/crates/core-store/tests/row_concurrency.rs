#![cfg(feature = "test-support")]
use core_store::{
    Store, WriteTx,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};
use tokio::time::{Duration, timeout};

#[tokio::test]
async fn different_inboxes_do_not_serialize_but_the_same_row_is_exclusive() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
             INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
             INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status)
             VALUES(app.current_wid(),'a','personal','fixture','active'),
                   (app.current_wid(),'b','personal','fixture','active')",
        )
        .await;
        let mut first = store.write(&ctx, &fence).await.unwrap();
        first.lock_inbox("a").await.unwrap();
        let mut other = store.write(&ctx, &fence).await.unwrap();
        timeout(Duration::from_millis(500), other.lock_inbox("b"))
            .await
            .unwrap()
            .unwrap();
        other.commit().await.unwrap();
        let mut duplicate = store.write(&ctx, &fence).await.unwrap();
        let mut same = std::pin::pin!(duplicate.lock_inbox("a"));
        assert!(timeout(Duration::from_millis(30), &mut same).await.is_err());
        first.commit().await.unwrap();
        same.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn settings_compete_only_on_the_same_key_and_version() {
    use serde_json::json;
    isolated(|db| async move {
        let store=db.store().await;
        let ctx=workspace(db.wid,1).0;
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());").await;
        let config=|kind:&str,model:&str,version:i64|json!({"kind":kind,"model":model,"version":version,"enabled":true,"baseUrl":"https://fixture.invalid"});
        for version in [0,1] {
            let mut winner=store.write(&ctx,&fence).await.unwrap();
            winner.save_memory_config("fixture",&config("rerank","winner",version),None,None).await.unwrap();
            let mut independent=store.write(&ctx,&fence).await.unwrap();
            independent.save_memory_config("fixture",&config("embedding","other",version),None,None).await.unwrap();
            independent.commit().await.unwrap();
            let mut loser=store.write(&ctx,&fence).await.unwrap();
            let stale=config("rerank","stale",version);
            let mut writing=std::pin::pin!(loser.save_memory_config("fixture",&stale,None,None));
            assert!(timeout(Duration::from_millis(30),&mut writing).await.is_err());
            winner.commit().await.unwrap();
            assert!(matches!(writing.await,Err(core_domain::CoreError::Legacy{..})));
            let mut read=store.read(&ctx).await.unwrap();
            let (live,_)=read.memory_config("fixture","rerank",None).await.unwrap().unwrap();
            assert_eq!(live["version"],version+1);
            assert_eq!(live["model"],"winner");
        }
    }).await;
}
