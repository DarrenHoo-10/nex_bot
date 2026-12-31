use super::*;
use crate::import::{Plan, Secrets, Snapshot};
use core_domain::legacy_crypto::WorkspaceCipher;
use core_store::postgres::fixture::{Database, isolated};

#[tokio::test]
async fn imports_cli_keys_and_offloaded_envelopes() {
    async fn run(db: Database) {
        let path = std::env::temp_dir().join(format!("test_cli_{}.db", uuid::Uuid::new_v4()));
        let key = [31; 32];
        let secrets = Secrets::from_root(&key, None).unwrap();
        let cipher = WorkspaceCipher::from_root(&key, None).unwrap();
        {
            let src = rusqlite::Connection::open(&path).unwrap();
            src.execute_batch(r#"CREATE TABLE cli_agent_spans (id INTEGER PRIMARY KEY, session_key TEXT NOT NULL, state TEXT NOT NULL CHECK(state IN ('running','waiting')), started_at INTEGER NOT NULL, ended_at INTEGER);
CREATE TABLE cli_summary_settings (id INTEGER PRIMARY KEY CHECK(id=1), connection_id TEXT, model TEXT, version INTEGER NOT NULL, CHECK((connection_id IS NULL) = (model IS NULL)));
CREATE TABLE cli_agent_summaries (session_key TEXT PRIMARY KEY, summary_json TEXT, covered_until INTEGER NOT NULL DEFAULT 0, covered_turn_id TEXT NOT NULL DEFAULT '', model TEXT, generated_at INTEGER, transient_failures INTEGER NOT NULL DEFAULT 0, failed_batch TEXT, retry_at INTEGER NOT NULL DEFAULT 0, parse_failures INTEGER NOT NULL DEFAULT 0);
CREATE TABLE cli_agent_turns (session_key TEXT NOT NULL, turn_id TEXT NOT NULL, started_at INTEGER NOT NULL, ended_at INTEGER, outcome TEXT NOT NULL CHECK(outcome IN ('open','end','error','interrupted')), digest_json TEXT NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY(session_key,turn_id));
CREATE TABLE cli_agent_sessions (key TEXT PRIMARY KEY, device_id TEXT NOT NULL, engine TEXT NOT NULL, native_id TEXT NOT NULL, config_dir TEXT NOT NULL, cwd TEXT NOT NULL, title TEXT NOT NULL DEFAULT '', git_branch TEXT, state TEXT NOT NULL CHECK (state IN ('running','waiting','idle','stopped')), waiting_for TEXT, live_in TEXT CHECK (live_in IN ('nexbot','terminal','desktop','background')), terminal TEXT, model TEXT, cli_version TEXT, last_activity_at INTEGER NOT NULL, hidden INTEGER NOT NULL DEFAULT 0 CHECK (hidden IN (0,1)), first_seen_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, summary_attempt_at INTEGER NOT NULL DEFAULT 0, account_id TEXT, created_at INTEGER, sort_order REAL, repo_root TEXT);
CREATE TABLE cli_agent_items (session_key TEXT NOT NULL, item_id TEXT NOT NULL, ts INTEGER NOT NULL, body TEXT NOT NULL, seq INTEGER NOT NULL DEFAULT 0, epoch INTEGER NOT NULL DEFAULT 1, PRIMARY KEY (session_key, item_id));
CREATE TABLE cli_agent_ops (id TEXT PRIMARY KEY, device_id TEXT NOT NULL, session_key TEXT, op TEXT NOT NULL, args_json TEXT NOT NULL, status TEXT NOT NULL CHECK (status IN ('sent','succeeded','failed','unknown')), error_code TEXT, created_by TEXT NOT NULL, created_at INTEGER NOT NULL, finished_at INTEGER, group_id TEXT);
CREATE TABLE cli_agent_requests (id TEXT PRIMARY KEY, session_key TEXT NOT NULL, kind TEXT NOT NULL CHECK (kind IN ('permission','question')), tool TEXT NOT NULL, summary_json TEXT NOT NULL, options_json TEXT, status TEXT NOT NULL CHECK (status IN ('pending','answered','resolved','expired')), decided_by TEXT, decision_json TEXT, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL);
CREATE TABLE cli_agent_supervision (scope TEXT PRIMARY KEY, settings_json TEXT NOT NULL, updated_at INTEGER NOT NULL);
CREATE TABLE cli_agent_supervision_actions (id TEXT PRIMARY KEY, session_key TEXT NOT NULL, turn INTEGER NOT NULL, ended_at INTEGER NOT NULL, kind TEXT NOT NULL CHECK (kind IN ('retry','usage_limit','wakeup')), attempt INTEGER NOT NULL, due_at INTEGER NOT NULL, status TEXT NOT NULL CHECK (status IN ('pending','sent','recovered','skipped','failed','cancelled')), reason TEXT, created_at INTEGER NOT NULL, finished_at INTEGER, UNIQUE (session_key, turn, ended_at));
CREATE TABLE cli_agent_workbench (id TEXT PRIMARY KEY, session_key TEXT, device_id TEXT, engine TEXT, cwd TEXT NOT NULL DEFAULT '', parent_id TEXT, kind TEXT NOT NULL DEFAULT 'main' CHECK (kind IN ('main','fork','side','worker')), title TEXT NOT NULL DEFAULT '', archived INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0,1)), deleted_at INTEGER, version INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, active_account_id TEXT, pending_handoff_json TEXT);
CREATE TABLE cli_agent_outbox (id TEXT PRIMARY KEY, workbench_id TEXT NOT NULL, session_key TEXT NOT NULL, seq INTEGER NOT NULL, client_message_id TEXT NOT NULL, request_id TEXT NOT NULL, body TEXT NOT NULL, revises_message_id TEXT, delivery TEXT NOT NULL CHECK (delivery IN ('send','queue','steer')), status TEXT NOT NULL CHECK (status IN ('pending','claimed','sent','confirmed','failed','withdrawn','uncertain')), error_code TEXT, op_id TEXT, version INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, UNIQUE (workbench_id, client_message_id));
CREATE TABLE cli_agent_queue_state (workbench_id TEXT PRIMARY KEY, session_key TEXT NOT NULL, paused INTEGER NOT NULL DEFAULT 0 CHECK (paused IN (0,1)), pause_reason TEXT, next_seq INTEGER NOT NULL DEFAULT 1, updated_at INTEGER NOT NULL);
CREATE TABLE cli_agent_send_requests (request_id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, outbox_id TEXT, created_at INTEGER NOT NULL);
CREATE TABLE cli_agent_notes (id TEXT PRIMARY KEY, workbench_id TEXT NOT NULL, message_id TEXT NOT NULL, num INTEGER NOT NULL DEFAULT 1, sel_start INTEGER, sel_end INTEGER, content TEXT NOT NULL, version INTEGER NOT NULL DEFAULT 1, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
CREATE TABLE cli_agent_conversation (session_key TEXT NOT NULL, item_id TEXT NOT NULL, turn_id TEXT NOT NULL, ts INTEGER NOT NULL, seq INTEGER NOT NULL, epoch INTEGER NOT NULL, body TEXT NOT NULL, PRIMARY KEY(session_key, item_id));
CREATE TABLE cli_agent_workbench_segments (workbench_id TEXT NOT NULL, seq INTEGER NOT NULL, session_key TEXT NOT NULL, account_id TEXT, account_name TEXT NOT NULL DEFAULT '', transition TEXT NOT NULL DEFAULT 'initial' CHECK (transition IN ('initial','native','handoff')), created_at INTEGER NOT NULL, PRIMARY KEY (workbench_id, seq), UNIQUE (session_key));
CREATE TABLE cli_agent_workbench_events (id TEXT PRIMARY KEY, workbench_id TEXT NOT NULL, after_session_key TEXT NOT NULL, after_turn_id TEXT, account_id TEXT, account_name TEXT NOT NULL DEFAULT '', transition TEXT NOT NULL CHECK (transition IN ('native','handoff')), pending INTEGER NOT NULL DEFAULT 0 CHECK (pending IN (0,1)), created_at INTEGER NOT NULL);
CREATE TABLE cli_agent_abandoned_starts (op_id TEXT PRIMARY KEY, workbench_id TEXT NOT NULL, session_key TEXT, device_id TEXT NOT NULL, stopped INTEGER NOT NULL DEFAULT 0 CHECK (stopped IN (0,1)), created_at INTEGER NOT NULL);
CREATE TABLE cli_next_step_settings (id INTEGER PRIMARY KEY CHECK (id = 1), enabled INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0, 1)), updated_at INTEGER NOT NULL DEFAULT 0);
CREATE TABLE cli_next_step_usage (id TEXT PRIMARY KEY, purpose TEXT NOT NULL DEFAULT 'cli-next-step', model TEXT NOT NULL, status TEXT NOT NULL, reserved_tokens INTEGER NOT NULL, input_tokens INTEGER, cache_read INTEGER, cache_write INTEGER, output_tokens INTEGER, created_at INTEGER NOT NULL, finished_at INTEGER);
CREATE TABLE cli_translation_settings (id INTEGER PRIMARY KEY CHECK(id=1), connection_id TEXT, model TEXT, version INTEGER NOT NULL, CHECK((connection_id IS NULL) = (model IS NULL)));
CREATE TABLE cli_agent_images (id TEXT PRIMARY KEY, device_id TEXT NOT NULL, origin TEXT NOT NULL, mime TEXT NOT NULL, size INTEGER NOT NULL, ciphertext TEXT NOT NULL, object_key TEXT, ciphertext_hash TEXT, created_at INTEGER NOT NULL, published INTEGER NOT NULL DEFAULT 0);
CREATE TABLE cli_history_images (id TEXT PRIMARY KEY, session_key TEXT NOT NULL, item_id TEXT NOT NULL, locator TEXT NOT NULL, file_id TEXT, UNIQUE(session_key,item_id,locator));
CREATE TABLE cli_agent_translations (session_key TEXT NOT NULL, item_id TEXT NOT NULL, cache_key TEXT NOT NULL, ciphertext TEXT, updated_at INTEGER NOT NULL, PRIMARY KEY (session_key, item_id, cache_key));
CREATE TABLE cli_agent_translation_verdicts (session_key TEXT NOT NULL, item_id TEXT NOT NULL, source_hash TEXT NOT NULL, verdict TEXT NOT NULL, offer_manual INTEGER NOT NULL, decided_by TEXT NOT NULL, updated_at INTEGER NOT NULL, policy_version INTEGER NOT NULL DEFAULT 1, confidence REAL CHECK(confidence BETWEEN 0 AND 1), retry_at INTEGER, selected_parts TEXT NOT NULL DEFAULT '[]', PRIMARY KEY (session_key, item_id, source_hash));
CREATE TABLE cli_agent_pastes (op_id TEXT PRIMARY KEY, session_key TEXT NOT NULL, sent_at INTEGER NOT NULL, item_id TEXT, layout TEXT NOT NULL, UNIQUE(session_key, item_id));
CREATE TABLE cli_session_attention (session_key TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, phase TEXT CHECK (phase IS NULL OR phase IN ('error','needs_you','decide','done','working','dispatched','reviewing','idle')), phase_since INTEGER, turn_ended_at INTEGER, turn_device_ended_at INTEGER, turn_reason TEXT CHECK (turn_reason IS NULL OR turn_reason IN ('end','error','interrupted')), turn_error TEXT, turn_by_bot INTEGER NOT NULL DEFAULT 0 CHECK (turn_by_bot IN (0, 1)), seen_at INTEGER NOT NULL DEFAULT 0, mobile_seen_at INTEGER NOT NULL DEFAULT 0, asked INTEGER NOT NULL DEFAULT 0 CHECK (asked IN (0, 1)), reply TEXT);
 INSERT INTO cli_agent_sessions(key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at) VALUES('d:pi:n','d','pi','n','','/sample','idle',4,2,5);
 INSERT INTO cli_agent_spans VALUES(21,'d:pi:n','running',2,4);"#).unwrap();
            let b = cipher
                .encrypt_json(
                    &serde_json::json!({"id":"i","kind":"user","text":"synthetic","ts":3}),
                )
                .unwrap();
            src.execute("INSERT INTO cli_agent_items(rowid,session_key,item_id,ts,body) VALUES(29,'d:pi:n','i',3,?)",[b]).unwrap();
            let compact = cipher
                .encrypt_json(&serde_json::json!({
                    "id":"reply","kind":"assistant","turnId":"turn","text":"synthetic","ts":4
                }))
                .unwrap();
            src.execute(
                "INSERT INTO cli_agent_conversation VALUES('d:pi:n','reply','turn',4,1,1,?)",
                [compact],
            )
            .unwrap();
            for (id, body, checksum) in [
                ("local", cipher.encrypt("YQ==").unwrap(), None),
                ("offload", String::new(), Some("ab".repeat(32))),
                (
                    "direct",
                    format!("oss-gcm-v1:{}", cipher.encrypt("a2V5").unwrap()),
                    Some(format!("\"{}\"", "cd".repeat(16))),
                ),
            ] {
                src.execute("INSERT INTO cli_agent_images VALUES(?1,'d','https://example.invalid','image/png',1,?2,?3,?4,1,1)",rusqlite::params![id,body,format!("objects/{id}"),checksum]).unwrap();
            }
            let reply = cipher.encrypt("确认继续吗？").unwrap();
            src.execute(
                "INSERT INTO cli_session_attention(session_key,workspace_id,owner_user_id,phase,phase_since,turn_ended_at,turn_device_ended_at,turn_reason,turn_by_bot,seen_at,mobile_seen_at,asked,reply) VALUES('d:pi:n','ws','owner','done',4,4,4,'end',0,0,0,1,?1)",
                [reply],
            )
            .unwrap();
        }
        db.phase("IMPORTING").await;
        let plan = Plan {
            wid: db.wid,
            version: "D25",
            chunk_size: 1,
            secrets: Some(&secrets),
            seal: false,
        };
        let snapshot = [Snapshot {
            path: &path,
            tables: TABLES,
        }];
        for _ in 0..2 {
            let r = plan.run(&db.import, &snapshot, |_| true).await.unwrap();
            assert_eq!(r.checked, 8);
        }
        std::fs::remove_file(path).unwrap();
        let seq: i64 =
            sqlx::query_scalar("SELECT legacy_seq FROM app.cli_agent_items WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(seq, 29);
        let visible:String=sqlx::query_scalar("SELECT item_id FROM app.cli_current_conversation WHERE wid=$1 AND session_key='d:pi:n'")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        assert_eq!(visible, "reply");
        let (asked, reply_enc): (bool, Option<String>) = sqlx::query_as(
            "SELECT asked, reply FROM app.cli_session_attention WHERE wid=$1 AND session_key='d:pi:n'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(asked);
        assert_eq!(
            cipher.decrypt(reply_enc.as_deref().unwrap()).unwrap().as_str(),
            "确认继续吗？"
        );
    }
    isolated(run).await
}
