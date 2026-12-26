use super::*;

#[tokio::test]
async fn forgetting_receipts_is_one_way_idempotent_and_includes_indirect_routine_saves() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &fence, SEED).await;
        db.seed(&store,&ctx,&fence,r#"INSERT INTO app.inbox(wid,bot_id,owner_id)
            VALUES(app.current_wid(),'b','local-owner') ON CONFLICT(wid,bot_id) DO NOTHING;
            INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind)
            VALUES(app.current_wid(),'tool:origin','b','r','private','interval',600000,'UTC',0,NULL,1,1,'monitor');
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'conv','b','local-owner','open');
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
                SELECT app.current_wid(),t,'b','local-owner','conv','succeeded',1,10,2 FROM (VALUES('forgot'),('other')) AS seed(t);
            INSERT INTO app.routine_origins VALUES(app.current_wid(),'tool:origin','forgot');
            INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,
                worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at)
                SELECT app.current_wid(),'r:'||id,id,'personal','local-owner','conv','b','session',1,'host','model',1,'m','ended',1,2 FROM app.tasks;
            INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,
                provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
                SELECT app.current_wid(),id,t,'r:'||t,'personal','local-owner','conv','b','session','entry',id,'routine.save','1',
                    'memory',target,'{}','{}',repeat('a',64),'ready',1 FROM (VALUES
                    ('direct','forgot','x'),('origin','other','x'),('edit','other','tool:origin'),('keep','other','x'))q(id,t,target);
            INSERT INTO app.routine_tool_receipts SELECT wid,id,argument_hash,'{"private":true}',1 FROM app.tool_calls;
            INSERT INTO app.job_tool_receipts SELECT wid,id,argument_hash,'{"private":true}' FROM app.tool_calls;"#).await;
        let ids = vec!["forgot".to_owned()];
        for _ in 0..2 {
            let mut tx = store.write(&ctx, &fence).await.expect("write");
            tx.redact_job_receipts(&ids).await.expect("job");
            tx.redact_routine_receipts(&ids).await.expect("routine");
            tx.commit().await.expect("commit");
        }
        let mut tx = store.read(&ctx).await.expect("read");
        for (table, expected) in [
            ("routine", vec!["direct", "edit", "origin"]),
            ("job", vec!["direct"]),
        ] {
            let modified:Vec<String>=sqlx::query_scalar(&format!("SELECT call_id FROM app.{table}_tool_receipts WHERE wid=$1 AND result_json::jsonb=jsonb_build_object('forgotten',true) AND argument_hash=repeat('a',64) ORDER BY call_id"))
                .bind(db.wid).fetch_all(tx.connection()).await.expect("rows");
            assert_eq!(modified, expected);
            for change in ["SET argument_hash='bad'", "SET result_json='{}'"] {
                let mut writer = store.write(&ctx, &fence).await.expect("write");
                assert!(sqlx::query(&format!("UPDATE app.{table}_tool_receipts {change} WHERE wid=$1 AND call_id='direct'"))
                    .bind(db.wid).execute(writer.connection()).await.is_err());
            }
        }
    }
    isolated(scenario).await;
}
