//! Completely local host, with a fake legacy Node and disposable SQLite databases.
//! No network, OS service management or installed release is used by this drill.
use super::*;
use Fact::*;
use Step::*;
use backup::{Budget, Inventory};
use returning::{Decision, Effect, Outcome, Policy, ReturnProof, ReturnProvider, RoutineProof};
use rusqlite::Connection;
use std::{collections::BTreeMap, fs, path::PathBuf};

struct Sandbox {
    root: PathBuf,
    source: Inventory,
    log: PathBuf,
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
impl Sandbox {
    fn new() -> Self {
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
        let accounts = (0..12)
            .map(|n| (Uuid::new_v4(), sql(&format!("n{n}.db"))))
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
        let log = root.join("denials");
        files::create(&log).unwrap();
        let source = Inventory {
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
        Self { root, source, log }
    }
    fn initial(&self) -> State {
        State::new(Uuid::new_v4(), Uuid::new_v4(), "a".repeat(64), 1).unwrap()
    }
    fn engine<'a>(&'a self, platform: &'a mut Node) -> Engine<'a, Node> {
        Engine {
            platform,
            root: &self.root,
            protection: &self.log,
            inventory: &self.source,
            public_timeout_ms: 90_000,
        }
    }
    fn deny(&self, s: &State) {
        use std::io::Write;
        let obj = digest(b"old");
        let id = digest(format!("{}/session/{obj}/1", s.cut_id).as_bytes());
        let row=serde_json::to_vec(&serde_json::json!({"cutId":s.cut_id,"eventId":id,"object":obj,"action":"session","version":1})).unwrap();
        let mut out = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.log)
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
    applied: BTreeSet<(Uuid, u64, Step)>,
    accounts: BTreeSet<Uuid>,
    node_primary: bool,
    node_public: bool,
    gateway: bool,
    workspace: bool,
    pg: bool,
    off: bool,
    fail: Option<Step>,
    missing: Option<Domain>,
    visited: BTreeSet<Domain>,
    claims: usize,
    freeze: usize,
    held: bool,
}
impl Node {
    fn new(x: &Sandbox) -> Self {
        Self {
            applied: BTreeSet::new(),
            accounts: x.source.accounts.keys().copied().collect(),
            node_primary: true,
            node_public: true,
            gateway: false,
            workspace: false,
            pg: false,
            off: false,
            fail: None,
            missing: None,
            visited: BTreeSet::new(),
            claims: 0,
            freeze: 0,
            held: false,
        }
    }
    fn check(&self) {
        assert!(!(self.node_primary && (self.workspace || self.pg)));
        assert!(!(self.node_public && (self.gateway || self.pg)));
        assert_eq!(self.accounts.len(), 12);
    }
    fn proof(&self, s: &State) -> Evidence {
        let mut facts: BTreeSet<Fact> = GATES.iter().flat_map(|(v, _)| v.iter().copied()).collect();
        facts.extend([
            NoTasks,
            WorkersSettled,
            ReceiptsSaved,
            UploadsStopped,
            InboxDurable,
            NoReconnect,
            DirectoryChecked,
            AuthChecked,
            PrivilegesChecked,
            AdmissionChecked,
            LegacyExclusive,
            CancellationLoaded,
            DedupeLoaded,
            DevicesSynced,
            NoLegacyFallback,
            NoRedline,
            LegacyPrimaryUnchanged,
        ]);
        if self.node_primary {
            facts.extend([NodeOnly, OriginalOnly, ProxyNode, NodeProbed]);
        } else {
            facts.extend([DrainNewStopped, PrimaryClosed]);
        }
        if self.node_public {
            facts.insert(PublicStillLive);
        } else {
            facts.extend([PublicClosed, ChannelsClosed]);
        }
        if !self.workspace {
            facts.extend([PiStopped, WorkspaceStopped, NoEgress]);
        }
        if !self.gateway {
            facts.insert(GatewayStopped);
        }
        if self.gateway {
            facts.extend([NewPublicOnly, NodeSecondaryOnly, ProxyGateway]);
        }
        if self.pg {
            facts.insert(PgStamped);
        }
        if self.workspace {
            facts.insert(WorkEnabled);
        }
        if self.held {
            facts.extend([PermitRevoked, DrainNewStopped]);
        }
        if self.held && !self.workspace && !self.gateway {
            facts.extend([AutostartDisabled, SocketsClosed, LeaseExpired]);
        }
        if s.rollback_id.is_some() {
            facts.extend([
                SafeMode,
                NewBoot,
                PrivacyAdvanced,
                NewKeysOnly,
                NoCatchup,
                QuarantineApplied,
                OriginalOnly,
            ]);
        }
        if self.off {
            facts.insert(PgOffline);
        }
        let public = s.next == ImportPublic;
        let report = matches!(s.next, ImportPrimary | ImportPublic).then(|| ImportProof {
            cut_id: s.cut_id,
            cut_epoch: s.cut_epoch,
            wid: if public { s.edge } else { s.wid },
            batch: s.cut_id,
            snapshot: if public { &s.public } else { &s.primary }.clone().unwrap(),
            source_hash: digest(b"fixture"),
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
            paused: s.paused.clone(),
            policy: s.policy.clone(),
            facts,
            audit: Some(Audit {
                backup_hash: s.backup_hash.clone().unwrap_or_default(),
                pg_hash: s.before_pg.clone().unwrap_or_default(),
                restored_files: 19,
                restore_errors: 0,
                active_workers: 0,
                unconfirmed_starts: 0,
                resources: (1..=6)
                    .map(|class| ResourceSample {
                        class,
                        key: digest(&[class]),
                        node: u32::from(self.node_primary),
                        rust: u32::from(self.workspace),
                        unresolved: 0,
                    })
                    .collect(),
                isolation: self
                    .accounts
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
                offline_drill: s.wid,
                offline_result: 10,
                drill_replays: 0,
                drill_release: s.release.clone(),
            }),
            report,
        }
    }
}
impl Platform for Node {
    fn reconcile_jobs(&mut self, s: &State) -> Result<()> {
        if s.next == Step::RoutePublic && !self.pg {
            return Err(Failure::SingleWriter);
        }
        self.check();
        Ok(())
    }
    fn probe(&mut self, s: &State) -> Result<Option<Evidence>> {
        Ok(self
            .applied
            .contains(&(s.cut_id, s.epoch(), s.next))
            .then(|| self.proof(s)))
    }
    fn perform(&mut self, s: &State) -> Result<()> {
        if self.fail == Some(s.next) {
            return Err(Failure::Uncertain);
        }
        assert!(
            self.applied.insert((s.cut_id, s.epoch(), s.next)),
            "replayed host action"
        );
        match s.next {
            Drain => self.node_primary = false,
            FencePublic => self.node_public = false,
            RoutePublic => {
                assert!(self.pg && !self.node_public);
                self.gateway = true;
            }
            EnableWork => {
                assert!(self.gateway && self.pg);
                self.workspace = true;
            }
            Hold => self.held = true,
            StopRust => {
                assert!(self.held);
                self.gateway = false;
                self.workspace = false;
                if self.off {
                    self.pg = false
                }
            }
            StartSafe => {
                assert!(!self.pg);
                assert!(s.policy.is_some())
            }
            RouteNode | Cancel => {
                assert!(!self.pg);
                self.node_primary = true;
                self.node_public = true;
                self.held = true;
            }
            _ => (),
        }
        self.check();
        Ok(())
    }
    fn capacity(&self) -> Result<(u64, u64)> {
        Ok((100 << 30, 80 << 30))
    }
    fn pg_backup(&mut self, _: &Path, kind: &str, _: bool) -> Result<String> {
        if self.off {
            return Err(Failure::Postgres);
        }
        Ok(digest(kind.as_bytes()))
    }
    fn prepare_pg(&mut self, _: &State, _: bool) -> Result<()> {
        assert!(!self.node_primary && !self.pg);
        Ok(())
    }
    fn switch_pg(&mut self, _: &State, activate: bool) -> Result<()> {
        if self.off {
            return Err(Failure::Postgres);
        }
        if activate && !self.pg {
            self.claims += 1
        }
        if !activate && self.pg {
            self.freeze += 1
        }
        self.pg = activate;
        self.check();
        Ok(())
    }
}
impl ReturnProvider for Node {
    fn prepare_return(&mut self, s: &State, domain: Domain) -> Result<ReturnProof> {
        self.visited.insert(domain);
        if self.missing == Some(domain) {
            return Err(Failure::Uncertain);
        }
        let effects = if domain == Domain::Teams {
            [
                Outcome::Completed,
                Outcome::Unknown,
                Outcome::Sending,
                Outcome::Cancelled,
            ]
            .into_iter()
            .enumerate()
            .map(|(i, outcome)| Effect {
                key: digest(&[i as u8]),
                request_hash: digest(b"payload"),
                outcome,
                receipt: Some(digest(b"receipt")),
            })
            .collect()
        } else {
            Vec::new()
        };
        Ok(ReturnProof {
            domain,
            cut_id: s.cut_id,
            cut_epoch: s.cut_epoch,
            wid: if matches!(
                domain,
                Domain::Identity | Domain::SharedFeishu | Domain::PublicAssets
            ) {
                s.edge
            } else {
                s.wid
            },
            rollback_id: s.rollback_id.unwrap(),
            complete: true,
            effects,
            routines: Some(RoutineProof {
                cursors: vec![("plan".into(), 4, Some(40), true)],
                consumed: vec![("plan".into(), 20)],
                manual_ids: vec![],
            }),
        })
    }
}

// Drop and reopen the real journal before the action, after the action but
// before its completion record, and after the completion record at every step.
fn restart_each_step(x: &Sandbox, n: &mut Node) {
    loop {
        let (mut j, mut s) = Journal::resume(&x.root).unwrap();
        if s.next == Complete {
            return;
        }
        let action = s.next;
        s.intent();
        j.append(&s).unwrap();
        drop(j);
        let (j, mut intent) = Journal::resume(&x.root).unwrap();
        assert_eq!(intent.next, action);
        assert!(intent.pending);
        x.engine(n)
            .execute(&mut intent, true)
            .unwrap_or_else(|e| panic!("first {action:?} {e:?}"));
        drop(j);
        n.check();
        let (mut j, mut pending) = Journal::resume(&x.root).unwrap();
        advance(&mut j, &mut pending, &mut x.engine(n))
            .unwrap_or_else(|e| panic!("resume {action:?} {e:?}"));
        assert!(!pending.pending);
        assert_eq!(pending.next, action.successor());
        n.check();
    }
}

#[test]
fn interrupts_every_step_and_repeats_with_a_new_generation() {
    let x = Sandbox::new();
    let mut n = Node::new(&x);
    let mut s = x.initial();
    drop(Journal::init(&x.root, &s).unwrap());
    for cycle in 0..2 {
        if cycle != 0 {
            let (mut j, prior) = Journal::resume(&x.root).unwrap();
            s = State::new(
                prior.wid,
                prior.edge,
                prior.release.clone(),
                prior.epoch() + 1,
            )
            .unwrap();
            j.append(&s).unwrap();
            n.held = false;
        }
        restart_each_step(&x, &mut n);
        assert!(n.gateway && n.workspace);
        assert_eq!(n.claims, cycle + 1);
        for db in x.source.accounts.values() {
            Connection::open(db)
                .unwrap()
                .execute("UPDATE records SET v='latest'", [])
                .unwrap();
        }
        std::fs::File::create(&x.log).unwrap();
        x.deny(&s);
        let (mut j, mut current) = Journal::resume(&x.root).unwrap();
        assert_eq!(current.phase, Phase::RustActive);
        rollback(&mut j, &mut current).unwrap();
        drop(j);
        restart_each_step(&x, &mut n);
        let (mut j, mut returned) = Journal::resume(&x.root).unwrap();
        assert_eq!(returned.exit(), 0);
        assert_eq!(n.freeze, cycle + 1);
        assert_eq!(n.visited.len(), DOMAINS.len());
        let id = returned.rollback_id;
        rollback(&mut j, &mut returned).unwrap();
        drive(&mut j, &mut returned, &mut x.engine(&mut n)).unwrap();
        assert_eq!(id, returned.rollback_id);
        let dest = x
            .root
            .join(s.cut_id.to_string())
            .join(id.unwrap().to_string());
        let p: Policy = files::json(&dest.join("return.json")).unwrap();
        let candidate = Connection::open(dest.join("core.db")).unwrap();
        assert_eq!(
            candidate
                .query_row(
                    "SELECT count(*) FROM user_sessions WHERE revoked_at IS NOT NULL",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        assert_eq!(
            candidate
                .query_row("SELECT count(*) FROM cut_denied", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            candidate
                .query_row(
                    "SELECT count(*) FROM routine_occurrences WHERE status='pending'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        // Only a creation time observed on Core after the return fence
        // qualifies. Never post-date an operation to get past the fence.
        if now() <= p.fresh_keys_after {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let created = now();
        for (i, expected) in [
            (0, Decision::Receipt(digest(b"receipt"))),
            (1, Decision::Blocked),
            (2, Decision::Blocked),
            (3, Decision::Blocked),
            (4, Decision::New),
        ] {
            let id = digest(&[i]);
            let actual = returning::decide(
                &candidate,
                &p,
                Domain::Teams,
                &id,
                &digest(b"payload"),
                Some((p.boot, created)),
            )
            .unwrap();
            assert_eq!(actual, expected);
            assert_eq!(
                returning::decide(&candidate, &p, Domain::Teams, &id, &digest(b"late"), None)
                    .unwrap(),
                Decision::Blocked
            );
        }
        for db in x.source.accounts.values() {
            assert_eq!(
                Connection::open(db)
                    .unwrap()
                    .query_row("SELECT v FROM records", [], |r| r.get::<_, String>(0))
                    .unwrap(),
                "latest"
            );
        }
    }
}

#[test]
fn offline_rollback_torn_tail_and_one_failed_domain() {
    let x = Sandbox::new();
    let mut n = Node::new(&x);
    let mut s = x.initial();
    let mut j = Journal::init(&x.root, &s).unwrap();
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    n.off = true;
    n.workspace = false;
    n.gateway = false;
    n.missing = Some(Domain::Routines);
    fs::write(&x.log, [1, 2]).unwrap();
    rollback(&mut j, &mut s).unwrap();
    n.fail = Some(StopRust);
    assert_eq!(
        drive(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::Uncertain)
    );
    assert_eq!(s.exit(), 20);
    assert!(!n.node_primary);
    n.fail = None;
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert_eq!(s.exit(), 10);
    assert!(s.pg_offline && !s.preserved);
    assert_eq!(
        s.paused,
        BTreeSet::from([Domain::Identity, Domain::Routines])
    );
    assert!(n.node_primary && n.node_public && !n.pg);
}

#[test]
fn missing_evidence_wrong_cut_and_failed_handoff_never_grant_access() {
    let x = Sandbox::new();
    let mut n = Node::new(&x);
    let mut s = x.initial();
    s.next = Preflight;
    s.before_pg = Some(digest(b"pg"));
    s.backup_hash = Some(digest(b"snapshot"));
    for (gate, failure) in GATES {
        for fact in *gate {
            let mut proof = n.proof(&s);
            proof.facts.remove(fact);
            assert_eq!(proof.verify(&s, &n.accounts), Err(*failure));
        }
    }
    let mut proof = n.proof(&s);
    proof.epoch += 1;
    assert_eq!(proof.verify(&s, &n.accounts), Err(Failure::Stale));
    let mut proof = n.proof(&s);
    proof.other_accounts.pop_first();
    assert_eq!(proof.verify(&s, &n.accounts), Err(Failure::Isolation));
    assert_eq!(
        x.source.budget.check(100 << 30, 14 << 30),
        Err(Failure::Disk)
    );
    let mut s = x.initial();
    let mut j = Journal::init(&x.root, &s).unwrap();
    n.fail = Some(ImportPublic);
    assert_eq!(
        drive(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::Uncertain)
    );
    assert_eq!(s.phase, Phase::NodeActive);
    assert!(n.node_public && n.node_primary && !n.pg);
}

/// Exercise the native archive format against only a generated local test DB.
/// Role/global dumps are intentionally excluded on a shared development server.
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
fn corrupted_backup_and_expired_public_window_cancel_before_activation() {
    for timeout in [true, false] {
        let x = Sandbox::new();
        let mut n = Node::new(&x);
        let mut s = x.initial();
        let mut j = Journal::init(&x.root, &s).unwrap();
        while s.next != Activate {
            advance(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
        }
        if timeout {
            s.public_ms = Some(now() - 90_001);
            j.append(&s).unwrap();
        } else {
            fs::write(
                x.root.join(s.cut_id.to_string()).join("backup/core.db"),
                b"bad",
            )
            .unwrap();
        }
        let result = drive(&mut j, &mut s, &mut x.engine(&mut n));
        assert!(matches!(result, Err(Failure::Backup | Failure::Window)));
        assert!(n.node_primary && n.node_public && !n.pg);
        assert_eq!(n.claims, 0);
    }
}

#[test]
fn pg_loss_after_takeover_does_not_reopen_rust() {
    let x = Sandbox::new();
    let mut n = Node::new(&x);
    let mut s = x.initial();
    let mut j = Journal::init(&x.root, &s).unwrap();
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    rollback(&mut j, &mut s).unwrap();
    while s.next != Preserve {
        advance(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    }
    n.off = true;
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert!(!s.preserved);
    assert_eq!(s.phase, Phase::NodeActive);
    assert!(n.node_primary && n.node_public && !n.pg);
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
fn gate_evidence_must_match_real_counts_not_just_pass_flags() {
    let x = Sandbox::new();
    let n = Node::new(&x);
    let mut s = x.initial();
    s.next = Preflight;
    s.before_pg = Some(digest(b"pg"));
    s.backup_hash = Some(digest(b"backup"));
    let valid = n.proof(&s);
    assert!(valid.verify(&s, &n.accounts).is_ok());
    let mut proof = valid.clone();
    proof.audit.as_mut().unwrap().restore_errors = 1;
    assert_eq!(proof.verify(&s, &n.accounts), Err(Failure::Backup));
    let mut proof = valid.clone();
    proof.audit.as_mut().unwrap().resources[2].rust = 1;
    assert_eq!(proof.verify(&s, &n.accounts), Err(Failure::SingleWriter));
    let mut proof = valid.clone();
    proof.audit.as_mut().unwrap().isolation[0].login_while_down = 0;
    assert_eq!(proof.verify(&s, &n.accounts), Err(Failure::Isolation));
    let mut proof = valid;
    proof.audit.as_mut().unwrap().drill_replays = 1;
    assert_eq!(proof.verify(&s, &n.accounts), Err(Failure::Drill));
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
        assert!(job.contains("ThrottleInterval") && job.contains("AbandonProcessGroup"));
    }
    assert!(jobs[3].contains("/postgres</string>") && !jobs[3].contains("pg_ctl"));
    let pg = include_str!("../../ops/postgresql.conf");
    assert!(pg.contains("max_connections = 24") && pg.contains("listen_addresses = ''"));
    let hba = include_str!("../../ops/pg_hba.conf");
    assert!(!hba.contains("trust") && !hba.contains("nex_node"));
}

#[test]
fn every_registered_domain_gets_a_return_decision() {
    let source = include_str!("../../crates/core-admin/src/mapping/mod.rs");
    let expected: BTreeSet<_> = source
        .lines()
        .filter_map(|line| line.strip_prefix("pub mod ")?.strip_suffix(';'))
        .map(str::to_owned)
        .collect();
    let domains: BTreeSet<_> = DOMAINS
        .iter()
        .map(|d| {
            serde_json::to_value(d)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(expected, domains);
}

#[test]
fn abort_from_each_forward_intent_is_safe_even_before_ack() {
    let mut point = Backup;
    while point != Complete {
        let x = Sandbox::new();
        let mut n = Node::new(&x);
        let mut s = x.initial();
        let mut j = Journal::init(&x.root, &s).unwrap();
        while s.next != point {
            advance(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
        }
        s.intent();
        j.append(&s).unwrap();
        let mut lost = s.clone();
        x.engine(&mut n).execute(&mut lost, false).unwrap();
        drop(j);
        let (mut j, mut s) = Journal::resume(&x.root).unwrap();
        rollback(&mut j, &mut s).unwrap();
        drop(j);
        restart_each_step(&x, &mut n);
        assert!(n.node_primary && n.node_public && !n.pg && !n.workspace && !n.gateway);
        assert_eq!(Journal::read(&x.root).unwrap().exit(), 0);
        point = point.successor();
    }
}
