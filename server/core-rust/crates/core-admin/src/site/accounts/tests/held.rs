use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

// Synthetic peer at the adapter boundary only. Exercise the production file,
// receipt, request/response, journal and launch preparation paths below.
pub(super) struct Guarded {
    node: LiveNode,
    pending: install::Pending,
    fault: &'static str,
    raced: AtomicBool,
    marker: PathBuf,
}
pub(super) fn empty_peer(x: &Sample, writable: bool) -> Guarded {
    Guarded {
        node: LiveNode {
            uid: x.uid,
            writable,
        },
        pending: BTreeMap::new(),
        fault: "ok",
        raced: AtomicBool::new(false),
        marker: x.data().join("unused"),
    }
}

pub(super) fn returning(site: &mut Site, req: &mut Request) {
    let s = &mut req.state;
    s.begin_return();
    s.next = Step::StartNode;
    s.pending = true;
    req.epoch = s.epoch();
    site.wid = s.wid;
    site.edge = s.edge;
    site.release = s.release.clone();
    site.initial_epoch = s.cut_epoch;
    site.postgres.source.database = format!("nexbot_{}", s.cut_id.simple());
    s.config_digest = Some(site.fingerprint().unwrap());
    files::generation(&req.root, s).unwrap();
    Journal::init(&req.root, s).unwrap();
}

pub(super) fn arm(session: &Session<'_>) {
    session
        .stage_stopped(false, |path| {
            install::check_accounts(path, &session.ops.issuer)
        })
        .unwrap();
}
impl Machine for Guarded {
    fn targets(&self) -> mode::Targets {
        self.node.targets()
    }
    fn local_health(&self) -> Result<()> {
        Ok(())
    }
    fn guard(&self) -> Option<&dyn isolation::Guard> {
        (self.fault != "absent").then_some(self)
    }
    fn run(&self, tool: &str, args: &[&str]) -> Result<(i32, String, String)> {
        if tool == "/bin/launchctl" && args.last() == Some(&self.targets().database) {
            return Ok((113, String::new(), "Could not find service".into()));
        }
        if tool == "/usr/sbin/lsof" && args.contains(&"-t") {
            let paths: Vec<_> = args.iter().skip_while(|p| **p != "--").skip(1).collect();
            assert!(!paths.is_empty());
            for pair in paths.chunks(2) {
                assert_eq!(pair.len(), 2);
                assert!(pair[0].ends_with("core.db") && pair[1].ends_with("runtime.db"));
                assert!(
                    self.pending
                        .keys()
                        .any(|k| pair.iter().all(|p| p.contains(k)))
                );
            }
            return if self.fault == "open"
                || (self.fault == "opened_late" && self.raced.load(Ordering::SeqCst))
            {
                Ok((0, "70222\n".into(), String::new()))
            } else {
                Ok((1, String::new(), String::new()))
            };
        }
        if tool == "/usr/sbin/lsof" && args.contains(&"-Fpfan") {
            assert!(
                !args
                    .iter()
                    .any(|a| self.pending.keys().any(|k| a.contains(k)))
            );
        }
        self.node.run(tool, args)
    }
}
impl isolation::Guard for Guarded {
    fn prepare(&self, ops: &Operations, s: &State) -> Result<String> {
        assert!(s.rollback_id.is_some());
        assert_eq!(ops.uid, self.node.uid);
        Ok(digest(if self.fault == "changed_build" {
            b"other"
        } else {
            b"guard"
        }))
    }
    fn publish(&self, _ops: &Operations, _s: &State, gate: &str) -> Result<()> {
        if self.fault == "stale_gate" || gate != digest(b"guard") {
            return Err(Failure::Isolation);
        }
        Ok(())
    }
    fn inspect(&self, request: &[u8]) -> Result<isolation::PeerReply> {
        let challenge: Value = serde_json::from_slice(request).unwrap();
        assert!(challenge.get("keys").is_none());
        let rows: Vec<_> = self
            .pending
            .iter()
            .map(|(key, state)| {
                json!({
                    "key":key,"state":state,"admission":"pending_deletion_409","dispatch":"unreachable"
                })
            })
            .collect();
        let mut report = json!({"challenge":challenge,"observed_ms":now(),"rows":rows});
        let mut pid = 70144;
        let mut uid = self.node.uid;
        match self.fault {
            "peer" => pid += 1,
            "user" => uid += 1,
            "stale_cache" => report["rows"][0]["dispatch"] = json!("cached"),
            "nonce" => report["challenge"]["nonce"] = json!(Uuid::new_v4()),
            "boot" => report["challenge"]["boot"] = json!(Uuid::new_v4()),
            "epoch" => report["challenge"]["epoch"] = json!(900),
            "rollback" => report["challenge"]["rollback_id"] = json!(Uuid::new_v4()),
            "cut" => report["challenge"]["cut_id"] = json!(Uuid::new_v4()),
            "stale" => report["observed_ms"] = json!(now() - 60_000),
            "loaded" => report["rows"][0]["loaded"] = json!(true),
            "read" => report["rows"][0]["admission"] = json!("unauthorized"),
            "write" => report["rows"][0]["dispatch"] = json!("ok"),
            "crossed" => report["rows"][0]["key"] = json!(key(38)),
            "wrong_state" => report["rows"][0]["state"] = json!("confirmed"),
            "duplicate" => report["rows"][1] = report["rows"][0].clone(),
            "partial" => {
                report["rows"].as_array_mut().unwrap().pop();
            }
            "race" => files::save(&self.marker, &json!({"key":key(0),"state":"prepared"}))?,
            _ => {}
        }
        self.raced.store(true, Ordering::SeqCst);
        Ok(isolation::PeerReply {
            pid,
            uid,
            body: serde_json::to_vec(&report).unwrap(),
        })
    }
}

fn activity(dir: &Path) {
    Connection::open(dir.join("core.db"))
        .unwrap()
        .execute_batch("CREATE TABLE tasks(status); CREATE TABLE outbox_events(status);")
        .unwrap();
}
fn marker(dir: &Path, n: usize, status: &str) -> PathBuf {
    let trash = dir.join("deleted-workspaces");
    files::directory(&trash).unwrap();
    let p = trash.join(format!("{}.json", key(n)));
    files::save(
        &p,
        &json!({"key":key(n),"state":status,"subject":n.to_string(),"at":now()}),
    )
    .unwrap();
    p
}

fn run(switched: bool, late: bool) {
    let x = Sample::new();
    x.add(0);
    x.add(1);
    let (mut site, mut req) = probe_request(&x);
    if switched {
        x.stop(&mut req.state).unwrap();
    }
    // Registration after the last successful inventory. The held user must be
    // challenged, and the active user must really have writable handles.
    x.add(2);
    x.add(3);
    for dir in [x.data(), x.dir(1), x.dir(3)] {
        activity(&dir);
    }
    let extra_marker = marker(&x.data(), 2, "prepared");
    let mut ops = operations(&x);
    ops.node = "/usr/local/bin/node".into();
    req.root = x.tmp.path().join("control");
    files::directory(&req.root).unwrap();
    files::directory(&x.tmp.path().join("permits")).unwrap();
    let dir = files::generation(&req.root, &req.state).unwrap();
    let s = &mut req.state;
    s.switched = switched;
    if switched {
        let scope = target::legacy_dir(&req.root, s.cut_id).unwrap();
        fs::create_dir_all(&scope).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&scope, fs::Permissions::from_mode(0o700)).unwrap();
        }
        ops.legacy_directory = scope.join("legacy-directory.db");
        let reg = Connection::open(&ops.legacy_directory).unwrap();
        reg.execute_batch(
            "CREATE TABLE enrollment(wid,key,subject); CREATE TABLE quarantine(wid,held);",
        )
        .unwrap();
        for n in [2, 3] {
            let wid = Uuid::new_v4().to_string();
            reg.execute(
                "INSERT INTO enrollment VALUES(?,?,?)",
                [wid.clone(), key(n), n.to_string()],
            )
            .unwrap();
            if n == 2 {
                reg.execute("INSERT INTO quarantine VALUES(?,1)", [wid])
                    .unwrap();
            } else {
                Connection::open(x.dir(n).join("core.db"))
                    .unwrap()
                    .execute("UPDATE workspaces SET core_id=?", [wid])
                    .unwrap();
            }
        }
        s.public_live_ms = Some(now());
    }
    s.begin_return();
    // The return generation persists after all short-lived samples expire.
    s.rollback_ms = Some(now() - 1_200_000);
    s.next = Step::StartNode;
    s.pending = true;
    s.pg_offline = true;
    site.wid = s.wid;
    site.edge = s.edge;
    site.release = s.release.clone();
    site.initial_epoch = s.cut_epoch;
    site.postgres.source.database = format!("nexbot_{}", s.cut_id.simple());
    s.config_digest = Some(site.fingerprint().unwrap());
    let candidate = if switched {
        s.attempt = Some(Uuid::new_v4());
        let path = s.candidate_dir(&dir).unwrap();
        // A candidate is private controller storage even on hosts with umask 022.
        files::directory(&path).unwrap();
        for name in ["core.db", "runtime.db"] {
            files::create(&path.join(name)).unwrap();
        }
        pair(&path, "main");
        activity(&path);
        marker(&path, 0, "unknown");
        for name in ["report.json", "verify.json"] {
            files::save(&path.join(name), &json!({})).unwrap();
        }
        s.candidate = Some(return_check::Candidate::measure(&path).unwrap());
        s.report_hash = Some(return_check::reports_hash(&path).unwrap());
        Some(path)
    } else {
        marker(&x.data(), 0, "unknown");
        assert!(x.stop(&mut s.clone()).is_err());
        None
    };
    s.returned_accounts = Some(s.accounts.clone());
    req.epoch = s.epoch();
    req.command = "perform".into();
    let armed = dir.join(format!("armed-{}.json", req.epoch));
    let mut journal = Journal::init(&req.root, &req.state).unwrap();
    let live_marker = x
        .data()
        .join("deleted-workspaces")
        .join(format!("{}.json", key(0)));
    let peer = |fault| Guarded {
        node: LiveNode {
            uid: x.uid,
            writable: fault != "read_only",
        },
        fault,
        pending: if fault == "retired" {
            BTreeMap::new()
        } else {
            BTreeMap::from([
                (key(0), install::PendingState::Unknown),
                (key(2), install::PendingState::Prepared),
            ])
        },
        raced: AtomicBool::new(false),
        marker: live_marker.clone(),
    };
    let stage = |fault, restart| {
        let machine = peer(fault);
        let session = Session {
            machine: &machine,
            site: &site,
            ops: &ops,
            req: &req,
            dir: dir.clone(),
        };
        session.stage_stopped(restart, |path| {
            if path == ops.data {
                install::check_accounts(path, &ops.issuer)
            } else {
                install::preflight_candidate(path, &ops.data, &ops.issuer)
            }
        })
    };
    if late {
        assert!(!switched && req.state.stopped_ms.is_none());
        fs::rename(&live_marker, dir.join("late-zero")).unwrap();
        fs::rename(&extra_marker, dir.join("late-two")).unwrap();
        activity(&x.dir(0));
        activity(&x.dir(2));
        assert_eq!(stage("stale_gate", false), Err(Failure::Isolation));
        assert!(!armed.exists());
        stage("retired", false).unwrap();
        let initial: Value = files::json(&armed).unwrap();
        assert_eq!(initial["isolation"]["gate_sha256"], digest(b"guard"));
        assert_eq!(initial["isolation"]["pending"], json!({}));
    } else {
        let before = files::live_hash(&ops.data.join("core.db")).unwrap();
        // A pending marker present only in the new image must block an
        // unsupported build before either primary file can be replaced.
        fs::rename(&extra_marker, dir.join("extra")).unwrap();
        assert_eq!(
            stage("absent", false),
            Err(Failure::NodeIsolationProbeUnavailable)
        );
        fs::rename(dir.join("extra"), &extra_marker).unwrap();
        assert_eq!(stage("open", false), Err(Failure::Isolation));
        assert_eq!(stage("stale_gate", false), Err(Failure::Isolation));
        assert!(!armed.exists());
        assert_eq!(before, files::live_hash(&ops.data.join("core.db")).unwrap());
        if let Some(c) = &candidate {
            assert!(!c.join("published.json").exists());
            assert!(!live_marker.exists());
        }
        files::save(
            &extra_marker,
            &json!({"key":key(2),"state":"prepared","objects":[2]}),
        )
        .unwrap();
        assert_eq!(stage("ok", false), Err(Failure::Isolation));
        marker(&x.data(), 2, "prepared");
        stage("ok", false).unwrap();
        assert!(armed.is_file() && live_marker.is_file() && x.dir(0).is_dir() && x.dir(2).is_dir());
    }
    let inspect = |fault, req: &Request| -> Result<Health> {
        let machine = peer(fault);
        let session = Session {
            machine: &machine,
            site: &site,
            ops: &ops,
            req,
            dir: dir.clone(),
        };
        session.current(false)?;
        let seen = session.processes_now()?;
        let (wire, roster, measured) = session.inspect_request(&seen, now())?;
        let output = crate::probes::validate_wire("inspect", &serde_json::to_vec(&wire).unwrap())
            .map_err(|_| Failure::Health)?
            .ok_or(Failure::Health)?;
        if fault == "late_marker" {
            marker(&x.data(), 0, "prepared");
        }
        session.accept_inspection(
            &seen,
            &roster,
            measured.as_ref(),
            serde_json::from_value(output).unwrap(),
        )
    };
    if late {
        assert_eq!(inspect("retired", &req).unwrap().other_accounts_healthy, 2);
        fs::rename(dir.join("late-zero"), &live_marker).unwrap();
        fs::rename(dir.join("late-two"), &extra_marker).unwrap();
    }
    let h = inspect("ok", &req).unwrap();
    assert_eq!(
        (
            h.other_accounts_healthy,
            h.quarantined_accounts_denied,
            h.accounted()
        ),
        (1, 1, 2)
    );
    assert_eq!(h.postgres, Process::Disabled);
    for fault in [
        "absent",
        "changed_build",
        "open",
        "opened_late",
        "peer",
        "user",
        "cut",
        "boot",
        "epoch",
        "rollback",
        "stale",
        "nonce",
        "stale_cache",
        "loaded",
        "read",
        "write",
        "crossed",
        "wrong_state",
        "duplicate",
        "partial",
        "read_only",
        "race",
    ] {
        assert!(inspect(fault, &req).is_err(), "{fault}");
    }
    marker(&x.data(), 0, "unknown");
    assert_eq!(inspect("late_marker", &req), Err(Failure::Isolation));
    marker(&x.data(), 0, "unknown");
    // Receipt lost after the first Node writes. A stopped restart can only
    // checkpoint those writes, even if the old candidate is unavailable.
    Connection::open(ops.data.join("core.db"))
        .unwrap()
        .execute_batch("INSERT INTO tasks VALUES('running')")
        .unwrap();
    if let Some(c) = candidate {
        fs::rename(c, x.tmp.path().join("saved-candidate")).unwrap();
    }
    assert_eq!(stage("ok", false), Err(Failure::Stale));
    stage("ok", true).unwrap();
    assert_eq!(inspect("ok", &req).unwrap().node_tasks, 1);
    if late {
        // The running generation may acquire new holds. Do not replace its
        // original empty guard or relaunch to install a new credential.
        let receipt: Value = files::json(&armed).unwrap();
        assert_eq!(receipt["isolation"]["pending"], json!({}));
        let mut state = req.state.clone();
        state.next = Step::Preserve;
        state.phase = Phase::NodeActive;
        state.returned_ms = Some(now());
        state.pending = false;
        struct Preserve;
        impl Driver for Preserve {
            fn execute(&mut self, s: &mut State, _: bool) -> Result<()> {
                assert_eq!(s.next, Step::Preserve);
                s.preserved = true;
                Ok(())
            }
        }
        journal.append(&state).unwrap();
        let verify = |s: &State| {
            inspect(
                "ok",
                &Request {
                    root: req.root.clone(),
                    version: 2,
                    scope: "first-cut".into(),
                    command: "status".into(),
                    state: s.clone(),
                    epoch: s.epoch(),
                },
            )
        };
        assert_eq!(verify(&state).unwrap().quarantined_accounts_denied, 1);
        advance(&mut journal, &mut state, &mut Preserve).unwrap();
        assert_eq!(state.next, Step::Complete);
        assert_eq!(verify(&state).unwrap().node_tasks, 1);
        next_cut(&req.root, &site, &mut journal, &state, || verify(&state)).unwrap();
        return;
    }
    fs::rename(&live_marker, dir.join("saved-marker")).unwrap();
    assert_eq!(inspect("ok", &req), Err(Failure::Isolation));
    fs::rename(dir.join("saved-marker"), &live_marker).unwrap();
    // A replacement can have the very same directory name, issuer,
    // subject, core id and table contents. A different inode still fails.
    let replacement = x.tmp.path().join("replacement-held");
    pair(&replacement, "2");
    x.remove(2);
    assert!(inspect("ok", &req).is_err());
    fs::rename(&replacement, x.dir(2)).unwrap();
    assert_eq!(inspect("ok", &req), Err(Failure::Isolation));
    fs::rename(x.dir(2), &replacement).unwrap();
    fs::rename(x.tmp.path().join("removed-2"), x.dir(2)).unwrap();
    inspect("ok", &req).unwrap();
    if !switched {
        // A later confirmed retirement removes the live target, never the
        // original build pin. The controller must still reject a changed image.
        for n in [0, 2] {
            fs::rename(
                x.data()
                    .join("deleted-workspaces")
                    .join(format!("{}.json", key(n))),
                dir.join(format!("retired-{n}")),
            )
            .unwrap();
            x.retire(n);
        }
        let checked = inspect("retired", &req).unwrap();
        assert_eq!(
            (
                checked.quarantined_accounts_denied,
                checked.retired_accounts
            ),
            (0, 1)
        );
        assert_eq!(stage("changed_build", true), Err(Failure::Isolation));
        stage("retired", true).unwrap();
        assert!(inspect("changed_build", &req).is_err());
        // A replacement directory for even a non-frozen retirement is unsafe.
        x.add(2);
        assert!(inspect("retired", &req).is_err());
        fs::rename(x.dir(2), dir.join("replacement")).unwrap();
        x.add(4);
        activity(&x.dir(4));
    }
    struct Finish<'a>(&'a dyn Fn(&State) -> Result<Health>);
    impl Driver for Finish<'_> {
        fn execute(&mut self, s: &mut State, _: bool) -> Result<()> {
            match s.next {
                Step::StartNode => {
                    (self.0)(s)?;
                }
                Step::Preserve => {
                    // The database is offline. Node can recover independently,
                    // but this does not acknowledge retention of the PG target.
                    assert!(s.pg_offline && s.needs_preservation());
                }
                _ => panic!("replayed handback"),
            }
            Ok(())
        }
    }
    let verify = |s: &State| {
        let req = Request {
            state: s.clone(),
            root: req.root.clone(),
            command: "status".into(),
            version: 2,
            scope: "first-cut".into(),
            epoch: s.epoch(),
        };
        inspect(if switched { "ok" } else { "retired" }, &req)
    };
    let mut state = req.state.clone();
    drive(&mut journal, &mut state, &mut Finish(&verify)).unwrap();
    assert_eq!(state.next, Step::Complete);
    assert_eq!(verify(&state).unwrap().node_tasks, 1);
    assert!(matches!(
        next_cut(&req.root, &site, &mut journal, &state, || verify(&state)),
        Err(Failure::Stale)
    ));
    if switched {
        let mut done = state.clone();
        done.preserved = true;
        journal.append(&done).unwrap();
        let next = next_cut(&req.root, &site, &mut journal, &done, || verify(&done)).unwrap();
        assert_ne!(state.cut_id, next.cut_id);
        assert!(x.scan().is_err());
        return;
    }
    // Model the separate retention receipt once PG is back.
    state.preserved = true;
    journal.append(&state).unwrap();
    let next = next_cut(&req.root, &site, &mut journal, &state, || verify(&state)).unwrap();
    assert_ne!(state.cut_id, next.cut_id);
    assert!(x.scan().unwrap().contains_key(&legacy_id(&key(4))));
}
#[test]
fn pending_after_gateway_requires_live_guard_and_preserves_armed_writes() {
    run(true, false);
}
#[test]
fn pending_at_stop_can_return_without_pg_or_a_candidate() {
    run(false, false);
}

#[test]
fn enrolled_accounts_are_checked_without_held_and_never_replace_the_frozen_roster() {
    let x = Sample::new();
    let (mut site, mut req) = probe_request(&x);
    x.stop(&mut req.state).unwrap();
    req.root = x.tmp.path().join("control");
    files::directory(&req.root).unwrap();
    files::directory(&x.tmp.path().join("permits")).unwrap();
    req.state.begin_return();
    req.state.next = Step::StartNode;
    req.state.returned_accounts = Some(Accounts::new());
    returning(&mut site, &mut req);
    let dir = files::generation(&req.root, &req.state).unwrap();
    let mut ops = operations(&x);
    ops.node = "/usr/local/bin/node".into();
    let scope = target::legacy_dir(&req.root, req.state.cut_id).unwrap();
    fs::create_dir_all(&scope).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&scope, fs::Permissions::from_mode(0o700)).unwrap();
    }
    ops.legacy_directory = scope.join("legacy-directory.db");
    let reg = Connection::open(&ops.legacy_directory).unwrap();
    reg.execute_batch(
        "CREATE TABLE enrollment(wid,key,subject); CREATE TABLE quarantine(wid,held);",
    )
    .unwrap();
    let id = Uuid::new_v4();
    assert_ne!(id, legacy_id(&key(3)));
    reg.execute(
        "INSERT INTO enrollment VALUES(?,?,'3')",
        [id.to_string(), key(3)],
    )
    .unwrap();
    let machine = empty_peer(&x, true);
    let session = Session {
        machine: &machine,
        site: &site,
        ops: &ops,
        req: &req,
        dir: dir.clone(),
    };
    assert!(session.inventory(None).is_err());
    x.add(3);
    assert!(session.inventory(None).is_err());
    let c = Connection::open(x.dir(3).join("core.db")).unwrap();
    c.execute("UPDATE workspaces SET core_id=?", [id.to_string()])
        .unwrap();
    drop(c);
    activity(&x.dir(3));
    activity(&x.data());
    Connection::open(x.dir(3).join("core.db"))
        .unwrap()
        .execute_batch("INSERT INTO tasks VALUES('running')")
        .unwrap();
    x.add(5);
    assert!(session.inventory(None).is_err());
    x.remove(5);
    let original = session.inventory(None).unwrap();
    assert_eq!(original.additional(&req.state).count(), 1);
    reg.execute("INSERT INTO quarantine VALUES(?,1)", [id.to_string()])
        .unwrap();
    assert!(session.inventory(None).is_err());
    marker(&x.data(), 3, "unknown");
    assert!(session.inventory(None).is_ok());
    // A cancelled registration is not an active workspace. Its empty
    // directory must still belong to this registration and this issuer.
    empty_workspace_sample(&x);
    let unused = Uuid::new_v4();
    reg.execute(
        "INSERT INTO enrollment VALUES(?,?,'1')",
        [unused.to_string(), key(1)],
    )
    .unwrap();
    assert!(session.inventory(None).is_err());
    let disconnected = Connection::open(x.dir(1).join("core.db")).unwrap();
    disconnected
        .execute("UPDATE workspaces SET core_id=?", [unused.to_string()])
        .unwrap();
    disconnected
        .execute_batch(
            "CREATE TABLE legacy_nonces(nonce,request_id,deadline);
      CREATE TABLE legacy_grants(id,request_hash,session_id,pending_hash,reply,until_ms);
      INSERT INTO legacy_nonces VALUES('n','r',1);
      INSERT INTO legacy_grants VALUES('g','h','','',NULL,0);",
        )
        .unwrap();
    assert_eq!(
        session
            .inventory(None)
            .unwrap()
            .additional(&req.state)
            .count(),
        0
    );
    disconnected
        .execute_batch("UPDATE identity_provider SET base_url='other'")
        .unwrap();
    assert!(session.inventory(None).is_err());
    disconnected.execute_batch("UPDATE identity_provider SET base_url='issuer';
       INSERT OR IGNORE INTO memberships(workspace_id,user_id,status,created_at) VALUES('personal','local-owner','active',1);
       INSERT INTO user_sessions(id,workspace_id,user_id,token_hash,protocol,revocation_mode,created_at,expires_at)
       VALUES('desktop-owner','personal','local-owner',lower(hex(zeroblob(32))),'local','local',1,2);").unwrap();
    assert!(session.inventory(None).is_err());
    assert_eq!(
        registered_identity(
            &x.dir(1),
            "issuer",
            &key(1),
            x.uid,
            false,
            Some((unused, true))
        )
        .unwrap(),
        None
    );
    disconnected
        .execute_batch("DELETE FROM user_sessions")
        .unwrap();
    session.inventory(None).unwrap();
    // All assertions above concern the sealed image before takeover.
    // Reset the synthetic pending deletion and its matching registry entry
    // before starting the ordinary service in the same fixture.
    reg.execute("DELETE FROM quarantine WHERE wid=?", [id.to_string()])
        .unwrap();
    fs::rename(
        x.data()
            .join("deleted-workspaces")
            .join(format!("{}.json", key(3))),
        dir.join("pending-before-start"),
    )
    .unwrap();
    drop(disconnected);
    arm(&session);
    let (_, roster) = session.probe_context(Traffic::Node).unwrap();
    let measured = session
        .node_sample(&session.processes_now().unwrap(), &roster, now())
        .unwrap();
    assert_eq!((measured.node_tasks, measured.accounted()), (1, 0));
    reg.execute("INSERT INTO quarantine VALUES(?,1)", [id.to_string()])
        .unwrap();
    assert!(session.inventory(None).is_err());
    marker(&x.data(), 3, "unknown");
    session.inventory(None).unwrap();
    reg.execute_batch("UPDATE enrollment SET subject='wrong'")
        .unwrap();
    assert!(session.inventory(None).is_err());
}

#[test]
fn cancelled_grant_is_distinct_from_receipts_sessions_or_unknown_payloads() {
    let x = Sample::new();
    empty_workspace_sample(&x);
    let c = Connection::open(x.dir(1).join("core.db")).unwrap();
    c.execute_batch(
        "CREATE TABLE legacy_nonces(nonce,request_id,deadline);
      CREATE TABLE legacy_grants(id,request_hash,session_id,pending_hash,reply,until_ms);
      INSERT INTO legacy_nonces VALUES('n','r',1);
      INSERT INTO legacy_grants VALUES('g','h','','',NULL,0);",
    )
    .unwrap();
    assert!(x.scan().unwrap().is_empty());
    for sql in [
        "UPDATE legacy_grants SET pending_hash='x'",
        "UPDATE legacy_grants SET reply='x'",
        "UPDATE legacy_grants SET session_id='s'",
        "UPDATE legacy_grants SET until_ms=1",
        "CREATE TABLE legacy_other(val);INSERT INTO legacy_other VALUES(1)",
    ] {
        c.execute_batch("SAVEPOINT edit").unwrap();
        c.execute_batch(sql).unwrap();
        assert!(!node_db::empty_store(&c).unwrap());
        c.execute_batch("ROLLBACK TO edit;RELEASE edit").unwrap();
    }
}

#[test]
fn manual_restart_without_a_stop_intent_binds_the_guard_before_later_holds() {
    run(false, true);
}

#[test]
fn abandoned_preflight_does_not_require_a_running_service_to_adopt_a_new_gate() {
    let x = Sample::new();
    let (site, mut req) = probe_request(&x);
    req.state.begin_return();
    req.state.next = Step::Preserve;
    req.state.phase = Phase::NodeActive;
    assert!(req.state.abandoned_before_stop());
    let live = LiveNode {
        uid: x.uid,
        writable: true,
    };
    let ops = operations(&x);
    let session = Session {
        site: &site,
        ops: &ops,
        req: &req,
        dir: x.tmp.path().to_owned(),
        machine: &live,
    };
    assert!(session.guard_plan(None).unwrap().is_none());
}
