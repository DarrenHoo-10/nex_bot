use super::super::tests::{CopyDb, PREFS};
use super::*;
use core_domain::legacy_crypto::WorkspaceCipher;

fn options(db: &CopyDb) -> Options {
    Options {
        core: db.0.clone(),
        keys: PathBuf::new(),
        workspace: None,
        journal: None,
        runtime: None,
    }
}
fn count(report: &Findings, code: &str) -> u64 {
    report
        .counts
        .iter()
        .filter(|((_, _, _, k), _)| *k == code)
        .map(|(_, n)| n)
        .sum()
}

#[test]
fn migration_ledger_is_checked_even_when_the_mapping_skips_it() {
    let keys = Secrets::from_root(&[2; 32], None).expect("key");
    let tables = crate::mapping::public_assets::TABLES;
    for latest in [141, 142, 143] {
        let snapshot = CopyDb::new(&format!(
            "CREATE TABLE schema_migrations(version INTEGER PRIMARY KEY CHECK(version>0),
                 checksum TEXT NOT NULL, applied_at INTEGER NOT NULL) STRICT;
             WITH RECURSIVE v(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM v WHERE n<{latest})
             INSERT INTO schema_migrations SELECT n,'private-checksum',n FROM v;"
        ));
        let findings = inspect(&options(&snapshot), Some(&keys));
        assert!(findings.counts.is_empty());
        assert_eq!(findings.output()["schema_version"], latest);
        assert!(!findings.output().to_string().contains("private-checksum"));
        Source::open(&snapshot.0, tables).expect("supported migration");
    }
    for ddl in [
        "CREATE TABLE schema_migrations(version);INSERT INTO schema_migrations VALUES(143),(144);",
        "CREATE TABLE schema_migrations(version);INSERT INTO schema_migrations VALUES(0),(143);",
        "CREATE TABLE schema_migrations(version);INSERT INTO schema_migrations VALUES('143');",
        "CREATE TABLE schema_migrations(version INTEGER PRIMARY KEY);",
        "CREATE TABLE schema_migrations(id TEXT);",
    ] {
        let snapshot = CopyDb::new(ddl);
        let findings = inspect(&options(&snapshot), Some(&keys));
        assert_eq!(count(&findings, "unsupported_schema_version"), 1);
        assert!(matches!(
            Source::open(&snapshot.0, tables),
            Err(Error::InvalidSource {
                table: "schema_migrations",
                column: "version"
            })
        ));
    }
}

#[test]
fn scans_all_blockers_without_returning_data_or_changing_snapshot() {
    let copy = CopyDb::new(&format!(
        r#"{PREFS}
      ALTER TABLE user_preferences ADD COLUMN extra TEXT;
      INSERT INTO user_preferences VALUES('private','[{{"a":{{"\u96ea":"secret-payload"}}}}]',1,2,NULL);
      CREATE TABLE secrets(id TEXT PRIMARY KEY,ciphertext TEXT);
      INSERT INTO secrets VALUES('private-prefix:1','hidden'),('private-prefix:2','hidden'),('model-key','hidden');
      CREATE TABLE cli_team_workers(status); INSERT INTO cli_team_workers VALUES('starting'),('active'),('stopped');
      CREATE TABLE tasks(status); INSERT INTO tasks VALUES('running'),('paused'),('awaiting_approval');
      CREATE TABLE tool_calls(status); INSERT INTO tool_calls VALUES('executing'),('unknown'),('succeeded');
      CREATE TABLE group_projection_cleanup(runtime_id TEXT PRIMARY KEY);
      INSERT INTO group_projection_cleanup VALUES('hidden');
      CREATE TABLE message_deletion_jobs(completed_at); INSERT INTO message_deletion_jobs VALUES(NULL),(123);
      CREATE TABLE memory_forget_rules(id,status); INSERT INTO memory_forget_rules VALUES('a','completed'),('b','pending');
      CREATE TABLE personal_wecom_outbound(state); INSERT INTO personal_wecom_outbound VALUES('sending'),('unknown');
    "#
    ));
    let journal = CopyDb::new("");
    let cipher = WorkspaceCipher::from_root(&[4; 32], None).expect("cipher");
    let encoded = cipher
        .encrypt(r#"[{"id":"a","plan":{}},{"id":"b","plan":{}},{"id":"hidden","plan":{}}]"#)
        .expect("encrypt");
    fs::write(&journal.0, encoded).expect("journal");
    let mut opts = options(&copy);
    opts.journal = Some(journal.0.clone());
    let before = source::fingerprint(&copy.0).expect("before");
    let keys = Secrets::from_root(&[4; 32], None).expect("key");
    let report = inspect(&opts, Some(&keys));
    assert_eq!(count(&report, "non_ascii_json_key"), 1);
    assert_eq!(count(&report, "unowned_secret_kind"), 1);
    assert_eq!(count(&report, "unowned_secret"), 2);
    assert_eq!(count(&report, "invalid_ciphertext"), 3);
    assert_eq!(count(&report, "unfinished_forget"), 4);
    assert_eq!(count(&report, "running_task"), 1);
    assert_eq!(count(&report, "running_worker"), 2);
    assert_eq!(count(&report, "unsettled_operation"), 4);
    assert_eq!(count(&report, "projection_cleanup"), 1);
    assert!(count(&report, "unmapped_column") > 0 && count(&report, "unmapped_table") > 0);
    let result = report.output().to_string();
    for value in ["hidden", "private", "secret-payload", "雪", "96ea"] {
        assert!(!result.contains(value));
    }
    assert_eq!(source::fingerprint(&copy.0).expect("after"), before);
    fs::write(&journal.0, "malformed").expect("damage");
    assert_eq!(count(&inspect(&opts, Some(&keys)), "invalid_journal"), 1);
}

#[test]
fn checks_both_snapshot_files_and_rejects_missing_keys_and_live_files() {
    let copy = CopyDb::new(PREFS);
    let runtime = CopyDb::new("CREATE TABLE projections(id); CREATE TABLE projection_entries(id);");
    let mut opts = options(&copy);
    opts.runtime = Some(runtime.0.clone());
    let keys = Secrets::from_root(&[7; 32], None).expect("key");
    assert!(inspect(&opts, Some(&keys)).counts.is_empty());
    assert_eq!(count(&inspect(&opts, None), "vault_key_unavailable"), 1);
    let wal = CopyDb(PathBuf::from(format!("{}-wal", runtime.0.display())));
    fs::write(&wal.0, "").expect("wal");
    assert_eq!(count(&inspect(&opts, Some(&keys)), "invalid_snapshot"), 1);
}

#[test]
fn checks_orphans_and_settled_versus_unsettled_dispatches() {
    let db=CopyDb::new("PRAGMA foreign_keys=OFF;
        CREATE TABLE parents(id INTEGER PRIMARY KEY);
        CREATE TABLE dependents(parent_id REFERENCES parents(id));
        INSERT INTO dependents VALUES(5);
        CREATE TABLE cli_agent_ops(status);
        INSERT INTO cli_agent_ops VALUES('sent'),('unknown'),('succeeded');
        CREATE TABLE cli_agent_outbox(status);
        INSERT INTO cli_agent_outbox VALUES('sent'),('confirmed'),('claimed'),('uncertain');
        CREATE TABLE feishu_delivery_parts(state);
        INSERT INTO feishu_delivery_parts VALUES('needs_reconciliation'),('sending'),('sent');
        CREATE TABLE user_preferences(key,value_json,version,updated_at);
        INSERT INTO user_preferences VALUES('memory.reminders','{\"encryptedInterests\":\"bad\"}',1,2);");
    let keys = Secrets::from_root(&[2; 32], None).expect("keys");
    let findings = inspect(&options(&db), Some(&keys));
    assert_eq!(count(&findings, "orphan_reference"), 1);
    assert_eq!(count(&findings, "unsettled_operation"), 6);
    assert_eq!(count(&findings, "invalid_ciphertext"), 1);
    let args = [db.0.clone().into_os_string(), OsString::from("unused")];
    let command = crate::commands()
        .find(|cmd| cmd.name == "preflight")
        .expect("registered");
    assert_eq!((command.run)(&args), ExitCode::FAILURE);
}

#[test]
fn offloaded_and_wrapped_images_keep_separate_metadata_rules() {
    let copy = CopyDb::new(
        "CREATE TABLE cli_agent_images(ciphertext,object_key,ciphertext_hash);
      INSERT INTO cli_agent_images VALUES('','image',hex(zeroblob(32))),('','image','not-a-sha');",
    );
    let cipher = WorkspaceCipher::from_root(&[2; 32], None).expect("fixture");
    let wrapped = format!("oss-gcm-v1:{}", cipher.encrypt("key").expect("encrypt"));
    rusqlite::Connection::open(&copy.0)
        .expect("write")
        .execute(
            "INSERT INTO cli_agent_images VALUES(?,'image','etag')",
            [wrapped],
        )
        .expect("row");
    let keys = Secrets::from_root(&[2; 32], None).expect("keys");
    let report = inspect(&options(&copy), Some(&keys));
    assert_eq!(count(&report, "invalid_ciphertext"), 1);
    assert_eq!(count(&report, "unmapped_table"), 1);
}
