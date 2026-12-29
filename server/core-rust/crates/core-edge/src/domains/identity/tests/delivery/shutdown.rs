use super::*;

pub(super) async fn logout(f: &Fixture) {
    run(
        &f.public,
        req("/api/auth/logout", "synthetic", Some(json!({}))),
        200,
    )
    .await;
}

#[tokio::test]
async fn hold_bypasses_pending_grant_cleanup_and_drains_its_receipt_on_stop() {
    async fn scenario(db: Database) {
        let stop = CancellationToken::new();
        let stopping = stop.clone();
        let grant = Uuid::new_v4();
        let deletion = Uuid::new_v4();
        let node = Router::new()
            .route(
                "/internal/legacy/quarantine",
                post(move |h: HeaderMap, Json(data): Json<Value>| {
                    let stopping = stopping.clone();
                    async move {
                        assert_eq!(data["deletionId"], deletion.to_string());
                        assert_eq!(data["hold"], true);
                        stopping.cancel();
                        Json(signed_quarantine_hold(
                            &h,
                            data["deletionId"].as_str().unwrap(),
                        ))
                    }
                }),
            )
            .route(
                "/internal/legacy/accept",
                post(move |Json(data): Json<Value>| async move {
                    assert_eq!(data, json!({"grantId":grant,"cancel":true}));
                    Json(json!({"grantId":grant,"status":"absent"}))
                }),
            );
        let f = fixture_with_receivers(&db, Arc::new(Dependencies), Some(node)).await;
        let target = *f.g.network.legacy.iter().next().unwrap();
        let upstream = Upstream {
            cookie: "fixture".into(),
            expires_at: now() + MONTH,
            subject: "old".into(),
            csrf: "fixture".into(),
            display_name: "test".into(),
            email: None,
            is_internal: false,
        };
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.reserve_auto_grant(&grant.to_string(), target, &upstream, &f.g.vault)
            .await
            .unwrap();
        tx.start_identity_effect(&deletion.to_string(), "delete", &target.to_string())
            .await
            .unwrap();
        tx.finish_identity_effect(&deletion.to_string(), "unknown")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        edge_tick_with_stop(&f, false, stop.clone()).await;
        assert!(stop.is_cancelled());
        let states = || async {
            sqlx::query_as::<_, (String, String, Option<String>)>(
                "SELECT kind,state,dispatch_result FROM control.identity_effect
                 WHERE legacy_target=$1 ORDER BY queue_no",
            )
            .bind(target)
            .fetch_all(&db.admin)
            .await
            .unwrap()
        };
        assert_eq!(
            states().await,
            vec![
                ("legacy_logout".into(), "ready".into(), None),
                (
                    "legacy_hold".into(),
                    "done".into(),
                    Some("delivered".into())
                ),
            ]
        );
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.release_isolation(deletion, target, "fixture")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        edge_tick(&f, true).await;
        assert_eq!(states().await[0].2.as_deref(), Some("delivered"));
    }
    isolated(scenario).await
}

#[tokio::test]
async fn stopped_worker_does_not_claim_and_committed_unsent_revoke_is_refunded_once() {
    async fn scenario(db: Database) {
        let receiver = Arc::new(Receiver::default());
        let f = fixture_with_receivers(&db, receiver.clone(), None).await;
        logout(&f).await;
        let stop = CancellationToken::new();
        stop.cancel();
        edge_tick_with_stop(&f, false, stop.clone()).await;
        let claimed: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.identity_effect WHERE dispatch_id IS NOT NULL",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(claimed, 0);
        let store = &f.g.store;
        let ctx = &f.g.ctx;
        let fence = ctx.claim(store, &call()).await.unwrap();
        let mut tx = store.write(ctx, &fence).await.unwrap();
        let attempt = Uuid::new_v4();
        assert!(
            tx.maintain_identity_until(false, &stop, attempt)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            tx.claim_available_change(&[], &[], &[], &[], &stop, attempt)
                .await
                .unwrap()
                .is_none()
        );
        let running = CancellationToken::new();
        let (id, cipher) = tx
            .maintain_identity_until(false, &running, attempt)
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        running.cancel();
        let outcome = f.g.revoke_pending(&id, cipher, &running).await;
        assert_eq!(outcome, DispatchOutcome::RevocationNotSent);
        let receipt = DispatchReceipt {
            id: &id,
            attempt,
            outcome,
        };
        for _ in 0..2 {
            store.register_result(ctx, &fence, &receipt).await.unwrap();
        }
        let row:(String,i32,i64)=sqlx::query_as("SELECT e.state,e.attempts,r.attempts FROM control.identity_effect e
            JOIN control.identity_revocations r ON e.wid=r.wid AND e.ref=r.session_id WHERE e.id='logout:s'")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(row, ("ready".into(), 0, 0));
        assert_eq!(f.counts.logout.load(SeqCst), 0);
        assert_eq!(receiver.calls.load(SeqCst), 0);
        edge_tick(&f, false).await;
        assert_eq!(f.counts.logout.load(SeqCst), 1);
        assert_eq!(
            store.register_result(ctx, &fence, &receipt).await,
            Err(CoreError::Conflict)
        );
    }
    isolated(scenario).await
}

#[tokio::test]
async fn shutdown_during_logout_registers_the_ack_after_contention_and_starts_no_delivery() {
    async fn scenario(db: Database) {
        let receiver = Arc::new(Receiver::default());
        let f = fixture_with_receivers(&db, receiver.clone(), None).await;
        logout(&f).await;
        f.counts.hold_logout.store(true, SeqCst);
        let stop = CancellationToken::new();
        let shutdown = async {
            tokio::time::timeout(Duration::from_secs(5), f.counts.logout_started.notified())
                .await
                .unwrap();
            let mut tx = db.admin.begin().await.unwrap();
            sqlx::query("SELECT id FROM control.identity_effect WHERE id='logout:s' FOR UPDATE")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            stop.cancel();
            f.counts.resume.notify_one();
            // Hold beyond one lock_timeout. Registration may retry, HTTP must not.
            tokio::time::sleep(Duration::from_millis(360)).await;
            tx.commit().await.unwrap();
        };
        tokio::join!(edge_tick_with_stop(&f, false, stop.clone()), shutdown);
        assert_eq!(f.counts.logout.load(SeqCst), 1);
        assert_eq!(receiver.calls.load(SeqCst), 0);
        let row:(String,String,i32)=sqlx::query_as("SELECT state,dispatch_result,attempts FROM control.identity_effect WHERE id='logout:s'")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(row, ("done".into(), "revoked".into(), 1));
        let next: (String, Option<Uuid>) = sqlx::query_as(
            "SELECT state,dispatch_id FROM control.identity_effect WHERE kind='revoked'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(next, ("ready".into(), None));
    }
    isolated(scenario).await
}

struct StopAfterFirst {
    stop: CancellationToken,
    calls: AtomicUsize,
}
impl IdentityChanges for StopAfterFirst {
    fn deliver<'a>(&'a self, _: &'a Change, _: &'a Call) -> Pending<'a, ()> {
        Box::pin(async move {
            self.calls.fetch_add(1, SeqCst);
            self.stop.cancel();
            tokio::time::sleep(Duration::from_millis(40)).await;
            Ok(())
        })
    }
}
#[tokio::test]
async fn shutdown_during_delivery_drains_first_ack_and_leaves_second_unclaimed() {
    async fn scenario(db: Database) {
        let stop = CancellationToken::new();
        let receiver = Arc::new(StopAfterFirst {
            stop: stop.clone(),
            calls: AtomicUsize::new(0),
        });
        let f = fixture_with_receivers(&db, receiver.clone(), None).await;
        let mut tx = f.g.write(&call()).await.unwrap();
        for id in ["a", "b"] {
            tx.queue_identity("profile", id).await.unwrap();
        }
        tx.commit().await.unwrap();
        edge_tick_with_stop(&f, false, stop).await;
        assert_eq!(receiver.calls.load(SeqCst), 1);
        let states: Vec<(String, Option<String>, bool)> = sqlx::query_as(
            "SELECT state,dispatch_result,dispatch_id IS NOT NULL
          FROM control.identity_effect WHERE kind='profile' ORDER BY queue_no",
        )
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            states,
            vec![
                ("done".into(), Some("delivered".into()), true),
                ("ready".into(), None, false)
            ]
        );
    }
    isolated(scenario).await
}
