use super::*;
use tokio::sync::Notify;

#[tokio::test]
async fn g_revocation_during_image_generation_discards_paid_bytes_with_a_receipt() {
    isolated(|db| late_image(db, "", "session_revoked", false)).await;
}

#[tokio::test]
async fn cancelling_an_in_flight_task_discards_the_paid_image() {
    isolated(|db| late_image(db, "status='cancelling'", "cancelled", false)).await;
}

#[tokio::test]
async fn cancelled_task_cannot_receive_a_late_image() {
    isolated(|db| {
        late_image(
            db,
            "status='cancelled',ended_at=50,run_generation=run_generation+1",
            "cancelled",
            false,
        )
    })
    .await;
}

#[tokio::test]
async fn completed_task_cannot_receive_a_late_image() {
    isolated(|db| late_image(db, "status='succeeded',ended_at=50", "ended", false)).await;
}

#[tokio::test]
async fn a_new_generation_cannot_receive_the_previous_runs_image() {
    isolated(|db| late_image(db, "run_generation=run_generation+1", "superseded", false)).await;
}

#[tokio::test]
async fn cancellation_between_registration_attempts_rolls_back_the_first_save() {
    isolated(|db| {
        late_image(
            db,
            "status='cancelling',run_generation=run_generation+1",
            "cancelled",
            true,
        )
    })
    .await;
}

async fn late_image(db: Database, update: &str, reason: &str, during_retry: bool) {
    let (state, ctx, fence) = fixture(&db).await;
    let links = Arc::new(Adapters {
        busy_writes: usize::from(during_retry),
        ..Default::default()
    });
    let state = state.with_service(Models::new(
        Arc::new(WorkspaceCipher::from_root(&[42; 32], None).unwrap()),
        links.clone(),
        true,
    ));
    let store = state.store().unwrap();
    let app = crate::http::router(&[ROUTES], state.clone());
    db.seed(store, &ctx, &fence, IMAGE_TASK).await;

    let posts = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let provider = axum::Router::new().route(
        "/images/generations",
        post({
            let posts = posts.clone();
            let started = started.clone();
            let release = release.clone();
            move || {
                let first = posts.fetch_add(1, Ordering::Relaxed) == 0;
                let started = started.clone();
                let release = release.clone();
                async move {
                    if first {
                        started.notify_one();
                        release.notified().await;
                    }
                    axum::Json(json!({"data":[{"b64_json":"iVBORw0KGgo="}]}))
                }
            }
        }),
    );
    let (endpoint, server) = serve_fake(provider).await;
    let config =
        json!({"provider":"openai","endpoint":endpoint,"model":"a","apiKey":"SYNTHETIC_KEY_16"});
    assert_eq!(post_json(&app, "owner", "/api/config", config).await.0, 200);
    assert_eq!(
        post_json(
            &app,
            "owner",
            "/api/models/images",
            json!({"connectionId":"default","models":["a"],"version":0})
        )
        .await
        .0,
        200
    );
    let models = state.service::<Models>().unwrap();
    let args = json!({"prompt":"private prompt"});
    let mut tx = store.write(&ctx, &fence).await.unwrap();
    let target = tx.image_target("image-task".into()).await.unwrap();
    drop(tx);

    let change = async {
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .unwrap();
        if during_retry {
            release.notify_one();
            tokio::time::timeout(Duration::from_secs(5), links.busy_image.notified())
                .await
                .unwrap();
        }
        if reason == "session_revoked" {
            links.remote_denied.store(true, Ordering::SeqCst);
        } else {
            db.seed(
                store,
                &ctx,
                &fence,
                &format!("UPDATE app.tasks SET {update} WHERE id='image-task'"),
            )
            .await;
        }
        if !during_retry {
            release.notify_one();
        }
    };
    let (result, _) = tokio::join!(models.generate(store, &ctx, &fence, "paid", &args), change);
    if reason == "session_revoked" {
        assert!(matches!(result, Err(CoreError::Forbidden)));
        links.remote_denied.store(false, Ordering::SeqCst);
    } else {
        assert!(
            matches!(result,Err(CoreError::Legacy { status:409, message, .. }) if message.contains("已丢弃"))
        );
    }
    assert_eq!(
        links.image_writes.load(Ordering::Relaxed),
        usize::from(during_retry)
    );
    let id: Uuid = sqlx::query_scalar(
        "SELECT attempt_id FROM app.outbox WHERE kind='models.image:paid' AND attempts=1
         AND state='sent' AND receipt_ref=$1",
    )
    .bind(ImageResult::DISCARDED)
    .fetch_one(&db.admin)
    .await
    .unwrap();

    // A lost acknowledgment must reproduce the discard, even if the task
    // is now running again. Neither path can save or return the bytes.
    if !matches!(reason, "superseded" | "session_revoked") {
        assert!(matches!(
            models
                .generate(store, &ctx, &fence, "inactive", &args)
                .await,
            Err(CoreError::Forbidden)
        ));
    }
    db.seed(
        store,
        &ctx,
        &fence,
        "UPDATE app.tasks SET status='running',ended_at=NULL,
        run_generation=run_generation+1 WHERE id='image-task'",
    )
    .await;
    let attempt = Attempt {
        key: EffectKey::new("models.image", "paid", "provider", 0).unwrap(),
        kind: "models.image:paid".into(),
        payload_ref: "paid".into(),
        attempt_id: id,
    };
    let observed = ImageResult {
        attempt: &attempt,
        links: links.as_ref(),
        target: &target,
        model_id: "a",
        mime: "image/png",
        bytes: b"private bytes",
    };
    assert_eq!(
        store
            .register_result(&ctx, &fence, &observed)
            .await
            .unwrap(),
        ImageResult::DISCARDED
    );
    let mut tx = store.write(&ctx, &fence).await.unwrap();
    assert_eq!(
        observed.mark_unsaved(&mut tx).await.unwrap().as_deref(),
        Some(ImageResult::DISCARDED)
    );
    tx.commit().await.unwrap();
    assert!(matches!(
        models.generate(store, &ctx, &fence, "paid", &args).await,
        Err(CoreError::Conflict)
    ));
    let audit: String = sqlx::query_scalar(
        "SELECT receipt_id FROM app.inbound_receipt
        WHERE source='discard-audit' AND event_key='paid'",
    )
    .fetch_one(&db.admin)
    .await
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&audit).unwrap(),
        json!({"attemptId":id, "runGeneration":0, "reason":reason})
    );
    let clean: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT FROM app.inbound_receipt WHERE source='image-fixture')
        AND NOT EXISTS(SELECT FROM app.chat_attachments) AND NOT EXISTS(SELECT FROM app.message)
        AND (SELECT count(*) FROM app.outbox WHERE kind LIKE 'models.image:%')=1",
    )
    .fetch_one(&db.admin)
    .await
    .unwrap();
    assert!(clean);
    assert_eq!(
        links.image_writes.load(Ordering::Relaxed),
        usize::from(during_retry)
    );
    assert_eq!(posts.load(Ordering::Relaxed), 1);
    server.abort();
}

#[tokio::test]
async fn final_reconciliation_only_discards_when_it_can_verify_the_task_stopped() {
    isolated(|db| async move {
        let (state, ctx, fence) = fixture(&db).await;
        let store = state.store().unwrap();
        let links = Arc::new(Adapters::default());
        let models = Models::new(
            Arc::new(WorkspaceCipher::from_root(&[42; 32], None).unwrap()),
            links.clone(),
            true,
        );
        let req = Request {
            store,
            ctx: &ctx,
            authority: Authority::Granted(&fence),
            models: &models,
        };
        db.seed(store, &ctx, &fence, IMAGE_TASK).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let target = tx.image_target("image-task".into()).await.unwrap();
        let stopped = req.begin(tx, "models.image", "stopped", 200).await.unwrap();
        let removed = req
            .begin(req.write().await.unwrap(), "models.image", "removed", 200)
            .await
            .unwrap();
        for (attempt, change, expected) in [
            (
                &stopped,
                "UPDATE app.tasks SET status='failed',ended_at=50 WHERE id='image-task'",
                Some(ImageResult::DISCARDED),
            ),
            (
                &removed,
                "DELETE FROM app.tasks WHERE id='image-task'",
                None,
            ),
        ] {
            db.seed(store, &ctx, &fence, change).await;
            let result = ImageResult {
                attempt,
                links: links.as_ref(),
                target: &target,
                model_id: "a",
                mime: "image/png",
                bytes: b"paid",
            };
            if expected.is_none() {
                assert_eq!(
                    store.register_result(&ctx, &fence, &result).await,
                    Err(CoreError::Forbidden)
                );
            }
            let mut tx = req.write().await.unwrap();
            assert_eq!(
                result.mark_unsaved(&mut tx).await.unwrap().as_deref(),
                expected
            );
            tx.commit().await.unwrap();
        }
        let states: Vec<(String, String)> = sqlx::query_as(
            "SELECT payload_ref,state FROM app.outbox
             WHERE kind LIKE 'models.image:%' ORDER BY payload_ref",
        )
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            states,
            [
                ("removed".into(), "unknown".into()),
                ("stopped".into(), "sent".into())
            ]
        );
        assert_eq!(links.image_writes.load(Ordering::Relaxed), 0);
    })
    .await;
}

/// Calls of one turn run in parallel, so another one may wait for approval
/// while the image is made. The run is still alive and keeps what it paid for.
#[tokio::test]
async fn image_is_kept_while_the_run_waits_for_approval_or_a_queued_message() {
    isolated(|db| async move {
        let (state, ctx, fence) = fixture(&db).await;
        let store = state.store().unwrap();
        let links = Arc::new(Adapters::default());
        let models = Models::new(
            Arc::new(WorkspaceCipher::from_root(&[42; 32], None).unwrap()),
            links.clone(),
            true,
        );
        let req = Request {
            store,
            ctx: &ctx,
            authority: Authority::Granted(&fence),
            models: &models,
        };
        db.seed(store, &ctx, &fence, IMAGE_TASK).await;
        let become_status = async |status: &str| {
            let sql = format!("UPDATE app.tasks SET status='{status}' WHERE id='image-task'");
            db.seed(store, &ctx, &fence, &sql).await;
        };
        for (operation, started, finished, kept) in [
            ("asked-later", "running", "awaiting_approval", true),
            (
                "asked-first",
                "awaiting_approval",
                "awaiting_approval",
                true,
            ),
            ("steered", "awaiting_approval", "queued", true),
            ("paused", "running", "paused", false),
            ("uncertain", "running", "needs_reconciliation", false),
        ] {
            become_status(started).await;
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let target = tx.image_target("image-task".into()).await.unwrap();
            let attempt = req.begin(tx, "models.image", operation, 200).await.unwrap();
            become_status(finished).await;
            let result = ImageResult {
                attempt: &attempt,
                links: links.as_ref(),
                target: &target,
                model_id: "a",
                mime: "image/png",
                bytes: operation.as_bytes(),
            };
            let receipt = store.register_result(&ctx, &fence, &result).await.unwrap();
            assert_eq!(receipt != ImageResult::DISCARDED, kept, "{operation}");
        }
        assert_eq!(links.image_writes.load(Ordering::Relaxed), 3);
        for status in ["paused", "needs_reconciliation", "cancelling"] {
            become_status(status).await;
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert!(matches!(
                tx.image_target("image-task".into()).await,
                Err(CoreError::Forbidden)
            ));
        }
    })
    .await;
}
