use super::super::tests::{CopyDb, PREFS};
use super::*;
use core_domain::legacy_crypto::WorkspaceCipher;

mod cutover;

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
    {
        let latest = 143;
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
        "CREATE TABLE schema_migrations(version);INSERT INTO schema_migrations VALUES(141);",
        "CREATE TABLE schema_migrations(version);INSERT INTO schema_migrations VALUES(142);",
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
      CREATE TABLE fixture_unmapped(id TEXT PRIMARY KEY);
      ALTER TABLE user_preferences ADD COLUMN extra TEXT;
      INSERT INTO user_preferences VALUES('private','[{{"a":{{"\u96ea":"secret-payload"}}}}]',1,2,NULL);
      CREATE TABLE secrets(id TEXT PRIMARY KEY,ciphertext TEXT);
      INSERT INTO secrets VALUES('private-prefix:1','hidden'),('private-prefix:2','hidden'),('model-key','hidden');
      CREATE TABLE cli_team_workers(status,session_key); INSERT INTO cli_team_workers VALUES('starting',NULL),('active','ok'),('stopped',NULL);
      CREATE TABLE tasks(status); INSERT INTO tasks VALUES('running'),('paused'),('awaiting_approval');
      CREATE TABLE tool_calls(status); INSERT INTO tool_calls VALUES('executing'),('unknown'),('succeeded');
      CREATE TABLE group_projection_cleanup(runtime_id TEXT PRIMARY KEY);
      INSERT INTO group_projection_cleanup VALUES('hidden');
      CREATE TABLE message_deletion_jobs(completed_at); INSERT INTO message_deletion_jobs VALUES(NULL),(123);
      CREATE TABLE memory_forget_rules(id TEXT PRIMARY KEY,status,selector_hash,plan_json,completed_at);
      INSERT INTO memory_forget_rules VALUES('a','completed','s','{{"documents":[],"messages":[],"tasks":[],"bots":[],"selectorHash":"s","revision":"r"}}',1),('b','pending','s','{{}}',NULL);
      CREATE TABLE personal_wecom_outbound(state); INSERT INTO personal_wecom_outbound VALUES('sending'),('unknown');
    "#
    ));
    let journal = CopyDb::new("");
    let cipher = WorkspaceCipher::from_root(&[4; 32], None).expect("cipher");
    let plan = serde_json::json!({"documents":[],"messages":[],"tasks":[],"bots":[],"selectorHash":"s","revision":"r"});
    let records = ["a", "b", "hidden"].map(|id| serde_json::json!({"id":id,"plan":plan}));
    let encoded = cipher.encrypt_json(&records).expect("encrypt");
    fs::write(&journal.0, encoded).expect("journal");
    let mut opts = options(&copy);
    opts.journal = Some(journal.0.clone());
    let before = source::fingerprint(&copy.0).expect("before");
    let keys = Secrets::from_root(&[4; 32], None).expect("key");
    let report = inspect(&opts, Some(&keys));
    assert!(report.review.is_empty());
    assert_eq!(count(&report, "unowned_secret_kind"), 1);
    assert_eq!(count(&report, "unowned_secret"), 2);
    assert_eq!(count(&report, "invalid_ciphertext"), 3);
    assert_eq!(count(&report, "unfinished_forget"), 4);
    assert_eq!(count(&report, "running_task"), 1);
    assert_eq!(count(&report, "running_worker"), 1);
    assert_eq!(report.carry.len(), 1);
    assert_eq!(count(&report, "unsettled_operation"), 2);
    assert_eq!(count(&report, "unknown_domain_gap"), 1);
    assert_eq!(report.carried_unknown.get(&("core", "tool_calls".to_owned())).map(|r| r.count), Some(1));
    assert_eq!(count(&report, "projection_cleanup"), 1);
    for (table, column, check) in [
        ("user_preferences", "extra", "unmapped_column"),
        ("fixture_unmapped", "_", "unmapped_table"),
    ] {
        let key = ("core", table.to_owned(), column.to_owned(), check);
        assert_eq!(report.counts.get(&key), Some(&1), "{key:?}");
    }
    let result = report.output().to_string();
    for value in ["hidden", "private", "secret-payload", "雪", "96ea"] {
        assert!(!result.contains(value));
    }
    assert_eq!(source::fingerprint(&copy.0).expect("after"), before);
    let changed = serde_json::json!({"id":"a","plan":{"documents":["hidden"],"messages":[],"tasks":[],"bots":[],"selectorHash":"s","revision":"r"}});
    fs::write(&journal.0, cipher.encrypt_json(&[changed]).unwrap()).unwrap();
    let mismatch = inspect(&opts, Some(&keys));
    assert_eq!(count(&mismatch, "invalid_journal"), 1);
    assert!(!mismatch.output().to_string().contains("hidden"));
    fs::write(&journal.0, "malformed").expect("damage");
    assert_eq!(count(&inspect(&opts, Some(&keys)), "invalid_journal"), 1);
}

#[test]
fn checks_both_snapshot_files_and_rejects_missing_keys_and_live_files() {
    let copy = CopyDb::new(&format!("{PREFS}{LEDGER}"));
    let runtime = CopyDb::new("CREATE TABLE projections(id); CREATE TABLE projection_entries(id);");
    let mut opts = options(&copy);
    opts.runtime = Some(runtime.0.clone());
    let keys = Secrets::from_root(&[7; 32], None).expect("key");
    assert!(inspect(&opts, Some(&keys)).counts.is_empty());
    assert_eq!(count(&inspect(&opts, None), "vault_key_unavailable"), 1);
    let wal = CopyDb(PathBuf::from(format!("{}-wal", runtime.0.display())));
    fs::write(&wal.0, "").expect("wal");
    assert_eq!(count(&inspect(&opts, Some(&keys)), "wal_present"), 1);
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
    assert_eq!(count(&findings, "unsettled_operation"), 3);
    assert_eq!(count(&findings, "unknown_domain_gap"), 1);
    assert_eq!(findings.carried_unknown.get(&("core", "cli_agent_ops".to_owned())).map(|r| r.count), Some(1));
    assert_eq!(findings.carried_unknown.get(&("core", "cli_agent_outbox".to_owned())).map(|r| r.count), Some(1));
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
    assert_eq!(count(&report, "unmapped_table"), 0);
}

const LEDGER: &str = "CREATE TABLE schema_migrations(version INTEGER PRIMARY KEY); INSERT INTO schema_migrations VALUES(143);";

#[test]
fn immutable_wal_header_and_explicit_missing_files() {
    let dir = std::env::temp_dir().join(format!("offline 雪 %23 # {}", Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("core.db");
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(&format!("PRAGMA journal_mode=WAL;{LEDGER}"))
        .unwrap();
    let copy = CopyDb(path.clone());
    assert_eq!(&fs::read(&path).unwrap()[18..20], &[2, 2]);
    let key = Secrets::from_root(&[7; 32], None).unwrap();
    let parse = |args: &[&str]| {
        let mut v = vec![path.clone().into_os_string(), OsString::from("keys")];
        v.extend(args.iter().map(OsString::from));
        Options::parse(&v)
    };
    let check = |args: &[&str]| inspect(&parse(args).unwrap(), Some(&key));
    assert_eq!(count(&check(&[]), "invalid_snapshot"), 1);
    assert_eq!(count(&check(&["--no-runtime"]), "invalid_journal"), 1);
    assert_eq!(count(&check(&["--no-journal"]), "invalid_snapshot"), 1);
    assert!(parse(&["--no-runtime", "--runtime", "db"]).is_none());
    assert!(parse(&["--journal", "log", "--no-journal"]).is_none());
    let flags = ["--no-runtime", "--no-journal"];
    let ok = check(&flags);
    assert!(ok.counts.is_empty(), "{:?}", ok.output());
    assert_eq!(ok.output()["inputs"]["runtime"], "skipped_absent");
    assert_eq!(ok.output()["inputs"]["journal"], "skipped_absent");
    Source::open(&path, crate::mapping::public_assets::TABLES).expect("clean closed WAL");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    assert!(Error::WalPresent.to_string().contains("旧服务还没正常关闭"));
    #[cfg(any(unix, windows))]
    {
        let link = CopyDb(dir.join("runtime.db"));
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(dir.join("missing"), &link.0).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("missing"), &link.0).unwrap();
        assert_eq!(count(&check(&flags), "unexpected_input"), 1);
        assert_eq!(count(&check(&["--no-journal"]), "invalid_snapshot"), 1);
    }
    drop(copy);
    fs::remove_dir(dir).unwrap();
}

#[test]
fn nullable_ciphers_and_reminders_validate_nonempty_values_only() {
    let db = CopyDb::new(
        r#"
        CREATE TABLE personal_connector_monitors(secret_enc);
        CREATE TABLE cli_agent_translations(ciphertext);
        CREATE TABLE stock_finance_bindings(renewal,lease);
        CREATE TABLE user_preferences(key,value_json);
        INSERT INTO personal_connector_monitors VALUES(NULL),('bad');
        INSERT INTO cli_agent_translations VALUES(NULL),('bad');
        INSERT INTO stock_finance_bindings VALUES(NULL,NULL),('bad',NULL);
        INSERT INTO user_preferences VALUES('memory.reminders','{"encryptedInterests":""}'),
          ('memory.reminders','{"encryptedInterests":null}'),('memory.reminders','{"encryptedInterests":false}'),
          ('memory.reminders','{"encryptedInterests":"broken"}');"#,
    );
    let keys = Secrets::from_root(&[9; 32], None).unwrap();
    let result = inspect(&options(&db), Some(&keys));
    assert_eq!(count(&result, "unsupported_schema_version"), 1);
    for (column, n) in [
        ("secret_enc", 1),
        ("ciphertext", 1),
        ("renewal", 1),
        ("lease", 2),
        ("value_json", 2),
    ] {
        assert_eq!(
            result
                .counts
                .iter()
                .filter(|((_, _, c, k), _)| c == column && *k == "invalid_ciphertext")
                .map(|(_, n)| n)
                .sum::<u64>(),
            n,
            "{column}"
        );
    }
}

#[test]
fn only_multi_key_digest_inputs_need_nonblocking_review() {
    let db = CopyDb::new(
        r#"CREATE TABLE tool_calls(arguments_json,canonical_envelope);
        INSERT INTO tool_calls VALUES('{"键":"private"}','{"键":0,"a":1}'),
          ('{"args":[{"\u952e":1,"a":2}]}','{}'),('{"a":"键","b":1}','{}');
        CREATE TABLE agent_messages(content);
        INSERT INTO agent_messages VALUES('{"键":1,"x":2}');
        CREATE TABLE projection_entries(entry_json);
        INSERT INTO projection_entries VALUES('{"键":1,"x":2}');"#,
    );
    let result = inspect(&options(&db), None);
    assert_eq!(count(&result, "non_ascii_json_key"), 0);
    assert_eq!(result.review.len(), 2);
    for (i, column) in ["arguments_json", "canonical_envelope"].iter().enumerate() {
        assert_eq!(result.review[i]["column"], *column);
        assert_eq!(result.review[i]["count"], 1);
    }
    assert!(!result.output().to_string().contains("键"));
}

#[test]
fn incomplete_cleanup_in_flight_actions_and_device_recovery_are_distinct() {
    let db=CopyDb::new("
        CREATE TABLE bot_lifecycle_operations(phase); INSERT INTO bot_lifecycle_operations VALUES('done'),('finish'),('reference_versions');
        CREATE TABLE bot_lifecycle_objects(operation_id); INSERT INTO bot_lifecycle_objects VALUES('op');
        CREATE TABLE memory_privacy_maintenance(active); INSERT INTO memory_privacy_maintenance VALUES(0),(1);
        CREATE TABLE maintenance_runs(status); INSERT INTO maintenance_runs VALUES('active'),('ended');
        CREATE TABLE assistant_memory_migrations(state); INSERT INTO assistant_memory_migrations VALUES('running');
        CREATE TABLE memory_transfers(status); INSERT INTO memory_transfers VALUES('running'),('unknown');
        CREATE TABLE group_deliveries(status); INSERT INTO group_deliveries VALUES('running');
        CREATE TABLE personal_wecom_messages(state); INSERT INTO personal_wecom_messages VALUES('processing'),('completed');
        CREATE TABLE cli_agent_supervision_actions(status,reason); INSERT INTO cli_agent_supervision_actions VALUES('sent','unknown'),('recovered','unknown');
        CREATE TABLE external_bot_delegations(closed_at); INSERT INTO external_bot_delegations VALUES(NULL),(12);
        CREATE TABLE device_resource_leases(task_id); INSERT INTO device_resource_leases VALUES('x');
        CREATE TABLE feishu_delivery_parts(state,first_post_at,post_tracking_version,attempts,operation);
        INSERT INTO feishu_delivery_parts VALUES('pending',1,1,1,'send'),('pending',NULL,0,1,'send'),
          ('pending',NULL,0,1,'edit'),('pending',NULL,1,1,'send'),('sent',1,1,2,'send');
        CREATE TABLE cli_agent_sessions(state,key,device_id); INSERT INTO cli_agent_sessions VALUES('running','s','d');
        CREATE TABLE cli_agent_spans(state,session_key,ended_at); INSERT INTO cli_agent_spans VALUES('running','s',NULL),('running','s',1);
        CREATE TABLE cli_team_runs(status,lead_key); INSERT INTO cli_team_runs VALUES('active','s'),('paused','s');
        CREATE TABLE cli_team_reviews(phase,run_id,action,pending_phase); INSERT INTO cli_team_reviews VALUES('implementing','r',NULL,NULL),('reviewing','r',NULL,NULL),('fixing','r',NULL,NULL);
        CREATE TABLE cli_team_dispatches(status,worker_id); INSERT INTO cli_team_dispatches VALUES('running','w');
        CREATE TABLE cli_team_workers(status,session_key); INSERT INTO cli_team_workers VALUES('active','s'),('active',NULL);
        CREATE TABLE cli_team_tasks(status,worker_id); INSERT INTO cli_team_tasks VALUES('running','w');");
    let result = inspect(&options(&db), None);
    for (code, n) in [
        ("unfinished_lifecycle", 3),
        ("privacy_maintenance", 1),
        ("running_maintenance", 1),
        ("running_migration", 1),
        ("resource_lease", 1),
        ("missing_recovery_key", 1),
        ("unsettled_operation", 4),
        ("unknown_domain_gap", 4),
    ] {
        assert_eq!(count(&result, code), n, "{code}");
    }
    assert_eq!(
        result
            .carry
            .iter()
            .map(|v| v["count"].as_u64().unwrap())
            .sum::<u64>(),
        10
    );
}

#[test]
fn stale_reservations_project_as_unknown_but_recent_ones_block() {
    for table in [
        "assistant_usage",
        "auto_approval_usage",
        "cli_next_step_usage",
    ] {
        let db=CopyDb::new(&format!("CREATE TABLE {table}(id INTEGER PRIMARY KEY,status,created_at);
            INSERT INTO {table} VALUES(1,'running',1),(2,'succeeded',2),(3,'running',unixepoch()*1000);"));
        let result = inspect(&options(&db), None);
        assert_eq!(result.stale[0]["count"], 1);
        assert_eq!(count(&result, "running_usage"), 1);
        const COLUMNS: &[Column] = &[
            Column::new("id", Kind::Integer),
            Column::new("status", Kind::Text),
            Column::new("created_at", Kind::Integer),
        ];
        let map = Mapping::copy(table, "usage", &["id"], COLUMNS);
        let src = Source::open(&db.0, &[map]).unwrap();
        let page = src.page(&map, &[], 2, None).unwrap();
        assert_eq!(page.rows[0][1], Value::Text("unknown".into()));
        assert_eq!(page.rows[1][1], Value::Text("succeeded".into()));
        assert!(matches!(
            src.page(&map, &page.last, 1, None),
            Err(Error::InvalidSource {
                column: "status",
                ..
            })
        ));
    }
}

#[test]
fn ambiguous_omitted_sources_fail_catalog_validation() {
    let skip = Mapping {
        disposition: Disposition::Skip,
        ..Mapping::copy("old", "", &[], &[])
    };
    let rebuild = Mapping {
        disposition: Disposition::Rebuild,
        ..skip
    };
    assert_eq!(
        catalog::validate(&[("D01", &[skip]), ("D02", &[rebuild])]),
        Err(Error::Mapping)
    );
    catalog::validate(catalog::DOMAINS).expect("unambiguous owners");
}

#[test]
fn closed_model_accounting_is_not_an_outstanding_send() {
    let db = CopyDb::new(
        "CREATE TABLE model_invocations(status,finished_at);
        INSERT INTO model_invocations VALUES('unknown',12),('unknown',NULL),('in_flight',NULL);
        CREATE TABLE personal_wecom_outbound(state);
        INSERT INTO personal_wecom_outbound VALUES('unknown'),('sending'),('sent');",
    );
    let result = inspect(&options(&db), None);
    assert_eq!(result.stale.len(), 1);
    assert_eq!(result.stale[0]["table"], "model_invocations");
    assert_eq!(result.stale[0]["count"], 1);
    assert_eq!(count(&result, "unsettled_operation"), 3);
    assert_eq!(count(&result, "unknown_domain_gap"), 1);
    let again = inspect(&options(&db), None);
    assert_eq!(result.output(), again.output());
}

#[test]
fn carry_is_per_table_and_gaps_name_the_domain_instead_of_requesting_retries() {
    let copy = CopyDb::new("
        CREATE TABLE device_calls(status,created_at);
        INSERT INTO device_calls VALUES('unknown',42),('running',7),('unknown',13),('delivered',1),('queued',2);
        CREATE TABLE group_deliveries(status,dispatch_sent_at,message_id);
        CREATE TABLE group_messages(id,created_at);
        INSERT INTO group_messages VALUES('private-key',101);
        INSERT INTO group_deliveries VALUES('uncertain',NULL,'private-key'),('unknown',212,NULL),
            ('needs_reconciliation',NULL,NULL),('done',5,NULL);
        CREATE TABLE tasks(status); INSERT INTO tasks VALUES('needs_reconciliation');
        CREATE TABLE tool_calls(status); INSERT INTO tool_calls VALUES('unknown'),('executing');
        CREATE TABLE cli_agent_ops(status); INSERT INTO cli_agent_ops VALUES('unknown'),('sent');
        CREATE TABLE cli_agent_outbox(status); INSERT INTO cli_agent_outbox VALUES('uncertain'),('claimed');
        CREATE TABLE cli_team_call_receipts(status); INSERT INTO cli_team_call_receipts VALUES('unknown'),('in_progress');
        CREATE TABLE cli_team_mail(status,hold_reason);
        INSERT INTO cli_team_mail VALUES('held','uncertain'),('queued','uncertain'),('held','other');
        CREATE TABLE cli_team_dispatches(status); INSERT INTO cli_team_dispatches VALUES('unknown'),('starting');
        CREATE TABLE cli_agent_supervision_actions(status,reason);
        INSERT INTO cli_agent_supervision_actions VALUES('sent','unknown'),('sent',NULL);
        CREATE TABLE personal_wecom_outbound(state);
        INSERT INTO personal_wecom_outbound VALUES('unknown'),('sending'),('retry');
        CREATE TABLE feishu_delivery_parts(state,first_post_at,attempts,post_tracking_version,operation);
        INSERT INTO feishu_delivery_parts VALUES('pending',99,1,1,'send'),('pending',NULL,2,0,'send'),
            ('needs_reconciliation',99,1,1,'send'),('sending',99,1,1,'send'),('pending',NULL,0,1,'send');
        CREATE TABLE outbox_events(status); INSERT INTO outbox_events VALUES('processing');
        CREATE TABLE model_invocations(status); INSERT INTO model_invocations VALUES('in_flight');");
    let result = inspect(&options(&copy), None);
    let report = result.output();
    assert_eq!(
        report["carried_unknown"],
        serde_json::json!([
            {"db":"core","table":"cli_agent_ops","count":1,"earliest_at":null,"latest_at":null,"untimed":1},
            {"db":"core","table":"cli_agent_outbox","count":1,"earliest_at":null,"latest_at":null,"untimed":1},
            {"db":"core","table":"device_calls","count":2,"earliest_at":13,"latest_at":42,"untimed":0},
            {"db":"core","table":"group_deliveries","count":3,"earliest_at":101,"latest_at":212,"untimed":1},
            {"db":"core","table":"tool_calls","count":1,"earliest_at":null,"latest_at":null,"untimed":1}
        ])
    );
    assert_eq!(count(&result, "unsettled_operation"), 13);
    assert_eq!(count(&result, "unknown_domain_gap"), 9);
    let blockers = report["blockers"].as_array().unwrap();
    for (table, domain, n) in [
        ("tasks", "D08", 1),
        ("cli_agent_supervision_actions", "D25", 1),
        ("cli_team_call_receipts", "D23", 1),
        ("cli_team_mail", "D23", 1),
        ("cli_team_dispatches", "D23", 1),
        ("personal_wecom_outbound", "D20", 1),
        ("feishu_delivery_parts", "D19", 3),
    ] {
        assert!(
            blockers.iter().any(|b| b["table"] == table
                && b["domain"] == domain
                && b["check"] == "unknown_domain_gap"
                && b["count"] == n),
            "{table}"
        );
    }
    assert!(
        blockers
            .iter()
            .all(|b| b["next_step"].as_str().is_some_and(|s| !s.is_empty()))
    );
    assert!(!report.to_string().contains("private-key"));
}

#[test]
fn unknown_device_history_alone_does_not_block_cutover() {
    let copy = CopyDb::new(&format!(
        "{} {LEDGER} DELETE FROM device_resource_leases;",
        include_str!("../../../../../fixtures/D04/legacy.sql")
    ));
    let keys = Secrets::from_root(&[2; 32], None).unwrap();
    RECEIPT_SCANS.set(0);
    let report = inspect(&options(&copy), Some(&keys)).output();
    assert_eq!(RECEIPT_SCANS.get(), 1);
    assert_eq!(report["blockers"], serde_json::json!([]), "{report}");
    assert_eq!(report["carried_unknown"][0]["count"], 1);
}

#[test]
fn posted_parts_project_to_reconciliation_even_when_source_returns_to_pending() {
    let db = CopyDb::new("CREATE TABLE feishu_delivery_parts(id INTEGER PRIMARY KEY,state,first_post_at,attempts,post_tracking_version,operation);
        INSERT INTO feishu_delivery_parts VALUES(1,'pending',11,1,1,'send'),(2,'pending',NULL,1,0,'send'),
            (3,'pending',NULL,1,0,'edit'),(4,'pending',NULL,0,1,'send'),(5,'sent',11,2,1,'send');");
    const COLUMNS: &[Column] = &[
        Column::new("id", Kind::Integer),
        Column::new("state", Kind::Text),
    ];
    let map = Mapping {
        ignored: &[
            "first_post_at",
            "attempts",
            "post_tracking_version",
            "operation",
        ],
        ..Mapping::copy("feishu_delivery_parts", "parts", &["id"], COLUMNS)
    };
    let src = Source::open(&db.0, &[map]).unwrap();
    let page = src.page(&map, &[], 10, None).unwrap();
    assert_eq!(
        page.rows.iter().map(|r| r[1].clone()).collect::<Vec<_>>(),
        [
            "needs_reconciliation",
            "needs_reconciliation",
            "pending",
            "pending",
            "sent"
        ]
        .map(|s| Value::Text(s.into()))
    );
}

#[test]
fn malformed_timestamps_and_flags_never_abort_table_scan() {
    let db = CopyDb::new(&format!(
        "{LEDGER}
        CREATE TABLE group_messages(id TEXT PRIMARY KEY,created_at);
        INSERT INTO group_messages VALUES('m_null',NULL),('m_text','bad'),('m_zero',0);
        CREATE TABLE group_deliveries(id TEXT PRIMARY KEY,status,dispatch_sent_at,message_id);
        INSERT INTO group_deliveries VALUES
            ('a','unknown',NULL,'m_null'),
            ('b','uncertain','bad','m_text'),
            ('c','needs_reconciliation',0,'m_zero'),
            ('d','running',NULL,'m_null');
        CREATE TABLE assistant_usage(id INTEGER PRIMARY KEY,status,created_at);
        INSERT INTO assistant_usage VALUES(1,'running',NULL),(2,'running','bad'),(3,'running',1);
        CREATE TABLE memory_privacy_maintenance(active);
        INSERT INTO memory_privacy_maintenance VALUES(NULL),('yes'),(0),(1);
        CREATE TABLE feishu_delivery_parts(state,first_post_at,post_tracking_version,attempts,operation);
        INSERT INTO feishu_delivery_parts VALUES
            ('pending',NULL,NULL,1,'send'),
            ('pending',NULL,0,'bad','send'),
            ('pending',NULL,0,1,NULL),
            ('sending',NULL,1,0,'send');"
    ));
    let result = inspect(&options(&db), None);
    assert_eq!(
        count(&result, "unreadable_table"),
        0,
        "unexpected unreadable_table: {}",
        result.output()
    );
    let report = result.output();
    assert_eq!(
        report["carried_unknown"],
        serde_json::json!([
            {"db":"core","table":"group_deliveries","count":3,"earliest_at":null,"latest_at":null,"untimed":3}
        ])
    );
    assert_eq!(count(&result, "unsettled_operation"), 2);
    assert_eq!(count(&result, "running_usage"), 2);
    assert_eq!(result.stale[0]["count"], 1);
    assert_eq!(count(&result, "privacy_maintenance"), 3);
    assert_eq!(count(&result, "unknown_domain_gap"), 3);

    // Missing group_messages table must not fail scan or hide later blockers.
    let no_msgs = CopyDb::new(&format!(
        "{LEDGER}
        CREATE TABLE group_deliveries(id TEXT PRIMARY KEY,status,dispatch_sent_at,message_id);
        INSERT INTO group_deliveries VALUES('a','unknown',NULL,'m1'),('b','running',NULL,'m2');"
    ));
    let res2 = inspect(&options(&no_msgs), None);
    assert_eq!(
        count(&res2, "unreadable_table"),
        0,
        "missing group_messages aborted scan: {}",
        res2.output()
    );
    assert_eq!(
        res2.output()["carried_unknown"],
        serde_json::json!([
            {"db":"core","table":"group_deliveries","count":1,"earliest_at":null,"latest_at":null,"untimed":1}
        ])
    );
    assert_eq!(count(&res2, "unsettled_operation"), 1);

    // Source::page on group_deliveries must also treat NULL group_messages.created_at as untimed.
    let page_db = CopyDb::new(
        "CREATE TABLE group_messages(id TEXT PRIMARY KEY,created_at);
         INSERT INTO group_messages VALUES('m_null',NULL);
         CREATE TABLE group_deliveries(id TEXT PRIMARY KEY,status,dispatch_sent_at,message_id);
         INSERT INTO group_deliveries VALUES('a','unknown',NULL,'m_null');",
    );
    const GD_COLS: &[Column] = &[
        Column::new("id", Kind::Text),
        Column::new("status", Kind::Text),
        Column {
            nullable: true,
            ..Column::new("dispatch_sent_at", Kind::Integer)
        },
        Column::new("message_id", Kind::Text),
    ];
    let maps = [
        Mapping::copy("group_deliveries", "app.group_deliveries", &["id"], GD_COLS),
        Mapping::omit("group_messages", Disposition::Skip),
    ];
    let src = Source::open(&page_db.0, &maps).unwrap();
    let page = src.page(&maps[0], &[], 10, None).unwrap();
    assert_eq!(page.carried_unknown, [None]);
}

#[test]
fn explicit_no_journal_requires_zero_rules_and_reports_only_counts() {
    let dir = std::env::temp_dir().join(format!("journal-check-{}", Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("core.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(&format!("{LEDGER}
        CREATE TABLE memory_forget_rules(id TEXT PRIMARY KEY,selector_hash TEXT,plan_json TEXT,status TEXT,created_at INTEGER,completed_at INTEGER);")).unwrap();
    let argv = [
        path.clone().into_os_string(),
        dir.clone().into_os_string(),
        "--no-runtime".into(),
        "--no-journal".into(),
    ];
    let key = Secrets::from_root(&[37; 32], None).unwrap();
    let check = || inspect(&Options::parse(&argv).unwrap(), Some(&key));
    let clean = check();
    assert!(clean.counts.is_empty());
    assert_eq!(clean.inputs["journal"], "skipped_absent");
    db.execute_batch(
        "INSERT INTO memory_forget_rules VALUES
        ('private-a','private-s','{}','completed',1,2),
        ('private-b','private-s','{}','completed',1,NULL)",
    )
    .unwrap();
    let report = check();
    assert_eq!(report.inputs["journal"], "invalid");
    assert_eq!(count(&report, "missing_journal"), 2);
    assert_eq!(count(&report, "unfinished_forget"), 1);
    assert!(!report.output().to_string().contains("private-"));
    drop(db);
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn legacy_intent_names_never_exempt_a_primary_or_unmapped_snapshot() {
    let keys = Secrets::from_root(&[2; 32], None).unwrap();
    let snapshot = CopyDb::new(
        "CREATE TABLE legacy_credential_intent_v1(version INTEGER PRIMARY KEY,payload TEXT);
       CREATE TABLE legacy_credential_intent_v10(version INTEGER PRIMARY KEY);
       CREATE TABLE legacy_credential_intent_v1_extra(value TEXT);
       CREATE TABLE credential_boot_v1(scope TEXT PRIMARY KEY);
       INSERT INTO legacy_credential_intent_v1 VALUES(2,'private-intent');",
    );
    let findings = inspect(&options(&snapshot), Some(&keys));
    assert_eq!(count(&findings, "unmapped_table"), 4);
    assert!(!findings.output().to_string().contains("private-intent"));
    assert!(matches!(
        Source::open(&snapshot.0, crate::mapping::public_assets::TABLES),
        Err(Error::Unmapped)
    ));
}
