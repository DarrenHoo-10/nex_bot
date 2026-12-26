use super::*;
use crate::mapping::devices;
use core_store::postgres::fixture::Database;

// Reproduce the six-column device_calls reference with real domain data.
// The synthetic parent projection in this test is already loaded in the
// same workspace. A mismatched target must fail even when the call id exists.
async fn parents(db: &Database, device: &str, snapshot: &CopyDb, plan: &Plan<'_>) {
    let mut tx = db.import.begin().await.expect("prepare");
    sqlx::query("SELECT set_config('app.wid',$1,true)")
        .bind(db.wid.to_string())
        .execute(&mut *tx)
        .await
        .expect("scope");
    let files = [Snapshot {
        path: &snapshot.0,
        tables: devices::TABLES,
    }];
    let hash = Import::inspect(plan, &files)
        .expect("inspect fixture")
        .snapshot;
    sqlx::query("SELECT control.bind_batch(control.start_batch($1,$2))")
        .bind(hash)
        .bind(format!("{}:{}", plan.version, plan.chunk_size))
        .execute(&mut *tx)
        .await
        .expect("bind");
    tx.execute("INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'u','active');
        INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'bot','u','active');
        INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
            VALUES(app.current_wid(),'conv','bot','u','open');
        INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
            VALUES(app.current_wid(),'t','bot','u','conv','succeeded',1,3,2);
        INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,
            runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,
            model_id,status,started_at,ended_at)
            VALUES(app.current_wid(),'run','t','w','u','conv','bot','rs',1,'worker','conn',1,'model','ended',1,2)")
        .await.expect("parents");
    sqlx::query("INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,
        bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,
        target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
        VALUES(app.current_wid(),'op','t','run','w','u','conv','bot','rs','entry','provider','test','1',
        'device',$1,'{}','{}',repeat('a',64),'unknown',1)").bind(device)
        .execute(&mut *tx).await.expect("parent tool");
    tx.commit().await.expect("parent fixture");
}

#[tokio::test]
async fn composite_device_reference_checks_the_actual_target() {
    async fn scenario(db: Database, device: &str) {
        let snapshot = CopyDb::new(include_str!("../../../../../fixtures/D04/legacy.sql"));
        db.phase("IMPORTING").await;
        let plan = plan(db.wid);
        parents(&db, device, &snapshot, &plan).await;
        let result = run(&db, &snapshot, devices::TABLES, &plan).await;
        if device == "dev" {
            let report = result.expect("all parents present");
            let audit = &report.domains["D04"];
            assert_eq!(
                (
                    audit.source_rows,
                    audit.written_rows,
                    audit.inserted_this_run
                ),
                (7, 7, 7)
            );
            assert_eq!(
                run(&db, &snapshot, devices::TABLES, &plan)
                    .await
                    .expect("resume")
                    .inserted,
                0
            );
        } else {
            assert!(matches!(result, Err(Error::Integrity)));
        }
    }
    isolated(|db| scenario(db, "dev")).await;
    isolated(|db| scenario(db, "other")).await;
}
