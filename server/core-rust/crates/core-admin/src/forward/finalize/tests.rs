use super::*;
use crate::forward::{
    Source, Watermark,
    audit::AuditScope,
    baseline::{self, CaptureOutcome, CaptureRequest},
    catalog::{Catalog, MAX_LEGACY_SCHEMA_VERSION, SourceTableKind},
    progress::{self, BatchKind},
    reader::ConsumeOptions,
    snapshot::FORGET_JOURNAL_NAME,
    wire::{Binding, Failure},
};
use core_domain::{legacy_crypto::WorkspaceCipher, site::config::ISSUER};
use rusqlite::Connection;
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const GENERATION: &str = "abcdef0123456789abcdef0123456789";
const SUBJECT: &str = "r450-finalize-user-subject";
const VAULT_ROOT: [u8; 32] = [23u8; 32];
const ROUTING_KEY: [u8; 32] = [31u8; 32];

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir());
        let dir = base.join(format!("nex-r450-finalize-{label}-{}", Uuid::new_v4()));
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

fn test_checkpoint(binding: &Binding, core_seq: i64, runtime_seq: i64) -> Checkpoint {
    Checkpoint {
        core: Watermark {
            source: Source::Core,
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            schema_version: 1,
            seq: core_seq,
        },
        runtime: Watermark {
            source: Source::Runtime,
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            schema_version: 1,
            seq: runtime_seq,
        },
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
                conn.execute_batch(&format!(
                    "CREATE VIRTUAL TABLE {} USING fts5(content);",
                    quote_ident(entry.table)
                ))
                .unwrap();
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

fn seed_owner_rows(core: &Connection) {
    core.execute(
        "INSERT INTO users(id, display_name, status, created_at, version)
         VALUES('local-owner', 'Owner', 'active', 1, 1)",
        [],
    )
    .unwrap();
    core.execute(
        "INSERT INTO workspaces(id, core_id, singleton, owner_user_id, name, status, created_at, version)
         VALUES('personal', 'core-1', 1, 'local-owner', 'Personal', 'active', 1, 1)",
        [],
    )
    .unwrap();
    core.execute(
        "INSERT INTO memberships(workspace_id, user_id, status, created_at, version)
         VALUES('personal', 'local-owner', 'active', 1, 1)",
        [],
    )
    .unwrap();
    core.execute(
        "INSERT INTO external_identities(id, user_id, protocol, issuer, subject, status, created_at)
         VALUES('ext-1', 'local-owner', 'native-v1', ?1, ?2, 'active', 1)",
        rusqlite::params![ISSUER, SUBJECT],
    )
    .unwrap();
    core.execute(
        "INSERT INTO identity_provider(id, type, base_url, display_name, external_identity_id, connected, version)
         VALUES(1, 'oidc', ?1, 'Nex', 'ext-1', 1, 1)",
        [ISSUER],
    )
    .unwrap();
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

#[test]
fn target_database_and_evidence_reject_shadow_collision_and_reserved_names() {
    let workspace_key = test_workspace_key();
    let binding = test_binding(&workspace_key);
    let cp = test_checkpoint(&binding, 4, 2);

    let frozen = FrozenEvidence {
        binding: binding.clone(),
        checkpoint: cp.clone(),
        frozen_at_ms: 1_700_000_000_000,
        frozen_receipt_sha256: "a".repeat(64),
    };
    frozen.validate().unwrap();

    let mut zero_epoch = frozen.clone();
    zero_epoch.binding.cut_epoch = 0;
    assert_eq!(zero_epoch.validate(), Err(Failure::Binding));

    let shadow = ShadowReconciliation {
        binding: binding.clone(),
        batch_kind: BatchKind::Baseline,
        base_checkpoint: None,
        checkpoint: cp,
        batch_id: "b".repeat(64),
        target_commit_receipt: "c".repeat(64),
        full_projection_digest: "d".repeat(64),
        audit_scope: AuditScope::ShadowOnly,
        app_activation_permitted: false,
        expected_plan_digest: None,
    };
    shadow.validate_matches(&frozen).unwrap();

    let mut bad_activation = shadow.clone();
    bad_activation.app_activation_permitted = true;
    assert_eq!(
        bad_activation.validate_matches(&frozen),
        Err(Failure::Binding)
    );

    let mut bad_cp = shadow.clone();
    bad_cp.checkpoint.core.seq += 1;
    assert_eq!(bad_cp.validate_matches(&frozen), Err(Failure::Binding));

    let root = TestDir::new("target-check");
    let valid_target = TargetDatabase {
        socket: root.path().to_path_buf(),
        port: 55432,
        database: format!("nex_cut_{}", binding.cut_id.simple()),
        database_oid: 20001,
        pg_system_id: 999_999,
        controller_role: "nex_controller".to_owned(),
        edge_wid: Uuid::new_v4(),
        app_wid: Uuid::new_v4(),
        shadow_database_oid: Some(10001),
        release: "e".repeat(64),
    };
    valid_target.validate(&binding).unwrap();

    for forbidden_db in [
        format!("nex_forward_{}", binding.target_wid.simple()),
        "test_canary_alpha".to_owned(),
        "nex_core".to_owned(),
        "nex_drill".to_owned(),
        "postgres".to_owned(),
    ] {
        let mut t = valid_target.clone();
        t.database = forbidden_db;
        assert_eq!(t.validate(&binding), Err(Failure::Binding));
    }

    let mut same_oid = valid_target.clone();
    same_oid.shadow_database_oid = Some(same_oid.database_oid);
    assert_eq!(same_oid.validate(&binding), Err(Failure::Binding));

    let mut shadow_as_app = valid_target.clone();
    shadow_as_app.app_wid = binding.target_wid;
    assert_eq!(shadow_as_app.validate(&binding), Err(Failure::Binding));

    let mut shadow_as_edge = valid_target.clone();
    shadow_as_edge.edge_wid = binding.target_wid;
    assert_eq!(shadow_as_edge.validate(&binding), Err(Failure::Binding));

    let mut edge_eq_app = valid_target;
    edge_eq_app.edge_wid = edge_eq_app.app_wid;
    assert_eq!(edge_eq_app.validate(&binding), Err(Failure::Binding));
}

#[test]
fn single_account_purity_rejects_root_and_shared_contamination() {
    let catalog = Catalog::production().unwrap();
    let workspace_key = test_workspace_key();
    let core = Connection::open_in_memory().unwrap();
    create_catalog_tables(&core, &catalog, Source::Core);
    seed_owner_rows(&core);

    scope::diagnose_unsupported(&core, SourceScope::SubAccount, &workspace_key).unwrap();
    scope::diagnose_unsupported(&core, SourceScope::Root, &workspace_key).unwrap();

    let cases: &[(&str, SourceScope, UnsupportedReason)] = &[
        (
            "INSERT INTO users(id, display_name, status, created_at, version) VALUES('other', 'Other', 'active', 1, 1)",
            SourceScope::SubAccount,
            UnsupportedReason::MultipleIdentitiesOrUsers,
        ),
        (
            "INSERT INTO external_identities(id, user_id, protocol, issuer, subject, status, created_at)
             VALUES('ext-2', 'local-owner', 'native-v1', 'https://nex.example', 'other-user', 'revoked', 1)",
            SourceScope::Root,
            UnsupportedReason::MultipleIdentitiesOrUsers,
        ),
        (
            "INSERT INTO login_transactions(id, provider_id, protocol, client_binding_hash, nonce_hash, status, attempts, created_at, expires_at, version)
             VALUES('lt-1', 1, 'oidc', 'h', 'n', 'pending', 0, 1, 999999, 1)",
            SourceScope::Root,
            UnsupportedReason::PendingOrActiveLoginTransaction,
        ),
        (
            "INSERT INTO secrets(id, ciphertext) VALUES('identity-login:lt-1', 'enc')",
            SourceScope::Root,
            UnsupportedReason::PendingOrActiveLoginTransaction,
        ),
        (
            "INSERT INTO deleted_subjects(issuer, subject, deleted_at) VALUES('https://nex.example', 'deleted-other', 1)",
            SourceScope::Root,
            UnsupportedReason::DeletedSubjectsPresent,
        ),
        (
            "INSERT INTO user_sessions(id, workspace_id, user_id, token_hash, protocol, revocation_mode, created_at, expires_at, version)
             VALUES('s-other', 'other-ws', 'local-owner', '0000000000000000000000000000000000000000000000000000000000000000', 'native-v1', 'local', 1, 999999, 1)",
            SourceScope::Root,
            UnsupportedReason::ForeignSessionOrSecret,
        ),
        (
            "INSERT INTO secrets(id, ciphertext) VALUES('identity-session:orphan', 'enc')",
            SourceScope::Root,
            UnsupportedReason::ForeignSessionOrSecret,
        ),
        (
            "INSERT INTO client_invites(id, token_hash, name, expires_at, created_at) VALUES('inv-1', 'h', 'n', 999999, 1)",
            SourceScope::Root,
            UnsupportedReason::UnconsumedRootInvite,
        ),
        (
            "INSERT INTO devices(id, workspace_id, owner_user_id, name, platform, protocol_version, status, capabilities_json, created_at, version)
             VALUES('d-1', 'other-ws', 'local-owner', 'dev', 'macos', '1', 'bound', '{}', 1, 1)",
            SourceScope::SubAccount,
            UnsupportedReason::ForeignDeviceOrGrant,
        ),
        (
            "INSERT INTO device_enrollments(id, poll_secret_hash, verification_code_hash, registration_json, status, created_at, expires_at, version)
             VALUES('e-1', 'p', 'v', '{}', 'pending', 1, 999999, 1)",
            SourceScope::SubAccount,
            UnsupportedReason::PendingDeviceEnrollment,
        ),
        (
            "INSERT INTO bots(id, workspace_id, owner_user_id, name, instructions)
             VALUES('b-1', 'other-ws', 'local-owner', 'bot', '')",
            SourceScope::SubAccount,
            UnsupportedReason::ForeignApprovalOrBot,
        ),
        (
            "INSERT INTO feishu_account_bindings(app_id, tenant_key, open_id, issuer, subject, enabled, version)
             VALUES('app-1', 't-1', 'o-1', 'iss', 'sub', 1, 1)",
            SourceScope::Root,
            UnsupportedReason::SharedFeishuPresent,
        ),
        (
            "INSERT INTO stock_finance_sessions(session_id, instance_id, grant_id, lease)
             VALUES('s-1', 'i-1', 'g-1', 'enc')",
            SourceScope::Root,
            UnsupportedReason::StockFinancePresent,
        ),
    ];

    for &(sql, scope_kind, expected) in cases {
        core.execute_batch("SAVEPOINT check_case;").unwrap();
        core.execute_batch(sql).unwrap();
        let err = scope::diagnose_unsupported(&core, scope_kind, &workspace_key).unwrap_err();
        assert_eq!(err, expected);
        core.execute_batch("ROLLBACK TO check_case; RELEASE check_case;")
            .unwrap();
    }
}

#[test]
fn sub_account_inspect_and_stage_roundtrip_binds_scope_and_rejects_wrong_scope_or_tamper() {
    let root = TestDir::new("stage-roundtrip");
    let ws = root.path().join("ws");
    let keys_dir = root.path().join("keys");
    let stage_root = root.path().join("stage-root");
    create_private_dir(&ws);
    create_private_dir(&keys_dir);
    create_private_dir(&stage_root);

    let workspace_key = test_workspace_key();
    let binding = test_binding(&workspace_key);
    let catalog = Catalog::production().unwrap();

    // Seed SubAccount workspace with derived ciphertext (private Feishu app + encrypted forget journal).
    let derived_cipher = WorkspaceCipher::from_root(&VAULT_ROOT, Some(&workspace_key)).unwrap();
    {
        let core = Connection::open(ws.join("core.db")).unwrap();
        core.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
        create_catalog_tables(&core, &catalog, Source::Core);
        seed_owner_rows(&core);

        let plan = serde_json::json!({
            "documents": [],
            "messages": [],
            "tasks": [],
            "bots": [],
            "selectorHash": "sel-1",
            "revision": "rev-1"
        });
        core.execute(
            "INSERT INTO memory_forget_rules(id, status, selector_hash, plan_json, completed_at)
             VALUES('rule-1', 'completed', 'sel-1', ?1, 1000)",
            [plan.to_string()],
        )
        .unwrap();
        let encoded_journal = derived_cipher
            .encrypt_json(&[serde_json::json!({"id": "rule-1", "plan": plan})])
            .unwrap();
        write_private_file(&ws.join(FORGET_JOURNAL_NAME), encoded_journal.as_bytes());

        let enc_secret = derived_cipher.encrypt("private-feishu-secret").unwrap();
        core.execute(
            "INSERT INTO personal_feishu_apps(connector_id, app_id, brand, app_secret, bot_id, user_scopes_json, connection, created_at, profile_revision)
             VALUES('conn-1', 'cli_private_1', 'feishu', ?1, 'bot-1', '[]', 'connected', 100, 1)",
            [enc_secret],
        )
        .unwrap();

        install_cdc(&core, Source::Core, &workspace_key, GENERATION);
        core.execute(
            "INSERT INTO agent_bootstrap(id, completed_at) VALUES(1, 100)",
            [],
        )
        .unwrap();
        core.close().unwrap();

        let runtime = Connection::open(ws.join("runtime.db")).unwrap();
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

    let snap_dir = root.path().join("frozen-snapshot");
    let CaptureOutcome::Captured(captured) = baseline::capture(
        &CaptureRequest {
            workspace_dir: &ws,
            destination: &snap_dir,
            binding: binding.clone(),
            prior: None,
            consume_options: ConsumeOptions::default(),
            observed_at_ms: Some(1_700_000_000_000),
        },
        |_, _, _| Ok(()),
    )
    .unwrap() else {
        panic!("expected baseline capture");
    };

    let vault_key_path = keys_dir.join("vault-key.bin");
    let edge_key_path = keys_dir.join("edge-key.bin");
    let routing_key_path = keys_dir.join("routing-key.bin");
    write_private_file(&vault_key_path, &VAULT_ROOT);
    write_private_file(&edge_key_path, &VAULT_ROOT);
    write_private_file(&routing_key_path, &ROUTING_KEY);

    let keys = KeyMaterial {
        vault_root_key_path: vault_key_path,
        edge_root_key_path: edge_key_path,
        routing_key_path,
    };
    let frozen = FrozenEvidence {
        binding: binding.clone(),
        checkpoint: captured.checkpoint.clone(),
        frozen_at_ms: 1_700_000_001_000,
        frozen_receipt_sha256: "f".repeat(64),
    };
    let shadow = ShadowReconciliation {
        binding: binding.clone(),
        batch_kind: BatchKind::Baseline,
        base_checkpoint: None,
        checkpoint: captured.checkpoint,
        batch_id: "1".repeat(64),
        target_commit_receipt: "2".repeat(64),
        full_projection_digest: "3".repeat(64),
        audit_scope: AuditScope::ShadowOnly,
        app_activation_permitted: false,
        expected_plan_digest: Some(captured.plan.plan_digest.clone()),
    };
    let target = TargetDatabase {
        socket: root.path().to_path_buf(),
        port: 55432,
        database: format!("nex_cut_{}", binding.cut_id.simple()),
        database_oid: 20002,
        pg_system_id: 123_456,
        controller_role: "nex_controller".to_owned(),
        edge_wid: Uuid::new_v4(),
        app_wid: Uuid::new_v4(),
        shadow_database_oid: Some(10002),
        release: "4".repeat(64),
    };

    // Mis-declaring a SubAccount snapshot as Root must fail decryption/key check.
    let wrong_scope = inspect_source(&InspectRequest {
        source_scope: SourceScope::Root,
        snapshot_dir: &snap_dir,
        frozen: &frozen,
        shadow: &shadow,
        keys: &keys,
        feishu_stickers_dir: None,
    });
    assert_eq!(wrong_scope.err(), Some(Failure::Permission));

    // Correct SubAccount scope passes full offline inspection + staging.
    let staged = stage_workspace(&StageRequest {
        source_scope: SourceScope::SubAccount,
        snapshot_dir: &snap_dir,
        stage_root: &stage_root,
        frozen: &frozen,
        shadow: &shadow,
        target: &target,
        keys: &keys,
        feishu_stickers_dir: None,
    })
    .unwrap();
    assert_eq!(staged.inspection.private_feishu_apps, 1);
    assert!(staged.inspection.forget_journal_present);
    assert!(staged.batch_root.join("primary/manifest.json").is_file());
    assert!(staged.batch_root.join("public/inputs.json").is_file());
    assert!(staged.batch_root.join(STAGE_RECORD_FILENAME).is_file());

    // Verify edge-routes.sqlite holds ONLY this single account and 0 legacy N sessions.
    let routes_db = Connection::open(staged.batch_root.join("public/edge-routes.sqlite")).unwrap();
    let (account_count, legacy_count): (i64, i64) = routes_db
        .query_row(
            "SELECT (SELECT count(*) FROM accounts WHERE target_wid=?1),
                    (SELECT count(*) FROM legacy)",
            [target.app_wid.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((account_count, legacy_count), (1, 0));
    routes_db.close().unwrap();

    // Refuses to overwrite an existing staged cut directory.
    let second = stage_workspace(&StageRequest {
        source_scope: SourceScope::SubAccount,
        snapshot_dir: &snap_dir,
        stage_root: &stage_root,
        frozen: &frozen,
        shadow: &shadow,
        target: &target,
        keys: &keys,
        feishu_stickers_dir: None,
    });
    assert_eq!(second.err(), Some(Failure::Conflict));

    // Tampering with finalize-stage.json is caught by load_verified_stage.
    let record_path = staged.batch_root.join(STAGE_RECORD_FILENAME);
    let mut tampered: StageRecord =
        serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    tampered.shadow_batch_id = "9".repeat(64);
    write_private_file(&record_path, &serde_json::to_vec_pretty(&tampered).unwrap());
    let loaded = stage::load_verified_stage(
        &stage_root,
        SourceScope::SubAccount,
        &frozen,
        &shadow,
        &target,
        &keys,
    );
    assert_eq!(loaded.err(), Some(Failure::Binding));
}
