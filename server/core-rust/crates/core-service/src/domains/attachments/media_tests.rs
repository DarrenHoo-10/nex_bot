use super::*;
use core_store::postgres::fixture::Database;

const GROUP: &str =
    "INSERT INTO app.native_groups(wid,id,name,rules,version,archived,read_seq,updated_at)
    VALUES(app.current_wid(),'g','group','{}',1,0,0,1)";

#[tokio::test]
async fn media_keeps_bytes_until_matching_get_and_cleans_up_after_withdrawal() {
    async fn scenario(db: Database, owner: ObjectOwner) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Arc::new(LocalOss::default());
        server.retry.store(true, Ordering::SeqCst);
        let mut oss = storage("workspace");
        oss::localhost(&mut oss, listener.local_addr().unwrap());
        let local = axum::Router::new()
            .route("/{*path}", axum::routing::any(object))
            .with_state(server.clone());
        let service = tokio::spawn(async move { axum::serve(listener, local).await.unwrap() });
        let proof = Arc::new(Proof(ctx.clone(), AtomicBool::new(true)));
        let mut files = fixture_files(ctx.clone());
        let id = Uuid::new_v4().to_string();
        let payload = files.key.encrypt("YWJj").unwrap();
        let object_id = owner.object_id(&id);
        let key = oss.key(&object_id).unwrap();
        let now = now_ms();
        let (table,insert,delete)=match owner {
            ObjectOwner::Group=>("group_files",
                format!("{GROUP};INSERT INTO app.group_files(wid,id,group_id,session_id,name,size,mime,ciphertext,created_at)
                    VALUES(app.current_wid(),'{id}','g','s','a.txt',3,'text/plain','{payload}',{now})"),
                "DELETE FROM app.native_groups WHERE id='g'"),
            ObjectOwner::Cli=>("cli_agent_images",
                format!("INSERT INTO app.cli_agent_images(wid,id,device_id,origin,mime,size,ciphertext,created_at,published)
                    VALUES(app.current_wid(),'{id}','d','https://example.invalid','image/png',3,'{payload}',{now},1)"),
                "DELETE FROM app.cli_agent_images"),
            ObjectOwner::Chat=>unreachable!(),
        };
        db.seed(&store, &ctx, &fence, &insert).await;
        let plan = store
            .read(&ctx)
            .await
            .unwrap()
            .plan_media_sweep(now, None)
            .await
            .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(!tx.sweep_media(plan).await.unwrap());
        assert!(tx.commit().await.unwrap().effects.is_empty());
        files.objects = Some(oss);
        let app = AppState::new(
            Default::default(),
            crate::http::Config {
                core_id: "public".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            proof,
        )
        .with_service(files);
        let run = || jobs::Run {
            state: app.clone(),
            context: ctx.clone(),
            fence: fence.clone(),
            stop: Default::default(),
            phase: jobs::Phase::Recover,
        };
        objects::sweep(run()).await.unwrap();
        let put = object_effect(PUT, &key).unwrap();
        // A non-overwriting PUT can see a different body at the same path.
        *server.data.lock().unwrap() = Some(Bytes::from_static(b"other"));
        objects::drain(run()).await.unwrap();
        let sql = format!(
            "SELECT ciphertext,upload_key,object_key,ciphertext_hash FROM app.{table} WHERE id=$1"
        );
        let read = || {
            sqlx::query_as::<_, (String, Option<String>, Option<String>, Option<String>)>(&sql)
                .bind(&id)
                .fetch_one(&db.admin)
        };
        assert_eq!(
            read().await.unwrap(),
            (payload.clone(), Some(key.clone()), None, None)
        );
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .effect_state(&put)
                .await
                .unwrap(),
            Some(EffectState::Unknown)
        );
        // A later successful read recovers without another PUT.
        *server.data.lock().unwrap() = Some(Bytes::from(payload.clone()));
        db.seed(&store,&ctx,&fence, &format!("INSERT INTO app.attachment_probe(wid,effect_key,attempt_id,checks,next_check,owner_boot)
             SELECT wid,effect_key,attempt_id,8,0,'{}' FROM app.outbox WHERE state='unknown'",fence.owner_boot())).await;
        objects::sweep(run()).await.unwrap();
        assert_eq!(server.puts.lock().unwrap().len(), 1);
        assert_eq!(
            read().await.unwrap(),
            (String::new(), None, Some(key.clone()), Some(hash(&payload)))
        );
        let files = app.service::<Files>().unwrap();
        assert_eq!(
            files
                .read_object(&object_id, &key, &hash(&payload))
                .await
                .unwrap(),
            payload
        );
        // A stale delete record cannot remove an existing file.
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at)
             VALUES(app.current_wid(),'{key}',1)"
            ),
        )
        .await;
        objects::drain(run()).await.unwrap();
        assert_eq!(server.deletes.load(Ordering::SeqCst), 0);
        db.seed(&store, &ctx, &fence, delete).await;
        objects::drain(run()).await.unwrap();
        assert_eq!(server.deletes.load(Ordering::SeqCst), 1);
        service.abort();
    }
    isolated(|db| scenario(db, ObjectOwner::Group)).await;
    isolated(|db| scenario(db, ObjectOwner::Cli)).await;
}

#[tokio::test]
async fn media_batch_skips_direct_keys_and_withdrawal_beats_late_put() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let oss = storage("workspace");
        let now = now_ms();
        db.seed(&store,&ctx,&fence,&format!("{GROUP};
            INSERT INTO app.group_files(wid,id,group_id,session_id,name,size,mime,ciphertext,created_at)
            SELECT app.current_wid(),i::text,'g','s','a',1,'text/plain','bytes',{now} FROM generate_series(1,9) i;
            INSERT INTO app.cli_agent_images(wid,id,device_id,origin,mime,size,ciphertext,created_at)
            SELECT app.current_wid(),i::text,'d','https://example.invalid','image/png',1,
                CASE WHEN i=0 THEN 'oss-gcm-v1:wrapped' ELSE 'bytes' END,{now} FROM generate_series(0,9) i")).await;
        for (more, count) in [(true, 16), (false, 2), (false, 0)] {
            let plan = store
                .read(&ctx)
                .await
                .unwrap()
                .plan_media_sweep(now, Some(&|id| oss.key(id)))
                .await
                .unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert_eq!(tx.sweep_media(plan).await.unwrap(), more);
            assert_eq!(tx.commit().await.unwrap().effects.len(), count);
        }
        let key = oss.key(&ObjectOwner::Group.object_id("1")).unwrap();
        assert_ne!(key, oss.key(&ObjectOwner::Cli.object_id("1")).unwrap());
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let a = tx
            .claim_object(&object_effect(PUT, &key).unwrap())
            .await
            .unwrap()
            .unwrap();
        tx.sending(&a).await.unwrap();
        tx.commit().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "DELETE FROM app.group_files WHERE id='1'",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.queue_deletions(now_ms()).await.unwrap();
        let delete = object_effect(DELETE, &key).unwrap();
        assert_eq!(tx.effect_state(&delete).await.unwrap(), None);
        tx.commit().await.unwrap();
        store
            .register_result(
                &ctx,
                &fence,
                &ObjectResult(&a, Applied::Uploaded("1".into(), hash("bytes"))),
            )
            .await
            .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.queue_deletions(now_ms()).await.unwrap();
        assert_eq!(
            tx.effect_state(&delete).await.unwrap(),
            Some(EffectState::Ready)
        );
        assert!(!tx.object_referenced(&key).await.unwrap());
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn cli_image_with_existing_object_key_skips_local_migration() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Arc::new(LocalOss::default());
        let mut oss = storage("workspace");
        oss::localhost(&mut oss, listener.local_addr().unwrap());
        let local = axum::Router::new()
            .route("/{*path}", axum::routing::any(object))
            .with_state(server.clone());
        let service = tokio::spawn(async move { axum::serve(listener, local).await.unwrap() });
        let proof = Arc::new(Proof(ctx.clone(), AtomicBool::new(true)));
        let mut files = fixture_files(ctx.clone());
        let payload = files.key.encrypt("YWJj").unwrap();
        let digest = hash(&payload);
        let id = Uuid::new_v4().to_string();
        let now = now_ms();
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.cli_agent_images(wid,id,device_id,origin,mime,size,ciphertext,object_key,ciphertext_hash,created_at,published)
                 VALUES(app.current_wid(),'{id}','d','https://example.invalid','image/png',3,'{payload}','objects/legacy-cli','{digest}',{now},1)"
            ),
        )
        .await;
        assert!(
            !store
                .read(&ctx)
                .await
                .unwrap()
                .media_due(now, true)
                .await
                .unwrap()
        );
        files.objects = Some(oss);
        let app = AppState::new(
            Default::default(),
            crate::http::Config {
                core_id: "public".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            proof,
        )
        .with_service(files);
        let run = || jobs::Run {
            state: app.clone(),
            context: ctx.clone(),
            fence: fence.clone(),
            stop: Default::default(),
            phase: jobs::Phase::Tick,
        };
        objects::sweep(run()).await.unwrap();
        objects::drain(run()).await.unwrap();
        let row: (String, Option<String>, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT ciphertext,upload_key,object_key,archive_error
             FROM app.cli_agent_images WHERE id=$1",
        )
        .bind(&id)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            row,
            (payload, None, Some("objects/legacy-cli".into()), None)
        );
        let counts: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM app.outbox),
                    (SELECT count(*) FROM app.pending_attachment_deletions)",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(counts, (0, 0));
        assert!(server.puts.lock().unwrap().is_empty());
        assert_eq!(server.deletes.load(Ordering::SeqCst), 0);
        service.abort();
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn corrupt_local_media_quarantines_preserves_original_and_recovers_after_repair() {
    async fn scenario(db: Database, owner: ObjectOwner) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        if owner == ObjectOwner::Chat {
            db.seed(&store, &ctx, &fence, MESSAGES).await;
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Arc::new(LocalOss::default());
        let mut oss = storage("workspace");
        oss::localhost(&mut oss, listener.local_addr().unwrap());
        let local = axum::Router::new()
            .route("/{*path}", axum::routing::any(object))
            .with_state(server.clone());
        let service = tokio::spawn(async move { axum::serve(listener, local).await.unwrap() });
        let proof = Arc::new(Proof(ctx.clone(), AtomicBool::new(true)));
        let mut files = fixture_files(ctx.clone());
        let id = Uuid::new_v4().to_string();
        let id2 = Uuid::new_v4().to_string();
        let valid_payload = files.key.encrypt("YWJj").unwrap();
        let valid_payload2 = files.key.encrypt("ZGVm").unwrap();
        let corrupt_payload = "corrupt-ciphertext";
        let object_id = owner.object_id(&id);
        let key = oss.key(&object_id).unwrap();
        let key2 = oss.key(&owner.object_id(&id2)).unwrap();
        let now = now_ms();
        let seed_sql = match owner {
            ObjectOwner::Group => format!(
                "{GROUP};
                 INSERT INTO app.group_files(wid,id,group_id,session_id,name,size,mime,ciphertext,created_at)
                 VALUES(app.current_wid(),'{id}','g','s','bad.txt',3,'text/plain','{corrupt_payload}',{now}),
                       (app.current_wid(),'{id2}','g','s','resume.txt',3,'text/plain','{valid_payload2}',{now});
                 UPDATE app.group_files SET archive_error='decrypt_failed' WHERE id='{id2}';"
            ),
            ObjectOwner::Cli => format!(
                "INSERT INTO app.cli_agent_images(wid,id,device_id,origin,mime,size,ciphertext,created_at,published)
                 VALUES(app.current_wid(),'{id}','d','https://example.invalid','image/png',3,'{corrupt_payload}',{now},1),
                       (app.current_wid(),'{id2}','d','https://example.invalid','image/png',3,'{valid_payload2}',{now},1);
                 UPDATE app.cli_agent_images SET archive_error='decrypt_failed' WHERE id='{id2}';"
            ),
            ObjectOwner::Chat => format!(
                "INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at,message_id)
                 VALUES(app.current_wid(),'{id}','b','fixture','bad.txt','text/plain',3,{now},'m'),
                       (app.current_wid(),'{id2}','b','fixture','resume.txt','text/plain',3,{now},'m');
                 INSERT INTO app.attachment_bytes(wid,id,ciphertext)
                 VALUES(app.current_wid(),'{id}','{corrupt_payload}'),
                       (app.current_wid(),'{id2}','{valid_payload2}');
                 UPDATE app.chat_attachments SET archive_error='decrypt_failed' WHERE id='{id2}';"
            ),
        };
        db.seed(&store, &ctx, &fence, &seed_sql).await;
        files.objects = Some(oss);
        let app = AppState::new(
            Default::default(),
            crate::http::Config {
                core_id: "public".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            proof,
        )
        .with_service(files);
        let run = || jobs::Run {
            state: app.clone(),
            context: ctx.clone(),
            fence: fence.clone(),
            stop: Default::default(),
            phase: jobs::Phase::Tick,
        };

        // First sweep stages only `id` (skipping already-quarantined `id2`).
        // Drain hits deterministic local failure before PUT, quarantines `id`,
        // preserves original bytes, and never sends an OSS PUT.
        objects::sweep(run()).await.unwrap();
        objects::drain(run()).await.unwrap();
        assert!(server.puts.lock().unwrap().is_empty());
        let put = object_effect(PUT, &key).unwrap();
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .effect_state(&put)
                .await
                .unwrap(),
            Some(EffectState::Failed)
        );
        match owner {
            ObjectOwner::Group => {
                let row: (String, Option<String>, Option<String>, Option<String>) = sqlx::query_as(
                    "SELECT ciphertext,upload_key,object_key,archive_error
                         FROM app.group_files WHERE id=$1",
                )
                .bind(&id)
                .fetch_one(&db.admin)
                .await
                .unwrap();
                assert_eq!(
                    row,
                    (
                        corrupt_payload.into(),
                        None,
                        None,
                        Some("ciphertext_length".into())
                    )
                );
            }
            ObjectOwner::Cli => {
                let row: (String, Option<String>, Option<String>, Option<String>) = sqlx::query_as(
                    "SELECT ciphertext,upload_key,object_key,archive_error
                         FROM app.cli_agent_images WHERE id=$1",
                )
                .bind(&id)
                .fetch_one(&db.admin)
                .await
                .unwrap();
                assert_eq!(
                    row,
                    (
                        corrupt_payload.into(),
                        None,
                        None,
                        Some("ciphertext_length".into())
                    )
                );
            }
            ObjectOwner::Chat => {
                let row: (String, Option<String>, i64) = sqlx::query_as(
                    "SELECT b.ciphertext,a.archive_error,
                            (SELECT count(*) FROM app.pending_attachment_uploads WHERE attachment_id=a.id)
                     FROM app.chat_attachments a
                     JOIN app.attachment_bytes b USING(wid,id)
                     WHERE a.id=$1",
                )
                .bind(&id)
                .fetch_one(&db.admin)
                .await
                .unwrap();
                assert_eq!(
                    row,
                    (corrupt_payload.into(), Some("ciphertext_length".into()), 0)
                );
                db.seed(
                    &store,
                    &ctx,
                    &fence,
                    "UPDATE app.chat_attachments SET sweep_at=0",
                )
                .await;
            }
        }

        // Subsequent sweep + drain must NOT retry or add new outbox rows.
        let mut read = store.read(&ctx).await.unwrap();
        if owner == ObjectOwner::Chat {
            assert!(!read.attachment_sweep_due(now_ms(), true).await.unwrap());
        } else {
            assert!(!read.media_due(now_ms(), true).await.unwrap());
        }
        drop(read);
        objects::sweep(run()).await.unwrap();
        objects::drain(run()).await.unwrap();
        let put_rounds: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.outbox WHERE kind='attachment.put' AND payload_ref=$1",
        )
        .bind(&key)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(put_rounds, 1);
        assert!(server.puts.lock().unwrap().is_empty());

        // Recovery channel 1: repairing the corrupted local data automatically
        // clears `archive_error` and resumes migration cleanly.
        let repair_sql = match owner {
            ObjectOwner::Group => {
                format!("UPDATE app.group_files SET ciphertext='{valid_payload}' WHERE id='{id}'")
            }
            ObjectOwner::Cli => format!(
                "UPDATE app.cli_agent_images SET ciphertext='{valid_payload}' WHERE id='{id}'"
            ),
            ObjectOwner::Chat => format!(
                "UPDATE app.attachment_bytes SET ciphertext='{valid_payload}' WHERE id='{id}'"
            ),
        };
        db.seed(&store, &ctx, &fence, &repair_sql).await;
        objects::sweep(run()).await.unwrap();
        objects::drain(run()).await.unwrap();
        assert_eq!(server.puts.lock().unwrap().len(), 1);
        let files = app.service::<Files>().unwrap();
        assert_eq!(
            files
                .read_object(&object_id, &key, &hash(&valid_payload))
                .await
                .unwrap(),
            valid_payload
        );
        match owner {
            ObjectOwner::Group => {
                let row: (String, Option<String>, Option<String>, Option<String>) = sqlx::query_as(
                    "SELECT ciphertext,upload_key,object_key,archive_error
                         FROM app.group_files WHERE id=$1",
                )
                .bind(&id)
                .fetch_one(&db.admin)
                .await
                .unwrap();
                assert_eq!(row, (String::new(), None, Some(key.clone()), None));
            }
            ObjectOwner::Cli => {
                let row: (String, Option<String>, Option<String>, Option<String>) = sqlx::query_as(
                    "SELECT ciphertext,upload_key,object_key,archive_error
                         FROM app.cli_agent_images WHERE id=$1",
                )
                .bind(&id)
                .fetch_one(&db.admin)
                .await
                .unwrap();
                assert_eq!(row, (String::new(), None, Some(key.clone()), None));
            }
            ObjectOwner::Chat => {
                assert!(matches!(
                    store
                        .read(&ctx)
                        .await
                        .unwrap()
                        .attachment_blob(&id)
                        .await
                        .unwrap(),
                    Blob::Remote { key: stored, digest }
                        if stored == key && digest == hash(&valid_payload)
                ));
            }
        }

        // Recovery channel 2: explicit `resume_failed_media` unblocks `id2`
        // (e.g. after a key/config repair without rewriting ciphertext).
        *server.data.lock().unwrap() = None;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(
            tx.resume_failed_media(Some(owner), Some(&id2))
                .await
                .unwrap(),
            1
        );
        tx.commit().await.unwrap();
        objects::sweep(run()).await.unwrap();
        objects::drain(run()).await.unwrap();
        assert_eq!(server.puts.lock().unwrap().len(), 2);
        assert_eq!(
            files
                .read_object(&owner.object_id(&id2), &key2, &hash(&valid_payload2))
                .await
                .unwrap(),
            valid_payload2
        );
        service.abort();
    }
    isolated(|db| scenario(db, ObjectOwner::Group)).await;
    isolated(|db| scenario(db, ObjectOwner::Cli)).await;
    isolated(|db| scenario(db, ObjectOwner::Chat)).await;
}

#[tokio::test]
async fn invalid_delete_and_mismatched_put_keys_stop_retrying_and_recover_canonical_upload() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Arc::new(LocalOss::default());
        let mut oss = storage("workspace");
        oss::localhost(&mut oss, listener.local_addr().unwrap());
        let local = axum::Router::new()
            .route("/{*path}", axum::routing::any(object))
            .with_state(server.clone());
        let service = tokio::spawn(async move { axum::serve(listener, local).await.unwrap() });
        let proof = Arc::new(Proof(ctx.clone(), AtomicBool::new(true)));
        let mut files = fixture_files(ctx.clone());
        let payload = files.key.encrypt("YWJj").unwrap();
        let id = Uuid::new_v4().to_string();
        let wrong_key = oss.key("deadbeef").unwrap();
        let canonical_key = oss.key(&ObjectOwner::Group.object_id(&id)).unwrap();
        let now = now_ms();
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "{GROUP};
                 INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at)
                 VALUES(app.current_wid(),'objects/foreign-legacy',1);
                 INSERT INTO app.group_files(wid,id,group_id,session_id,name,size,mime,ciphertext,created_at,upload_key)
                 VALUES(app.current_wid(),'{id}','g','s','a.txt',3,'text/plain','{payload}',{now},'{wrong_key}');"
            ),
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.enqueue(core_store::events::Effect {
            wid: db.wid,
            key: object_effect(PUT, &wrong_key).unwrap(),
            kind: PUT.into(),
            payload_ref: wrong_key.clone(),
            due_ms: 0,
        })
        .await
        .unwrap();
        tx.commit().await.unwrap();
        files.objects = Some(oss);
        let app = AppState::new(
            Default::default(),
            crate::http::Config {
                core_id: "public".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            proof,
        )
        .with_service(files);
        let run = || jobs::Run {
            state: app.clone(),
            context: ctx.clone(),
            fence: fence.clone(),
            stop: Default::default(),
            phase: jobs::Phase::Tick,
        };

        // Drain settles both invalid DELETE and mismatched PUT deterministically
        // without issuing OSS requests or creating retry loops.
        objects::drain(run()).await.unwrap();
        objects::drain(run()).await.unwrap();
        assert_eq!(server.deletes.load(Ordering::SeqCst), 0);
        assert!(server.puts.lock().unwrap().is_empty());
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(
            read.effect_state(&object_effect(DELETE, "objects/foreign-legacy").unwrap())
                .await
                .unwrap(),
            Some(EffectState::Failed)
        );
        assert_eq!(
            read.effect_state(&object_effect(PUT, &wrong_key).unwrap())
                .await
                .unwrap(),
            Some(EffectState::Failed)
        );
        drop(read);
        let pending_deletes: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.pending_attachment_deletions")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(pending_deletes, 0);
        let group_state: (String, Option<String>, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT ciphertext,upload_key,object_key,archive_error FROM app.group_files WHERE id=$1",
        )
        .bind(&id)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(group_state, (payload.clone(), None, None, None));

        // Next sweep re-stages the valid group file under its canonical key and succeeds.
        objects::sweep(run()).await.unwrap();
        objects::drain(run()).await.unwrap();
        assert_eq!(server.puts.lock().unwrap().len(), 1);
        let final_state: (String, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT ciphertext,upload_key,object_key FROM app.group_files WHERE id=$1",
        )
        .bind(&id)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(final_state, (String::new(), None, Some(canonical_key)));
        service.abort();
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn stale_media_page_neither_deletes_repaired_orphans_nor_stages_replaced_bytes() {
    isolated(|db: Database| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let at = now_ms();
        let oss = storage("workspace");
        db.seed(&store, &ctx, &fence,&format!("{GROUP};
            INSERT INTO app.group_files(wid,id,group_id,session_id,name,size,mime,ciphertext,created_at)
            VALUES(app.current_wid(),'orphan','g','s','a',1,'text/plain','old',1);
            INSERT INTO app.cli_agent_images(wid,id,device_id,origin,mime,size,ciphertext,created_at)
            VALUES(app.current_wid(),'upload','d','https://example.invalid','image/png',1,'old',{at})")).await;
        let plan = store.read(&ctx).await.unwrap()
            .plan_media_sweep(at, Some(&|id| oss.key(id))).await.unwrap();
        db.seed(&store, &ctx, &fence,
            "UPDATE app.group_files SET ciphertext='repaired' WHERE id='orphan';
             UPDATE app.cli_agent_images SET ciphertext='replaced' WHERE id='upload'").await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(!tx.sweep_media(plan).await.unwrap());
        assert!(tx.commit().await.unwrap().effects.is_empty());
        let intact: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.group_files
              WHERE wid=$1 AND id='orphan' AND ciphertext='repaired' AND upload_key IS NULL)
            AND EXISTS(SELECT FROM app.cli_agent_images
              WHERE wid=$1 AND id='upload' AND ciphertext='replaced' AND upload_key IS NULL)")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        assert!(intact);
    }).await
}
