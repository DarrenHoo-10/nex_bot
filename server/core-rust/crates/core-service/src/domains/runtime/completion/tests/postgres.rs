use super::*;
use core_store::postgres::fixture::{Database, call, isolated};

mod denial;
mod retry;

async fn claimed(db: &Database) -> Driver {
    let store = db.store().await;
    let (ctx, ports) = crate::compose::tools::fixture_workspace(store.clone(), db.wid).await;
    let fence = ctx.claim(&store, &call()).await.unwrap();
    db.seed(&store,&ctx,&fence,&format!("
        INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
        INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
        INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','local-owner','active');
        INSERT INTO app.inbox(wid,bot_id,owner_id,workspace_id) VALUES(app.current_wid(),'b','local-owner','personal');
        INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id) VALUES(app.current_wid(),'c','b','local-owner','open','personal');
        INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
          VALUES(app.current_wid(),'r','personal','local-owner','c','b','r','1','1','active',100);
        INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id,run_generation)
          VALUES(app.current_wid(),'t','b','local-owner','c','running',100,101,'personal',3);
        INSERT INTO app.chat_dispatch(wid,task_id,selection,due_ms) VALUES(app.current_wid(),'t','{{}}',0);
        INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,
          worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
          VALUES(app.current_wid(),'run','t','personal','local-owner','c','b','r',3,'run','fixture',1,'mock','active',100);
        INSERT INTO app.run_lease(wid,conversation_id,run_id,generation,task_id,runtime_id,owner_epoch,checkpoint_id,through,deadline_ms,created_ms)
          VALUES(app.current_wid(),'c','run',3,'t','r',{},'run',0,{},100)",fence.epoch(),run().deadline)).await;
    let supervisor = Supervisor {
        executable: "unused".into(),
        arguments: vec![],
        chat_slots: Arc::new(tokio::sync::Semaphore::new(1)),
        maintenance_slots: Arc::new(tokio::sync::Semaphore::new(1)),
        timeouts: Default::default(),
        grace: Duration::from_millis(300),
        reaper: core_runner::supervisor::Reaper::new().unwrap(),
        prewarm: None,
    };
    Driver {
        memory: None,
        engine: Arc::new(Engine::new(supervisor, Arc::new(ports))),
        store,
        ctx,
        fence,
        stop: CancellationToken::new(),
        vault: None,
        sync: None,
        job_concurrency: None,
    }
}

const PERMIT: &str =
    "INSERT INTO app.model_invocations(wid,id,run_id,request_key,purpose,status,created_at)
    VALUES(app.current_wid(),'p','run','request','answer','in_flight',100)";

#[tokio::test]
async fn lost_usage_or_restart_never_reissues_a_permit() {
    for restart in [false, true] {
        isolated(move |db| async move {
            let d = claimed(&db).await;
            db.seed(&d.store, &d.ctx, &d.fence, PERMIT).await;
            if restart {
                let mut tx = d.store.write(&d.ctx, &d.fence).await.unwrap();
                tx.recover_runs(&*d.engine.ports).await.unwrap();
                tx.commit().await.unwrap();
                let mut tx = d.store.write(&d.ctx, &d.fence).await.unwrap();
                assert_eq!(
                    tx.reap_expired_runs(&*d.engine.ports)
                        .await
                        .unwrap()
                        .completed,
                    1
                );
                tx.commit().await.unwrap();
            } else {
                let worker = d.scope().await.register(run()).unwrap();
                d.finish_worker(worker, Err(CoreError::UnknownEffect))
                    .await
                    .unwrap();
            }
            let ok: bool = sqlx::query_scalar(
                "SELECT (SELECT status='failed' AND result_summary LIKE '%核对%' FROM app.tasks)
                AND (SELECT status='unknown' AND NOT usage_known=1 FROM app.model_invocations)
                AND (SELECT retries=0 FROM app.chat_dispatch)
                AND NOT EXISTS(SELECT FROM app.run_lease)",
            )
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(ok);
        })
        .await;
    }
}

#[tokio::test]
async fn busy_commit_defers_only_local_close_and_survives_takeover() {
    isolated(|db| async move {
        let mut d = claimed(&db).await;
        sqlx::raw_sql("CREATE FUNCTION app.exit_busy() RETURNS trigger LANGUAGE plpgsql AS $$
          BEGIN RAISE SQLSTATE '55P03'; END $$;
          CREATE CONSTRAINT TRIGGER exit_busy AFTER UPDATE ON app.tasks DEFERRABLE INITIALLY DEFERRED
          FOR EACH ROW WHEN (NEW.status='failed') EXECUTE FUNCTION app.exit_busy()").execute(&db.admin).await.unwrap();
        let worker = d.scope().await.register(run()).unwrap();
        d.finish_worker(worker, Err(CoreError::Busy)).await.unwrap();
        let fenced:bool=sqlx::query_scalar("SELECT completion_code IS NOT NULL AND deadline_ms <= $1
            AND NOT EXISTS(SELECT FROM app.audit_records WHERE action='run.end') FROM app.run_lease")
            .bind(now()).fetch_one(&db.admin).await.unwrap();
        assert!(fenced);
        sqlx::raw_sql("DROP TRIGGER exit_busy ON app.tasks").execute(&db.admin).await.unwrap();
        db.phase("RUST_ACTIVE").await;
        d.store = db.fresh_store().await;
        let old = d.fence.epoch();
        d.fence = d.ctx.claim(&d.store,&call()).await.unwrap();
        assert!(d.fence.epoch()>old);
        let mut tx = d.store.write(&d.ctx,&d.fence).await.unwrap();
        tx.recover_runs(&*d.engine.ports).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = d.store.write(&d.ctx,&d.fence).await.unwrap();
        assert_eq!(tx.reap_expired_runs(&*d.engine.ports).await.unwrap().completed,1);
        tx.commit().await.unwrap();
        // Simulate losing the final response as well.
        let worker = d.scope().await.register(run()).unwrap();
        d.finish_worker(worker,Err(CoreError::Internal)).await.unwrap();
        let ok:bool=sqlx::query_scalar("SELECT (SELECT status='failed' AND result_summary LIKE '%存储%' FROM app.tasks)
            AND (SELECT count(*)=1 FROM app.audit_records WHERE action='run.end')
            AND NOT EXISTS(SELECT FROM app.run_lease) AND NOT EXISTS(SELECT FROM app.model_invocations)")
            .fetch_one(&db.admin).await.unwrap();
        assert!(ok);
    }).await;
}

#[tokio::test]
async fn dropped_claim_only_closes_the_lease_that_committed() {
    isolated(|db| async move {
        let d = claimed(&db).await;
        let scope = d.scope().await;
        // Losing the response to a rolled-back claim must leave another
        // run on this conversation untouched.
        drop(
            scope
                .claiming(Run {
                    id: "rolled-back".into(),
                    ..run()
                })
                .unwrap(),
        );
        d.persist_exits(&scope).await.unwrap();
        let untouched: bool = sqlx::query_scalar(
            "SELECT completion_code IS NULL AND deadline_ms > $1 FROM app.run_lease",
        )
        .bind(now())
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(untouched);

        // COMMIT did persist, but the claiming task died before work began.
        let guard = scope.claiming(run()).unwrap();
        assert!(scope.claiming(run()).is_err());
        drop(guard);
        d.persist_exits(&scope).await.unwrap();
        let closed: bool = sqlx::query_scalar(
            "SELECT completion_code IS NOT NULL AND deadline_ms <= $1
             AND NOT EXISTS(SELECT FROM app.model_invocations) FROM app.run_lease",
        )
        .bind(now())
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(closed);
        assert!(scope.entries().owned.is_empty());
    })
    .await;
}

#[tokio::test]
async fn stopped_or_replaced_run_is_not_closed_by_late_drop() {
    for change in [
        "UPDATE app.tasks SET status='cancelling',run_generation=4",
        "UPDATE app.run_lease SET generation=4,run_id='replacement'; UPDATE app.tasks SET run_generation=4",
        "INSERT INTO app.memory_pending_targets(wid,kind,target_id,rule_id) VALUES(app.current_wid(),'tasks','t','pending')",
    ] {
        isolated(move |db| async move {
            let d = claimed(&db).await;
            d.persist_exits(&d.scope().await).await.unwrap(); // no worker registered yet
            let worker = d.scope().await.register(run()).unwrap();
            db.seed(&d.store,&d.ctx,&d.fence,change).await;
            drop(worker);
            d.persist_exits(&d.scope().await).await.unwrap();
            let intact:bool=sqlx::query_scalar("SELECT completion_code IS NULL AND deadline_ms>$1
                AND NOT EXISTS(SELECT FROM app.audit_records WHERE action='run.end') FROM app.run_lease")
                .bind(now()).fetch_one(&db.admin).await.unwrap();
            assert!(intact);
        }).await;
    }
}

#[tokio::test]
async fn dropped_runner_blocks_only_unconsumed_deliveries() {
    isolated(|db| async move {
        let d = claimed(&db).await;
        db.seed(&d.store,&d.ctx,&d.fence,"
            INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,
                assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,
                canonical_envelope,argument_hash,status,result_json,result_hash,created_at)
              SELECT app.current_wid(),id,'t','run','personal','local-owner','c','b','r',id,id,'device.info','1','device','d',
                '{}','{}',repeat('a',64),'succeeded','{}',repeat('b',64),100 FROM unnest(ARRAY['later','done']) id;
            INSERT INTO app.runtime_deliveries(wid,runtime_session_id,tool_call_id,workspace_id,owner_user_id,conversation_id,result_hash,status,created_at,applied_at,runtime_entry_id)
              SELECT wid,'r',id,'personal','local-owner','c',result_hash,CASE WHEN id='done' THEN 'applied' ELSE 'pending' END,100,
                CASE WHEN id='done' THEN 101 END,CASE WHEN id='done' THEN 'event' END FROM app.tool_calls").await;
        drop(d.scope().await.register(run()).unwrap());
        d.persist_exits(&d.scope().await).await.unwrap();
        let mut tx=d.store.write(&d.ctx,&d.fence).await.unwrap();
        assert_eq!(tx.reap_expired_runs(&*d.engine.ports).await.unwrap().completed,1);
        tx.commit().await.unwrap();
        let ok:bool=sqlx::query_scalar("SELECT (SELECT status='failed' AND result_summary LIKE '%执行器%' FROM app.tasks)
            AND (SELECT status='blocked' FROM app.runtime_deliveries WHERE tool_call_id='later')
            AND (SELECT status='applied' FROM app.runtime_deliveries WHERE tool_call_id='done')
            AND NOT EXISTS(SELECT FROM app.run_lease)").fetch_one(&db.admin).await.unwrap();
        assert!(ok);
    }).await;
}

#[tokio::test]
async fn stale_runner_event_with_live_generation_fences_an_executing_tool() {
    isolated(|db| async move {
        let d = claimed(&db).await;
        db.seed(&d.store,&d.ctx,&d.fence,"
            INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,
                assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,
                canonical_envelope,argument_hash,status,created_at,delivery_run)
              VALUES(app.current_wid(),'call','t','run','personal','local-owner','c','b','r','entry','provider-call',
                'device.exec','1','device','d','{}','{}',repeat('a',64),'executing',100,'run')").await;
        let worker = d.scope().await.register(run()).unwrap();
        d.finish_worker(worker,Err(CoreError::StaleFence)).await.unwrap();
        let ok: bool = sqlx::query_scalar("SELECT (SELECT status='needs_reconciliation' AND result_summary LIKE '%核对%' FROM app.tasks)
            AND (SELECT status='unknown' AND result_json IS NULL FROM app.tool_calls)
            AND (SELECT retries=0 FROM app.chat_dispatch) AND NOT EXISTS(SELECT FROM app.run_lease)
            AND NOT EXISTS(SELECT FROM app.outbox WHERE kind='runtime.tool')")
            .fetch_one(&db.admin).await.unwrap();
        assert!(ok);
    }).await;
}

#[tokio::test]
async fn shutdown_class_survives_direct_and_deferred_close() {
    for deferred in [false, true] {
        isolated(move |db| async move {
            let d = claimed(&db).await;
            if deferred {
                let mut tx = d.store.write(&d.ctx, &d.fence).await.unwrap();
                tx.defer_run_exit(&run(), &Err(CoreError::ServiceStopping)).await.unwrap();
                tx.commit().await.unwrap();
                let mut tx = d.store.write(&d.ctx, &d.fence).await.unwrap();
                assert_eq!(tx.reap_expired_runs(&*d.engine.ports).await.unwrap().completed,1);
                tx.commit().await.unwrap();
            } else {
                let worker = d.scope().await.register(run()).unwrap();
                d.finish_worker(worker,Err(CoreError::ServiceStopping)).await.unwrap();
            }
            let stopped:bool=sqlx::query_scalar("SELECT
                (SELECT status='failed' AND result_summary LIKE '%服务停止%' FROM app.tasks WHERE id='t')
                AND NOT EXISTS(SELECT FROM app.run_lease)
                AND NOT EXISTS(SELECT FROM app.chat_dispatch WHERE retries>0)")
                .fetch_one(&db.admin).await.unwrap();
            assert!(stopped);
        }).await;
    }
}
