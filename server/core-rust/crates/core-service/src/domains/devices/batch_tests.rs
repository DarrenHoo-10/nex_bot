use super::*;
use core_store::ReadTx;

#[tokio::test]
async fn cancellation_commits_a_bounded_prefix_even_when_twelve_calls_are_locked() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        for n in 0..14 {
            pending_call(
                &db,
                &store,
                &ctx,
                &f,
                &format!("{n:064x}"),
                &format!("call-{n:02}"),
            )
            .await;
        }
        let fixture = Fixture {
            ctx: ctx.clone(),
            device: "fixture".into(),
            count: AtomicUsize::new(0),
        };
        let mut held = db.admin.begin().await.unwrap();
        let locked: Vec<String> = sqlx::query_scalar(
            // FOR UPDATE also locks rows skipped by OFFSET. Select the
            // middle twelve first, then lock exactly those call rows.
            "WITH middle AS MATERIALIZED (
               SELECT wid,id FROM app.device_calls ORDER BY device_id,id OFFSET 1 LIMIT 12
             ) SELECT c.id FROM app.device_calls c JOIN middle USING(wid,id) FOR UPDATE OF c",
        )
        .fetch_all(&mut *held)
        .await
        .unwrap();
        assert_eq!(locked.len(), 12);
        let mut after = None;
        let mut seen = std::collections::HashSet::new();
        for page_no in 0..16 {
            let mut tx = store.write(&ctx, &f).await.unwrap();
            let page = tx
                .cancel_device_task("task", &fixture, after)
                .await
                .unwrap();
            assert!(page.error.is_none());
            assert!(
                page.targets
                    .iter()
                    .filter(|(_, id, _, _)| locked.contains(id))
                    .count()
                    <= 3
            );
            if page_no == 0 {
                assert!(tx.batch_full());
                assert!(page.next.is_some());
                assert!(!page.targets.is_empty());
            }
            if let Some(cursor) = &page.next {
                let last = page.targets.last().unwrap();
                assert_eq!((&cursor.0, &cursor.1), (&last.0, &last.1));
            }
            let committed = tx.commit().await.unwrap();
            assert_eq!(committed.effects.len(), page.targets.len());
            for (_, id, _, _) in page.targets {
                assert!(seen.insert(id));
            }
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        assert_eq!(seen.len(), 14);
        let stopped: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.outbox WHERE kind='device.cancel'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(stopped, 14);
        let unknown: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.device_calls WHERE status='unknown'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(unknown, 2);
        held.rollback().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(!tx.sweep_devices(true, &fixture).await.unwrap());
        tx.commit().await.unwrap();
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .pending_device_reviews(&owner())
                .await
                .unwrap()
                .len(),
            14
        );
    }
    isolated(run).await;
}

#[tokio::test]
async fn busy_recovery_backoff_never_hides_the_unvisited_tail() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let (fixture, bad) = pending_call(&db, &store, &ctx, &f, &"f".repeat(64), "defer").await;
        for n in 0..13 {
            pending_call(
                &db,
                &store,
                &ctx,
                &f,
                &format!("{n:064x}"),
                &format!("recover-{n:02}"),
            )
            .await;
        }
        let mut held = db.admin.begin().await.unwrap();
        let locked:Vec<String>=sqlx::query_scalar("SELECT payload_ref FROM app.outbox WHERE kind='device.call' AND payload_ref LIKE 'recover-%' ORDER BY payload_ref LIMIT 12 FOR UPDATE")
            .fetch_all(&mut *held).await.unwrap();
        assert_eq!(locked.len(), 12);
        let mut last = 0;
        for _ in 0..15 {
            let mut tx = store.write(&ctx, &f).await.unwrap();
            let more = tx.sweep_devices(true, &fixture).await.unwrap();
            assert!(tx.commit().await.unwrap().effects.is_empty());
            let (busy, healthy): (i64, i64) = sqlx::query_as(
                "SELECT count(*) FILTER(WHERE recovery_after>0 AND id<>'defer'),
              count(*) FILTER(WHERE status='unknown') FROM app.device_calls",
            )
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!((0..=3).contains(&(busy - last)));
            last = busy;
            if !more {
                assert_eq!((busy, healthy), (12, 1));
                break;
            }
        }
        assert_eq!(last, 12);
        held.rollback().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.device_calls SET recovery_after=1 WHERE recovery_after>0",
        )
        .await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.sweep_devices(false, &fixture).await.unwrap();
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert_eq!(
            read.pending_device_reviews(&owner()).await.unwrap().len(),
            13
        );
        assert_eq!(
            read.device_effect(&bad.device, "defer").await.unwrap(),
            Some(EffectState::Sending)
        );
        let key = core_store::domains::devices::operation_key(
            "device.wake",
            "deferred-wake",
            &fixture.device,
        )
        .unwrap();
        assert_eq!(read.effect_state(&key).await.unwrap(), None);
    }
    isolated(run).await;
}

#[tokio::test]
async fn gateway_continues_after_busy_intents_and_reports_the_missing_stops() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        for n in 0..5 {
            pending_call(
                &db,
                &store,
                &ctx,
                &f,
                &format!("{n:064x}"),
                &format!("stop-{n}"),
            )
            .await;
        }
        let app = device_app(&store, &ctx, "fixture");
        // Fail the three middle intents in dispatch order. The final call
        // needs a new transaction, even though the first page has errors.
        sqlx::raw_sql("CREATE FUNCTION app.busy_stop() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN
              IF NEW.kind='device.cancel' AND NEW.payload_ref IN
                (SELECT id FROM app.device_dispatch ORDER BY device_id,id OFFSET 1 LIMIT 3)
              THEN RAISE EXCEPTION 'contended' USING ERRCODE='55P03'; END IF;
              RETURN NEW;
            END $$;
            CREATE TRIGGER busy_stop BEFORE INSERT ON app.outbox FOR EACH ROW EXECUTE FUNCTION app.busy_stop()")
            .execute(&db.admin).await.unwrap();
        for _ in 0..2 {
            assert_eq!(
                Gateway::cancel_task(&app, &ctx, &f, "task").await,
                Err(CoreError::Busy)
            );
            let stopped: Vec<bool> = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM app.outbox o WHERE o.kind='device.cancel'
                 AND o.payload_ref=p.id AND o.state='cancelled')
                 FROM app.device_dispatch p ORDER BY p.device_id,p.id",
            )
            .fetch_all(&db.admin)
            .await
            .unwrap();
            assert_eq!(stopped, [true, false, false, false, true]);
        }
        sqlx::query("DROP TRIGGER busy_stop ON app.outbox")
            .execute(&db.admin)
            .await
            .unwrap();
        Gateway::cancel_task(&app, &ctx, &f, "task").await.unwrap();
        let total: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.outbox WHERE kind='device.cancel' AND state='cancelled'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(total, 5);
    }
    isolated(run).await;
}

#[tokio::test]
async fn exhausted_stop_page_still_advances_and_shutdown_stops_paging() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let (fixture, link) = pending_call(&db, &store, &ctx, &f, &"a".repeat(64), "stop").await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        // Exhaust the same batch threshold deterministically, without a
        // wall-clock race against the server's two-second transaction limit.
        for _ in 0..3 {
            tx.begin_item().await.unwrap();
            assert_eq!(
                tx.end_item::<()>(Err(CoreError::Busy)).await.unwrap(),
                Err(CoreError::Busy)
            );
        }
        assert!(tx.batch_full());
        let page = tx.cancel_device_task("task", &fixture, None).await.unwrap();
        assert_eq!(page.targets.len(), 1);
        assert_eq!(page.next, Some((link.device.clone(), "stop".into())));
        assert_eq!(tx.commit().await.unwrap().effects.len(), 1);
        let app = device_app(&store, &ctx, &link.device);
        app.shutdown.cancel();
        assert_eq!(
            Gateway::cancel_task(&app, &ctx, &f, "task").await,
            Err(CoreError::Busy)
        );
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .effect_state(&page.targets[0].3)
                .await
                .unwrap(),
            Some(EffectState::Ready)
        );
    }
    isolated(run).await;
}
