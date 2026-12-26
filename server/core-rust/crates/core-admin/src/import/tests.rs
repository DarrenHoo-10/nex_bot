use super::*;
use core_store::postgres::fixture::isolated;
use rusqlite::Connection;
use sqlx::Executor;
use std::path::PathBuf;

struct CopyDb(PathBuf);
impl CopyDb {
    fn new(schema: &str) -> Self {
        let path = std::env::temp_dir().join(format!("core_test_{}.db", Uuid::new_v4().simple()));
        let conn = Connection::open(&path).expect("temporary database");
        conn.execute_batch(schema).expect("fixture");
        Self(path)
    }
    fn snapshot(&self) -> Snapshot<'_> {
        Snapshot {
            path: &self.0,
            tables: preferences::TABLES,
        }
    }
}
impl Drop for CopyDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
const PREFS:&str="CREATE TABLE user_preferences(key TEXT PRIMARY KEY,value_json TEXT NOT NULL,version INTEGER,updated_at INTEGER);
 INSERT INTO user_preferences VALUES('a','{ \"test\":true }',1,100),('b','[]',2,200),('c','null',3,300);";

#[test]
fn undeclared_table_or_damaged_values_are_rejected() {
    let unknown = CopyDb::new(&format!("{PREFS} CREATE TABLE search_extra(id TEXT);"));
    assert!(matches!(
        source::Source::open(&unknown.0, preferences::TABLES),
        Err(Error::Unmapped)
    ));
    for value in ["'not-json'", "CAST(x'ff' AS TEXT)", "char(0)"] {
        let copy = CopyDb::new(&format!(
            "{PREFS} UPDATE user_preferences SET value_json={value} WHERE key='b';"
        ));
        let db = source::Source::open(&copy.0, preferences::TABLES).expect("open");
        assert!(matches!(
            db.page(&preferences::TABLES[0], &[], 10, None),
            Err(Error::Invalid)
        ));
    }
    let orphan = CopyDb::new(
        "PRAGMA foreign_keys=OFF; CREATE TABLE a(id INTEGER PRIMARY KEY);CREATE TABLE b(id INTEGER REFERENCES a);INSERT INTO b VALUES(123);",
    );
    assert!(matches!(
        source::Source::open(&orphan.0, preferences::TABLES),
        Err(Error::Integrity)
    ));
}

#[tokio::test]
async fn interrupt_resume_verify_and_seal() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let copy = CopyDb::new(PREFS);
        let mut plan = Plan {
            wid: db.wid,
            version: "v1",
            chunk_size: 2,
            secrets: None,
            seal: false,
        };
        assert!(
            plan.run(&db.import, &[copy.snapshot()], |_| true)
                .await
                .is_err()
        );
        db.phase("IMPORTING").await;
        assert!(matches!(
            plan.run(&db.import, &[copy.snapshot()], |_| false).await,
            Err(Error::Interrupted)
        ));
        let resumed = plan
            .run(&db.import, &[copy.snapshot()], |_| true)
            .await
            .expect("resume");
        assert_eq!(
            (resumed.checked, resumed.inserted, resumed.chunks),
            (3, 1, 2)
        );
        let exact: String =
            sqlx::query_scalar("SELECT value_json FROM app.user_preferences WHERE key='a'")
                .fetch_one(&db.admin)
                .await
                .expect("preserved");
        assert_eq!(exact, "{ \"test\":true }");
        plan.seal = true;
        let again = plan
            .run(&db.import, &[copy.snapshot()], |_| true)
            .await
            .expect("repeat");
        assert_eq!(again.batch, resumed.batch);
        assert_eq!(again.inserted, 0);
        assert!(again.sealed);
        assert!(
            plan.run(&db.import, &[copy.snapshot()], |_| true)
                .await
                .is_err()
        );
        let emitted: i64 = sqlx::query_scalar("SELECT count(*) FROM app.sync_event")
            .fetch_one(&db.admin)
            .await
            .expect("count");
        assert_eq!(emitted, 0);
    }
    isolated(scenario).await;
}

const MIXED: &[Mapping] = &[Mapping {
    source: "events",
    target: "mixed",
    keys: &["id"],
    sequence: Some("id"),
    columns: &[
        Column::new("id", Kind::Integer),
        Column {
            target: "label",
            ..Column::new("name", Kind::Text)
        },
        Column {
            nullable: true,
            ..Column::new("payload", Kind::Bytes)
        },
        Column::new("active", Kind::Boolean),
        Column::new("num", Kind::Real),
    ],
    validate: |values| {
        if matches!(values.first(),Some(Value::Integer(i)) if *i>0) {
            Ok(())
        } else {
            Err(Error::Invalid)
        }
    },
}];
#[tokio::test]
async fn typed_copy_watermarks_and_corruption() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let copy=CopyDb::new("CREATE TABLE events(id INTEGER PRIMARY KEY AUTOINCREMENT,name TEXT,payload BLOB,active INT,num REAL);
          INSERT INTO events(name,payload,active,num) VALUES ('a'||char(9)||char(10)||'\\N',x'ff005c',1,0.01),('b',NULL,0,-2.5),('c',NULL,0,1);
          DELETE FROM events WHERE id=3;");
        db.phase("IMPORTING").await;
        db.admin.execute("CREATE TABLE app.mixed(wid uuid,id bigint,label text,payload bytea,active boolean,num double precision,PRIMARY KEY(wid,id));
            SELECT control.protect('app.mixed'); SELECT control.guard('app.mixed');
            SELECT control.provision(wid,login,purpose) FROM control.principal WHERE purpose='import';").await.expect("fixture");
        let source = [Snapshot {
            path: &copy.0,
            tables: MIXED,
        }];
        let plan = Plan {
            wid: db.wid,
            version: "v1",
            chunk_size: 1,
            secrets: None,
            seal: false,
        };
        let report = plan.run(&db.import, &source, |_| true).await.expect("copy");
        assert_eq!(report.inserted, 2);
        let seq: (i64, i64) =
            sqlx::query_as("SELECT max_seq,next_seq FROM control.import_watermark")
                .fetch_one(&db.admin)
                .await
                .expect("max seq");
        assert_eq!(seq, (2, 4));
        db.admin.execute("ALTER TABLE app.mixed DISABLE TRIGGER guard_write;
            UPDATE app.mixed SET label='damaged' WHERE id=1; ALTER TABLE app.mixed ENABLE TRIGGER guard_write;")
            .await.expect("simulate damage in isolated fixture");
        assert!(matches!(
            plan.run(&db.import, &source, |_| true).await,
            Err(Error::Integrity)
        ));
    }
    isolated(scenario).await;
}

#[test]
fn composite_keys_use_stable_continuation() {
    const MAP: &[Mapping] = &[Mapping {
        source: "pairs",
        target: "pairs",
        keys: &["owner", "id"],
        sequence: None,
        columns: &[
            Column::new("owner", Kind::Text),
            Column::new("id", Kind::Integer),
        ],
        validate: |values| match values {
            [Value::Text(_), Value::Integer(1..)] => Ok(()),
            _ => Err(Error::Invalid),
        },
    }];
    let copy = CopyDb::new(
        "CREATE TABLE pairs(owner TEXT,id INTEGER,PRIMARY KEY(owner,id)) WITHOUT ROWID;
        INSERT INTO pairs VALUES ('b',1),('a',2),('a',1);",
    );
    let source = source::Source::open(&copy.0, MAP).expect("valid");
    let first = source.page(&MAP[0], &[], 2, None).expect("first");
    assert_eq!(first.last, [Value::Text("a".into()), Value::Integer(2)]);
    let second = source.page(&MAP[0], &first.last, 2, None).expect("second");
    assert_eq!(second.rows, [[Value::Text("b".into()), Value::Integer(1)]]);
}
