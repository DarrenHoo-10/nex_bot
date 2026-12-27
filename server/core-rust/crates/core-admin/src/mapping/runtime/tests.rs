use super::*;
use crate::import::{Plan, Snapshot};
use core_store::postgres::fixture::isolated;
use rusqlite::Connection;
use std::path::PathBuf;
use uuid::Uuid;

mod sealing;

struct Copy(PathBuf);
impl Copy {
    fn create(sql: &str) -> Self {
        let path = std::env::temp_dir().join(format!("chat-test-{}.db", Uuid::new_v4()));
        Connection::open(&path).unwrap().execute_batch(sql).unwrap();
        Self(path)
    }
}
impl Drop for Copy {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

const ROOTS: &[Mapping] = &[
    Mapping::copy(
        "users",
        "app.users",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("status", Kind::Text),
        ],
    ),
    Mapping::copy(
        "bots",
        "app.bots",
        &["id"],
        &[
            Column::new("id", Kind::Text),
            Column::new("workspace_id", Kind::Text),
            Column::new("owner_user_id", Kind::Text),
            Column::new("status", Kind::Text),
            Column::legacy_seq(),
        ],
    ),
];
#[tokio::test]
async fn legacy_tables_and_handover_cut_resume_in_one_batch() {
    isolated(|db|async move{
        let main=Copy::create(include_str!("../../../../../fixtures/D07/chat.sql"));
        Connection::open(&main.0).unwrap().execute_batch(include_str!("../../../../../fixtures/D08/legacy.sql")).unwrap();
        Connection::open(&main.0).unwrap().execute_batch("INSERT INTO context_checkpoints VALUES('k','b','task','c','label','a','b',4,100);").unwrap();
        let runtime=Copy::create("CREATE TABLE projections(id TEXT PRIMARY KEY,entries TEXT);
           CREATE TABLE projection_entries(runtime_id TEXT,seq INTEGER,entry_id TEXT,json TEXT,PRIMARY KEY(runtime_id,seq));");
        let mut records=vec![
          serde_json::json!({"id":"s","type":"session"}),
          serde_json::json!({"id":"a","type":"message","parentId":null,"message":{"role":"assistant","content":[{"type":"text","text":"已概括"}]}}),
          serde_json::json!({"id":"b","type":"message","parentId":"a","message":{"role":"assistant","content":[{"type":"text","text":"保留"}]}}),
          serde_json::json!({"id":"h","type":"compaction","parentId":"b","summary":"摘要","firstKeptEntryId":"b","details":{"checkpoint":"cp","sourceFirst":"a","sourceLast":"a"}}),
        ];
        for record in &mut records{record["timestamp"]=serde_json::json!("2025-01-01T00:00:00.000Z");}
        Connection::open(&runtime.0).unwrap().execute("INSERT INTO projections VALUES('r',?)",[serde_json::json!(records).to_string()]).unwrap();
        let tables=[ROOTS,crate::mapping::conversations::TABLES,TABLES].concat();
        let files=[Snapshot{path:&main.0,tables:&tables},Snapshot{path:&runtime.0,tables:PROJECTIONS}];
        db.phase("IMPORTING").await;
        let mut plan=Plan{wid:db.wid,version:"test-d08",chunk_size:2,secrets:None,seal:false};
        let first=plan.run(&db.import,&files,|_|true).await.unwrap();
        assert_eq!(first.sessions.as_ref().unwrap().events,4);
        let second=plan.run(&db.import,&files,|_|true).await.unwrap();
        assert_eq!(second.batch,first.batch);
        assert_eq!(second.sessions.unwrap().events,4);
        plan.seal=true;
        let replay=plan.run(&db.import,&files,|_|true).await.unwrap();
        assert_eq!(replay.inserted,0);
        let workspace:String=sqlx::query_scalar("SELECT workspace_id FROM app.bots WHERE id='b'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(workspace,"personal");
        let row:(i64,String,String,i64)=sqlx::query_as("SELECT first_kept,summary_id,(SELECT result_summary FROM app.tasks),(SELECT count(*) FROM app.audit_records) FROM app.session_checkpoint").fetch_one(&db.admin).await.unwrap();
        assert_eq!(row,(2,"h".into(),"done".into(),1));
        let generated:(i64,i64)=sqlx::query_as("SELECT p.history_through,(e.payload->>'history_through')::bigint FROM app.runtime_handover_proof p
            JOIN app.session_event e USING(wid,conversation_id) WHERE e.kind='handover'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(generated,(0,0));
        let branch:String=sqlx::query_scalar("SELECT branch_head FROM app.runtime_handover_proof").fetch_one(&db.admin).await.unwrap();
        assert_eq!(branch,"h");
        let report=first.sessions.unwrap();
        assert_eq!(report.unmatched_messages,2);
        assert_eq!((report.kept_preparations,report.kept_checkpoints),(1,1));
    }).await;
}

#[tokio::test]
async fn legacy_deletion_forgotten_tasks_and_group_cleanup_do_not_restore_private_copies() {
    use crate::import::Disposition;
    use serde_json::{Value, json};
    const SOURCES: &[Mapping] = &[
        Mapping::omit("group_projection_cleanup", Disposition::Rebuild),
        Mapping::omit("memory_forgotten_tasks", Disposition::Rebuild),
        Mapping::omit("memory_forget_rules", Disposition::Rebuild),
    ];
    for reason in ["delete", "task", "forget", "cleanup", "transcript"] {
        isolated(move |db| async move {
            let main=Copy::create(include_str!("../../../../../fixtures/D07/chat.sql"));
            let conn=Connection::open(&main.0).unwrap();
            conn.execute_batch(include_str!("../../../../../fixtures/D08/legacy.sql")).unwrap();
            conn.execute_batch("CREATE TABLE group_projection_cleanup(runtime_id TEXT PRIMARY KEY);
                CREATE TABLE memory_forgotten_tasks(task_id TEXT PRIMARY KEY);
                CREATE TABLE memory_forget_rules(id TEXT PRIMARY KEY,status TEXT);
                UPDATE agent_messages SET content='ERASED-MARKER',task_id='task' WHERE id='x';
                UPDATE agent_messages SET content='SURVIVING-MESSAGE' WHERE id='z';
                UPDATE transcript SET content='ERASED-MARKER';
                UPDATE conversation_handovers SET body='ERASED-MARKER';
                INSERT INTO context_checkpoints VALUES('k','b','task','c','ERASED-MARKER','a','b',4,100);").unwrap();
            conn.execute_batch(match reason {
                "delete"=>"UPDATE agent_messages SET deleted_at=101 WHERE id='x'",
                "task"=>"INSERT INTO memory_forgotten_tasks VALUES('task')",
                "forget"=>"UPDATE agent_messages SET content='[已遗忘]' WHERE id='x'",
                "transcript"=>"UPDATE agent_messages SET deleted_at=101 WHERE id='x';UPDATE transcript SET task_id='task' WHERE id='z';",
                _=>"UPDATE agent_messages SET deleted_at=101 WHERE id='x';INSERT INTO group_projection_cleanup VALUES('r')"
            }).unwrap();
            drop(conn);
            let runtime=Copy::create("CREATE TABLE projections(id TEXT PRIMARY KEY,entries TEXT);
               CREATE TABLE projection_entries(runtime_id TEXT,seq INTEGER,entry_id TEXT,json TEXT,PRIMARY KEY(runtime_id,seq));");
            let history=|id:&str,parent:&str,ref_id:&str,body:&str| json!({"id":id,"type":"custom_message","parentId":parent,
                "customType":"nex.history","content":json!({"ref":format!("message:{ref_id}"),"role":"assistant","content":body}).to_string()});
            let mut entries=vec![
                json!({"id":"s","type":"session"}),
                history("old","s","x","ERASED-MARKER"),history("safe","old","z","SURVIVING-MESSAGE"),
                json!({"id":"h","type":"compaction","parentId":"safe","summary":"ERASED-MARKER","firstKeptEntryId":"safe","details":{"checkpoint":"k","sourceFirst":"old","sourceLast":"old"}}),
                json!({"id":"x","type":"context_edit","targetId":"old","parentId":"h","replacement":{"content":"ERASED-MARKER"}}),
                history("unmatched","x","gone","ERASED-MARKER"),
                json!({"id":"stock","parentId":"unmatched","type":"compaction","firstKeptEntryId":"safe","summary":"ERASED-MARKER"})
            ];
            for record in &mut entries {record["timestamp"]=json!("2025-01-01T00:00:00.000Z");}
            // A queued cleanup must not even parse the discarded projection.
            let payload=if reason=="cleanup" {"damaged".to_owned()}else{json!(entries).to_string()};
            if reason!="transcript" {
                Connection::open(&runtime.0).unwrap().execute("INSERT INTO projections VALUES('r',?)",[payload]).unwrap();
            }
            let tables=[ROOTS,crate::mapping::conversations::TABLES,TABLES,SOURCES].concat();
            let files=[Snapshot{path:&main.0,tables:&tables},Snapshot{path:&runtime.0,tables:PROJECTIONS}];
            db.phase("IMPORTING").await;
            let plan=Plan{wid:db.wid,version:"g3-privacy",chunk_size:16,secrets:None,seal:true};
            let report=plan.run(&db.import,&files,|_|true).await.unwrap().sessions.unwrap();
            eprintln!("{reason} {report:?}");
            assert_eq!((report.dropped_preparations,report.dropped_checkpoints),(1,1));
            let count:i64=sqlx::query_scalar("SELECT (SELECT count(*) FROM app.context_checkpoints)+(SELECT count(*) FROM app.conversation_handovers)+(SELECT count(*) FROM app.runtime_handover_proof)").fetch_one(&db.admin).await.unwrap();
            assert_eq!(count,0);
            let events:Value=sqlx::query_scalar("SELECT jsonb_agg(to_jsonb(e)-'metadata'-'wid'-'work_tokens' ORDER BY seq) FROM app.session_event e").fetch_one(&db.admin).await.unwrap();
            assert!(!events.to_string().contains("ERASED-MARKER"));
            if reason=="cleanup" {
                assert_eq!(report.rebuilt_cleanups,1);
                assert_eq!(report.group_placeholders,1);
                assert_eq!(report.events,1);
                return;
            }
            assert!(events.to_string().contains("SURVIVING-MESSAGE"));
            if reason=="transcript" {
                assert_eq!(report.placeholders,0);
                assert_eq!(events[1]["source_ref"],"message:z");
                assert_eq!(events[2]["source_ref"],"message:a");
            }else{
                assert_eq!(report.unmatched_history,1);
                assert_eq!(report.placeholders,5);
                if reason=="delete"{
                    let expected:Value=serde_json::from_str(include_str!("../../../../../fixtures/D07/deleted-history.json")).unwrap();
                    assert_eq!(events,expected);
                }
            }
        }).await;
    }
}

mod recheck;

mod scale;
