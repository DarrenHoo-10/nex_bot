//! Exercise the actual mapping and target constraints on unmodified SQLite.
use super::TABLES;
use crate::import::{Plan, Snapshot, tests::cross_domain::seed_import_parents};
use core_store::postgres::fixture::{Database, isolated};
use rusqlite::Connection;

#[tokio::test]
async fn old_body_becomes_proof_even_when_the_old_flag_is_false() {
    isolated(|db| import(db, Some(r#"{"text":"private-marker"}"#), true)).await;
}

#[tokio::test]
async fn quoted_null_is_a_real_result() {
    isolated(|db| import(db, Some(r#""null""#), true)).await;
}

#[tokio::test]
async fn missing_body_does_not_inherit_a_stale_tool_flag() {
    isolated(|db| import(db, None, false)).await;
    isolated(|db| import(db, Some(" \t\nnull\r"), false)).await;
}

async fn import(db: Database, body: Option<&str>, present: bool) {
    let path = std::env::temp_dir().join(format!("core_test_{}.db", uuid::Uuid::new_v4()));
    {
        let copy = Connection::open(&path).unwrap();
        copy.execute_batch(include_str!("../../../../../fixtures/D04/legacy.sql"))
            .unwrap();
        copy.execute(
            "UPDATE device_calls SET result_json=?1,result_in_tool=?2,status='succeeded',
                result_hash=printf('%064d',1),wire_hash=printf('%064d',2),received_at=42",
            rusqlite::params![body, !present],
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
        "SELECT result_json='null' AND result_in_tool=$1
        AND result_hash=lpad('1',64,'0') AND wire_hash=lpad('2',64,'0')
        AND status='succeeded' AND received_at=42 FROM app.device_calls WHERE wid=$2 AND id='op'",
    )
    .bind(present)
    .bind(db.wid)
    .fetch_one(&db.admin)
    .await
    .unwrap();
    assert!(proof);
}
