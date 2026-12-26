//! A frozen SQLite shape, independent of the destination column mappings.
use super::TABLES;
use crate::import::{Plan, Secrets, Snapshot};
use core_domain::legacy_crypto::WorkspaceCipher;
use core_store::postgres::fixture::{Database, isolated};
use rusqlite::Connection;

const SCHEMA: &str = r#"
CREATE TABLE cli_team_runs(id TEXT PRIMARY KEY, lead_key, device_id, title, cwd, limits_json,
 status, limit_hit, summary, created_at, updated_at, finished_at);
CREATE TABLE cli_team_workers(id TEXT PRIMARY KEY, run_id, name, engine, device_id, session_key,
 workbench_id, cwd, base_ref, role, title, permissions, model, effort, status, created_at, updated_at,
 git_changes_json, review_replaced_by, progress_note, progress_at);
CREATE TABLE cli_team_tasks(id TEXT PRIMARY KEY, run_id, worker_id, role, title, spec, launch_json,
 after_json, status, rounds, result, created_at, updated_at);
CREATE TABLE cli_team_dispatches(id TEXT PRIMARY KEY, task_id, worker_id, start_op_id, retry_of,
 failures, status, nudged_turn, last_action_turn, created_at, updated_at, settled_at, followup_spec, review_result);
CREATE TABLE cli_team_mail(id TEXT PRIMARY KEY, run_id, seq, sender, recipient, type, subject, body,
 payload_json, status, hold_reason, outbox_id, reply_to, created_at, delivered_at, read_at, delivery_request_id);
CREATE TABLE cli_team_settings(id INTEGER PRIMARY KEY, settings_json, updated_at);
CREATE TABLE cli_dispatch_defaults(id INTEGER PRIMARY KEY, settings_json, updated_at);
CREATE TABLE cli_team_call_receipts(caller_key, command, request_id, status, result_json,
 created_at, updated_at, PRIMARY KEY(caller_key,command,request_id));
CREATE TABLE cli_team_reviews(run_id, implementer TEXT PRIMARY KEY, reviewer, phase, round, max_rounds,
 extensions, action, implementer_inputs, decision_id, pending_phase, decision_kind, decision_reason,
 decision_version_json, version_json, stalled_at, updated_at);
CREATE TABLE bot_cli_sessions(session_key TEXT PRIMARY KEY,workspace_id,owner_user_id,bot_id,origin,created_at);
CREATE TABLE bot_cli_dispatches(id TEXT PRIMARY KEY,bot_id,session_key,conversation_id,session_id,title,
 done_when_json,status,rework_count,after_turn,base_turn,base_ended_at,prompt_hash,sent_at,
 result_turn,result_reason,result_error,result_text,question,delivered_at,delivery_task_id,delivery_attempts,
 created_at,updated_at,checks_json,team_runs_json,git_base,git_changes_json,group_id,group_root_id,group_message_id,
 shots_dir,shots_off,shots_tasks_json,shots_json,question_id,options_json,answered_id,answer_text,answer_at,
 answer_ref,relay_json,result_at);
INSERT INTO cli_team_runs(rowid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
 VALUES(41,'r','dev:pi:lead','dev','synthetic','/src','{"maxWorkers":20,"mailPerHour":1000}','paused',1,2),
       (42,'custom','dev:pi:custom','dev','custom','/src','{"mailPerHour":75}','active',1,2),
       (43,'old','dev:pi:old','dev','history','/src','{"mailPerHour":60}','finished',1,2);
INSERT INTO cli_team_workers(id,run_id,name,engine,device_id,session_key,cwd,title,permissions,status,created_at,updated_at)
 VALUES('w','r','pi-1','pi','dev','dev:pi:w','/src','worker','full','active',1,2);
INSERT INTO cli_team_dispatches(id,task_id,worker_id,start_op_id,failures,status,created_at,updated_at)
 VALUES('assignment','t','w','op',0,'running',1,2);
INSERT INTO cli_team_call_receipts VALUES('dev:pi:w','ask','request','in_progress',NULL,1,2);
"#;
#[tokio::test]
async fn frozen_team_import_preserves_encrypted_content_and_start_identity() {
    async fn scenario(db: Database) {
        let path = std::env::temp_dir().join(format!("d23-test-{}.sqlite", uuid::Uuid::new_v4()));
        let key = [9u8; 32];
        let cipher = WorkspaceCipher::from_root(&key, None).unwrap();
        {
            let db = Connection::open(&path).unwrap();
            db.execute_batch(SCHEMA).unwrap();
            db.execute("INSERT INTO cli_team_tasks(id,run_id,worker_id,title,spec,after_json,status,rounds,created_at,updated_at) VALUES('t','r','w','task',?,'[]','running',1,1,2)",[cipher.encrypt("task content").unwrap()]).unwrap();
            db.execute("INSERT INTO cli_team_mail(id,run_id,seq,sender,recipient,type,subject,body,payload_json,status,created_at) VALUES('m','r',7,'worker:w','lead','question','subject',?,'{\"callRequestId\":\"request\"}','pending',2)",[cipher.encrypt("question").unwrap()]).unwrap();
        }
        db.phase("IMPORTING").await;
        let secrets = Secrets::from_root(&key, None).unwrap();
        let plan = Plan {
            wid: db.wid,
            version: "d23.1",
            chunk_size: 1,
            secrets: Some(&secrets),
            seal: false,
        };
        let files = [Snapshot {
            path: &path,
            tables: TABLES,
        }];
        for _ in 0..2 {
            let report = plan.run(&db.import, &files, |_| true).await.unwrap();
            assert_eq!(report.checked, 8);
        }
        std::fs::remove_file(&path).unwrap();
        let limits: Vec<i64> = sqlx::query_scalar(
            "SELECT (limits_json::jsonb->>'mailPerHour')::bigint FROM app.cli_team_runs
             WHERE wid=$1 ORDER BY legacy_seq",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(limits, [1000, 75, 60]);
        let (seq, status, op, body): (i64, String, String, String) = sqlx::query_as(
            "SELECT r.legacy_seq,r.status,d.start_op_id,m.body FROM app.cli_team_runs r
 JOIN app.cli_team_mail m ON (r.wid,r.id)=(m.wid,m.run_id)
 JOIN app.cli_team_tasks t ON (t.wid,t.run_id)=(r.wid,r.id)
 JOIN app.cli_team_dispatches d ON (t.wid,t.id)=(d.wid,d.task_id)
 WHERE r.wid=$1 AND m.seq=7",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(seq, 41);
        assert_eq!(status, "paused");
        assert_eq!(op, "op");
        assert_eq!(cipher.decrypt(&body).unwrap().as_str(), "question");
    }
    isolated(scenario).await
}
