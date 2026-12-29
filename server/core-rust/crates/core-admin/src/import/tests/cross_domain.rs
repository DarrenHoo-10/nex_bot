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
    core_store::postgres::migrate(&db.import, core_store::postgres::Migration::VerifyImport)
        .await
        .expect("verify schema before importing fixture parents");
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
    let hash = Import::inspect(plan, &files, None)
        .expect("fixture schema")
        .snapshot;
    let mut conn = db.import.acquire().await.expect("import login");
    let mut tx = target::scoped(&mut conn, db.wid).await.expect("guard");
    target::Destination::start(
        &mut tx,
        db.wid,
        &hash,
        &format!("{}:{}", plan.version, plan.chunk_size),
    )
    .await
    .expect("test batch");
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
    sqlx::query("INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),$1,'personal',$2,'active')")
        .bind(bot).bind(owner).execute(&mut *tx).await.expect("bot");
    if has("personal_feishu_apps") {
        tx.execute(
            "INSERT INTO app.personal_connectors(wid,id,name,url,transport,kind,created_at)
            VALUES(app.current_wid(),'private','test','','http','feishu',1)",
        )
        .await
        .expect("private connector");
        tx.commit().await.expect("Feishu parents");
        return;
    }
    if has("native_groups") {
        tx.execute("INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'c','personal','local-owner','active')").await.expect("second member");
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
    // Receipts written by other calls also need the call they belong to.
    let receipts: &[(&str, &str, &str)] = if has("agent_jobs") {
        &[
            ("list", "t", "job.list"),
            ("old-list", "t", "job.list"),
            ("removed", "t", "job.list"),
            ("split", "t", "job.split"),
        ]
    } else if has("agent_routines") {
        tx.execute("INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
            VALUES(app.current_wid(),'other','b','local-owner','conv','succeeded',1,10,2);
            INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,
            worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,ended_at)
            VALUES(app.current_wid(),'r:other','other','personal','local-owner','conv','b','session',1,'host','model',1,'m','ended',1,2)")
            .await.expect("another task");
        &[("other-list", "other", "routine.list")]
    } else {
        &[]
    };
    for (id, task, tool) in receipts {
        sqlx::query("INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,
            runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,
            arguments_json,canonical_envelope,argument_hash,status,created_at)
            SELECT app.current_wid(),$1,$2,id,'personal','local-owner','conv','b','session','entry',$1,$3,'1','memory','',
            '{}','{}',repeat('a',64),'ready',1 FROM app.task_runs WHERE wid=app.current_wid() AND task_id=$2")
            .bind(id).bind(task).bind(tool).execute(&mut *tx).await.expect("receipt call");
    }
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

// Match equality probes, accepting an earlier unique key (device_calls)
// and a simple IS NOT NULL predicate implied by the equality (attachments).
const UNCOVERED: &str = "
SELECT c.conname::text
FROM pg_constraint c
WHERE c.contype='f' AND c.connamespace='app'::regnamespace
  AND starts_with(c.conname,'cross_')
  AND NOT EXISTS(
    SELECT FROM pg_index i
    JOIN pg_class idx ON idx.oid=i.indexrelid
    JOIN pg_am am ON am.oid=idx.relam
    WHERE i.indrelid=c.conrelid AND i.indisvalid AND i.indisready AND am.amname='btree'
      AND (i.indpred IS NULL OR EXISTS (
        SELECT FROM pg_attribute a WHERE a.attrelid=c.conrelid AND a.attnum=ANY(c.conkey)
          AND pg_get_expr(i.indpred,i.indrelid)=format('(%I IS NOT NULL)',a.attname)))
      AND (i.indnkeyatts>=cardinality(c.conkey) OR i.indisunique)
      AND (i.indkey::smallint[])[0:least(i.indnkeyatts,cardinality(c.conkey))-1] <@ c.conkey
  ) ORDER BY 1";

#[tokio::test]
async fn cross_domain_foreign_keys_have_child_indexes() {
    async fn scenario(db: Database) {
        let mut tx = db.admin.begin().await.unwrap();
        let missing = sqlx::query_scalar::<_, String>(UNCOVERED)
            .fetch_all(&mut *tx)
            .await
            .unwrap();
        assert!(missing.is_empty(), "{missing:?}");
        let probes:Vec<(String,String)>=sqlx::query_as("
            SELECT c.conname::text,format('EXPLAIN (COSTS OFF) SELECT 1 FROM ONLY %s AS x WHERE %s FOR KEY SHARE OF x',
                c.conrelid::regclass,string_agg(format('%I = %L',a.attname,
                CASE WHEN a.atttypid='uuid'::regtype THEN '00000000-0000-0000-0000-000000000001' ELSE '1' END),' AND ' ORDER BY k.pos))
            FROM pg_constraint c CROSS JOIN LATERAL unnest(c.conkey) WITH ORDINALITY k(att,pos)
            JOIN pg_attribute a ON a.attrelid=c.conrelid AND a.attnum=k.att
            WHERE c.connamespace='app'::regnamespace AND c.contype='f' AND starts_with(c.conname,'cross_')
            GROUP BY c.oid,c.conname,c.conrelid ORDER BY 1").fetch_all(&mut *tx).await.unwrap();
        assert!(probes.len() >= 36);
        for (name, query) in probes {
            let lines = sqlx::query_scalar::<_, String>(&query)
                .fetch_all(&mut *tx)
                .await
                .unwrap();
            eprintln!("FK probe {name} | {}", lines.join(" "));
        }
        tx.execute("DROP INDEX app.fk_approvals_call")
            .await
            .unwrap();
        let missing = sqlx::query_scalar::<_, String>(UNCOVERED)
            .fetch_all(&mut *tx)
            .await
            .unwrap();
        assert_eq!(missing, ["cross_approvals_tool_call_id"]);
        tx.rollback().await.unwrap();
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn assistant_cleanup_can_remove_but_not_rewrite_archives() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let ctx = core_store::test_support::workspace(db.wid, 1).0;
        let fence = ctx
            .claim(&store, &core_store::postgres::fixture::call())
            .await
            .unwrap();
        db.seed(&store,&ctx,&fence,"
            INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'u','active');
            INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','u','active');
            INSERT INTO app.job_archive_batches(wid,id,bot_id,request_key,argument_hash,source,action,result_json,created_at)
                SELECT app.current_wid(),k,'b',k,'hash','job','archive','{}',1 FROM (VALUES ('direct'),('cascade')) AS t(k);
            DO $test$ BEGIN
              UPDATE app.job_archive_batches SET action='rewrite';
              RAISE EXCEPTION 'batch update was allowed';
            EXCEPTION WHEN insufficient_privilege THEN
              IF SQLERRM<>'immutable' THEN RAISE; END IF;
            END $test$;
            DELETE FROM app.job_archive_batches WHERE id='direct';").await;
        let ids = sqlx::query_scalar::<_, String>("SELECT id FROM app.job_archive_batches")
            .fetch_all(&db.admin)
            .await
            .unwrap();
        assert_eq!(ids, ["cascade"]);
        db.seed(&store, &ctx, &fence, "DELETE FROM app.bots WHERE id='b'")
            .await;
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM app.job_archive_batches")
                .fetch_one(&db.admin)
                .await
                .unwrap(),
            0
        );
    }
    isolated(scenario).await;
}
