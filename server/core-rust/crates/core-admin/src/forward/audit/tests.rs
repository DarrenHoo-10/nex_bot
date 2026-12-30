use super::{
    AuditScope, AuditSummary,
    shadow::{validate_inputs, verify_shadow_parts},
    source::verify_offline_snapshot,
};
use crate::{
    forward::{
        Checkpoint, Source, Watermark, progress,
        snapshot::{
            ForgetJournalMeta, MANIFEST_FILENAME, MANIFEST_VERSION, SnapshotFileMeta,
            SnapshotManifest,
        },
        wire::{self, Failure},
    },
    import::Secrets,
};
use ring::digest::{SHA256, digest};
use std::{fmt::Write as _, fs, path::PathBuf};
use uuid::Uuid;

fn hex_of(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn binding() -> wire::Binding {
    wire::Binding {
        workspace_key: "a".repeat(64),
        generation: "1".repeat(32),
        target_wid: Uuid::from_u128(11),
        cut_id: Uuid::from_u128(22),
        cut_epoch: 1,
    }
}

fn checkpoint(core_seq: i64, runtime_seq: i64) -> Checkpoint {
    Checkpoint {
        core: Watermark {
            source: Source::Core,
            workspace_key: "a".repeat(64),
            generation: "1".repeat(32),
            schema_version: 5,
            seq: core_seq,
        },
        runtime: Watermark {
            source: Source::Runtime,
            workspace_key: "a".repeat(64),
            generation: "1".repeat(32),
            schema_version: 3,
            seq: runtime_seq,
        },
    }
}

fn block(
    projection: &str,
    part: i64,
    rows: i64,
    digest_char: char,
    ciphertext: &str,
) -> wire::Block {
    wire::Block {
        projection: projection.to_owned(),
        part,
        rows,
        digest: digest_char.to_string().repeat(64),
        ciphertext: ciphertext.to_owned(),
    }
}

fn make_proof(batch: &wire::Batch, expected_version: Option<i64>) -> progress::TargetCommitProof {
    progress::TargetCommitProof {
        workspace_key: batch.binding.workspace_key.clone(),
        generation: batch.binding.generation.clone(),
        target_wid: batch.binding.target_wid,
        batch_id: batch.id().expect("batch id"),
        target_checkpoint: batch.checkpoint.clone(),
        payload_digest: batch.payload_digest.clone(),
        target_commit_receipt: "f".repeat(64),
        committed_at_ms: 1_700_000_000_000,
        expected_version,
    }
}

#[test]
fn shadow_reconciliation_accepts_randomized_ciphertext_empty_projection_and_incremental_full_audit()
{
    let b = binding();
    let expected_blocks = vec![
        block("app.bots", 0, 2, '1', "ct-recomputed-nonce-1"),
        block("app.bots", 1, 1, '2', "ct-recomputed-nonce-2"),
        block("app.empty_table", 0, 0, '3', "ct-recomputed-empty"),
    ];
    let pg_blocks = vec![
        block("app.bots", 0, 2, '1', "ct-pg-different-nonce-a"),
        block("app.bots", 1, 1, '2', "ct-pg-different-nonce-b"),
        block("app.empty_table", 0, 0, '3', "ct-pg-different-nonce-c"),
    ];
    let full_digest = wire::payload_digest(&expected_blocks).expect("full digest");

    // Baseline batch: full digest equals batch.payload_digest, proof carries local expected_version.
    let baseline = wire::Batch {
        binding: b.clone(),
        base: None,
        checkpoint: checkpoint(10, 4),
        payload_digest: full_digest.clone(),
    };
    let caller_proof = make_proof(&baseline, Some(3));
    let pg_proof = make_proof(&baseline, None);
    let batch_id = validate_inputs(&baseline, &caller_proof).expect("valid inputs");
    let expected_image = wire::Image {
        batch: baseline.clone(),
        blocks: expected_blocks,
    };

    let report = verify_shadow_parts(
        &baseline,
        &caller_proof,
        &batch_id,
        &expected_image,
        &baseline,
        &pg_proof,
        &pg_blocks,
        |_, _| Ok(()),
    )
    .expect("baseline shadow audit succeeds");
    assert_eq!(report.full_projection_digest, full_digest);
    assert_eq!(report.projections_verified, 2);
    assert_eq!(report.empty_projections_verified, 1);
    assert_eq!(report.blocks_verified, 3);
    assert_eq!(report.total_rows, 3);

    // Incremental batch: batch.payload_digest covers only changed projection, while full audit compares all projections.
    let delta_only = vec![block("app.bots", 0, 2, '1', "ct-delta-nonce")];
    let delta_digest = wire::payload_digest(&delta_only).expect("delta digest");
    let incremental = wire::Batch {
        binding: b,
        base: Some(checkpoint(9, 4)),
        checkpoint: checkpoint(10, 4),
        payload_digest: delta_digest,
    };
    let inc_proof = make_proof(&incremental, None);
    let inc_id = validate_inputs(&incremental, &inc_proof).expect("valid incremental");
    let inc_expected = wire::Image {
        batch: wire::Batch {
            payload_digest: full_digest.clone(),
            ..incremental.clone()
        },
        blocks: expected_image.blocks,
    };
    let inc_report = verify_shadow_parts(
        &incremental,
        &inc_proof,
        &inc_id,
        &inc_expected,
        &incremental,
        &inc_proof,
        &pg_blocks,
        |_, _| Ok(()),
    )
    .expect("incremental full shadow audit succeeds");
    assert_eq!(inc_report.full_projection_digest, full_digest);

    // Summary type explicitly forbids app activation and OSS verification claims.
    let summary = AuditSummary {
        scope: AuditScope::ShadowOnly,
        app_activation_permitted: false,
        oss_entities_verified: false,
        batch_id: inc_id,
        target_commit_receipt: inc_proof.target_commit_receipt.clone(),
        committed_at_ms: inc_proof.committed_at_ms,
        full_projection_digest: inc_report.full_projection_digest,
        core_schema_version: 5,
        runtime_schema_version: 3,
        legacy_schema_version: 1,
        core_seq: 10,
        runtime_seq: 4,
        checked_tables: 10,
        sequences_checked: 0,
        attachment_refs_checked: 0,
        ciphertexts_checked: 0,
        projections_verified: inc_report.projections_verified,
        empty_projections_verified: inc_report.empty_projections_verified,
        blocks_verified: inc_report.blocks_verified,
        total_rows: inc_report.total_rows,
        total_ciphertext_bytes: inc_report.total_ciphertext_bytes,
    };
    assert_eq!(summary.scope, AuditScope::ShadowOnly);
    assert!(!summary.app_activation_permitted);
    assert!(!summary.oss_entities_verified);

    let mut store = progress::ProgressStore::open_in_memory().unwrap();
    let mut state = store
        .init_stream(&progress::InitStreamRequest {
            workspace_key: inc_proof.workspace_key.clone(),
            generation: inc_proof.generation.clone(),
            target_wid: inc_proof.target_wid,
            now_ms: 1000,
        })
        .unwrap();
    assert!(summary.ack_line(&incremental, &inc_proof, &state).is_err());
    state.status = progress::SyncStatus::Ready;
    state.baseline_confirmed = true;
    state.last_confirmed_batch_id = Some(inc_proof.batch_id.clone());
    state.last_confirmed_at_ms = Some(inc_proof.committed_at_ms);
    state.confirmed_checkpoint = Some(progress::CheckpointSummary {
        core_schema_version: 5,
        runtime_schema_version: 3,
        core_seq: 10,
        runtime_seq: 4,
    });
    let line = summary.ack_line(&incremental, &inc_proof, &state).unwrap();
    assert_eq!(line.split_ascii_whitespace().count(), 11);
    assert!(line.ends_with(" 5 10 3 4\n"));
    state.status = progress::SyncStatus::Paused;
    assert!(summary.ack_line(&incremental, &inc_proof, &state).is_err());
    state.status = progress::SyncStatus::Ready;
    state.confirmed_checkpoint.as_mut().unwrap().runtime_seq -= 1;
    assert!(summary.ack_line(&incremental, &inc_proof, &state).is_err());
}

#[test]
fn shadow_reconciliation_rejects_binding_receipt_digest_count_and_auth_mismatches() {
    let b = binding();
    let expected_blocks = vec![
        block("app.bots", 0, 1, '1', "ct-1"),
        block("app.empty", 0, 0, '2', "ct-2"),
    ];
    let full_digest = wire::payload_digest(&expected_blocks).expect("digest");
    let batch = wire::Batch {
        binding: b,
        base: None,
        checkpoint: checkpoint(2, 1),
        payload_digest: full_digest,
    };
    let proof = make_proof(&batch, None);
    let batch_id = validate_inputs(&batch, &proof).expect("valid");
    let expected_image = wire::Image {
        batch: batch.clone(),
        blocks: expected_blocks,
    };

    // 1. Receipt mismatch.
    let mut bad_receipt = proof.clone();
    bad_receipt.target_commit_receipt = "e".repeat(64);
    assert_eq!(
        verify_shadow_parts(
            &batch,
            &proof,
            &batch_id,
            &expected_image,
            &batch,
            &bad_receipt,
            &expected_image.blocks,
            |_, _| Ok(()),
        ),
        Err(Failure::Conflict)
    );

    // 2. Missing block / count mismatch.
    assert_eq!(
        verify_shadow_parts(
            &batch,
            &proof,
            &batch_id,
            &expected_image,
            &batch,
            &proof,
            &expected_image.blocks[..1],
            |_, _| Ok(()),
        ),
        Err(Failure::Integrity)
    );

    // 3. Block digest tampered.
    let tampered = vec![
        block("app.bots", 0, 1, '9', "ct-1"),
        block("app.empty", 0, 0, '2', "ct-2"),
    ];
    assert_eq!(
        verify_shadow_parts(
            &batch,
            &proof,
            &batch_id,
            &expected_image,
            &batch,
            &proof,
            &tampered,
            |_, _| Ok(()),
        ),
        Err(Failure::Integrity)
    );

    // 4. Per-block cryptographic authentication fails even when metadata digests match.
    assert_eq!(
        verify_shadow_parts(
            &batch,
            &proof,
            &batch_id,
            &expected_image,
            &batch,
            &proof,
            &expected_image.blocks,
            |_, blk| {
                if blk.projection == "app.empty" {
                    Err(Failure::Integrity)
                } else {
                    Ok(())
                }
            },
        ),
        Err(Failure::Integrity)
    );

    // 5. Batch binding mismatch on PG view.
    let mut wrong_batch = batch.clone();
    wrong_batch.binding.cut_epoch += 1;
    assert_eq!(
        verify_shadow_parts(
            &batch,
            &proof,
            &batch_id,
            &expected_image,
            &wrong_batch,
            &proof,
            &expected_image.blocks,
            |_, _| Ok(()),
        ),
        Err(Failure::Binding)
    );
}

#[test]
fn offline_snapshot_rejects_tampered_manifest_and_wal_sidecar() {
    let dir: PathBuf = std::env::temp_dir().join(format!("nex-audit-test-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).expect("create temp dir");
    let core_bytes = b"not-a-valid-sqlite-yet";
    let runtime_bytes = b"runtime-bytes";
    fs::write(dir.join("core.db"), core_bytes).expect("write core");
    fs::write(dir.join("runtime.db"), runtime_bytes).expect("write runtime");

    let cp = checkpoint(1, 1);
    let manifest = SnapshotManifest {
        version: MANIFEST_VERSION,
        kind: "forward_sqlite_snapshot".to_owned(),
        workspace_key: "a".repeat(64),
        generation: "1".repeat(32),
        captured_at_ms: 1_700_000_000_000,
        checkpoint: cp.clone(),
        core_file: SnapshotFileMeta {
            filename: "core.db".to_owned(),
            bytes: core_bytes.len() as u64,
            sha256: hex_of(digest(&SHA256, core_bytes).as_ref()),
            stripped_cdc_tables: vec![],
            stripped_cdc_triggers: 0,
        },
        runtime_file: SnapshotFileMeta {
            filename: "runtime.db".to_owned(),
            bytes: runtime_bytes.len() as u64,
            sha256: hex_of(digest(&SHA256, runtime_bytes).as_ref()),
            stripped_cdc_tables: vec![],
            stripped_cdc_triggers: 0,
        },
        forget_journal: ForgetJournalMeta {
            present: false,
            sha256: None,
        },
    };
    fs::write(
        dir.join(MANIFEST_FILENAME),
        serde_json::to_vec(&manifest).expect("json"),
    )
    .expect("write manifest");

    let batch = wire::Batch {
        binding: binding(),
        base: None,
        checkpoint: cp,
        payload_digest: "c".repeat(64),
    };
    let secrets = Secrets::from_root(&[7u8; 32], None).expect("secrets");

    // 1. WAL sidecar must be rejected immediately as Integrity.
    fs::write(dir.join("core.db-wal"), b"stale-wal").expect("write wal");
    assert_eq!(
        verify_offline_snapshot(&dir, &batch, &secrets),
        Err(Failure::Integrity)
    );
    fs::remove_file(dir.join("core.db-wal")).expect("remove wal");

    // 2. Wrong workspace binding must be rejected as Binding.
    let mut wrong = batch.clone();
    wrong.binding.workspace_key = "b".repeat(64);
    wrong.checkpoint.core.workspace_key = "b".repeat(64);
    wrong.checkpoint.runtime.workspace_key = "b".repeat(64);
    assert_eq!(
        verify_offline_snapshot(&dir, &wrong, &secrets),
        Err(Failure::Binding)
    );

    // 3. Tampered core.db file digest must be rejected as Integrity.
    fs::write(dir.join("core.db"), b"tampered-core-bytes-123").expect("tamper core");
    assert_eq!(
        verify_offline_snapshot(&dir, &batch, &secrets),
        Err(Failure::Integrity)
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn subaccount_incremental_user_sessions_u_sync_events_i_d_hot_tables_and_live_running_usage() {
    use crate::forward::{
        SourceScope, baseline,
        catalog::{Catalog, MAX_LEGACY_SCHEMA_VERSION, SourceTableKind},
        host_tables,
        progress::BatchKind,
        project,
        reader::ConsumeOptions,
    };
    use core_domain::{legacy_crypto::WorkspaceCipher, site::config::ISSUER};
    use rusqlite::Connection;
    use std::{
        collections::{BTreeMap, BTreeSet},
        time::{SystemTime, UNIX_EPOCH},
    };

    fn quote(name: &str) -> String {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
    fn create_dir(path: &std::path::Path) {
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
    fn install_cdc(conn: &Connection, source: Source, wk: &str, gen_id: &str) {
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
        let tables: Vec<String> = conn
            .prepare(
                "SELECT name FROM pragma_table_list
                 WHERE schema='main' AND type='table'
                   AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
                   AND name NOT GLOB '__nex_cdc_*'
                 ORDER BY name",
            )
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        for table in &tables {
            let q = quote(table);
            conn.execute_batch(&format!(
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
            ))
            .unwrap();
        }
        let sv: i64 = conn
            .query_row("PRAGMA main.schema_version", [], |r| r.get(0))
            .unwrap();
        conn.execute(
            "INSERT INTO main.__nex_cdc_meta(id,version,source,workspace_key,generation,schema_version,head,floor,max_events,state)
             VALUES(1,1,?1,?2,?3,?4,0,0,10000,'active')",
            rusqlite::params![source.name(), wk, gen_id, sv],
        )
        .unwrap();
    }

    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap_or_else(|_| std::env::temp_dir())
        .join(format!("nex-audit-subacct-inc-{}", Uuid::new_v4()));
    create_dir(&root);
    let accounts_dir = root.join("account-workspaces");
    create_dir(&accounts_dir);

    let subject = "04d734a6-repro-subject";
    let wk = progress::derive_workspace_key(ISSUER, subject).unwrap();
    let gen_id = "abcdef0123456789abcdef0123456789".to_owned();
    let ws = accounts_dir.join(&wk);
    create_dir(&ws);

    let vault_root = [23u8; 32];
    let shadow_key = [31u8; 32];
    let secrets = Secrets::from_root(&vault_root, Some(&wk)).unwrap();
    let cipher = WorkspaceCipher::from_root(&vault_root, Some(&wk)).unwrap();
    let b = wire::Binding {
        workspace_key: wk.clone(),
        generation: gen_id.clone(),
        target_wid: Uuid::new_v4(),
        cut_id: Uuid::new_v4(),
        cut_epoch: 1,
    };

    let catalog = Catalog::production().unwrap();
    {
        let core = Connection::open(ws.join("core.db")).unwrap();
        core.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
        for entry in catalog.entries(Source::Core) {
            if host_tables::host_only(entry.table) {
                continue;
            }
            match entry.expected_kind {
                SourceTableKind::Shadow => continue,
                SourceTableKind::Virtual => {
                    core.execute_batch(&format!(
                        "CREATE VIRTUAL TABLE {} USING fts5(content);",
                        quote(entry.table)
                    ))
                    .unwrap();
                }
                SourceTableKind::Table | SourceTableKind::CdcInternal => {
                    if entry.table == "schema_migrations" {
                        core.execute_batch(&format!(
                            "CREATE TABLE \"schema_migrations\"(version INTEGER PRIMARY KEY);
                             INSERT INTO \"schema_migrations\" VALUES({MAX_LEGACY_SCHEMA_VERSION});"
                        ))
                        .unwrap();
                        continue;
                    }
                    if entry.table == "sync_events" {
                        core.execute_batch(
                            "CREATE TABLE \"sync_events\"(seq INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, created_at INTEGER NOT NULL) STRICT;",
                        )
                        .unwrap();
                        continue;
                    }
                    let cols = entry
                        .expected_columns
                        .iter()
                        .map(|c| quote(c))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let sql = if entry.keys == ["rowid"] {
                        format!("CREATE TABLE {}({cols});", quote(entry.table))
                    } else {
                        let pks = entry
                            .keys
                            .iter()
                            .map(|k| quote(k))
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!(
                            "CREATE TABLE {}({cols}, PRIMARY KEY({pks}));",
                            quote(entry.table)
                        )
                    };
                    core.execute_batch(&sql).unwrap();
                }
            }
        }
        core.execute(
            "INSERT INTO users(id, display_name, status, created_at, version, nickname, email)
             VALUES('local-owner', 'Owner', 'active', 1000, 1, NULL, NULL)",
            [],
        )
        .unwrap();
        core.execute(
            "INSERT INTO workspaces(id, core_id, singleton, owner_user_id, name, status, created_at, version)
             VALUES('personal', 'core-sub', 1, 'local-owner', 'Personal', 'active', 1000, 1)",
            [],
        )
        .unwrap();
        core.execute(
            "INSERT INTO memberships(workspace_id, user_id, status, created_at, version)
             VALUES('personal', 'local-owner', 'active', 1000, 1)",
            [],
        )
        .unwrap();
        core.execute(
            "INSERT INTO external_identities(id, user_id, protocol, issuer, subject, status, created_at, revoked_at)
             VALUES('ext-1', 'local-owner', 'native-v1', ?1, ?2, 'active', 1000, NULL)",
            rusqlite::params![ISSUER, subject],
        )
        .unwrap();
        core.execute(
            "INSERT INTO identity_provider(id, type, base_url, display_name, external_identity_id, connected, version)
             VALUES(1, 'nex-user', ?1, 'Nex', 'ext-1', 1, 1)",
            [ISSUER],
        )
        .unwrap();
        core.execute(
            "INSERT INTO sync_state(id, privacy_epoch) VALUES(1, 0)",
            [],
        )
        .unwrap();
        core.execute(
            "INSERT INTO user_sessions(id, workspace_id, user_id, token_hash, protocol, external_identity_id, upstream_session_ref, revocation_mode, status_checked_at, created_at, expires_at, revoked_at, version)
             VALUES('sess-1', 'personal', 'local-owner', '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef', 'native-v1', 'ext-1', NULL, 'remote', 1000, 1000, 9999999999, NULL, 1)",
            [],
        )
        .unwrap();
        install_cdc(&core, Source::Core, &wk, &gen_id);
        // Seed 7 baseline CDC events matching 04d734a6 confirmed_core_seq = 7.
        for i in 1..=7 {
            core.execute(
                "INSERT INTO sync_events(kind, created_at) VALUES('state', ?1)",
                [1000 + i],
            )
            .unwrap();
        }
        core.close().unwrap();

        let runtime = Connection::open(ws.join("runtime.db")).unwrap();
        runtime.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
        for entry in catalog.entries(Source::Runtime) {
            let cols = entry
                .expected_columns
                .iter()
                .map(|c| quote(c))
                .collect::<Vec<_>>()
                .join(", ");
            let pks = entry
                .keys
                .iter()
                .map(|k| quote(k))
                .collect::<Vec<_>>()
                .join(", ");
            runtime
                .execute_batch(&format!(
                    "CREATE TABLE {}({cols}, PRIMARY KEY({pks}));",
                    quote(entry.table)
                ))
                .unwrap();
        }
        install_cdc(&runtime, Source::Runtime, &wk, &gen_id);
        runtime.close().unwrap();
    }

    // Helper: simulated PG control.forward_block store keyed by projection name.
    let mut pg_blocks_by_proj: BTreeMap<String, Vec<wire::Block>> = BTreeMap::new();
    let apply_blocks =
        |store: &mut BTreeMap<String, Vec<wire::Block>>, blocks: Vec<wire::Block>| {
            let mut incoming: BTreeMap<String, Vec<wire::Block>> = BTreeMap::new();
            for blk in blocks {
                incoming.entry(blk.projection.clone()).or_default().push(blk);
            }
            for (proj, blks) in incoming {
                store.insert(proj, blks);
            }
        };
    let flatten_pg = |store: &BTreeMap<String, Vec<wire::Block>>| -> Vec<wire::Block> {
        store
            .values()
            .flat_map(|v| {
                v.iter().map(|blk| wire::Block {
                    projection: blk.projection.clone(),
                    part: blk.part,
                    rows: blk.rows,
                    digest: blk.digest.clone(),
                    ciphertext: blk.ciphertext.clone(),
                })
            })
            .collect()
    };

    // 1. Baseline at core_seq = 7.
    let base_dir = root.join("snap-base");
    let baseline::CaptureOutcome::Captured(base_cap) = baseline::capture(
        &baseline::CaptureRequest {
            workspace_dir: &ws,
            destination: &base_dir,
            binding: b.clone(),
            prior: None,
            consume_options: ConsumeOptions::default(),
            observed_at_ms: Some(1_700_000_001_000),
        },
        |_, _, _| Ok(()),
    )
    .expect("baseline capture") else {
        panic!("expected baseline");
    };
    assert_eq!(base_cap.checkpoint.core.seq, 7);
    let mut base_batch = wire::Batch {
        binding: b.clone(),
        base: None,
        checkpoint: base_cap.checkpoint.clone(),
        payload_digest: String::new(),
    };
    let base_blocks =
        project::project(&base_dir, &base_batch, None, &secrets, &shadow_key).expect("base project");
    base_batch.payload_digest = wire::payload_digest(&base_blocks).unwrap();
    apply_blocks(&mut pg_blocks_by_proj, base_blocks);
    verify_offline_snapshot(&base_dir, &base_batch, &secrets).expect("base offline audit");
    let base_proof = make_proof(&base_batch, None);
    let base_id = validate_inputs(&base_batch, &base_proof).unwrap();
    let base_expected = wire::Image {
        batch: base_batch.clone(),
        blocks: project::project(&base_dir, &base_batch, None, &secrets, &shadow_key).unwrap(),
    };
    let base_pg = flatten_pg(&pg_blocks_by_proj);
    verify_shadow_parts(
        &base_batch,
        &base_proof,
        &base_id,
        &base_expected,
        &base_batch,
        &base_proof,
        &base_pg,
        |binding, blk| project::verify_block(binding, blk, &shadow_key),
    )
    .expect("base shadow audit");

    // 2. Exact 04d734a6 incremental events seq 8..10:
    //    (8, 'user_sessions', 'U'), (9, 'sync_events', 'I'), (10, 'sync_events', 'D').
    {
        let core = Connection::open(ws.join("core.db")).unwrap();
        core.execute(
            "UPDATE user_sessions SET status_checked_at = 2000, version = version + 1 WHERE id = 'sess-1'",
            [],
        )
        .unwrap();
        core.execute(
            "INSERT INTO sync_events(kind, created_at) VALUES('state', 2001)",
            [],
        )
        .unwrap();
        let inserted_seq = core.last_insert_rowid();
        core.execute("DELETE FROM sync_events WHERE seq = ?1", [inserted_seq])
            .unwrap();
        let events: Vec<(i64, String, String)> = core
            .prepare("SELECT seq, table_name, op FROM __nex_cdc_events WHERE seq > 7 ORDER BY seq")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            events,
            vec![
                (8, "user_sessions".into(), "U".into()),
                (9, "sync_events".into(), "I".into()),
                (10, "sync_events".into(), "D".into()),
            ]
        );
        core.close().unwrap();
    }

    let inc1_dir = root.join("snap-inc-1");
    let baseline::CaptureOutcome::Captured(inc1_cap) = baseline::capture(
        &baseline::CaptureRequest {
            workspace_dir: &ws,
            destination: &inc1_dir,
            binding: b.clone(),
            prior: Some(&base_cap.checkpoint),
            consume_options: ConsumeOptions::default(),
            observed_at_ms: Some(1_700_000_002_000),
        },
        |_, _, _| Ok(()),
    )
    .expect("inc1 capture") else {
        panic!("expected inc1");
    };
    assert_eq!(inc1_cap.checkpoint.core.seq, 10);
    let verified_inc1 = baseline::recover_for_scope(
        &inc1_dir,
        b.clone(),
        &secrets,
        BatchKind::Incremental,
        Some(&base_cap.checkpoint),
        &inc1_cap.checkpoint,
        Some(&inc1_cap.plan.plan_digest),
        SourceScope::SubAccount,
        |_, _, _| Ok(()),
    )
    .expect("inc1 recover");
    let dirty1: BTreeSet<String> = [Source::Core, Source::Runtime]
        .into_iter()
        .flat_map(|s| verified_inc1.changed_tables().tables(s))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        dirty1,
        BTreeSet::from(["sync_events".to_owned(), "user_sessions".to_owned()])
    );
    let mut inc1_batch = wire::Batch {
        binding: b.clone(),
        base: Some(base_cap.checkpoint.clone()),
        checkpoint: inc1_cap.checkpoint.clone(),
        payload_digest: String::new(),
    };
    let inc1_blocks =
        project::project(&inc1_dir, &inc1_batch, Some(&dirty1), &secrets, &shadow_key)
            .expect("inc1 project");
    assert!(inc1_blocks.iter().any(|blk| blk.projection == "app.sync_event"));
    assert!(inc1_blocks.iter().any(|blk| blk.projection == "app.user_sessions"));
    assert!(inc1_blocks.iter().any(|blk| blk.projection == "control.user_sessions"));
    assert!(inc1_blocks.iter().any(|blk| blk.projection == "forward.sequences"));
    inc1_batch.payload_digest = wire::payload_digest(&inc1_blocks).unwrap();
    verified_inc1.close().unwrap();

    apply_blocks(&mut pg_blocks_by_proj, inc1_blocks);
    verify_offline_snapshot(&inc1_dir, &inc1_batch, &secrets).expect("inc1 offline audit");
    let inc1_proof = make_proof(&inc1_batch, None);
    let inc1_id = validate_inputs(&inc1_batch, &inc1_proof).unwrap();
    let inc1_expected = wire::Image {
        batch: inc1_batch.clone(),
        blocks: project::project(&inc1_dir, &inc1_batch, None, &secrets, &shadow_key).unwrap(),
    };
    let inc1_pg = flatten_pg(&pg_blocks_by_proj);
    verify_shadow_parts(
        &inc1_batch,
        &inc1_proof,
        &inc1_id,
        &inc1_expected,
        &inc1_batch,
        &inc1_proof,
        &inc1_pg,
        |binding, blk| project::verify_block(binding, blk, &shadow_key),
    )
    .expect("inc1 full shadow audit must pass after user_sessions U + sync_events I+D");

    // 3. Hot tables same-batch I+D / U+D (todos, agent_messages, cli_agent_items, assistant_memories).
    {
        let core = Connection::open(ws.join("core.db")).unwrap();
        let enc_body = cipher.encrypt("ephemeral-cli-item").unwrap();
        core.execute(
            "INSERT INTO todos(id, workspace_id, owner_user_id, title, description, bot_id, due_date, priority, status, steps_json, task_id, version, created_at, updated_at, deleted_at, undated)
             VALUES('todo-tmp', 'personal', 'local-owner', 'Tmp', '', NULL, '', '普通', 'todo', '[]', NULL, 1, 3000, 3000, NULL, 1)",
            [],
        )
        .unwrap();
        core.execute(
            "UPDATE todos SET title = 'Tmp2', version = 2, updated_at = 3001 WHERE id = 'todo-tmp'",
            [],
        )
        .unwrap();
        core.execute("DELETE FROM todos WHERE id = 'todo-tmp'", [])
            .unwrap();
        core.execute(
            "INSERT INTO agent_messages(id, bot_id, workspace_id, owner_user_id, seq, role, kind, sender_bot_id, task_id, content, source_key, created_at, conversation_id, deleted_at)
             VALUES('msg-tmp', 'bot-1', 'personal', 'local-owner', 1, 'user', 'message', NULL, NULL, 'hi', 'src-1', 3002, 'conv-1', NULL)",
            [],
        )
        .unwrap();
        core.execute("DELETE FROM agent_messages WHERE id = 'msg-tmp'", [])
            .unwrap();
        core.execute(
            "INSERT INTO cli_agent_items(session_key, item_id, ts, body, seq, epoch)
             VALUES('dev:1', 'item-1', 3003, ?1, 1, 1)",
            [&enc_body],
        )
        .unwrap();
        core.execute(
            "DELETE FROM cli_agent_items WHERE session_key = 'dev:1' AND item_id = 'item-1'",
            [],
        )
        .unwrap();
        core.execute(
            "INSERT INTO assistant_memories(id, bot_id, kind, title, content, refs_json, version, status, created_at, updated_at, asserted_by, about, sensitivity)
             VALUES('mem-tmp', 'bot-1', 'fact', 'k1', 'v1', '[]', 1, 'active', 3004, 3004, NULL, NULL, 'normal')",
            [],
        )
        .unwrap();
        core.execute(
            "UPDATE assistant_memories SET content = 'v2', version = 2, updated_at = 3005 WHERE id = 'mem-tmp'",
            [],
        )
        .unwrap();
        core.execute("DELETE FROM assistant_memories WHERE id = 'mem-tmp'", [])
            .unwrap();
        core.close().unwrap();
    }

    let inc2_dir = root.join("snap-inc-2");
    let baseline::CaptureOutcome::Captured(inc2_cap) = baseline::capture(
        &baseline::CaptureRequest {
            workspace_dir: &ws,
            destination: &inc2_dir,
            binding: b.clone(),
            prior: Some(&inc1_cap.checkpoint),
            consume_options: ConsumeOptions::default(),
            observed_at_ms: Some(1_700_000_003_000),
        },
        |_, _, _| Ok(()),
    )
    .expect("inc2 capture") else {
        panic!("expected inc2");
    };
    let verified_inc2 = baseline::recover_for_scope(
        &inc2_dir,
        b.clone(),
        &secrets,
        BatchKind::Incremental,
        Some(&inc1_cap.checkpoint),
        &inc2_cap.checkpoint,
        Some(&inc2_cap.plan.plan_digest),
        SourceScope::SubAccount,
        |_, _, _| Ok(()),
    )
    .expect("inc2 recover");
    let dirty2: BTreeSet<String> = [Source::Core, Source::Runtime]
        .into_iter()
        .flat_map(|s| verified_inc2.changed_tables().tables(s))
        .map(str::to_owned)
        .collect();
    let mut inc2_batch = wire::Batch {
        binding: b.clone(),
        base: Some(inc1_cap.checkpoint.clone()),
        checkpoint: inc2_cap.checkpoint.clone(),
        payload_digest: String::new(),
    };
    let inc2_blocks =
        project::project(&inc2_dir, &inc2_batch, Some(&dirty2), &secrets, &shadow_key)
            .expect("inc2 project");
    inc2_batch.payload_digest = wire::payload_digest(&inc2_blocks).unwrap();
    verified_inc2.close().unwrap();
    apply_blocks(&mut pg_blocks_by_proj, inc2_blocks);
    verify_offline_snapshot(&inc2_dir, &inc2_batch, &secrets).expect("inc2 offline audit");
    let inc2_proof = make_proof(&inc2_batch, None);
    let inc2_id = validate_inputs(&inc2_batch, &inc2_proof).unwrap();
    let inc2_expected = wire::Image {
        batch: inc2_batch.clone(),
        blocks: project::project(&inc2_dir, &inc2_batch, None, &secrets, &shadow_key).unwrap(),
    };
    let inc2_pg = flatten_pg(&pg_blocks_by_proj);
    verify_shadow_parts(
        &inc2_batch,
        &inc2_proof,
        &inc2_id,
        &inc2_expected,
        &inc2_batch,
        &inc2_proof,
        &inc2_pg,
        |binding, blk| project::verify_block(binding, blk, &shadow_key),
    )
    .expect("inc2 full shadow audit must pass after hot-table I+D / U+D");

    // 4. Live in-flight `assistant_usage` (`status='running'`, fresh <24h) returns retryable
    //    `Failure::Busy` instead of fatal `Failure::Integrity` -> `needs_rebuild`; once settled,
    //    incremental capture + projection + audit succeeds cleanly.
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    {
        let core = Connection::open(ws.join("core.db")).unwrap();
        core.execute(
            "INSERT INTO assistant_usage(id, bot_id, task_id, purpose, model, status, reserved_tokens, input_tokens, cache_read, cache_write, output_tokens, created_at, finished_at, conversation_id)
             VALUES('usage-live', 'bot-1', NULL, 'answer', 'mock', 'running', 100, 0, 0, 0, 0, ?1, NULL, NULL)",
            [now_ms],
        )
        .unwrap();
        core.close().unwrap();
    }
    let blocked_dir = root.join("snap-inc-busy");
    assert_eq!(
        baseline::capture(
            &baseline::CaptureRequest {
                workspace_dir: &ws,
                destination: &blocked_dir,
                binding: b.clone(),
                prior: Some(&inc2_cap.checkpoint),
                consume_options: ConsumeOptions::default(),
                observed_at_ms: Some(now_ms),
            },
            |_, _, _| Ok(()),
        )
        .err(),
        Some(Failure::Busy)
    );
    assert!(!blocked_dir.exists());

    // Also verify the project-level guard directly: if a snapshot already contains a live
    // in-flight `assistant_usage` (`status='running'`, <24h), `project::project` classifies it
    // as retryable `Failure::Busy` instead of fatal `Failure::Integrity` (e.g. during full audit).
    {
        let live_proj_snap = root.join("snap-live-running");
        let live_cp = crate::forward::snapshot::capture(&ws, &live_proj_snap, &b.workspace_key)
            .expect("raw snapshot capture while assistant_usage is running");
        let live_batch = wire::Batch {
            binding: b.clone(),
            base: Some(inc2_cap.checkpoint.clone()),
            checkpoint: live_cp,
            payload_digest: String::new(),
        };
        assert_eq!(
            project::project(&live_proj_snap, &live_batch, None, &secrets, &shadow_key).err(),
            Some(Failure::Busy)
        );
    }

    // Once the live model turn finishes, capture + incremental projection + full audit passes.
    {
        let core = Connection::open(ws.join("core.db")).unwrap();
        core.execute(
            "UPDATE assistant_usage SET status = 'succeeded', input_tokens = 12, output_tokens = 8, finished_at = ?1 WHERE id = 'usage-live'",
            [now_ms + 500],
        )
        .unwrap();
        core.close().unwrap();
    }
    let inc3_dir = root.join("snap-inc-3");
    let baseline::CaptureOutcome::Captured(inc3_cap) = baseline::capture(
        &baseline::CaptureRequest {
            workspace_dir: &ws,
            destination: &inc3_dir,
            binding: b.clone(),
            prior: Some(&inc2_cap.checkpoint),
            consume_options: ConsumeOptions::default(),
            observed_at_ms: Some(now_ms + 600),
        },
        |_, _, _| Ok(()),
    )
    .expect("inc3 capture after running usage settled") else {
        panic!("expected inc3");
    };
    let verified_inc3 = baseline::recover_for_scope(
        &inc3_dir,
        b.clone(),
        &secrets,
        BatchKind::Incremental,
        Some(&inc2_cap.checkpoint),
        &inc3_cap.checkpoint,
        Some(&inc3_cap.plan.plan_digest),
        SourceScope::SubAccount,
        |_, _, _| Ok(()),
    )
    .expect("inc3 recover");
    let dirty3: BTreeSet<String> = [Source::Core, Source::Runtime]
        .into_iter()
        .flat_map(|s| verified_inc3.changed_tables().tables(s))
        .map(str::to_owned)
        .collect();
    let mut inc3_batch = wire::Batch {
        binding: b,
        base: Some(inc2_cap.checkpoint),
        checkpoint: inc3_cap.checkpoint,
        payload_digest: String::new(),
    };
    let inc3_blocks =
        project::project(&inc3_dir, &inc3_batch, Some(&dirty3), &secrets, &shadow_key)
            .expect("inc3 project");
    inc3_batch.payload_digest = wire::payload_digest(&inc3_blocks).unwrap();
    verified_inc3.close().unwrap();
    apply_blocks(&mut pg_blocks_by_proj, inc3_blocks);
    verify_offline_snapshot(&inc3_dir, &inc3_batch, &secrets).expect("inc3 offline audit");
    let inc3_proof = make_proof(&inc3_batch, None);
    let inc3_id = validate_inputs(&inc3_batch, &inc3_proof).unwrap();
    let inc3_expected = wire::Image {
        batch: inc3_batch.clone(),
        blocks: project::project(&inc3_dir, &inc3_batch, None, &secrets, &shadow_key).unwrap(),
    };
    let inc3_pg = flatten_pg(&pg_blocks_by_proj);
    verify_shadow_parts(
        &inc3_batch,
        &inc3_proof,
        &inc3_id,
        &inc3_expected,
        &inc3_batch,
        &inc3_proof,
        &inc3_pg,
        |binding, blk| project::verify_block(binding, blk, &shadow_key),
    )
    .expect("inc3 full shadow audit must pass");

    let _ = fs::remove_dir_all(&root);
}
