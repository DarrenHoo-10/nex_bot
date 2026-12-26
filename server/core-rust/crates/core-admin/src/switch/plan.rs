use super::*;
use journal::Journal;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Phase {
    NodeActive,
    Prepared,
    Draining,
    PrimaryFenced,
    Fenced,
    Verified,
    RustReady,
    RustActive,
    Hold,
    NodeSafe,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Backup,
    Preflight,
    Drain,
    FencePrimary,
    SnapshotPrimary,
    ImportPrimary,
    ArchivePrimary,
    FencePublic,
    SnapshotPublic,
    ImportPublic,
    Verify,
    Ready,
    Activate,
    RoutePublic,
    EnableWork,
    ArchiveSealed,
    Observe,
    Hold,
    StopRust,
    Freeze,
    RouteLegacy,
    Restore,
    PrepareReturn,
    StartSafe,
    RouteNode,
    CheckNode,
    ResumeNode,
    ResumeDomain,
    Preserve,
    Cancel,
    Complete,
}
use Step::*;
impl Step {
    pub fn successor(self) -> Self {
        match self {
            Backup => Preflight,
            Preflight => Drain,
            Drain => FencePrimary,
            FencePrimary => SnapshotPrimary,
            SnapshotPrimary => ImportPrimary,
            ImportPrimary => ArchivePrimary,
            ArchivePrimary => FencePublic,
            FencePublic => SnapshotPublic,
            SnapshotPublic => ImportPublic,
            ImportPublic => Verify,
            Verify => Ready,
            Ready => Activate,
            Activate => RoutePublic,
            RoutePublic => EnableWork,
            EnableWork => ArchiveSealed,
            ArchiveSealed => Observe,
            Observe => Complete,
            Hold => StopRust,
            StopRust => Freeze,
            Freeze => RouteLegacy,
            RouteLegacy => Restore,
            Restore => PrepareReturn,
            PrepareReturn => StartSafe,
            StartSafe => RouteNode,
            RouteNode => CheckNode,
            CheckNode => ResumeNode,
            ResumeNode => Preserve,
            ResumeDomain | Preserve | Cancel | Complete => Complete,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum HoldRecovery {
    PgVerified,
    OfflineRestricted,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub wid: Uuid,
    pub edge: Uuid,
    pub release: String,
    pub config_digest: Option<String>,
    #[serde(default)]
    pub pg_system_id: Option<i64>,
    #[serde(default)]
    pub expected_files: u64,
    #[serde(default)]
    pub resource_digest: Option<String>,
    pub phase: Phase,
    pub next: Step,
    pub pending: bool,
    pub rollback_id: Option<Uuid>,
    pub switched: bool,
    pub started: i64,
    pub drain_ms: Option<i64>,
    pub public_ms: Option<i64>,
    pub public_live_ms: Option<i64>,
    pub work_live_ms: Option<i64>,
    pub backup_ms: Option<i64>,
    pub before_pg: Option<String>,
    pub backup_hash: Option<String>,
    pub policy: Option<String>,
    pub preserved: bool,
    #[serde(default)]
    pub primary_pg: Option<String>,
    pub pg_backup: Option<String>,
    pub primary_import: Option<ImportProof>,
    pub public_import: Option<ImportProof>,
    pub pg_offline: bool,
    pub primary: Option<String>,
    pub public: Option<String>,
    pub paused: BTreeSet<Domain>,
    #[serde(default)]
    pub incomplete_protections: BTreeSet<Domain>,
    #[serde(default)]
    pub hold_recovery: Option<HoldRecovery>,
    #[serde(default)]
    pub revoke_all_sessions: bool,
    pub boot: Uuid,
}
#[derive(Clone, Copy, Debug, Ord, PartialOrd, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Domain {
    PublicAssets,
    Bots,
    Models,
    Dictation,
    CliEnvironment,
    Identity,
    Conversations,
    Devices,
    ExternalBots,
    Runtime,
    Approvals,
    Todos,
    Routines,
    Jobs,
    Groups,
    Attachments,
    Finance,
    Vault,
    Connectors,
    SharedFeishu,
    Feishu,
    Wecom,
    SyncPush,
    Teams,
    CliSessions,
    Memory,
    Library,
}
pub const DOMAINS: &[Domain] = &[
    Domain::PublicAssets,
    Domain::Bots,
    Domain::Models,
    Domain::Dictation,
    Domain::CliEnvironment,
    Domain::Identity,
    Domain::Conversations,
    Domain::Devices,
    Domain::ExternalBots,
    Domain::Runtime,
    Domain::Approvals,
    Domain::Todos,
    Domain::Routines,
    Domain::Jobs,
    Domain::Groups,
    Domain::Attachments,
    Domain::Finance,
    Domain::Vault,
    Domain::Connectors,
    Domain::SharedFeishu,
    Domain::Feishu,
    Domain::Wecom,
    Domain::SyncPush,
    Domain::Teams,
    Domain::CliSessions,
    Domain::Memory,
    Domain::Library,
];
impl State {
    pub fn new(wid: Uuid, edge: Uuid, release: String, epoch: u64) -> Result<Self> {
        if wid.is_nil()
            || edge.is_nil()
            || wid == edge
            || !valid_hash(&release)
            || epoch == 0
            || epoch >= i64::MAX as u64
        {
            return Err(Failure::InvalidConfig);
        }
        Ok(Self {
            cut_id: Uuid::new_v4(),
            cut_epoch: epoch,
            wid,
            edge,
            release,
            config_digest: None,
            pg_system_id: None,
            expected_files: 0,
            resource_digest: None,
            phase: Phase::NodeActive,
            next: Backup,
            pending: false,
            rollback_id: None,
            switched: false,
            started: now(),
            drain_ms: None,
            public_ms: None,
            public_live_ms: None,
            work_live_ms: None,
            backup_ms: None,
            before_pg: None,
            backup_hash: None,
            policy: None,
            preserved: false,
            primary_pg: None,
            pg_backup: None,
            primary_import: None,
            public_import: None,
            pg_offline: false,
            primary: None,
            public: None,
            paused: BTreeSet::new(),
            incomplete_protections: BTreeSet::new(),
            hold_recovery: None,
            revoke_all_sessions: false,
            boot: Uuid::new_v4(),
        })
    }
    pub fn epoch(&self) -> u64 {
        self.cut_epoch + u64::from(self.rollback_id.is_some())
    }
    pub fn begin_return(&mut self) {
        if self.rollback_id.is_some() {
            return;
        }
        self.rollback_id = Some(Uuid::new_v4());
        self.boot = Uuid::new_v4();
        self.switched |= self.next == Activate && self.pending;
        // An interrupted activation may already have committed. Always use
        // the post-write protocol in that case, even with PostgreSQL offline.
        self.next = if self.switched { Hold } else { Cancel };
        self.phase = Phase::Hold;
        self.pending = false;
    }
    pub(super) fn intent(&mut self) {
        self.pending = true;
        match self.next {
            Drain => self.drain_ms = Some(now()),
            FencePublic => self.public_ms = Some(now()),
            _ => (),
        }
    }
    fn finish(&mut self) {
        if matches!(self.next, ResumeNode | Cancel) {
            if self.drain_ms.is_some() {
                self.work_live_ms.get_or_insert_with(now);
            }
            if self.public_ms.is_some() {
                self.public_live_ms.get_or_insert_with(now);
            }
        }
        match self.next {
            Backup => self.backup_ms = Some(now()),
            Preflight => self.phase = Phase::Prepared,
            Drain => self.phase = Phase::Draining,
            FencePrimary => self.phase = Phase::PrimaryFenced,
            FencePublic => self.phase = Phase::Fenced,
            Verify => self.phase = Phase::Verified,
            Ready => self.phase = Phase::RustReady,
            Activate => {
                self.phase = Phase::RustActive;
                self.switched = true;
            }
            RoutePublic => self.public_live_ms = Some(now()),
            EnableWork => self.work_live_ms = Some(now()),
            StartSafe => self.phase = Phase::NodeSafe,
            ResumeNode | ResumeDomain | Cancel if self.paused.is_empty() => {
                self.phase = Phase::NodeActive
            }
            _ => (),
        }
        self.pending = false;
        self.next = self.next.successor();
    }
    pub fn exit(&self) -> u8 {
        if self.pending || self.next != Complete {
            20
        } else if self.paused.is_empty() {
            0
        } else {
            10
        }
    }
    pub fn traffic(&self) -> &'static str {
        if self.pending
            && matches!(
                self.next,
                RoutePublic | RouteNode | RouteLegacy | FencePublic | Hold | Cancel
            )
        {
            return "probe-required";
        }
        match self.phase {
            Phase::Hold | Phase::NodeSafe
                if matches!(self.next, Restore | PrepareReturn | StartSafe | RouteNode) =>
            {
                "node-legacy-primary-503"
            }
            Phase::Hold => "hold",
            Phase::NodeSafe if self.next <= RouteNode => "hold",
            Phase::NodeActive | Phase::Prepared | Phase::NodeSafe => "node",
            Phase::Draining | Phase::PrimaryFenced => "node-public",
            Phase::RustActive if self.public_live_ms.is_some() => "gateway",
            _ => "public-queue",
        }
    }
}

/// The control plane must reconcile an outstanding intent before performing
/// any action again. An unknown result is never permission to replay it.
pub trait Driver {
    fn execute(&mut self, state: &mut State, recover: bool) -> Result<()>;
}
pub fn advance(journal: &mut Journal, state: &mut State, driver: &mut impl Driver) -> Result<()> {
    let recovering = state.pending;
    if state.next == Complete {
        return Ok(());
    }
    if !recovering {
        let mut intent = state.clone();
        intent.intent();
        journal.append(&intent)?;
        *state = intent;
    }
    let mut completed = state.clone();
    driver.execute(&mut completed, recovering)?;
    completed.finish();
    journal.append(&completed)?;
    *state = completed;
    Ok(())
}

/// The import team owns source verification. This is the small sealed subset
/// consumed by the controller, tied to one frozen image and one PG generation.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportProof {
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub wid: Uuid,
    pub batch: Uuid,
    pub snapshot: String,
    pub source_hash: String,
    pub tables: u64,
    pub verified_tables: u64,
    pub sealed: bool,
    pub mismatches: u64,
    pub ciphertext: bool,
    pub objects: bool,
    pub projections: bool,
    pub chains: bool,
}
impl ImportProof {
    pub fn check(&self, s: &State, public: bool) -> Result<()> {
        let (wid, snapshot) = if public {
            (s.edge, &s.public)
        } else {
            (s.wid, &s.primary)
        };
        if self.cut_id == s.cut_id
            && self.cut_epoch == s.cut_epoch
            && self.wid == wid
            && !self.batch.is_nil()
            && valid_hash(&self.snapshot)
            && valid_hash(&self.source_hash)
            && snapshot.as_ref() == Some(&self.snapshot)
            && self.tables > 0
            && self.tables == self.verified_tables
            && self.sealed
            && self.mismatches == 0
            && self.ciphertext
            && self.objects
            && self.projections
            && self.chains
        {
            Ok(())
        } else {
            Err(Failure::Import)
        }
    }
}
