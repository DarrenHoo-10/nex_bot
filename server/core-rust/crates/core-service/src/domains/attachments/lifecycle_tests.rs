use super::*;
use core_domain::domains::bots::{self, Cleaner, Cleanup, CleanupOwner, Phase};
use core_store::domains::bots::{Cleaners, fixture::FixtureCleaner};
use core_store::postgres::{Outcome, fixture::Database};

fn page<'a>(cursor: &'a str) -> Cleanup<'a> {
    Cleanup {
        operation: "op",
        bot: "b",
        phase: Phase::Attachments,
        cursor,
    }
}

const RETIRE: &str = "
    INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at,phase)
      VALUES(app.current_wid(),'op','preview','b',1,'attachments');
    UPDATE app.bots SET status='deleted' WHERE id='b';";

#[tokio::test]
async fn cleanup_advances_over_full_archive_pages_and_preserves_shared_parts() {
    isolated(pages).await
}
async fn pages(db: Database) {
    let store = db.store().await;
    let (ctx, _) = workspace(db.wid, 1);
    let f = ctx.claim(&store, &call()).await.unwrap();
    let links = Arc::new(Proof(ctx.clone(), AtomicBool::new(true)));
    let adapter = AttachmentLifecycle::new(links);
    db.seed(&store, &ctx, &f, SEED).await;
    db.seed(&store,&ctx,&f,"
        INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq) VALUES(app.current_wid(),'b','fixture',2);
        INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms)
            VALUES(app.current_wid(),'shared','b','fixture',1,'user','message','shared','fixture',1);
        INSERT INTO app.archive_upload(wid,id,session_id,bot_id,name,mime,size,updated)
            SELECT app.current_wid(),'a'||i,'s','b','a','text/plain',1,1 FROM generate_series(1,128) i;
        INSERT INTO app.file_annotations(wid,bot_id,revision,id,\"start\",\"end\",ciphertext)
            SELECT app.current_wid(),'b','revision','n'||i,0,1,'test' FROM generate_series(1,64) i;
        INSERT INTO app.chat_attachments(wid,id,name,mime,size,bot_id,session_id,created_at,message_id)
            VALUES(app.current_wid(),'shared','saved','text/plain',4,'b','s',1,'shared');
        INSERT INTO app.archive_upload(wid,id,session_id,bot_id,name,mime,size,updated,complete)
            VALUES(app.current_wid(),'shared','s','b','saved','text/plain',4,1,true);
        INSERT INTO app.archive_part(wid,id,part,digest,ciphertext)
            VALUES(app.current_wid(),'shared',0,'hash','preserved');").await;
    db.seed(&store, &ctx, &f, RETIRE).await;
    let mut cursor = String::new();
    for remaining in [64_i64, 0] {
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let next = adapter
            .clean(&mut tx, page(&cursor))
            .await
            .unwrap()
            .unwrap();
        assert_ne!(next, cursor);
        assert!(next.starts_with("archive:"));
        assert!(!adapter.verify(&mut tx, "op", "b").await.unwrap());
        tx.commit().await.unwrap();
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.archive_upload WHERE wid=$1 AND NOT complete",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(count, remaining);
        cursor = next;
    }
    let mut tx = store.write(&ctx, &f).await.unwrap();
    assert_eq!(adapter.clean(&mut tx, page(&cursor)).await.unwrap(), None);
    assert_eq!(adapter.clean(&mut tx, page("")).await.unwrap(), None);
    assert!(adapter.verify(&mut tx, "op", "b").await.unwrap());
    tx.commit().await.unwrap();
    let mut read = store.read(&ctx).await.unwrap();
    assert_eq!(
        adapter
            .attachment_status(&mut read, "op", "b")
            .await
            .unwrap(),
        AttachmentProgress::Complete
    );
    let retained = read.attachment("shared").await.unwrap().unwrap();
    assert!(retained.session.is_empty() && retained.message.is_none());
    assert!(
        matches!(read.attachment_blob("shared").await.unwrap(),Blob::Local(body) if body==["preserved"])
    );
    let remaining: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM app.chat_attachments WHERE wid=$1 AND bot_id='b')
        +(SELECT count(*) FROM app.archive_upload WHERE wid=$1 AND bot_id='b')
        +(SELECT count(*) FROM app.file_annotations WHERE wid=$1 AND bot_id='b')",
    )
    .bind(db.wid)
    .fetch_one(&db.admin)
    .await
    .unwrap();
    assert_eq!(remaining, 0);
}

#[tokio::test]
async fn legacy_token_links_all_waiters_before_handoff_and_fails_closed() {
    isolated(waiters).await
}
async fn waiters(db: Database) {
    let store = db.store().await;
    let (ctx, _) = workspace(db.wid, 1);
    let f = ctx.claim(&store, &call()).await.unwrap();
    let adapter = AttachmentLifecycle::new(Arc::new(Proof(ctx.clone(), AtomicBool::new(true))));
    db.seed(&store, &ctx, &f, SEED).await;
    db.seed(&store,&ctx,&f,"
        INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at,phase)
            SELECT app.current_wid(),i,'preview'||i,'b',1,'done' FROM unnest(ARRAY['one','two','upload']) i;
        INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at) VALUES(app.current_wid(),'key',1);
        INSERT INTO app.bot_lifecycle_objects(wid,operation_id,object_key)
            SELECT app.current_wid(),i,'key' FROM unnest(ARRAY['one','two']) i;
        INSERT INTO app.bot_object_cleanup(wid,token,operation_id,object_key,effect_key)
            VALUES(app.current_wid(),'token','one','key','old'),
              (app.current_wid(),'avatar-token',NULL,'avatar-key','avatar'),
              (app.current_wid(),'upload-token','upload','upload-key','upload');
        INSERT INTO app.bots VALUES(app.current_wid(),'other','fixture','active');
        INSERT INTO app.chat_attachments(wid,id,name,mime,size,bot_id,session_id,created_at)
            VALUES(app.current_wid(),'pending','content','text/plain',4,'other','s',1);
        INSERT INTO app.pending_attachment_uploads VALUES(app.current_wid(),'pending','upload-key',1);").await;
    let mut tx = store.write(&ctx, &f).await.unwrap();
    tx.lock_workflow().await.unwrap();
    assert!(adapter.reserve_object(&mut tx, "key", "bad").await.is_err());
    assert!(
        adapter
            .reserve_object(&mut tx, "bad", "token")
            .await
            .is_err()
    );
    assert!(
        adapter
            .reserve_object(&mut tx, "avatar-key", "avatar-token")
            .await
            .unwrap()
    );
    assert!(
        !adapter
            .reserve_object(&mut tx, "upload-key", "upload-token")
            .await
            .unwrap()
    );
    assert_eq!(
        adapter
            .attachment_status(&mut tx, "upload", "b")
            .await
            .unwrap(),
        AttachmentProgress::Pending
    );
    tx.stage_object("pending", "upload-key", now_ms())
        .await
        .unwrap();
    assert_eq!(
        adapter
            .attachment_status(&mut tx, "upload", "b")
            .await
            .unwrap(),
        AttachmentProgress::Pending
    );
    let upload = tx.claim_due(PUT, 1).await.unwrap().pop().unwrap();
    assert_eq!(
        adapter
            .attachment_status(&mut tx, "upload", "b")
            .await
            .unwrap(),
        AttachmentProgress::Pending
    );
    tx.sending(&upload).await.unwrap();
    assert_eq!(
        adapter
            .attachment_status(&mut tx, "upload", "b")
            .await
            .unwrap(),
        AttachmentProgress::Pending
    );
    tx.finish(&upload, Outcome::Sent("verified")).await.unwrap();
    tx.confirm_object("pending", "upload-key", &"a".repeat(64))
        .await
        .unwrap();
    assert_eq!(
        adapter
            .attachment_status(&mut tx, "upload", "b")
            .await
            .unwrap(),
        AttachmentProgress::Complete
    );
    for _ in 0..2 {
        assert!(
            !adapter
                .reserve_object(&mut tx, "key", "token")
                .await
                .unwrap()
        );
    }
    tx.commit().await.unwrap();
    // D06 releases every waiter for this key together after reserve_object=false.
    db.seed(
        &store,
        &ctx,
        &f,
        "DELETE FROM app.bot_lifecycle_objects WHERE object_key='key'",
    )
    .await;
    let mut read = store.read(&ctx).await.unwrap();
    for op in ["one", "two"] {
        assert_eq!(
            adapter.attachment_status(&mut read, op, "b").await.unwrap(),
            AttachmentProgress::Pending
        );
        assert_eq!(
            read.bot_operation(op, &adapter).await.unwrap().status,
            "cleaning"
        );
    }
    drop(read);
    let mut tx = store.write(&ctx, &f).await.unwrap();
    tx.lock_workflow().await.unwrap();
    tx.queue_deletions(now_ms()).await.unwrap();
    let a = tx.claim_due(DELETE, 1).await.unwrap().pop().unwrap();
    tx.sending(&a).await.unwrap();
    tx.finish(&a, Outcome::Unknown).await.unwrap();
    for op in ["one", "two"] {
        assert_eq!(
            adapter.attachment_status(&mut tx, op, "b").await.unwrap(),
            AttachmentProgress::NeedsRetry
        );
        assert_eq!(
            tx.bot_operation(op, &adapter).await.unwrap().status,
            "needs_retry"
        );
    }
    tx.commit().await.unwrap();
    // Simulate a genuinely unavailable repository on this disposable DB.
    sqlx::query("ALTER TABLE app.attachment_withdrawals RENAME TO inaccessible_withdrawals")
        .execute(&db.admin)
        .await
        .unwrap();
    assert!(
        adapter
            .attachment_status(&mut store.read(&ctx).await.unwrap(), "one", "b")
            .await
            .is_err()
    );
}

// Observe a real waiting backend before releasing the first transaction.
// The fixture has its own database, so another test cannot satisfy this check.
async fn waiting_for_object(db: &Database) {
    tokio::time::timeout(Duration::from_millis(180),async {
        loop {
            let waiting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM pg_locks
                WHERE locktype='advisory' AND NOT granted AND database=(SELECT oid FROM pg_database WHERE datname=current_database()))")
                .fetch_one(&db.admin).await.unwrap();
            if waiting {break}
            tokio::task::yield_now().await;
        }
    }).await.expect("object lock was not contested");
}

#[tokio::test]
async fn retiring_bot_and_concurrent_avatar_reference_serialize_on_one_object() {
    isolated(|db| race(db, true)).await;
    isolated(|db| race(db, false)).await;
}

// Use the real D06 phase dispatcher. Only Attachments runs in this test.
fn cleaners(adapter: AttachmentLifecycle) -> Cleaners {
    let mut owners = std::collections::BTreeSet::new();
    let mut phase = Phase::References;
    loop {
        owners.extend(phase.owners().iter().copied());
        if phase == Phase::Finish {
            break;
        }
        phase = Phase::parse(phase.next()).unwrap();
    }
    let adapter = Arc::new(adapter);
    Cleaners::new(owners.into_iter().map(|owner| {
        let handler: Arc<dyn Cleaner<PgWrite>> = if owner == CleanupOwner::D14 {
            adapter.clone()
        } else {
            Arc::new(FixtureCleaner(owner))
        };
        (owner, handler)
    }))
    .unwrap()
}

async fn race(db: Database, reference_first: bool) {
    let store = db.store().await;
    let (ctx, _) = workspace(db.wid, 1);
    let f = ctx.claim(&store, &call()).await.unwrap();
    let adapter = AttachmentLifecycle::new(Arc::new(Proof(ctx.clone(), AtomicBool::new(true))));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = Arc::new(LocalOss::default());
    let mut oss = storage("workspace");
    oss::localhost(&mut oss, listener.local_addr().unwrap());
    let local = axum::Router::new()
        .route("/{*path}", axum::routing::any(object))
        .with_state(server.clone());
    let service = tokio::spawn(async move { axum::serve(listener, local).await.unwrap() });
    let key = oss.key("aa").unwrap();
    let content = "synthetic-object";
    server.retry.store(true, Ordering::SeqCst);
    *server.data.lock().unwrap() = Some(Bytes::from_static(content.as_bytes()));
    db.seed(&store, &ctx, &f, SEED).await;
    db.seed(&store,&ctx,&f,&format!("
        INSERT INTO app.chat_attachments(wid,id,name,mime,size,bot_id,session_id,created_at)
            VALUES(app.current_wid(),'aa','sample','text/plain',16,'b','s',1);
        INSERT INTO app.attachment_objects VALUES(app.current_wid(),'aa','{key}','{}');
        INSERT INTO app.bot_custom_avatars VALUES(app.current_wid(),'avatar','personal','fixture','image/png',16,'data',1);",hash(content))).await;
    db.seed(&store, &ctx, &f, RETIRE).await;
    let mut retire = store.write(&ctx, &f).await.unwrap();
    let mut publish = store.write(&ctx, &f).await.unwrap();
    let work = retire.next_cleanup().await.unwrap().unwrap();
    assert_eq!(work.id, "op");
    let cleaners = cleaners(adapter);
    let cleanup = async move |mut tx: PgWrite| {
        tx.clean_bot(&cleaners, &work).await.unwrap();
        tx.queue_deletions(now_ms()).await.unwrap();
        let a = tx.claim_due(DELETE, 1).await.unwrap().pop().unwrap();
        tx.sending(&a).await.unwrap();
        let reserved = tx.reserve_attachment_delete(&a).await.unwrap();
        (tx, a, reserved)
    };
    if reference_first {
        publish.attach_avatar_object("avatar", &key).await.unwrap();
        let ((mut tx, a, reserved), _) = tokio::join!(cleanup(retire), async {
            waiting_for_object(&db).await;
            publish.commit().await.unwrap()
        });
        assert!(!reserved);
        tx.deleted_object(&key).await.unwrap();
        tx.finish(&a, Outcome::Failed).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(oss.get(&key).await.unwrap().as_deref(), Some(content));
        assert_eq!(server.deletes.load(Ordering::SeqCst), 0);
    } else {
        let (tx, a, reserved) = cleanup(retire).await;
        assert!(reserved);
        let (result, _) = tokio::join!(publish.attach_avatar_object("avatar", &key), async {
            waiting_for_object(&db).await;
            tx.commit().await.unwrap()
        });
        assert!(matches!(result, Err(CoreError::Conflict)));
        drop(publish);
        // No database transaction is held during the actual loopback DELETE.
        assert_eq!(oss.delete(&key).await.unwrap(), 204);
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        tx.release_attachment_delete(&a).await.unwrap();
        tx.deleted_object(&key).await.unwrap();
        tx.finish(&a, Outcome::Sent("deleted")).await.unwrap();
        tx.commit().await.unwrap();
        assert!(oss.get(&key).await.unwrap().is_none());
        assert_eq!(server.deletes.load(Ordering::SeqCst), 1);
    }
    let attached: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM app.bot_avatar_objects WHERE wid=$1 AND object_key=$2)",
    )
    .bind(db.wid)
    .bind(&key)
    .fetch_one(&db.admin)
    .await
    .unwrap();
    assert_eq!(attached, reference_first);
    let mut read = store.read(&ctx).await.unwrap();
    assert_eq!(
        read.attachment_progress("op", "b").await.unwrap(),
        AttachmentProgress::Complete
    );
    service.abort();
}

#[tokio::test]
async fn archive_cleanup_uses_indexes_at_ten_thousand_rows() {
    async fn run(db: Database, matching: bool) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let (prefix, complete) = if matching {
            ("file", "true")
        } else {
            ("a", "n%2=0")
        };
        // Each attachment fires the revision trigger. Keep fixture writes
        // short under contention without reducing either table's cardinality.
        const ROWS: usize = 10_000;
        const BATCH: usize = 100;
        for lo in (1..=ROWS).step_by(BATCH) {
            let hi = (lo + BATCH - 1).min(ROWS);
            db.seed(&store,&ctx,&f,&format!("INSERT INTO app.chat_attachments(wid,id,name,mime,size,bot_id,session_id,created_at)
                SELECT app.current_wid(),'file'||n,'test','text/plain',1,'b','s',1 FROM generate_series({lo},{hi}) n;
                INSERT INTO app.archive_upload(wid,id,session_id,bot_id,name,mime,size,updated,complete)
                SELECT app.current_wid(),'{prefix}'||n,'s','b','test','text/plain',1,1,{complete} FROM generate_series({lo},{hi}) n;")).await;
            store.renew_current().await.unwrap();
        }
        for table in ["archive_upload", "chat_attachments"] {
            sqlx::query(&format!("ANALYZE app.{table}"))
                .execute(&db.admin)
                .await
                .unwrap();
        }
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let plan = tx.explain_archive_cleanup("b").await.unwrap();
        eprintln!("{plan}");
        // When every row belongs to the target bot, either ordered index
        // can supply the whole page. Check the scan on u, not the DELETE on a.
        assert!(plan.lines().any(|line| {
            (line.contains("Index Scan using archive_cleanup_bot on archive_upload u")
                || line.contains("Index Scan using archive_upload_pkey on archive_upload u"))
                && line.contains("rows=64 ")
        }));
        assert!(plan.contains("chat_attachments_pkey"));
        assert!(
            !plan.contains("Seq Scan on chat_attachments")
                && !plan.contains("Seq Scan on archive_upload")
        );
        drop(tx);
        if matching {
            db.seed(&store, &ctx, &f, RETIRE).await;
            let adapter =
                AttachmentLifecycle::new(Arc::new(Proof(ctx.clone(), AtomicBool::new(true))));
            let ids: Vec<String> =
                sqlx::query_scalar("SELECT id FROM app.archive_upload ORDER BY id LIMIT 128")
                    .fetch_all(&db.admin)
                    .await
                    .unwrap();
            let mut cursor = String::new();
            for index in [63, 127] {
                let mut tx = store.write(&ctx, &f).await.unwrap();
                cursor = adapter
                    .clean(&mut tx, page(&cursor))
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(cursor, format!("archive:{}", ids[index]));
                tx.commit().await.unwrap();
            }
            let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM app.archive_upload")
                .fetch_one(&db.admin)
                .await
                .unwrap();
            assert_eq!(remaining, 10000);
        }
    }
    isolated(|db| run(db, false)).await;
    isolated(|db| run(db, true)).await;
}

#[tokio::test]
async fn imported_references_can_be_withdrawn_during_or_after_a_delete() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        let adapter = AttachmentLifecycle::new(Arc::new(Proof(ctx.clone(), AtomicBool::new(true))));
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.chat_attachments(wid,id,name,mime,size,bot_id,session_id,created_at)
            SELECT app.current_wid(),k,'file','text/plain',1,'b','s',1 FROM unnest(ARRAY['gone','lost']) k;
            INSERT INTO app.attachment_objects SELECT wid,id,id,repeat('a',64) FROM app.chat_attachments WHERE bot_id='b';
            INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at)
              SELECT wid,id,1 FROM app.chat_attachments WHERE bot_id='b';
            INSERT INTO app.bot_object_reservations VALUES(app.current_wid(),'lost','d14:previous');").await;
        db.seed(&store, &ctx, &f, RETIRE).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        tx.queue_deletions(now_ms()).await.unwrap();
        let attempts = tx.claim_due(DELETE, 2).await.unwrap();
        assert_eq!(attempts.len(), 2);
        for a in attempts {
            tx.sending(&a).await.unwrap();
            tx.finish(
                &a,
                if a.payload_ref == "gone" {
                    Outcome::Sent("deleted")
                } else {
                    Outcome::Unknown
                },
            )
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert_eq!(adapter.clean(&mut tx, page("")).await.unwrap(), None);
        assert_eq!(
            tx.attachment_progress("op", "b").await.unwrap(),
            AttachmentProgress::NeedsRetry
        );
        assert!(tx.guard_attachment_object_reference("lost").await.is_err());
        tx.queue_deletions(now_ms()).await.unwrap();
        assert!(tx.commit().await.unwrap().effects.is_empty());
        let tracked: Vec<(String,bool,bool)> = sqlx::query_as(
            "SELECT object_key,settled_at IS NOT NULL,EXISTS(
             SELECT FROM app.pending_attachment_deletions d WHERE d.wid=a.wid AND d.object_key=a.object_key)
             FROM app.attachment_withdrawals a ORDER BY object_key")
            .fetch_all(&db.admin).await.unwrap();
        assert_eq!(
            tracked,
            [("gone".into(), true, false), ("lost".into(), false, true)]
        );
    }
    isolated(run).await;
}

// Mirror the two D06 callbacks the composition root delegates to D14.
struct Handoff(AttachmentLifecycle);
impl bots::AttachmentStatus<PgWrite> for Handoff {
    fn attachment_status<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        op: &'a str,
        bot: &'a str,
    ) -> bots::Pending<'a, bots::AttachmentState> {
        bots::AttachmentStatus::attachment_status(&self.0, tx, op, bot)
    }
}
impl bots::Links<PgWrite> for Handoff {
    fn reserve_object<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        key: &'a str,
        token: &'a str,
    ) -> bots::Pending<'a, bool> {
        Box::pin(self.0.reserve_object(tx, key, token))
    }
    fn authorize<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: bots::Action,
        _: Option<&'a str>,
    ) -> bots::Pending<'a, bots::Access> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn update<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: bots::Update<'a>,
    ) -> bots::Pending<'a, ()> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn approval_version<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> bots::Pending<'a, i64> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn inspect<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> bots::Pending<'a, bots::Impact> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
}

#[tokio::test]
async fn bot_worker_hands_off_attachment_and_keeps_owner_closed_keys_retired() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        let links = Handoff(AttachmentLifecycle::new(Arc::new(Proof(
            ctx.clone(),
            AtomicBool::new(true),
        ))));
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(
            &store,
            &ctx,
            &f,
            "
            INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at)
               VALUES(app.current_wid(),'op','preview','b',1);
            INSERT INTO app.bot_lifecycle_objects(wid,operation_id,object_key)
               SELECT app.current_wid(),'op',k FROM unnest(ARRAY['file','avatar']) k;
            INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at)
               VALUES(app.current_wid(),'file',1);",
        )
        .await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.recover_bot_objects().await.unwrap();
        tx.commit().await.unwrap();
        let mut avatar = None;
        for _ in 0..2 {
            let mut tx = store.write(&ctx, &f).await.unwrap();
            let attempt = tx.claim_bot_object().await.unwrap().unwrap();
            let claim = tx
                .start_bot_object(&links, attempt, &Default::default())
                .await
                .unwrap();
            tx.commit().await.unwrap();
            if let Some(claim) = claim {
                assert_eq!(claim.key, "avatar");
                assert!(avatar.replace(claim).is_none());
            }
        }
        let claim = avatar.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.finish_bot_object(&claim, bots::Deleted::Unknown)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.close_bot_object(claim.attempt.attempt_id).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.lock_workflow().await.unwrap();
        // The active reservation is gone, but the D06 owner closure is permanent.
        assert_eq!(
            tx.stage_object("new", "avatar", now_ms()).await,
            Err(CoreError::Conflict)
        );
        assert_eq!(
            tx.confirm_object("new", "avatar", &"a".repeat(64)).await,
            Err(CoreError::Conflict)
        );
        assert_eq!(
            tx.bot_operation("op", &links).await.unwrap().status,
            "cleaning"
        );
        tx.queue_deletions(now_ms()).await.unwrap();
        let mut deletes = tx.claim_due(DELETE, 2).await.unwrap();
        assert_eq!(deletes.len(), 1);
        let file = deletes.pop().unwrap();
        assert_eq!(file.payload_ref, "file");
        tx.sending(&file).await.unwrap();
        tx.finish(&file, Outcome::Sent("deleted")).await.unwrap();
        tx.deleted_object("file").await.unwrap();
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(
            read.bot_operation("op", &links.0).await.unwrap().status,
            "completed"
        );
    }
    isolated(run).await;
}
