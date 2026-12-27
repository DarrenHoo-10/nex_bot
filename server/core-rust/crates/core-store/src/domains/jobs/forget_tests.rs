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
                SELECT app.current_wid(),id,t,'r:'||t,'personal','local-owner','conv','b','session','entry',id,CASE WHEN id IN ('toggle','run','list') THEN 'routine.'||id ELSE 'routine.save' END,'1',
                    'memory',target,'{}','{}',repeat('a',64),'ready',1 FROM (VALUES
                    ('direct','forgot','x'),('origin','other','x'),('edit','other','tool:origin'),('keep','other','x'),('toggle','other','tool:origin'),('run','other','tool:origin'),('list','other','x'))q(id,t,target);
            INSERT INTO app.routine_tool_receipts SELECT wid,id,argument_hash,'{"private":true}',1 FROM app.tool_calls WHERE id<>'list';
            INSERT INTO app.job_tool_receipts SELECT wid,id,argument_hash,'{"private":true}' FROM app.tool_calls;"#).await;
        let mut tx = store.read(&ctx).await.expect("list");
        let list = tx
            .routine_list_tool(
                &json!({"id":"list","tool_name":"routine.list","argument_hash":"a".repeat(64)}),
            )
            .await
            .expect("list");
        assert_eq!(list["routines"][0]["prompt"], "private");
        let no_receipt:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM app.routine_tool_receipts WHERE wid=$1 AND call_id='list')").bind(db.wid).fetch_one(tx.connection()).await.expect("no snapshot");
        assert!(no_receipt);
        drop(tx);
        let ids = vec!["forgot".to_owned()];
        for start in (1..=10000).step_by(250) {
            db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,
                provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
                SELECT app.current_wid(),'c'||n,'other','r:other','personal','local-owner','conv','b','session','entry','c'||n,
                    CASE n%3 WHEN 0 THEN 'routine.save' WHEN 1 THEN 'routine.toggle' ELSE 'routine.run' END,
                    '1','memory','unrelated'||n,'{{}}','{{}}',repeat('a',64),'ready',n
                    FROM generate_series({start},{end})n",end=start+249)).await;
            if start % 1000 == 1 {
                store.renew(&ctx, &fence).await.expect("renew");
            }
        }
        sqlx::query("ANALYZE app.tool_calls")
            .execute(&db.admin)
            .await
            .expect("stats");
        let mut tx = store.write(&ctx, &fence).await.expect("plan");
        tx.lock_workflow().await.expect("lock");
        let plan: Value = sqlx::query_scalar(&format!(
            "EXPLAIN (ANALYZE,BUFFERS,FORMAT JSON) {}",
            crate::postgres::PgWrite::REDACT_ROUTINES
        ))
        .bind(db.wid)
        .bind(&ids)
        .fetch_one(tx.connection())
        .await
        .expect("plan");
        let mut todo = vec![&plan[0]["Plan"]];
        let mut paths = Vec::new();
        while let Some(node) = todo.pop() {
            todo.extend(node["Plans"].as_array().into_iter().flatten());
            if node["Relation Name"] == "tool_calls" {
                eprintln!(
                    "G5_FORGET {} {} rows={} filters={} index={}",
                    node["Node Type"],
                    node["Index Name"],
                    node["Actual Rows"],
                    node["Filter"],
                    node["Index Cond"]
                );
                paths.push(&node["Node Type"]);
            }
        }
        assert_eq!(paths.len(), 3);
        assert!(paths.iter().all(|kind| **kind != "Seq Scan"));
        drop(tx);
        for _ in 0..2 {
            let mut tx = store.write(&ctx, &fence).await.expect("write");
            tx.redact_job_receipts(&ids).await.expect("job");
            tx.redact_routine_receipts(&ids).await.expect("routine");
            tx.commit().await.expect("commit");
        }
        let mut tx = store.read(&ctx).await.expect("read");
        for (table, expected) in [
            ("routine", vec!["direct", "edit", "origin", "run", "toggle"]),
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
