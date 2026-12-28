use super::*;

fn stopped(dir: &Path) -> (State, Uuid, i64) {
    let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 4).unwrap();
    let wid = Uuid::new_v4();
    s.set_prepared(Accounts::new()).unwrap();
    s.set_stopped(dir, Accounts::from([(wid, digest(b"late"))]))
        .unwrap();
    let at = now() - 20_000;
    s.directory_frozen_ms = Some(at);
    s.stopped_ms = Some(at - 10_000);
    s.primary = Some(digest(b"primary"));
    (s, wid, at)
}

#[test]
fn frozen_source_set_is_independent_and_creation_window_is_absolute() {
    let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let (s, legacy, at) = stopped(tmp.path());
    let row = |created, verified| json!({"bot":"B","connector":"C","created_at":created,"verified":verified});
    let encode = |main: Value, n: Value| json!({"cut_id":s.cut_id,"cut_epoch":s.cut_epoch,"accounts":{(s.wid.to_string()):main,(legacy.to_string()):n}});
    let verify = |v: Value| validate(&s, &serde_json::to_vec(&v).unwrap());
    let empty = encode(json!([]), json!([]));
    verify(empty.clone()).unwrap();
    let active = json!([row(at, true)]);
    verify(encode(active.clone(), json!([row(at - WINDOW, false)]))).unwrap();
    for wrong in [row(at - WINDOW + 1, false), row(0, true)] {
        assert!(verify(encode(active.clone(), json!([wrong]))).is_err());
    }
    verify(encode(json!([]), json!([row(at, false)]))).unwrap();
    assert!(verify(encode(json!([]), json!([row(at + 1, false)]))).is_err());
    let mut wrong = empty.clone();
    wrong["accounts"]
        .as_object_mut()
        .unwrap()
        .remove(&legacy.to_string());
    assert!(verify(wrong.clone()).is_err());
    wrong["accounts"][s.edge.to_string()] = json!([]);
    assert!(verify(wrong).is_err());
    for (k, v) in [
        ("cut_id", json!(s.cut_id.simple().to_string())),
        ("cut_id", json!(Uuid::new_v4())),
        ("cut_epoch", json!(3)),
        ("extra", json!(false)),
    ] {
        let mut v2 = empty.clone();
        v2[k] = v;
        assert!(verify(v2).is_err());
    }
    let repeated = empty.to_string().replace(
        "\"accounts\":{",
        &format!("\"accounts\":{{\"{legacy}\":[],"),
    );
    assert!(validate(&s, repeated.as_bytes()).is_err());
    let mut extra = row(at, true);
    extra["secret"] = json!("not allowed");
    for invalid in [extra, json!(["B", "C", at, true]), json!(null)] {
        assert!(verify(encode(json!([invalid]), json!([]))).is_err());
    }
}

#[test]
fn handoff_replay_requires_original_clock_roster_source_and_exact_bytes() {
    let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let dir = tmp.path();
    let (s, legacy, at) = stopped(dir);
    let input = dir.join("inputs.json");
    files::save(&input, &json!({"id":1})).unwrap();
    let body=json!({"cut_id":s.cut_id,"cut_epoch":s.cut_epoch,"accounts":{(s.wid.to_string()):[],(legacy.to_string()):[]}}).to_string();
    seal(dir, &s, body.as_bytes()).unwrap();
    assert_eq!(verified(dir, &s).unwrap(), body.as_bytes());
    let mut changed = s.clone();
    changed.directory_frozen_ms = Some(at + 1);
    assert!(verified(dir, &changed).is_err());
    changed = s.clone();
    changed.accounts.remove(&legacy);
    assert!(verified(dir, &changed).is_err());
    changed = s.clone();
    changed.primary = Some(digest(b"another"));
    assert!(verified(dir, &changed).is_err());
    files::save(&input, &json!({"id":2})).unwrap();
    assert!(verified(dir, &s).is_err());
    files::save(&input, &json!({"id":1})).unwrap();
    verified(dir, &s).unwrap();
    fs::write(dir.join(SOURCE), format!("{body}\n")).unwrap();
    assert!(verified(dir, &s).is_err());
}

#[test]
fn stop_to_gateway_binds_both_files_and_never_repairs_a_published_inventory() {
    let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let control = tmp.path().join("control");
    let config = tmp.path().join("config");
    for d in [&control, &config] {
        files::directory(d).unwrap()
    }
    let (mut s, wid, at) = stopped(&control);
    s.next = Step::ImportPublic;
    s.phase = Phase::Stopped;
    s.pending = true;
    let dir = files::generation(&control, &s).unwrap();
    let public = dir.join("public");
    let main = dir.join("primary");
    for d in [&public, &main] {
        files::directory(d).unwrap()
    }
    let main_db = main.join("core.db");
    let n_db = tmp.path().join("n.db");
    for src in [
        &main_db,
        &n_db,
        &public.join("edge-routes.sqlite"),
        &public.join("edge-primary.sqlite"),
    ] {
        write(src, b"frozen").unwrap();
    }
    let manifest = main.join("manifest.json");
    files::save(&manifest,&json!({"cut":s.cut_id,"epoch":s.cut_epoch,"release":s.release,"kind":"primary","entries":{"core.db":digest(b"frozen")},"sizes":{"core.db":6}})).unwrap();
    s.primary = Some(files::hash(&manifest).unwrap());
    backup::bind_public(&public, &s).unwrap();
    let primary = Frozen {
        target: s.wid,
        path: &main_db,
        account: "primary",
    };
    let legacy = Frozen {
        target: wid,
        path: &n_db,
        account: &s.accounts[&wid],
    };
    let raw=json!({"cut_id":s.cut_id,"cut_epoch":s.cut_epoch,"accounts":{(s.wid.to_string()):[],(wid.to_string()):[]}}).to_string();
    assert!(
        stage(&public, &s, &primary, &[], |_, _, _, _, _, _| panic!(
            "missing account"
        ))
        .is_err()
    );
    stage(
        &public,
        &s,
        &primary,
        &[legacy],
        |cut, epoch, owner, expected, sources, time| {
            assert_eq!(
                (cut, epoch, owner, time),
                (s.cut_id, s.cut_epoch, s.wid, at)
            );
            assert_eq!(expected, &BTreeSet::from([wid, s.wid]));
            assert_eq!(sources, [(s.wid, main_db.clone()), (wid, n_db.clone())]);
            Ok(raw.as_bytes().to_vec())
        },
    )
    .unwrap();
    s.public_import = Some(ImportProof {
        cut_id: s.cut_id,
        cut_epoch: s.cut_epoch,
        wid: s.edge,
        batch: Uuid::new_v4(),
        snapshot: s.primary.clone().unwrap(),
        source_hash: backup::source_hash(&dir, &s, true).unwrap(),
        prepared_hash: None,
        tables: 2,
        verified_tables: 2,
        sealed: true,
        mismatches: 0,
        ciphertext: true,
        objects: true,
        projections: true,
        chains: true,
    });
    let owners = Owners::fixture(&control);
    write(&config.join("edge.json"), b"fixture").unwrap();
    let mut g = json!({"wid":s.edge,"primaryWid":s.wid,"release":s.release,"rootKey":config.join("edge-root.bin"),
        "frozen":s.accounts,"cutId":s.cut_id,"cutEpoch":s.cut_epoch});
    let dest = config.join(format!("wecom-{}.json", s.cut_id));
    assert!(bind(&control, &s, &mut g, true, owners).is_err());
    s.switched = true;
    s.next = Step::StartPublic;
    assert!(bind(&control, &s, &mut g, false, owners).is_err());
    assert!(!dest.exists());
    let mut retired = g.clone();
    retired["frozen"] = json!({});
    assert!(bind(&control, &s, &mut retired, true, owners).is_err());
    for (field, bad) in [
        ("primaryWid", json!(s.edge)),
        ("rootKey", json!(config.join("legacy.bin"))),
        ("release", json!(digest(b"wrong"))),
        ("cutEpoch", json!(s.cut_epoch + 1)),
        ("cutId", json!(Uuid::new_v4())),
        ("wid", json!(s.wid)),
        ("wecom_inventory_sha256", json!(digest(raw.as_bytes()))),
    ] {
        let mut forged = g.clone();
        forged[field] = bad;
        assert!(
            bind(&control, &s, &mut forged, true, owners).is_err(),
            "{field}"
        );
        assert!(!dest.exists());
    }
    #[cfg(unix)]
    {
        // The template, owner_ref and every child of config/ agree with
        // each other. A different trusted role must still be rejected.
        assert_eq!(
            bind(&control, &s, &mut g.clone(), true, owners.other_edge()),
            Err(Failure::Permission)
        );
        assert!(!dest.exists());
    }
    let routes = public.join("edge-routes.sqlite");
    fs::write(&routes, b"other").unwrap();
    assert!(bind(&control, &s, &mut g, true, owners).is_err());
    fs::write(&routes, b"frozen").unwrap();
    let mut initial = g.clone();
    bind(&control, &s, &mut initial, true, owners).unwrap();
    assert_eq!(initial["wecom_inventory"], json!(dest));
    assert_eq!(initial["wecom_inventory_sha256"], digest(raw.as_bytes()));
    assert_eq!(fs::read(&dest).unwrap(), raw.as_bytes());
    write(
        &config.join(format!("edge-{}.json", s.cut_id)),
        b"published",
    )
    .unwrap();
    bind(&control, &s, &mut g.clone(), false, owners).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        assert_eq!(
            owners
                .other_edge()
                .inventory(&dest, raw.len() as u64, &digest(raw.as_bytes())),
            Err(Failure::Permission)
        );
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o400)).unwrap();
        bind(&control, &s, &mut g.clone(), false, owners).unwrap();
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(bind(&control, &s, &mut g.clone(), true, owners).is_err());
        fs::remove_file(&dest).unwrap();
        symlink(public.join(SOURCE), &dest).unwrap();
        assert!(bind(&control, &s, &mut g.clone(), true, owners).is_err());
        fs::remove_file(&dest).unwrap();
        write(&dest, raw.as_bytes()).unwrap();
    }
    // The same JSON under another byte encoding cannot become the
    // expected digest just because it was found at the destination.
    fs::write(&dest, format!("{raw}\n")).unwrap();
    assert_eq!(
        bind(&control, &s, &mut g.clone(), false, owners),
        Err(Failure::Stale)
    );
    fs::write(&dest, b"changed").unwrap();
    assert!(bind(&control, &s, &mut g.clone(), true, owners).is_err());
    assert_eq!(fs::read(&dest).unwrap(), b"changed");
    fs::remove_file(&dest).unwrap();
    assert!(bind(&control, &s, &mut g, true, owners).is_err());
    assert!(!dest.exists());
}
