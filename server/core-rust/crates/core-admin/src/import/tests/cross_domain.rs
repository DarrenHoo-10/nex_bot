use super::*;
use crate::mapping::devices;
use core_store::postgres::fixture::Database;

// Explicit fixture for tests which import a single domain without the other
// snapshots. Use a normal guarded import transaction in the very same batch.
// Never relax the FK checks or provision parent rows in production code.
pub(crate) async fn seed_import_parents(
    db: &Database,
    plan: &Plan<'_>,
    path: &Path,
    tables: &[Mapping],
) {
    let files = [Snapshot { path, tables }];
    let has = |name: &str| tables.iter().any(|m| m.source == name);
    if has("users") {
        // D10 owns the test user projection. Resume after that page so it
        // remains in the original checksums, row counts and coverage.
        let paused = plan
            .run(&db.import, &files, |r| {
                !r.mappings
                    .iter()
                    .any(|m| m.source == "users" && m.scanned > 0)
            })
            .await;
        assert!(matches!(paused, Err(Error::Interrupted)));
    }
    let hash = Import::inspect(plan, &files)
        .expect("fixture schema")
        .snapshot;
    let mut conn = db.import.acquire().await.expect("import login");
    let dst = target::Destination::begin(
        &mut conn,
        db.wid,
        &hash,
        &format!("{}:{}", plan.version, plan.chunk_size),
    )
    .await
    .expect("test batch");
    let mut tx = dst.transaction(&mut conn).await.expect("guard");
    let (bot, owner, workspace, call) = if has("devices") {
        ("bot", "u", "w", "op")
    } else {
        let call = if has("approvals") {
            "tool"
        } else if has("todos") {
            "t"
        } else {
            "call"
        };
        ("b", "local-owner", "personal", call)
    };
    if !has("users") {
        sqlx::query("INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),$1,'active')")
            .bind(owner)
            .execute(&mut *tx)
            .await
            .expect("owner");
    }
    sqlx::query("INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),$1,$2,'active')")
        .bind(bot).bind(owner).execute(&mut *tx).await.expect("bot");
    if has("native_groups") {
        tx.execute("INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'c','local-owner','active')").await.expect("second member");
    }
    if has("native_groups") || has("chat_attachments") {
        tx.commit().await.expect("bot parents");
        return;
    }
    sqlx::query(
        "INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
        VALUES(app.current_wid(),'conv',$1,$2,'open')",
    )
    .bind(bot)
    .bind(owner)
    .execute(&mut *tx)
    .await
    .expect("conversation");
    sqlx::query("INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
        VALUES(app.current_wid(),'t',$1,$2,'conv','succeeded',1,3,2)")
        .bind(bot).bind(owner).execute(&mut *tx).await.expect("task");
    sqlx::query("INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,
        runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,
        model_id,status,started_at,ended_at)
        VALUES(app.current_wid(),'run','t',$1,$2,'conv',$3,'rs',1,'worker','conn',1,'model','ended',1,2)")
        .bind(workspace).bind(owner).bind(bot).execute(&mut *tx).await.expect("run");
    sqlx::query("INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,
        bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,
        target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
        VALUES(app.current_wid(),$1,'t','run',$2,$3,'conv',$4,'rs','entry','provider','test','1',
        'device','dev','{}','{}',repeat('a',64),'unknown',1)")
        .bind(call).bind(workspace).bind(owner).bind(bot)
        .execute(&mut *tx).await.expect("tool");
    if has("agent_jobs") || has("agent_routines") {
        tx.execute("INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'b','local-owner')")
            .await.expect("inbox");
    }
    if has("agent_jobs") {
        tx.execute("INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
            VALUES(app.current_wid(),'c','b','local-owner','open');
            INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms)
            VALUES(app.current_wid(),'m','b','local-owner',1,'user','message','source','fixture',1)")
            .await.expect("job parents");
    }
    tx.commit().await.expect("parent fixture");
}

#[tokio::test]
async fn composite_device_reference_checks_the_actual_target() {
    async fn scenario(db: Database, device: &str) {
        let snapshot = CopyDb::new(
            &include_str!("../../../../../fixtures/D04/legacy.sql")
                .replace("'dev'", &format!("'{device}'")),
        );
        db.phase("IMPORTING").await;
        let plan = plan(db.wid);
        seed_import_parents(&db, &plan, &snapshot.0, devices::TABLES).await;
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
