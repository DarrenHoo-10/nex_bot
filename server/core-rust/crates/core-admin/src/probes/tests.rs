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
        "release":"a".repeat(64),"pg_system_id":76,"database_oid":22,"primary_started":action==Action::Observe,
        "accounts":accounts});
    if action != Action::Admission {
        j["probe_uid"] = json!(502);
    }
    match action {
        Action::Inspect => {
            j["traffic"] = json!("gateway");
            j["listener_pid"] = json!(std::process::id());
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

pub(super) fn context(n: usize, action: Action) -> Context {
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
async fn legacy_roster_checks_node_origin_and_count_without_login_or_writes() {
    for n in [0, 1, 13] {
        let c = context(n, Action::Inspect);
        let (result, log) = exercise(&c, Action::Inspect, "").await;
        let health = result.unwrap();
        assert_eq!(health["other_accounts_healthy"], n);
        assert_eq!(health["node_unknown"], 3);
        let records = log.lock().unwrap();
        assert_eq!(records.legacy, c.accounts.keys().copied().collect());
        assert!(records.clean());
        assert_eq!(
            (records.handshakes, records.reads, records.saves),
            (1, 1, 0)
        );
    }
    for fault in [
        "count",
        "route",
        "accepted",
        "edge-401",
        "stale",
        "unhealthy",
    ] {
        let (result, log) = exercise(&context(1, Action::Observe), Action::Observe, fault).await;
        assert!(result.is_err(), "{fault}");
        let records = log.lock().unwrap();
        assert_eq!((records.reads, records.saves), (0, 0));
    }
}
#[tokio::test]
async fn public_only_requires_actual_primary_hold_and_never_opens_sessions() {
    let mut c = context(2, Action::Inspect);
    c.step = "start_public".into();
    let (result, log) = exercise(&c, Action::Inspect, "hold").await;
    let health = result.unwrap();
    assert_eq!(health["primary_writer"], "hold");
    assert_eq!(log.lock().unwrap().reads, 0);
    assert!(exercise(&c, Action::Inspect, "false-hold").await.0.is_err());
}
#[tokio::test]
async fn invalid_primary_reads_or_resource_measurements_prevent_writes() {
    for fault in ["read", "offline", "voice", "dual", "open", "limit"] {
        let (result, log) = exercise(&context(0, Action::Observe), Action::Observe, fault).await;
        assert!(result.is_err(), "{fault}");
        assert_eq!(log.lock().unwrap().saves, 0);
    }
}
#[tokio::test]
async fn only_the_completed_todos_own_sync_event_is_accepted() {
    for fault in [
        "",
        "silent",
        "unrelated",
        "reboot",
        "wrong-id",
        "incomplete",
        "lost-save",
        "lost-delete",
        "dirty",
    ] {
        let (result, log) = exercise(&context(0, Action::Observe), Action::Observe, fault).await;
        assert_eq!(result.is_ok(), fault.is_empty(), "{fault} {result:?}");
        let records = log.lock().unwrap();
        assert_eq!(records.saves, 1);
        assert!(records.deletes >= 1 && records.clean());
        if fault.is_empty() {
            assert_eq!((records.events, records.deletes), (1, 1))
        }
        if fault == "dirty" {
            assert_eq!(result, Err(CLEAN))
        }
    }
}

#[tokio::test]
async fn primary_grants_are_private_bound_and_revoked_on_completion() {
    let c = context(1, Action::Observe);
    let host = fixture::Host::new("");
    let (server, step, monitor) = fixture::setup(&c, host.clone(), None).await;
    let port = fixture::listen(server.clone().fixture_router()).await;
    let session = Local::fixture(&c, port).unwrap();
    monitor.publish(&session).await;
    let grant: Value = session.call("open", c.wid, json!({})).await.unwrap();
    assert!((1..=600_000).contains(&(grant["expires_ms"].as_i64().unwrap() - now())));
    let key = json!({"session":grant["session"]});
    assert!(
        session
            .call::<Value>("read", c.wid, key.clone())
            .await
            .is_ok()
    );
    for denied in [
        "message",
        "todo-start",
        "device",
        "login",
        "finance-login",
        "unknown",
    ] {
        assert!(
            session
                .call::<Value>(denied, c.wid, key.clone())
                .await
                .is_err()
        );
    }
    let other = *c.accounts.keys().next().unwrap();
    assert!(
        session
            .call::<Value>("open", other, json!({}))
            .await
            .is_err()
    );
    assert!(
        Local::fixture(&c, port)
            .unwrap()
            .call::<Value>("read", c.wid, key.clone())
            .await
            .is_err()
    );
    assert!(
        session
            .call::<Value>("todo-create", c.wid, key.clone())
            .await
            .is_ok()
    );
    assert!(
        session
            .call::<Value>("todo-create", c.wid, key.clone())
            .await
            .is_err()
    );
    session.cleanup().await.unwrap();
    session.cleanup().await.unwrap();
    assert!(
        session
            .call::<Value>("read", c.wid, key.clone())
            .await
            .is_err()
    );
    assert!(
        session
            .call::<Value>("open", c.wid, json!({}))
            .await
            .is_err()
    );
    let another = Local::fixture(&c, port).unwrap();
    assert!(
        another
            .call::<Value>("measure", c.wid, json!({}))
            .await
            .is_err()
    );
    monitor.publish(&another).await;
    let grant: Value = another.call("open", c.wid, json!({})).await.unwrap();
    let details = json!({"session":grant["session"]});
    another
        .call::<Value>("todo-create", c.wid, details.clone())
        .await
        .unwrap();
    step.cancel();
    assert!(another.call::<Value>("read", c.wid, details).await.is_err());
    server.reap(true).await.unwrap();
    assert!(host.state.lock().unwrap().clean());
}

#[tokio::test]
async fn quarantine_requires_live_denial_before_forwarding_for_each_account() {
    use core_store::postgres::fixture::{call, isolated};
    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = core_store::test_support::workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let mut c = context(0, Action::Inspect);
        c.edge = db.wid;
        c.cut_id = db.cut;
        c.batch_root = c.root.join(db.cut.to_string());
        c.epoch = 1;
        c.cut_epoch = 1;
        let target = Uuid::new_v4();
        c.quarantined_accounts.insert(target, "f".repeat(64));
        let host = fixture::Host::new("");
        let authority = fixture::edge::Authority {
            edge: store.clone(),
            context: ctx.clone(),
            fence: fence.clone(),
        };
        let (server, _step, monitor) = fixture::setup(&c, host.clone(), Some(authority)).await;
        let port = fixture::listen(server.fixture_router()).await;
        let local = Local::fixture(&c, port).unwrap();
        monitor.publish(&local).await;
        assert!(execute(&local, Action::Inspect).await.is_err());
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO control.identity_effect(wid,id,kind,ref,state,updated_at)
             VALUES('{}','probe-delete','delete','{}','unknown',1)",
                db.wid, target
            ),
        )
        .await;
        let local = Local::fixture(&c, port).unwrap();
        monitor.publish(&local).await;
        let health = execute(&local, Action::Inspect).await.unwrap();
        assert_eq!(health["quarantined_accounts_denied"], 1);
        assert_eq!(health["other_accounts_healthy"], 0);
        let records = host.state.lock().unwrap();
        assert!(records.legacy.is_empty());
        assert_eq!(records.saves, 0);
    })
    .await;
}

#[tokio::test]
async fn real_edge_lease_is_checked_before_issuing_or_reusing_a_grant() {
    use core_store::postgres::fixture::{call, isolated};
    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = core_store::test_support::workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let mut c = context(0, Action::Observe);
        c.cut_id = db.cut;
        c.batch_root = c.root.join(c.cut_id.to_string());
        c.edge = db.wid;
        c.cut_epoch = 1;
        c.epoch = 1;
        let authority = fixture::edge::Authority {
            edge: store,
            context: ctx,
            fence,
        };
        let (server, _step, monitor) =
            fixture::setup(&c, fixture::Host::new(""), Some(authority)).await;
        let port = fixture::listen(server.fixture_router()).await;
        let session = Local::fixture(&c, port).unwrap();
        monitor.publish(&session).await;
        let grant: Value = session.call("open", c.wid, json!({})).await.unwrap();
        db.phase("FROZEN").await;
        assert!(
            session
                .call::<Value>("read", c.wid, json!({"session":grant["session"]}))
                .await
                .is_err()
        );
        let fresh = Local::fixture(&c, port).unwrap();
        monitor.publish(&fresh).await;
        assert!(fresh.call::<Value>("open", c.wid, json!({})).await.is_err());
    })
    .await;
}

#[tokio::test]
async fn completed_todo_produces_committed_sync_event_and_no_pending_delivery_or_residue() {
    use core_store::postgres::fixture::{call, isolated};
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = core_store::test_support::workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
          INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active')",
        )
        .await;
        let mut c = context(0, Action::Observe);
        c.wid = db.wid;
        c.cut_id = db.cut;
        c.batch_root = c.root.join(c.cut_id.to_string());
        c.epoch = 1;
        c.cut_epoch = 1;
        let mut host = fixture::Host::new("");
        let writer = store.probe_todos(fence.clone()).unwrap();
        host.db = Some(std::sync::Arc::new(writer.clone()));
        let (server, _step, monitor) = fixture::setup(&c, host.clone(), None).await;
        let port = fixture::listen(server.fixture_router()).await;
        let session = Local::fixture(&c, port).unwrap();
        monitor.publish(&session).await;
        assert_eq!(execute(&session, Action::Observe).await.unwrap(), true);
        let counts: (i64, i64, i64, i64, i64) = sqlx::query_as(
            "SELECT
           (SELECT count(*) FROM app.todos),(SELECT count(*) FROM app.todo_events),
           (SELECT count(*) FROM app.outbox),(SELECT count(*) FROM app.tasks),
           (SELECT count(*) FROM app.sync_event WHERE kind='state')",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!((counts.0, counts.1, counts.2, counts.3), (0, 0, 0, 0));
        assert!(counts.4 >= 2);
        assert_eq!(host.state.lock().unwrap().handshakes, 1);
        let remaining:i64=sqlx::query_scalar("SELECT count(*) FROM app.audit_records").fetch_one(&db.admin).await.unwrap();
        assert_eq!(remaining,0);
        let marker=fixture::writer::marker(c.cut_id,Uuid::new_v4());
        let (cursor,boot)=writer.create(&marker).await.unwrap();
        assert_eq!(writer.event(&marker,cursor,boot).await.unwrap(),(cursor,boot));
        assert!(writer.event(&marker,cursor-1,boot).await.is_err());
        for id in ["unrelated".to_string(),format!("cut-probe-{}",Uuid::new_v4()),
                   fixture::writer::marker(Uuid::new_v4(),Uuid::new_v4())] {
            assert!(writer.delete_and_count(&id).await.is_err());
        }
        db.seed(&store,&ctx,&fence,&format!(
            "INSERT INTO app.todo_events(wid,todo_id,label,created_at) VALUES(app.current_wid(),'{marker}','fixture',1)"
        )).await;
        assert_eq!(writer.delete_and_count(&marker).await.unwrap(),0);
        assert_eq!(writer.delete_and_count(&marker).await.unwrap(),0);
        let lookalike = fixture::writer::marker(c.cut_id,Uuid::new_v4());
        db.seed(&store,&ctx,&fence,&format!(
            "INSERT INTO app.todos(wid,id,title,workspace_id,owner_user_id,priority,status,undated,created_at,updated_at)
            VALUES(app.current_wid(),'{lookalike}','ordinary','personal','local-owner','低','done',true,1,1)")).await;
        assert!(writer.delete_and_count(&lookalike).await.is_err());
        let still_present:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.todos WHERE id=$1)")
            .bind(lookalike).fetch_one(&db.admin).await.unwrap();
        assert!(still_present);
    })
    .await;
}

#[cfg(unix)]
#[tokio::test]
async fn unix_listener_enforces_owner_peer_and_completion() {
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
    };
    let mut c = context(0, Action::Inspect);
    let base = c.root.clone();
    let dir = base.join("run/probes");
    fs::create_dir_all(&dir).unwrap();
    c.root = base.join("control");
    c.batch_root = c.root.join(c.cut_id.to_string());
    fs::create_dir_all(&c.batch_root).unwrap();
    for path in [&dir, &c.root, &c.batch_root] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap()
    }
    c.root = fs::canonicalize(&c.root).unwrap();
    c.batch_root = c.root.join(c.cut_id.to_string());
    let uid = fs::metadata(&c.root).unwrap().uid();
    c.probe_uid = Some(uid);
    assert!(
        fixture::edge::signed::Bridge::private(
            Path::new("relative"),
            core_domain::domains::identity::Key::new(&[1; 32]).unwrap()
        )
        .is_err()
    );
    let dir = dir.canonicalize().unwrap();
    let path = dir.join("probes.sock");
    for peer in [uid.wrapping_add(1), uid] {
        let (server, step, monitor) = fixture::setup(&c, fixture::Host::new(""), None).await;
        let server = std::sync::Arc::into_inner(server).unwrap();
        let root = dir.clone();
        let task =
            tokio::spawn(async move { fixture::edge::serve(server, &root, uid, peer).await });
        timeout(Duration::from_secs(2), async {
            while !path
                .symlink_metadata()
                .is_ok_and(|m| m.mode() & 0o7777 == 0o600)
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(path.symlink_metadata().unwrap().uid(), uid);
        assert!(
            fixture::edge::Node::private(
                path.clone(),
                uid.wrapping_add(1),
                core_domain::domains::identity::Key::new(&[74; 32]).unwrap()
            )
            .is_err()
        );
        // A caller-selected root is not a station, even with a real G socket.
        assert!(Local::connect(&c).is_err());
        assert!(endpoint::Endpoint::pin(path.clone(), uid.wrapping_add(1)).is_err());
        let client = Local::unix_fixture(&c, endpoint::Endpoint::pin(path.clone(), uid).unwrap());
        monitor.publish(&client).await;
        assert_eq!(
            client
                .call::<Value>("measure", c.wid, json!({}))
                .await
                .is_ok(),
            peer == uid
        );
        if peer == uid {
            let reply: Value = client.call("shutdown", c.wid, json!({})).await.unwrap();
            assert_eq!(reply["closed"], true);
        } else {
            step.cancel();
        }
        timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(!path.exists());
    }
    fs::remove_file(dir.join("probes.sock.lock")).unwrap();
    fs::remove_dir(c.batch_root).unwrap();
    fs::remove_dir(c.root).unwrap();
    fs::remove_dir(dir).unwrap();
    fs::remove_dir(base.join("run")).unwrap();
    fs::remove_dir(base).unwrap();
}

#[tokio::test]
async fn a_lost_close_receipt_only_repeats_the_close_operation() {
    use axum::{
        extract::Request,
        http::StatusCode,
        middleware::{self, Next},
        response::IntoResponse,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let c = context(0, Action::Observe);
    let host = fixture::Host::new("");
    let (server, _step, monitor) = fixture::setup(&c, host.clone(), None).await;
    let attempts = Arc::new(AtomicUsize::new(0));
    let tally = attempts.clone();
    let router =
        server
            .fixture_router()
            .layer(middleware::from_fn(move |r: Request, next: Next| {
                let tally = tally.clone();
                async move {
                    let close = r.uri().path() == "/v1/probes/close";
                    let reply = next.run(r).await;
                    if close && tally.fetch_add(1, Ordering::SeqCst) == 0 {
                        StatusCode::BAD_GATEWAY.into_response()
                    } else {
                        reply
                    }
                }
            }));
    let local = Local::fixture(&c, fixture::listen(router).await).unwrap();
    monitor.publish(&local).await;
    assert_eq!(execute(&local, Action::Observe).await.unwrap(), true);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    let log = host.state.lock().unwrap();
    assert_eq!((log.saves, log.events, log.deletes), (1, 1, 1));
}

#[test]
fn node_phase_uses_only_fresh_controller_facts_without_a_gateway_or_snapshot() {
    let mut request = request(2, Action::Inspect);
    request["traffic"] = json!("node");
    request.as_object_mut().unwrap().remove("probe_uid");
    request["step"] = json!("preflight");
    let run = |j: &Value| {
        let ctx: Context = decode(j.to_string().as_bytes())?;
        probe(&ctx, Action::Inspect)
    };
    assert!(run(&request).is_err());
    let at = now() - 1_500;
    let pid = std::process::id();
    request["quarantined_accounts"] = json!({Uuid::new_v4().to_string():"f".repeat(64)});
    request["node_facts"] = json!({
        "cut_id":request["cut_id"],"epoch":5,"observed_ms":at,
        "listener_pid":pid,"node_job_pid":pid,"node":"healthy","gateway":"disabled",
        "workspace":"disabled","postgres":"healthy","primary_writer":"node","public_writer":"node",
        "permit_live":false,"node_tasks":2,"node_outbox":3,"node_unknown":4,
        "other_accounts_healthy":2,"quarantined_accounts_denied":1
    });
    let reply = run(&request).unwrap();
    assert_eq!(reply["traffic"], "node");
    assert_eq!(reply["observed_ms"], at);
    assert_eq!(reply["node_unknown"], 4);
    assert_eq!(reply["node_tasks"], 2);
    assert_eq!(reply["node_outbox"], 3);
    assert_eq!(reply["other_accounts_healthy"], 2);
    assert_eq!(reply["quarantined_accounts_denied"], 1);
    for (field, bad) in [
        ("cut_id", json!(Uuid::new_v4())),
        ("epoch", json!(6)),
        ("observed_ms", json!(at - 60_000)),
        ("observed_ms", json!(at + 60_000)),
        ("node_job_pid", json!(pid + 1)),
        ("listener_pid", json!(pid + 1)),
        ("primary_writer", json!("gateway")),
        ("public_writer", json!("hold")),
        ("node", json!("stopped")),
        ("workspace", json!("healthy")),
        ("gateway", json!("healthy")),
        ("permit_live", json!(true)),
        ("other_accounts_healthy", json!(3)),
        ("quarantined_accounts_denied", json!(0)),
        ("unexpected", json!(true)),
    ] {
        let mut j = request.clone();
        j["node_facts"][field] = bad;
        assert!(run(&j).is_err(), "{field}");
    }
    for field in request["node_facts"].as_object().unwrap().keys() {
        let mut j = request.clone();
        j["node_facts"].as_object_mut().unwrap().remove(field);
        assert!(run(&j).is_err(), "{field}");
    }
    request["traffic"] = json!("gateway");
    assert!(run(&request).is_err());
}

#[tokio::test]
async fn startup_window_is_mandatory_and_shutdown_closes_all_sessions() {
    let c = context(0, Action::Observe);
    for fault in [
        "missing-deadline",
        "expired-deadline",
        "excess-deadline",
        "short-deadline",
    ] {
        let (server, _, monitor) = fixture::setup(&c, fixture::Host::new(fault), None).await;
        let port = fixture::listen(server.fixture_router()).await;
        let client = Local::fixture(&c, port).unwrap();
        monitor.publish(&client).await;
        if fault == "short-deadline" {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        assert!(
            client
                .call::<Value>("open", c.wid, json!({}))
                .await
                .is_err(),
            "{fault}"
        );
    }
    let host = fixture::Host::new("");
    let (server, _, monitor) = fixture::setup(&c, host.clone(), None).await;
    let port = fixture::listen(server.fixture_router()).await;
    let client = Local::fixture(&c, port).unwrap();
    monitor.publish(&client).await;
    let grant: Value = client.call("open", c.wid, json!({})).await.unwrap();
    let receipt: Value = client
        .call("todo-create", c.wid, json!({"session":grant["session"]}))
        .await
        .unwrap();
    assert_eq!(
        receipt["id"],
        format!("cut-probe-{}-{}", c.cut_id, client.run)
    );
    let closer = Local::fixture(&c, port).unwrap();
    assert!(
        closer
            .call::<Value>("shutdown", Uuid::new_v4(), json!({}))
            .await
            .is_err()
    );
    let confirmation: Value = closer.call("shutdown", c.wid, json!({})).await.unwrap();
    assert_eq!(confirmation["closed"], true);
    assert!(host.state.lock().unwrap().clean());
    assert!(
        client
            .call::<Value>("read", c.wid, json!({"session":grant["session"]}))
            .await
            .is_err()
    );
    assert!(
        closer
            .call::<Value>("measure", c.wid, json!({}))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn workspace_requires_a_fresh_bound_gateway_request_before_writing() {
    use core_domain::domains::identity::{Key, envelope, hex, sha};
    use core_store::postgres::fixture::{call, isolated};
    use core_wire::{
        cut_probe::{Message, Operation, PATH, ROUTE},
        domains::identity::{ENVELOPE, SIGNATURE},
        internal::{RouteTarget, Target},
    };
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = core_store::test_support::workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let writer = store.probe_todos(fence.clone()).unwrap();
        let key = Key::new(&[21; 32]).unwrap();
        let revoked = store.revoked();
        let router = fixture::workspace::Workspace::router(
            writer.clone(),
            fixture::Host::new(""),
            key.clone(),
            revoked.clone(),
        );
        let port = fixture::listen(router).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let send = |operation: Operation, cut_id: Uuid| {
            let raw = serde_json::to_vec(&Message { cut_id, operation }).unwrap();
            let target = RouteTarget {
                wid: db.wid,
                target: Target::Workspace,
            };
            let mut env =
                envelope(target, 1, Uuid::new_v4(), None, ROUTE.to_string(), PATH).unwrap();
            let (salt, path) = env.nonce.split_once('.').unwrap();
            env.nonce = format!("{salt}~cut-probe~{}.{path}", hex(&sha(&raw)));
            let (head, sig) = key.sign(&env).unwrap().encode();
            client
                .post(format!("http://127.0.0.1:{port}{PATH}"))
                .header(ENVELOPE, head)
                .header(SIGNATURE, sig)
                .body(raw)
        };
        let signed = send(Operation::Status, db.cut);
        assert_eq!(
            signed
                .try_clone()
                .unwrap()
                .body("{}")
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            signed.try_clone().unwrap().send().await.unwrap().status(),
            200
        );
        assert_eq!(signed.send().await.unwrap().status(), 403);
        assert_eq!(
            send(Operation::Status, Uuid::new_v4())
                .send()
                .await
                .unwrap()
                .status(),
            403
        );

        let id = fixture::writer::marker(db.cut, Uuid::new_v4());
        assert_eq!(
            send(Operation::Remove { id: id.clone() }, db.cut)
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        assert_eq!(
            send(Operation::Complete { id }, db.cut)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        revoked.cancel();
        assert_eq!(
            send(Operation::Status, db.cut)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    })
    .await;
}
