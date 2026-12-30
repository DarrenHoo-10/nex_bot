use super::*;

fn limited() -> Result<Option<RunOutcome>> {
    Ok(Some(RunOutcome::Recoverable(FailureCode::RateLimited)))
}

async fn reap(d: &Driver) {
    let mut tx = d.store.write(&d.ctx, &d.fence).await.unwrap();
    assert_eq!(
        tx.reap_expired_runs(&*d.engine.ports)
            .await
            .unwrap()
            .completed,
        1
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn rate_limit_retries_once_on_direct_close_or_deferred_close_after_takeover() {
    for defer in [false, true] {
        isolated(move |db| async move {
            let mut d = claimed(&db).await;
            if defer {
                // Fail all attempts to commit the requeue, not the marker.
                sqlx::raw_sql("CREATE FUNCTION app.retry_busy() RETURNS trigger LANGUAGE plpgsql AS $$
                    BEGIN RAISE SQLSTATE '55P03'; END $$;
                    CREATE CONSTRAINT TRIGGER retry_busy AFTER UPDATE ON app.tasks
                    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.status='queued')
                    EXECUTE FUNCTION app.retry_busy()")
                    .execute(&db.admin).await.unwrap();
            }
            let original: i64 = sqlx::query_scalar("SELECT deadline_ms FROM app.run_lease")
                .fetch_one(&db.admin).await.unwrap();
            let before = now();
            let worker = d.scope().await.register(run()).unwrap();
            d.finish_worker(worker, limited()).await.unwrap();
            if defer {
                let fenced: bool = sqlx::query_scalar(
                    "SELECT deadline_ms <= $1 AND (completion_code::jsonb->>'retry_deadline_ms')::bigint=$2
                       AND (SELECT status='running' FROM app.tasks)
                       AND (SELECT retries=0 FROM app.chat_dispatch)
                     FROM app.run_lease",
                ).bind(now()).bind(original).fetch_one(&db.admin).await.unwrap();
                assert!(fenced);
                let mut tx = d.store.write(&d.ctx, &d.fence).await.unwrap();
                assert_eq!(tx.assert_run(&run()).await, Err(CoreError::StaleFence));
                assert_eq!(
                    tx.settle_run_exit(&run(), &Err(CoreError::Internal), &*d.engine.ports).await,
                    Err(CoreError::Conflict),
                );
                drop(tx);
                // A second handoff cannot overwrite the first decision.
                let mut tx = d.store.write(&d.ctx, &d.fence).await.unwrap();
                tx.defer_run_exit(&run(), &Err(CoreError::Internal)).await.unwrap();
                tx.commit().await.unwrap();
                sqlx::raw_sql("DROP TRIGGER retry_busy ON app.tasks").execute(&db.admin).await.unwrap();
                db.phase("RUST_ACTIVE").await;
                d.store = db.fresh_store().await;
                d.fence = d.ctx.claim(&d.store, &call()).await.unwrap();
                let mut tx = d.store.write(&d.ctx, &d.fence).await.unwrap();
                tx.recover_runs(&*d.engine.ports).await.unwrap();
                tx.commit().await.unwrap();
                reap(&d).await;
            }
            let retried: bool = sqlx::query_scalar(
                "SELECT (SELECT status='queued' AND ended_at IS NULL FROM app.tasks)
                    AND (SELECT retries=1 AND due_ms BETWEEN $1 AND $2 FROM app.chat_dispatch)
                    AND (SELECT count(*)=1 FROM app.audit_records WHERE action='run.end')
                    AND NOT EXISTS(SELECT FROM app.run_lease)
                    AND NOT EXISTS(SELECT FROM app.model_invocations)
                    AND NOT EXISTS(SELECT FROM app.transcript)",
            ).bind(before + 1000).bind(now() + 1000).fetch_one(&db.admin).await.unwrap();
            assert!(retried);
        }).await;
    }
}

#[tokio::test]
async fn deferral_does_not_renew_an_expired_run_or_replay_committed_or_uncertain_effects() {
    for setup in [
        "UPDATE app.run_lease SET deadline_ms=1",
        "UPDATE app.chat_dispatch SET retries=3",
        PERMIT,
        "INSERT INTO app.model_invocations(wid,id,run_id,request_key,purpose,status,created_at)
            VALUES(app.current_wid(),'p','run','request','answer','succeeded',100)",
        "INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,
                assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,
                canonical_envelope,argument_hash,status,result_json,result_hash,created_at)
            VALUES(app.current_wid(),'call','t','run','personal','local-owner','c','b','r','entry','provider-call',
                'device.exec','1','device','d','{}','{}',repeat('a',64),'succeeded','{}',repeat('b',64),100)",
    ] {
        isolated(move |db| async move {
            let d = claimed(&db).await;
            db.seed(&d.store, &d.ctx, &d.fence, setup).await;
            let retries: i32 = sqlx::query_scalar("SELECT retries FROM app.chat_dispatch")
                .fetch_one(&db.admin).await.unwrap();
            let mut tx = d.store.write(&d.ctx, &d.fence).await.unwrap();
            tx.defer_run_exit(&run(), &limited()).await.unwrap();
            tx.commit().await.unwrap();
            reap(&d).await;
            let terminal: bool = sqlx::query_scalar(
                "SELECT (SELECT status='failed' AND ended_at IS NOT NULL FROM app.tasks)
                    AND (SELECT retries=$1 FROM app.chat_dispatch)
                    AND NOT EXISTS(SELECT FROM app.run_lease)
                    AND NOT EXISTS(SELECT FROM app.model_invocations WHERE status='in_flight')",
            ).bind(retries).fetch_one(&db.admin).await.unwrap();
            assert!(terminal, "{setup}");
        }).await;
    }
}
