use super::*;

#[test]
fn transfer_requires_exact_evidence_or_explicit_targeted_recovery() {
    let valid = json!({"managed":true,"appId":"app","owner":"core","version":3});
    for operation in [
        "channel:app:3:core",
        "channel:other:2:core",
        "channel:app:1:core",
        "channel:app:2:stock",
    ] {
        assert!(!observed(&valid, "app", operation));
    }
    assert!(observed(&valid, "app", "channel:app:2:core"));
    let mut foreign = valid.clone();
    foreign["managed"] = json!(false);
    assert!(!observed(&foreign, "app", "channel:app:2:core"));
    let id = uuid::Uuid::new_v4();
    assert_eq!(
        action(&json!({"retryAttempt":id}), "retryAttempt").unwrap(),
        Some(id)
    );
    assert_eq!(action(&json!({}), "retryAttempt").unwrap(), None);
    assert!(
        action(
            &json!({"closeAttempt":id,"retryAttempt":id}),
            "closeAttempt"
        )
        .is_err()
    );
    assert!(action(&json!({"retryAttempt":true}), "retryAttempt").is_err());
    assert!(!is_unsent(&CoreError::Timeout));
    assert!(is_unsent(&not_sent(CoreError::Timeout)));
}

use core_store::{
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};
use std::sync::atomic::{AtomicUsize, Ordering};
#[derive(Default)]
struct MockManaged {
    quiesce_failed: bool,
    transfers: AtomicUsize,
    resumes: AtomicUsize,
}
impl Managed for MockManaged {
    fn ownership<'a>(&'a self, _: &'a str) -> Reply<'a, Value> {
        Box::pin(async move {
            if self.quiesce_failed {
                Ok(json!({"managed":true,"appId":"app","version":1,"owner":"core"}))
            } else {
                Err(CoreError::Timeout)
            }
        })
    }
    fn quiesce<'a>(&'a self, _: &'a str) -> Reply<'a, ()> {
        Box::pin(async move {
            if self.quiesce_failed {
                Err(CoreError::Busy)
            } else {
                Ok(())
            }
        })
    }
    fn resume<'a>(&'a self, _: &'a str) -> Reply<'a, ()> {
        self.resumes.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
    fn transfer<'a>(&'a self, _: &'a str, _: i64, _: &'a str) -> Reply<'a, Value> {
        self.transfers.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(CoreError::Timeout) })
    }
}
#[tokio::test]
async fn quiesce_failure_releases_and_offline_transfer_waits_for_evidence() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let request = json!({"appId":"app","expectedVersion":1,"owner":"paused"});
        let current = json!({"managed":true,"appId":"app","version":1,"owner":"core"});
        let failed = MockManaged {
            quiesce_failed: true,
            ..Default::default()
        };
        assert!(
            apply_transfer(
                &store,
                &ctx,
                &fence,
                &failed,
                "app",
                current.clone(),
                &request
            )
            .await
            .is_err()
        );
        assert_eq!(failed.transfers.load(Ordering::SeqCst), 0);
        assert_eq!(failed.resumes.load(Ordering::SeqCst), 1);
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .finance_pending("channel:app")
                .await
                .unwrap()
                .is_none()
        );
        let port = MockManaged::default();
        for _ in 0..2 {
            assert!(
                apply_transfer(
                    &store,
                    &ctx,
                    &fence,
                    &port,
                    "app",
                    current.clone(),
                    &request
                )
                .await
                .is_err()
            );
        }
        let mut writer = store.write(&ctx, &fence).await.unwrap();
        writer.lock_workflow().await.unwrap();
        let pending = timeout(Duration::from_secs(2), async {
            store
                .read(&ctx)
                .await
                .unwrap()
                .finance_pending("channel:app")
                .await
                .unwrap()
                .unwrap()
        })
        .await
        .unwrap();
        assert!(pending.unknown);
        drop(writer);
        let observed = json!({"managed":true,"appId":"app","version":2,"owner":"paused"});
        assert!(
            apply_transfer(&store, &ctx, &fence, &port, "app", observed, &request)
                .await
                .is_ok()
        );
        assert_eq!(port.transfers.load(Ordering::SeqCst), 1);
        assert_eq!(port.resumes.load(Ordering::SeqCst), 0);
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .finance_pending("channel:app")
                .await
                .unwrap()
                .is_none()
        );
    }
    isolated(scenario).await;
}
