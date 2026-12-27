//! D03 Android / Web remote push channels.
//!
//! Legacy Node (`server/personal-os/push.ts`, `docs/design/apns-push.md`) only
//! implements iOS APNs; Android and Web receive notifications over `/api/events`
//! SSE with local notifications, and `migrations/0400_sync_push.sql` defines
//! only `app.apns_devices` (`CHECK(platform='ios')`). Keep both channels
//! fail-closed with a named dependency error instead of returning fake success.
use super::missing;
use core_domain::{
    CoreError, Result,
    domains::sync_push::{Payload, ProviderResult},
};
use core_wire::domains::sync_push::Channel;

pub(super) fn prepare(channel: Channel) -> Result<Option<Payload>> {
    match channel {
        Channel::Android | Channel::Web => Err(missing("D03 Android / Web")),
        Channel::Apns | Channel::Activity => Err(CoreError::Invalid),
    }
}

pub(super) fn deliver(channel: Channel) -> Result<ProviderResult> {
    match channel {
        Channel::Android | Channel::Web => Err(missing("D03 Android / Web")),
        Channel::Apns | Channel::Activity => Err(CoreError::Invalid),
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests {
    use super::*;
    use crate::compose::push::{Content, Payloads};
    use crate::domains::sync_push::apns;
    use core_domain::{
        access::WorkspaceContext,
        domains::{
            devices::{Identity, Login},
            sync_push::{Pending, now_ms},
        },
        legacy_digest::hash,
        ports::Call,
    };
    use core_store::{
        Store, WriteTx,
        postgres::fixture::{call, isolated},
        test_support::workspace,
    };
    use core_wire::domains::sync_push::PushRef;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use uuid::Uuid;

    struct NeverCalled(AtomicUsize);
    impl Identity for NeverCalled {
        fn owner<'a>(&'a self, _: &'a WorkspaceContext, _: &'a Call) -> Pending<'a, Login> {
            unreachable!()
        }
        fn phone_active<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a str,
            _: &'a Call,
        ) -> Pending<'a, bool> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(true) })
        }
    }
    impl Payloads for NeverCalled {
        fn current<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a PushRef,
            _: &'a str,
            _: &'a apns::Sounds,
            _: &'a Call,
        ) -> Pending<'a, Option<Payload>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(None) })
        }
    }

    #[tokio::test]
    async fn android_and_web_channels_fail_closed_with_named_error() {
        let wid = Uuid::new_v4();
        let spy = Arc::new(NeverCalled(AtomicUsize::new(0)));
        let content = Content::new(workspace(wid, 1).0, spy.clone(), spy.clone());
        let expected = missing("D03 Android / Web");
        for channel in [Channel::Android, Channel::Web] {
            let event = PushRef {
                channel,
                version: Uuid::new_v4(),
                digest: hash("fixture"),
                event: "reply:1".into(),
                expires_ms: now_ms() + 60_000,
            };
            assert_eq!(
                content
                    .prepare(wid, &event, Some("live"), &call())
                    .await
                    .err(),
                Some(expected.clone())
            );
            assert_eq!(deliver(channel).err(), Some(expected.clone()));
        }
        assert_eq!(spy.0.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn android_and_web_outbox_entries_defer_without_fake_delivery() {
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
            let spy = Arc::new(NeverCalled(AtomicUsize::new(0)));
            let content = Content::new(ctx.clone(), spy.clone(), spy.clone());
            let now = now_ms();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.lock_workflow().await.unwrap();
            for channel in [Channel::Android, Channel::Web] {
                tx.queue_notification(
                    PushRef {
                        channel,
                        version: Uuid::new_v4(),
                        digest: hash("device"),
                        event: "reply:1".into(),
                        expires_ms: now + 60_000,
                    },
                    now - 1000,
                )
                .await
                .unwrap();
            }
            tx.commit().await.unwrap();

            for _ in 0..2 {
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                tx.lock_workflow().await.unwrap();
                let attempt = tx.claim_due("push", 1).await.unwrap().pop().unwrap();
                tx.commit().await.unwrap();
                let p: PushRef = serde_json::from_str(&attempt.payload_ref).unwrap();
                let err = content
                    .prepare(db.wid, &p, None, &call())
                    .await
                    .err()
                    .expect("missing channel must error");
                assert_eq!(err, missing("D03 Android / Web"));
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                tx.lock_workflow().await.unwrap();
                tx.end_preflight(&attempt, true).await.unwrap();
                tx.commit().await.unwrap();
            }

            let sent: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.outbox WHERE wid=$1 AND kind='push' AND state='sent'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            let ready: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.outbox WHERE wid=$1 AND kind='push' AND state='ready'",
            )
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(sent, 0);
            assert_eq!(ready, 2);
            assert_eq!(spy.0.load(Ordering::SeqCst), 0);
        })
        .await;
    }
}
