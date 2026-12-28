use super::*;
use staging::HOOKS;

fn legacy(dir: &Folder, missing: bool) -> (Request, Request, Registry) {
    let [mut before, _, mut primary] = fixture(
        &dir.0,
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        (123, 42),
    );
    let batch = parsed(&before).batch_root;
    let paths = parsed(&primary).paths(Action::Primary);
    {
        let db = Connection::open(&paths[0]).unwrap();
        db.execute_batch(include_str!("../../../../../../fixtures/D04/legacy.sql"))
            .unwrap();
        db.execute_batch("
            UPDATE device_calls SET status='succeeded',received_at=12,result_json='\"fixture-body\"',result_in_tool=0;
            INSERT INTO device_calls SELECT 'other',workspace_id,owner_user_id,bot_id,target_kind,device_id,
                grant_id,local_grant_id,grant_version,local_policy_version,status,delivery_count,lease_seq,
                lease_issued_at,lease_expires_at,deadline_at,result_hash,result_json,received_at,
                created_at,version,result_in_tool,wire_hash FROM device_calls WHERE id='op';
            CREATE TABLE tool_calls(id TEXT PRIMARY KEY,workspace_id TEXT,owner_user_id TEXT,
                bot_id TEXT,target_kind TEXT,target_id TEXT,result_json TEXT);
            INSERT INTO tool_calls SELECT id,workspace_id,owner_user_id,bot_id,target_kind,device_id,result_json
                FROM device_calls;
        ").unwrap();
        if missing {
            db.execute_batch("UPDATE tool_calls SET result_json=NULL")
                .unwrap();
        }
    }
    put(
        &batch.join("restored/core.db"),
        &fs::read(&paths[0]).unwrap(),
    );
    let (hash, parts) = contract::source_digest(&paths).unwrap();
    primary["source_hash"] = json!(hash);
    for (kind, request, field) in [
        ("backup", &mut before, "backup_hash"),
        ("primary", &mut primary, "snapshot"),
    ] {
        let path = batch.join(kind).join("manifest.json");
        let mut manifest: Json = contract::json_file(&path, None).unwrap();
        manifest["entries"]["core.db"] = json!(parts[0]);
        manifest["sizes"]["core.db"] = json!(paths[0].metadata().unwrap().len());
        let encoded = serde_json::to_vec(&manifest).unwrap();
        put(&path, &encoded);
        request[field] = json!(digest(&encoded));
    }
    let mut maps = registry().preflight_core;
    maps.extend_from_slice(PROJECTIONS);
    maps.extend_from_slice(crate::mapping::devices::TABLES);
    maps.push(Mapping::omit("tool_calls", Disposition::Skip));
    (
        parsed(&before),
        parsed(&primary),
        Registry::build(&maps).unwrap(),
    )
}

#[test]
fn missing_tool_bodies_stop_both_paths_with_a_count_and_no_body() {
    let dir = Folder::new();
    let (before, primary, models) = legacy(&dir, true);
    let restored = before.load(Action::Preflight).unwrap();
    let db = source::Source::reader(&restored.paths[0]).unwrap();
    let message = crate::import::preflight::receipt_summary(&db.0)
        .unwrap_err()
        .to_string();
    assert!(message.contains("2 条"));
    assert!(!message.contains("fixture-body"));
    drop(db);
    assert_eq!(
        preflight(&before, &restored, &models, HOOKS),
        Err(Error::Integrity)
    );
    let inputs = primary.load(Action::Primary).unwrap();
    assert!(matches!(
        Prepared::open(&primary, Action::Primary, &inputs, Some(HOOKS)),
        Err(Error::Integrity)
    ));
    assert!(!primary.batch_root.join(".primary-stage").exists());
    primary
        .verify_files(Action::Primary, &inputs.paths, None)
        .unwrap();
    before
        .verify_files(Action::Preflight, &restored.paths, None)
        .unwrap();
}

#[test]
fn valid_legacy_bodies_pass_read_only_preflight_then_clean_the_last_copy_before_hashing() {
    let dir = Folder::new();
    let (before, primary, models) = legacy(&dir, false);
    let restored = before.load(Action::Preflight).unwrap();
    preflight(&before, &restored, &models, HOOKS).unwrap();
    let mapping = *models
        .primary
        .core
        .iter()
        .find(|m| m.source == "device_calls")
        .unwrap();
    for name in ["legacy_unknown", "result_json", "result_in_tool"] {
        assert!(
            mapping
                .columns
                .iter()
                .any(|c| c.target == name && c.source.is_empty())
        );
    }
    let inputs = primary.load(Action::Primary).unwrap();
    let open = || Prepared::open(&primary, Action::Primary, &inputs, Some(HOOKS)).unwrap();
    let first = open();
    first.verify(&primary).unwrap();
    let mut copy = Connection::open(&first.paths[0]).unwrap();
    let owned: u64 = copy
        .query_row(
            "SELECT count(*) FROM device_calls d JOIN tool_calls t USING(id)
         WHERE d.result_json='null' AND d.result_in_tool=1 AND t.result_json='\"fixture-body\"'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(owned, 2);
    assert_eq!(
        crate::mapping::devices::receipts::prepare_receipts(&mut copy)
            .unwrap()
            .superseded_receipts,
        0
    );
    drop(copy);
    first.verify(&primary).unwrap();
    let hash = first.hash.clone();
    drop(first);
    let second = open();
    assert_eq!(second.hash, hash);
    second.verify(&primary).unwrap();
    before
        .verify_files(Action::Preflight, &restored.paths, None)
        .unwrap();
}
