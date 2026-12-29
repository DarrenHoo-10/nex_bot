//! Completely local host, with a fake legacy Node and disposable SQLite databases.
//! No network, OS service management or installed release is used by this drill.
use super::*;
use Fact::*;
use Step::*;
use backup::{Budget, Inventory};
use postgres::Change;
use rusqlite::Connection;
use std::{collections::BTreeMap, fs, path::PathBuf};

struct Sandbox {
    root: PathBuf,
    source: Inventory,
    log: ProtectionDirs,
    supervisor_sha256: String,
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
impl Sandbox {
    fn new() -> Self {
        let accounts = (0..3).map(|_| Uuid::new_v4()).collect();
        Self::with_accounts(accounts, digest(b"core-site-v1"))
    }
    fn with_accounts(account_ids: Vec<Uuid>, supervisor_sha256: String) -> Self {
        let root = std::env::temp_dir().join(format!("switch-{}", Uuid::new_v4()));
        files::directory(&root).unwrap();
        let sql = |name: &str| {
            let path = root.join(name);
            files::create(&path).unwrap();
            let db = Connection::open(&path).unwrap();
            db.execute_batch("CREATE TABLE records(id INTEGER PRIMARY KEY,v TEXT);INSERT INTO records VALUES(41,'before');").unwrap();
            path
        };
        let main = sql("main.db");
        let db = Connection::open(&main).unwrap();
        db.execute_batch("CREATE TABLE user_sessions(token_hash TEXT,version INTEGER,revoked_at INTEGER);
            CREATE TABLE sync_events(seq INTEGER PRIMARY KEY AUTOINCREMENT);
            INSERT INTO sync_events VALUES(7);
            CREATE TABLE sync_state(id INTEGER PRIMARY KEY,privacy_epoch INTEGER);
            INSERT INTO sync_state VALUES(1,3);
            CREATE TABLE agent_routines(id TEXT,enabled INTEGER,version INTEGER,next_due_at INTEGER);
            CREATE TABLE routine_occurrences(id TEXT,routine_id TEXT,scheduled_at INTEGER,status TEXT,reason TEXT,retry_at INTEGER,finished_at INTEGER);
            INSERT INTO agent_routines VALUES('plan',1,4,20);
            INSERT INTO routine_occurrences(id,routine_id,scheduled_at,status) VALUES('run','plan',20,'pending');").unwrap();
        db.execute(
            "INSERT INTO user_sessions VALUES(?1,1,NULL)",
            [digest(b"old")],
        )
        .unwrap();
        let runtime = sql("runtime.db");
        let accounts = account_ids
            .into_iter()
            .enumerate()
            .map(|(n, id)| (id, sql(&format!("n{n}.db"))))
            .collect();
        let mut files = BTreeMap::new();
        for name in [
            "configuration",
            "object_versions",
            "deletion_intents",
            "handoff",
            "protection",
        ] {
            let path = root.join(name);
            files::save(&path, &name).unwrap();
            files.insert(name.to_string(), path);
        }
        let edge_log = root.join("denials-edge");
        let work_log = root.join("denials-workspace");
        files::directory(&edge_log).unwrap();
        files::directory(&work_log).unwrap();
        let log = {
            #[cfg(unix)]
            {
                if nix::unistd::geteuid().as_raw() == 0 {
                    let candidates = [
                        "_nex_edge",
                        "_nex_work",
                        "daemon",
                        "bin",
                        "sys",
                        "sync",
                        "games",
                        "man",
                        "lp",
                        "mail",
                        "nobody",
                        "_www",
                        "_nobody",
                    ];
                    let mut picked: Vec<(String, u32, u32)> = Vec::new();
                    for name in candidates {
                        if let Ok(Some(u)) = nix::unistd::User::from_name(name) {
                            let uid = u.uid.as_raw();
                            if uid != 0 && picked.iter().all(|(_, seen, _)| *seen != uid) {
                                picked.push((name.to_owned(), uid, u.gid.as_raw()));
                                if picked.len() == 2 {
                                    break;
                                }
                            }
                        }
                    }
                    assert_eq!(picked.len(), 2, "need two distinct non-root Unix users");
                    std::os::unix::fs::chown(&edge_log, Some(picked[0].1), Some(picked[0].2))
                        .unwrap();
                    std::os::unix::fs::chown(&work_log, Some(picked[1].1), Some(picked[1].2))
                        .unwrap();
                    ProtectionDirs {
                        edge: ProtectionDir {
                            dir: edge_log,
                            user: picked[0].0.clone(),
                        },
                        workspace: ProtectionDir {
                            dir: work_log,
                            user: picked[1].0.clone(),
                        },
                    }
                } else {
                    ProtectionDirs {
                        edge: ProtectionDir {
                            dir: edge_log,
                            user: "_nex_edge".into(),
                        },
                        workspace: ProtectionDir {
                            dir: work_log,
                            user: "_nex_work".into(),
                        },
                    }
                }
            }
            #[cfg(not(unix))]
            {
                ProtectionDirs {
                    edge: ProtectionDir {
                        dir: edge_log,
                        user: "_nex_edge".into(),
                    },
                    workspace: ProtectionDir {
                        dir: work_log,
                        user: "_nex_work".into(),
                    },
                }
            }
        };
        let source = Inventory {
            forget_journal: root.join("forget-journal.json"),
            main,
            runtime,
            accounts,
            databases: BTreeMap::new(),
            files,
            budget: Budget {
                pg: 1,
                wal: 1,
                staging: 1,
                backups: 1,
                restore: 1,
                growth: 1,
            },
        };
        Self {
            root,
            source,
            log,
            supervisor_sha256,
        }
    }
    fn initial(&self) -> State {
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), "a".repeat(64), 1).unwrap();
        s.config_digest = Some(digest(&serde_json::to_vec(&self.source).unwrap()));
        s.set_prepared(
            self.source
                .accounts
                .keys()
                .map(|id| (*id, digest(id.as_bytes())))
                .collect(),
        )
        .unwrap();
        s
    }
    fn engine<'a>(&'a self, platform: &'a mut Node) -> Engine<'a, Node> {
        Engine {
            platform,
            root: &self.root,
            protection: &self.log,
            inventory: &self.source,
            supervisor_sha256: &self.supervisor_sha256,
            public_timeout_ms: limits::PUBLIC_MS,
        }
    }
    fn deny(&self, s: &State) {
        use std::io::Write;
        let obj = digest(b"old");
        let id = digest(format!("{}/session/{obj}/1", s.cut_id).as_bytes());
        let row=serde_json::to_vec(&serde_json::json!({"cutId":s.cut_id,"eventId":id,"object":obj,"action":"session","version":1})).unwrap();
        let mut out = std::fs::OpenOptions::new()
            .append(true)
            .open(self.log.path(s.cut_id, None))
            .unwrap();
        for _ in 0..2 {
            out.write_all(&(row.len() as u32).to_be_bytes()).unwrap();
            out.write_all(&row).unwrap();
            out.write_all(ring::digest::digest(&ring::digest::SHA256, &row).as_ref())
                .unwrap();
        }
    }
}

struct Node {
    root: PathBuf,
    log: ProtectionDirs,
    supervisor_sha256: String,
    drills: Vec<Drill>,
    rehearsal_accounts: Vec<Uuid>,
    applied: BTreeSet<(Uuid, u64, Step)>,
    accounts: BTreeSet<Uuid>,
    original: bool,
    gateway: bool,
    workspace: bool,
    public: bool,
    primary: bool,
    off: bool,
    fail: Option<Step>,
    no_lease_proof: bool,
    lose_primary_ack: bool,
    freezes: usize,
    ops: mac::tests::FakeOps,
}
impl Node {
    fn new(x: &Sandbox) -> Self {
        Self {
            root: x.root.clone(),
            log: x.log.clone(),
            supervisor_sha256: x.supervisor_sha256.clone(),
            drills: vec![],
            rehearsal_accounts: x.source.accounts.keys().map(|_| Uuid::new_v4()).collect(),
            accounts: x.source.accounts.keys().copied().collect(),
            applied: BTreeSet::new(),
            original: true,
            gateway: false,
            workspace: false,
            public: false,
            primary: false,
            off: false,
            fail: None,
            no_lease_proof: false,
            lose_primary_ack: false,
            freezes: 0,
            ops: mac::tests::FakeOps::new(),
        }
    }
    fn check(&self) {
        assert!(
            !(self.original && (self.public || self.primary || self.workspace || self.gateway))
        );
        assert!(!self.workspace || (self.gateway && self.primary));
        assert!(!self.gateway || self.public);
    }
    fn rehearse(&mut self, target: &State) {
        let reports = self.root.join("drills");
        files::directory(&reports).unwrap();
        self.drills.clear();
        for offline in [false, true] {
            let x = Sandbox::with_accounts(
                self.rehearsal_accounts.clone(),
                self.supervisor_sha256.clone(),
            );
            let mut n = Node::new(&x);
            let mut s = State::new(
                Uuid::new_v4(),
                Uuid::new_v4(),
                target.release.clone(),
                target.cut_epoch,
            )
            .unwrap();
            let drill_config = digest(&serde_json::to_vec(&x.source).unwrap());
            let drill_pg_id = n.database_id().unwrap();
            assert_ne!(Some(&drill_config), target.config_digest.as_ref());
            assert_ne!(Some(drill_pg_id), target.pg_system_id);
            s.config_digest = Some(drill_config.clone());
            s.set_prepared(x.initial().accounts).unwrap();
            s.pg_system_id = Some(drill_pg_id);
            let dir = files::generation(&x.root, &s).unwrap();
            s.primary = Some(x.source.snapshot(&dir, &s, "primary").unwrap());
            protections::prepare(&x.log, &s).unwrap();
            x.deny(&s);
            s.switched = true;
            s.phase = Phase::RustActive;
            s.next = Complete;
            n.original = false;
            n.workspace = true;
            n.gateway = true;
            n.primary = true;
            n.public = true;
            n.off = offline;
            let mut journal = Journal::init(&x.root, &s).unwrap();
            rollback(&mut journal, &mut s).unwrap();
            drive(&mut journal, &mut s, &mut x.engine(&mut n)).unwrap();
            drop(journal);
            let exported = DrillReport::export(
                &x.root,
                &s.release,
                &self.supervisor_sha256,
                &n.accounts,
                s.wid,
                s.edge,
                &drill_config,
            )
            .unwrap();
            let path = reports.join(format!("{}.json", s.cut_id));
            files::save(&path, &exported).unwrap();
            let restored =
                Connection::open(dir.join(s.attempt.unwrap().to_string()).join("core.db")).unwrap();
            let replays = restored
                .query_row(
                    "SELECT count(*) FROM user_sessions WHERE revoked_at IS NULL",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            self.drills.push(Drill {
                id: exported.id,
                wid: exported.wid,
                edge: exported.edge,
                offline: exported.offline,
                result: exported.result,
                replays,
                release: exported.release,
                supervisor_sha256: exported.supervisor_sha256,
                config_digest: exported.config_digest,
                pg_system_id: exported.pg_system_id,
                completed_ms: exported.completed_ms,
                report_hash: files::hash(&path).unwrap(),
            });
        }
    }
    fn proof(&self, s: &State) -> Evidence {
        let dir = self.root.join(s.cut_id.to_string());
        let mut facts: BTreeSet<Fact> = GATES.iter().flat_map(|(v, _)| v.iter().copied()).collect();
        facts.extend([
            NoTasks,
            MappingReady,
            RootKeyMatched,
            DirectoryChecked,
            NoRedline,
            LegacyPrimaryUnchanged,
        ]);
        if self.original {
            facts.extend([
                NodeOnly,
                NodeProbed,
                PermitRevoked,
                WorkspaceDirsClean,
                RootKeyDecrypted,
                DeletedDirsChecked,
                SidecarsClean,
            ]);
        }
        if !self.original && !self.gateway && !self.workspace {
            facts.extend([
                WritersStopped,
                PrivateChannelClosed,
                PermitRevoked,
                FilesClosed,
                PortFree,
                AutostartDisabled,
            ]);
            if !self.no_lease_proof {
                facts.insert(LeaseExpired);
            }
        }
        if self.gateway {
            facts.extend([
                LegacyPrivate,
                GatewayOnly,
                if self.workspace {
                    WorkEnabled
                } else {
                    PrimaryUnavailable
                },
            ]);
        }
        if s.next == PrepareCandidate {
            facts.insert(Sanitized);
        }
        if s.next == PrepareCandidate {
            facts.insert(QueriesPassed);
        }
        let report_hash = if s.next == PrepareCandidate {
            Some(return_check::reports_hash(&s.candidate_dir(&dir).unwrap()).unwrap())
        } else {
            s.report_hash.clone()
        };
        let public = s.next == ImportPublic;
        let report = matches!(s.next, ImportPrimary | ImportPublic).then(|| ImportProof {
            cut_id: s.cut_id,
            cut_epoch: s.cut_epoch,
            wid: if public { s.edge } else { s.wid },
            batch: s.cut_id,
            snapshot: s.primary.clone().unwrap(),
            source_hash: backup::source_hash(&dir, s, public).unwrap(),
            prepared_hash: (!public).then(|| digest(b"prepared workspace")),
            tables: 3,
            verified_tables: 3,
            sealed: true,
            mismatches: 0,
            ciphertext: true,
            objects: true,
            projections: true,
            chains: true,
        });
        Evidence {
            cut_id: s.cut_id,
            epoch: s.epoch(),
            step: s.next,
            release: s.release.clone(),
            observed_ms: now(),
            other_accounts: self.accounts.clone(),
            report_hash,
            facts,
            stop: Some(StopProof {
                processes: 0,
                loaded_jobs: 0,
                listeners: 0,
                open_files: 0,
                disabled_jobs: 5,
            }),
            installed: s.candidate.clone(),
            restart: None,
            audit: Some(Audit {
                backup_hash: s.backup_hash.clone().unwrap_or_default(),
                pg_hash: s.before_pg.clone().unwrap_or_default(),
                restored_files: fs::read_dir(dir.join("restored"))
                    .map(|files| files.count() as u64)
                    .unwrap_or_default(),
                restore_errors: 0,
                flows: MAIN_FLOWS
                    .iter()
                    .map(|&flow| FlowSample {
                        flow,
                        observed_ms: now(),
                        passed: 1,
                        failed: 0,
                    })
                    .collect(),
                active_workers: 0,
                unconfirmed_starts: 0,
                resources: (1..=6)
                    .map(|class| ResourceSample {
                        class,
                        key: digest(&[class]),
                        node: u32::from(self.original),
                        rust: u32::from(self.workspace),
                        unresolved: 0,
                    })
                    .collect(),
                isolation: self
                    .rehearsal_accounts
                    .iter()
                    .map(|&account| IsolationSample {
                        account,
                        denied_reads: 1,
                        denied_writes: 1,
                        successful_cross_scope: 0,
                        login_while_down: 1,
                        writes_while_down: 1,
                        events_while_down: 1,
                    })
                    .collect(),
                drills: self.drills.clone(),
                isolation_ms: now(),
                config_digest: s.config_digest.clone().unwrap_or_default(),
            }),
            report,
        }
    }
}
impl Platform for Node {
    fn database_id(&self) -> Result<i64> {
        let id = digest(self.root.to_string_lossy().as_bytes());
        i64::from_str_radix(&id[..15], 16).map_err(|_| Failure::Postgres)
    }

    fn reconcile_jobs(&mut self, s: &State) -> Result<()> {
        self.ops.run(s)?;
        self.check();
        Ok(())
    }
    fn probe(&mut self, s: &State) -> Result<Option<Evidence>> {
        if s.next == PrepareCandidate
            && !s
                .candidate_dir(&self.root.join(s.cut_id.to_string()))?
                .join("verify.json")
                .is_file()
        {
            return Ok(None);
        }
        Ok(self
            .applied
            .contains(&(s.cut_id, s.epoch(), s.next))
            .then(|| self.proof(s)))
    }
    fn perform(&mut self, s: &State) -> Result<()> {
        if self.fail == Some(s.next) {
            return Err(Failure::Process);
        }
        let dir = self.root.join(s.cut_id.to_string());
        match s.next {
            Preflight if self.drills.is_empty() => self.rehearse(s),
            StopNode | StopAll => {
                self.original = false;
                self.gateway = false;
                self.workspace = false;
            }
            ImportPublic => {
                let out = dir.join("public");
                files::directory(&out)?;
                for name in ["edge-primary.sqlite", "edge-routes.sqlite"] {
                    files::save(&out.join(name), &name)?;
                }
                backup::bind_public(&out, s)?;
            }
            StartPublic => {
                assert!(self.public && !self.primary);
                self.gateway = true;
            }
            StartPrimary => {
                assert!(self.primary);
                self.workspace = true;
            }
            PrepareCandidate => {
                let core = dir.join(s.attempt.unwrap().to_string()).join("core.db");
                let db = Connection::open(&core).unwrap();
                db.execute_batch("DELETE FROM sync_events;INSERT INTO sync_events VALUES(1000000007);UPDATE sync_state SET privacy_epoch=1000003").unwrap();
                if s.emergency {
                    db.execute("UPDATE user_sessions SET revoked_at=1", [])
                        .unwrap();
                } else {
                    for r in protections::assess(&self.log, s)?.records {
                        if r.action.name() == "session" {
                            db.execute(
                                "UPDATE user_sessions SET revoked_at=1 WHERE token_hash=?",
                                [r.object],
                            )
                            .unwrap();
                        }
                    }
                }
                drop(db);
                let path = core.parent().unwrap();
                for (file, kind) in [("report.json", "sanitize"), ("verify.json", "verify")] {
                    files::save(
                        &path.join(file),
                        &return_check::Report {
                            kind: kind.into(),
                            ok: true,
                            input: return_check::inputs(s, &self.log, None)?,
                            files: return_check::Candidate::measure(path)?,
                            log_issues: protections::assess(&self.log, s)?
                                .broken
                                .into_iter()
                                .map(|scope| {
                                    (
                                        scope.to_string(),
                                        return_check::LogIssue {
                                            issue: "corrupt".into(),
                                            retained: 0,
                                            untrusted_from_ms: 0,
                                        },
                                    )
                                })
                                .collect(),
                            violations: return_check::CHECKS
                                .iter()
                                .map(|v| (v.to_string(), 0))
                                .collect(),
                            cursor_base: 7,
                            privacy_base: 3,
                            cursor: 1_000_000_007,
                            privacy: 1_000_003,
                        },
                    )?;
                }
            }
            StartNode => {
                assert!(!s.switched || s.report_hash.is_some());
                files::save(
                    &dir.join(format!("armed-{}.json", s.epoch())),
                    &s.rollback_id.unwrap(),
                )?;
                self.original = true;
            }
            _ => (),
        }
        self.check();
        assert!(self.applied.insert((s.cut_id, s.epoch(), s.next)) || s.next == PrepareCandidate);
        Ok(())
    }
    fn supplement(&mut self, s: &State) -> Result<Supplement> {
        if self.off && !s.pg_offline {
            return Err(Failure::Uncertain);
        }
        let hash = digest(b"export");
        let now = now();
        let parent = self.root.join(format!("{}-{}", s.cut_id, s.cut_epoch));
        files::directory(&parent)?;
        fs::write(parent.join(format!("{now}-{hash}.enc")), b"export").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                parent.join(format!("{now}-{hash}.enc")),
                fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
        Ok(Supplement {
            cut_id: s.cut_id,
            cut_epoch: s.cut_epoch,
            captured_ms: now,
            frozen: !s.pg_offline && s.frozen_ms.is_some(),
            sha256: hash,
        })
    }
    fn export_directory(&self) -> Result<PathBuf> {
        Ok(self.root.clone())
    }
    fn online_seals(&self, _: &State) -> Result<postgres::ScopedSeals> {
        Ok(postgres::ScopedSeals::default())
    }
    fn capacity(&self) -> Result<(u64, u64)> {
        Ok((1 << 40, 1 << 39))
    }
    fn pg_backup(&mut self, _: &Path, kind: &str, _: bool) -> Result<String> {
        Ok(digest(kind.as_bytes()))
    }
    fn check_empty(&self, _: &State) -> Result<()> {
        assert!(!self.primary && !self.public);
        Ok(())
    }
    fn retire_target(&self, _: &State) -> Result<()> {
        assert!(!self.primary && !self.public);
        Ok(())
    }
    fn stopped_inventory(
        &self,
        s: &mut State,
        dir: &Path,
        source: &backup::Inventory,
    ) -> Result<backup::Inventory> {
        let current = self
            .accounts
            .iter()
            .map(|id| (*id, digest(id.as_bytes())))
            .collect();
        s.set_stopped(dir, current)?;
        if source.accounts.keys().eq(self.accounts.iter()) {
            Ok(source.clone())
        } else {
            source.for_accounts(&s.accounts)
        }
    }
    fn returning(&self, s: &State, _: &Path) -> Result<Accounts> {
        Ok(s.accounts.clone())
    }
    fn prepare_pg(&mut self, _: &State) -> Result<()> {
        Ok(())
    }
    fn analyze(&mut self, s: &State, public: bool, remaining_ms: u64) -> Result<Analysis> {
        if self.fail == Some(s.next) {
            return Err(Failure::Statistics);
        }
        assert!(remaining_ms > 0);
        assert_eq!(self.public, !public);
        assert!(!self.primary);
        let proof = s.import_for(public)?;
        Ok(Analysis {
            batch: proof.batch,
            wid: proof.wid,
            started_us: now() * 1000,
            relation_digest: digest(proof.wid.as_bytes()),
            tables: proof.tables,
            elapsed_ms: 0,
        })
    }
    fn switch_pg(&mut self, s: &State, change: Change) -> Result<()> {
        match change {
            Change::Public => {
                s.analysis_for(true)?;
                assert!(!self.original);
                self.public = true;
            }
            Change::Primary => {
                s.analysis_for(false)?;
                assert!(self.public && self.gateway);
                self.primary = true;
                if self.lose_primary_ack {
                    self.lose_primary_ack = false;
                    return Err(Failure::Uncertain);
                }
            }
            Change::Freeze => {
                self.freezes += 1;
                assert!(!self.gateway && !self.workspace);
                self.public = false;
                self.primary = false;
                if self.off {
                    return Err(Failure::Postgres);
                }
            }
        }
        Ok(())
    }
}
#[test]
fn busy_source_retries_until_writer_finishes() {
    let x = Sandbox::new();
    let db = Connection::open(&x.source.main).unwrap();
    db.execute_batch("BEGIN EXCLUSIVE; UPDATE records SET v='committed'")
        .unwrap();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(250));
        db.execute_batch("COMMIT").unwrap();
    });
    let dest = x.root.join("busy-copy");
    backup::sqlite(&x.source.main, &dest).unwrap();
    writer.join().unwrap();
    let copy = Connection::open(dest).unwrap();
    assert_eq!(
        copy.query_row("SELECT v FROM records", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "committed"
    );
}

#[test]
fn failed_snapshot_does_not_leave_a_partial_tree() {
    let x = Sandbox::new();
    let s = x.initial();
    let dir = files::generation(&x.root, &s).unwrap();
    fs::write(&x.source.runtime, b"bad").unwrap();
    assert!(x.source.snapshot(&dir, &s, "primary").is_err());
    assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
}

#[cfg(windows)]
#[tokio::test]
async fn pg17_custom_archive_roundtrip() {
    use sqlx::Executor;
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let bin = Path::new(r"C:\nex-worktrees\pg17\pgsql\bin");
    if !bin.join("pg_dump.exe").is_file() {
        eprintln!("SKIP PostgreSQL 17 local command tools absent");
        return;
    }
    core_store::postgres::fixture::isolated(move |db|async move{
        let x=Sandbox::new();
        let opts=db.admin.connect_options();
        let name=opts.get_database().unwrap();
        assert!(name.starts_with("core_test_")&&matches!(opts.get_host(),"127.0.0.1"|"::1"|"localhost"));
        let passfile=x.root.join("test.pgpass");
        let url=zeroize::Zeroizing::new(std::env::var("CORE_RUST_TEST_DATABASE_URL").unwrap());
        let pass=url.split_once("://").and_then(|(_,part)|part.rsplit_once('@')).and_then(|(auth,_)|auth.split_once(':')).map_or("",|(_,p)|p);
        assert!(!pass.contains(['\r','\n']));
        let mut file=files::create(&passfile).unwrap();
        writeln!(file,"*:*:{name}:{}:{}",opts.get_username(),pass.replace('\\',"\\\\").replace(':',"\\:")).unwrap();
        drop(file);
        let tool=|program:&str,args:&[&str]|{
            let status=Command::new(bin.join(program))
                .env_clear().env("SystemRoot",std::env::var_os("SystemRoot").unwrap())
                .env("PGPASSFILE",&passfile).env("PGHOST",opts.get_host()).env("PGPORT",opts.get_port().to_string())
                .env("PGDATABASE",name).env("PGUSER",opts.get_username()).env("PGCONNECT_TIMEOUT","3")
                .current_dir(&x.root).arg("-w").args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
                .status().unwrap();
            assert!(status.success(),"local {program} failed")
        };
        db.admin.execute("CREATE SCHEMA drill;CREATE TABLE drill.marker(id bigint PRIMARY KEY);INSERT INTO drill.marker VALUES (1),(2)").await.unwrap();
        tool("pg_dump.exe",&["-Fc","-n","drill","-f","drill.dump"]);
        let sum=files::hash(&x.root.join("drill.dump")).unwrap();
        tool("pg_restore.exe",&["--list","drill.dump"]);
        db.admin.execute("ALTER SCHEMA drill RENAME TO original").await.unwrap();
        tool("pg_restore.exe",&["--exit-on-error","--single-transaction","-d",name,"drill.dump"]);
        assert_eq!(sum,files::hash(&x.root.join("drill.dump")).unwrap());
        let eq:bool=sqlx::query_scalar("SELECT NOT EXISTS((TABLE original.marker EXCEPT TABLE drill.marker) UNION ALL (TABLE drill.marker EXCEPT TABLE original.marker))")
            .fetch_one(&db.admin).await.unwrap();
        assert!(eq);
    }).await
}

#[test]
fn read_only_state_and_damage_detection() {
    let x = Sandbox::new();
    let s = x.initial();
    let j = Journal::init(&x.root, &s).unwrap();
    let file = x.root.join("handoff.db");
    let before = files::hash(&file).unwrap();
    assert_eq!(Journal::read(&x.root).unwrap().cut_id, s.cut_id);
    assert_eq!(files::hash(&file).unwrap(), before);
    drop(j);
    Connection::open(&file)
        .unwrap()
        .execute("UPDATE changes SET body='{}'", [])
        .unwrap();
    assert!(matches!(Journal::resume(&x.root), Err(Failure::Journal)));
}

#[test]
fn launch_templates_keep_database_and_user_roles_separate() {
    let jobs = [
        include_str!("../../ops/launchd/cn.nexorai.core.edge.plist"),
        include_str!("../../ops/launchd/cn.nexorai.core.workspace.plist"),
        include_str!("../../ops/launchd/cn.nexorai.core.legacy.plist"),
        include_str!("../../ops/launchd/cn.nexorai.core.pg17.plist"),
    ];
    let users: BTreeSet<_> = jobs
        .iter()
        .map(|job| {
            job.split("<key>UserName</key><string>")
                .nth(1)
                .unwrap()
                .split("</string>")
                .next()
                .unwrap()
        })
        .collect();
    assert_eq!(users.len(), 4);
    for job in jobs {
        assert!(!job.contains("PASSWORD"));
        assert!(
            job.contains("ThrottleInterval")
                && job.contains("<key>AbandonProcessGroup</key><false/>")
        );
    }
    assert!(jobs[3].contains("/postgres</string>") && !jobs[3].contains("pg_ctl"));
    let pg = include_str!("../../ops/postgresql.conf");
    assert!(pg.contains("max_connections = 24") && pg.contains("listen_addresses = ''"));
    let hba = include_str!("../../ops/pg_hba.conf");
    assert!(!hba.contains("trust") && !hba.contains("nex_node"));
}

fn start(x: &Sandbox) -> (Node, Journal, State) {
    let s = x.initial();
    (Node::new(x), Journal::init(&x.root, &s).unwrap(), s)
}
fn until(step: Step, x: &Sandbox, n: &mut Node, j: &mut Journal, s: &mut State) {
    while s.next != step {
        assert_ne!(s.next, Complete);
        advance(j, s, &mut x.engine(n)).unwrap();
    }
}

#[test]
fn primary_import_failure_replays_public_logout_through_normal_rollback() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    until(ImportPrimary, &x, &mut n, &mut j, &mut s);
    assert!(n.public && n.gateway && !n.workspace && !n.primary);
    assert_eq!(s.traffic(), "gateway-primary-503");
    x.deny(&s);
    n.fail = Some(ImportPrimary);
    assert_eq!(
        drive(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::Process)
    );
    assert!(n.original && !n.gateway && !n.public && !n.primary);
    assert!(s.switched && s.primary_import.is_none());
    assert_eq!(s.exit(), 0);
    let candidate = x
        .root
        .join(s.cut_id.to_string())
        .join(s.attempt.unwrap().to_string());
    for (path, expected) in [(candidate.join("core.db"), 0), (x.source.main.clone(), 1)] {
        let db = Connection::open(path).unwrap();
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM user_sessions WHERE revoked_at IS NULL",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            expected
        );
    }
    for step in [StopAll, PrepareCandidate, StartNode] {
        assert!(n.applied.contains(&(s.cut_id, s.epoch(), step)));
    }
}

#[test]
fn directory_freeze_follows_stop_proof_and_survives_snapshot_replay() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    until(StopNode, &x, &mut n, &mut j, &mut s);
    n.fail = Some(StopNode);
    assert_eq!(
        advance(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::Process)
    );
    let budget_start = s.stopped_ms.unwrap();
    assert!(
        s.pending
            && Journal::read(&x.root)
                .unwrap()
                .directory_frozen_ms
                .is_none()
    );
    drop(j);
    (j, s) = Journal::resume(&x.root).unwrap();
    n.fail = None;
    let before = now();
    advance(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert_eq!(s.next, Snapshot);
    let at = s.directory_at().unwrap();
    assert!(at >= before);
    assert_eq!(s.stopped_ms, Some(budget_start));
    for value in [None, Some(at + 1), Some(0)] {
        let mut forged = s.clone();
        forged.directory_frozen_ms = value;
        assert_eq!(j.append(&forged), Err(Failure::Journal));
    }
    let mut other = s.clone();
    other.cut_epoch += 1;
    assert_eq!(j.append(&other), Err(Failure::Journal));
    s.intent();
    j.append(&s).unwrap();
    drop(j);
    (j, s) = Journal::resume(&x.root).unwrap();
    advance(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert_eq!(s.next, ImportPublic);
    assert_eq!(s.directory_at(), Ok(at));
    assert_eq!(s.stopped_ms, Some(budget_start));
    let (_, tip, rows) = Journal::export_chain(&x.root).unwrap();
    assert_eq!(
        journal::verify_chain(&rows, &tip).unwrap().0.directory_at(),
        Ok(at)
    );
}

#[test]
fn lost_response_at_each_boundary_reuses_the_receipt_and_single_snapshot() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    for returning in [false, true] {
        if returning {
            x.deny(&s);
            rollback(&mut j, &mut s).unwrap();
        }
        while s.next != Complete {
            s.intent();
            j.append(&s).unwrap();
            x.engine(&mut n).execute(&mut s.clone(), false).unwrap();
            drop(j);
            (j, s) = Journal::resume(&x.root).unwrap();
            assert!(s.pending);
            if s.next == PrepareCandidate {
                rollback(&mut j, &mut s).unwrap();
                n.applied.remove(&(s.cut_id, s.epoch(), PrepareCandidate));
                advance(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
            }
            advance(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
        }
        assert_eq!(s.exit(), 0);
        assert_eq!(n.original, returning);
        n.check();
    }
    let dir = x.root.join(s.cut_id.to_string());
    assert!(!dir.join("public/core.db").exists());
    assert!(!dir.join("public/runtime.db").exists());
    assert_eq!(fs::read_dir(dir.join("public")).unwrap().count(), 3);
    assert_eq!(
        fs::read_dir(dir.join(s.attempt.unwrap().to_string()))
            .unwrap()
            .count(),
        4
    );
    assert!(s.returned_ms >= s.rollback_ms);
}

#[test]
fn public_input_change_blocks_activation_and_aborts_without_writing_rust() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    until(ActivatePublic, &x, &mut n, &mut j, &mut s);
    fs::write(
        x.root
            .join(s.cut_id.to_string())
            .join("public/edge-routes.sqlite"),
        b"other generation",
    )
    .unwrap();
    assert_eq!(
        drive(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::Import)
    );
    assert!(n.original && !n.gateway);
    assert!(s.rollback_id.is_some());
}

#[test]
fn offline_requires_lease_expiry_then_explicit_recovery_for_torn_log() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    rollback(&mut j, &mut s).unwrap();
    n.off = true;
    n.no_lease_proof = true;
    assert_eq!(
        drive(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::SingleWriter)
    );
    assert_eq!(s.next, StopAll);
    assert!(!n.original);
    n.no_lease_proof = false;
    fs::write(x.log.path(s.cut_id, None), [0, 0]).unwrap();
    assert_eq!(
        drive(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::ProtectionUnavailable)
    );
    assert_eq!(s.next, PrepareCandidate);
    assert!(!n.original);
    cli::request_return(&mut j, &mut s, true).unwrap();
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert!(n.original && !s.preserved);
}

#[test]
fn failed_preflight_keeps_node_and_does_not_begin_the_outage() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    n.fail = Some(Preflight);
    assert_eq!(
        drive(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::Process)
    );
    assert!(n.original && s.stopped_ms.is_none() && s.rollback_id.is_none());
    n.fail = None;
    advance(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    let mut pre = s.clone();
    pre.next = Preflight;
    let mut e = n.proof(&pre);
    e.audit.as_mut().unwrap().isolation[0].successful_cross_scope = 1;
    assert_eq!(
        e.verify(&pre, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Isolation)
    );
    let mut e = n.proof(&pre);
    e.facts.remove(&MappingReady);
    assert!(e.verify(&pre, &x.supervisor_sha256, &n.accounts).is_err());
    let mut e = n.proof(&pre);
    e.audit.as_mut().unwrap().drills[0].completed_ms -= 86_400_001;
    e.verify(&pre, &x.supervisor_sha256, &n.accounts).unwrap();
    e.audit.as_mut().unwrap().drills[0].completed_ms = now() - 72 * 3_600_000 - 1;
    assert_eq!(
        e.verify(&pre, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Drill)
    );
}

#[test]
fn expired_window_and_failed_verify_never_start_an_unchecked_node() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    until(StartPublic, &x, &mut n, &mut j, &mut s);
    s.stopped_ms = Some(now() - limits::PUBLIC_MS - 1);
    n.fail = Some(PrepareCandidate);
    assert_eq!(
        drive(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::Process)
    );
    assert_eq!(s.next, PrepareCandidate);
    assert!(!n.original && !n.gateway);
    n.fail = None;
    cli::request_return(&mut j, &mut s, false).unwrap();
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert!(n.original && s.returned_ms.is_some());
}

#[test]
fn checkpoint_and_restore_include_forget_journal_without_legacy_databases() {
    let x = Sandbox::new();
    let mut s = x.initial();
    let dir = files::generation(&x.root, &s).unwrap();
    let db = Connection::open(&x.source.main).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL;BEGIN IMMEDIATE;INSERT INTO records VALUES(42,'wal')",
    )
    .unwrap();
    assert!(x.source.snapshot(&dir, &s, "primary").is_err());
    assert!(!dir.join("primary").exists());
    db.execute_batch("COMMIT").unwrap();
    drop(db);
    files::save(&x.source.forget_journal, &"encrypted journal").unwrap();
    s.primary = Some(x.source.snapshot(&dir, &s, "primary").unwrap());
    s.begin_return();
    s.attempt = Some(Uuid::new_v4());
    let candidate = backup::restore(&dir, &s, false).unwrap();
    assert_eq!(
        files::hash(&candidate.join("forget-journal.json")).unwrap(),
        files::hash(&x.source.forget_journal).unwrap()
    );
    assert_eq!(fs::read_dir(&candidate).unwrap().count(), 3);
    let db = Connection::open(candidate.join("core.db")).unwrap();
    assert_eq!(
        db.query_row("SELECT v FROM records WHERE id=42", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "wal"
    );
}
#[test]
fn stale_or_cross_generation_supplement_cannot_enable_startup() {
    let x = Sandbox::new();
    let mut s = x.initial();
    s.started = now() - 2_000_000;
    s.begin_return();
    s.pg_offline = true;
    let mut export = Supplement {
        cut_id: s.cut_id,
        cut_epoch: s.cut_epoch,
        captured_ms: now() - 900_001,
        frozen: false,
        sha256: digest(b"old"),
    };
    assert_eq!(export.check(&s), Err(Failure::ProtectionUnavailable));
    export.captured_ms = now() - 1000;
    export.check(&s).unwrap();
    s.pg_offline = false;
    assert!(export.check(&s).is_err());
    export.captured_ms = now();
    export.cut_epoch += 1;
    assert!(export.check(&s).is_err());
}

#[test]
fn failed_pre_activation_snapshot_keeps_original_and_blocks_stale_proof() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    until(Snapshot, &x, &mut n, &mut j, &mut s);
    let mut evidence = n.proof(&s);
    evidence.epoch += 1;
    assert_eq!(
        evidence.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Stale)
    );
    let mut proof = n.proof(&s);
    proof.facts.remove(&PrivateChannelClosed);
    assert_eq!(
        proof.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::SingleWriter)
    );
    n.fail = Some(Snapshot);
    assert_eq!(
        drive(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::Process)
    );
    assert!(n.original && !n.gateway && !s.switched);
    assert!(s.primary.is_none() && s.report_hash.is_none());
    assert_eq!(s.exit(), 0);
}
#[test]
fn a_modified_drill_report_cannot_authorize_cut() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    until(Preflight, &x, &mut n, &mut j, &mut s);
    n.rehearse(&s);
    let path = x
        .root
        .join("drills")
        .join(format!("{}.json", n.drills[0].id));
    let mut report: DrillReport = files::json(&path).unwrap();
    report.journal.remove(1);
    files::save(&path, &report).unwrap();
    n.drills[0].report_hash = files::hash(&path).unwrap();
    assert_eq!(
        drive(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::Drill)
    );
    assert!(s.stopped_ms.is_none() && n.original);
}

#[test]
fn review_failure_after_primary_grant_is_never_automatic_handback() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    until(Observe, &x, &mut n, &mut j, &mut s);
    n.fail = Some(Observe);
    assert_eq!(
        drive(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::Process)
    );
    assert!(s.rollback_id.is_none() && n.primary && n.workspace);
}

#[test]
fn review_lost_prepare_ack_cannot_skip_freeze() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    until(Snapshot, &x, &mut n, &mut j, &mut s);
    s.intent();
    j.append(&s).unwrap();
    x.engine(&mut n).execute(&mut s.clone(), false).unwrap();
    rollback(&mut j, &mut s).unwrap();
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert!(n.freezes > 0);
}

#[test]
fn review_unverified_start_is_not_accepted_even_for_original() {
    let x = Sandbox::new();
    let (n, _j, mut s) = start(&x);
    s.begin_return();
    s.next = StartNode;
    let mut proof = n.proof(&s);
    proof.facts = BTreeSet::from([NodeOnly, NodeProbed, PermitRevoked]);
    assert!(proof.verify(&s, &x.supervisor_sha256, &n.accounts).is_err());
}

thread_local! {
    static TRIP: std::cell::Cell<Option<(usize,usize)>> = const {std::cell::Cell::new(None)};
}
struct PowerLoss;
pub(super) fn point() {
    TRIP.with(|trip| {
        if let Some((count, armed)) = trip.get() {
            if count == armed {
                trip.set(None);
                std::panic::resume_unwind(Box::new(PowerLoss));
            }
            trip.set(Some((count + 1, armed)));
        }
    });
}

#[test]
fn crash_matrix_every_journal_and_external_boundary() {
    let x = Sandbox::new();
    let initial = x.initial();
    let mut prepared = Node::new(&x);
    prepared.rehearse(&initial);
    // Each run gets a new journal and new files. Only immutable prerequisite
    // drill certificates and the unchanged source fixtures are shared.
    let run = |at: usize| {
        let case = files::Temporary::dir(&x.root).unwrap();
        // The CLI resolves the candidate relative to the handoff journal.
        // The engine, the launch fixture and the journal must share that root.
        let drills = case.path().join("drills");
        files::directory(&drills).unwrap();
        for drill in &prepared.drills {
            let name = format!("{}.json", drill.id);
            files::copy(&x.root.join("drills").join(&name), &drills.join(&name)).unwrap();
        }
        let x = Sandbox {
            root: case.path().to_owned(),
            source: x.source.clone(),
            log: x.log.clone(),
            supervisor_sha256: x.supervisor_sha256.clone(),
        };
        let mut n = Node::new(&x);
        n.drills = prepared.drills.clone();
        let mut s = initial.clone();
        s.cut_id = Uuid::new_v4();
        s.accounts_sha256 = None;
        s.set_prepared(initial.accounts.clone()).unwrap();
        s.started = now();
        let mut j = Journal::init(case.path(), &s).unwrap();
        assert_eq!(j.root(), n.root);
        let mut requested = false;
        TRIP.with(|trip| trip.set(Some((0, at))));
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
            assert!(s.rollback_id.is_none() && n.primary && n.workspace);
            requested = true;
            cli::request_return(&mut j, &mut s, false).unwrap();
            drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
        }));
        let trace = TRIP.with(|trip| trip.take());
        if let Err(e) = run {
            if !e.is::<PowerLoss>() {
                std::panic::resume_unwind(e);
            }
            n.check();
            n.ops.reboot();
            drop(j);
            (j, s) = Journal::resume(case.path()).unwrap();
            if requested {
                cli::request_return(&mut j, &mut s, false).unwrap();
            }
            drive(&mut j, &mut s, &mut x.engine(&mut n))
                .unwrap_or_else(|e| panic!("boundary {at}: {:?} {e:?}", s.next));
            if requested {
                assert!(n.original && s.rollback_id.is_some());
            } else {
                assert!(
                    s.rollback_id.is_none() && n.primary && n.workspace,
                    "automatic handback at {at}"
                );
            }
        } else {
            assert_eq!(at, usize::MAX);
        }
        assert_eq!(s.exit(), 0);
        n.check();
        trace.map(|(count, _)| count)
    };
    let total = run(usize::MAX).unwrap();
    for at in (0..total).rev() {
        assert_eq!(run(at), None);
    }
    println!("injected {total} crash boundaries, recovered {total}");
    assert!(total > 100);
}

#[test]
fn failed_candidate_gets_new_attempt_and_pg_is_reprobed() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    cli::request_return(&mut j, &mut s, false).unwrap();
    until(PrepareCandidate, &x, &mut n, &mut j, &mut s);
    assert!(s.frozen_ms.is_some());
    n.fail = Some(PrepareCandidate);
    assert!(advance(&mut j, &mut s, &mut x.engine(&mut n)).is_err());
    let old = s.attempt;
    fs::write(
        s.candidate_dir(&x.root.join(s.cut_id.to_string()))
            .unwrap()
            .join("core.db"),
        b"partial",
    )
    .unwrap();
    n.off = true;
    n.fail = None;
    cli::request_return(&mut j, &mut s, true).unwrap();
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert!(n.original && s.pg_offline && s.emergency && n.freezes == 2);
    assert_ne!(old, s.attempt);
}

#[test]
fn pre_freeze_export_forged_report_and_candidate_change_are_refused() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    cli::request_return(&mut j, &mut s, false).unwrap();
    until(StartNode, &x, &mut n, &mut j, &mut s);
    let mut old = s.supplement.clone().unwrap();
    old.frozen = false;
    for captured in [s.frozen_ms.unwrap() - 1, now()] {
        old.captured_ms = captured;
        assert_eq!(old.check(&s), Err(Failure::ProtectionUnavailable));
    }
    let path = s.candidate_dir(&x.root.join(s.cut_id.to_string())).unwrap();
    let inputs = return_check::inputs(&s, &x.log, None).unwrap();
    let report = path.join("verify.json");
    let mut forged: return_check::Report = files::json(&report).unwrap();
    forged.violations.insert("outbox".into(), 1);
    files::save(&report, &forged).unwrap();
    assert!(return_check::verify(&path, &inputs).is_err());
    forged.violations.insert("outbox".into(), 0);
    files::save(&report, &forged).unwrap();
    fs::write(path.join("runtime.db"), b"other").unwrap();
    assert_eq!(
        advance(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::Restore)
    );
    assert!(!n.original);
    let old_attempt = s.attempt;
    cli::request_return(&mut j, &mut s, false).unwrap();
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert!(n.original);
    assert_ne!(old_attempt, s.attempt);
}

#[test]
fn completed_cut_can_be_repeated_without_any_platform_action() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    let hash = files::hash(&x.root.join("handoff.db")).unwrap();
    n.fail = Some(StopAll);
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert_eq!(hash, files::hash(&x.root.join("handoff.db")).unwrap());
    assert!(s.rollback_id.is_none() && n.workspace);
}

#[test]
fn statistics_are_required_after_each_seal_and_failure_never_grants_that_scope() {
    for (step, public) in [(AnalyzePublic, true), (AnalyzePrimary, false)] {
        let x = Sandbox::new();
        let (mut n, mut j, mut s) = start(&x);
        until(step, &x, &mut n, &mut j, &mut s);
        assert!(s.import_for(public).is_ok());
        assert!(s.analysis_for(public).is_err());
        assert_eq!(n.public, !public);
        assert!(!n.primary);
        n.fail = Some(step);
        assert_eq!(
            drive(&mut j, &mut s, &mut x.engine(&mut n)),
            Err(Failure::Statistics)
        );
        assert!(n.original && s.rollback_id.is_some());
        assert_eq!(s.switched, !public);
        assert_eq!(s.exit(), 0);
    }
}
#[test]
fn statistics_share_the_original_outage_deadline() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    until(AnalyzePublic, &x, &mut n, &mut j, &mut s);
    let clock = s.stopped_ms;
    advance(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert_eq!(s.stopped_ms, clock);
    assert!(s.analysis_for(true).is_ok());
    assert_eq!(s.next, ActivatePublic);
    s.stopped_ms = Some(now() - limits::PUBLIC_MS - 1);
    assert_eq!(
        drive(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::Window)
    );
    assert!(n.original && !n.public && !n.primary);
}

#[test]
fn review_missing_log_directory_needs_explicit_emergency_and_new_stop_proof() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    cli::request_return(&mut j, &mut s, false).unwrap();
    n.off = true;
    let moved = x.root.join("detached-log");
    fs::rename(&x.log.edge.dir, &moved).unwrap();
    assert!(drive(&mut j, &mut s, &mut x.engine(&mut n)).is_err());
    assert!(s.pending && s.next == PrepareCandidate && !n.original);
    cli::request_return(&mut j, &mut s, true).unwrap();
    assert!(s.emergency && s.next == StopAll && !s.pg_offline && s.frozen_ms.is_none());
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert!(n.original && s.pg_offline && n.freezes == 2);
    assert!(!x.log.edge.dir.exists());
}

#[test]
fn review_repeated_emergency_can_resume_after_lost_ack() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    cli::request_return(&mut j, &mut s, false).unwrap();
    assert_eq!(
        cli::request_return(&mut j, &mut s, true),
        Err(Failure::Usage)
    );
    n.fail = Some(PrepareCandidate);
    assert!(drive(&mut j, &mut s, &mut x.engine(&mut n)).is_err());
    n.fail = None;
    cli::request_return(&mut j, &mut s, true).unwrap();
    drop(j);
    (j, s) = Journal::resume(&x.root).unwrap();
    cli::request_return(&mut j, &mut s, true).unwrap();
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert!(n.original && s.emergency && !s.pg_offline && n.freezes == 2);
    cli::request_return(&mut j, &mut s, true).unwrap();
    assert_eq!(s.next, Complete);
}

#[test]
fn export_after_freeze_loses_pg_then_retries_offline_and_after_pg_recovery() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    cli::request_return(&mut j, &mut s, false).unwrap();
    until(PrepareCandidate, &x, &mut n, &mut j, &mut s);
    n.off = true;
    assert_eq!(
        drive(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::Uncertain)
    );
    let first = s.attempt.unwrap();
    assert!(s.frozen_ms.is_some() && !s.pg_offline && !n.original);
    cli::request_return(&mut j, &mut s, false).unwrap();
    n.fail = Some(PrepareCandidate);
    assert_eq!(
        drive(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::Process)
    );
    let second = s.attempt.unwrap();
    assert!(s.pg_offline && s.frozen_ms.is_none() && first != second && !n.original);
    cli::request_return(&mut j, &mut s, false).unwrap();
    n.off = false;
    n.fail = None;
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert!(n.original && n.freezes == 3 && !s.pg_offline && !s.emergency);
    assert!(s.frozen_ms.is_some() && ![first, second].contains(&s.attempt.unwrap()));
}

#[test]
fn primary_snapshot_checkpoints_all_legacy_databases_without_copying_them() {
    let x = Sandbox::new();
    let state = x.initial();
    let dir = files::generation(&x.root, &state).unwrap();
    let handles:Vec<_>=x.source.accounts.values().map(|file|{
        let db=Connection::open(file).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; INSERT INTO records VALUES(42,'wal');").unwrap();
        let wal=file.with_extension("db-wal");
        assert!(fs::metadata(&wal).unwrap().len()>0);
        (db,wal)
    }).collect();
    assert_eq!(handles.len(), state.accounts.len());
    handles
        .last()
        .unwrap()
        .0
        .execute_batch("BEGIN IMMEDIATE")
        .unwrap();
    assert!(x.source.snapshot(&dir, &state, "primary").is_err());
    assert!(!dir.join("primary").exists());
    handles.last().unwrap().0.execute_batch("ROLLBACK").unwrap();
    x.source.snapshot(&dir, &state, "primary").unwrap();
    for (_, wal) in &handles {
        assert_eq!(fs::metadata(wal).unwrap().len(), 0);
    }
    let files = fs::read_dir(dir.join("primary"))
        .unwrap()
        .filter_map(|e| {
            let path = e.unwrap().path();
            path.extension()
                .is_some_and(|ext| ext == "db")
                .then_some(path)
        })
        .count();
    assert_eq!(files, 2);
}

#[test]
fn review_late_primary_ack_must_not_trigger_automatic_return() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    until(ActivatePrimary, &x, &mut n, &mut j, &mut s);
    n.lose_primary_ack = true;
    let result = drive(&mut j, &mut s, &mut x.engine(&mut n));
    assert!(n.primary && !n.original && n.freezes == 0 && s.rollback_id.is_none());
    assert_eq!(result, Err(Failure::GrantUncertain));
    s.stopped_ms = Some(now() - 600_001);
    j.append(&s).unwrap();
    n.ops.reboot();
    drop(j);
    (j, s) = Journal::resume(&x.root).unwrap();
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert!(n.primary && n.workspace && n.freezes == 0 && s.rollback_id.is_none());
}

#[test]
fn review_repeated_emergency_can_be_abandoned_after_pg_recovers() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    cli::request_return(&mut j, &mut s, false).unwrap();
    n.off = true;
    n.fail = Some(PrepareCandidate);
    assert_eq!(
        drive(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::Process)
    );
    cli::request_return(&mut j, &mut s, true).unwrap();
    assert_eq!(
        drive(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::Process)
    );
    assert!(s.emergency && s.pg_offline);
    let rejected = s.attempt;
    n.off = false;
    n.fail = None;
    cli::request_return(&mut j, &mut s, false).unwrap();
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert!(s.attempt != rejected && !s.emergency && !s.pg_offline && s.supplement.is_some());
    let path = s.candidate_dir(&x.root.join(s.cut_id.to_string())).unwrap();
    let db = Connection::open(path.join("core.db")).unwrap();
    let revoked: bool = db
        .query_row(
            "SELECT revoked_at IS NOT NULL FROM user_sessions",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!revoked);
}

#[test]
fn cut_and_rollback_bind_each_stopped_workspace_even_if_count_is_unchanged() {
    for (before, after) in [(0, 0), (0, 1), (1, 0), (1, 1), (0, 13)] {
        let x = Sandbox::with_accounts(
            (0..before).map(|_| Uuid::new_v4()).collect(),
            digest(b"core-site-v1"),
        );
        let (mut n, mut j, mut s) = start(&x);
        n.rehearsal_accounts
            .extend((0..after).map(|_| Uuid::new_v4()));
        let prepared = n.accounts.clone();
        until(Snapshot, &x, &mut n, &mut j, &mut s);
        let base = x.root.join("account-workspaces");
        files::directory(&base).unwrap();
        n.accounts.clear();
        for _ in 0..after {
            let id = Uuid::new_v4();
            let folder = base.join(digest(id.as_bytes()));
            files::directory(&folder).unwrap();
            for name in ["core.db", "runtime.db"] {
                Connection::open(folder.join(name))
                    .unwrap()
                    .execute_batch("CREATE TABLE test(id)")
                    .unwrap();
            }
            n.accounts.insert(id);
        }
        until(ImportPublic, &x, &mut n, &mut j, &mut s);
        let recorded = Journal::read(&x.root).unwrap();
        assert!(recorded.preflight_accounts().keys().eq(prepared.iter()));
        assert!(recorded.accounts.keys().eq(n.accounts.iter()));
        assert_eq!(recorded.additions_hash.is_some(), after != 0);
        until(StartPublic, &x, &mut n, &mut j, &mut s);
        if after > 0 {
            let mut proof = n.proof(&s);
            proof.other_accounts.pop_first();
            proof.other_accounts.insert(Uuid::new_v4());
            assert_eq!(
                proof.verify(&s, &x.supervisor_sha256, &n.accounts),
                Err(Failure::Isolation)
            );
        }
        drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
        assert!(n.primary && n.gateway && s.rollback_id.is_none());
        cli::request_return(&mut j, &mut s, false).unwrap();
        drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
        assert!(n.original && s.expected_accounts().keys().eq(n.accounts.iter()));
        n.check();
    }
}

#[test]
fn production_uses_rehearsal_scope_only_and_rechecks_stopped_count() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    until(Preflight, &x, &mut n, &mut j, &mut s);
    n.rehearse(&s);
    let d = &n.drills[0];
    let mut r: DrillReport =
        files::json(&x.root.join("drills").join(format!("{}.json", d.id))).unwrap();
    r.verify(d, &s, &x.supervisor_sha256, &n.accounts).unwrap();
    r.accounts.insert(s.wid);
    assert!(r.verify(d, &s, &x.supervisor_sha256, &n.accounts).is_err());
    r.accounts.remove(&s.wid);
    r.wid = s.wid;
    assert!(r.verify(d, &s, &x.supervisor_sha256, &n.accounts).is_err());
    let mut bad = d.clone();
    bad.edge = s.edge;
    assert!(bad.check(&s, &x.supervisor_sha256, &n.accounts).is_err());
    until(Snapshot, &x, &mut n, &mut j, &mut s);
    let added = Uuid::new_v4();
    let mut stopped = s.accounts.clone();
    stopped.insert(added, digest(added.as_bytes()));
    let dir = files::generation(&x.root, &s).unwrap();
    s.set_stopped(&dir, stopped).unwrap();
    assert_eq!(s.added().len(), 1);
    assert_eq!(mode::stopped_coverage(&dir, &s), Err(Failure::Drill));
}

#[test]
fn clock_slip_and_missing_the_service_goal_do_not_reverse_a_valid_cut() {
    for elapsed in [-4000, 61000] {
        let x = Sandbox::new();
        let (mut n, mut j, mut s) = start(&x);
        until(AnalyzePublic, &x, &mut n, &mut j, &mut s);
        s.stopped_ms = Some(now() - elapsed);
        drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
        assert!(s.rollback_id.is_none() && n.primary && n.gateway);
    }
}

#[test]
fn online_bad_log_reports_must_match_and_must_respect_both_pg_floors() {
    let x = Sandbox::new();
    let (mut n, mut j, mut s) = start(&x);
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    cli::request_return(&mut j, &mut s, false).unwrap();
    fs::write(x.log.path(s.cut_id, None), [1, 2]).unwrap();
    until(StartNode, &x, &mut n, &mut j, &mut s);
    assert_eq!(s.log_issues["edge"].issue, "corrupt");
    assert_eq!(Journal::read(&x.root).unwrap().log_issues, s.log_issues);
    assert!(return_check::warnings(&s.log_issues)[0].contains("起点未知"));
    let copy = s.candidate_dir(&x.root.join(s.cut_id.to_string())).unwrap();
    let inputs = return_check::inputs(&s, &x.log, None).unwrap();
    let broken = BTreeSet::from(["edge"]);
    for (cursor, privacy) in [(8, 3), (7, 4)] {
        let floor = postgres::ScopedSeals {
            cursor,
            privacy,
            ..Default::default()
        };
        assert_eq!(
            return_check::verified(&copy, &inputs, Some(&floor), &broken),
            Err(Failure::Ledger)
        );
    }
    let file = copy.join("verify.json");
    let mut report: return_check::Report = files::json(&file).unwrap();
    report.log_issues.get_mut("edge").unwrap().retained = 2;
    files::save(&file, &report).unwrap();
    assert!(return_check::verify(&copy, &inputs).is_err());
}
