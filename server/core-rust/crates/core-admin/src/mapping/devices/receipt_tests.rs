//! Verify read-only preflight, staging, and PostgreSQL import separately.
use super::super::TABLES;
use super::*;
use crate::import::{Plan, Snapshot, tests::cross_domain::seed_import_parents};
use core_store::postgres::fixture::{Database, isolated};

#[tokio::test]
async fn old_body_becomes_proof_even_when_the_old_flag_is_false() {
    isolated(|db| import(db, Some(r#"{"text":"private-marker"}"#))).await;
}

#[tokio::test]
async fn quoted_null_is_a_real_result() {
    isolated(|db| import(db, Some(r#""null""#))).await;
}

#[tokio::test]
async fn received_terminal_proofs_still_point_to_the_tool_after_clearing() {
    isolated(|db| import(db, None)).await;
    isolated(|db| import(db, Some(" \t\nnull\r"))).await;
}

async fn import(db: Database, body: Option<&str>) {
    let path = std::env::temp_dir().join(format!("core_test_{}.db", uuid::Uuid::new_v4()));
    {
        let copy = Connection::open(&path).unwrap();
        copy.execute_batch(include_str!("../../../../../fixtures/D04/legacy.sql"))
            .unwrap();
        copy.execute(
            "UPDATE device_calls SET result_json=?1,result_in_tool=0,status='succeeded',
                result_hash=printf('%064d',1),wire_hash=printf('%064d',2),received_at=42",
            [body],
        )
        .unwrap();
    }
    let original = std::fs::read(&path).unwrap();
    db.phase("IMPORTING").await;
    let plan = Plan {
        wid: db.wid,
        version: "D04-receipt-proof",
        chunk_size: 1,
        secrets: None,
        seal: false,
    };
    // Like the single-domain import fixture, D08 supplies the FK parent.
    seed_import_parents(&db, &plan, &path, TABLES).await;
    let report = plan
        .run(
            &db.import,
            &[Snapshot {
                path: &path,
                tables: TABLES,
            }],
            |_| true,
        )
        .await;
    assert_eq!(std::fs::read(&path).unwrap(), original);
    std::fs::remove_file(path).unwrap();
    assert_eq!(report.unwrap().inserted, 7);
    let proof: bool = sqlx::query_scalar(
        "SELECT result_json='null' AND result_in_tool
        AND result_hash=lpad('1',64,'0') AND wire_hash=lpad('2',64,'0')
        AND status='succeeded' AND received_at=42 FROM app.device_calls WHERE wid=$1 AND id='op'",
    )
    .bind(db.wid)
    .fetch_one(&db.admin)
    .await
    .unwrap();
    assert!(proof);
}

fn snapshot() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(r#"
        CREATE TABLE device_calls(id TEXT PRIMARY KEY,workspace_id TEXT DEFAULT 'w',
          owner_user_id TEXT DEFAULT 'u',bot_id TEXT DEFAULT 'b',target_kind TEXT DEFAULT 'device',
          device_id TEXT DEFAULT 'dev',status TEXT DEFAULT 'succeeded',received_at INTEGER DEFAULT 42,
          result_json TEXT,result_hash TEXT DEFAULT 'digest',wire_hash TEXT DEFAULT 'wire',
          result_in_tool INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE tool_calls(id TEXT PRIMARY KEY,workspace_id TEXT DEFAULT 'w',
          owner_user_id TEXT DEFAULT 'u',bot_id TEXT DEFAULT 'b',target_kind TEXT DEFAULT 'device',
          target_id TEXT DEFAULT 'dev',result_json TEXT,result_hash TEXT DEFAULT 'digest');
    "#).unwrap();
    db
}

fn verify_and_prepare(db: &mut Connection, superseded_receipts: u64) {
    let stats = ReceiptStats {
        superseded_receipts,
    };
    db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;")
        .unwrap();
    assert_eq!(check_receipts(db), Ok(stats));
    db.execute_batch("PRAGMA query_only=OFF").unwrap();
    assert_eq!(prepare_receipts(db), Ok(stats));
    let remaining: u64 = db
        .query_row(
            "SELECT count(*) FROM device_calls WHERE result_json IS NOT 'null'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(remaining, 0);
    let writes = db.total_changes();
    assert_eq!(prepare_receipts(db), Ok(ReceiptStats::default()));
    assert_eq!(writes, db.total_changes());
}

#[test]
fn shared_or_cleared_device_bodies_do_not_need_another_copy() {
    let mut db = snapshot();
    db.execute_batch(
        r#"INSERT INTO device_calls(id,result_in_tool,result_json) VALUES
        ('shared',1,'"unread"'),('sql',0,NULL),('json',0,' null '),('scrubbed',0,' {} ');"#,
    )
    .unwrap();
    verify_and_prepare(&mut db, 0);
}

#[test]
fn matching_digest_and_body_are_cleared_without_a_supersession() {
    let mut db = snapshot();
    db.execute_batch(
        r#"INSERT INTO device_calls(id,result_json) VALUES('same','"null"');
        INSERT INTO tool_calls(id,result_json) VALUES('same','"null"');"#,
    )
    .unwrap();
    verify_and_prepare(&mut db, 0);
    let marked: bool = db
        .query_row("SELECT result_in_tool FROM device_calls", [], |r| r.get(0))
        .unwrap();
    assert!(marked);
}

#[test]
fn either_mismatch_counts_once_preserving_both_proofs_and_the_winning_tool_body() {
    let mut db = snapshot();
    db.execute_batch(r#"INSERT INTO device_calls(id,result_json,status) VALUES
        ('body','"late"','succeeded'),('digest','"late"','failed'),('both','"late"','succeeded');
        INSERT INTO tool_calls(id,result_json,result_hash) VALUES
        ('body','"cancelled"','digest'),('digest','"late"','different'),('both','"cancelled"','different');"#).unwrap();
    verify_and_prepare(&mut db, 3);
    let preserved:i64=db.query_row(r#"SELECT count(*) FROM device_calls d JOIN tool_calls t USING(id)
        WHERE d.result_in_tool=1 AND d.received_at=42 AND d.result_hash='digest' AND d.wire_hash='wire'
          AND d.status=CASE d.id WHEN 'digest' THEN 'failed' ELSE 'succeeded' END
          AND t.result_json=CASE t.id WHEN 'digest' THEN '"late"' ELSE '"cancelled"' END
          AND t.result_hash=CASE t.id WHEN 'body' THEN 'digest' ELSE 'different' END"#,[],|r|r.get(0)).unwrap();
    assert_eq!(preserved, 3);
}

#[test]
fn missing_tool_or_missing_tool_body_blocks_the_entire_copy_without_leaking_values() {
    let mut db = snapshot();
    db.execute_batch(r#"INSERT INTO device_calls(id,result_json) VALUES('valid','"ok"'),
        ('missing','"private-marker"'),('sql','false'),('json','[]'),('wrong','0');
        INSERT INTO tool_calls(id,result_json,target_id) VALUES
        ('valid','"ok"','dev'),('sql',NULL,'dev'),('json',' null ','dev'),('wrong','"other"','elsewhere');"#).unwrap();
    let writes = db.total_changes();
    let error = check_receipts(&db).unwrap_err();
    assert_eq!(error, ReceiptError::MissingToolBodies { count: 4 });
    assert!(error.to_string().contains('4') && !error.to_string().contains("private-marker"));
    assert_eq!(prepare_receipts(&mut db), Err(error));
    assert_eq!(writes, db.total_changes());
}

#[test]
fn legacy_retirement_with_198_scrubbed_rows_among_1160_calls_passes() {
    let mut db = snapshot();
    db.execute_batch(
        r#"WITH RECURSIVE seq(i) AS (
        SELECT 1 UNION ALL SELECT i+1 FROM seq WHERE i<1160
    ) INSERT INTO device_calls(id,result_json,result_in_tool)
        SELECT i,CASE WHEN i<=198 THEN '{}' ELSE NULL END,1 FROM seq;
        INSERT INTO tool_calls(id,result_json,result_hash)
        SELECT id,'{"error":"调用详情已过期"}','retired' FROM device_calls;"#,
    )
    .unwrap();
    let before: (i64, i64) = db
        .query_row(
            "SELECT count(*),count(*) FILTER(WHERE result_json='{}') FROM device_calls",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(before, (1160, 198));
    verify_and_prepare(&mut db, 0);
    let after: u64 = db
        .query_row(
            r#"SELECT count(*) FROM device_calls d JOIN tool_calls t USING(id)
        WHERE d.result_in_tool=1 AND t.result_json='{"error":"调用详情已过期"}'"#,
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(after, 1160);
}

#[test]
fn only_received_successes_and_failures_with_a_tool_parent_are_marked() {
    let mut db = snapshot();
    db.execute_batch(
        "INSERT INTO device_calls(id,status,received_at,result_in_tool) VALUES
       ('a','succeeded',0,0),('b','failed',17,0),('c','succeeded',NULL,1),('d','failed',NULL,1),
       ('e','queued',NULL,1),('f','unknown',NULL,1),('g','cancelled',17,1),('h','running',NULL,1),
       ('i','delivered',NULL,1),('j','succeeded',42,1);
       INSERT INTO tool_calls(id,result_json) SELECT id,'1' FROM device_calls WHERE id<>'j';",
    )
    .unwrap();
    verify_and_prepare(&mut db, 0);
    let ids:String=db.query_row("SELECT group_concat(id) FROM (SELECT id FROM device_calls WHERE result_in_tool=1 ORDER BY id)",[],|r|r.get(0)).unwrap();
    assert_eq!(ids, "a,b");
}
