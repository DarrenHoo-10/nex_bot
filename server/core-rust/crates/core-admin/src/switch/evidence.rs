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
    pub fn verify(&self, s: &State, others: &BTreeSet<Uuid>) -> Result<()> {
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
                .verify(s, others)?;
        }
        if matches!(
            s.next,
            Preflight
                | FencePrimary
                | Verify
                | Ready
                | Activate
                | RoutePublic
                | EnableWork
                | Observe
                | StartSafe
                | CheckNode
                | ResumeNode
                | Cancel
        ) && (others.len() != 12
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
            SnapshotPrimary | ImportPrimary => &[PrimaryClosed, PublicStillLive],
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
            CheckNode | ResumeNode => &[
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
        if matches!(
            s.next,
            StartSafe | RouteNode | CheckNode | ResumeNode | Preserve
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
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Audit {
    pub backup_hash: String,
    pub pg_hash: String,
    pub restored_files: u64,
    pub restore_errors: u64,
    pub resources: Vec<ResourceSample>,
    pub active_workers: u32,
    pub unconfirmed_starts: u32,
    pub isolation: Vec<IsolationSample>,
    pub offline_drill: Uuid,
    pub offline_result: u8,
    pub drill_replays: u64,
    pub drill_release: String,
}
impl Audit {
    fn verify(&self, s: &State, others: &BTreeSet<Uuid>) -> Result<()> {
        if Some(&self.backup_hash) != s.backup_hash.as_ref()
            || Some(&self.pg_hash) != s.before_pg.as_ref()
            || self.restored_files < 19
            || self.restore_errors != 0
        {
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
        if &accounts != others {
            return Err(Failure::Isolation);
        }
        if self.offline_drill.is_nil()
            || self.offline_drill == s.cut_id
            || !matches!(self.offline_result, 0 | 10)
            || self.drill_replays != 0
            || self.drill_release != s.release
        {
            return Err(Failure::Drill);
        }
        Ok(())
    }
}
