use super::*;
use rusqlite::Connection;

#[test]
fn public_inputs_use_the_post_stop_time_and_repeat_identical_bytes() {
    check_stopped_inputs(RegistrationSet::Primary);
}

#[test]
fn wecom_inventory_uses_the_stopped_legacy_roster_even_after_handover() {
    check_stopped_inputs(RegistrationSet::PrimaryAndLegacy);
}

#[test]
fn stopped_sqlite_without_registrations_still_publishes_a_bound_gateway_inventory() {
    check_stopped_inputs(RegistrationSet::Empty);
}

enum RegistrationSet {
    Empty,
    Primary,
    PrimaryAndLegacy,
}

fn check_stopped_inputs(rows: RegistrationSet) {
    let with_legacy = matches!(rows, RegistrationSet::PrimaryAndLegacy);
    let empty = matches!(rows, RegistrationSet::Empty);
    let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let mut site: Site =
        serde_json::from_str(include_str!("../../../../../ops/site.example.json")).unwrap();
    let mut ops: Operations =
        serde_json::from_str(include_str!("../../../../../ops/operations.example.json")).unwrap();
    ops.issuer = "issuer".into();
    ops.primary_account = install::workspace_key("issuer", "main").unwrap();
    ops.routing_key = tmp.path().join("routing");
    files::create(&ops.routing_key)
        .unwrap()
        .write_all(&[7; 32])
        .unwrap();

    let id = core_domain::domains::identity::sha(
        format!("first-cut/primary/{}", ops.primary_account).as_bytes(),
    );
    site.wid = uuid::Builder::from_custom_bytes(id[..16].try_into().unwrap()).into_uuid();
    let mut s = State::new(site.wid, site.edge, digest(b"test"), 7).unwrap();
    let control = tmp.path().join("control");
    files::directory(&control).unwrap();
    let dir = files::generation(&control, &s).unwrap();
    s.set_prepared(Accounts::new()).unwrap();
    let key = install::workspace_key("issuer", "registered-at-stop").unwrap();
    let wid = accounts::legacy_id(&key);
    site.inventory.main = tmp.path().join("core.db");
    let old = tmp.path().join("account-workspaces").join(&key);
    let legacy = old.join("core.db");
    let mut stopped = Accounts::new();
    if with_legacy {
        stopped.insert(wid, key);
    }
    s.set_stopped(&dir, stopped).unwrap();
    let at = now() - 100;
    s.stopped_ms = Some(at - 5_000);
    s.directory_frozen_ms = Some(at);
    s.next = ImportPublic;
    s.pending = true;
    s.phase = Phase::Stopped;
    let input = dir.join("primary");
    files::directory(&input).unwrap();
    let db = Connection::open(input.join("core.db")).unwrap();
    db.execute_batch(
        "
      CREATE TABLE personal_wecom_apps(wecom_bot_id,connector_id,created_at,verified_at);
      CREATE TABLE identity_provider(external_identity_id,base_url,connected);
      CREATE TABLE external_identities(id,user_id,issuer,subject,status,revoked_at);
      CREATE TABLE workspaces(id,owner_user_id,status);
      CREATE TABLE users(id,status);
      CREATE TABLE memberships(workspace_id,user_id,status);
      CREATE TABLE deleted_subjects(issuer,subject);
      CREATE TABLE secrets(id,ciphertext);
      CREATE TABLE login_transactions(status,expires_at,secret_ref);
      CREATE TABLE user_sessions(token_hash,protocol,id,version,expires_at,upstream_session_ref,revoked_at,external_identity_id,workspace_id,user_id);
      CREATE TABLE device_credentials(access_hash,device_id,status,access_expires_at);
      CREATE TABLE devices(id,version,status,workspace_id,owner_user_id);
      CREATE TABLE external_bots(token_hash,signal_key_hash,bot_id);
      CREATE TABLE bots(id,status);
      CREATE TABLE personal_connector_monitors(id,enabled);
      CREATE TABLE external_bot_pairing_codes(code_hash,status,expires_at);
      CREATE TABLE cli_agent_images(id,device_id,published);
      INSERT INTO identity_provider VALUES('owner','issuer',1);
      INSERT INTO external_identities VALUES('owner','local-owner','issuer','main','active',NULL);
      INSERT INTO workspaces VALUES('personal','local-owner','active');
      INSERT INTO users VALUES('local-owner','active');
      INSERT INTO memberships VALUES('personal','local-owner','active');
      INSERT INTO devices VALUES('dev',1,'bound','personal','local-owner');
      INSERT INTO cli_agent_images VALUES('12345678-1234-4000-8000-123456789abc','dev',1);
    ",
    )
    .unwrap();
    if !empty {
        db.execute(
            "INSERT INTO personal_wecom_apps VALUES('bot','connector',?1,NULL)",
            [at - 1],
        )
        .unwrap();
    }
    drop(db);
    let main = input.join("core.db");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&main, fs::Permissions::from_mode(0o600)).unwrap();
    }
    if with_legacy {
        files::directory(old.parent().unwrap()).unwrap();
        files::directory(&old).unwrap();
        fs::copy(&main, &legacy).unwrap();
        let n = Connection::open(&legacy).unwrap();
        n.execute_batch(
            "UPDATE external_identities SET subject='registered-at-stop';
            DELETE FROM cli_agent_images; DELETE FROM devices;",
        )
        .unwrap();
        n.execute(
            "UPDATE personal_wecom_apps SET created_at=?1",
            [at - 900_000],
        )
        .unwrap();
    }
    let manifest = input.join("manifest.json");
    files::save(&manifest,&json!({"cut":s.cut_id,"epoch":s.cut_epoch,"release":s.release,"kind":"primary",
        "entries":{"core.db":files::hash(&main).unwrap()},"sizes":{"core.db":main.metadata().unwrap().len()}})).unwrap();
    s.primary = Some(files::hash(&manifest).unwrap());
    let extract = |state: &State| {
        let req = Request {
            root: control.clone(),
            version: 2,
            scope: "first-cut".into(),
            command: "perform".into(),
            epoch: state.epoch(),
            state: state.clone(),
        };
        let session = Session {
            machine: &Mac(site.mode),
            req: &req,
            site: &site,
            ops: &ops,
            dir: dir.clone(),
        };
        session.public_inputs()
    };
    let out = dir.join("public");
    let hashes = || {
        [
            "edge-routes.sqlite",
            "edge-primary.sqlite",
            "inputs.json",
            "wecom.json",
            "wecom-proof.json",
        ]
        .map(|name| files::hash(&out.join(name)).unwrap())
    };
    extract(&s).unwrap();
    let first = hashes();
    let handoff: Value = files::json(&out.join("wecom.json")).unwrap();
    if empty {
        assert_eq!(handoff["accounts"][s.wid.to_string()], json!([]));
    } else {
        assert_eq!(
            handoff["accounts"][s.wid.to_string()][0]["created_at"],
            at - 1
        );
    }
    assert_eq!(
        handoff["accounts"].as_object().unwrap().len(),
        1 + usize::from(with_legacy)
    );
    if with_legacy {
        assert_eq!(
            handoff["accounts"][wid.to_string()][0]["created_at"],
            at - 900_000
        );
        let n = Connection::open(&legacy).unwrap();
        n.execute("UPDATE personal_wecom_apps SET created_at=?1", [at + 1])
            .unwrap();
        drop(n);
        let mut active = s.clone();
        active.switched = true;
        extract(&active).unwrap();
        assert_eq!(hashes(), first);
    }
    let source = fs::read(out.join("wecom.json")).unwrap();
    fs::write(out.join("wecom.json"), b"{}").unwrap();
    assert!(extract(&s).is_err());
    fs::write(out.join("wecom.json"), source).unwrap();
    extract(&s).unwrap();
    assert_eq!(hashes(), first);
    for wrong in [
        None,
        Some(0),
        s.stopped_ms,
        Some(at - 5_001),
        Some(at + 1),
        Some(i64::MAX),
    ] {
        let mut changed = s.clone();
        changed.directory_frozen_ms = wrong;
        assert_eq!(extract(&changed), Err(Failure::Stale));
    }
    fs::rename(&out, dir.join("first")).unwrap();
    let mut live = s.clone();
    live.switched = true;
    assert!(extract(&live).is_err());
    assert!(!out.exists());
    if with_legacy {
        assert_eq!(extract(&s), Err(Failure::Import));
        assert!(!out.exists());
        let n = Connection::open(&legacy).unwrap();
        n.execute(
            "UPDATE personal_wecom_apps SET created_at=?1",
            [at - 900_000],
        )
        .unwrap();
    }
    extract(&s).unwrap();
    assert_eq!(hashes(), first);
    let routes = node_db::immutable(&out.join("edge-routes.sqlite")).unwrap();
    let recorded: i64 = routes
        .query_row(
            "SELECT verified_at FROM accounts WHERE subject='main'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(recorded, at);
    // A ticket issued one millisecond before the confirmed stop still needs
    // its route after the old stop-budget-based route would have expired.
    let last_ticket_end = at - 1 + 3_600_000;
    assert!(s.stopped_ms.unwrap() + 3_600_000 < last_ticket_end);
    assert!(recorded + 3_600_000 >= last_ticket_end);
    drop(routes);

    // No live legacy DB is available to the publisher. Reuse the very same
    // SQLite pair and extractor bytes, including the expired registration.
    if with_legacy {
        fs::rename(&old, tmp.path().join("unavailable")).unwrap();
    }
    target::check_extracted_inventory(&control, &s);
    assert_eq!(hashes(), first);
}
