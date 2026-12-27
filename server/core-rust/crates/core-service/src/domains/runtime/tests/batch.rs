use super::*;

async fn cancelling(db: &Database, d: &Driver, extra: u32) {
    db.seed(&d.store, &d.ctx, &d.fence, &format!("
        UPDATE app.tasks SET status='cancelling' WHERE id='t';
        INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
            SELECT app.current_wid(),'c'||n,'b','fixture','open','personal' FROM generate_series(1,{extra}) n;
        INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id)
            SELECT app.current_wid(),'stop'||n,'b','fixture','c'||n,'cancelling',100+n,101+n,'personal'
            FROM generate_series(1,{extra}) n;
        INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,
            run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
            SELECT wid,id,id,workspace_id,owner_user_id,conversation_id,bot_id,'r',1,'worker','model',1,'mock','active',created_at
            FROM app.tasks WHERE status='cancelling';")).await;
}

#[tokio::test]
async fn twelve_locked_runs_commit_the_prefix_and_let_the_tail_pass() {
    isolated(|db| async move {
        let d = driver(&db).await;
        cancelling(&db, &d, 13).await;
        // Lock the dependent runs, not the tasks skipped by SKIP LOCKED.
        let mut held = db.admin.begin().await.unwrap();
        let locked: Vec<String> = sqlx::query_scalar(
            "SELECT task_id FROM app.task_runs WHERE task_id NOT IN ('t','stop13') FOR UPDATE",
        ).fetch_all(&mut *held).await.unwrap();
        assert_eq!(locked.len(), 12);

        let mut attempted = 0;
        for page in 0..14 {
            let mut tx = d.tx().await;
            let start = Instant::now();
            let count = tx.drain_stops(&Fake).await.unwrap().attempted;
            attempted += count;
            if attempted < 14 {
                assert!(tx.batch_full());
                assert_eq!(tx.drain_stops(&Fake).await.unwrap().attempted, 0);
            }
            tx.commit().await.unwrap();
            eprintln!("D08 locked batch {page}: {count} items, {:?}", start.elapsed());
            assert!(start.elapsed() < Duration::from_secs(2));
            assert!((1..=4).contains(&count));
            let (done, deferred): (i64, i64) = sqlx::query_as(
                "SELECT count(*) FILTER (WHERE status='cancelled'),
                 (SELECT count(*) FROM app.runtime_batch_retry WHERE kind='stop' AND reason='busy' AND attempts=1)
                 FROM app.tasks",
            ).fetch_one(&db.admin).await.unwrap();
            assert_eq!(done, if attempted == 14 { 2 } else { 1 });
            assert_eq!((done + deferred) as u64, attempted);
            if attempted == 14 {
                break;
            }
        }
        assert_eq!(attempted, 14);
        held.rollback().await.unwrap();

        db.seed(&d.store,&d.ctx,&d.fence,"UPDATE app.runtime_batch_retry SET next_ms=0").await;
        let mut tx = d.tx().await;
        assert_eq!(tx.drain_stops(&Fake).await.unwrap().attempted,12);
        tx.commit().await.unwrap();
        let cleared: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS(SELECT FROM app.runtime_batch_retry)
                AND NOT EXISTS(SELECT FROM app.tasks WHERE status<>'cancelled')
                AND NOT EXISTS(SELECT FROM app.task_runs WHERE ended_at IS NULL)",
        ).fetch_one(&db.admin).await.unwrap();
        assert!(cleared);
    }).await;
}

#[tokio::test]
async fn lost_fence_aborts_the_batch_instead_of_deferring_one_task() {
    isolated(|db| async move {
        let d = driver(&db).await;
        cancelling(&db, &d, 1).await;
        sqlx::raw_sql(
            "CREATE FUNCTION app.lose_fence() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN RAISE SQLSTATE 'P7001'; END $$;
            CREATE TRIGGER lose_fence BEFORE UPDATE OF status ON app.tasks
            FOR EACH ROW WHEN (NEW.id='stop1') EXECUTE FUNCTION app.lose_fence();",
        )
        .execute(&db.admin)
        .await
        .unwrap();
        let mut tx = d.tx().await;
        assert_eq!(tx.drain_stops(&Fake).await, Err(CoreError::StaleFence));
        drop(tx);
        let intact: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS(SELECT FROM app.runtime_batch_retry)
                AND NOT EXISTS(SELECT FROM app.tasks WHERE status<>'cancelling')
                AND NOT EXISTS(SELECT FROM app.task_runs WHERE ended_at IS NOT NULL)",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(intact);
    })
    .await;
}

#[tokio::test]
async fn expired_cancelled_generation_belongs_to_the_stop_queue() {
    isolated(|db| async move {
        let d = driver(&db).await;
        d.claim(false).await;
        let mut tx = d.tx().await;
        tx.control_task("t", false, &Local).await.unwrap();
        tx.commit().await.unwrap();
        db.seed(
            &d.store,
            &d.ctx,
            &d.fence,
            "UPDATE app.run_lease SET deadline_ms=1",
        )
        .await;
        let mut tx = d.tx().await;
        assert!(!tx.reap_expired_runs(&Fake).await.unwrap().more);
        assert_eq!(tx.drain_stops(&Fake).await.unwrap().attempted, 1);
        tx.commit().await.unwrap();
        let stopped: bool = sqlx::query_scalar(
            "SELECT status='cancelled' AND NOT EXISTS(SELECT FROM app.run_lease)
                AND NOT EXISTS(SELECT FROM app.runtime_batch_retry) FROM app.tasks WHERE id='t'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(stopped);
    })
    .await;
}

#[tokio::test]
async fn late_receipts_cannot_pin_the_first_prune_page() {
    isolated(|db| async move {
        let d = driver(&db).await;
        d.claim(false).await;
        db.seed(&d.store,&d.ctx,&d.fence,"
            UPDATE app.tasks SET status='succeeded',ended_at=200 WHERE id='t';
            INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,
                runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,
                arguments_json,canonical_envelope,argument_hash,status,created_at,retention_stage)
                SELECT wid,CASE WHEN n<=64 THEN 'late-'||n ELSE 'tail' END,task_id,id,workspace_id,owner_user_id,
                conversation_id,bot_id,runtime_session_id,'entry','call'||n,'device.info','1','device','test',
                '{}','{}',repeat('a',64),'cancelled',n,1 FROM app.task_runs CROSS JOIN generate_series(1,65) n;").await;
        let mut tx=d.tx().await;
        let blocked=tx.prune_calls(&Fake,35*DAY).await.unwrap();
        assert_eq!(blocked.completed,0);
        assert!(blocked.more);
        assert_eq!(batch_delay(&[blocked],Duration::from_secs(60)),Duration::from_secs(1));
        tx.commit().await.unwrap();

        let mut tx=d.tx().await;
        let tail=tx.prune_calls(&Fake,35*DAY).await.unwrap();
        assert_eq!(tail.completed,1);
        assert!(!tail.more);
        assert_eq!(batch_delay(&[tail],Duration::from_secs(60)),Duration::from_secs(60));
        tx.commit().await.unwrap();
        let counts:(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM app.runtime_batch_retry
              WHERE kind='prune' AND reason='in_use'),(SELECT retention_stage FROM app.tool_calls WHERE id='tail')")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(counts,(64,2));

        let mut tx=d.tx().await;
        let full=tx.prune_calls(&Fake,41*DAY).await.unwrap();
        assert_eq!(full.completed,64);
        assert!(full.more);
        assert_eq!(batch_delay(&[full],Duration::from_secs(60)),Duration::ZERO);
        tx.commit().await.unwrap();
        let cleared:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.runtime_batch_retry)
             AND NOT EXISTS(SELECT FROM app.tool_calls WHERE retention_stage<>2)")
            .fetch_one(&db.admin).await.unwrap();
        assert!(cleared);
    }).await;
}

#[tokio::test]
async fn boot_recovery_does_not_relock_a_deferred_stop() {
    isolated(|db| async move {
        let d = driver(&db).await;
        cancelling(&db, &d, 1).await;
        let mut held = db.admin.begin().await.unwrap();
        sqlx::query("SELECT id FROM app.task_runs WHERE task_id='t' FOR UPDATE")
            .fetch_one(&mut *held).await.unwrap();

        let mut tx = d.tx().await;
        tx.recover_runs(&Fake).await.unwrap();
        tx.commit().await.unwrap();
        let progress: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.tasks WHERE id='stop1' AND status='cancelled')
                AND EXISTS(SELECT FROM app.runtime_batch_retry WHERE kind='stop' AND item='t' AND attempts=1)",
        ).fetch_one(&db.admin).await.unwrap();
        assert!(progress);
        held.rollback().await.unwrap();

        // The first task keeps failing on later ticks. Newer tasks still finish.
        sqlx::query("ALTER TABLE app.tasks ADD CONSTRAINT persistent_failure CHECK (id<>'t' OR status<>'cancelled')")
            .execute(&db.admin).await.unwrap();
        for attempt in 2..=3 {
            db.seed(&d.store,&d.ctx,&d.fence,&format!("
                UPDATE app.runtime_batch_retry SET next_ms=0;
                INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id)
                VALUES(app.current_wid(),'later{attempt}','b','fixture','c1','cancelling',110,111,'personal');")).await;
            let mut tx = d.tx().await;
            assert_eq!(tx.drain_stops(&Fake).await.unwrap().attempted,2);
            tx.commit().await.unwrap();
            let state: (i32,i64) = sqlx::query_as(
                "SELECT attempts,(SELECT count(*) FROM app.tasks WHERE status='cancelled')
                 FROM app.runtime_batch_retry WHERE kind='stop' AND item='t'",
            ).fetch_one(&db.admin).await.unwrap();
            assert_eq!(state,(attempt,i64::from(attempt)));
        }
    }).await;
}

#[tokio::test]
async fn exhausted_budget_without_work_never_reschedules_immediately() {
    isolated(|db| async move {
        let d = driver(&db).await;
        let mut tx = d.tx().await;
        tx.lock_workflow().await.unwrap();
        // Consume the real budget before the first business item.
        tokio::time::sleep(Duration::from_millis(825)).await;
        assert!(tx.batch_full());
        let prune = tx.prune_calls(&Fake, now()).await.unwrap();
        let expire = tx.reap_expired_runs(&Fake).await.unwrap();
        let stop = tx.drain_stops(&Fake).await.unwrap();
        tx.commit().await.unwrap();
        for batch in [prune, expire, stop] {
            assert_eq!(batch.attempted, 0);
            assert!(batch.more);
        }
        assert_eq!(
            batch_delay(&[prune], Duration::from_secs(60)),
            Duration::from_secs(1)
        );
        assert_eq!(
            batch_delay(&[expire, stop], Duration::from_secs(1)),
            Duration::from_secs(1)
        );
    })
    .await;
}
