use super::*;

async fn approved_device(db: &Database) -> (Driver, Workspace) {
    let (d, ports) = fixture(db).await;
    approve(
        &d,
        &ports,
        json!({"action":"device.exec","deviceId":"d","command":"synthetic-private"}),
    )
    .await;
    (d, ports)
}

#[tokio::test]
async fn ended_task_closes_unsent_claim_and_approval_once() {
    isolated(|db| async move {
        let (d, ports) = approved_device(&db).await;
        db.seed(&d.store,&d.ctx,&d.fence,
            "UPDATE app.tasks SET status='failed',ended_at=102 WHERE id='t';
             DELETE FROM app.run_lease WHERE task_id='t'").await;
        let (mut tx, mut attempt) = claim(&d).await;
        let current = attempt.attempt_id;
        attempt.attempt_id = uuid::Uuid::new_v4();
        assert!(matches!(tx.begin_effect(&attempt,&ports).await, Err(CoreError::StaleFence)));
        drop(tx);
        attempt.attempt_id = current;
        let mut tx = d.tx().await;
        assert!(tx.begin_effect(&attempt,&ports).await.unwrap().is_none());
        tx.commit().await.unwrap();

        let closed: bool = sqlx::query_scalar(
            "SELECT o.state='cancelled' AND o.attempt_id=$1 AND o.claim_epoch=$2
                 AND o.claim_until IS NULL AND o.attempts=0 AND c.status='cancelled'
                 AND a.status='cancelled' AND c.delivery_run IS NULL
                 AND NOT EXISTS(SELECT FROM app.pending_tool WHERE call_id=c.id)
                 AND NOT EXISTS(SELECT FROM app.runtime_deliveries WHERE tool_call_id=c.id)
                 AND NOT EXISTS(SELECT FROM app.runtime_receipt WHERE kind='tool')
                 AND EXISTS(SELECT FROM app.audit_records WHERE action='tool.cancelled'
                    AND entity_id=o.attempt_id::text AND details_json::jsonb='{\"reason\":\"task_closed\",\"stage\":\"claim\"}'::jsonb)
             FROM app.outbox o JOIN app.tool_calls c USING(wid,effect_key)
             JOIN app.approvals a ON (a.wid,a.tool_call_id)=(c.wid,c.id) WHERE c.id='call'")
            .bind(current).bind(d.fence.epoch() as i64).fetch_one(&db.admin).await.unwrap();
        assert!(closed);
        let mut tx = d.tx().await;
        assert_eq!(tx.recover_effects().await.unwrap(),0);
        assert!(tx.claim_due(TOOLS,4).await.unwrap().is_empty());
        assert!(matches!(tx.begin_effect(&attempt,&ports).await,Err(CoreError::StaleFence)));
    }).await;
}

#[tokio::test]
async fn resumable_task_without_lease_keeps_the_approved_call() {
    for status in [
        "queued",
        "running",
        "awaiting_approval",
        "paused",
        "needs_reconciliation",
    ] {
        isolated(move |db| async move {
            let (d, ports) = approved_device(&db).await;
            db.seed(&d.store,&d.ctx,&d.fence,&format!(
                "DELETE FROM app.run_lease WHERE task_id='t';
                 UPDATE app.tasks SET status='{status}' WHERE id='t'"
            )).await;
            let (mut tx, attempt) = claim(&d).await;
            let before: f64 = sqlx::query_scalar("SELECT extract(epoch FROM clock_timestamp())::double precision")
                .fetch_one(&db.admin).await.unwrap();
            assert!(tx.begin_effect(&attempt,&ports).await.unwrap().is_none());
            tx.commit().await.unwrap();
            let deferred: bool = sqlx::query_scalar(
                "SELECT o.state='ready' AND o.attempt_id IS NULL AND o.claim_epoch IS NULL
                    AND o.claim_until IS NULL AND o.attempts=0 AND o.due_at>=to_timestamp($1)+interval '1 second'
                    AND c.status='ready' AND a.status='approved'
                 FROM app.outbox o JOIN app.tool_calls c USING(wid,effect_key)
                 JOIN app.approvals a ON (a.wid,a.tool_call_id)=(c.wid,c.id) WHERE c.id='call'")
                .bind(before).fetch_one(&db.admin).await.unwrap();
            assert!(deferred, "{status}");
        }).await;
    }
}

async fn batch_with_bad_sibling(db: &Database, d: &Driver) -> Vec<Attempt> {
    let key = core_domain::access::EffectKey::new(TOOLS, "bad", "synthetic", 0).unwrap();
    // A valid JSON array can't decode as an Operation argument object.
    // Model a previously abandoned claim without weakening any guards.
    db.seed(&d.store, &d.ctx, &d.fence, &format!(r#"
        INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,
            runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,
            target_id,arguments_json,canonical_envelope,argument_hash,status,created_at,effect_key)
          SELECT wid,'bad',task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,
            runtime_session_id,assistant_entry_id,'bad',tool_name,tool_version,target_kind,
            target_id,'["private-argument"]',canonical_envelope,argument_hash,'ready',created_at,'{key}'
          FROM app.tool_calls WHERE id='call';
        INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at,claim_until,claim_epoch,attempt_id)
          VALUES(app.current_wid(),'{key}','runtime.tool','bad','claimed',now(),now()-interval '1 minute',1,gen_random_uuid());
    "#, key=key.as_str())).await;
    let mut tx = d.tx().await;
    assert_eq!(tx.recover_effects().await.unwrap(), 1);
    let mut batches = tx.claim_tool_batches(4).await.unwrap();
    assert_eq!(batches.len(), 1);
    let batch = batches.pop().unwrap();
    assert_eq!(batch.len(), 2);
    tx.commit().await.unwrap();
    batch
}

#[tokio::test]
async fn recovered_bad_arguments_fail_once_without_blocking_a_sibling() {
    isolated(|db| async move {
        let (d, ports) = approved_device(&db).await;
        let batch = batch_with_bad_sibling(&db, &d).await;
        for attempt in batch {
            let mut tx = d.tx().await;
            let send = tx.begin_effect_with_run(&attempt,&ports).await.unwrap();
            assert_eq!(send.is_some(), attempt.payload_ref=="call");
            tx.commit().await.unwrap();
        }
        let failed: bool = sqlx::query_scalar(
            "SELECT c.status='failed' AND o.state='cancelled' AND o.attempts=0 AND o.attempt_id IS NOT NULL
                AND c.result_json NOT LIKE '%private-argument%'
                AND EXISTS(SELECT FROM app.runtime_deliveries WHERE tool_call_id=c.id AND status='pending')
                AND EXISTS(SELECT FROM app.audit_records WHERE action='tool.failed' AND entity_id=c.id
                    AND details_json::jsonb->>'stage'='decode' AND details_json NOT LIKE '%private-argument%')
             FROM app.tool_calls c JOIN app.outbox o USING(wid,effect_key) WHERE c.id='bad'")
            .fetch_one(&db.admin).await.unwrap();
        assert!(failed);
        assert!(d.tx().await.claim_tool_batches(4).await.unwrap().is_empty());
    }).await;
}

#[tokio::test]
async fn approval_lost_at_start_rolls_back_provisional_sending() {
    isolated(|db| async move {
        let (d, ports) = approved_device(&db).await;
        // Simulate losing the conditional approval update after recheck.
        sqlx::raw_sql(
            "CREATE FUNCTION app.fixture_deny_consumption() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN RETURN NULL; END $$;
             CREATE TRIGGER deny_consumption BEFORE UPDATE OF status ON app.approvals
             FOR EACH ROW WHEN(NEW.status='consumed') EXECUTE FUNCTION app.fixture_deny_consumption()",
        ).execute(&db.admin).await.unwrap();
        let (mut tx, attempt) = claim(&d).await;
        assert!(tx.begin_effect(&attempt,&ports).await.unwrap().is_none());
        tx.commit().await.unwrap();
        let denied: bool = sqlx::query_scalar(
            "SELECT c.status='failed' AND c.delivery_run IS NULL AND a.status='cancelled'
               AND o.state='cancelled' AND o.attempts=0 AND o.attempt_id=$1
               AND NOT EXISTS(SELECT FROM app.audit_records WHERE action='tool.dispatch')
               AND EXISTS(SELECT FROM app.audit_records WHERE action='tool.failed' AND details_json::jsonb->>'stage'='start')
             FROM app.outbox o JOIN app.tool_calls c USING(wid,effect_key)
             JOIN app.approvals a ON (a.wid,a.tool_call_id)=(c.wid,c.id) WHERE c.id='call'")
             .bind(attempt.attempt_id).fetch_one(&db.admin).await.unwrap();
        assert!(denied);
    }).await;
}

#[tokio::test]
async fn forgotten_task_cannot_dispatch_or_receive_a_result() {
    isolated(|db| async move {
        let (d, ports) = approved_device(&db).await;
        db.seed(
            &d.store,
            &d.ctx,
            &d.fence,
            "INSERT INTO app.memory_forgotten_tasks(wid,task_id) VALUES(app.current_wid(),'t')",
        )
        .await;
        let (mut tx, attempt) = claim(&d).await;
        assert!(tx.begin_effect(&attempt, &ports).await.unwrap().is_none());
        tx.commit().await.unwrap();
        let retired: bool = sqlx::query_scalar(
            "SELECT o.state='cancelled' AND o.attempts=0 AND c.status='cancelled'
               AND c.result_json IS NULL AND a.status='cancelled'
               AND NOT EXISTS(SELECT FROM app.runtime_deliveries WHERE tool_call_id=c.id)
               AND NOT EXISTS(SELECT FROM app.audit_records WHERE action='tool.dispatch')
             FROM app.outbox o JOIN app.tool_calls c USING(wid,effect_key)
             JOIN app.approvals a ON (a.wid,a.tool_call_id)=(c.wid,c.id) WHERE c.id='call'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(retired);
    })
    .await;
}

#[tokio::test]
async fn stop_before_commit_rolls_back_approval_send_and_audit() {
    isolated(|db| async move {
        let (d, ports) = approved_device(&db).await;
        let (mut tx, attempt) = claim(&d).await;
        let op = tx.begin_effect(&attempt, &ports).await.unwrap().unwrap();
        assert!(matches!(
            prepare_outbound(&mut tx, &attempt, &op, &ports)
                .await
                .unwrap(),
            Preparation::Ready(_)
        ));
        // Cancel during the store's final checks, after all provisional DML.
        let stop = d.stop.clone();
        tx.check_before_commit(Arc::new(move || {
            stop.cancel();
            Ok(())
        }));
        tool_job::ToolGuard::new(&d).guard_commit(&mut tx).unwrap();
        assert!(matches!(tx.commit().await, Err(CoreError::StaleFence)));
        assert_unstarted(&db, attempt.attempt_id).await;
    })
    .await;
}

async fn assert_unstarted(db: &Database, attempt: uuid::Uuid) {
    let intact: bool = sqlx::query_scalar(
        "SELECT c.status='ready' AND c.delivery_run IS NULL AND a.status='approved'
           AND o.state='claimed' AND o.attempts=0 AND o.attempt_id=$1
           AND NOT EXISTS(SELECT FROM app.audit_records WHERE entity_id=c.id AND action IN ('tool.dispatch','tool.denied'))
           AND NOT EXISTS(SELECT FROM app.runtime_receipt WHERE kind='tool')
           AND NOT EXISTS(SELECT FROM app.runtime_deliveries WHERE tool_call_id=c.id)
         FROM app.tool_calls c JOIN app.outbox o USING(wid,effect_key)
         JOIN app.approvals a ON (a.wid,a.tool_call_id)=(c.wid,c.id) WHERE c.id='call'")
        .bind(attempt).fetch_one(&db.admin).await.unwrap();
    assert!(intact);
}

async fn approved_worker(db: &Database) -> (Driver, Run) {
    let (mut d, ports) = fixture(db).await;
    let run = approve(
        &d,
        &ports,
        json!({"action":"device.exec","deviceId":"d","command":"fixture"}),
    )
    .await;
    Arc::get_mut(&mut d.engine).unwrap().ports = Arc::new(ports);
    (d, run)
}

#[tokio::test]
async fn cancelled_run_or_workspace_cannot_prepare_an_approved_call() {
    isolated(|db| async move {
        let (d, run) = approved_worker(&db).await;
        let active = d.engine.run_masks.register(db.wid, &run);
        let (tx, attempt) = claim(&d).await;
        drop(tx);
        let id = attempt.attempt_id;
        let mut guard = tool_job::ToolGuard::new(&d);
        let mut sends = JoinSet::new();
        active.masks().cancelled.cancel();
        assert_eq!(
            tool_job::prepare_attempt(&d, &mut guard, attempt, &mut sends).await,
            Err(CoreError::StaleFence)
        );
        assert!(sends.is_empty());
        assert_unstarted(&db, id).await;

        let mut tx = d.tx().await;
        let guard = tool_job::ToolGuard::new(&d);
        d.store.revoke();
        assert_eq!(guard.guard_commit(&mut tx), Err(CoreError::StaleFence));
    })
    .await;
}

#[tokio::test]
async fn shutdown_between_commit_and_transport_registers_only_the_proven_unsent_attempt() {
    isolated(|db| async move {
        let (d, run) = approved_worker(&db).await;
        let _active = d.engine.run_masks.register(db.wid, &run);
        let (tx, attempt) = claim(&d).await;
        drop(tx);
        let id = attempt.attempt_id;
        let mut sends = JoinSet::new();
        let mut guard = tool_job::ToolGuard::new(&d);
        tool_job::prepare_attempt(&d, &mut guard, attempt, &mut sends).await.unwrap();
        // The single-thread runtime has not polled the spawned sender yet.
        // The fixture transport panics if invoked.
        d.stop.cancel();
        assert_eq!(sends.join_next().await.unwrap().unwrap(), Ok(()));
        assert!(sends.is_empty());
        let closed: bool = sqlx::query_scalar(
            "SELECT c.status='cancelled' AND a.status='consumed' AND a.effect_key=o.effect_key
               AND o.state='failed' AND o.attempts=1 AND o.attempt_id=$1
               AND (SELECT count(*)=1 FROM app.runtime_receipt WHERE kind='tool' AND request_id=$1::uuid::text)
             FROM app.tool_calls c JOIN app.outbox o USING(wid,effect_key)
             JOIN app.approvals a ON (a.wid,a.tool_call_id)=(c.wid,c.id) WHERE c.id='call'")
            .bind(id).fetch_one(&db.admin).await.unwrap();
        assert!(closed);
        assert!(d.tx().await.claim_tool_batches(4).await.unwrap().is_empty());
    }).await;
}

#[tokio::test]
async fn shutdown_after_handoff_does_not_infer_non_execution() {
    isolated(|db| async move {
        let (d, ports) = approved_device(&db).await;
        let (mut tx, attempt) = claim(&d).await;
        let op = tx.begin_effect(&attempt, &ports).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let stop = d.stop.clone();
        let outbound: Outbound = Box::new(move |call| Box::pin(async move {
            stop.cancel();
            assert!(call.cancel.is_cancelled());
            Err(CoreError::Timeout)
        }));
        let result = tool_job::dispatch_committed(
            &d, &op, Some(outbound), &d.store.revoked(), &CancellationToken::new()
        ).await.unwrap();
        assert!(matches!(result, Dispatch::Unknown));
        let receipt = ToolReceipt {attempt:&attempt, operation:&op, result:&result, mask:&ports};
        d.store.register_result(&d.ctx,&d.fence,&receipt).await.unwrap();
        let unknown: bool = sqlx::query_scalar(
            "SELECT c.status='unknown' AND a.status='consumed' AND o.state='unknown' AND o.attempts=1
             FROM app.tool_calls c JOIN app.outbox o USING(wid,effect_key)
             JOIN app.approvals a ON (a.wid,a.tool_call_id)=(c.wid,c.id) WHERE c.id='call'")
            .fetch_one(&db.admin).await.unwrap();
        assert!(unknown);
        assert!(d.tx().await.claim_tool_batches(4).await.unwrap().is_empty());
    }).await;
}

#[tokio::test]
async fn lost_final_claim_rolls_back_the_rejection_and_approval() {
    isolated(|db| async move {
        let (d, ports) = approved_device(&db).await;
        db.seed(
            &d.store,
            &d.ctx,
            &d.fence,
            "UPDATE app.device_local_grants SET status='revoked'",
        )
        .await;
        let (mut tx, attempt) = claim(&d).await;
        // Check the order at the actual outbox update, then simulate an
        // unsuccessful final compare-and-set without changing its identity.
        sqlx::raw_sql(
            "CREATE FUNCTION app.fixture_lose_claim() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
               IF NOT EXISTS(SELECT FROM app.tool_calls c JOIN app.approvals a
                   ON (a.wid,a.tool_call_id)=(c.wid,c.id)
                   WHERE c.id=OLD.payload_ref AND c.status='rejected' AND a.status='cancelled')
               THEN RAISE EXCEPTION 'outbox updated before rejection'; END IF;
               RETURN NULL;
             END $$;
             CREATE TRIGGER lose_claim BEFORE UPDATE OF state ON app.outbox
             FOR EACH ROW WHEN(OLD.state='claimed' AND NEW.state='cancelled')
             EXECUTE FUNCTION app.fixture_lose_claim()",
        )
        .execute(&db.admin)
        .await
        .unwrap();
        assert!(matches!(
            tx.begin_effect(&attempt, &ports).await,
            Err(CoreError::StaleFence)
        ));
        assert!(matches!(tx.commit().await, Err(CoreError::StaleFence)));
        assert_unstarted(&db, attempt.attempt_id).await;
    })
    .await;
}

#[tokio::test]
async fn concurrent_stop_and_policy_rejection_close_the_same_claim_once() {
    isolated(|db| async move {
        let (d, ports) = approved_device(&db).await;
        db.seed(&d.store, &d.ctx, &d.fence, "UPDATE app.device_local_grants SET status='revoked'").await;
        let (mut rejecting, attempt) = claim(&d).await;
        let mut stopping = d.tx().await;
        let reject = async {
            match rejecting.begin_effect(&attempt, &ports).await {
                Ok(None) => { rejecting.commit().await.unwrap(); }
                Err(CoreError::StaleFence) => drop(rejecting),
                _ => panic!("unexpected dispatch or database contention"),
            }
        };
        let stop = async {
            stopping.stop_tasks(&["t".into()], "fixture", &ports).await.unwrap();
            stopping.commit().await.unwrap();
        };
        tokio::join!(reject, stop);
        let closed: bool = sqlx::query_scalar(
            "SELECT c.status IN ('cancelled','rejected') AND a.status='cancelled'
               AND o.state='cancelled' AND o.attempt_id=$1 AND o.attempts=0
               AND NOT EXISTS(SELECT FROM app.runtime_receipt WHERE kind='tool')
               AND (c.status='rejected')=EXISTS(SELECT FROM app.runtime_deliveries WHERE tool_call_id=c.id)
             FROM app.tool_calls c JOIN app.outbox o USING(wid,effect_key)
             JOIN app.approvals a ON (a.wid,a.tool_call_id)=(c.wid,c.id) WHERE c.id='call'")
            .bind(attempt.attempt_id).fetch_one(&db.admin).await.unwrap();
        assert!(closed);
    }).await;
}

#[tokio::test]
async fn shutdown_between_siblings_preserves_the_second_approval() {
    isolated(|db| async move {
        let (d, run) = approved_worker(&db).await;
        let _active = d.engine.run_masks.register(db.wid, &run);
        let mut batch = batch_with_bad_sibling(&db, &d).await;
        batch.sort_by_key(|a| a.payload_ref == "bad");
        let mut guard = tool_job::ToolGuard::new(&d);
        let mut sends = JoinSet::new();
        tool_job::prepare_attempt(&d, &mut guard, batch.pop().unwrap(), &mut sends)
            .await
            .unwrap();
        d.stop.cancel();
        let second = batch.pop().unwrap();
        let id = second.attempt_id;
        assert_eq!(
            tool_job::prepare_attempt(&d, &mut guard, second, &mut sends).await,
            Err(CoreError::StaleFence)
        );
        assert!(sends.is_empty());
        assert_unstarted(&db, id).await;
    })
    .await;
}
