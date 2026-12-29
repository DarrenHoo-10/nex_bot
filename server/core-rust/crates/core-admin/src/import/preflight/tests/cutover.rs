use super::*;

fn scan_fixture(sql: &str) -> serde_json::Value {
    let copy = CopyDb::new(&format!("{LEDGER}{sql}"));
    let keys = Secrets::from_root(&[3; 32], None).unwrap();
    let before = source::fingerprint(&copy.0).unwrap();
    let output = inspect(&options(&copy), Some(&keys)).output();
    assert_eq!(source::fingerprint(&copy.0).unwrap(), before);
    output
}

fn entries<'a>(v: &'a serde_json::Value, section: &str, check: &str) -> Vec<&'a serde_json::Value> {
    v[section]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["check"] == check)
        .collect()
}

#[test]
fn active_waiting_and_missing_end_each_block_even_when_the_task_is_waiting_for_approval() {
    let v = scan_fixture(
        "CREATE TABLE tasks(status); INSERT INTO tasks VALUES('awaiting_approval');
        CREATE TABLE task_runs(status,ended_at);
        INSERT INTO task_runs VALUES ('active',12),('waiting',13),('waiting',NULL),
            ('ended',NULL),('interrupted',15),('ended',16);",
    );
    let live = entries(&v, "blockers", "running_task");
    assert_eq!(live.len(), 1);
    assert_eq!(live[0]["table"], "task_runs");
    assert_eq!(live[0]["count"], 4);
    assert_eq!(live[0]["next_step"], "重新启动旧版，等它收尾后正常停止");
}

#[test]
fn review_actions_override_phase_including_empty_non_null_actions() {
    let v = scan_fixture("CREATE TABLE cli_team_reviews(phase,action,pending_phase,run_id);
        INSERT INTO cli_team_reviews VALUES('reviewing','review',NULL,'r'),
        ('needs_decision','fix','fixing','r'),('waiting','',NULL,'r'),('accepted','baseline',NULL,'r');");
    assert_eq!(
        entries(&v, "blockers", "pending_review_action")[0]["count"],
        4
    );
    assert!(entries(&v, "carry", "resume_team").is_empty());
}

#[test]
fn every_passive_review_is_visible_including_both_decision_modes() {
    let v = scan_fixture("CREATE TABLE cli_team_reviews(phase,action,pending_phase,run_id);
        INSERT INTO cli_team_reviews VALUES('waiting',NULL,NULL,'r'),('implementing',NULL,NULL,'r'),
         ('reviewing',NULL,NULL,'r'),('fixing',NULL,NULL,'r'),('needs_decision',NULL,'fixing','r'),
         ('needs_decision',NULL,NULL,'r'),('accepted',NULL,NULL,'r'),('cancelled',NULL,NULL,'r'),('failed',NULL,NULL,'r');");
    let rows = entries(&v, "carry", "resume_team");
    for (phase, pending) in [
        ("waiting", false),
        ("implementing", false),
        ("reviewing", false),
        ("fixing", false),
        ("needs_decision", true),
        ("needs_decision", false),
    ] {
        assert!(
            rows.iter().any(|r| r["phase"] == phase
                && r["has_pending_phase"] == pending
                && r["count"] == 1),
            "{phase} {pending}"
        );
    }
    assert_eq!(rows.len(), 6);
    assert!(entries(&v, "blockers", "pending_review_action").is_empty());
}

#[test]
fn encrypted_handoff_blocks_only_before_workbench_deletion() {
    let cipher = WorkspaceCipher::from_root(&[3; 32], None).unwrap();
    let secret = cipher.encrypt(r#"{"private":"handoff"}"#).unwrap();
    let v = scan_fixture(&format!(
        "CREATE TABLE cli_agent_workbench(deleted_at,pending_handoff_json);
            INSERT INTO cli_agent_workbench VALUES(NULL,'{secret}'),(12,'{secret}'),(NULL,NULL);"
    ));
    assert_eq!(entries(&v, "blockers", "pending_handoff")[0]["count"], 1);
    assert!(entries(&v, "blockers", "invalid_ciphertext").is_empty());
    assert!(!v.to_string().contains(&secret));
}

#[test]
fn abandoned_starts_only_wait_on_live_devices_and_never_expose_session_data() {
    let v = scan_fixture("CREATE TABLE devices(id TEXT PRIMARY KEY,status TEXT,name TEXT);
        INSERT INTO devices VALUES ('01234567-0000-4000-8000-111111111111','bound','private-name'),
            ('01234567-0000-4000-8000-222222222222','enrolling','private-name'),('old','revoked','private-name');
        CREATE TABLE cli_agent_abandoned_starts(device_id,stopped,session_key);
        INSERT INTO cli_agent_abandoned_starts VALUES
         ('01234567-0000-4000-8000-111111111111',0,'private-key'),
         ('01234567-0000-4000-8000-111111111111',1,NULL),
         ('01234567-0000-4000-8000-222222222222',0,NULL),
         ('01234567-0000-4000-8000-222222222222',1,'settled'),
         ('old',0,'private-key'),('old',1,NULL),('deleted',0,NULL),('deleted',1,'settled');");
    let live = entries(&v, "blockers", "unstopped_device");
    assert_eq!(live.len(), 1);
    assert_eq!(live[0]["count"], 3);
    assert!(live[0]["next_step"].as_str().unwrap().contains("上线"));
    let devices = live[0]["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 2);
    assert!(
        devices
            .iter()
            .any(|d| d["device_hint"] == "111111111111" && d["count"] == 2)
    );
    assert!(
        devices
            .iter()
            .any(|d| d["device_hint"] == "222222222222" && d["count"] == 1)
    );
    assert_eq!(entries(&v, "carry", "unstopped_revoked")[0]["count"], 2);
    assert_eq!(entries(&v, "carry", "unstopped_deleted")[0]["count"], 1);
    assert!(!v.to_string().contains("private-") && !v.to_string().contains("01234567"));
}

#[test]
fn missing_devices_table_cannot_be_treated_as_deleted_devices() {
    let v = scan_fixture(
        "CREATE TABLE cli_agent_abandoned_starts(device_id,stopped,session_key);
        INSERT INTO cli_agent_abandoned_starts VALUES('id',0,NULL);",
    );
    assert!(!entries(&v, "blockers", "unreadable_table").is_empty());
    assert!(entries(&v, "carry", "unstopped_deleted").is_empty());
}

#[test]
fn malformed_digest_inputs_are_counted_by_column_only() {
    let v = scan_fixture(
        r#"CREATE TABLE tool_calls(arguments_json,canonical_envelope);
        INSERT INTO tool_calls VALUES('private-body','{'),('[bad','private-body'),('',NULL),('null','42');
        CREATE TABLE agent_topics(source_context); INSERT INTO agent_topics VALUES('private-plain'),(''),(NULL),('{}');
        CREATE TABLE agent_messages(content); INSERT INTO agent_messages VALUES('private-message');"#,
    );
    let review = entries(&v, "review", "unverifiable_json");
    assert_eq!(review.len(), 3);
    for (table, column, n) in [
        ("tool_calls", "arguments_json", 2),
        ("tool_calls", "canonical_envelope", 2),
        ("agent_topics", "source_context", 1),
    ] {
        assert!(
            review
                .iter()
                .any(|r| r["table"] == table && r["column"] == column && r["count"] == n)
        );
    }
    assert!(entries(&v, "blockers", "unverifiable_json").is_empty());
    assert!(!v.to_string().contains("private-"));
}

#[test]
fn reminders_require_an_object_and_still_check_nonempty_ciphertext() {
    let v = scan_fixture(
        r#"CREATE TABLE user_preferences(key,value_json);
        INSERT INTO user_preferences VALUES('memory.reminders',NULL),('memory.reminders','null'),
        ('memory.reminders',''),('memory.reminders','[]'),('memory.reminders','"private"'),
        ('memory.reminders','private-body'),('memory.reminders','{'),('memory.reminders','{}'),
        ('memory.reminders','{"encryptedInterests":"private-bad"}'),('other','private-body');"#,
    );
    assert_eq!(entries(&v, "blockers", "invalid_json")[0]["count"], 7);
    assert_eq!(entries(&v, "blockers", "invalid_ciphertext")[0]["count"], 1);
    assert!(!v.to_string().contains("private"));
}

#[test]
fn sent_triage_never_becomes_a_retryable_supervision_action() {
    let v = scan_fixture(
        "CREATE TABLE cli_agent_supervision_actions(status,reason);
        INSERT INTO cli_agent_supervision_actions VALUES('sent','triage:private'),
        ('sent','unknown'),('sent','ordinary'),('recovered','triage:private');",
    );
    let gaps = entries(&v, "blockers", "unknown_domain_gap");
    assert_eq!(gaps[0]["count"], 2);
    assert_eq!(gaps[0]["domain"], "D25");
    assert!(!v.to_string().contains("private"));
}

#[test]
fn read_mail_follows_both_outbox_references_and_counts_each_pending_delivery_once() {
    let v = scan_fixture("CREATE TABLE cli_team_mail(status,hold_reason,outbox_id,delivery_request_id);
        CREATE TABLE cli_agent_send_requests(request_id TEXT PRIMARY KEY,outbox_id);
        CREATE TABLE cli_agent_outbox(id TEXT PRIMARY KEY,status);
        INSERT INTO cli_agent_outbox VALUES('a','pending'),('b','pending'),('c','claimed'),
            ('d','uncertain'),('e','pending'),('f','confirmed');
        INSERT INTO cli_agent_send_requests VALUES('request','b'),('stale','e');
        INSERT INTO cli_team_mail VALUES('read',NULL,'a',NULL),('read',NULL,'a',NULL),
            ('read','uncertain',NULL,'request'),('read',NULL,'c',NULL),('read','uncertain','d',NULL),
            ('read',NULL,'f','stale'),('pending',NULL,'e',NULL);");
    let pending = entries(&v, "blockers", "read_mail_pending");
    assert_eq!(pending[0]["count"], 2);
    assert_eq!(pending[0]["table"], "cli_agent_outbox");
    let active = entries(&v, "blockers", "unsettled_operation");
    assert_eq!(active.len(), 1);
    assert_eq!(active[0]["count"], 1);
    assert_eq!(active[0]["table"], "cli_agent_outbox");
    assert_eq!(entries(&v, "blockers", "unknown_domain_gap").len(), 0);
    assert_eq!(
        v["carried_unknown"].as_array().unwrap()[0],
        serde_json::json!({"db":"core","table":"cli_agent_outbox","count":1,"earliest_at":null,"latest_at":null,"untimed":1})
    );
}

#[test]
fn abandoned_missing_device_and_empty_mail_outbox_id_are_caught() {
    let v = scan_fixture(
        "CREATE TABLE devices(id TEXT PRIMARY KEY,status TEXT);
        INSERT INTO devices VALUES('d1','bound');
        CREATE TABLE cli_agent_abandoned_starts(device_id,stopped,session_key);
        INSERT INTO cli_agent_abandoned_starts VALUES(NULL,0,'s1'),('',0,'s2');
        CREATE TABLE cli_team_mail(status,hold_reason,outbox_id,delivery_request_id);
        CREATE TABLE cli_agent_send_requests(request_id TEXT PRIMARY KEY,outbox_id);
        CREATE TABLE cli_agent_outbox(id TEXT PRIMARY KEY,status);
        INSERT INTO cli_agent_outbox VALUES('o1','pending');
        INSERT INTO cli_agent_send_requests VALUES('req1','o1');
        INSERT INTO cli_team_mail VALUES('read',NULL,'','req1');",
    );
    let missing = entries(&v, "blockers", "missing_recovery_key");
    assert_eq!(missing.len(), 1, "{v}");
    assert_eq!(missing[0]["table"], "cli_agent_abandoned_starts");
    assert_eq!(missing[0]["count"], 2);
    assert!(entries(&v, "carry", "unstopped_deleted").is_empty(), "{v}");
    let pending = entries(&v, "blockers", "read_mail_pending");
    assert_eq!(pending.len(), 1, "{v}");
    assert_eq!(pending[0]["count"], 1);
}
