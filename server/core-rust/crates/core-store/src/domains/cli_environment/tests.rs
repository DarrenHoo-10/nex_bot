use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};
use core_domain::domains::cli_environment::Operation;

#[tokio::test]
async fn cli_environment_scope_flow_once_and_restart_receipts() {
    isolated(|db| async move {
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
        assert!(db.other.read(&ctx).await.is_err());
        let socket = Uuid::new_v4();
        let f = Flow {
            device: "a",
            id: "flow",
            socket,
            actor: "owner",
        };
        let args = json!({"accountId":"same","method":"apikey"});
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let a = tx.cli_save_alias("a", "/p", "/p/X", "alpha").await.unwrap();
        let b = tx.cli_save_alias("b", "/p", "/p/X", "beta").await.unwrap();
        assert_ne!(a["id"], b["id"]);
        assert!(
            tx.cli_change_alias(a["id"].as_str().unwrap(), Some("b"), None)
                .await
                .is_err()
        );
        tx.cli_reserve_flow(&f, "auth_start", &args).await.unwrap();
        assert!(tx.cli_reserve_flow(&f,"auth_submit",&args).await.is_err());
        let challenge=json!({"accountId":"same","method":"apikey","phase":"code_input","flowId":"flow","updatedAt":1});
        assert!(!tx.cli_update_flow("b",socket,&challenge).await.unwrap());
        assert!(tx.cli_update_flow("a",socket,&challenge).await.unwrap());
        tx.commit().await.unwrap();
        let submit = || async {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.cli_reserve_flow(&f, "auth_submit", &args).await?;
            tx.commit().await.map(|_| ())
        };
        let (first, second) = tokio::join!(submit(), submit());
        assert_ne!(first.is_ok(), second.is_ok());
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.cli_reserve_flow(&f, "auth_cancel", &args).await.unwrap();
        let op = json!({"deviceId":"a","engine":"pi"});
        let operation = Operation::parse("harnesses/install", &op).unwrap();
        let source = Uuid::new_v4();
        let attempt = tx
            .cli_journal(source, "owner", socket, &operation)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.sending(&attempt).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.cli_settle("a", source, Some(Code::Unknown))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(!tx.cli_visible_flow(&f).await.unwrap());
        assert!(tx.cli_reserve_flow(&f, "auth_start", &args).await.is_err());
        assert_eq!(
            tx.cli_alias("a", "/p/x/").await.unwrap().unwrap()["name"],
            "alpha"
        );
        assert_eq!(
            tx.cli_worktrees(Some("b"), Some("/P")).await.unwrap(),
            vec![b]
        );
        assert_eq!(
            tx.cli_unresolved(now_ms() + 60_000).await.unwrap()[0].source,
            source
        );
        assert!(
            tx.cli_journal(Uuid::new_v4(), "owner", socket, &operation)
                .await
                .is_err()
        );
        assert!(!tx.cli_settle("b", source, None).await.unwrap());
        assert!(tx.cli_settle("a", source, None).await.unwrap());
        assert!(!tx.cli_settle("a", source, None).await.unwrap());
        assert!(
            tx.cli_unresolved(now_ms() + 60_000)
                .await
                .unwrap()
                .is_empty()
        );
        tx.commit().await.unwrap();
    })
    .await
}
