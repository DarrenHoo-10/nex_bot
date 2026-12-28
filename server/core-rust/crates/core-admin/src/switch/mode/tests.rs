use super::*;
use serde_json::json;

fn config() -> (Site, Value) {
    let site: Site =
        serde_json::from_str(include_str!("../../../../../ops/site.example.json")).unwrap();
    let ops =
        serde_json::from_str(include_str!("../../../../../ops/operations.example.json")).unwrap();
    (site, ops)
}

#[test]
fn missing_mode_is_production_and_mode_is_immutable_across_resume() {
    let (site, _) = config();
    let mut v = serde_json::to_value(site).unwrap();
    v.as_object_mut().unwrap().remove("mode");
    let mut site: Site = serde_json::from_value(v).unwrap();
    assert_eq!(site.mode, Mode::Production);
    let installed = site.fingerprint().unwrap();
    site.mode = Mode::Drill;
    assert_ne!(site.fingerprint().unwrap(), installed);
    let mut v = serde_json::to_value(site).unwrap();
    v["mode"] = json!("test");
    assert!(serde_json::from_value::<Site>(v).is_err());
}

#[test]
fn rejects_each_shared_production_resource_and_traversal() {
    let (production, old) = config();
    let base = Path::new(DRILL);
    let root = base.join("control");
    let mut drill: Site = serde_json::from_str(
        &serde_json::to_string(&production)
            .unwrap()
            .replace(PRODUCTION, DRILL),
    )
    .unwrap();
    drill.mode = Mode::Drill;
    drill.postgres.source.port = 56432;
    drill.postgres.restore.port = 56433;
    let mut ops: Value = serde_json::from_str(&old.to_string().replace(PRODUCTION, DRILL)).unwrap();
    ops["label"] = json!("cn.nexorai.drill.node");
    ops["job_prefix"] = json!(PREFIX);
    ops["http_port"] = json!(18799);
    ops["plist"] = json!(base.join("launchd/cn.nexorai.drill.node.plist"));
    assert_eq!(
        layout(&drill, &root, &ops, base).unwrap(),
        base.join("source/.nexbot-drill")
    );
    assert!(layout(&drill, &Path::new(PRODUCTION).join("control"), &ops, base).is_err());
    for k in [
        "data",
        "label",
        "job_prefix",
        "http_port",
        "pg_data",
        "legacy_socket",
        "plist",
        "vault",
        "export_directory",
    ] {
        let mut shared = ops.clone();
        shared[k] = old[k].clone();
        assert!(layout(&drill, &root, &shared, base).is_err(), "{k}");
    }
    for k in ["source", "restore"] {
        for field in ["port", "socket"] {
            let mut v = serde_json::to_value(&drill).unwrap();
            v["postgres"][k][field] =
                serde_json::to_value(&production).unwrap()["postgres"][k][field].clone();
            assert!(layout(&serde_json::from_value(v).unwrap(), &root, &ops, base).is_err());
        }
    }
    ops["export_key"] = json!(base.join("../nexbot-local/control/key"));
    assert!(layout(&drill, &root, &ops, base).is_err());
}

#[test]
fn bootstrap_waives_only_missing_handbacks() {
    use Fact::*;
    let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 1).unwrap();
    s.next = Step::Preflight;
    s.expected_files = 2;
    s.backup_hash = Some(digest(b"sqlite"));
    s.before_pg = Some(digest(b"pg"));
    s.config_digest = Some(digest(b"site"));
    let mut facts: BTreeSet<_> = GATES
        .iter()
        .flat_map(|(group, _)| group.iter().copied())
        .collect();
    facts.extend([NodeOnly, NoTasks, RootKeyMatched, MappingReady]);
    facts.remove(&OfflineReturn);
    let mut proof = Evidence {
        cut_id: s.cut_id,
        epoch: s.epoch(),
        release: s.release.clone(),
        step: s.next,
        observed_ms: now(),
        stop: None,
        installed: None,
        restart: None,
        other_accounts: BTreeSet::new(),
        report_hash: None,
        report: None,
        facts,
        audit: Some(Audit {
            backup_hash: s.backup_hash.clone().unwrap(),
            pg_hash: s.before_pg.clone().unwrap(),
            restored_files: 2,
            restore_errors: 0,
            flows: MAIN_FLOWS
                .iter()
                .map(|flow| FlowSample {
                    flow: *flow,
                    observed_ms: now() - 71 * 3600_000,
                    passed: 1,
                    failed: 0,
                })
                .collect(),
            resources: (1..=6)
                .map(|class| ResourceSample {
                    class,
                    key: digest(&[class]),
                    node: 1,
                    rust: 0,
                    unresolved: 0,
                })
                .collect(),
            active_workers: 0,
            unconfirmed_starts: 0,
            isolation: vec![],
            drills: vec![],
            isolation_ms: now(),
            config_digest: s.config_digest.clone().unwrap(),
        }),
    };
    let verify = |p: &Evidence| p.verify_for(&s, "", &BTreeSet::new(), Mode::Drill);
    let record = verify(&proof).unwrap().unwrap();
    assert!(record.missing_offline && record.missing_online);
    assert_eq!(proof.verify(&s, "", &BTreeSet::new()), Err(Failure::Drill));
    proof.facts.insert(OfflineReturn);
    assert_eq!(proof.verify(&s, "", &BTreeSet::new()), Err(Failure::Drill));
    proof.facts.remove(&KeysVerified);
    assert_eq!(verify(&proof), Err(Failure::Backup));
    proof.facts.insert(KeysVerified);
    proof.audit.as_mut().unwrap().active_workers = 1;
    assert_eq!(verify(&proof), Err(Failure::SingleWriter));
    proof.audit.as_mut().unwrap().active_workers = 0;
    proof.audit.as_mut().unwrap().drills.push(Drill {
        id: Uuid::new_v4(),
        wid: s.wid,
        edge: s.edge,
        offline: true,
        result: 1,
        replays: 0,
        release: s.release.clone(),
        supervisor_sha256: digest(b"ops"),
        config_digest: digest(b"other"),
        pg_system_id: 10,
        completed_ms: now(),
        report_hash: digest(b"report"),
    });
    assert_eq!(verify(&proof), Err(Failure::Drill));
    assert!(!fresh(now() - 72 * 3600_000 - 1));
    assert!(!fresh(now() + 10_000));
}

#[test]
fn rehearsal_ids_are_independent_and_the_roster_is_large_enough() {
    let s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 1).unwrap();
    let prod = BTreeSet::from([Uuid::new_v4(), Uuid::new_v4()]);
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    assert!(separate(a, b, &s, &prod));
    assert!(!separate(s.wid, b, &s, &prod));
    assert!(!separate(s.edge, b, &s, &prod));
    assert!(!separate(a, a, &s, &prod));
    assert!(!representative(&BTreeSet::from([a]), &s, &prod));
    assert!(!representative(&BTreeSet::from([a, s.wid]), &s, &prod));
    assert!(!representative(&prod, &s, &prod));
    assert!(representative(&BTreeSet::from([a, b]), &s, &prod));
}
