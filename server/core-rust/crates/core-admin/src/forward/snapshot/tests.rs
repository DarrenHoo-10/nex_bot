use super::*;
use crate::forward::Source;
use rusqlite::{Connection, OpenFlags};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
use uuid::Uuid;

const WORKSPACE_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const GENERATION: &str = "abcdef0123456789abcdef0123456789";

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir());
        let dir = base.join(format!("nex-r448-snapshot-{label}-{}", Uuid::new_v4()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        }
        #[cfg(not(unix))]
        {
            fs::create_dir(&dir).unwrap();
        }
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Installs contract-compliant CDC meta, events, and per-table triggers on `conn`
/// (matching `.nex-team/contract.md` §1–2) after business tables are created.
fn install_cdc(conn: &Connection, source: Source, workspace_key: &str, generation: &str) {
    conn.execute_batch(
        "CREATE TABLE __nex_cdc_meta(
            id INTEGER PRIMARY KEY CHECK(id=1),
            version INTEGER NOT NULL,
            source TEXT NOT NULL,
            workspace_key TEXT NOT NULL,
            generation TEXT NOT NULL,
            schema_version INTEGER NOT NULL,
            head INTEGER NOT NULL,
            floor INTEGER NOT NULL,
            max_events INTEGER NOT NULL,
            state TEXT NOT NULL
         ) STRICT;
         CREATE TABLE __nex_cdc_events(
            seq INTEGER PRIMARY KEY,
            table_name TEXT NOT NULL,
            op TEXT NOT NULL,
            old_rowid INTEGER,
            new_rowid INTEGER,
            at_ms INTEGER NOT NULL
         ) STRICT;",
    )
    .unwrap();

    let tables: Vec<String> = {
        let mut stmt = conn
            .prepare(
                "SELECT name FROM pragma_table_list
                 WHERE schema='main' AND type='table'
                   AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
                   AND name NOT GLOB '__nex_cdc_*'
                 ORDER BY name",
            )
            .unwrap();
        stmt.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };

    for table in &tables {
        let q = format!("\"{}\"", table.replace('"', "\"\""));
        let sql = format!(
            "CREATE TRIGGER \"__nex_cdc_i_{table}\" AFTER INSERT ON main.{q}
             WHEN (SELECT state FROM main.__nex_cdc_meta WHERE id=1) = 'active'
             BEGIN
                 UPDATE __nex_cdc_meta SET head = head + 1 WHERE id=1;
                 INSERT INTO __nex_cdc_events(seq,table_name,op,old_rowid,new_rowid,at_ms)
                 VALUES((SELECT head FROM main.__nex_cdc_meta WHERE id=1), '{table}', 'I', NULL, NEW.rowid, 1);
             END;
             CREATE TRIGGER \"__nex_cdc_u_{table}\" AFTER UPDATE ON main.{q}
             WHEN (SELECT state FROM main.__nex_cdc_meta WHERE id=1) = 'active'
             BEGIN
                 UPDATE __nex_cdc_meta SET head = head + 1 WHERE id=1;
                 INSERT INTO __nex_cdc_events(seq,table_name,op,old_rowid,new_rowid,at_ms)
                 VALUES((SELECT head FROM main.__nex_cdc_meta WHERE id=1), '{table}', 'U', OLD.rowid, NEW.rowid, 1);
             END;
             CREATE TRIGGER \"__nex_cdc_d_{table}\" AFTER DELETE ON main.{q}
             WHEN (SELECT state FROM main.__nex_cdc_meta WHERE id=1) = 'active'
             BEGIN
                 UPDATE __nex_cdc_meta SET head = head + 1 WHERE id=1;
                 INSERT INTO __nex_cdc_events(seq,table_name,op,old_rowid,new_rowid,at_ms)
                 VALUES((SELECT head FROM main.__nex_cdc_meta WHERE id=1), '{table}', 'D', OLD.rowid, NULL, 1);
             END;"
        );
        conn.execute_batch(&sql).unwrap();
    }

    let schema_version: i64 = conn
        .query_row("PRAGMA main.schema_version", [], |r| r.get(0))
        .unwrap();
    conn.execute(
        "INSERT INTO main.__nex_cdc_meta(id,version,source,workspace_key,generation,schema_version,head,floor,max_events,state)
         VALUES(1,1,?1,?2,?3,?4,0,0,10000,'active')",
        rusqlite::params![source.name(), workspace_key, generation, schema_version],
    )
    .unwrap();
}

fn seed_workspace(dir: &Path, workspace_key: &str, generation: &str) {
    let core = Connection::open(dir.join("core.db")).unwrap();
    core.execute_batch(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE notes(id TEXT PRIMARY KEY, body TEXT NOT NULL);
         CREATE TRIGGER abnexXcdc_keep AFTER DELETE ON notes BEGIN SELECT 1; END;
         CREATE TABLE seq_items(id INTEGER PRIMARY KEY AUTOINCREMENT, label TEXT NOT NULL);
         CREATE TABLE memory_forget_rules(id TEXT PRIMARY KEY, status TEXT NOT NULL, selector_hash TEXT, plan_json TEXT, completed_at INTEGER);
         CREATE TABLE message_deletion_jobs(id TEXT PRIMARY KEY, completed_at INTEGER);",
    )
    .unwrap();
    install_cdc(&core, Source::Core, workspace_key, generation);
    // Create gapped implicit rowids (1, 5, 42) and advance sqlite_sequence.
    core.execute_batch(
        "INSERT INTO notes(rowid, id, body) VALUES (1, 'n1', 'first'), (5, 'n2', 'fifth'), (42, 'n3', 'forty-second');
         INSERT INTO seq_items(label) VALUES ('a'), ('b'), ('c');
         DELETE FROM seq_items WHERE id = 2;",
    )
    .unwrap();
    core.close().unwrap();

    let runtime = Connection::open(dir.join("runtime.db")).unwrap();
    runtime
        .execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE events(id TEXT PRIMARY KEY, payload TEXT NOT NULL);",
        )
        .unwrap();
    install_cdc(&runtime, Source::Runtime, workspace_key, generation);
    runtime
        .execute_batch(
            "INSERT INTO events(rowid, id, payload) VALUES (10, 'e1', 'hello'), (25, 'e2', 'world');",
        )
        .unwrap();
    runtime.close().unwrap();
}

#[test]
fn capture_copies_live_wal_preserves_rowids_and_sequence_strips_only_cdc_and_writes_manifest() {
    let root = TestDir::new("capture-ok");
    let ws = root.path().join("ws");
    fs::create_dir(&ws).unwrap();
    seed_workspace(&ws, WORKSPACE_KEY, GENERATION);

    // Hold an open writer connection with an uncheckpointed WAL commit (no checkpoint!).
    let live_core = Connection::open(ws.join("core.db")).unwrap();
    live_core
        .execute_batch(
            "PRAGMA wal_autocheckpoint = 0;
             INSERT INTO notes(rowid, id, body) VALUES (99, 'n4', 'live-wal-frame');",
        )
        .unwrap();

    let dest = root.path().join("out-snapshot");
    let cp = capture(&ws, &dest, WORKSPACE_KEY).unwrap();
    assert!(cp.valid());
    assert_eq!(cp.core.seq, 8);
    assert_eq!(cp.runtime.seq, 2);

    // 1. Live source database still has CDC meta/triggers untouched.
    let live_cdc: i64 = live_core
        .query_row(
            "SELECT count(*) FROM main.sqlite_master WHERE name GLOB '__nex_cdc_*'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(live_cdc >= 2);
    live_core.close().unwrap();

    // 2. Output directory has no sidecars and contains core.db, runtime.db, manifest.json.
    for name in ["core.db", "runtime.db"] {
        let path = dest.join(name);
        assert!(path.is_file());
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut side = path.as_os_str().to_owned();
            side.push(suffix);
            assert!(!PathBuf::from(side).exists());
        }
    }

    // 3. Copied core.db preserves WAL frame, gapped implicit rowids, and sqlite_sequence,
    //    and has ZERO __nex_cdc_* tables or triggers.
    let copied_core =
        Connection::open_with_flags(dest.join("core.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let rowids: Vec<(i64, String)> = copied_core
        .prepare("SELECT rowid, id FROM notes ORDER BY rowid")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        rowids,
        vec![
            (1, "n1".into()),
            (5, "n2".into()),
            (42, "n3".into()),
            (99, "n4".into()),
        ]
    );
    let seq_val: i64 = copied_core
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name='seq_items'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(seq_val, 3);
    let copied_cdc: i64 = copied_core
        .query_row(
            "SELECT count(*) FROM main.sqlite_master WHERE name GLOB '__nex_cdc_*'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(copied_cdc, 0);
    assert!(
        copied_core
            .prepare("SELECT 1 FROM sqlite_schema WHERE type='trigger' AND name='abnexXcdc_keep'")
            .unwrap()
            .exists([])
            .unwrap()
    );

    // 4. Manifest matches checkpoint, digests, and does not claim PG verification.
    let raw = fs::read_to_string(dest.join(MANIFEST_FILENAME)).unwrap();
    let manifest: SnapshotManifest = serde_json::from_str(&raw).unwrap();
    assert_eq!(manifest.version, MANIFEST_VERSION);
    assert_eq!(manifest.kind, "forward_sqlite_snapshot");
    assert_eq!(manifest.workspace_key, WORKSPACE_KEY);
    assert_eq!(manifest.generation, GENERATION);
    assert!(manifest.checkpoint == cp);
    assert_eq!(manifest.core_file.filename, "core.db");
    assert_eq!(manifest.runtime_file.filename, "runtime.db");
    assert_eq!(manifest.core_file.sha256.len(), 64);
    assert_eq!(manifest.runtime_file.sha256.len(), 64);
    assert!(!manifest.forget_journal.present);

    // 5. Never overwrites an existing destination.
    assert_eq!(
        capture(&ws, &dest, WORKSPACE_KEY),
        Err(SnapshotError::InvalidInput)
    );
}

#[test]
fn with_snapshot_invokes_work_once_and_propagates_consumer_error() {
    let root = TestDir::new("with-snapshot");
    let ws = root.path().join("ws");
    fs::create_dir(&ws).unwrap();
    seed_workspace(&ws, WORKSPACE_KEY, GENERATION);

    let mut calls = 0usize;
    let err = with_snapshot::<()>(&ws, WORKSPACE_KEY, |core, runtime, cp| {
        calls += 1;
        assert!(cp.valid());
        let n_core: i64 = core
            .query_row("SELECT count(*) FROM notes", [], |r| r.get(0))
            .unwrap();
        let n_runtime: i64 = runtime
            .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n_core, 3);
        assert_eq!(n_runtime, 2);
        Err(SnapshotError::Consumer)
    })
    .unwrap_err();
    assert_eq!(err, SnapshotError::Consumer);
    assert_eq!(calls, 1);
}

#[test]
fn rejects_unfinished_forget_rules_unjournaled_rules_and_pending_deletions() {
    let root = TestDir::new("privacy-guards");
    let ws = root.path().join("ws");
    fs::create_dir(&ws).unwrap();
    seed_workspace(&ws, WORKSPACE_KEY, GENERATION);

    // 1. Unfinished memory_forget_rules blocks snapshot.
    let core = Connection::open(ws.join("core.db")).unwrap();
    core.execute(
        "INSERT INTO memory_forget_rules(id, status, selector_hash, plan_json, completed_at)
         VALUES('r1', 'pending', 'h', '{}', NULL)",
        [],
    )
    .unwrap();
    assert_eq!(
        with_snapshot(&ws, WORKSPACE_KEY, |_, _, _| Ok(())),
        Err(SnapshotError::UnfinishedPrivacy)
    );

    // 2. Completed rule without forget-journal.json still blocks snapshot.
    core.execute(
        "UPDATE memory_forget_rules SET status='completed', completed_at=100 WHERE id='r1'",
        [],
    )
    .unwrap();
    assert_eq!(
        with_snapshot(&ws, WORKSPACE_KEY, |_, _, _| Ok(())),
        Err(SnapshotError::UnfinishedPrivacy)
    );

    // 3. Adding a regular non-empty forget-journal.json allows snapshot.
    fs::write(ws.join("forget-journal.json"), "{\"v\":1}").unwrap();
    assert!(with_snapshot(&ws, WORKSPACE_KEY, |_, _, _| Ok(())).is_ok());

    // 4. Unfinished message_deletion_jobs blocks snapshot.
    core.execute(
        "INSERT INTO message_deletion_jobs(id, completed_at) VALUES('j1', NULL)",
        [],
    )
    .unwrap();
    assert_eq!(
        with_snapshot(&ws, WORKSPACE_KEY, |_, _, _| Ok(())),
        Err(SnapshotError::UnfinishedPrivacy)
    );
    core.close().unwrap();
}

#[test]
fn rejects_generation_mismatch_and_invalid_paths_and_handles_concurrent_writer() {
    let root = TestDir::new("consistency-and-paths");
    let ws = root.path().join("ws");
    fs::create_dir(&ws).unwrap();
    seed_workspace(&ws, WORKSPACE_KEY, GENERATION);

    // Invalid workspace_key, destination inside workspace_dir, or hardlinked core/runtime are rejected.
    assert_eq!(
        capture(&ws, &root.path().join("bad-key"), "not-hex"),
        Err(SnapshotError::InvalidInput)
    );
    assert_eq!(
        capture(&ws, &ws.join("nested"), WORKSPACE_KEY),
        Err(SnapshotError::InvalidInput)
    );
    let aliased = root.path().join("aliased-ws");
    fs::create_dir(&aliased).unwrap();
    fs::copy(ws.join("core.db"), aliased.join("core.db")).unwrap();
    fs::hard_link(aliased.join("core.db"), aliased.join("runtime.db")).unwrap();
    assert_eq!(
        with_snapshot(&aliased, WORKSPACE_KEY, |_, _, _| Ok(())),
        Err(SnapshotError::InvalidInput)
    );

    // Mismatched generations between core.db and runtime.db fail with Consistency.
    let runtime = Connection::open(ws.join("runtime.db")).unwrap();
    runtime
        .execute(
            "UPDATE __nex_cdc_meta SET generation = '11111111111111111111111111111111' WHERE id = 1",
            [],
        )
        .unwrap();
    assert_eq!(
        with_snapshot(&ws, WORKSPACE_KEY, |_, _, _| Ok(())),
        Err(SnapshotError::Consistency)
    );
    runtime
        .execute(
            "UPDATE __nex_cdc_meta SET generation = ?1 WHERE id = 1",
            [GENERATION],
        )
        .unwrap();
    runtime.close().unwrap();

    // Concurrent short writer on core.db: capture either proves a clean window or fails boundedly.
    let stop = Arc::new(AtomicBool::new(false));
    let writer_stop = stop.clone();
    let core_path = ws.join("core.db");
    let writer = thread::spawn(move || {
        let conn = Connection::open(&core_path).unwrap();
        let _ = conn.busy_timeout(Duration::from_millis(200));
        let mut i = 0u64;
        while !writer_stop.load(Ordering::Relaxed) && i < 10 {
            let _ = conn.execute(
                "INSERT INTO notes(id, body) VALUES(?1, 'concurrent')",
                [format!("conc-{i}")],
            );
            i += 1;
            thread::sleep(Duration::from_millis(30));
        }
    });
    let dest = root.path().join("out-concurrent");
    let outcome = capture(&ws, &dest, WORKSPACE_KEY);
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();
    match outcome {
        Ok(cp) => assert!(cp.valid()),
        Err(SnapshotError::Consistency | SnapshotError::Busy) => {}
        Err(other) => panic!("unexpected error under concurrent writer: {other:?}"),
    }
}
