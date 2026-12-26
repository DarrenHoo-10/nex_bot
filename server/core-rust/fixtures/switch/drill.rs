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
        let accounts = (0..12).map(|_| Uuid::new_v4()).collect();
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
            CREATE TABLE agent_routines(id TEXT,enabled INTEGER,version INTEGER,next_due_at INTEGER,
                schedule_kind TEXT,interval_ms INTEGER,local_time TEXT,time_zone TEXT);
            CREATE TABLE routine_occurrences(id TEXT,routine_id TEXT,scheduled_at INTEGER,status TEXT,reason TEXT,retry_at INTEGER,finished_at INTEGER,trigger_source TEXT DEFAULT 'schedule',attempt INTEGER NOT NULL DEFAULT 0);
            INSERT INTO agent_routines VALUES('plan',1,4,20,'interval',20,NULL,'UTC');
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
        s
    }
    fn engine<'a>(&'a self, platform: &'a mut Node) -> Engine<'a, Node> {
        Engine {
            platform,
            root: &self.root,
            protection: &self.log,
            inventory: &self.source,
            supervisor_sha256: &self.supervisor_sha256,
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

type ReceiptKey = (Uuid, u64, Step, Option<String>);
type AppliedStep = (BTreeSet<Domain>, Option<String>);

struct Node {
    root: PathBuf,
    supervisor_sha256: String,
    drills: Vec<Drill>,
    applied: BTreeMap<ReceiptKey, AppliedStep>,
    accounts: BTreeSet<Uuid>,
    node_primary: bool,
    node_public: bool,
    gateway: bool,
    workspace: bool,
    pg: bool,
    off: bool,
    fail: Option<Step>,
    missing: BTreeSet<Domain>,
    visited: BTreeSet<Domain>,
    seals: Option<postgres::ScopedSeals>,
    claims: usize,
    freeze: usize,
    preserve_calls: usize,
    pg_backups: Vec<String>,
    freeze_failure: Option<Failure>,
    held: bool,
}
impl Node {
    fn new(x: &Sandbox) -> Self {
        Self {
            root: x.root.clone(),
            supervisor_sha256: x.supervisor_sha256.clone(),
            drills: Vec::new(),
            applied: BTreeMap::new(),
            accounts: x.source.accounts.keys().copied().collect(),
            node_primary: true,
            node_public: true,
            gateway: false,
            workspace: false,
            pg: false,
            off: false,
            fail: None,
            missing: BTreeSet::new(),
            visited: BTreeSet::new(),
            seals: None,
            claims: 0,
            freeze: 0,
            preserve_calls: 0,
            pg_backups: Vec::new(),
            freeze_failure: None,
            held: false,
        }
    }
    fn receipt_key(s: &State) -> ReceiptKey {
        let policy = (s.next == Step::ResumeDomain).then(|| s.policy.clone()).flatten();
        (s.cut_id, s.epoch(), s.next, policy)
    }
    fn check(&self) {
        assert!(!(self.node_primary && (self.workspace || self.pg)));
        assert!(!(self.node_public && (self.gateway || self.pg)));
        assert_eq!(self.accounts.len(), 12);
    }
    fn rehearse(&mut self, target: &State) {
        let reports = self.root.join("drills");
        files::directory(&reports).unwrap();
        self.drills.clear();
        for offline in [false, true] {
            // Isolated drill sandbox: distinct paths (config_digest) and distinct PG system_id,
            // matching release, supervisor_sha256, wid/edge, and the 12 legacy accounts.
            let x = Sandbox::with_accounts(
                self.accounts.iter().copied().collect(),
                self.supervisor_sha256.clone(),
            );
            let mut n = Node::new(&x);
            let mut s = State::new(
                target.wid,
                target.edge,
                target.release.clone(),
                target.cut_epoch,
            )
            .unwrap();
            let drill_config = digest(&serde_json::to_vec(&x.source).unwrap());
            let drill_pg_id = n.database_id().unwrap();
            assert_ne!(Some(&drill_config), target.config_digest.as_ref());
            assert_ne!(Some(drill_pg_id), target.pg_system_id);
            s.config_digest = Some(drill_config.clone());
            s.pg_system_id = Some(drill_pg_id);
            let dir = files::generation(&x.root, &s).unwrap();
            s.primary = Some(x.source.snapshot(&dir, &s, "primary").unwrap());
            s.public = Some(x.source.snapshot(&dir, &s, "public").unwrap());
            protections::prepare(&x.log, &s).unwrap();
            x.deny(&s);
            s.switched = true;
            s.phase = Phase::RustActive;
            s.next = Complete;
            n.node_primary = false;
            n.node_public = false;
            n.workspace = true;
            n.gateway = true;
            n.pg = true;
            n.off = offline;
            let mut journal = Journal::init(&x.root, &s).unwrap();
            rollback(&mut journal, &mut s).unwrap();
            drive(&mut journal, &mut s, &mut x.engine(&mut n)).unwrap();
            drop(journal);
            let exported = DrillReport::export(
                &x.root,
                &s.release,
                &self.supervisor_sha256,
                &self.accounts,
                s.wid,
                s.edge,
                &drill_config,
            )
            .unwrap();
            let path = reports.join(format!("{}.json", s.cut_id));
            files::save(&path, &exported).unwrap();
            let restored =
                Connection::open(dir.join(s.rollback_id.unwrap().to_string()).join("core.db"))
                    .unwrap();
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
                paused: exported.paused,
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
        if self.held && !self.node_primary && self.node_public {
            facts.extend([PrimaryUnavailable, LegacyResponsive]);
        }
        let public = s.next == ImportPublic;
        let report = matches!(s.next, ImportPrimary | ImportPublic).then(|| ImportProof {
            cut_id: s.cut_id,
            cut_epoch: s.cut_epoch,
            wid: if public { s.edge } else { s.wid },
            batch: s.cut_id,
            snapshot: if public { &s.public } else { &s.primary }.clone().unwrap(),
            source_hash: backup::source_hash(&dir, s, public).unwrap(),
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
        if s.next == Step::RoutePublic && !self.pg {
            return Err(Failure::SingleWriter);
        }
        self.check();
        Ok(())
    }
    fn probe(&mut self, s: &State) -> Result<Option<Evidence>> {
        let Some((paused, policy)) = self.applied.get(&Self::receipt_key(s)).cloned() else {
            return Ok(None);
        };
        let mut proof = self.proof(s);
        proof.paused = paused;
        proof.policy = policy;
        Ok(Some(proof))
    }
    fn perform(&mut self, s: &State) -> Result<()> {
        if self.fail == Some(s.next) {
            return Err(Failure::Uncertain);
        }
        assert!(
            self.applied
                .insert(Self::receipt_key(s), (s.paused.clone(), s.policy.clone()))
                .is_none(),
            "replayed host action"
        );
        match s.next {
            Backup => self.rehearse(s),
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
            RouteLegacy => {
                assert!(!self.node_primary && !self.gateway && !self.workspace && !self.pg);
                self.node_public = true;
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
            Preserve => {
                self.preserve_calls += 1;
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
        self.pg_backups.push(kind.to_owned());
        Ok(digest(kind.as_bytes()))
    }
    fn prepare_pg(&mut self, _: &State, _: bool) -> Result<()> {
        assert!(!self.node_primary && !self.pg);
        Ok(())
    }
    fn switch_pg(&mut self, _: &State, activate: bool) -> Result<()> {
        if !activate && let Some(failure) = self.freeze_failure {
            self.pg = false;
            return Err(failure);
        }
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
    fn with_routine_epoch(
        &self,
        _: &State,
        apply: impl FnOnce(i64) -> Result<bool>,
    ) -> Result<bool> {
        apply(7)
    }
    fn seals(&mut self, s: &State) -> Result<Option<postgres::ScopedSeals>> {
        if s.pg_offline && !s.preserved {
            return Ok(None);
        }
        Ok(self.seals.clone())
    }
    fn prepare_return(&mut self, s: &State, domain: Domain) -> Result<ReturnProof> {
        self.visited.insert(domain);
        if self.missing.contains(&domain) {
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
                resource_ref: None,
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
                authority_epoch: 7,
                frozen_at: 1,
                skipped: vec![],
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
            s.config_digest = prior.config_digest;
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
    n.missing.insert(Domain::Routines);
    x.deny(&s);
    use std::io::Write;
    fs::OpenOptions::new()
        .append(true)
        .open(x.log.path(s.cut_id, None))
        .unwrap()
        .write_all(&[1, 2])
        .unwrap();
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
    let restored = x
        .root
        .join(s.cut_id.to_string())
        .join(s.rollback_id.unwrap().to_string())
        .join("core.db");
    let db = Connection::open(restored).unwrap();
    let denied: i64 = db
        .query_row(
            "SELECT count(*) FROM cut_denied WHERE kind='session'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(denied, 1);
    assert_eq!(
        s.paused,
        BTreeSet::from([Domain::Identity, Domain::Routines])
    );
    assert!(n.node_primary && n.node_public && !n.pg);
}

#[test]
fn missing_or_damaged_protection_stops_before_routing_and_keeps_verified_prefix() {
    for missing in [false, true] {
        let x = Sandbox::new();
        let mut n = Node::new(&x);
        let mut s = x.initial();
        let mut j = Journal::init(&x.root, &s).unwrap();
        drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
        x.deny(&s);
        let path = x.log.path(s.cut_id, None);
        if missing {
            fs::remove_file(&path).unwrap()
        } else {
            let mut data = fs::read(&path).unwrap();
            let mid = data.len() / 2;
            data[mid + 5] ^= 1;
            fs::write(&path, data).unwrap();
            x.deny(&s);
        }
        rollback(&mut j, &mut s).unwrap();
        assert_eq!(
            drive(&mut j, &mut s, &mut x.engine(&mut n)),
            Err(Failure::Ledger)
        );
        assert_eq!((s.phase, s.next, s.exit()), (Phase::Hold, RouteLegacy, 20));
        assert!(!n.node_primary);
        if !missing {
            let restored = x
                .root
                .join(s.cut_id.to_string())
                .join(format!("legacy-{}.db", s.rollback_id.unwrap()));
            let db = Connection::open(restored).unwrap();
            let denied: i64 = db
                .query_row(
                    "SELECT count(*) FROM cut_denied WHERE kind='session'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(denied, 1);
        }
    }
}

#[test]
fn public_fence_uses_only_main_and_keeps_the_existing_archive() {
    let x = Sandbox::new();
    let mut n = Node::new(&x);
    let mut s = x.initial();
    let mut j = Journal::init(&x.root, &s).unwrap();
    while s.next != FencePublic {
        advance(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    }
    assert!(s.public_ms.is_none() && s.primary_pg.is_some() && s.pg_backup.is_none());
    while s.next != ArchiveSealed {
        advance(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    }
    // Public and primary windows have closed before the full sealed archive runs.
    assert!(s.public_live_ms.is_some() && s.work_live_ms.is_some() && s.pg_backup.is_none());
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert!(s.primary_pg.is_some() && s.pg_backup.is_some() && s.primary_pg != s.pg_backup);
    assert_eq!(n.pg_backups, vec!["before", "before", "primary_pg", "sealed"]);
    assert!(
        !x.root
            .join(s.cut_id.to_string())
            .join("public/runtime.db")
            .exists()
    );
}

#[test]
#[ignore = "explicit 764 MiB plus 364 MiB synthetic snapshot timing drill"]
fn large_public_window() {
    let x = Sandbox::new();
    for (path, mib) in [(&x.source.main, 764), (&x.source.runtime, 364)] {
        let mut db = Connection::open(path).unwrap();
        db.execute_batch("CREATE TABLE padding(payload BLOB);")
            .unwrap();
        let tx = db.transaction().unwrap();
        for _ in 0..mib {
            tx.execute("INSERT INTO padding VALUES(zeroblob(1048576))", [])
                .unwrap();
        }
        tx.commit().unwrap();
    }
    let mut n = Node::new(&x);
    let mut s = x.initial();
    let mut j = Journal::init(&x.root, &s).unwrap();
    let mut engine = x.engine(&mut n);
    while s.next != FencePublic {
        advance(&mut j, &mut s, &mut engine).unwrap();
    }
    let start = std::time::Instant::now();
    while s.next != EnableWork {
        advance(&mut j, &mut s, &mut engine).unwrap();
    }
    let window = start.elapsed();
    eprintln!(
        "synthetic public window {} ms, SQLite bytes {} + {}",
        window.as_millis(),
        x.source.main.metadata().unwrap().len(),
        x.source.runtime.metadata().unwrap().len()
    );
    assert!(window < std::time::Duration::from_secs(15));
}

#[test]
fn launch_contract_never_promotes_a_missing_mode_and_tolerates_full_logs() {
    let script = include_str!("../../ops/core-launch");
    for mode in ["legacy-only", "node-safe", "node-active"] {
        assert!(script.contains(mode));
    }
    assert!(script.contains("permits/node-mode") && script.contains("0:644"));
    assert!(script.contains("load_permit \"$base/permits/first-cut\""));
    assert!(script.contains("load_permit \"$base/permits/node-mode\""));
    assert!(script.contains("sysctl -n kern.bootsessionuuid"));
    assert!(script.contains("valid_uuid") && script.contains("valid_epoch"));
    assert!(
        script
            .lines()
            .filter(|line| line.contains("starts.log"))
            .all(|line| line.contains("|| :"))
    );
    assert!(!script.contains("exit 20") || !script.contains("|| exit 20"));
}

#[test]
fn freeze_failure_after_successful_probe_requires_an_exact_generation() {
    for failure in [Failure::Postgres, Failure::Stale] {
        let x = Sandbox::new();
        let mut n = Node::new(&x);
        let mut s = x.initial();
        let mut j = Journal::init(&x.root, &s).unwrap();
        drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
        rollback(&mut j, &mut s).unwrap();
        while s.next != Freeze {
            advance(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
        }
        n.freeze_failure = Some(failure);
        let result = advance(&mut j, &mut s, &mut x.engine(&mut n));
        if failure == Failure::Stale {
            assert_eq!(result, Err(Failure::Stale));
            assert_eq!(s.phase, Phase::Hold);
            assert!(!s.pg_offline);
        } else {
            result.unwrap();
            assert!(s.pg_offline);
            assert_eq!(s.next, RouteLegacy);
            advance(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
            assert!(n.node_public && !n.node_primary && s.next == Restore);
        }
    }
}

#[test]
fn failed_preflight_can_retry_same_generation_without_cancelling() {
    let x = Sandbox::new();
    let mut n = Node::new(&x);
    let mut s = x.initial();
    let mut j = Journal::init(&x.root, &s).unwrap();
    n.fail = Some(Preflight);
    assert!(drive(&mut j, &mut s, &mut x.engine(&mut n)).is_err());
    assert!(s.rollback_id.is_none() && s.next == Preflight);
    n.fail = None;
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert_eq!(s.phase, Phase::RustActive);
}

#[test]
fn paused_domain_has_an_audited_operator_exit_and_unknown_keys_stay_blocked() {
    let x = Sandbox::new();
    let mut n = Node::new(&x);
    let mut s = x.initial();
    let mut j = Journal::init(&x.root, &s).unwrap();
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    rollback(&mut j, &mut s).unwrap();
    n.missing.extend([Domain::Conversations, Domain::Routines]);
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert_eq!((s.phase, s.next, s.exit()), (Phase::NodeSafe, Complete, 10));
    assert_eq!(
        s.paused,
        BTreeSet::from([Domain::Conversations, Domain::Routines])
    );
    assert_eq!(n.preserve_calls, 1);

    let dir = x.root.join(s.cut_id.to_string());
    let pending = returning::pending(&dir, &s).unwrap();
    assert_eq!(pending["pending"].as_array().unwrap().len(), 2);
    let mut proof = n.prepare_return(&s, Domain::Teams).unwrap();
    let op = proof.effects[1].key.clone();
    proof.effects[1].outcome = Outcome::Completed;
    assert!(returning::reconcile(&dir, &s, Domain::Teams, &op, proof.clone()).unwrap());
    assert!(!returning::reconcile(&dir, &s, Domain::Teams, &op, proof).unwrap());
    assert_eq!(
        returning::pending(&dir, &s).unwrap()["pending"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Unpause first domain via dedicated ResumeDomain step: must NOT rerun Preserve
    // (whose cached receipt still carries the original 2-domain policy digest).
    n.missing.remove(&Domain::Conversations);
    let proof = n.prepare_return(&s, Domain::Conversations).unwrap();
    returning::resume_domain(&dir, &mut s, Domain::Conversations, &proof, &n, None).unwrap();
    assert_eq!(s.next, ResumeDomain);
    j.append(&s).unwrap();
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert_eq!((s.phase, s.next, s.exit()), (Phase::NodeSafe, Complete, 10));
    assert_eq!(s.paused, BTreeSet::from([Domain::Routines]));
    assert_eq!(n.preserve_calls, 1);

    // Unpause second domain with a simulated crash before drive() finishes:
    // resuming via drive() completes ResumeDomain and restores Phase::NodeActive (exit 0).
    n.missing.remove(&Domain::Routines);
    let proof = n.prepare_return(&s, Domain::Routines).unwrap();
    returning::resume_domain(&dir, &mut s, Domain::Routines, &proof, &n, None).unwrap();
    assert_eq!(s.next, ResumeDomain);
    j.append(&s).unwrap();
    drop(j);
    let (mut j, mut resumed) = Journal::resume(&x.root).unwrap();
    drive(&mut j, &mut resumed, &mut x.engine(&mut n)).unwrap();
    assert_eq!(
        (resumed.phase, resumed.next, resumed.exit()),
        (Phase::NodeActive, Complete, 0)
    );
    assert!(resumed.paused.is_empty());
    assert_eq!(n.preserve_calls, 1);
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

#[tokio::test]
async fn unresolved_workspace_intents_hide_objects_until_the_database_can_confirm() {
    use core_store::{
        Store, WriteTx,
        domains::identity::protection::{Action, Protection, ProtectionLog},
        postgres::fixture::{call, isolated},
    };
    isolated(|db| async move {
        let x = Sandbox::new();
        let mut s = x.initial();
        s.wid = db.wid;
        s.cut_id = db.cut;
        s.switched = true;
        s.begin_return();
        protections::prepare(&x.log, &s).unwrap();
        let log = ProtectionLog::open_workspace(&x.log.workspace.dir, s.cut_id, s.wid).unwrap();
        let ctx = core_store::test_support::workspace(s.wid, 1).0;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        for op in ["committed", "lost"] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.protect_changes(&log, op, vec![Protection::new(Action::BotDelete, op, 1)])
                .await
                .unwrap();
            if op == "committed" {
                tx.commit().await.unwrap();
            }
        }
        // Recovery must reopen the durable log without write authority.
        drop(log);
        let log = ProtectionLog::open_existing(&x.log.workspace.dir, s.cut_id, Some(s.wid)).unwrap();
        let seals = postgres::ScopedSeals {
            edge: BTreeMap::new(),
            workspace: store
                .read(&ctx)
                .await
                .unwrap()
                .committed_protections(&log, "committed")
                .await
                .unwrap()
                .into_iter()
                .map(|r| (r.event_id, r.operation_id.unwrap_or_default()))
                .collect(),
        };
        drop(log);
        let mut candidate = Connection::open_in_memory().unwrap();
        returning::initialize(&candidate, &s).unwrap();
        protections::replay(&x.log, &mut s, &mut candidate, None, true).unwrap();
        let count = "SELECT count(*) FROM cut_protection WHERE state='pending'";
        assert_eq!(
            candidate
                .query_row(count, [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        protections::replay(&x.log, &mut s, &mut candidate, Some(&seals), true).unwrap();
        let row: String = candidate
            .query_row("SELECT object FROM cut_denied", [], |r| r.get(0))
            .unwrap();
        assert_eq!(row, "committed");
        assert_eq!(
            candidate
                .query_row("SELECT count(*) FROM cut_denied", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
    })
    .await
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

#[test]
fn activation_rejects_stale_drills_a_changed_resource_inventory_or_another_snapshot() {
    let x = Sandbox::new();
    let mut n = Node::new(&x);
    let mut s = x.initial();
    let mut j = Journal::init(&x.root, &s).unwrap();
    while s.next != Verify {
        advance(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    }
    let valid = n.proof(&s);
    assert!(valid.verify(&s, &x.supervisor_sha256, &n.accounts).is_ok());
    let mut other = valid.clone();
    other.audit.as_mut().unwrap().resources[0].key = digest(b"another");
    assert_eq!(
        other.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Isolation)
    );
    let mut old = valid.clone();
    old.audit.as_mut().unwrap().drills[0].completed_ms = now() - 86_400_001;
    assert_eq!(
        old.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Drill)
    );
    let mut wrong_sup = valid.clone();
    wrong_sup.audit.as_mut().unwrap().drills[0].supervisor_sha256 = digest(b"other-site");
    assert_eq!(
        wrong_sup.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Drill)
    );
    let mut zero_pg = valid.clone();
    zero_pg.audit.as_mut().unwrap().drills[0].pg_system_id = 0;
    assert_eq!(
        zero_pg.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Drill)
    );
    let mut restricted = valid;
    restricted.audit.as_mut().unwrap().drills[0]
        .paused
        .insert(Domain::Teams);
    assert_eq!(
        restricted.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Drill)
    );
    let dir = files::generation(&x.root, &s).unwrap();
    let primary = backup::source_hash(&dir, &s, false).unwrap();
    assert_ne!(primary, backup::source_hash(&dir, &s, true).unwrap());
    s.public_import.as_mut().unwrap().source_hash = primary;
    assert_eq!(
        advance(&mut j, &mut s, &mut x.engine(&mut n)),
        Err(Failure::Import)
    );
}

#[test]
fn isolated_drill_export_rejects_wrong_accounts_release_or_broken_journal_chain() {
    let x = Sandbox::new();
    let mut n = Node::new(&x);
    let mut s = x.initial();
    let mut j = Journal::init(&x.root, &s).unwrap();
    advance(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    let valid = n.proof(&s);
    let drill = &valid.audit.as_ref().unwrap().drills[0];
    let path = x.root.join("drills").join(format!("{}.json", drill.id));
    let report: DrillReport = files::json(&path).unwrap();
    // Isolated drill has distinct PG system_id & config_digest yet passes verification.
    assert_ne!(Some(report.pg_system_id), s.pg_system_id);
    assert_ne!(Some(&report.config_digest), s.config_digest.as_ref());
    assert!(report.verify(drill, &s, &x.supervisor_sha256, &n.accounts).is_ok());

    // Wrong account list rejected
    let mut wrong_accounts = report.clone();
    wrong_accounts.accounts.pop_first();
    assert_eq!(
        wrong_accounts.verify(drill, &s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Drill)
    );
    // Wrong supervisor digest rejected
    let mut wrong_sup = report.clone();
    wrong_sup.supervisor_sha256 = digest(b"tampered-supervisor");
    assert_eq!(
        wrong_sup.verify(drill, &s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Drill)
    );
    // Tampered journal hash chain rejected
    let mut bad_chain = report.clone();
    bad_chain.journal[0].body = "{}".into();
    assert_eq!(
        bad_chain.verify(drill, &s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Drill)
    );
    // Stub single-row report without real rollback progression rejected
    let mut stub = report;
    let only = stub.journal.last().unwrap().body.clone();
    let stub_hash = digest(format!("first-cut/v1\n{only}").as_bytes());
    stub.journal = vec![journal::ChainRow {
        n: 1,
        body: only,
        checksum: stub_hash.clone(),
    }];
    stub.journal_tip = stub_hash;
    assert_eq!(
        stub.verify(drill, &s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Drill)
    );
}

#[test]
fn incomplete_tail_domain_requires_pg_preserve_and_seal_verification_before_resume() {
    use std::io::Write;
    let x = Sandbox::new();
    let mut n = Node::new(&x);
    let mut s = x.initial();
    let mut j = Journal::init(&x.root, &s).unwrap();
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    n.off = true;
    n.workspace = false;
    n.gateway = false;
    x.deny(&s);
    fs::OpenOptions::new()
        .append(true)
        .open(x.log.path(s.cut_id, None))
        .unwrap()
        .write_all(&[1, 2])
        .unwrap();
    rollback(&mut j, &mut s).unwrap();
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert_eq!((s.phase, s.next, s.exit()), (Phase::NodeSafe, Complete, 10));
    assert!(s.paused.contains(&Domain::Identity));
    assert!(s.incomplete_protections.contains(&Domain::Identity));

    // RouteLegacy evidence must match paused set
    let mut rl_state = s.clone();
    rl_state.next = RouteLegacy;
    let mut rl_proof = n.proof(&rl_state);
    rl_proof.facts.extend([PrimaryUnavailable, LegacyResponsive]);
    assert!(rl_proof.verify(&rl_state, &x.supervisor_sha256, &n.accounts).is_ok());
    rl_proof.paused.clear();
    assert_eq!(
        rl_proof.verify(&rl_state, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Ledger)
    );

    let dir = x.root.join(s.cut_id.to_string());
    let proof = n.prepare_return(&s, Domain::Identity).unwrap();
    // While PG is offline / not preserved, unpausing an incomplete-tail domain is forbidden.
    assert_eq!(
        returning::resume_domain(&dir, &mut s, Domain::Identity, &proof, &n, None),
        Err(Failure::Ledger)
    );

    // Even after PG comes back & preserve succeeds, an unaccounted committed seal blocks resume.
    s.preserved = true;
    s.pg_offline = false;
    let mut missing_seal = postgres::ScopedSeals::default();
    missing_seal
        .edge
        .insert(digest(b"lost-in-tail"), "op-lost".into());
    assert_eq!(
        returning::resume_domain(&dir, &mut s, Domain::Identity, &proof, &n, Some(&missing_seal)),
        Err(Failure::Ledger)
    );

    // Once PG seals confirm zero missing committed edge protections, resume-domain succeeds.
    let clean_seals = postgres::ScopedSeals::default();
    returning::resume_domain(&dir, &mut s, Domain::Identity, &proof, &n, Some(&clean_seals)).unwrap();
    assert!(!s.incomplete_protections.contains(&Domain::Identity));
    assert_eq!(s.next, ResumeDomain);
    j.append(&s).unwrap();
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert_eq!((s.phase, s.next, s.exit()), (Phase::NodeActive, Complete, 0));
}

#[test]
fn hold_exits_cover_pg_verified_recovery_and_offline_restricted_recovery() {
    // Exit 1a: PG available, mid-corrupted edge log, PG confirms zero missing committed seals.
    {
        let x = Sandbox::new();
        let mut n = Node::new(&x);
        let mut s = x.initial();
        let mut j = Journal::init(&x.root, &s).unwrap();
        drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
        x.deny(&s);
        let path = x.log.path(s.cut_id, None);
        let mut data = fs::read(&path).unwrap();
        let mid = data.len() / 2;
        data[mid + 5] ^= 1;
        fs::write(&path, data).unwrap();
        rollback(&mut j, &mut s).unwrap();
        assert_eq!(
            drive(&mut j, &mut s, &mut x.engine(&mut n)),
            Err(Failure::Ledger)
        );
        assert_eq!((s.phase, s.next, s.exit()), (Phase::Hold, RouteLegacy, 20));

        n.seals = Some(postgres::ScopedSeals::default());
        returning::begin_hold_recovery(&mut s, HoldRecovery::PgVerified).unwrap();
        j.append(&s).unwrap();
        drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
        assert_eq!((s.phase, s.next, s.exit()), (Phase::NodeActive, Complete, 0));
        let candidate = Connection::open(
            x.root
                .join(s.cut_id.to_string())
                .join(s.rollback_id.unwrap().to_string())
                .join("core.db"),
        )
        .unwrap();
        let revoked: i64 = candidate
            .query_row(
                "SELECT count(*) FROM user_sessions WHERE revoked_at IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(revoked, 1);
    }

    // Exit 1b: PG available, missing edge log WITH an unaccounted PG sealed event ->
    // records pending unknown_pg_seal, revokes all sessions, pauses Identity (exit 10).
    {
        let x = Sandbox::new();
        let mut n = Node::new(&x);
        let mut s = x.initial();
        let mut j = Journal::init(&x.root, &s).unwrap();
        drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
        fs::remove_file(x.log.path(s.cut_id, None)).unwrap();
        rollback(&mut j, &mut s).unwrap();
        assert_eq!(
            drive(&mut j, &mut s, &mut x.engine(&mut n)),
            Err(Failure::Ledger)
        );
        assert_eq!((s.phase, s.next, s.exit()), (Phase::Hold, RouteLegacy, 20));

        let mut pg_seals = postgres::ScopedSeals::default();
        let lost_id = digest(b"pg-committed-revoke");
        pg_seals.edge.insert(lost_id.clone(), "op-revoke-99".into());
        n.seals = Some(pg_seals.clone());
        returning::begin_hold_recovery(&mut s, HoldRecovery::PgVerified).unwrap();
        j.append(&s).unwrap();
        drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
        assert_eq!((s.phase, s.next, s.exit()), (Phase::NodeSafe, Complete, 10));
        assert!(s.paused.contains(&Domain::Identity));
        assert!(s.incomplete_protections.contains(&Domain::Identity));
        assert!(s.revoke_all_sessions);
        let dir = x.root.join(s.cut_id.to_string());
        let candidate =
            Connection::open(dir.join(s.rollback_id.unwrap().to_string()).join("core.db")).unwrap();
        let still_active: i64 = candidate
            .query_row(
                "SELECT count(*) FROM user_sessions WHERE revoked_at IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(still_active, 0);
        // Operator sees the missing seal in pending, reconciles it, then unpauses Identity.
        let pend = returning::pending(&dir, &s).unwrap();
        assert!(
            pend["pending"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["domain"] == "protection" && item["key"] == lost_id)
        );
        assert!(returning::resolve_protection(&dir, &s, &lost_id, &pg_seals).unwrap());
        let proof = n.prepare_return(&s, Domain::Identity).unwrap();
        returning::resume_domain(&dir, &mut s, Domain::Identity, &proof, &n, Some(&pg_seals)).unwrap();
        j.append(&s).unwrap();
        drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
        assert_eq!((s.phase, s.next, s.exit()), (Phase::NodeActive, Complete, 0));
    }

    // Exit 2: PG offline + missing edge log -> offline restricted recovery (NodeSafe, exit 10,
    // all sessions revoked, Identity paused & blocked from resume until PG returns).
    {
        let x = Sandbox::new();
        let mut n = Node::new(&x);
        let mut s = x.initial();
        let mut j = Journal::init(&x.root, &s).unwrap();
        drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
        n.off = true;
        n.workspace = false;
        n.gateway = false;
        fs::remove_file(x.log.path(s.cut_id, None)).unwrap();
        rollback(&mut j, &mut s).unwrap();
        assert_eq!(
            drive(&mut j, &mut s, &mut x.engine(&mut n)),
            Err(Failure::Ledger)
        );
        assert_eq!((s.phase, s.next, s.exit()), (Phase::Hold, RouteLegacy, 20));

        returning::begin_hold_recovery(&mut s, HoldRecovery::OfflineRestricted).unwrap();
        j.append(&s).unwrap();
        drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
        assert_eq!((s.phase, s.next, s.exit()), (Phase::NodeSafe, Complete, 10));
        assert!(s.pg_offline && !s.preserved && s.revoke_all_sessions);
        assert!(s.paused.contains(&Domain::Identity));
        assert!(s.incomplete_protections.contains(&Domain::Identity));
        let dir = x.root.join(s.cut_id.to_string());
        let candidate =
            Connection::open(dir.join(s.rollback_id.unwrap().to_string()).join("core.db")).unwrap();
        let still_active: i64 = candidate
            .query_row(
                "SELECT count(*) FROM user_sessions WHERE revoked_at IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(still_active, 0);
        let proof = n.prepare_return(&s, Domain::Identity).unwrap();
        assert_eq!(
            returning::resume_domain(&dir, &mut s, Domain::Identity, &proof, &n, None),
            Err(Failure::Ledger)
        );
    }
}

#[test]
fn missing_evidence_wrong_cut_and_failed_handoff_never_grant_access() {
    let x = Sandbox::new();
    let mut n = Node::new(&x);
    let mut s = x.initial();
    let mut j = Journal::init(&x.root, &s).unwrap();
    advance(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    for (gate, failure) in GATES {
        for fact in *gate {
            let mut proof = n.proof(&s);
            proof.facts.remove(fact);
            assert_eq!(
                proof.verify(&s, &x.supervisor_sha256, &n.accounts),
                Err(*failure)
            );
        }
    }
    let mut proof = n.proof(&s);
    proof.epoch += 1;
    assert_eq!(
        proof.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Stale)
    );
    let mut proof = n.proof(&s);
    proof.other_accounts.pop_first();
    assert_eq!(
        proof.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Isolation)
    );
    assert_eq!(
        x.source.budget.check(100 << 30, 14 << 30),
        Err(Failure::Disk)
    );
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
    let mut n = Node::new(&x);
    let mut s = x.initial();
    let mut j = Journal::init(&x.root, &s).unwrap();
    advance(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    let valid = n.proof(&s);
    assert!(valid.verify(&s, &x.supervisor_sha256, &n.accounts).is_ok());
    let mut proof = valid.clone();
    proof.audit.as_mut().unwrap().restore_errors = 1;
    assert_eq!(
        proof.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Backup)
    );
    let mut proof = valid.clone();
    proof.audit.as_mut().unwrap().resources[2].rust = 1;
    assert_eq!(
        proof.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::SingleWriter)
    );
    let mut proof = valid.clone();
    proof.audit.as_mut().unwrap().isolation[0].login_while_down = 0;
    assert_eq!(
        proof.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Isolation)
    );
    let mut proof = valid.clone();
    proof.audit.as_mut().unwrap().drills[0].wid = s.edge;
    assert_eq!(
        proof.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Drill)
    );
    let mut proof = valid.clone();
    proof.audit.as_mut().unwrap().restored_files -= 1;
    assert_eq!(
        proof.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Backup)
    );
    let mut proof = valid.clone();
    proof.audit.as_mut().unwrap().flows[0].passed = 0;
    assert_eq!(
        proof.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Backup)
    );
    let mut proof = valid.clone();
    proof.audit.as_mut().unwrap().flows[1].failed = 1;
    assert_eq!(
        proof.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Backup)
    );
    let mut proof = valid.clone();
    proof.audit.as_mut().unwrap().flows[2].observed_ms = now() - 86_400_001;
    assert_eq!(
        proof.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Backup)
    );
    let mut proof = valid.clone();
    proof.audit.as_mut().unwrap().flows.pop();
    assert_eq!(
        proof.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Backup)
    );
    let mut proof = valid;
    proof.audit.as_mut().unwrap().drills[1].replays = 1;
    assert_eq!(
        proof.verify(&s, &x.supervisor_sha256, &n.accounts),
        Err(Failure::Drill)
    );
}

#[test]
fn public_snapshot_rejects_live_runtime_modification_after_primary_fence() {
    for wal_mode in [false, true] {
        let x = Sandbox::new();
        let wal_conn = wal_mode.then(|| {
            let c = Connection::open(&x.source.runtime).unwrap();
            c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
                .unwrap();
            c
        });
        let mut n = Node::new(&x);
        let mut s = x.initial();
        let mut j = Journal::init(&x.root, &s).unwrap();
        while s.next != SnapshotPublic {
            advance(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
        }
        // Simulate an illegal write to live runtime.db between SnapshotPrimary and SnapshotPublic.
        // In WAL mode with autocheckpoint=0 this mutates only runtime.db-wal without touching the
        // main file header, proving WAL hashing catches out-of-band writes too.
        if let Some(conn) = wal_conn.as_ref() {
            conn.execute("INSERT INTO records VALUES(99, 'rogue-write')", [])
                .unwrap();
        } else {
            Connection::open(&x.source.runtime)
                .unwrap()
                .execute("INSERT INTO records VALUES(99, 'rogue-write')", [])
                .unwrap();
        }
        assert_eq!(
            advance(&mut j, &mut s, &mut x.engine(&mut n)),
            Err(Failure::SingleWriter)
        );
        drop(wal_conn);
    }
}

#[test]
fn next_generation_rejects_unsettled_effects_or_pending_protections() {
    let x = Sandbox::new();
    let mut n = Node::new(&x);
    let mut s = x.initial();
    let mut j = Journal::init(&x.root, &s).unwrap();
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    rollback(&mut j, &mut s).unwrap();
    drive(&mut j, &mut s, &mut x.engine(&mut n)).unwrap();
    assert_eq!((s.phase, s.next, s.exit()), (Phase::NodeActive, Complete, 0));

    let dir = x.root.join(s.cut_id.to_string());
    // Teams domain left two unsettled effects (Unknown & Sending) in candidate core.db.
    assert_eq!(returning::check_ready_for_next(&dir, &s), Err(Failure::Ledger));

    // Settle both unsettled effects.
    let mut proof = n.prepare_return(&s, Domain::Teams).unwrap();
    for idx in [1usize, 2usize] {
        let op = proof.effects[idx].key.clone();
        proof.effects[idx].outcome = Outcome::Completed;
        assert!(returning::reconcile(&dir, &s, Domain::Teams, &op, proof.clone()).unwrap());
    }
    assert!(returning::check_ready_for_next(&dir, &s).is_ok());

    // A pending protection record must also block advancing to the next cut.
    let candidate =
        Connection::open(dir.join(s.rollback_id.unwrap().to_string()).join("core.db")).unwrap();
    let pending_ev = digest(b"pending-prot");
    candidate
        .execute(
            "INSERT INTO cut_protection VALUES(?,?,?,?,?,?,?,?)",
            rusqlite::params![
                pending_ev,
                s.cut_id.to_string(),
                s.wid.to_string(),
                Some("op-1"),
                "bot_delete",
                "bot-1",
                1i64,
                "pending"
            ],
        )
        .unwrap();
    drop(candidate);
    assert_eq!(returning::check_ready_for_next(&dir, &s), Err(Failure::Ledger));

    let seals = postgres::ScopedSeals::default();
    assert!(returning::resolve_protection(&dir, &s, &pending_ev, &seals).unwrap());
    assert!(returning::check_ready_for_next(&dir, &s).is_ok());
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
