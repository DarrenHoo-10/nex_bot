use super::*;
use crate::import::{Plan, Snapshot};

#[tokio::test]
async fn legacy_import_keeps_device_scoped_keys_and_metadata() {
    core_store::postgres::fixture::isolated(|db|async move{
 let path=std::env::temp_dir().join(format!("core_test_{}.db",uuid::Uuid::new_v4()));
 rusqlite::Connection::open(&path).unwrap().execute_batch(r#"
 CREATE TABLE cli_agent_accounts(device_id TEXT,account_id TEXT,engine TEXT,name TEXT,built_in INTEGER,is_default INTEGER,
 shared_home INTEGER,continuation_key TEXT,dir_label TEXT,status TEXT,status_detail TEXT,quota_json TEXT,updated_at INTEGER,
 api_json TEXT,pool_json TEXT,team INTEGER,PRIMARY KEY(device_id,account_id)) STRICT;
 CREATE TABLE cli_worktree_aliases(id TEXT PRIMARY KEY,device_id TEXT,repo_root TEXT,repo_root_key TEXT,path TEXT,path_key TEXT,
 name TEXT,last_used_at INTEGER,created_at INTEGER,updated_at INTEGER,UNIQUE(device_id,path_key)) STRICT;
 INSERT INTO cli_agent_accounts VALUES
 ('a','same','codex','one',0,1,1,'dir','~','ok',NULL,NULL,100,'{"baseUrl":"https://example.invalid","keyHint":"12"}',NULL,1),
 ('b','same','pi','two',1,0,0,'dir','','unknown',NULL,'[]',100,NULL,NULL,0);
 INSERT INTO cli_worktree_aliases VALUES
 ('1','a','/p','/p','/p/x','/p/x','one',NULL,10,12),
 ('2','b','/p','/p','/p/x','/p/x','two',15,10,12);
 "#).unwrap();
 db.phase("IMPORTING").await;
 let plan=Plan{wid:db.wid,version:"D24",chunk_size:1,secrets:None,seal:false};
 let report=plan.run(&db.import,&[Snapshot{path:&path,tables:TABLES}],|_|true).await;
 std::fs::remove_file(path).unwrap();
 assert_eq!(report.unwrap().inserted,4);
 }).await
}
