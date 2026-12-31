use super::*;
use core_store::postgres::fixture::Database;

#[tokio::test]
async fn locked_uploads_do_not_move_the_unvisited_sweep_cursor() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store, &ctx, &f, MESSAGES).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at,message_id)
            SELECT app.current_wid(),'aa'||i,'b','fixture','text','text/plain',1,i,'m' FROM generate_series(1,14) i;
            INSERT INTO app.attachment_bytes SELECT wid,id,'fixture' FROM app.chat_attachments").await;
        let proof = Arc::new(Proof(ctx.clone(), AtomicBool::new(true)));
        let files = Files {
            key: WorkspaceCipher::from_workspace_key(&[6; 32]).unwrap(),
            objects: Some(storage("workspace")),
            root: None,
            auth: proof.clone(),
            references: proof,
        };
        let oss = files.objects.as_ref().unwrap();
        let keys: Vec<_> = (2..=13)
            .map(|n| oss.key(&format!("aa{n}")).unwrap())
            .collect();
        let mut held = db.admin.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::uuid::text||k,607)) FROM unnest($2::text[]) keys(k)")
            .bind(db.wid).bind(keys).execute(&mut *held).await.unwrap();
        let at = now_ms();
        let mut count = 0;
        for page in 0..15 {
            let plan = store
                .read(&ctx)
                .await
                .unwrap()
                .plan_attachment_sweep(at, true, files.references.as_ref())
                .await
                .unwrap();
            let mut tx = store.write(&ctx, &f).await.unwrap();
            let more = objects::sweep_page(&mut tx, plan, Some(oss)).await.unwrap();
            let done = tx.commit().await.unwrap();
            let advanced: i64 =
                sqlx::query_scalar("SELECT count(*) FROM app.chat_attachments WHERE sweep_at=$1")
                    .bind(at)
                    .fetch_one(&db.admin)
                    .await
                    .unwrap();
            let busy = advanced - count - done.effects.len() as i64;
            assert!((0..=3).contains(&busy));
            if page == 0 {
                assert_eq!(done.effects.len(), 1);
                assert!(more && advanced < 14);
            }
            count = advanced;
            if !more {
                break;
            }
        }
        assert_eq!(count, 14);
        let pending:i64=sqlx::query_scalar("SELECT count(*) FROM app.pending_attachment_uploads WHERE attachment_id IN ('aa1','aa14')")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(pending, 2);
        held.rollback().await.unwrap();
        let plan = store
            .read(&ctx)
            .await
            .unwrap()
            .plan_attachment_sweep(at + 61000, true, files.references.as_ref())
            .await
            .unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        objects::sweep_page(&mut tx, plan, Some(oss)).await.unwrap();
        assert_eq!(tx.commit().await.unwrap().effects.len(), 12);
        let total: i64 = sqlx::query_scalar("SELECT count(*) FROM app.pending_attachment_uploads")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(total, 14);
    }
    isolated(run).await
}

#[tokio::test]
async fn deletion_queue_defers_only_attempted_errors_and_keeps_later_keys_due() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at)
            SELECT app.current_wid(),i::text,i FROM generate_series(1,15) i",
        )
        .await;
        // A statement failure (not a synthetic Rust error) invalidates the
        // current subtransaction. Key 2 stays broken across successive scans.
        sqlx::raw_sql("CREATE FUNCTION app.test_reject_delete() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN
              IF NEW.kind='attachment.delete' THEN
                IF NEW.payload_ref='2' THEN RAISE EXCEPTION 'bad row' USING ERRCODE='23505'; END IF;
                IF NEW.payload_ref::int BETWEEN 3 AND 14 AND NEW.due_at < '2020-01-01' THEN
                  RAISE EXCEPTION 'contended' USING ERRCODE='55P03';
                END IF;
              END IF;
              RETURN NEW;
            END $$;
            CREATE TRIGGER test_reject_delete BEFORE INSERT ON app.outbox FOR EACH ROW EXECUTE FUNCTION app.test_reject_delete()")
            .execute(&db.admin).await.unwrap();
        let at = 1000;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(tx.queue_deletions(at).await.unwrap());
        assert!(tx.batch_full());
        assert_eq!(tx.commit().await.unwrap().effects.len(), 1);
        let deferred: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.pending_attachment_deletions WHERE next_retry_at>0",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(deferred, 4);
        for _ in 0..5 {
            let mut tx = store.write(&ctx, &f).await.unwrap();
            let more = tx.queue_deletions(at).await.unwrap();
            tx.commit().await.unwrap();
            if !more {
                break;
            }
        }
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert_eq!(
            tx.effect_state(&object_effect(DELETE, "15").unwrap())
                .await
                .unwrap(),
            Some(EffectState::Ready)
        );
        tx.queue_deletions(now_ms()).await.unwrap();
        assert_eq!(tx.commit().await.unwrap().effects.len(), 12);
        let total: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.outbox WHERE kind='attachment.delete'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(total, 14);
    }
    isolated(run).await
}

struct AlwaysRetained(Arc<Proof>);

impl References<PgRead, PgWrite> for AlwaysRetained {
    fn visible<'a>(
        &'a self,
        tx: &'a mut PgRead,
        r: &'a Record,
        b: Option<&'a str>,
    ) -> Pending<'a, bool> {
        self.0.visible(tx, r, b)
    }
    fn retained<'a>(&'a self, _: &'a mut PgWrite, _: &'a Record) -> Pending<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn cli_object<'a>(&'a self, tx: &'a mut PgWrite, key: &'a str) -> Pending<'a, bool> {
        self.0.cli_object(tx, key)
    }
    fn snapshot<'a>(
        &'a self,
        tx: &'a mut PgRead,
        bot: Option<&'a str>,
        name: &'a str,
    ) -> Pending<'a, Option<Snapshot>> {
        self.0.snapshot(tx, bot, name)
    }
    fn tool<'a>(&'a self, tx: &'a mut PgRead, id: &'a str) -> Pending<'a, Option<Tool>> {
        self.0.tool(tx, id)
    }
}

#[tokio::test]
async fn sweep_skips_re_staging_retained_orphan_already_in_oss() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let proof = Arc::new(Proof(ctx.clone(), AtomicBool::new(true)));
        let files = Files {
            key: WorkspaceCipher::from_workspace_key(&[6; 32]).unwrap(),
            objects: Some(storage("workspace")),
            root: None,
            auth: proof.clone(),
            references: Arc::new(AlwaysRetained(proof)),
        };
        let oss = files.objects.as_ref().unwrap();
        let remote_key = oss.key("aa1").unwrap();
        let at = now_ms();
        let expired = at - 86_400_000 - 10_000;
        db.seed(
            &store,
            &ctx,
            &f,
            &format!(
                "INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at,message_id)
                 VALUES
                   (app.current_wid(),'aa1','b','fixture','a.png','image/png',1,{expired},NULL),
                   (app.current_wid(),'aa2','b','fixture','b.png','image/png',1,{expired},NULL);
                 INSERT INTO app.attachment_bytes VALUES(app.current_wid(),'aa2','fixture');
                 INSERT INTO app.attachment_objects(wid,attachment_id,object_key,ciphertext_hash)
                 VALUES(app.current_wid(),'aa1','{remote_key}','deadbeef');"
            ),
        )
        .await;

        let plan = store
            .read(&ctx)
            .await
            .unwrap()
            .plan_attachment_sweep(at, true, files.references.as_ref())
            .await
            .unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let more = objects::sweep_page(&mut tx, plan, Some(oss)).await.unwrap();
        let done = tx.commit().await.unwrap();
        assert!(!more);
        // Only the local orphan without an attachment_objects row should be staged.
        assert_eq!(done.effects.len(), 1);
        let staged: Vec<String> = sqlx::query_scalar(
            "SELECT attachment_id FROM app.pending_attachment_uploads ORDER BY attachment_id",
        )
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(staged, vec!["aa2".to_owned()]);
        let outbox_puts: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.outbox WHERE kind='attachment.put'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(outbox_puts, 1);
        let surviving: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.chat_attachments WHERE id IN ('aa1','aa2') AND sweep_at=$1",
        )
        .bind(at)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(surviving, 2);
    }
    isolated(run).await
}
