use super::*;
use core_store::{
    events::{Effect, EffectKey},
    postgres::fixture::Database,
};

async fn fixture(db: &Database) -> (AppState, WorkspaceContext, WriteFence) {
    let store = db.store().await;
    let (ctx, _) = workspace(db.wid, 1);
    let f = ctx.claim(&store, &call()).await.unwrap();
    db.seed(&store, &ctx, &f, SEED).await;
    let proof = Arc::new(Proof(ctx.clone(), AtomicBool::new(true)));
    let app = AppState::new(
        Default::default(),
        crate::http::Config {
            core_id: "public".into(),
            now: std::time::SystemTime::now,
        },
        store,
        proof,
    );
    (app, ctx, f)
}

#[tokio::test]
async fn imported_delete_fences_archive_and_cross_domain_writers_around_oss() {
    isolated(|db| delete_window(db, false)).await;
    isolated(|db| delete_window(db, true)).await;
}

async fn delete_window(db: Database, lost: bool) {
    let (app, ctx, f) = fixture(&db).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = Arc::new(LocalOss::default());
    server.retry.store(true, Ordering::SeqCst);
    server.lose_delete.store(lost, Ordering::SeqCst);
    let mut oss = storage("workspace");
    oss::localhost(&mut oss, listener.local_addr().unwrap());
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    oss.delete_gate = Some(gate.clone());
    let local = axum::Router::new()
        .route("/{*path}", axum::routing::any(object))
        .with_state(server.clone());
    let service = tokio::spawn(async move { axum::serve(listener, local).await.unwrap() });
    let proof = Arc::new(Proof(ctx.clone(), AtomicBool::new(true)));
    let app = app.with_service(Files {
        key: WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap(),
        objects: Some(oss),
        root: None,
        auth: proof.clone(),
        references: proof,
    });
    let files = app.service::<Files>().unwrap();
    let oss = files.objects.as_ref().unwrap();
    let store = app.store().unwrap();
    let id = Uuid::new_v4().to_string();
    let key = oss.key(&id).unwrap();
    db.seed(store,&ctx,&f,&format!("INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at)
        VALUES(app.current_wid(),'{key}',1);
        INSERT INTO app.bot_custom_avatars VALUES(app.current_wid(),'avatar','personal','fixture','image/png',16,'data',1)")).await;
    let router = crate::http::router(&[ROUTES], app.clone());
    let post = async |index: usize| {
        let bytes = if index == 0 {
            let mut bytes = vec![0; PART];
            bytes[..4].copy_from_slice(b"PK\x03\x04");
            bytes
        } else {
            vec![1]
        };
        let body = json!({"name":"sample.zip","size":PART+1,"botId":"b","uploadId":id,"part":index,"data":STANDARD.encode(bytes)});
        let req = Request::post("/api/attachments/archive")
            .body(Body::from(body.to_string()))
            .unwrap();
        router.clone().oneshot(req).await.unwrap().status()
    };
    // Imported pending key with no outbox yet must reject part zero.
    assert_eq!(post(0).await, StatusCode::CONFLICT);
    let mut tx = store.write(&ctx, &f).await.unwrap();
    tx.lock_workflow().await.unwrap();
    tx.queue_deletions(now_ms()).await.unwrap();
    let attempt = tx.claim_due(DELETE, 1).await.unwrap().pop().unwrap();
    tx.commit().await.unwrap();
    let external = async || {
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert_eq!(
            tx.guard_attachment_object_reference(&key).await,
            Err(CoreError::Conflict)
        );
        assert_eq!(
            tx.stage_object(&id, &key, 1).await,
            Err(CoreError::Conflict)
        );
        assert_eq!(
            tx.confirm_object(&id, &key, "changed").await,
            Err(CoreError::Conflict)
        );
        assert_eq!(
            tx.attach_avatar_object("avatar", &key).await,
            Err(CoreError::Conflict)
        );
    };
    let writers = async {
        // Stop the actual worker before DELETE and after the reply but
        // before registration. Other writers can lock the workflow both times.
        for sent in [false, true] {
            gate.wait().await;
            let reserved: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.outbox o JOIN app.bot_object_reservations r
                ON r.wid=o.wid AND r.object_key=o.payload_ref AND r.token='d14:'||o.attempt_id::text
                WHERE o.kind='attachment.delete' AND o.state='sending' AND r.object_key=$1)",
            )
            .bind(&key)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(reserved);
            assert_eq!(
                server.deletes.load(Ordering::SeqCst),
                usize::from(sent && !lost)
            );
            assert_eq!(post(1).await, StatusCode::CONFLICT);
            external().await;
            gate.wait().await;
        }
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        tokio::try_join!(
            objects::execute(&app, &ctx, &f, &files, oss, attempt, &app.shutdown),
            async {
                writers.await;
                Ok(())
            }
        )
    })
    .await
    .unwrap()
    .unwrap();
    let mut read = store.read(&ctx).await.unwrap();
    assert_eq!(
        read.effect_state(&object_effect(DELETE, &key).unwrap())
            .await
            .unwrap(),
        Some(if lost {
            EffectState::Unknown
        } else {
            EffectState::Sent
        })
    );
    assert!(!read.object_referenced(&key).await.unwrap());
    assert!(read.attachment(&id).await.unwrap().is_none());
    assert!(server.puts.lock().unwrap().is_empty());
    drop(read);
    if lost {
        external().await;
    }
    service.abort();
}

#[tokio::test]
async fn legacy_first_part_blocks_delete_and_ready_puts_and_all_rounds_are_guarded() {
    async fn run(db: Database) {
        let (app, ctx, f) = fixture(&db).await;
        let store = app.store().unwrap();
        let id = Uuid::new_v4().to_string();
        let oss = storage("workspace");
        let key = oss.key(&id).unwrap();
        let input = |index| Upload {
            file: core_wire::domains::attachments::File {
                id: id.clone(),
                name: "file.zip".into(),
                mime: "application/zip".into(),
                size: (PART + 1) as i64,
                bot_id: "b".into(),
            },
            ciphertext: "encrypted".into(),
            part: Some(Part {
                index,
                count: 2,
                digest: format!("{index}"),
            }),
        };
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.save_attachment(input(0), "fixture", 0, Some(&key))
            .await
            .unwrap();
        assert!(tx.object_referenced(&key).await.unwrap());
        tx.commit().await.unwrap();
        db.seed(
            store,
            &ctx,
            &f,
            &format!(
                "UPDATE app.archive_upload SET object_key=NULL;
            INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at) VALUES
            (app.current_wid(),'{key}',1),(app.current_wid(),'ready-put',1)"
            ),
        )
        .await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        assert!(tx.object_referenced(&key).await.unwrap());
        assert!(matches!(
            tx.save_attachment(input(1), "fixture", 0, Some(&key)).await,
            Err(CoreError::Conflict)
        ));
        for (kind, payload) in [(PUT, "ready-put"), (DELETE, "later-round")] {
            tx.enqueue(Effect {
                wid: db.wid,
                key: EffectKey::new(kind, &hash(payload), "oss", 7).unwrap(),
                kind: kind.into(),
                payload_ref: payload.into(),
                due_ms: 1,
            })
            .await
            .unwrap();
        }
        assert_eq!(
            tx.guard_attachment_object_reference("later-round").await,
            Err(CoreError::Conflict)
        );
        tx.queue_deletions(now_ms()).await.unwrap();
        assert!(
            tx.effect_state(&object_effect(DELETE, "ready-put").unwrap())
                .await
                .unwrap()
                .is_none()
        );
        let a = tx
            .claim_object(&object_effect(DELETE, &key).unwrap())
            .await
            .unwrap()
            .unwrap();
        tx.sending(&a).await.unwrap();
        assert!(!tx.reserve_attachment_delete(&a).await.unwrap());
        ObjectResult(&a, Applied::Referenced)
            .finish_unsent(&mut tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM app.archive_part WHERE id=$1")
            .bind(&id)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(count, 1);
    }
    isolated(run).await
}
