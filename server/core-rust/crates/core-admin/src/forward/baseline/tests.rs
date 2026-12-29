use super::*;
use crate::{
    forward::{
        Source,
        catalog::{Catalog, MAX_LEGACY_SCHEMA_VERSION, SourceTableKind},
        progress::{self, BatchKind, SourceState},
        reader::ConsumeOptions,
        snapshot::{FORGET_JOURNAL_NAME, MANIFEST_FILENAME, SnapshotManifest},
        wire::{Binding, Failure},
    },
    import::Secrets,
};
use core_domain::{legacy_crypto::WorkspaceCipher, site::config::ISSUER};
use rusqlite::{Connection, OpenFlags};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};
use uuid::Uuid;

const GENERATION: &str = "abcdef0123456789abcdef0123456789";
const SUBJECT: &str = "r449-baseline-user-subject";
const VAULT_ROOT: [u8; 32] = [17u8; 32];

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir());
        let dir = base.join(format!("nex-r449-baseline-{label}-{}", Uuid::new_v4()));
        create_private_dir(&dir);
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

fn create_private_dir(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path).unwrap();
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(path).unwrap();
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) {
    let _ = fs::remove_file(path);
    #[cfg(unix)]
    {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .unwrap();
        f.write_all(bytes).unwrap();
        f.sync_all().unwrap();
    }
    #[cfg(not(unix))]
    {
        fs::write(path, bytes).unwrap();
    }
}

fn test_workspace_key() -> String {
    progress::derive_workspace_key(ISSUER, SUBJECT).unwrap()
}

fn test_binding(workspace_key: &str) -> Binding {
    Binding {
        workspace_key: workspace_key.to_owned(),
        generation: GENERATION.to_owned(),
        target_wid: Uuid::new_v4(),
        cut_id: Uuid::new_v4(),
        cut_epoch: 1,
    }
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn create_catalog_tables(conn: &Connection, catalog: &Catalog, source: Source) {
    for entry in catalog.entries(source) {
        match entry.expected_kind {
            SourceTableKind::Shadow => continue,
            SourceTableKind::Virtual => {
                let sql = format!(
                    "CREATE VIRTUAL TABLE {} USING fts5(content);",
                    quote_ident(entry.table)
                );
                conn.execute_batch(&sql).unwrap();
            }
            SourceTableKind::Table | SourceTableKind::CdcInternal => {
                if entry.table == "schema_migrations" {
                    conn.execute_batch(&format!(
                        "CREATE TABLE \"schema_migrations\"(version INTEGER PRIMARY KEY);
                         INSERT INTO \"schema_migrations\" VALUES({MAX_LEGACY_SCHEMA_VERSION});"
                    ))
                    .unwrap();
                    continue;
                }
                let cols = entry
                    .expected_columns
                    .iter()
                    .map(|c| quote_ident(c))
                    .collect::<Vec<_>>()
                    .join(", ");
                let sql = if entry.keys == ["rowid"] {
                    format!("CREATE TABLE {}({cols});", quote_ident(entry.table))
                } else {
                    let pks = entry
                        .keys
                        .iter()
                        .map(|k| quote_ident(k))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!(
                        "CREATE TABLE {}({cols}, PRIMARY KEY({pks}));",
                        quote_ident(entry.table)
                    )
                };
                conn.execute_batch(&sql).unwrap();
            }
        }
    }
}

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
        let q = quote_ident(table);
        let sql = format!(
            "CREATE TRIGGER \"__nex_cdc_i_{table}\" AFTER INSERT ON main.{q}
             WHEN (SELECT state FROM main.__nex_cdc_meta WHERE id=1) = 'active'
             BEGIN
                 UPDATE __nex_cdc_meta SET head = head + 1 WHERE id=1;
                 INSERT INTO __nex_cdc_events(seq,table_name,op,old_rowid,new_rowid,at_ms)
                 VALUES((SELECT head FROM main.__nex_cdc_meta WHERE id=1), '{table}', 'I', NULL, NEW.rowid, 100);
             END;
             CREATE TRIGGER \"__nex_cdc_u_{table}\" AFTER UPDATE ON main.{q}
             WHEN (SELECT state FROM main.__nex_cdc_meta WHERE id=1) = 'active'
             BEGIN
                 UPDATE __nex_cdc_meta SET head = head + 1 WHERE id=1;
                 INSERT INTO __nex_cdc_events(seq,table_name,op,old_rowid,new_rowid,at_ms)
                 VALUES((SELECT head FROM main.__nex_cdc_meta WHERE id=1), '{table}', 'U', OLD.rowid, NEW.rowid, 100);
             END;
             CREATE TRIGGER \"__nex_cdc_d_{table}\" AFTER DELETE ON main.{q}
             WHEN (SELECT state FROM main.__nex_cdc_meta WHERE id=1) = 'active'
             BEGIN
                 UPDATE __nex_cdc_meta SET head = head + 1 WHERE id=1;
                 INSERT INTO __nex_cdc_events(seq,table_name,op,old_rowid,new_rowid,at_ms)
                 VALUES((SELECT head FROM main.__nex_cdc_meta WHERE id=1), '{table}', 'D', OLD.rowid, NULL, 100);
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

fn seed_production_workspace(
    dir: &Path,
    workspace_key: &str,
    with_forget_journal: bool,
) -> Secrets {
    let catalog = Catalog::production().unwrap();
    let secrets = Secrets::from_root(&VAULT_ROOT, Some(workspace_key)).unwrap();

    let core = Connection::open(dir.join("core.db")).unwrap();
    core.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
    create_catalog_tables(&core, &catalog, Source::Core);
    core.execute(
        "INSERT INTO external_identities(id, user_id, protocol, issuer, subject, status, created_at)
         VALUES('ext-1', 'u-1', 'oidc', ?1, ?2, 'active', 1)",
        rusqlite::params![ISSUER, SUBJECT],
    )
    .unwrap();
    core.execute(
        "INSERT INTO identity_provider(id, type, base_url, display_name, external_identity_id, connected, version)
         VALUES(1, 'oidc', ?1, 'Nex', 'ext-1', 1, 1)",
        [ISSUER],
    )
    .unwrap();

    if with_forget_journal {
        let plan = serde_json::json!({
            "documents": [],
            "messages": [],
            "tasks": [],
            "bots": [],
            "selectorHash": "sel-hash-1",
            "revision": "rev-1"
        });
        core.execute(
            "INSERT INTO memory_forget_rules(id, status, selector_hash, plan_json, completed_at)
             VALUES('rule-1', 'completed', 'sel-hash-1', ?1, 1000)",
            [plan.to_string()],
        )
        .unwrap();
        let cipher = WorkspaceCipher::from_root(&VAULT_ROOT, Some(workspace_key)).unwrap();
        let encoded = cipher
            .encrypt_json(&[serde_json::json!({"id": "rule-1", "plan": plan})])
            .unwrap();
        write_private_file(&dir.join(FORGET_JOURNAL_NAME), encoded.as_bytes());
    }

    install_cdc(&core, Source::Core, workspace_key, GENERATION);
    core.execute(
        "INSERT INTO agent_bootstrap(id, completed_at) VALUES(1, 100)",
        [],
    )
    .unwrap();
    core.close().unwrap();

    let runtime = Connection::open(dir.join("runtime.db")).unwrap();
    runtime.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
    create_catalog_tables(&runtime, &catalog, Source::Runtime);
    install_cdc(&runtime, Source::Runtime, workspace_key, GENERATION);
    runtime
        .execute(
            "INSERT INTO projections(id, entries) VALUES('p-1', '[]')",
            [],
        )
        .unwrap();
    runtime.close().unwrap();

    secrets
}

fn rewrite_manifest_and_plan_for_db(
    dir: &Path,
    db_name: &str,
    mutate_plan: impl FnOnce(&mut BaselinePlan),
) {
    let manifest_path = dir.join(MANIFEST_FILENAME);
    let plan_path = dir.join(BASELINE_PLAN_FILENAME);
    let db_path = dir.join(db_name);

    let mut manifest: SnapshotManifest =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    let db_bytes = fs::read(&db_path).unwrap();
    let db_sha = snapshot::sha256_bytes(&db_bytes);
    if db_name == "core.db" {
        manifest.core_file.bytes = db_bytes.len() as u64;
        manifest.core_file.sha256 = db_sha;
    } else {
        manifest.runtime_file.bytes = db_bytes.len() as u64;
        manifest.runtime_file.sha256 = db_sha;
    }
    let mut manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();
    manifest_bytes.push(b'\n');
    let manifest_sha = snapshot::sha256_bytes(&manifest_bytes);
    write_private_file(&manifest_path, &manifest_bytes);

    let mut plan: BaselinePlan = serde_json::from_slice(&fs::read(&plan_path).unwrap()).unwrap();
    plan.manifest_sha256 = manifest_sha;
    plan.core_bytes = manifest.core_file.bytes;
    plan.core_sha256 = manifest.core_file.sha256.clone();
    plan.runtime_bytes = manifest.runtime_file.bytes;
    plan.runtime_sha256 = manifest.runtime_file.sha256.clone();
    mutate_plan(&mut plan);
    plan.plan_digest = plan.compute_digest().unwrap();
    let mut plan_bytes = serde_json::to_vec_pretty(&plan).unwrap();
    plan_bytes.push(b'\n');
    write_private_file(&plan_path, &plan_bytes);
}

#[test]
fn baseline_capture_and_offline_verify_with_encrypted_forget_journal() {
    let root = TestDir::new("baseline-roundtrip");
    let ws = root.path().join("ws");
    create_private_dir(&ws);
    let workspace_key = test_workspace_key();
    let binding = test_binding(&workspace_key);
    let secrets = seed_production_workspace(&ws, &workspace_key, true);

    let dest = root.path().join("snap-baseline");
    let req = CaptureRequest {
        workspace_dir: &ws,
        destination: &dest,
        binding: binding.clone(),
        prior: None,
        consume_options: ConsumeOptions::default(),
        observed_at_ms: Some(1_700_000_000_000),
    };

    let callbacks = AtomicUsize::new(0);
    let outcome = capture(&req, |_, _, cp| {
        callbacks.fetch_add(1, Ordering::SeqCst);
        assert!(binding.matches(cp));
        Ok(())
    })
    .unwrap();
    assert_eq!(callbacks.load(Ordering::SeqCst), 2);

    let CaptureOutcome::Captured(captured) = outcome else {
        panic!("expected Captured baseline");
    };
    assert_eq!(captured.kind, BatchKind::Baseline);
    assert!(captured.prior.is_none());
    assert!(captured.batch.is_none());
    assert_eq!(captured.checkpoint.core.seq, 1);
    assert_eq!(captured.checkpoint.runtime.seq, 1);
    assert_eq!(captured.observation.core.floor, 0);
    assert_eq!(captured.observation.core.head, 1);
    assert_eq!(captured.observation.core.state, SourceState::Active);
    assert_eq!(captured.observation.runtime.floor, 0);
    assert_eq!(captured.observation.runtime.head, 1);
    assert!(captured.plan.changed_tables.is_baseline());
    assert!(captured.manifest.forget_journal.present);
    assert!(dest.join(FORGET_JOURNAL_NAME).is_file());
    assert!(dest.join(BASELINE_PLAN_FILENAME).is_file());

    // Offline verify + crash-recovery reopen with exact plan digest.
    let verified = recover(
        &dest,
        binding.clone(),
        &secrets,
        BatchKind::Baseline,
        None,
        &captured.checkpoint,
        Some(&captured.plan.plan_digest),
        |core, runtime, cp| {
            assert_eq!(cp, &captured.checkpoint);
            let boot_count: i64 = core
                .query_row("SELECT count(*) FROM main.agent_bootstrap", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(boot_count, 1);
            let proj_count: i64 = runtime
                .query_row("SELECT count(*) FROM main.projections", [], |r| r.get(0))
                .unwrap();
            assert_eq!(proj_count, 1);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(verified.kind(), BatchKind::Baseline);
    assert_eq!(verified.plan_digest(), captured.plan.plan_digest);
    verified.reverify_unchanged().unwrap();
    verified.close().unwrap();

    // Wrong vault key fails encrypted forget-journal verification.
    let wrong_secrets = Secrets::from_root(&[99u8; 32], Some(&workspace_key)).unwrap();
    let bad_key = verify(
        &VerifyRequest {
            snapshot_dir: &dest,
            binding,
            secrets: &wrong_secrets,
            expected_checkpoint: Some(&captured.checkpoint),
            expected_kind: Some(BatchKind::Baseline),
            expected_prior: Some(None),
            expected_plan_digest: Some(&captured.plan.plan_digest),
            source_scope: None,
        },
        |_, _, _| Ok(()),
    );
    assert_eq!(bad_key.err(), Some(Failure::Permission));
}

#[test]
fn incremental_no_change_and_first_callback_watermark_pinning() {
    let root = TestDir::new("incremental-pin");
    let ws = root.path().join("ws");
    create_private_dir(&ws);
    let workspace_key = test_workspace_key();
    let binding = test_binding(&workspace_key);
    let secrets = seed_production_workspace(&ws, &workspace_key, false);

    // 1. Initial baseline.
    let base_dest = root.path().join("snap-0");
    let CaptureOutcome::Captured(base) = capture(
        &CaptureRequest {
            workspace_dir: &ws,
            destination: &base_dest,
            binding: binding.clone(),
            prior: None,
            consume_options: ConsumeOptions::default(),
            observed_at_ms: Some(1_700_000_000_001),
        },
        |_, _, _| Ok(()),
    )
    .unwrap() else {
        panic!("expected baseline");
    };
    let prior = base.checkpoint.clone();

    // 2. Unchanged source must return explicit NoChange without creating destination.
    let noop_dest = root.path().join("snap-noop");
    let outcome = capture(
        &CaptureRequest {
            workspace_dir: &ws,
            destination: &noop_dest,
            binding: binding.clone(),
            prior: Some(&prior),
            consume_options: ConsumeOptions::default(),
            observed_at_ms: Some(1_700_000_000_002),
        },
        |_, _, _| Ok(()),
    )
    .unwrap();
    let CaptureOutcome::NoChange(no_change) = outcome else {
        panic!("expected NoChange");
    };
    assert_eq!(no_change.checkpoint, prior);
    assert_eq!(no_change.observation.core.head, prior.core.seq);
    assert!(!noop_dest.exists());

    // 3. Write 2 core events + 1 runtime event, then advance core.db by +1 MORE event
    //    between callback #1 (pinned backup snapshot) and callback #2 (pre-publish recheck).
    {
        let core = Connection::open(ws.join("core.db")).unwrap();
        core.execute_batch(
            "INSERT INTO agent_bootstrap(id, completed_at) VALUES(2, 200), (3, 300);",
        )
        .unwrap();
        let runtime = Connection::open(ws.join("runtime.db")).unwrap();
        runtime
            .execute(
                "INSERT INTO projections(id, entries) VALUES('p-2', '[]')",
                [],
            )
            .unwrap();
    }

    let inc_dest = root.path().join("snap-inc-1");
    let call_index = AtomicUsize::new(0);
    let second_callback_core_seq = AtomicUsize::new(0);
    let CaptureOutcome::Captured(inc) = capture(
        &CaptureRequest {
            workspace_dir: &ws,
            destination: &inc_dest,
            binding: binding.clone(),
            prior: Some(&prior),
            consume_options: ConsumeOptions::default(),
            observed_at_ms: Some(1_700_000_000_003),
        },
        |_, _, cp| {
            let n = call_index.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 1 {
                // Live DB advances AFTER callback #1's WAL snapshot is already pinned.
                let writer = Connection::open(ws.join("core.db")).unwrap();
                writer
                    .busy_timeout(std::time::Duration::from_secs(2))
                    .unwrap();
                writer
                    .execute(
                        "INSERT INTO agent_bootstrap(id, completed_at) VALUES(4, 400)",
                        [],
                    )
                    .unwrap();
                writer.close().unwrap();
            } else if n == 2 {
                second_callback_core_seq.store(cp.core.seq as usize, Ordering::SeqCst);
            }
            Ok(())
        },
    )
    .unwrap() else {
        panic!("expected incremental capture");
    };

    assert_eq!(call_index.load(Ordering::SeqCst), 2);
    // Callback #2 saw the newer live watermark (seq = 4), while backup + plan + batch stay pinned to seq = 3!
    assert_eq!(second_callback_core_seq.load(Ordering::SeqCst), 4);
    assert_eq!(inc.kind, BatchKind::Incremental);
    assert_eq!(inc.checkpoint.core.seq, 3);
    assert_eq!(inc.checkpoint.runtime.seq, 2);
    assert_eq!(inc.observation.core.head, 3);
    assert_eq!(inc.observation.runtime.head, 2);
    let batch = inc.batch.as_ref().expect("incremental ChangeBatch");
    assert_eq!(batch.to, inc.checkpoint);
    assert_eq!(batch.total_events(), 3);
    assert_eq!(
        inc.plan.changed_tables.tables(Source::Core),
        ["agent_bootstrap"].into_iter().collect()
    );
    assert_eq!(
        inc.plan.changed_tables.tables(Source::Runtime),
        ["projections"].into_iter().collect()
    );

    // Offline recovery confirms copied core.db holds ONLY rows up to seq=3 (not row id=4!).
    let verified = recover(
        &inc_dest,
        binding,
        &secrets,
        BatchKind::Incremental,
        Some(&prior),
        &inc.checkpoint,
        Some(&inc.plan.plan_digest),
        |core, _, _| {
            let max_id: i64 = core
                .query_row("SELECT max(id) FROM main.agent_bootstrap", [], |r| r.get(0))
                .unwrap();
            assert_eq!(max_id, 3);
            Ok(())
        },
    )
    .unwrap();
    assert!(
        verified
            .changed_tables()
            .contains(Source::Core, "agent_bootstrap")
    );
    assert!(
        verified
            .changed_tables()
            .contains(Source::Runtime, "projections")
    );
    verified.close().unwrap();
}

#[test]
fn verify_rejects_binding_tamper_table_substitution_sidecar_cdc_and_identity_drift() {
    let root = TestDir::new("tamper-checks");
    let ws = root.path().join("ws");
    create_private_dir(&ws);
    let workspace_key = test_workspace_key();
    let binding = test_binding(&workspace_key);
    let secrets = seed_production_workspace(&ws, &workspace_key, false);

    // Capture baseline + incremental snapshot for recovery tamper checks.
    let base_dest = root.path().join("snap-base");
    let CaptureOutcome::Captured(base) = capture(
        &CaptureRequest {
            workspace_dir: &ws,
            destination: &base_dest,
            binding: binding.clone(),
            prior: None,
            consume_options: ConsumeOptions::default(),
            observed_at_ms: Some(1_700_000_000_010),
        },
        |_, _, _| Ok(()),
    )
    .unwrap() else {
        panic!("expected baseline");
    };

    {
        let core = Connection::open(ws.join("core.db")).unwrap();
        core.execute(
            "INSERT INTO agent_bootstrap(id, completed_at) VALUES(2, 200)",
            [],
        )
        .unwrap();
    }

    // Second-callback rejection aborts publish cleanly.
    let aborted_dest = root.path().join("snap-aborted");
    let seen = AtomicUsize::new(0);
    let aborted = capture(
        &CaptureRequest {
            workspace_dir: &ws,
            destination: &aborted_dest,
            binding: binding.clone(),
            prior: Some(&base.checkpoint),
            consume_options: ConsumeOptions::default(),
            observed_at_ms: Some(1_700_000_000_011),
        },
        |_, _, _| {
            if seen.fetch_add(1, Ordering::SeqCst) == 1 {
                Err(Failure::Privacy)
            } else {
                Ok(())
            }
        },
    );
    assert_eq!(aborted.err(), Some(Failure::Privacy));
    assert!(!aborted_dest.exists());

    // Valid incremental snapshot to tamper against.
    let inc_dest = root.path().join("snap-inc");
    let CaptureOutcome::Captured(inc) = capture(
        &CaptureRequest {
            workspace_dir: &ws,
            destination: &inc_dest,
            binding: binding.clone(),
            prior: Some(&base.checkpoint),
            consume_options: ConsumeOptions::default(),
            observed_at_ms: Some(1_700_000_000_012),
        },
        |_, _, _| Ok(()),
    )
    .unwrap() else {
        panic!("expected incremental");
    };

    // 1. Wrong target_wid / cut_epoch rejected as Binding.
    let mut wrong_binding = binding.clone();
    wrong_binding.target_wid = Uuid::new_v4();
    assert_eq!(
        verify(
            &VerifyRequest {
                snapshot_dir: &inc_dest,
                binding: wrong_binding,
                secrets: &secrets,
                expected_checkpoint: None,
                expected_kind: None,
                expected_prior: None,
                expected_plan_digest: None,
                source_scope: None,
            },
            |_, _, _| Ok(()),
        )
        .err(),
        Some(Failure::Binding)
    );

    // 2. Wrong expected_checkpoint / expected_kind rejected as Conflict.
    assert_eq!(
        recover(
            &inc_dest,
            binding.clone(),
            &secrets,
            BatchKind::Baseline,
            None,
            &inc.checkpoint,
            None,
            |_, _, _| Ok(()),
        )
        .err(),
        Some(Failure::Conflict)
    );

    // 3. Adding a -wal sidecar or unknown file rejected as Integrity.
    let wal_sidecar = inc_dest.join("core.db-wal");
    write_private_file(&wal_sidecar, b"fake-wal");
    assert_eq!(
        recover(
            &inc_dest,
            binding.clone(),
            &secrets,
            BatchKind::Incremental,
            Some(&base.checkpoint),
            &inc.checkpoint,
            Some(&inc.plan.plan_digest),
            |_, _, _| Ok(()),
        )
        .err(),
        Some(Failure::Integrity)
    );
    fs::remove_file(&wal_sidecar).unwrap();

    // 4. Substituting the changed-table list in baseline.json fails both digest & recovery checks.
    let original_plan = fs::read(inc_dest.join(BASELINE_PLAN_FILENAME)).unwrap();
    {
        let mut tampered: BaselinePlan = serde_json::from_slice(&original_plan).unwrap();
        tampered.changed_tables = ChangePlan::Incremental {
            core: vec![DirtyTableSummary {
                table: "users".to_owned(),
                inserts: 1,
                updates: 0,
                deletes: 0,
                min_seq: 2,
                max_seq: 2,
            }],
            runtime: Vec::new(),
        };
        // Without recomputing plan_digest -> Integrity.
        write_private_file(
            &inc_dest.join(BASELINE_PLAN_FILENAME),
            &serde_json::to_vec_pretty(&tampered).unwrap(),
        );
        assert_eq!(
            verify(
                &VerifyRequest {
                    snapshot_dir: &inc_dest,
                    binding: binding.clone(),
                    secrets: &secrets,
                    expected_checkpoint: Some(&inc.checkpoint),
                    expected_kind: Some(BatchKind::Incremental),
                    expected_prior: Some(Some(&base.checkpoint)),
                    expected_plan_digest: None,
                    source_scope: None,
                },
                |_, _, _| Ok(()),
            )
            .err(),
            Some(Failure::Integrity)
        );
        // Even if attacker recomputes plan_digest, saved expected_plan_digest catches substitution!
        tampered.plan_digest = tampered.compute_digest().unwrap();
        write_private_file(
            &inc_dest.join(BASELINE_PLAN_FILENAME),
            &serde_json::to_vec_pretty(&tampered).unwrap(),
        );
        assert_eq!(
            recover(
                &inc_dest,
                binding.clone(),
                &secrets,
                BatchKind::Incremental,
                Some(&base.checkpoint),
                &inc.checkpoint,
                Some(&inc.plan.plan_digest),
                |_, _, _| Ok(()),
            )
            .err(),
            Some(Failure::Integrity)
        );
    }
    write_private_file(&inc_dest.join(BASELINE_PLAN_FILENAME), &original_plan);

    // 5. Re-injecting a CDC table into core.db (even with re-signed manifest/plan) fails CdcTablesPolicy::Forbidden.
    {
        let core = Connection::open_with_flags(
            inc_dest.join("core.db"),
            OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
        .unwrap();
        core.execute_batch("CREATE TABLE __nex_cdc_meta(id INTEGER PRIMARY KEY);")
            .unwrap();
        core.close().unwrap();
        rewrite_manifest_and_plan_for_db(&inc_dest, "core.db", |_| {});
        assert_eq!(
            verify(
                &VerifyRequest {
                    snapshot_dir: &inc_dest,
                    binding: binding.clone(),
                    secrets: &secrets,
                    expected_checkpoint: Some(&inc.checkpoint),
                    expected_kind: Some(BatchKind::Incremental),
                    expected_prior: Some(Some(&base.checkpoint)),
                    expected_plan_digest: None,
                    source_scope: None,
                },
                |_, _, _| Ok(()),
            )
            .err(),
            Some(Failure::Schema)
        );
    }

    // 6. Identity drift in core.db (even with valid digests) fails Binding.
    {
        let core = Connection::open_with_flags(
            base_dest.join("core.db"),
            OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
        .unwrap();
        core.execute(
            "UPDATE external_identities SET subject = 'other-account-subject' WHERE id = 'ext-1'",
            [],
        )
        .unwrap();
        core.close().unwrap();
        rewrite_manifest_and_plan_for_db(&base_dest, "core.db", |_| {});
        assert_eq!(
            verify(
                &VerifyRequest {
                    snapshot_dir: &base_dest,
                    binding: binding.clone(),
                    secrets: &secrets,
                    expected_checkpoint: Some(&base.checkpoint),
                    expected_kind: Some(BatchKind::Baseline),
                    expected_prior: Some(None),
                    expected_plan_digest: None,
                    source_scope: None,
                },
                |_, _, _| Ok(()),
            )
            .err(),
            Some(Failure::Binding)
        );
    }

    // 7. On Unix, loose permissions (0o644) fail Permission.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            base_dest.join("runtime.db"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert_eq!(
            verify(
                &VerifyRequest {
                    snapshot_dir: &base_dest,
                    binding,
                    secrets: &secrets,
                    expected_checkpoint: None,
                    expected_kind: None,
                    expected_prior: None,
                    expected_plan_digest: None,
                    source_scope: None,
                },
                |_, _, _| Ok(()),
            )
            .err(),
            Some(Failure::Permission)
        );
    }
}

fn rewrite_manifest_triggers(dir: &Path, core_triggers: usize) {
    let manifest_path = dir.join(MANIFEST_FILENAME);
    let plan_path = dir.join(BASELINE_PLAN_FILENAME);

    let mut manifest: SnapshotManifest =
        serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
    manifest.core_file.stripped_cdc_triggers = core_triggers;
    let mut manifest_bytes = serde_json::to_vec_pretty(&manifest).unwrap();
    manifest_bytes.push(b'\n');
    let manifest_sha = snapshot::sha256_bytes(&manifest_bytes);
    write_private_file(&manifest_path, &manifest_bytes);

    let mut plan: BaselinePlan = serde_json::from_slice(&fs::read(&plan_path).unwrap()).unwrap();
    plan.manifest_sha256 = manifest_sha;
    plan.plan_digest = plan.compute_digest().unwrap();
    let mut plan_bytes = serde_json::to_vec_pretty(&plan).unwrap();
    plan_bytes.push(b'\n');
    write_private_file(&plan_path, &plan_bytes);
}

#[test]
fn root_and_subaccount_core_cdc_triggers_require_exact_scope_counts() {
    use crate::forward::{finalize::SourceScope, host_tables};

    let catalog = Catalog::production().unwrap();
    let root_expected = expected_core_cdc_triggers(&catalog, true).unwrap();
    let child_expected = expected_core_cdc_triggers(&catalog, false).unwrap();
    assert_eq!(root_expected - child_expected, 18);

    // 1. Root workspace (with all 6 host tables) matches exact root_expected.
    let root = TestDir::new("scope-triggers-root");
    let ws = root.path().join("ws");
    create_private_dir(&ws);
    let workspace_key = test_workspace_key();
    let binding = test_binding(&workspace_key);
    let secrets = seed_production_workspace(&ws, &workspace_key, false);

    let root_dest = root.path().join("snap-root");
    let CaptureOutcome::Captured(root_cap) = capture(
        &CaptureRequest {
            workspace_dir: &ws,
            destination: &root_dest,
            binding: binding.clone(),
            prior: None,
            consume_options: ConsumeOptions::default(),
            observed_at_ms: Some(1_700_000_000_100),
        },
        |_, _, _| Ok(()),
    )
    .unwrap() else {
        panic!("expected root baseline");
    };
    assert_eq!(
        root_cap.manifest.core_file.stripped_cdc_triggers,
        root_expected
    );
    let verified_root = recover_for_scope(
        &root_dest,
        binding.clone(),
        &secrets,
        BatchKind::Baseline,
        None,
        &root_cap.checkpoint,
        Some(&root_cap.plan.plan_digest),
        SourceScope::Root,
        |_, _, _| Ok(()),
    )
    .unwrap();
    verified_root.close().unwrap();

    // Declaring a Root snapshot as SubAccount fails exact trigger check.
    assert_eq!(
        recover_for_scope(
            &root_dest,
            binding.clone(),
            &secrets,
            BatchKind::Baseline,
            None,
            &root_cap.checkpoint,
            None,
            SourceScope::SubAccount,
            |_, _, _| Ok(()),
        )
        .err(),
        Some(Failure::Integrity)
    );

    // Off-by-one (-1 and +1) on Root trigger count fails Integrity.
    for bad in [root_expected - 1, root_expected + 1] {
        rewrite_manifest_triggers(&root_dest, bad);
        assert_eq!(
            verify(
                &VerifyRequest {
                    snapshot_dir: &root_dest,
                    binding: binding.clone(),
                    secrets: &secrets,
                    expected_checkpoint: Some(&root_cap.checkpoint),
                    expected_kind: Some(BatchKind::Baseline),
                    expected_prior: Some(None),
                    expected_plan_digest: None,
                    source_scope: Some(SourceScope::Root),
                },
                |_, _, _| Ok(()),
            )
            .err(),
            Some(Failure::Integrity)
        );
    }

    // 2. Sub-account workspace under account-workspaces/<key> omitting the 6 host tables.
    let child_root = TestDir::new("scope-triggers-child");
    let accounts_dir = child_root.path().join("account-workspaces");
    create_private_dir(&accounts_dir);
    let child_ws = accounts_dir.join(&workspace_key);
    create_private_dir(&child_ws);
    {
        let core = Connection::open(child_ws.join("core.db")).unwrap();
        core.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
        create_catalog_tables(&core, &catalog, Source::Core);
        for entry in catalog.entries(Source::Core) {
            if host_tables::host_only(entry.table) {
                core.execute_batch(&format!("DROP TABLE {};", quote_ident(entry.table)))
                    .unwrap();
            }
        }
        core.execute(
            "INSERT INTO external_identities(id, user_id, protocol, issuer, subject, status, created_at)
             VALUES('ext-1', 'u-1', 'oidc', ?1, ?2, 'active', 1)",
            rusqlite::params![ISSUER, SUBJECT],
        )
        .unwrap();
        core.execute(
            "INSERT INTO identity_provider(id, type, base_url, display_name, external_identity_id, connected, version)
             VALUES(1, 'oidc', ?1, 'Nex', 'ext-1', 1, 1)",
            [ISSUER],
        )
        .unwrap();
        install_cdc(&core, Source::Core, &workspace_key, GENERATION);
        core.execute(
            "INSERT INTO agent_bootstrap(id, completed_at) VALUES(1, 100)",
            [],
        )
        .unwrap();
        core.close().unwrap();

        let runtime = Connection::open(child_ws.join("runtime.db")).unwrap();
        runtime.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
        create_catalog_tables(&runtime, &catalog, Source::Runtime);
        install_cdc(&runtime, Source::Runtime, &workspace_key, GENERATION);
        runtime
            .execute(
                "INSERT INTO projections(id, entries) VALUES('p-1', '[]')",
                [],
            )
            .unwrap();
        runtime.close().unwrap();
    }

    let child_dest = child_root.path().join("snap-child");
    let CaptureOutcome::Captured(child_cap) = capture(
        &CaptureRequest {
            workspace_dir: &child_ws,
            destination: &child_dest,
            binding: binding.clone(),
            prior: None,
            consume_options: ConsumeOptions::default(),
            observed_at_ms: Some(1_700_000_000_200),
        },
        |_, _, _| Ok(()),
    )
    .unwrap() else {
        panic!("expected child baseline");
    };
    assert_eq!(
        child_cap.manifest.core_file.stripped_cdc_triggers,
        child_expected
    );

    // Exact match passes under SubAccount and unscoped verification, fails under Root.
    let verified_child = recover_for_scope(
        &child_dest,
        binding.clone(),
        &secrets,
        BatchKind::Baseline,
        None,
        &child_cap.checkpoint,
        Some(&child_cap.plan.plan_digest),
        SourceScope::SubAccount,
        |_, _, _| Ok(()),
    )
    .unwrap();
    verified_child.close().unwrap();

    let verified_unscoped = recover(
        &child_dest,
        binding.clone(),
        &secrets,
        BatchKind::Baseline,
        None,
        &child_cap.checkpoint,
        Some(&child_cap.plan.plan_digest),
        |_, _, _| Ok(()),
    )
    .unwrap();
    verified_unscoped.close().unwrap();

    assert_eq!(
        recover_for_scope(
            &child_dest,
            binding.clone(),
            &secrets,
            BatchKind::Baseline,
            None,
            &child_cap.checkpoint,
            None,
            SourceScope::Root,
            |_, _, _| Ok(()),
        )
        .err(),
        Some(Failure::Integrity)
    );

    // Off-by-one (-1 and +1) on SubAccount trigger count fails Integrity.
    for bad in [child_expected - 1, child_expected + 1] {
        rewrite_manifest_triggers(&child_dest, bad);
        assert_eq!(
            verify(
                &VerifyRequest {
                    snapshot_dir: &child_dest,
                    binding: binding.clone(),
                    secrets: &secrets,
                    expected_checkpoint: Some(&child_cap.checkpoint),
                    expected_kind: Some(BatchKind::Baseline),
                    expected_prior: Some(None),
                    expected_plan_digest: None,
                    source_scope: Some(SourceScope::SubAccount),
                },
                |_, _, _| Ok(()),
            )
            .err(),
            Some(Failure::Integrity)
        );
    }

    // Restoring child_expected but injecting a row into a synthesized host table fails Integrity.
    rewrite_manifest_triggers(&child_dest, child_expected);
    {
        let core = Connection::open_with_flags(
            child_dest.join("core.db"),
            OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
        .unwrap();
        core.execute(
            "INSERT INTO deleted_subjects(issuer, subject, deleted_at) VALUES(?1, 'other', 1)",
            [ISSUER],
        )
        .unwrap();
        core.close().unwrap();
    }
    rewrite_manifest_and_plan_for_db(&child_dest, "core.db", |_| {});
    assert_eq!(
        verify(
            &VerifyRequest {
                snapshot_dir: &child_dest,
                binding,
                secrets: &secrets,
                expected_checkpoint: Some(&child_cap.checkpoint),
                expected_kind: Some(BatchKind::Baseline),
                expected_prior: Some(None),
                expected_plan_digest: None,
                source_scope: Some(SourceScope::SubAccount),
            },
            |_, _, _| Ok(()),
        )
        .err(),
        Some(Failure::Integrity)
    );
}
