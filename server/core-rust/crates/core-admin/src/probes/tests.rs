use super::*;
mod admission;
mod fixture;
use fixture::exercise;

fn request(n: usize, action: Action) -> Value {
    let id = Uuid::new_v4();
    let root = std::env::temp_dir().join(format!("first-cut-probe-{id}"));
    let accounts: BTreeMap<_, _> = (0..n)
        .map(|i| (Uuid::new_v4(), format!("{i:064x}")))
        .collect();
    let mut j = json!({"version":2,"root":root,"batch_root":root.join(id.to_string()),"cut_id":id,
        "cut_epoch":5,"epoch":5,"rollback_id":null,"wid":Uuid::new_v4(),"edge":Uuid::new_v4(),
        "release":"a".repeat(64),"pg_system_id":76,"primary_started":action==Action::Observe,
        "accounts":accounts});
    match action {
        Action::Inspect => {
            j["traffic"] = json!("gateway");
            j["listener_pid"] = json!(42);
            j["step"] = json!("start_primary");
        }
        Action::Admission => {
            j["backup_hash"] = json!("b".repeat(64));
            j["pg_hash"] = json!("c".repeat(64));
            j["step"] = json!("preflight");
        }
        Action::Observe => {
            j["snapshot"] = json!("d".repeat(64));
            j["step"] = json!("observe");
        }
    }
    j
}

fn context(n: usize, action: Action) -> Context {
    decode(request(n, action).to_string().as_bytes()).unwrap()
}

#[test]
fn commands_fail_closed_on_ambiguous_frozen_set_or_wrong_phase() {
    assert_eq!(crate::commands().filter(|c| c.name == "probes").count(), 1);
    assert_eq!(command(&[]), ExitCode::FAILURE);
    assert_eq!(
        command(&["inspect".into(), "--url".into()]),
        ExitCode::FAILURE
    );
    let mut raw = request(1, Action::Inspect);
    let wid = raw["wid"].as_str().unwrap().to_owned();
    raw["accounts"][&wid] = json!("1".repeat(64));
    assert!(
        serde_json::from_value::<Context>(raw.clone())
            .unwrap()
            .validate(Action::Inspect)
            .is_err()
    );
    raw.as_object_mut().unwrap().remove("accounts");
    assert!(decode::<Context>(raw.to_string().as_bytes()).is_err());
    raw["accounts"] = json!({});
    let dup = raw.to_string().replace(
        "\"accounts\":{}",
        &format!(r#""accounts":{{"{wid}":"a","{wid}":"b"}}"#),
    );
    assert!(decode::<Context>(dup.as_bytes()).is_err());
    assert!(decode::<Context>(format!("{raw}{raw}").as_bytes()).is_err());
    let mut ctx = context(2, Action::Observe);
    assert!(ctx.validate(Action::Inspect).is_err());
    ctx.primary_started = false;
    assert!(ctx.validate(Action::Observe).is_err());
    let mut ctx = context(2, Action::Inspect);
    for name in ctx.accounts.values_mut() {
        *name = "e".repeat(64)
    }
    assert!(ctx.validate(Action::Inspect).is_err());
}

#[tokio::test]
async fn frozen_accounts_are_dynamic_and_do_not_include_later_registrations() {
    for n in [0, 1, 13] {
        let c = context(n, Action::Inspect);
        let (result, log) = exercise(&c, Action::Inspect, "").await;
        let health = result.unwrap();
        assert_eq!(health["other_accounts_healthy"], n);
        assert_eq!(health["node_outbox"], 2);
        assert_eq!(health["node_unknown"], 3);
        assert_eq!(health["public_writer"], "gateway");
        assert_eq!(health["permit_live"], true);
        let records = log.lock().unwrap();
        assert_eq!(records.logins.len(), n + 1);
        for (id, name) in &c.accounts {
            assert_eq!(records.logins[id], *name)
        }
        assert!(records.clean());
        assert_eq!(records.handshakes, n);
        assert_eq!((records.messages, records.saves), (0, 0));
    }
}
#[tokio::test]
async fn node_return_and_public_only_require_distinct_live_routes() {
    let mut c = context(2, Action::Inspect);
    let (result, _) = exercise(&c, Action::Inspect, "hold").await;
    let health = result.unwrap();
    assert_eq!(health["primary_writer"], "hold");
    assert_eq!(health["workspace"], "disabled");
    assert!(exercise(&c, Action::Inspect, "false-hold").await.0.is_err());
    c.traffic = Some(Traffic::Node);
    c.rollback_id = Some(Uuid::new_v4());
    c.epoch += 1;
    c.step = "start_node".into();
    let health = exercise(&c, Action::Inspect, "").await.0.unwrap();
    assert_eq!(health["epoch"], 6);
    assert_eq!(health["primary_writer"], "node");
    assert_eq!(health["gateway"], "disabled");
    assert_eq!(health["permit_live"], false);
}
#[tokio::test]
async fn inspect_rejects_bad_account_read_wrong_routing_and_stale_measurements() {
    let c = context(1, Action::Inspect);
    for fault in [
        "route", "login", "finance", "voice", "offline", "session", "stale", "dual", "redirect",
    ] {
        let (result, log) = exercise(&c, Action::Inspect, fault).await;
        assert!(result.is_err(), "{fault}");
        assert!(log.lock().unwrap().clean(), "{fault}");
    }
}
#[tokio::test]
async fn observe_round_trips_todo_message_sse_and_handshake_without_effects() {
    let c = context(3, Action::Observe);
    let (result, log) = exercise(&c, Action::Observe, "").await;
    assert_eq!(result.unwrap(), true);
    let records = log.lock().unwrap();
    assert!(records.clean());
    assert_eq!(records.handshakes, 3);
    assert_eq!(
        (records.saves, records.deletes, records.messages),
        (1, 1, 1)
    );
}
#[tokio::test]
async fn observed_message_requires_both_matching_event_and_independent_readback() {
    for fault in ["silent", "unrelated", "history", "dispatch", "lost"] {
        let (result, log) = exercise(&context(0, Action::Observe), Action::Observe, fault).await;
        assert!(result.is_err(), "{fault}");
        let records = log.lock().unwrap();
        assert_eq!(records.messages, 1);
        assert!(records.clean());
    }
}
#[tokio::test]
async fn lost_todo_reply_is_cleaned_without_repeating_the_write() {
    for fault in ["lost-save", "todo"] {
        let (result, log) = exercise(&context(0, Action::Observe), Action::Observe, fault).await;
        assert!(result.is_err(), "{fault}");
        let records = log.lock().unwrap();
        assert!(records.clean());
        assert_eq!((records.saves, records.messages), (1, 0));
    }
}
#[tokio::test]
async fn frozen_file_limit_and_unverified_cleanup_block_observe() {
    let c = context(0, Action::Observe);
    for fault in ["unsafe", "open", "limit", "dirty"] {
        let (result, log) = exercise(&c, Action::Observe, fault).await;
        assert!(result.is_err(), "{fault}");
        if fault == "dirty" {
            assert_eq!(result, Err(CLEAN))
        }
        if fault != "dirty" {
            assert_eq!(log.lock().unwrap().saves, 0)
        }
    }
}

#[tokio::test]
async fn cleanup_can_repeat_after_receipt_loss_but_business_actions_cannot() {
    let c = context(1, Action::Observe);
    let (result, log) = exercise(&c, Action::Observe, "lost-close").await;
    assert_eq!(result.unwrap(), true);
    let records = log.lock().unwrap();
    assert_eq!((records.saves, records.messages, records.closes), (1, 1, 2));
}

#[tokio::test]
async fn wrong_legacy_route_prevents_even_isolated_primary_writes() {
    let (result, log) = exercise(&context(1, Action::Observe), Action::Observe, "route").await;
    assert!(result.is_err());
    let records = log.lock().unwrap();
    assert_eq!((records.saves, records.messages), (0, 0));
    assert!(records.clean());
}
