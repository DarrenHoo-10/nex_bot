use super::*;
use std::{cell::Cell, future::pending, io::ErrorKind};
use tokio::time::{Instant, timeout};

#[tokio::test]
async fn attempts_and_wall_time_are_bounded() {
    let revoked = CancellationToken::new();
    let count = Cell::new(0);
    let start = Instant::now();
    let result: Result<()> = retry(&revoked, || async {
        count.set(count.get() + 1);
        Err(if count.get() == 1 {
            CoreError::Timeout
        } else {
            CoreError::Busy
        })
    })
    .await;
    assert_eq!(result, Err(CoreError::UnknownEffect));
    assert_eq!(count.get(), ATTEMPTS);
    assert!(start.elapsed() >= Duration::from_millis(350));

    let result: Result<()> = timeout(BUDGET + Duration::from_secs(1), retry(&revoked, pending))
        .await
        .expect("in-flight deadline");
    assert_eq!(result, Err(CoreError::UnknownEffect));
}

#[tokio::test]
async fn permanent_errors_and_revocation_stop_immediately() {
    let revoked = CancellationToken::new();
    for error in [
        CoreError::StaleFence,
        CoreError::Conflict,
        CoreError::Internal,
        CoreError::Forbidden,
    ] {
        let mut calls = 0;
        let result: Result<()> = retry(&revoked, || {
            calls += 1;
            std::future::ready(Err(error.clone()))
        })
        .await;
        assert_eq!(result, Err(error));
        assert_eq!(calls, 1);
    }
    let mut calls = 0;
    let result: Result<()> = retry(&revoked, || {
        calls += 1;
        revoked.cancel();
        std::future::ready(Err(CoreError::Busy))
    })
    .await;
    assert_eq!(result, Err(CoreError::StaleFence));
    assert_eq!(calls, 1);
    let result: Result<()> = retry(&revoked, || async { panic!("revoked write") }).await;
    assert_eq!(result, Err(CoreError::StaleFence));
}

#[test]
fn only_registration_commit_retries_lost_acknowledgements() {
    let lost = || sqlx::Error::Io(ErrorKind::ConnectionReset.into());
    assert_eq!(db_error(lost()), CoreError::Internal);
    assert_eq!(commit_error(lost()), CoreError::Busy);
    assert_eq!(commit_error(sqlx::Error::RowNotFound), CoreError::Internal);
}

#[cfg(feature = "test-support")]
mod postgres {
    use super::*;
    use crate::{
        events::{Effect, EffectKey},
        postgres::fixture::{call, isolated},
        test_support::workspace,
    };
    use std::sync::Mutex;

    const HEAD: &str =
        "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())";

    // Discard the first successful COMMIT response after PostgreSQL has
    // actually made the transaction durable. Replay the identical input.
    async fn lose_ack<R: Registration>(
        store: &PgStore,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        record: &R,
    ) -> Result<R::Output> {
        let mut calls = 0;
        let result = retry(&store.permit.revoked, || {
            calls += 1;
            let first = calls == 1;
            async move {
                let value = store.record_once(ctx, fence, record).await?;
                if first {
                    return Err(commit_error(sqlx::Error::Io(
                        ErrorKind::UnexpectedEof.into(),
                    )));
                }
                Ok(value)
            }
        })
        .await;
        assert_eq!(calls, 2);
        result
    }

    #[tokio::test]
    async fn lost_commit_response_replays_exact_outbox_attempt_and_change_once() {
        isolated(|db| async move {
            let store = db.store().await;
            let ctx = workspace(db.wid, 1).0;
            let fence = ctx.claim(&store, &call()).await.expect("claim");
            db.seed(&store, &ctx, &fence, HEAD).await;
            let mut tx = store.write(&ctx, &fence).await.expect("write");
            tx.enqueue(Effect {
                wid: db.wid,
                key: EffectKey::new("post", "event", "recipient", 0).expect("key"),
                kind: "post".into(), payload_ref: "ref".into(), due_ms: 1,
            }).await.expect("stage");
            let mut attempt = tx.claim_due("post", 1).await.expect("claim due").pop().expect("attempt");
            tx.sending(&attempt).await.expect("sending");
            tx.commit().await.expect("send once");

            let sent = OutboxResult::Sent(&attempt, "ack");
            lose_ack(&store, &ctx, &fence, &sent).await.expect("replay");
            assert_eq!(store.register_result(&ctx, &fence, &OutboxResult::Sent(&attempt, "other")).await, Err(CoreError::Conflict));
            attempt.attempt_id = Uuid::new_v4();
            assert_eq!(store.register_result(&ctx, &fence, &OutboxResult::Sent(&attempt, "ack")).await, Err(CoreError::StaleFence));
            let row: (String, String, i32) = sqlx::query_as("SELECT state,receipt_ref,attempts FROM app.outbox")
                .fetch_one(&db.admin).await.expect("outbox");
            assert_eq!(row, ("sent".into(), "ack".into(), 1));

            let mut delivery = DeliveryChange {
                source: "peer", event_key: "event", hash: RequestHash::of(b"payload"), receipt_id: "ack",
                change: Change { kind: "delivered".into(), created_ms: 1 },
            };
            assert_eq!(lose_ack(&store, &ctx, &fence, &delivery).await, Ok("ack".into()));
            delivery.hash = RequestHash::of(b"different");
            assert_eq!(store.register_result(&ctx, &fence, &delivery).await, Err(CoreError::InputMismatch));
            let counts: (i64,i64) = sqlx::query_as("SELECT (SELECT count(*) FROM app.sync_event WHERE kind='delivered'), (SELECT count(*) FROM app.inbound_receipt)")
                .fetch_one(&db.admin).await.expect("one event and receipt");
            assert_eq!(counts, (1,1));
        }).await;
    }

    struct Refresh<const IMMEDIATE: bool> {
        key: &'static str,
        privacy: bool,
    }
    impl<const IMMEDIATE: bool> sealed::Sealed for Refresh<IMMEDIATE> {}
    impl<const IMMEDIATE: bool> Registration for Refresh<IMMEDIATE> {
        type Output = ();
        const IMMEDIATE_SYNC: bool = IMMEDIATE;
        async fn record(&self, tx: &mut PgWrite) -> Result<()> {
            if tx
                .accept_delivery(
                    "refresh",
                    self.key,
                    RequestHash::of(self.key.as_bytes()),
                    self.key,
                )
                .await?
                .is_some()
            {
                return Ok(());
            }
            sqlx::query("INSERT INTO app.user_preferences VALUES(app.current_wid(),$1,'{}',1,0)")
                .bind(self.key)
                .execute(tx.connection())
                .await
                .map_err(db_error)?;
            if self.privacy {
                sqlx::query("SELECT control.mark_sync_privacy()")
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn replay_batches_only_plain_refreshes_and_preserves_immediate_cursors() {
        use crate::events::Cursor;
        isolated(|db| async move {
            let store = db.single_store().await;
            let ctx = workspace(db.wid, 1).0;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            db.seed(&store, &ctx, &fence, HEAD).await;
            let published = store.watch_sync();
            let mut pending = store.watch_sync_outbox();
            for key in ["one", "two"] {
                let record = Refresh::<false> {
                    key,
                    privacy: false,
                };
                lose_ack(&store, &ctx, &fence, &record).await.unwrap();
                assert!(pending.has_changed().unwrap());
                pending.borrow_and_update();
            }
            assert!(!published.has_changed().unwrap());
            let counts: (i64, i64, i64) = sqlx::query_as(
                "SELECT (SELECT count(*) FROM app.inbound_receipt),
                        (SELECT count(*) FROM app.user_preferences),
                        (SELECT count(*) FROM control.sync_outbox)",
            )
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(counts, (2, 2, 2));

            let immediate = Refresh::<true> {
                key: "immediate",
                privacy: false,
            };
            lose_ack(&store, &ctx, &fence, &immediate).await.unwrap();
            assert_eq!(*published.borrow(), Some(Cursor(1)));
            let private = Refresh::<false> {
                key: "private",
                privacy: true,
            };
            lose_ack(&store, &ctx, &fence, &private).await.unwrap();
            assert_eq!(*published.borrow(), Some(Cursor(2)));
            let ordered = DeliveryChange {
                source: "peer",
                event_key: "event",
                hash: RequestHash::of(b"state"),
                receipt_id: "ack",
                change: Change {
                    kind: "state".into(),
                    created_ms: 1,
                },
            };
            lose_ack(&store, &ctx, &fence, &ordered).await.unwrap();
            assert_eq!(*published.borrow(), Some(Cursor(3)));
            assert!(store.has_pending_sync(&ctx).await.unwrap());
            assert!(!store.publish_sync(&ctx, &fence).await.unwrap());
            assert_eq!(*published.borrow(), Some(Cursor(4)));
            assert!(!pending.has_changed().unwrap());
            assert!(!store.has_pending_sync(&ctx).await.unwrap());
            let epoch: i64 = sqlx::query_scalar("SELECT privacy_epoch FROM app.sync_head")
                .fetch_one(&db.admin)
                .await
                .unwrap();
            assert_eq!(epoch, 1);
        })
        .await;
    }

    struct BusyWrite(Mutex<Vec<String>>);
    impl sealed::Sealed for BusyWrite {}
    impl Registration for BusyWrite {
        type Output = ();
        async fn record(&self, tx: &mut PgWrite) -> Result<()> {
            let id = sqlx::query_scalar("SELECT pg_current_xact_id()::text")
                .fetch_one(tx.connection())
                .await
                .map_err(db_error)?;
            self.0.lock().expect("attempts").push(id);
            tx.accept_delivery("peer", "event", RequestHash::of(b"input"), "ack")
                .await?;
            Err(CoreError::Busy)
        }
    }

    #[tokio::test]
    async fn exhaustion_rolls_back_each_fresh_write_and_never_reclaims_authority() {
        isolated(|db| async move {
            let store = db.single_store().await;
            let ctx = workspace(db.wid, 1).0;
            let fence = ctx.claim(&store, &call()).await.expect("claim");
            db.seed(&store, &ctx, &fence, HEAD).await;
            let record = BusyWrite(Mutex::default());
            assert_eq!(
                store.register_result(&ctx, &fence, &record).await,
                Err(CoreError::UnknownEffect)
            );
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM app.inbound_receipt")
                .fetch_one(&db.admin)
                .await
                .expect("rollback");
            assert_eq!(count, 0);
            db.phase("RUST_ACTIVE").await;
            assert_eq!(
                store.register_result(&ctx, &fence, &record).await,
                Err(CoreError::StaleFence)
            );
            let ids = record.0.into_inner().expect("ids");
            assert_eq!(ids.len(), ATTEMPTS as usize);
            assert_eq!(
                ids.into_iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len(),
                ATTEMPTS as usize
            );
        })
        .await;
    }
}
