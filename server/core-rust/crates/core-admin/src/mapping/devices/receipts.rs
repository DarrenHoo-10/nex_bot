//! D04 import for a private staging copy of the legacy SQLite snapshot.
//! Only the corresponding tool may own a result. The old flag is not proof.
use rusqlite::Connection;

#[derive(Debug, PartialEq, Eq)]
pub enum ReceiptError {
    Source,
    MissingToolBodies { count: u64 },
}

impl From<rusqlite::Error> for ReceiptError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Source
    }
}

impl std::fmt::Display for ReceiptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Source => f.write_str("无法核对设备结果"),
            Self::MissingToolBodies { count } => write!(
                f,
                "有 {count} 条设备调用的正文缺少对应的工具结果，已停止导入"
            ),
        }
    }
}
impl std::error::Error for ReceiptError {}

// Match the full legacy foreign key. An id in another scope cannot satisfy it.
const OWNER: &str = "t.id=d.id AND t.workspace_id=d.workspace_id
    AND t.owner_user_id=d.owner_user_id AND t.bot_id=d.bot_id
    AND t.target_kind=d.target_kind AND t.target_kind='device' AND t.target_id=d.device_id";

/// Check the complete snapshot before importing any page. SQLite NULL and the
/// JSON literal null are both absent. The JSON string "null" is a real result.
pub fn check_receipts(db: &Connection) -> Result<(), ReceiptError> {
    let tools = has_tools(db)?;
    let missing = if tools {
        format!(
            "NOT EXISTS(SELECT 1 FROM main.tool_calls t WHERE {OWNER}
            AND t.result_json IS NOT NULL AND trim(t.result_json,char(9,10,13,32))<>'null')"
        )
    } else {
        "1".to_owned()
    };
    let count: u64 = db.query_row(
        &format!(
            "SELECT count(*) FROM main.device_calls d WHERE d.result_json IS NOT NULL
         AND trim(d.result_json,char(9,10,13,32))<>'null' AND {missing}"
        ),
        [],
        |r| r.get(0),
    )?;
    if count != 0 {
        return Err(ReceiptError::MissingToolBodies { count });
    }
    Ok(())
}

fn has_tools(db: &Connection) -> Result<bool, ReceiptError> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_list
        WHERE schema='main' AND name='tool_calls' AND type='table')",
        [],
        |r| r.get(0),
    )?)
}

/// Run before fingerprinting the importer's private copy. Never pass a live
/// database or the original frozen source. No result text leaves SQLite.
pub fn prepare_receipts(staging: &mut Connection) -> Result<(), ReceiptError> {
    let tx = staging.transaction()?;
    check_receipts(&tx)?;
    let owned = if has_tools(&tx)? {
        format!("EXISTS(SELECT 1 FROM main.tool_calls t WHERE {OWNER})")
    } else {
        "0".to_owned()
    };
    tx.execute(
        &format!(
            "UPDATE main.device_calls AS d
        SET result_json='null',result_in_tool={owned}
        WHERE result_json IS NOT 'null' OR result_in_tool IS NOT ({owned})"
        ),
        [],
    )?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{Disposition, Mapping, Plan, Snapshot};
    use core_store::postgres::fixture::isolated;

    const LEGACY: &str = include_str!("../../../../../fixtures/D04/legacy.sql");
    const TOOLS:&str = "
        CREATE TABLE tool_calls(id TEXT PRIMARY KEY,workspace_id TEXT,owner_user_id TEXT,
            bot_id TEXT,target_kind TEXT,target_id TEXT,result_json TEXT);
        INSERT INTO tool_calls VALUES('op','w','u','bot','device','dev','{\"text\":\"private-marker\"}');
        UPDATE device_calls SET result_json='{\"text\":\"private-marker\"}',result_in_tool=0,
            status='succeeded',result_hash=printf('%064d',1),wire_hash=printf('%064d',2),received_at=42;";
    fn add(db: &Connection, id: &str, body: Option<&str>, flag: i64) {
        db.execute("INSERT INTO device_calls
            SELECT ?1,workspace_id,owner_user_id,bot_id,target_kind,device_id,grant_id,local_grant_id,
             grant_version,local_policy_version,'unknown',1,1,NULL,NULL,deadline_at,
             NULL,?2,NULL,created_at,version,?3,NULL FROM device_calls WHERE id='op'",
             rusqlite::params![id,body,flag]).unwrap();
    }

    #[test]
    fn counts_all_missing_or_unrelated_results_before_changing_the_copy() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(LEGACY).unwrap();
        db.execute_batch(TOOLS).unwrap();
        for (id, body) in [
            ("orphan", "\"private-marker\""),
            ("sql-null", "{}"),
            ("json-null", "[]"),
            ("other-owner", "\"null\""),
            ("other-device", "false"),
        ] {
            add(&db, id, Some(body), 1);
        }
        db.execute_batch(
            "INSERT INTO tool_calls VALUES
             ('sql-null','w','u','bot','device','dev',NULL),
             ('json-null','w','u','bot','device','dev','  null '),
             ('other-owner','w','other','bot','device','dev','{}'),
             ('other-device','w','u','bot','device','different','{}')",
        )
        .unwrap();
        let err = prepare_receipts(&mut db).unwrap_err();
        assert_eq!(err, ReceiptError::MissingToolBodies { count: 5 });
        assert!(err.to_string().contains('5'));
        assert!(!err.to_string().contains("private-marker"));
        let unchanged: bool = db
            .query_row(
                "SELECT result_json<>'null' AND result_in_tool=0
            FROM device_calls WHERE id='op'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(unchanged);
    }

    #[test]
    fn absent_tool_table_cannot_authorize_a_body() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(LEGACY).unwrap();
        add(&db, "missing", Some("{}"), 0);
        assert_eq!(
            prepare_receipts(&mut db),
            Err(ReceiptError::MissingToolBodies { count: 1 })
        );
    }

    #[tokio::test]
    async fn legacy_tool_ownership_replaces_stale_flags_and_never_imports_device_bodies() {
        isolated(|db| async move {
            let path=std::env::temp_dir().join(format!("core_test_{}.db",uuid::Uuid::new_v4()));
            {
                let mut copy=Connection::open(&path).unwrap();
                copy.execute_batch(LEGACY).unwrap();
                copy.execute_batch(TOOLS).unwrap();
                add(&copy,"pending",None,0);
                add(&copy,"absent",Some(" \nnull\t"),1);
                copy.execute_batch("INSERT INTO tool_calls VALUES('pending','w','u','bot','device','dev',NULL)").unwrap();
                prepare_receipts(&mut copy).unwrap();
                prepare_receipts(&mut copy).unwrap();
                let source_unchanged:bool=copy.query_row(
                    "SELECT instr(result_json,'private-marker')>0 FROM tool_calls WHERE id='op'",
                    [], |r|r.get(0)).unwrap();
                assert!(source_unchanged);
            }
            // D08 imports the tool ledger independently. Exercise the actual
            // D04 mapping, page checksums and readback against PostgreSQL.
            let mut tables=super::super::TABLES.to_vec();
            tables.push(Mapping::omit("tool_calls",Disposition::Skip));
            db.phase("IMPORTING").await;
            let plan=Plan{wid:db.wid,version:"D04-receipt-proof",chunk_size:1,secrets:None,seal:false};
            let snapshots=[Snapshot{path:&path,tables:&tables}];
            crate::import::tests::cross_domain::seed_import_parents(&db, &plan, &path, &tables).await;
            // Keep both additional proof rows under the new composite FK.
            let batch:uuid::Uuid=sqlx::query_scalar("SELECT batch_id FROM control.import_batch WHERE wid=$1")
                .bind(db.wid).fetch_one(&db.admin).await.unwrap();
            let mut tx=db.import.begin().await.unwrap();
            sqlx::query("SELECT set_config('app.wid',$1,true)").bind(db.wid.to_string()).execute(&mut *tx).await.unwrap();
            sqlx::query("SELECT control.bind_batch($1)").bind(batch).execute(&mut *tx).await.unwrap();
            sqlx::query("INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,
                 bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,
                 target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
                 SELECT app.current_wid(),k,'t','run','w','u','conv','bot','rs','entry',k,'device.exec','1',
                 'device','dev','{}','{}',repeat('a',64),'ready',2 FROM (VALUES ('pending'),('absent')) x(k)")
                 .execute(&mut *tx).await.unwrap();
            tx.commit().await.unwrap();
            let report=plan.run(&db.import,&snapshots,|_|true).await;
            std::fs::remove_file(path).unwrap();
            assert_eq!(report.unwrap().inserted,9);
            let rows: Vec<(String,bool,bool)> = sqlx::query_as(
                "SELECT id,result_json='null',result_in_tool FROM app.device_calls WHERE wid=$1 ORDER BY id")
                .bind(db.wid).fetch_all(&db.admin).await.unwrap();
            assert_eq!(rows, [("absent".into(),true,false),("op".into(),true,true),("pending".into(),true,true)]);
            let proof:bool=sqlx::query_scalar("SELECT result_hash=lpad('1',64,'0') AND wire_hash=lpad('2',64,'0')
                AND status='succeeded' AND received_at=42 FROM app.device_calls WHERE id='op'")
                .fetch_one(&db.admin).await.unwrap();
            assert!(proof);
        }).await;
    }
}
