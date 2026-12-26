use super::*;
use crate::import::{Plan, Snapshot};
use core_store::postgres::fixture::isolated;
use rusqlite::Connection;
use std::path::PathBuf;
use uuid::Uuid;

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

#[tokio::test]
async fn legacy_tables_and_handover_cut_resume_in_one_batch() {
    isolated(|db|async move{
        let main=Copy::create(include_str!("../../../../../fixtures/D07/chat.sql"));
        Connection::open(&main.0).unwrap().execute_batch(include_str!("../../../../../fixtures/D08/legacy.sql")).unwrap();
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
        const ROOTS:&[Mapping]=&[
            Mapping::copy("users","app.users",&["id"],&[Column::new("id",Kind::Text),Column::new("status",Kind::Text)]),
            Mapping::copy("bots","app.bots",&["id"],&[Column::new("id",Kind::Text),Column::new("owner_user_id",Kind::Text),Column::new("status",Kind::Text)]),

        ];
        let tables=[ROOTS,crate::mapping::conversations::TABLES,TABLES].concat();
        let files=[Snapshot{path:&main.0,tables:&tables},Snapshot{path:&runtime.0,tables:PROJECTIONS}];
        db.phase("IMPORTING").await;
        let mut plan=Plan{wid:db.wid,version:"test-d08",chunk_size:2,secrets:None,seal:false};
        let first=plan.run(&db.import,&files,|_|true).await.unwrap();
        for _ in 0..2{
            assert_eq!(import_sessions(&db.import,db.wid,first.batch,&runtime.0).await.unwrap(),4);
        }
        plan.seal=true;
        let replay=plan.run(&db.import,&files,|_|true).await.unwrap();
        assert_eq!(replay.inserted,0);
        let row:(i64,String,String,i64)=sqlx::query_as("SELECT first_kept,summary_id,(SELECT result_summary FROM app.tasks),(SELECT count(*) FROM app.audit_records) FROM app.session_checkpoint").fetch_one(&db.admin).await.unwrap();
        assert_eq!(row,(2,"h".into(),"done".into(),1));
        let generated:(i64,i64)=sqlx::query_as("SELECT p.history_through,(e.payload->>'history_through')::bigint FROM app.runtime_handover_proof p
            JOIN app.session_event e USING(wid,conversation_id) WHERE e.kind='handover'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(generated,(3,3));
    }).await;
}
