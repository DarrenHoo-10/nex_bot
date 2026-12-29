use super::*;
use crate::import::{Disposition, Error, Secrets};
use core_store::postgres::fixture::Database;
use std::fs;

// Keep companion files private to this test, even under parallel execution.
struct Copies(PathBuf);

impl Copies {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("seal-test-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let core = Connection::open(dir.join("core.db")).unwrap();
        core.execute_batch(include_str!("../../../../../../fixtures/D07/chat.sql"))
            .unwrap();
        core.execute_batch(include_str!("../../../../../../fixtures/D08/legacy.sql"))
            .unwrap();
        core.execute_batch(
            r#"CREATE TABLE memory_forget_rules(id TEXT PRIMARY KEY,status TEXT,selector_hash TEXT,plan_json TEXT,completed_at INTEGER);
               INSERT INTO memory_forget_rules VALUES('done','completed','s','{"documents":[],"messages":[],"tasks":[],"bots":[],"selectorHash":"s","revision":"r"}',1)"#,
        )
        .unwrap();
        Connection::open(dir.join("runtime.db"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE projections(id TEXT PRIMARY KEY,entries TEXT);
             CREATE TABLE projection_entries(runtime_id TEXT,seq INTEGER,entry_id TEXT,json TEXT,
                                             PRIMARY KEY(runtime_id,seq));",
            )
            .unwrap();
        let cipher =
            core_domain::legacy_crypto::WorkspaceCipher::from_root(&[23; 32], None).unwrap();
        let plan = serde_json::json!({"documents":[],"messages":[],"tasks":[],"bots":[],"selectorHash":"s","revision":"r"});
        let log = cipher
            .encrypt_json(&serde_json::json!([{"id":"done","plan":plan}]))
            .unwrap();
        fs::write(dir.join("forget-journal.json"), log).unwrap();
        Self(dir)
    }
}

impl Drop for Copies {
    fn drop(&mut self) {
        for name in [
            "core.db",
            "runtime.db",
            "runtime.db-wal",
            "forget-journal.json",
        ] {
            let _ = fs::remove_file(self.0.join(name));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

const RULES: &[Mapping] = &[Mapping::omit("memory_forget_rules", Disposition::Rebuild)];

async fn batch_state(db: &Database) -> (Uuid, String, i64) {
    sqlx::query_as(
        "SELECT batch_id,state,(SELECT count(*) FROM app.session_event) FROM control.import_batch",
    )
    .fetch_one(&db.admin)
    .await
    .unwrap()
}

#[tokio::test]
async fn rebuild_then_privacy_then_fingerprints_must_all_pass_before_sealing() {
    isolated(|db| async move {
        let copies = Copies::new();
        let core = copies.0.join("core.db");
        let runtime = copies.0.join("runtime.db");
        let journal = copies.0.join("forget-journal.json");
        let wal = copies.0.join("runtime.db-wal");
        let tables = [ROOTS, crate::mapping::conversations::TABLES, TABLES, RULES].concat();
        // Put runtime first so an early file check would mask the journal error.
        let files = [
            Snapshot {
                path: &runtime,
                tables: PROJECTIONS,
            },
            Snapshot {
                path: &core,
                tables: &tables,
            },
        ];
        let secrets = Secrets::from_root(&[23; 32], None).unwrap();
        let cipher =
            core_domain::legacy_crypto::WorkspaceCipher::from_root(&[23; 32], None).unwrap();
        let plan = Plan {
            wid: db.wid,
            version: "seal-order",
            chunk_size: 16,
            secrets: Some(&secrets),
            seal: true,
        };
        db.phase("IMPORTING").await;
        sqlx::query("ALTER TABLE app.session_event ADD CONSTRAINT stop_rebuild CHECK (false)")
            .execute(&db.admin)
            .await
            .unwrap();
        let mut verified = 0;
        let failure = plan
            .run(&db.import, &files, |r| {
                verified = r.verified_tables;
                assert!(r.sessions.is_none());
                true
            })
            .await;
        assert!(matches!(failure, Err(Error::Database)), "{failure:?}");
        assert!(verified > 0);
        let (batch, state, events) = batch_state(&db).await;
        assert_eq!((state.as_str(), events), ("loading", 0));
        sqlx::query("ALTER TABLE app.session_event DROP CONSTRAINT stop_rebuild")
            .execute(&db.admin)
            .await
            .unwrap();

        let paused = plan
            .run(&db.import, &files, |r| {
                if let Some(sessions) = &r.sessions {
                    assert_eq!(r.verified_tables, verified);
                    assert_eq!(sessions.events, 4);
                    assert_eq!(r.inserted, 0);
                    assert!(r.domains["D08"].written_rows > 0);
                    return false;
                }
                true
            })
            .await;
        assert!(matches!(paused, Err(Error::Interrupted)));
        // The empty runtime projection is rebuilt from a root and all three
        // visible D07 messages. Their order must survive every resume.
        let loading = (batch, "loading".to_owned(), 4);
        assert_eq!(batch_state(&db).await, loading);

        let sealed = |id:&str| cipher.encrypt_json(&serde_json::json!([{"id":id,"plan":{"documents":[],"messages":[],"tasks":[],"bots":[],"selectorHash":"s","revision":"r"}}])).unwrap();
        let invalid = sealed("missing");
        let privacy = plan
            .run(&db.import, &files, |r| {
                if r.sessions.is_some() {
                    fs::write(&journal, &invalid).unwrap();
                    fs::write(&wal, []).unwrap();
                }
                true
            })
            .await;
        assert!(matches!(privacy, Err(Error::Integrity)), "{privacy:?}");
        assert_eq!(batch_state(&db).await, loading);
        fs::remove_file(&wal).unwrap();
        fs::write(
            &journal,
            sealed("done"),
        )
        .unwrap();
        let changed = plan
            .run(&db.import, &files, |r| {
                if r.sessions.is_some() {
                    fs::write(&wal, []).unwrap();
                }
                true
            })
            .await;
        assert!(matches!(changed, Err(Error::WalPresent)), "{changed:?}");
        assert_eq!(batch_state(&db).await, loading);
        fs::remove_file(&wal).unwrap();
        let done = plan.run(&db.import, &files, |_| true).await.unwrap();
        assert!(done.sealed);
        assert_eq!(
            (done.batch, done.inserted, done.sessions.unwrap().events),
            (batch, 0, 4)
        );
        assert_eq!(batch_state(&db).await, (batch, "sealed".into(), 4));
        let ids = sqlx::query_scalar::<_, String>(
            "SELECT event_id FROM app.session_event WHERE wid=$1 ORDER BY seq",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(ids, ["root:r", "x", "z", "a"]);
    })
    .await;
}

#[tokio::test]
async fn filtered_batch_rolls_back_even_after_session_rebuild() {
    isolated(|db| async move {
        let copies = Copies::new();
        let core = copies.0.join("core.db");
        let runtime = copies.0.join("runtime.db");
        let mut tables = [ROOTS, crate::mapping::conversations::TABLES, TABLES, RULES].concat();
        for mapping in &mut tables {
            if mapping.disposition == Disposition::Copy {
                mapping.filter = |_| Ok(false);
            }
        }
        let files = [
            Snapshot {
                path: &core,
                tables: &tables,
            },
            Snapshot {
                path: &runtime,
                tables: PROJECTIONS,
            },
        ];
        let secrets = Secrets::from_root(&[23; 32], None).unwrap();
        let plan = Plan {
            wid: db.wid,
            version: "filtered",
            chunk_size: 16,
            secrets: Some(&secrets),
            seal: true,
        };
        db.phase("IMPORTING").await;
        let paused = plan.run(&db.import, &files, |r| r.sessions.is_none()).await;
        assert!(matches!(paused, Err(Error::Interrupted)), "{paused:?}");
        let batches: i64 = sqlx::query_scalar("SELECT count(*) FROM control.import_batch")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(batches, 0);
        let done = plan.run(&db.import, &files, |_| true).await.unwrap();
        assert!(done.sealed && done.filtered > 0);
        assert_eq!(
            (done.inserted, done.checked, done.sessions.unwrap().events),
            (0, 0, 0)
        );
    })
    .await;
}
