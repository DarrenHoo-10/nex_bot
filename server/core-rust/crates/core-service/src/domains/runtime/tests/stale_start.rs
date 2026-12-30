use super::*;

const WITHDRAWAL: &str = r#"
    INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms)
        SELECT wid,'c',through+1,'withdrawal',branch_head,1,'redaction',
            '{"event_ids":["old-message"],"reason":"deleted","privacy_epoch":1}'::jsonb,1
        FROM app.session_checkpoint WHERE conversation_id='c' ORDER BY through DESC LIMIT 1;
    INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,model,pending_input_ids,privacy_epoch)
        SELECT wid,'c',through+1,'withdrawal',model,pending_input_ids,1
        FROM app.session_checkpoint WHERE conversation_id='c' ORDER BY through DESC LIMIT 1;
    UPDATE app.pending_tool SET through=through+1 WHERE conversation_id='c';
    UPDATE app.session_branch SET head_id='withdrawal' WHERE conversation_id='c';
"#;

#[tokio::test]
async fn withdrawal_before_load_releases_only_this_generation_and_delays_reclaim() {
    isolated(|db| async move {
        let d = driver(&db).await;
        let (old, start) = d.claim(false).await;
        db.seed(&d.store, &d.ctx, &d.fence, WITHDRAWAL).await;
        let before = now();
        d.work(old.clone(), start.clone()).await.unwrap();
        let state: (String, String, i64, i64, i64) = sqlx::query_as(
            "SELECT t.status,r.status,d.due_ms,(SELECT count(*) FROM app.run_lease),
                (SELECT count(*) FROM app.model_invocations)
             FROM app.tasks t JOIN app.task_runs r ON r.task_id=t.id
             JOIN app.chat_dispatch d ON d.task_id=t.id WHERE r.id=$1",
        )
        .bind(&old.id)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            (state.0.as_str(), state.1.as_str(), state.3, state.4),
            ("queued", "interrupted", 0, 0)
        );
        assert!(state.2 >= before + 1000);
        db.seed(
            &d.store,
            &d.ctx,
            &d.fence,
            "UPDATE app.chat_dispatch SET due_ms=0",
        )
        .await;
        let (current, _) = d.claim(false).await;
        assert!(current.generation > old.generation);
        assert_eq!(current.through, 1);
        d.work(old, start).await.unwrap();
        assert_eq!(d.tx().await.assert_run(&current).await.unwrap(), 1);
    })
    .await;
}

#[tokio::test]
async fn pending_erasure_is_not_claimed_and_a_model_permit_is_not_replayed() {
    isolated(|db| async move {
        let d = driver(&db).await;
        db.seed(
            &d.store,
            &d.ctx,
            &d.fence,
            "INSERT INTO app.memory_pending_targets(wid,kind,target_id,rule_id)
             VALUES(app.current_wid(),'tasks','t','pending')",
        )
        .await;
        assert!(
            d.tx()
                .await
                .claim_run(false, &Fake)
                .await
                .unwrap()
                .is_none()
        );
        db.seed(
            &d.store,
            &d.ctx,
            &d.fence,
            "DELETE FROM app.memory_pending_targets WHERE rule_id='pending'",
        )
        .await;
        let (run, start) = d.claim(false).await;
        let mut tx = d.tx().await;
        tx.model_permit(&run, "p", Purpose::Answer, "mock", 128, &Fake)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        db.seed(&d.store, &d.ctx, &d.fence, WITHDRAWAL).await;
        d.work(run.clone(), start).await.unwrap();
        assert_eq!(d.tx().await.assert_run(&run).await.unwrap(), 0);
    })
    .await;
}

#[tokio::test]
async fn withdrawal_before_maintenance_does_not_count_as_a_model_failure() {
    isolated(|db| async move {
        let d = driver(&db).await;
        db.seed(&d.store,&d.ctx,&d.fence,
            "UPDATE app.tasks SET status='succeeded',ended_at=101 WHERE id='t';
             INSERT INTO app.runtime_maintenance_due(wid,conversation_id,due_ms,reason,estimate)
             VALUES(app.current_wid(),'c',0,'budget',1) ON CONFLICT(wid,conversation_id) DO UPDATE SET due_ms=0,reason='budget'").await;
        let (run,start) = d.claim(true).await;
        db.seed(&d.store,&d.ctx,&d.fence,WITHDRAWAL).await;
        let before = now();
        d.work(run,start).await.unwrap();
        let (status,due,leases): (String,i64,i64) = sqlx::query_as(
            "SELECT m.status,d.due_ms,(SELECT count(*) FROM app.run_lease)
             FROM app.maintenance_runs m JOIN app.runtime_maintenance_due d USING(wid,conversation_id)")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(status,"interrupted");
        assert_eq!(leases,0);
        assert!((before+1000..=now()+1000).contains(&due));
    }).await;
}

#[tokio::test]
async fn independent_tool_dispatch_before_load_is_not_reissued() {
    isolated(|db| async move {
        let d = driver(&db).await;
        let (old, intent) = proposal(&d, "device.wake").await;
        let mut tx = d.tx().await;
        tx.propose(&old, &intent, &Fake).await.unwrap();
        // The call became ready before the previous runner finished parking.
        tx.interrupt_run(&old, RunOutcome::AwaitingApproval, &Fake)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let (run, start) = d.claim(false).await;
        let mut tx = d.tx().await;
        let attempt = tx.claim_due(TOOLS, 1).await.unwrap().pop().unwrap();
        tx.commit().await.unwrap();
        let mut tx = d.tx().await;
        tx.begin_effect(&attempt, &Fake).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        db.seed(&d.store, &d.ctx, &d.fence, WITHDRAWAL).await;
        d.work(run, start).await.unwrap();
        let (task, tool, leases): (String, String, i64) = sqlx::query_as(
            "SELECT t.status,c.status,(SELECT count(*) FROM app.run_lease)
             FROM app.tasks t JOIN app.tool_calls c ON c.task_id=t.id WHERE c.id='call'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            (task.as_str(), tool.as_str(), leases),
            ("needs_reconciliation", "unknown", 0)
        );
        assert!(d.tx().await.claim_due(TOOLS, 1).await.unwrap().is_empty());
    })
    .await;
}
