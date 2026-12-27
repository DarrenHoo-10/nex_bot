use super::*;
use axum::http::StatusCode;

#[tokio::test]
async fn grant_cleanup_and_session_logout_have_independent_fifo_queues() {
    for block_grants in [true, false] {
        isolated(move |db| async move {
            let offline = Arc::new(AtomicBool::new(true));
            let grants = Arc::new(AtomicUsize::new(0));
            let logouts = Arc::new(AtomicUsize::new(0));
            let held = offline.clone();
            let cancels = grants.clone();
            let down = offline.clone();
            let exits = logouts.clone();
            let node = Router::new()
                .route(
                    "/internal/legacy/accept",
                    post(move |Json(data): Json<Value>| {
                        let blocked = block_grants && held.load(SeqCst);
                        cancels.fetch_add(1, SeqCst);
                        async move {
                            assert_eq!(data["cancel"], true);
                            if blocked {
                                return Err(StatusCode::SERVICE_UNAVAILABLE);
                            }
                            Ok(Json(json!({"grantId":data["grantId"],"status":"revoked"})))
                        }
                    }),
                )
                .route(
                    "/internal/legacy/logout",
                    post(move || {
                        let blocked = !block_grants && down.load(SeqCst);
                        exits.fetch_add(1, SeqCst);
                        async move {
                            if blocked {
                                return Err(StatusCode::SERVICE_UNAVAILABLE);
                            }
                            Ok(Json(json!({"ok":true})))
                        }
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
            // The failing queue is always older and has a waiting follower.
            for is_grant in [block_grants, block_grants, !block_grants] {
                let id = Uuid::new_v4().to_string();
                if is_grant {
                    tx.reserve_auto_grant(&id, target, &upstream, &f.g.vault)
                        .await
                        .unwrap();
                } else {
                    tx.queue_identity("legacy_logout", &json!([target, id, 1]).to_string())
                        .await
                        .unwrap();
                }
            }
            tx.commit().await.unwrap();
            let states = || async {
                sqlx::query_scalar::<_, String>(
                    "SELECT state FROM control.identity_effect
                    WHERE legacy_target=$1 ORDER BY queue_no",
                )
                .bind(target)
                .fetch_all(&db.admin)
                .await
                .unwrap()
            };
            edge_tick(&f, true).await;
            assert_eq!(grants.load(SeqCst), 1);
            assert_eq!(logouts.load(SeqCst), 1);
            assert_eq!(states().await, ["ready", "ready", "done"]);
            offline.store(false, SeqCst);
            edge_tick(&f, true).await;
            assert_eq!(states().await, ["done", "done", "done"]);
            assert_eq!(grants.load(SeqCst), if block_grants { 3 } else { 1 });
            assert_eq!(logouts.load(SeqCst), if block_grants { 1 } else { 3 });
        })
        .await;
    }
}
