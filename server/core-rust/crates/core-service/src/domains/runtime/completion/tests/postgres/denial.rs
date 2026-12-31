use super::*;

// An external bot cannot use a local model. The real planner will deny this
// claim while the fixture's original conversation still owns its live lease.
const QUEUED: &str = "
    INSERT INTO app.bots(wid,id,owner_user_id,status)
        VALUES(app.current_wid(),'reporter','local-owner','active');
    INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at)
        VALUES(app.current_wid(),'reporter','muse',repeat('a',64),100,100);
    INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
        VALUES(app.current_wid(),'topic','reporter','local-owner','open','personal');
    INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
        VALUES(app.current_wid(),'session','personal','local-owner','topic','reporter','session','1','1','active',100);
    INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id)
        VALUES(app.current_wid(),'denied','reporter','local-owner','topic','queued',100,101,'personal');
    INSERT INTO app.chat_dispatch(wid,task_id,selection,due_ms)
        VALUES(app.current_wid(),'denied','{}',0)";

const JOB: &str = "
    INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key)
        VALUES(app.current_wid(),'denied','reporter','job','job-task');
    INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,title,brief_json,source_key,created_at)
        VALUES(app.current_wid(),'job','reporter','topic','fixture','{}','job',100)";

const ROUTINE: &str = "
    INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key)
        VALUES(app.current_wid(),'denied','reporter','routine','routine-task');
    INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind)
        VALUES(app.current_wid(),'routine','reporter','fixture','test','interval',300000,'UTC',1,300001,1,1,'monitor');
    INSERT INTO app.routine_occurrences(wid,id,routine_id,routine_version,scheduled_at,status,task_id,created_at,name,prompt,task_kind,trigger_source,attempt,max_attempts)
        VALUES(app.current_wid(),'slot','routine',1,100,'running','denied',100,'fixture','test','monitor','schedule',1,1)";

#[tokio::test]
async fn pending_erasure_in_job_and_routine_reports_is_local_to_the_denied_claim() {
    for source in [JOB, ROUTINE] {
        isolated(move |db| async move {
            let d = claimed(&db).await;
            db.seed(&d.store, &d.ctx, &d.fence, QUEUED).await;
            db.seed(&d.store, &d.ctx, &d.fence, source).await;
            // Install only a pending target, inside each real ended callback
            // after its forgotten-task check and before publishing the report.
            sqlx::raw_sql("CREATE FUNCTION app.withdraw_report() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN
                  INSERT INTO app.memory_pending_targets(wid,kind,target_id,rule_id)
                    VALUES(NEW.wid,'tasks',NEW.task_id,'pending');
                  RETURN NEW;
                END $$;
                CREATE TRIGGER withdraw_job AFTER INSERT ON app.agent_job_reports
                    FOR EACH ROW EXECUTE FUNCTION app.withdraw_report();
                CREATE TRIGGER withdraw_routine AFTER UPDATE OF status ON app.routine_occurrences
                    FOR EACH ROW WHEN (NEW.status='failed') EXECUTE FUNCTION app.withdraw_report()")
                .execute(&db.admin).await.unwrap();
            let mut tx = d.store.write(&d.ctx, &d.fence).await.unwrap();
            assert!(matches!(tx.claim_run(false, &*d.engine.ports).await, Err(CoreError::Conflict)));
            assert!(matches!(tx.commit().await, Err(CoreError::Conflict)));
            let rolled_back: bool = sqlx::query_scalar(
                "SELECT (SELECT status='queued' AND ended_at IS NULL FROM app.tasks WHERE id='denied')
                    AND NOT EXISTS(SELECT FROM app.message)
                    AND NOT EXISTS(SELECT FROM app.audit_records WHERE action='run.denied')
                    AND NOT EXISTS(SELECT FROM app.agent_job_reports)
                    AND NOT EXISTS(SELECT FROM app.routine_occurrences WHERE status<>'running')"
            ).fetch_one(&db.admin).await.unwrap();
            assert!(rolled_back);
            let mut sibling = d.store.write(&d.ctx, &d.fence).await.unwrap();
            assert_eq!(sibling.assert_run(&run()).await.unwrap(), 0);
            sibling.commit().await.unwrap();

            // Re-enter the same callback, this time with an authoritative
            // database rejection at the report's task version update.
            sqlx::raw_sql("CREATE FUNCTION app.reject_report() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN RAISE SQLSTATE 'P7001'; END $$;
                CREATE TRIGGER reject_report BEFORE UPDATE OF version ON app.tasks
                    FOR EACH ROW WHEN (OLD.id='denied' AND OLD.status='failed')
                    EXECUTE FUNCTION app.reject_report()")
                .execute(&db.admin).await.unwrap();
            let mut tx = d.store.write(&d.ctx, &d.fence).await.unwrap();
            assert!(matches!(tx.claim_run(false, &*d.engine.ports).await, Err(CoreError::StaleFence)));
        }).await;
    }
}
