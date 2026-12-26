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
    DrainNewStopped,
    WorkersSettled,
    ReceiptsSaved,
    UploadsStopped,
    PiStopped,
    PrimaryClosed,
    PublicStillLive,
    InboxDurable,
    ChannelsClosed,
    PublicClosed,
    NoReconnect,
    NoEgress,
    DirectoryChecked,
    AuthChecked,
    PrivilegesChecked,
    PgStamped,
    NewPublicOnly,
    NodeSecondaryOnly,
    ProxyGateway,
    CancellationLoaded,
    DedupeLoaded,
    DevicesSynced,
    WorkEnabled,
    LegacyPrimaryUnchanged,
    NoLegacyFallback,
    NoRedline,
    PermitRevoked,
    AutostartDisabled,
    GatewayStopped,
    WorkspaceStopped,
    SocketsClosed,
    LeaseExpired,
    SafeMode,
    NewBoot,
    PrivacyAdvanced,
    NewKeysOnly,
    NoCatchup,
    QuarantineApplied,
    NodeProbed,
    ProxyNode,
    OriginalOnly,
    AdmissionChecked,
    LegacyExclusive,
    LegacyResponsive,
    PrimaryUnavailable,
    BackupAfterReturn,
    PgOffline,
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
pub struct Evidence {
    pub cut_id: Uuid,
    pub epoch: u64,
    pub release: String,
    pub step: Step,
    pub observed_ms: i64,
    pub facts: BTreeSet<Fact>,
    pub other_accounts: BTreeSet<Uuid>,
    pub paused: BTreeSet<Domain>,
    pub policy: Option<String>,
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
        if self.cut_id != s.cut_id
            || self.epoch != s.epoch()
            || self.release != s.release
            || self.step != s.next
            || !(0..=60_000).contains(&now().saturating_sub(self.observed_ms))
        {
            return Err(Failure::Stale);
        }
        let has = |need: &[Fact]| need.iter().all(|f| self.facts.contains(f));
        use Step::*;
        if matches!(s.next, Preflight | Verify | Ready | Activate) {
            for (group, failure) in GATES {
                if !has(group) {
                    return Err(*failure);
                }
            }
            self.audit
                .as_ref()
                .ok_or(Failure::Drill)?
                .verify(s, supervisor_sha256, others)?;
        }
        if matches!(
            s.next,
            Preflight
                | FencePrimary
                | Verify
                | Ready
                | Activate
                | RoutePublic
                | RouteLegacy
                | EnableWork
                | Observe
                | StartSafe
                | CheckNode
                | ResumeNode
                | ResumeDomain
                | Cancel
        ) && (others.is_empty()
            || others.contains(&s.wid)
            || others.contains(&s.edge)
            || others.contains(&Uuid::nil())
            || &self.other_accounts != others)
        {
            return Err(Failure::Isolation);
        }
        if matches!(s.next, Ready | Activate) && !has(&[LegacyExclusive]) {
            return Err(Failure::SingleWriter);
        }
        let required: &[Fact] = match s.next {
            Backup => &[
                SqliteRestored,
                PgRestored,
                KeysVerified,
                ConfigObjectsVerified,
            ],
            Preflight => &[NodeOnly, NoTasks, AdmissionChecked],
            Drain => &[
                DrainNewStopped,
                NoTasks,
                WorkersSettled,
                ReceiptsSaved,
                UploadsStopped,
                PiStopped,
            ],
            FencePrimary => &[PrimaryClosed, PublicStillLive, InboxDurable, NoTasks],
            SnapshotPrimary | ImportPrimary | ArchivePrimary => &[PrimaryClosed, PublicStillLive],
            FencePublic => &[
                PrimaryClosed,
                PublicClosed,
                ChannelsClosed,
                NoReconnect,
                InboxDurable,
            ],
            SnapshotPublic | ImportPublic => {
                &[PrimaryClosed, PublicClosed, NoReconnect, DirectoryChecked]
            }
            Verify | Ready | Activate => &[
                PrimaryClosed,
                PublicClosed,
                ChannelsClosed,
                NoReconnect,
                NoTasks,
                NoEgress,
                DirectoryChecked,
                AuthChecked,
                PrivilegesChecked,
            ],
            RoutePublic => &[
                PgStamped,
                NewPublicOnly,
                NodeSecondaryOnly,
                ProxyGateway,
                DedupeLoaded,
            ],
            EnableWork => &[
                NewPublicOnly,
                NodeSecondaryOnly,
                CancellationLoaded,
                DedupeLoaded,
                DevicesSynced,
                WorkEnabled,
            ],
            ArchiveSealed => &[NewPublicOnly, NodeSecondaryOnly],
            Observe => &[
                NewPublicOnly,
                NodeSecondaryOnly,
                LegacyPrimaryUnchanged,
                NoLegacyFallback,
                NoRedline,
            ],
            Hold => &[PermitRevoked, DrainNewStopped, InboxDurable],
            StopRust => &[
                PermitRevoked,
                AutostartDisabled,
                PiStopped,
                GatewayStopped,
                WorkspaceStopped,
                SocketsClosed,
            ],
            Freeze => &[
                PermitRevoked,
                AutostartDisabled,
                PiStopped,
                GatewayStopped,
                WorkspaceStopped,
                SocketsClosed,
                LeaseExpired,
            ],
            RouteLegacy => &[
                GatewayStopped,
                WorkspaceStopped,
                PermitRevoked,
                AutostartDisabled,
                PrimaryUnavailable,
                LegacyResponsive,
                LegacyExclusive,
                QuarantineApplied,
                AuthChecked,
                DirectoryChecked,
            ],
            Restore | PrepareReturn => &[
                GatewayStopped,
                WorkspaceStopped,
                PermitRevoked,
                AutostartDisabled,
            ],
            StartSafe => &[
                SafeMode,
                NewBoot,
                PrivacyAdvanced,
                NewKeysOnly,
                NoCatchup,
                QuarantineApplied,
                AuthChecked,
            ],
            RouteNode => &[SafeMode, QuarantineApplied, ProxyNode, OriginalOnly],
            CheckNode | ResumeNode | ResumeDomain => &[
                OriginalOnly,
                ProxyNode,
                NodeProbed,
                AuthChecked,
                QuarantineApplied,
                NoCatchup,
                NewKeysOnly,
            ],
            Preserve => &[OriginalOnly, ProxyNode],
            Cancel => &[OriginalOnly, NodeProbed, ProxyNode, PermitRevoked],
            Complete => return Err(Failure::Stale),
        };
        if !has(required) {
            return Err(Failure::SingleWriter);
        }
        if s.next == RouteLegacy && self.paused != s.paused {
            return Err(Failure::Ledger);
        }
        if matches!(
            s.next,
            StartSafe | RouteNode | CheckNode | ResumeNode | ResumeDomain | Preserve
        ) && (self.paused != s.paused || self.policy != s.policy || s.policy.is_none())
        {
            return Err(Failure::Ledger);
        }
        Ok(())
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
    pub paused: BTreeSet<Domain>,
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
            || self.wid != s.wid
            || self.edge != s.edge
            || self.release != s.release
            || self.supervisor_sha256 != supervisor_sha256
            || !valid_hash(&self.supervisor_sha256)
            || !valid_hash(&self.config_digest)
            || self.pg_system_id == 0
            || !(0..=86_400_000).contains(&now().saturating_sub(self.completed_ms))
            || !valid_hash(&self.report_hash)
            || self.replays != 0
            || self.result != if self.paused.is_empty() { 0 } else { 10 }
            || [
                Domain::Identity,
                Domain::Conversations,
                Domain::Teams,
                Domain::Runtime,
                Domain::Devices,
            ]
            .iter()
            .any(|d| self.paused.contains(d))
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
    pub paused: BTreeSet<Domain>,
    pub started_ms: i64,
    pub completed_ms: i64,
    pub journal_tip: String,
    pub journal: Vec<journal::ChainRow>,
}

const REQUIRED_ROLLBACK_STEPS: &[Step] = &[
    Step::Hold,
    Step::StopRust,
    Step::Freeze,
    Step::RouteLegacy,
    Step::Restore,
    Step::PrepareReturn,
    Step::StartSafe,
    Step::RouteNode,
    Step::CheckNode,
    Step::ResumeNode,
    Step::Preserve,
];

fn verify_rollback_progression(states: &[State]) -> Result<()> {
    let mut needed = REQUIRED_ROLLBACK_STEPS.iter().peekable();
    for st in states {
        if needed.peek().is_some_and(|&&step| st.next == step && st.pending) {
            needed.next();
        }
    }
    if needed.peek().is_some() {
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
        let pg_system_id = state.pg_system_id.filter(|&id| id != 0).ok_or(Failure::Drill)?;
        if state.wid != wid
            || state.edge != edge
            || state.release != release
            || !valid_hash(supervisor_sha256)
            || state.config_digest.as_deref() != Some(expected_config_digest)
            || !valid_hash(expected_config_digest)
            || accounts.is_empty()
            || !state.switched
            || state.rollback_id.is_none()
            || state.pending
            || state.next != Step::Complete
            || !matches!(state.phase, Phase::NodeActive | Phase::NodeSafe)
            || [
                Domain::Identity,
                Domain::Conversations,
                Domain::Teams,
                Domain::Runtime,
                Domain::Devices,
            ]
            .iter()
            .any(|d| state.paused.contains(d))
        {
            return Err(Failure::Drill);
        }
        let completed_ms = now();
        if state.started > completed_ms || completed_ms.saturating_sub(state.started) > 86_400_000 {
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
            paused: state.paused.clone(),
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
            || self.wid != s.wid
            || self.edge != s.edge
            || &self.accounts != others
            || self.release != s.release
            || self.supervisor_sha256 != supervisor_sha256
            || self.supervisor_sha256 != drill.supervisor_sha256
            || !valid_hash(&self.config_digest)
            || self.config_digest != drill.config_digest
            || self.pg_system_id == 0
            || self.pg_system_id != drill.pg_system_id
            || self.offline != drill.offline
            || self.result != drill.result
            || self.paused != drill.paused
            || self.started_ms > self.completed_ms
            || self.completed_ms != drill.completed_ms
            || !(0..=86_400_000).contains(&now().saturating_sub(self.completed_ms))
            || self.completed_ms.saturating_sub(self.started_ms) > 86_400_000
        {
            return Err(Failure::Drill);
        }
        let (final_state, states) =
            journal::verify_chain(&self.journal, &self.journal_tip).map_err(|_| Failure::Drill)?;
        verify_rollback_progression(&states)?;
        if final_state.cut_id != self.id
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
            || final_state.paused != self.paused
            || final_state.started != self.started_ms
            || !matches!(final_state.phase, Phase::NodeActive | Phase::NodeSafe)
        {
            return Err(Failure::Drill);
        }
        Ok(())
    }
}
impl Audit {
    pub fn inventory(&self) -> Result<String> {
        let assets: BTreeSet<_> = self.resources.iter().map(|r| (r.class, &r.key)).collect();
        Ok(digest(
            &serde_json::to_vec(&assets).map_err(|_| Failure::Isolation)?,
        ))
    }
    fn verify(
        &self,
        s: &State,
        supervisor_sha256: &str,
        others: &BTreeSet<Uuid>,
    ) -> Result<()> {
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
                || !(0..=86_400_000).contains(&now().saturating_sub(sample.observed_ms))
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
        if &accounts != others
            || Some(&self.config_digest) != s.config_digest.as_ref()
            || !(0..=3_600_000).contains(&now().saturating_sub(self.isolation_ms))
            || (s.next != Step::Preflight && s.resource_digest.as_ref() != Some(&self.inventory()?))
        {
            return Err(Failure::Isolation);
        }
        let [a, b] = self.drills.as_slice() else {
            return Err(Failure::Drill);
        };
        if a.id == b.id || a.offline == b.offline || a.report_hash == b.report_hash {
            return Err(Failure::Drill);
        }
        a.check(s, supervisor_sha256, others)?;
        b.check(s, supervisor_sha256, others)?;
        Ok(())
    }
}
