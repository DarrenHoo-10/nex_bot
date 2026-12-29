use super::*;

struct Sample {
    tmp: files::Temporary,
    primary: String,
    uid: u32,
}

fn pair(path: &Path, subject: &str) {
    files::directory(path).unwrap();
    let db = Connection::open(path.join("core.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE identity_provider(external_identity_id,base_url,connected);
        CREATE TABLE external_identities(id,issuer,user_id,subject,status,revoked_at);
        CREATE TABLE workspaces(owner_user_id,status,id,core_id);
        CREATE TABLE deleted_subjects(issuer,subject);
        INSERT INTO identity_provider VALUES(1,'issuer',1);",
    )
    .unwrap();
    db.execute(
        "INSERT INTO external_identities VALUES(1,'issuer',2,?,'active',NULL)",
        [subject],
    )
    .unwrap();
    db.execute(
        "INSERT INTO workspaces VALUES(2,'active','personal',?)",
        [subject],
    )
    .unwrap();
    Connection::open(path.join("runtime.db"))
        .unwrap()
        .execute_batch("CREATE TABLE history(id);")
        .unwrap();
}
fn key(n: usize) -> String {
    install::workspace_key("issuer", &n.to_string()).unwrap()
}
impl Sample {
    fn new() -> Self {
        let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let data = tmp.path().join("data");
        pair(&data, "main");
        files::directory(&data.join("account-workspaces")).unwrap();
        #[cfg(unix)]
        let uid = std::os::unix::fs::MetadataExt::uid(&fs::metadata(&data).unwrap());
        #[cfg(not(unix))]
        let uid = 501;
        Self {
            tmp,
            primary: install::workspace_key("issuer", "main").unwrap(),
            uid,
        }
    }
    fn data(&self) -> PathBuf {
        self.tmp.path().join("data")
    }
    fn dir(&self, n: usize) -> PathBuf {
        self.data().join("account-workspaces").join(key(n))
    }
    fn add(&self, n: usize) {
        pair(&self.dir(n), &n.to_string())
    }
    fn remove(&self, n: usize) {
        fs::rename(self.dir(n), self.tmp.path().join(format!("removed-{n}"))).unwrap();
    }
    fn retire(&self, n: usize) {
        self.remove(n);
        Connection::open(self.data().join("core.db"))
            .unwrap()
            .execute(
                "INSERT INTO deleted_subjects VALUES('issuer',?)",
                [n.to_string()],
            )
            .unwrap();
    }
    fn scan(&self) -> Result<Accounts> {
        scan(&self.data(), "issuer", &self.primary, self.uid)
    }
    fn prepared(&self) -> State {
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 1).unwrap();
        s.set_prepared(self.scan().unwrap()).unwrap();
        s
    }
    fn stop(&self, s: &mut State) -> Result<()> {
        let dir = files::generation(self.tmp.path(), s)?;
        stopped(&operations(self), s, &dir)
    }
}

#[test]
fn real_directories_include_zero_one_thirteen_and_seventeen() {
    let x = Sample::new();
    let mut expected = Accounts::new();
    for n in 0..=17 {
        if [0, 1, 13, 17].contains(&n) {
            let mut s = x.prepared();
            assert_eq!(s.accounts, expected);
            x.stop(&mut s).unwrap();
            assert_eq!(s.accounts, expected);
            assert_eq!(s.expected_accounts().len(), n);
            require(&x.data(), x.uid, &s.accounts).unwrap();
        }
        x.add(n);
        expected.insert(legacy_id(&key(n)), key(n));
    }
}
#[test]
fn signup_between_scans_gets_both_backups_before_import() {
    let x = Sample::new();
    x.add(0);
    let mut s = x.prepared();
    x.add(1);
    x.stop(&mut s).unwrap();
    let id = legacy_id(&key(1));
    assert_eq!(s.account_summary()["added"], json!([id]));
    let mut site: Site =
        serde_json::from_str(include_str!("../../../../../ops/site.example.json")).unwrap();
    site.inventory.main = x.data().join("core.db");
    site.inventory.runtime = x.data().join("runtime.db");
    site.inventory.forget_journal = x.data().join("forget-journal.json");
    let inv = site.inventory.for_accounts(&s.accounts).unwrap();
    let root = files::generation(x.tmp.path(), &s).unwrap();
    inv.snapshot(&root, &s, "primary").unwrap();
    let hash = inv.snapshot(&root, &s, "additions").unwrap();
    assert_eq!(inv.snapshot(&root, &s, "additions").unwrap(), hash);
    let dir = root.join("additions");
    assert!(dir.join(format!("{id}.db")).exists());
    let runtime = dir.join(format!("db_runtime_{}.db", id.simple()));
    assert!(runtime.exists());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
    fs::write(runtime, b"changed").unwrap();
    assert_eq!(inv.snapshot(&root, &s, "additions"), Err(Failure::Backup));
}
#[test]
fn deletion_between_scans_and_same_size_replacement_are_reported() {
    for replace in [false, true] {
        let x = Sample::new();
        x.add(0);
        let mut s = x.prepared();
        let before = s.clone();
        x.retire(0);
        if replace {
            x.add(1);
        }
        x.stop(&mut s).unwrap();
        assert_ne!(s.accounts_sha256, before.accounts_sha256);
        assert_eq!(s.account_summary()["removed"], json!([legacy_id(&key(0))]));
        assert_eq!(s.accounts.len(), usize::from(replace));
        assert_eq!(s.added(), s.accounts);
        let mut retry = before.clone();
        x.stop(&mut retry).unwrap();
        assert_eq!(retry.accounts, s.accounts);
        x.add(2);
        assert_eq!(x.stop(&mut before.clone()), Err(Failure::Stale));
        s.accounts.insert(legacy_id(&key(2)), key(2));
        assert_eq!(s.check_roster(), Err(Failure::Stale));
    }
}
#[test]
fn missing_or_wrong_owner_reports_exact_workspace_without_substitution() {
    let x = Sample::new();
    x.add(0);
    let mut s = x.prepared();
    x.stop(&mut s).unwrap();
    let id = legacy_id(&key(0));
    x.remove(0);
    x.add(1);
    assert_eq!(
        require(&x.data(), x.uid, &s.accounts),
        Err(Failure::Account(id))
    );
    fs::rename(x.dir(1), x.dir(0)).unwrap();
    assert_eq!(x.scan(), Err(Failure::roster(&key(0), false)));
    fs::remove_file(x.dir(0).join("runtime.db")).unwrap();
    assert_eq!(x.scan(), Err(Failure::roster(&key(0), false)));
    assert_eq!(
        require(&x.data(), x.uid, &s.accounts),
        Err(Failure::Account(id))
    );
}
#[test]
fn return_skips_only_confirmed_deletions_and_accepts_later_signups() {
    let x = Sample::new();
    x.add(0);
    x.add(1);
    let mut s = x.prepared();
    x.stop(&mut s).unwrap();
    x.remove(0);
    x.add(2);
    let copy = x.tmp.path().join("candidate");
    pair(&copy, "main");
    Connection::open(copy.join("core.db"))
        .unwrap()
        .execute("INSERT INTO deleted_subjects VALUES('issuer','0')", [])
        .unwrap();
    s.begin_return();
    s.returned_accounts = Some(remaining(&copy, "issuer", &s.accounts).unwrap());
    s.check_roster().unwrap();
    assert_eq!(s.accounts.len(), 2);
    assert_eq!(
        s.expected_accounts(),
        &Accounts::from([(legacy_id(&key(1)), key(1))])
    );
    require(&x.data(), x.uid, s.expected_accounts()).unwrap();
}

fn operations(x: &Sample) -> Operations {
    let mut ops: Operations =
        serde_json::from_str(include_str!("../../../../../ops/operations.example.json")).unwrap();
    ops.data = x.data();
    ops.uid = x.uid;
    ops.issuer = "issuer".into();
    ops.primary_account = x.primary.clone();
    ops.vault = ops.data.join("vault-key.bin");
    ops
}

#[test]
fn online_check_only_excludes_confirmed_removals_and_never_changes_the_drill() {
    let x = Sample::new();
    x.add(0);
    let mut s = x.prepared();
    let ops = operations(&x);
    x.remove(0);
    assert_eq!(
        x.stop(&mut s.clone()),
        Err(Failure::Account(legacy_id(&key(0))))
    );
    s.next = Step::Preflight;
    assert_eq!(
        ops.live_accounts(&s),
        Err(Failure::Account(legacy_id(&key(0))))
    );
    Connection::open(x.data().join("core.db"))
        .unwrap()
        .execute("INSERT INTO deleted_subjects VALUES('issuer','0')", [])
        .unwrap();
    assert!(ops.live_accounts(&s).unwrap().is_empty());
    assert_eq!(s.preflight_accounts().len(), 1);
    x.stop(&mut s).unwrap();
    assert!(s.accounts.is_empty());
    assert_eq!(s.preflight_accounts().len(), 1);
}

#[test]
fn legacy_config_uses_only_the_stopped_list_and_pins_new_keys() {
    let x = Sample::new();
    x.add(0);
    let mut s = x.prepared();
    x.retire(0);
    x.add(1);
    x.stop(&mut s).unwrap();
    let ops = operations(&x);
    use std::io::Write;
    files::create(&ops.vault)
        .unwrap()
        .write_all(&[19; 32])
        .unwrap();
    let legacy = x.tmp.path().join("legacy");
    files::directory(&legacy).unwrap();
    files::directory(&legacy.join("keys")).unwrap();
    files::save(
        &legacy.join("config.json"),
        &json!({
            "primaryWid":s.wid, "primaryKey":x.primary, "issuer":"issuer",
            "directory":ops.data.join("account-workspaces"),"socket":ops.legacy_socket,
            "cutEpoch":0,"accounts":[{"stale":true}]
        }),
    )
    .unwrap();
    let root = x.tmp.path().join("control");
    files::directory(&root).unwrap();
    files::directory(&root.join("inventory")).unwrap();
    files::save(
        &root.join("inventory/configuration.json"),
        &json!({"legacy":files::hash(&legacy.join("config.json")).unwrap()}),
    )
    .unwrap();
    let id = legacy_id(&key(1));
    let scope = legacy.join("cuts").join(s.cut_id.to_string());
    let secret = scope.join("keys").join(format!("{id}.bin"));
    for _ in 0..2 {
        publish(&root, &ops, &s).unwrap();
        let config: Value = files::json(&scope.join("config.json")).unwrap();
        assert_eq!(
            config["accounts"],
            json!([{"wid":id,"key":key(1),"keyFile":secret}])
        );
        assert_eq!(config["cutEpoch"], s.cut_epoch);
        assert_eq!(config["cutId"], json!(s.cut_id));
        assert_eq!(config["edgeWid"], json!(s.edge));
        assert_eq!(config["release"], s.release);
        assert_eq!(install::key(&secret).unwrap().len(), 32);
    }
    fs::write(&secret, [0; 32]).unwrap();
    assert_eq!(publish(&root, &ops, &s), Err(Failure::Account(id)));
}

#[test]
fn projection_removes_only_checkpointed_sidecars() {
    let x = Sample::new();
    x.add(1);
    let db = x.dir(1).join("core.db");
    let wal = x.dir(1).join("core.db-wal");
    let shm = x.dir(1).join("core.db-shm");
    fs::write(&wal, [1]).unwrap();
    fs::write(&shm, [2]).unwrap();
    assert_eq!(projection_source(&db), Err(Failure::SingleWriter));
    assert!(wal.exists() && shm.exists());
    fs::write(&wal, []).unwrap();
    projection_source(&db).unwrap();
    assert!(!wal.exists() && !shm.exists());
}

#[test]
fn wal_sources_are_read_after_checkpoint_without_new_sidecars() {
    let x = Sample::new();
    x.add(3);
    let dirs = [x.data(), x.dir(3)];
    for dir in &dirs {
        for name in ["core.db", "runtime.db"] {
            let file = dir.join(name);
            let db = Connection::open(&file).unwrap();
            db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE wal_probe(k); INSERT INTO wal_probe VALUES(7)").unwrap();
            assert!(node_db::immutable(&file).is_err());
        }
    }
    let mut s = x.prepared();
    x.stop(&mut s).unwrap();
    let before = |dir: &Path| -> BTreeSet<_> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect()
    };
    for dir in &dirs {
        let list = before(dir);
        for name in ["core.db", "runtime.db"] {
            let file = dir.join(name);
            let db = node_db::immutable(&file).unwrap();
            assert_eq!(
                db.query_row("SELECT k FROM wal_probe", [], |r| r.get::<_, i64>(0))
                    .unwrap(),
                7
            );
            let backup = x.tmp.path().join(Uuid::new_v4().to_string());
            backup::copy_database(&file, &backup, true).unwrap();
            for ext in ["-wal", "-shm", "-journal"] {
                assert!(!dir.join(format!("{name}{ext}")).exists());
            }
        }
        assert_eq!(list, before(dir));
    }
}

// Use the complete v143 DDL or a private copy of the synthetic Node-created
// fixture. Never open the source SQLite database through the controller.
fn empty_workspace_sample(x: &Sample) {
    let dir = x.dir(1);
    files::directory(&dir).unwrap();
    if let Some(sample) = std::env::var_os("CORE_EMPTY_NODE_FIXTURE") {
        for db in ["core.db", "runtime.db"] {
            for ext in ["", "-wal"] {
                let name = format!("{db}{ext}");
                let source = Path::new(&sample).join(&name);
                if ext.is_empty() || source.is_file() {
                    let mut input = fs::File::open(source).unwrap();
                    let mut output = files::create(&dir.join(name)).unwrap();
                    std::io::copy(&mut input, &mut output).unwrap();
                }
            }
        }
        return;
    }
    let db = Connection::open(dir.join("core.db")).unwrap();
    db.execute_batch(include_str!(
        "../../../../../fixtures/legacy/schema-143.sql"
    ))
    .unwrap();
    db.execute_batch("INSERT INTO identity_provider(id,type,base_url,display_name)
            VALUES(1,'nex-user','issuer','test');
        INSERT INTO users(id,display_name,status,created_at) VALUES('local-owner','Owner','active',1);
        INSERT INTO workspaces(id,core_id,owner_user_id,name,status,created_at)
            VALUES('personal','bootstrap','local-owner','Personal','active',1);
        INSERT INTO sync_state VALUES(1,0);
        INSERT INTO sync_events(kind,created_at) VALUES('state',1);
        INSERT INTO agent_bootstrap VALUES(1,1);
        INSERT INTO library_settings(id) VALUES(1);
        INSERT INTO group_defaults(id,rules) VALUES(1,'{}');
        INSERT INTO matter_sorting(id,since) VALUES(1,1);").unwrap();
    Connection::open(dir.join("runtime.db"))
        .unwrap()
        .execute_batch("VACUUM")
        .unwrap();
}

#[test]
fn never_connected_empty_workspace_is_visible_but_never_imported() {
    let x = Sample::new();
    empty_workspace_sample(&x);
    let file = x.dir(1).join("core.db");
    let (active, skipped) = scan_mode(&x.data(), "issuer", &x.primary, x.uid, false).unwrap();
    assert!(active.is_empty());
    assert_eq!(skipped, BTreeSet::from([legacy_id(&key(1))]));
    let report = audit(&operations(&x)).unwrap();
    assert_eq!(report[0]["connected"], false);
    assert_eq!(report[0]["key_prefix"], &key(1)[..12]);
    let c = Connection::open(&file).unwrap();
    for sql in [
        "UPDATE users SET nickname='non-default'",
        "UPDATE agent_bootstrap SET completed_at=0",
        "UPDATE library_settings SET compose_enabled=1",
        "UPDATE group_defaults SET rules='[]'",
        "UPDATE matter_sorting SET failures=1",
        "INSERT INTO memory_search(document_id,title,content) VALUES('1','title','item')",
    ] {
        c.execute_batch("SAVEPOINT edit").unwrap();
        c.execute_batch(sql).unwrap();
        assert!(!node_db::empty_store(&c).unwrap(), "{sql}");
        c.execute_batch("ROLLBACK TO edit; RELEASE edit").unwrap();
    }
    c.execute_batch("UPDATE users SET nickname='non-default'")
        .unwrap();
    assert!(x.scan().is_err());
    c.execute_batch("UPDATE users SET nickname=NULL").unwrap();
    assert!(x.scan().unwrap().is_empty());
    Connection::open(x.dir(1).join("runtime.db"))
        .unwrap()
        .execute_batch("CREATE TABLE test_history(id); INSERT INTO test_history VALUES(1)")
        .unwrap();
    assert!(x.scan().is_err());
}
#[test]
fn delete_or_quarantine_at_each_handoff_boundary() {
    for status in ["unknown", "prepared", "confirmed"] {
        let x = Sample::new();
        x.add(1);
        let mut s = x.prepared();
        let ops = operations(&x);
        let k = key(1);
        let id = legacy_id(&k);
        let trash = x.data().join("deleted-workspaces");
        files::directory(&trash).unwrap();
        files::save(
            &trash.join(format!("{k}.json")),
            &json!({"key":k,"subject":"1","state":status}),
        )
        .unwrap();
        let confirmed = status == "confirmed";
        if confirmed {
            Connection::open(x.data().join("core.db"))
                .unwrap()
                .execute_batch("INSERT INTO deleted_subjects VALUES('issuer','1')")
                .unwrap();
            assert!(x.scan().is_err());
            fs::rename(x.dir(1), trash.join(&k)).unwrap();
        }
        assert_eq!(x.scan().is_ok(), confirmed);
        s.next = Step::StopNode;
        let online = ops.live_accounts(&s).unwrap();
        assert_eq!(online.is_empty(), confirmed);
        let mut frozen = s.clone();
        assert_eq!(x.stop(&mut frozen).is_ok(), confirmed);
        if confirmed {
            assert!(frozen.accounts.is_empty());
        }
        let retired = install::tombstones(&x.data(), "issuer").unwrap();
        let held = install::holds(&x.data(), "issuer")
            .unwrap()
            .iter()
            .map(|k| legacy_id(k))
            .collect();
        for blocked in [&held, &BTreeSet::from([id])] {
            let (active, quarantined) = split(&s.accounts, &retired, blocked);
            assert!(active.is_empty());
            assert_eq!(quarantined.contains_key(&id), !confirmed);
            require(&x.data(), x.uid, &quarantined).unwrap();
        }
    }
}
#[test]
fn a_new_cut_never_reuses_the_legacy_registry_or_socket() {
    let x = Sample::new();
    let control = x.tmp.path().join("control");
    let first = target::legacy_dir(&control, Uuid::new_v4()).unwrap();
    let second = target::legacy_dir(&control, Uuid::new_v4()).unwrap();
    for file in ["legacy-directory.db", "legacy.sock", "config.json"] {
        assert_ne!(first.join(file), second.join(file));
    }
}

fn probe_request(x: &Sample) -> (Site, Request) {
    let site = serde_json::from_str(include_str!("../../../../../ops/site.example.json")).unwrap();
    let mut state = x.prepared();
    state.pg_system_id = Some(23);
    state.database_oid = Some(42);
    state.next = Step::Preflight;
    let req = Request {
        version: 2,
        root: x.tmp.path().to_owned(),
        scope: "first-cut".into(),
        epoch: state.epoch(),
        command: "status".into(),
        state,
    };
    (site, req)
}

struct Service(u32);
impl Machine for Service {
    fn targets(&self) -> mode::Targets {
        mode::Mode::Drill.targets()
    }
    fn probe_uid(&self, user: &str) -> Result<u32> {
        assert_eq!(user, "_nex_edge");
        Ok(self.0)
    }
    fn run(&self, _: &str, _: &[&str]) -> Result<(i32, String, String)> {
        panic!("socket metadata cannot supply the service identity")
    }
    fn local_health(&self) -> Result<()> {
        unreachable!()
    }
}

#[test]
fn gateway_wire_pins_the_service_uid_without_using_the_socket() {
    let x = Sample::new();
    let mut ops = operations(&x);
    ops.uid = 501;
    let (site, mut req) = probe_request(&x);
    req.state.primary = Some(digest(b"sealed"));
    req.state.work_live_ms = Some(now());
    for (step, action) in [(Step::StartPrimary, "inspect"), (Step::Observe, "observe")] {
        req.state.next = step;
        let mut session = Session {
            site: &site,
            ops: &ops,
            req: &req,
            machine: &Service(502),
            dir: req.root.join(req.state.cut_id.to_string()),
        };
        let mut ctx = session.context();
        if action == "inspect" {
            ctx["traffic"] = json!("gateway");
            ctx["listener_pid"] = json!(905);
        }
        let validate =
            |ctx: &Value| crate::probes::validate_wire(action, &serde_json::to_vec(ctx).unwrap());
        assert!(validate(&ctx).is_err());
        session.pin_gateway(&mut ctx).unwrap();
        assert_eq!(ctx["probe_uid"], 502);
        assert_eq!(validate(&ctx).unwrap(), None);
        ctx["node_facts"] = json!({});
        assert!(validate(&ctx).is_err());
        session.machine = &Service(501);
        assert_eq!(session.pin_gateway(&mut ctx), Err(Failure::Permission));
    }
}

struct LiveNode {
    uid: u32,
    writable: bool,
}

impl Machine for LiveNode {
    fn targets(&self) -> mode::Targets {
        mode::Mode::Drill.targets()
    }
    fn local_health(&self) -> Result<()> {
        Ok(())
    }
    fn run(&self, tool: &str, args: &[&str]) -> Result<(i32, String, String)> {
        let uid = self.uid;
        let out = match (tool, args) {
            ("/bin/launchctl", ["print", job]) if job.starts_with("gui/") => "pid = 70144".into(),
            ("/bin/launchctl", ["print", job]) if *job == self.targets().database => {
                "pid = 70145".into()
            }
            ("/bin/launchctl", ["print", _]) => {
                return Ok((113, String::new(), "Could not find service".into()));
            }
            ("/usr/sbin/lsof", opts) if opts.contains(&"-Fpn") => {
                "p70144\nf27\nn127.0.0.1:18799\n".into()
            }
            ("/usr/sbin/lsof", opts) if opts.contains(&"-Fpfan") => {
                let access = if self.writable { "u" } else { "r" };
                let mut out = "p70144\n".to_owned();
                for path in opts.iter().skip_while(|v| **v != "--").skip(1) {
                    out.push_str(&format!("f27\na{access}\nn{path}\n"));
                }
                out
            }
            ("/bin/ps", opts) if opts.last().unwrap().contains("ppid") => format!(
                "1 0 1 0 /sbin/launchd\n70144 1 70144 {uid} /usr/local/bin/node\n70145 1 70145 73 postgres"
            ),
            ("/bin/ps", _) => format!(
                "1 0 root /sbin/launchd\n70144 {uid} desktop /usr/local/bin/node /fixture/core/service.js start"
            ),
            _ => panic!("unhandled observation"),
        };
        Ok((0, out, String::new()))
    }
}

#[test]
fn node_inspect_uses_live_identity_file_access_and_counters_in_both_directions() {
    let x = Sample::new();
    x.add(0);
    let (mut site, mut req) = probe_request(&x);
    let mut ops = operations(&x);
    ops.node = "/usr/local/bin/node".into();
    req.root = x.tmp.path().join("control");
    files::directory(&req.root).unwrap();
    let permits = x.tmp.path().join("permits");
    files::directory(&permits).unwrap();
    let dir = req.root.join(req.state.cut_id.to_string());
    for folder in [x.data(), x.dir(0)] {
        Connection::open(folder.join("core.db"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE tasks(status); CREATE TABLE outbox_events(status);
            INSERT INTO tasks VALUES('queued'),('running'),('succeeded'),('needs_reconciliation');
            INSERT INTO outbox_events VALUES('delivered'),('pending');",
            )
            .unwrap();
    }
    let writable = held::empty_peer(&x, true);
    let readonly = held::empty_peer(&x, false);
    let wire =
        |ctx: &Value| crate::probes::validate_wire("inspect", &serde_json::to_vec(ctx).unwrap());
    for returning in [false, true] {
        if returning {
            held::returning(&mut site, &mut req);
        }
        let mut session = Session {
            site: &site,
            ops: &ops,
            req: &req,
            machine: &writable,
            dir: dir.clone(),
        };
        if returning {
            held::arm(&session);
        }
        let seen = session.processes_now().unwrap();
        let (ctx, roster, measurement) = session.inspect_request(&seen, now()).unwrap();
        assert!(ctx.get("probe_uid").is_none());
        let response = wire(&ctx).unwrap().unwrap();
        let actual: Health =
            serde_json::from_slice(&serde_json::to_vec(&response).unwrap()).unwrap();
        let accepted = session
            .accept_inspection(&seen, &roster, measurement.as_ref(), actual)
            .unwrap();
        assert_eq!(
            (
                accepted.node_tasks,
                accepted.node_outbox,
                accepted.node_unknown
            ),
            (4, 2, 2)
        );
        assert_eq!(accepted.other_accounts_healthy, 1);
        assert_eq!(accepted.epoch, req.epoch);
        let mut forged = response;
        forged["node_tasks"] = json!(0);
        assert_eq!(
            session.accept_inspection(
                &seen,
                &roster,
                measurement.as_ref(),
                serde_json::from_value(forged).unwrap()
            ),
            Err(Failure::Uncertain)
        );
        let mut stale = ctx.clone();
        stale["node_facts"]["observed_ms"] = json!(now() - 60_000);
        assert!(wire(&stale).is_err());
        let mut missing = ctx.clone();
        missing["node_facts"]
            .as_object_mut()
            .unwrap()
            .remove("node_outbox");
        assert!(wire(&missing).is_err());
        let mut extra = ctx;
        extra["unexpected"] = json!(true);
        assert!(wire(&extra).is_err());
        session.machine = &readonly;
        assert!(matches!(
            session.inspect_request(&seen, now()),
            Err(Failure::NodeWriterUnavailable)
        ));
    }
    let mut session = Session {
        site: &site,
        ops: &ops,
        req: &req,
        machine: &writable,
        dir,
    };
    let seen = session.processes_now().unwrap();
    let db = Connection::open(x.dir(0).join("core.db")).unwrap();
    db.execute("UPDATE external_identities SET subject='wrong-tenant'", [])
        .unwrap();
    assert!(matches!(
        session.inspect_request(&seen, now()),
        Err(Failure::Isolation)
    ));
    db.execute("UPDATE external_identities SET subject='0'", [])
        .unwrap();
    db.execute("DROP TABLE outbox_events", []).unwrap();
    assert!(matches!(
        session.inspect_request(&seen, now()),
        Err(Failure::NodeActivityUnavailable)
    ));
    let unguarded = LiveNode {
        uid: x.uid,
        writable: true,
    };
    session.machine = &unguarded;
    files::directory(&x.data().join("deleted-workspaces")).unwrap();
    files::save(
        &x.data()
            .join("deleted-workspaces")
            .join(format!("{}.json", key(0))),
        &json!({"state":"unknown","key":key(0)}),
    )
    .unwrap();
    assert!(matches!(
        session.inspect_request(&seen, now()),
        Err(Failure::NodeIsolationProbeUnavailable)
    ));
    fs::write(permits.join("first-cut"), b"gateway 1").unwrap();
    assert!(matches!(
        session.inspect_request(&seen, now()),
        Err(Failure::SingleWriter)
    ));
}

#[test]
fn rollback_before_allocation_verifies_node_wire_and_can_open_next_cut() {
    let x = Sample::new();
    x.add(7);
    Connection::open(x.dir(7).join("core.db")).unwrap().execute_batch("CREATE TABLE tasks(status); CREATE TABLE outbox_events(status); INSERT INTO tasks VALUES('running')").unwrap();
    let mut ops = operations(&x);
    ops.node = "/usr/local/bin/node".into();
    let root = x.tmp.path().join("control");
    files::directory(&root).unwrap();
    files::directory(&x.tmp.path().join("permits")).unwrap();
    Connection::open(x.data().join("core.db"))
        .unwrap()
        .execute_batch("CREATE TABLE tasks(status); CREATE TABLE outbox_events(status);")
        .unwrap();
    let machine = held::empty_peer(&x, true);
    let mut site: Site =
        serde_json::from_str(include_str!("../../../../../ops/site.example.json")).unwrap();
    site.release = digest(b"start without database");
    let mut state = run_init(&root, &site).unwrap();
    let (mut journal, initial) = Journal::resume(&root).unwrap();
    assert_eq!(initial.cut_id, state.cut_id);
    assert!(!state.database_attempted && state.database_oid.is_none());
    rollback(&mut journal, &mut state).unwrap();

    let inspect = |s: &State| -> (Health, Value) {
        let req = Request {
            root: root.clone(),
            version: 2,
            scope: "first-cut".into(),
            command: if s.pending { "probe" } else { "status" }.into(),
            epoch: s.epoch(),
            state: s.clone(),
        };
        let session = Session {
            req: &req,
            site: &site,
            ops: &ops,
            machine: &machine,
            dir: files::generation(&root, s).unwrap(),
        };
        session.current(false).unwrap();
        if s.next == Step::StartNode {
            held::arm(&session);
        }
        let seen = session.processes_now().unwrap();
        let (wire, roster, measured) = session.inspect_request(&seen, now()).unwrap();
        assert_eq!(wire.get("database_oid"), Some(&Value::Null));
        let reply = crate::probes::validate_wire("inspect", &serde_json::to_vec(&wire).unwrap())
            .unwrap()
            .unwrap();
        let readback = serde_json::from_slice(&serde_json::to_vec(&reply).unwrap()).unwrap();
        (
            session
                .accept_inspection(&seen, &roster, measured.as_ref(), readback)
                .unwrap(),
            wire,
        )
    };

    struct Steps<F>(F);
    impl<F: FnMut(&State)> Driver for Steps<F> {
        fn execute(&mut self, s: &mut State, _: bool) -> Result<()> {
            (self.0)(s);
            Ok(())
        }
    }
    let mut steps = vec![];
    let mut start_wire = None;
    let mut driver = Steps(|s: &State| {
        steps.push(s.next);
        assert!(!s.database_attempted && s.database_oid.is_none());
        if s.next == Step::StartNode {
            start_wire = Some(inspect(s).1);
        }
    });
    for _ in 0..3 {
        advance(&mut journal, &mut state, &mut driver).unwrap();
    }
    assert_eq!(steps, [Step::StopAll, Step::StartNode, Step::Preserve]);
    assert_eq!(state.next, Step::Complete);
    let (actual, wire) = inspect(&state);
    assert_eq!((actual.node_tasks, actual.accounted()), (1, 0));
    let validate = |action: &str, v: &Value| {
        crate::probes::validate_wire(action, &serde_json::to_vec(v).unwrap())
    };
    assert!(validate("inspect", &start_wire.unwrap()).is_err());
    for (key, bad) in [
        ("database_oid", json!(-1)),
        ("database_oid", json!(0)),
        ("database_oid", json!(u64::from(u32::MAX) + 1)),
        ("wid", json!(Uuid::new_v4())),
        ("rollback_id", json!(Uuid::new_v4())),
        ("rollback_id", json!(Uuid::nil())),
        ("step", json!("preflight")),
        ("pg_system_id", json!(42)),
        ("epoch", json!(state.epoch() + 1)),
    ] {
        let mut wrong = wire.clone();
        wrong[key] = bad;
        assert!(validate("inspect", &wrong).is_err(), "{key}");
    }
    let mut forward = wire.clone();
    forward["rollback_id"] = Value::Null;
    forward["epoch"] = json!(state.cut_epoch);
    forward["node_facts"]["epoch"] = forward["epoch"].clone();
    forward["pg_system_id"] = json!(37);
    forward["step"] = json!("preflight");
    assert!(validate("inspect", &forward).is_err());
    forward.as_object_mut().unwrap().remove("node_facts");
    forward["traffic"] = json!("gateway");
    forward["probe_uid"] = json!(502);
    forward["step"] = json!("start_public");
    assert!(validate("inspect", &forward).is_err());
    for field in ["traffic", "listener_pid"] {
        forward.as_object_mut().unwrap().remove(field);
    }
    forward["step"] = json!("observe");
    forward["primary_started"] = json!(true);
    forward["snapshot"] = json!(digest(b"source"));
    assert!(validate("observe", &forward).is_err());
    forward.as_object_mut().unwrap().remove("probe_uid");
    forward["step"] = json!("preflight");
    forward["primary_started"] = json!(false);
    forward["snapshot"] = Value::Null;
    forward["backup_hash"] = json!(digest(b"backup"));
    forward["pg_hash"] = json!(digest(b"pg"));
    assert!(validate("admission", &forward).is_err());
    let mut omitted = wire.clone();
    omitted.as_object_mut().unwrap().remove("database_oid");
    assert!(validate("inspect", &omitted).is_err());

    let next = next_cut(&root, &site, &mut journal, &state, || Ok(inspect(&state).0)).unwrap();
    assert_ne!(next.cut_id, state.cut_id);
    assert_eq!(next.cut_epoch, state.epoch() + 1);
    assert_eq!(Journal::read(&root).unwrap().cut_id, next.cut_id);
    assert!(validate("inspect", &wire).is_err());
}

mod held;
