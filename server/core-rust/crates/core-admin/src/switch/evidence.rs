use super::*;

/// A fact names a measured assertion. Reports are produced by the independent
/// release probes, not by the service which is requesting a lease.
#[derive(Debug, Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fact {
    SqliteRestored,
    PgRestored,
    ConfigObjectsVerified,
    KeysVerified,
    ImportRehearsed,
    LoginRefresh,
    History,
    MessageAck,
    DeviceAdmission,
    WorkerAck,
    Timers,
    Feishu,
    Wecom,
    DeviceActions,
    TeamDispatch,
    OtherEffects,
    StaleDenied,
    RestartDenied,
    ReplayDenied,
    UnknownHeld,
    FsDenied,
    RolesDenied,
    ObjectsDenied,
    MissingFilterDenied,
    WrongCredentialsDenied,
    CrashContinuity,
    HangContinuity,
    PublicRecovery,
    OfflineReturn,
    ReentrantReturn,
    IndependentTerminal,
    ReturnBinaryVerified,
    NodeOnly,
    NoTasks,
    WritersStopped,
    FilesClosed,
    PortFree,
    DirectoryChecked,
    MappingReady,
    GatewayOnly,
    LegacyPrivate,
    PrimaryUnavailable,
    WorkEnabled,
    LegacyPrimaryUnchanged,
    NoRedline,
    PermitRevoked,
    AutostartDisabled,
    LeaseExpired,
    Sanitized,
    QueriesPassed,
    NodeProbed,
    WorkspaceDirsClean,
    RootKeyDecrypted,
    DeletedDirsChecked,
    SidecarsClean,
    RootKeyMatched,
    PrivateChannelClosed,
}
use Fact::*;
pub const GATES: &[(&[Fact], Failure)] = &[
    (
        &[
            SqliteRestored,
            PgRestored,
            ConfigObjectsVerified,
            KeysVerified,
            ImportRehearsed,
            LoginRefresh,
            History,
            MessageAck,
            DeviceAdmission,
            WorkerAck,
        ],
        Failure::Backup,
    ),
    (
        &[
            Timers,
            Feishu,
            Wecom,
            DeviceActions,
            TeamDispatch,
            OtherEffects,
            StaleDenied,
            RestartDenied,
            ReplayDenied,
            UnknownHeld,
        ],
        Failure::SingleWriter,
    ),
    (
        &[
            FsDenied,
            RolesDenied,
            ObjectsDenied,
            MissingFilterDenied,
            WrongCredentialsDenied,
            CrashContinuity,
            HangContinuity,
            PublicRecovery,
        ],
        Failure::Isolation,
    ),
    (
        &[
            OfflineReturn,
            ReentrantReturn,
            IndependentTerminal,
            ReturnBinaryVerified,
        ],
        Failure::Drill,
    ),
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StopProof {
    pub processes: u32,
    pub loaded_jobs: u32,
    pub listeners: u32,
    pub open_files: u32,
    pub disabled_jobs: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub cut_id: Uuid,
    pub epoch: u64,
    pub release: String,
    pub step: Step,
    pub observed_ms: i64,
    pub facts: BTreeSet<Fact>,
    pub stop: Option<StopProof>,
    pub installed: Option<return_check::Candidate>,
    #[serde(default)]
    pub restart: Option<return_check::Restart>,
    pub other_accounts: BTreeSet<Uuid>,
    pub report_hash: Option<String>,
    pub report: Option<ImportProof>,
    pub audit: Option<Audit>,
}
impl Evidence {
    pub fn verify(
        &self,
        s: &State,
        supervisor_sha256: &str,
        others: &BTreeSet<Uuid>,
    ) -> Result<()> {
        self.verify_for(s, supervisor_sha256, others, mode::Mode::Production)
            .map(|_| ())
    }
    pub(crate) fn verify_for(
        &self,
        s: &State,
        supervisor_sha256: &str,
        others: &BTreeSet<Uuid>,
        mode: mode::Mode,
    ) -> Result<Option<mode::Bootstrap>> {
        let mut bootstrap = None;
        if self.cut_id != s.cut_id
            || self.epoch != s.epoch()
            || self.release != s.release
            || self.step != s.next
            || !limits::fresh(self.observed_ms)
        {
            return Err(Failure::Stale);
        }
        let has = |need: &[Fact]| need.iter().all(|f| self.facts.contains(f));
        use Step::*;
        if s.next == Preflight {
            let audit = self.audit.as_ref().ok_or(Failure::Drill)?;
            bootstrap = mode::bootstrap(mode, s, &audit.drills)?;
            for (group, failure) in GATES {
                if !group.iter().all(|fact| {
                    has(&[*fact])
                        || (*fact == OfflineReturn
                            && bootstrap.as_ref().is_some_and(|b| b.missing_offline))
                }) {
                    return Err(*failure);
                }
            }
            audit.verify(s, supervisor_sha256, others)?;
        }
        if matches!(
            s.next,
            Preflight | StartPublic | StartPrimary | Observe | StartNode
        ) && ([s.wid, s.edge, Uuid::nil()]
            .iter()
            .any(|w| others.contains(w))
            || &self.other_accounts != others)
        {
            return Err(Failure::Isolation);
        }
        let stopped = &[
            PermitRevoked,
            AutostartDisabled,
            WritersStopped,
            PortFree,
            FilesClosed,
            PrivateChannelClosed,
        ];
        let required: &[Fact] = match s.next {
            Preflight => &[NodeOnly, NoTasks, MappingReady, RootKeyMatched],
            StopNode | Snapshot | ImportPublic | ActivatePublic | StopAll => stopped,
            StartPublic | ImportPrimary | ActivatePrimary => &[
                GatewayOnly,
                LegacyPrivate,
                PrimaryUnavailable,
                DirectoryChecked,
            ],
            StartPrimary => &[GatewayOnly, LegacyPrivate, WorkEnabled],
            Observe => &[
                GatewayOnly,
                LegacyPrivate,
                WorkEnabled,
                LegacyPrimaryUnchanged,
                NoRedline,
            ],
            PrepareCandidate => stopped,
            StartNode => &[
                NodeOnly,
                NodeProbed,
                PermitRevoked,
                WorkspaceDirsClean,
                RootKeyDecrypted,
                DeletedDirsChecked,
                SidecarsClean,
            ],
            Backup | AnalyzePublic | AnalyzePrimary | Archive | Preserve | Complete => {
                return Err(Failure::Stale);
            }
        };
        if !has(required) || (s.next == StopAll && s.pg_offline && !has(&[LeaseExpired])) {
            return Err(Failure::SingleWriter);
        }
        if has(stopped)
            && !self.stop.as_ref().is_some_and(|proof| {
                proof.processes == 0
                    && proof.loaded_jobs == 0
                    && proof.listeners == 0
                    && proof.open_files == 0
                    && proof.disabled_jobs == 5
            })
        {
            return Err(Failure::SingleWriter);
        }
        if s.next == PrepareCandidate && !has(&[Sanitized, QueriesPassed])
            || s.next == StartNode
                && (self.report_hash != s.report_hash
                    || match &self.restart {
                        None => self.installed != s.candidate,
                        Some(measured) => {
                            self.installed.is_some()
                                || !measured.valid()
                                || s.rollback_ms.is_none_or(|t| {
                                    measured.observed_ms < t.saturating_sub(limits::SKEW_MS)
                                })
                        }
                    }
                    || s.switched && s.candidate.is_none())
        {
            return Err(Failure::Ledger);
        }
        Ok(bootstrap)
    }
}

/// Ordered as timers, shared channels, private channels, dispatch, device
/// actions, then other external writes. Keys within a class are stable aliases.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceSample {
    pub class: u8,
    pub key: String,
    pub node: u32,
    pub rust: u32,
    pub unresolved: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IsolationSample {
    pub account: Uuid,
    pub denied_reads: u32,
    pub denied_writes: u32,
    pub successful_cross_scope: u32,
    pub login_while_down: u32,
    pub writes_while_down: u32,
    pub events_while_down: u32,
}
#[derive(Clone, Copy, Debug, Ord, PartialOrd, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MainFlow {
    LoginRefresh,
    History,
    MessageAck,
    DeviceAdmission,
    WorkerAck,
}
pub const MAIN_FLOWS: &[MainFlow] = &[
    MainFlow::LoginRefresh,
    MainFlow::History,
    MainFlow::MessageAck,
    MainFlow::DeviceAdmission,
    MainFlow::WorkerAck,
];
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlowSample {
    pub flow: MainFlow,
    pub observed_ms: i64,
    pub passed: u32,
    pub failed: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Audit {
    pub backup_hash: String,
    pub pg_hash: String,
    pub restored_files: u64,
    pub restore_errors: u64,
    pub flows: Vec<FlowSample>,
    pub resources: Vec<ResourceSample>,
    pub active_workers: u32,
    pub unconfirmed_starts: u32,
    pub isolation: Vec<IsolationSample>,
    pub drills: Vec<Drill>,
    pub isolation_ms: i64,
    pub config_digest: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Drill {
    pub id: Uuid,
    pub wid: Uuid,
    pub edge: Uuid,
    pub offline: bool,
    pub result: u8,
    pub replays: u64,
    pub release: String,
    pub supervisor_sha256: String,
    pub config_digest: String,
    pub pg_system_id: i64,
    pub completed_ms: i64,
    pub report_hash: String,
}
impl Drill {
    pub fn check(&self, s: &State, supervisor_sha256: &str, others: &BTreeSet<Uuid>) -> Result<()> {
        if self.id.is_nil()
            || [s.cut_id, s.wid, s.edge].contains(&self.id)
            || others.contains(&self.id)
            || !mode::separate(self.wid, self.edge, s, others)
            || self.release != s.release
            || self.supervisor_sha256 != supervisor_sha256
            || !valid_hash(&self.supervisor_sha256)
            || !valid_hash(&self.config_digest)
            || self.pg_system_id == 0
            || Some(self.pg_system_id) == s.pg_system_id
            || s.config_digest.as_ref() == Some(&self.config_digest)
            || !mode::fresh(self.completed_ms)
            || !valid_hash(&self.report_hash)
            || self.replays != 0
            || self.result != 0
        {
            return Err(Failure::Drill);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrillReport {
    pub id: Uuid,
    pub wid: Uuid,
    pub edge: Uuid,
    pub accounts: BTreeSet<Uuid>,
    pub release: String,
    pub supervisor_sha256: String,
    pub config_digest: String,
    pub pg_system_id: i64,
    pub offline: bool,
    pub result: u8,
    pub started_ms: i64,
    pub completed_ms: i64,
    pub journal_tip: String,
    pub journal: Vec<journal::ChainRow>,
}

const REQUIRED_ROLLBACK_STEPS: &[Step] = &[
    Step::StopAll,
    Step::PrepareCandidate,
    Step::StartNode,
    Step::Preserve,
];

fn verify_rollback_progression(states: &[State]) -> Result<()> {
    let mut needed = REQUIRED_ROLLBACK_STEPS.iter().peekable();
    let last = states.last().ok_or(Failure::Drill)?;
    for st in states.iter().filter(|st| {
        st.rollback_id == last.rollback_id
            && st.cut_id == last.cut_id
            && st.cut_epoch == last.cut_epoch
    }) {
        if needed
            .peek()
            .is_some_and(|&&step| st.next == step && st.pending)
        {
            needed.next();
        }
    }
    if last.emergency
        || last.supplement.is_none()
        || last
            .rollback_ms
            .zip(last.returned_ms)
            .is_none_or(|(start, end)| {
                !(-limits::SKEW_MS..=limits::PREPARE_MS + 720_000)
                    .contains(&end.saturating_sub(start))
            })
        || needed.peek().is_some()
    {
        return Err(Failure::Drill);
    }
    Ok(())
}

impl DrillReport {
    pub fn export(
        drill_root: &Path,
        release: &str,
        supervisor_sha256: &str,
        accounts: &BTreeSet<Uuid>,
        wid: Uuid,
        edge: Uuid,
        expected_config_digest: &str,
    ) -> Result<Self> {
        let (state, tip, rows) = Journal::export_chain(drill_root)?;
        let (_, states) = journal::verify_chain(&rows, &tip)?;
        verify_rollback_progression(&states)?;
        let pg_system_id = state
            .pg_system_id
            .filter(|&id| id != 0)
            .ok_or(Failure::Drill)?;
        if state.preflight_accounts().keys().ne(accounts.iter())
            || state.wid != wid
            || state.edge != edge
            || state.release != release
            || !valid_hash(supervisor_sha256)
            || state.config_digest.as_deref() != Some(expected_config_digest)
            || !valid_hash(expected_config_digest)
            || !state.switched
            || state.rollback_id.is_none()
            || state.pending
            || state.next != Step::Complete
            || state.phase != Phase::NodeActive
            || state.report_hash.is_none()
        {
            return Err(Failure::Drill);
        }
        let completed_ms = now();
        if state.started > completed_ms.saturating_add(limits::SKEW_MS)
            || completed_ms.saturating_sub(state.started) > 86_400_000
        {
            return Err(Failure::Drill);
        }
        Ok(Self {
            id: state.cut_id,
            wid: state.wid,
            edge: state.edge,
            accounts: accounts.clone(),
            release: state.release.clone(),
            supervisor_sha256: supervisor_sha256.to_owned(),
            config_digest: expected_config_digest.to_owned(),
            pg_system_id,
            offline: state.pg_offline,
            result: state.exit(),
            started_ms: state.started,
            completed_ms,
            journal_tip: tip,
            journal: rows,
        })
    }

    pub fn verify(
        &self,
        drill: &Drill,
        s: &State,
        supervisor_sha256: &str,
        others: &BTreeSet<Uuid>,
    ) -> Result<()> {
        if self.id != drill.id
            || self.wid != drill.wid
            || self.edge != drill.edge
            || !mode::separate(self.wid, self.edge, s, others)
            || !mode::representative(&self.accounts, s, others)
            || self.accounts.contains(&self.wid)
            || self.accounts.contains(&self.edge)
            || self.release != s.release
            || self.supervisor_sha256 != supervisor_sha256
            || self.supervisor_sha256 != drill.supervisor_sha256
            || !valid_hash(&self.config_digest)
            || self.config_digest != drill.config_digest
            || self.pg_system_id == 0
            || Some(self.pg_system_id) == s.pg_system_id
            || s.config_digest.as_ref() == Some(&self.config_digest)
            || self.pg_system_id != drill.pg_system_id
            || self.offline != drill.offline
            || self.result != drill.result
            || self.started_ms > self.completed_ms
            || self.completed_ms != drill.completed_ms
            || !mode::fresh(self.completed_ms)
            || self.completed_ms.saturating_sub(self.started_ms) > 86_400_000
        {
            return Err(Failure::Drill);
        }
        let (final_state, states) =
            journal::verify_chain(&self.journal, &self.journal_tip).map_err(|_| Failure::Drill)?;
        verify_rollback_progression(&states)?;
        if states.iter().any(|st| {
            st.wid != self.wid
                || st.edge != self.edge
                || st
                    .accounts
                    .keys()
                    .any(|id| [s.wid, s.edge].contains(id) || others.contains(id))
        }) {
            return Err(Failure::Drill);
        }
        if final_state
            .preflight_accounts()
            .keys()
            .ne(self.accounts.iter())
            || final_state.cut_id != self.id
            || final_state.rollback_id.is_none()
            || !final_state.switched
            || final_state.pending
            || final_state.next != Step::Complete
            || final_state.pg_offline != self.offline
            || final_state.wid != self.wid
            || final_state.edge != self.edge
            || final_state.release != self.release
            || final_state.config_digest.as_deref() != Some(self.config_digest.as_str())
            || final_state.pg_system_id != Some(self.pg_system_id)
            || final_state.exit() != self.result
            || final_state.started != self.started_ms
            || final_state.phase != Phase::NodeActive
            || final_state.report_hash.is_none()
        {
            return Err(Failure::Drill);
        }
        Ok(())
    }
}
impl Audit {
    fn verify(&self, s: &State, supervisor_sha256: &str, others: &BTreeSet<Uuid>) -> Result<()> {
        if Some(&self.backup_hash) != s.backup_hash.as_ref()
            || Some(&self.pg_hash) != s.before_pg.as_ref()
            || self.restored_files == 0
            || self.restored_files != s.expected_files
            || self.restore_errors != 0
        {
            return Err(Failure::Backup);
        }
        let mut seen_flows = BTreeSet::new();
        for sample in &self.flows {
            if !seen_flows.insert(sample.flow)
                || sample.passed == 0
                || sample.failed != 0
                || !mode::fresh(sample.observed_ms)
            {
                return Err(Failure::Backup);
            }
        }
        if seen_flows != MAIN_FLOWS.iter().copied().collect() {
            return Err(Failure::Backup);
        }
        if self.active_workers != 0 || self.unconfirmed_starts != 0 {
            return Err(Failure::SingleWriter);
        }
        let mut distinct = BTreeSet::new();
        let mut classes = BTreeSet::new();
        for row in &self.resources {
            if !valid_hash(&row.key)
                || !distinct.insert((row.class, &row.key))
                || row.rust != 0
                || row.node != u32::from(s.next == Step::Preflight)
                || row.unresolved != 0
            {
                return Err(Failure::SingleWriter);
            }
            classes.insert(row.class);
        }
        if classes != (1..=6).collect() {
            return Err(Failure::SingleWriter);
        }
        let mut accounts = BTreeSet::new();
        for r in &self.isolation {
            if !accounts.insert(r.account)
                || r.denied_reads == 0
                || r.denied_writes == 0
                || r.successful_cross_scope != 0
                || r.login_while_down == 0
                || r.writes_while_down == 0
                || r.events_while_down == 0
            {
                return Err(Failure::Isolation);
            }
        }
        let valid_isolation = if self.drills.is_empty() {
            &accounts == others
        } else {
            mode::representative(&accounts, s, others)
        };
        if !valid_isolation
            || Some(&self.config_digest) != s.config_digest.as_ref()
            || !mode::fresh(self.isolation_ms)
        {
            return Err(Failure::Isolation);
        }
        let mut ids = BTreeSet::new();
        let mut hashes = BTreeSet::new();
        for drill in &self.drills {
            if !ids.insert(drill.id) || !hashes.insert(&drill.report_hash) {
                return Err(Failure::Drill);
            }
            drill.check(s, supervisor_sha256, others)?;
        }
        Ok(())
    }
}
