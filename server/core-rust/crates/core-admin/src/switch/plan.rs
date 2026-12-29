use super::*;
use journal::Journal;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Phase {
    NodeActive,
    Prepared,
    Stopped,
    PublicActive,
    RustActive,
    Hold,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Backup,
    Preflight,
    StopNode,
    Snapshot,
    ImportPublic,
    AnalyzePublic,
    ActivatePublic,
    StartPublic,
    ImportPrimary,
    AnalyzePrimary,
    ActivatePrimary,
    StartPrimary,
    Observe,
    Archive,
    StopAll,
    PrepareCandidate,
    StartNode,
    Preserve,
    Complete,
}
use Step::*;
impl Step {
    pub(super) fn successor(self) -> Self {
        match self {
            Backup => Preflight,
            Preflight => StopNode,
            StopNode => Snapshot,
            Snapshot => ImportPublic,
            ImportPublic => AnalyzePublic,
            AnalyzePublic => ActivatePublic,
            ActivatePublic => StartPublic,
            StartPublic => ImportPrimary,
            ImportPrimary => AnalyzePrimary,
            AnalyzePrimary => ActivatePrimary,
            ActivatePrimary => StartPrimary,
            StartPrimary => Observe,
            Observe => Archive,
            Archive => Complete,
            StopAll => PrepareCandidate,
            PrepareCandidate => StartNode,
            StartNode => Preserve,
            Preserve | Complete => Complete,
        }
    }
}

/// Original G startup identity, retained for cleanup when rollback rotates
/// State::boot and epoch(). This record alone never confers write authority.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProbeWindow {
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub boot: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_boot: Option<Uuid>,
    pub opened_ms: i64,
    pub probe_deadline_ms: i64,
}

impl ProbeWindow {
    pub(super) const MAX_MS: i64 = 900_000;

    fn open(s: &State, host: Uuid) -> Self {
        let opened_ms = now();
        Self {
            cut_id: s.cut_id,
            cut_epoch: s.cut_epoch,
            boot: s.boot,
            host_boot: Some(host),
            opened_ms,
            probe_deadline_ms: opened_ms.saturating_add(Self::MAX_MS),
        }
    }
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
    pub database_oid: Option<i64>,
    #[serde(default)]
    pub database_attempted: bool,
    /// Prepared list until the stop proof, then the authoritative list.
    #[serde(default)]
    pub accounts: Accounts,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub skipped_accounts: BTreeSet<Uuid>,
    pub accounts_sha256: Option<String>,
    pub prepared_accounts: Option<Accounts>,
    pub additions_hash: Option<String>,
    pub returned_accounts: Option<Accounts>,
    #[serde(default)]
    pub expected_files: u64,
    pub phase: Phase,
    pub next: Step,
    pub pending: bool,
    pub rollback_id: Option<Uuid>,
    pub switched: bool,
    pub started: i64,
    pub stopped_ms: Option<i64>,
    /// Fixed after verification of the Node stop, never the outage start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory_frozen_ms: Option<i64>,
    pub public_live_ms: Option<i64>,
    pub work_live_ms: Option<i64>,
    pub backup_ms: Option<i64>,
    pub before_pg: Option<String>,
    pub backup_hash: Option<String>,
    pub report_hash: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub log_issues: return_check::Issues,
    pub preserved: bool,
    pub pg_backup: Option<String>,
    pub primary_import: Option<ImportProof>,
    pub public_import: Option<ImportProof>,
    #[serde(default)]
    pub public_analysis: Option<Analysis>,
    #[serde(default)]
    pub primary_analysis: Option<Analysis>,
    pub pg_offline: bool,
    pub pg_touched: bool,
    pub frozen_ms: Option<i64>,
    pub attempt: Option<Uuid>,
    pub candidate: Option<return_check::Candidate>,

    pub primary: Option<String>,
    pub returned_ms: Option<i64>,
    pub rollback_ms: Option<i64>,
    pub emergency: bool,
    pub supplement: Option<Supplement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_window: Option<ProbeWindow>,
    pub boot: Uuid,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Supplement {
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub captured_ms: i64,
    pub sha256: String,
    // Older receipts cannot prove the state of both authorities.
    #[serde(default)]
    pub frozen: bool,
}
impl Supplement {
    /// Shared by periodic publication and rollback. A fresh generation is
    /// necessary for either use, but cannot by itself authorize an online return.
    pub(crate) fn check_generation(&self, s: &State, at_ms: i64) -> Result<()> {
        if self.cut_id != s.cut_id
            || self.cut_epoch != s.cut_epoch
            || !valid_hash(&self.sha256)
            || !(-limits::SKEW_MS..=900_000).contains(&at_ms.saturating_sub(self.captured_ms))
            || self.captured_ms < s.started.saturating_sub(limits::SKEW_MS)
        {
            return Err(Failure::ProtectionUnavailable);
        }
        Ok(())
    }
    pub fn check(&self, s: &State) -> Result<()> {
        self.check_generation(s, now())?;
        // The exporter's read-only transaction checks both authority rows.
        // A wall-clock timestamp alone cannot establish this ordering.
        if !s.pg_offline && (s.frozen_ms.is_none() || !self.frozen) {
            return Err(Failure::ProtectionUnavailable);
        }
        Ok(())
    }
}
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
            database_oid: None,
            database_attempted: false,
            accounts: Accounts::new(),
            skipped_accounts: BTreeSet::new(),
            accounts_sha256: None,
            prepared_accounts: None,
            additions_hash: None,
            returned_accounts: None,
            expected_files: 0,
            phase: Phase::NodeActive,
            next: Backup,
            pending: false,
            rollback_id: None,
            switched: false,
            started: now(),
            stopped_ms: None,
            directory_frozen_ms: None,
            public_live_ms: None,
            work_live_ms: None,
            backup_ms: None,
            before_pg: None,
            backup_hash: None,
            report_hash: None,
            log_issues: Default::default(),
            preserved: false,
            pg_backup: None,
            primary_import: None,
            public_import: None,
            public_analysis: None,
            primary_analysis: None,
            pg_offline: false,
            pg_touched: false,
            frozen_ms: None,
            attempt: None,
            candidate: None,
            primary: None,
            returned_ms: None,
            rollback_ms: None,
            emergency: false,
            supplement: None,
            probe_window: None,
            boot: Uuid::new_v4(),
        })
    }
    pub(crate) fn directory_at(&self) -> Result<i64> {
        let start = self.stopped_ms.filter(|ms| *ms > 0).ok_or(Failure::Stale)?;
        self.directory_frozen_ms
            .filter(|at| *at >= start && *at <= now().saturating_add(limits::SKEW_MS))
            .ok_or(Failure::Stale)
    }

    pub(crate) fn periodic_export_allowed(&self) -> bool {
        self.switched && self.rollback_id.is_none() && !self.pg_offline && self.frozen_ms.is_none()
    }
    pub fn allocation_uncertain(&self) -> bool {
        self.database_attempted && self.database_oid.is_none()
    }
    // A rejected admission never issued a stop intent. It has no server
    // handback to acknowledge, only a database to preserve.
    pub(crate) fn abandoned_before_stop(&self) -> bool {
        self.rollback_id.is_some()
            && self.phase == Phase::NodeActive
            && !self.switched
            && !self.pg_touched
            && self.database_oid.is_some()
            && self.stopped_ms.is_none()
            && self.returned_ms.is_none()
            && self.returned_accounts.is_none()
            && self.directory_frozen_ms.is_none()
            && self.prepared_accounts.is_none()
            && self.attempt.is_none()
            && matches!(self.next, Preserve | Complete)
    }
    pub fn needs_preservation(&self) -> bool {
        self.allocation_uncertain() && !self.preserved
            || (self.switched || self.database_oid.is_some())
                && self.rollback_id.is_some()
                && !self.preserved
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
        // A lost activation acknowledgement is a possible external write.
        self.switched |= self.next == ActivatePublic && self.pending;
        self.pg_touched |=
            self.switched || self.primary.is_some() || self.next == Snapshot && self.pending;
        self.rollback_ms = Some(now());
        self.next = StopAll;
        self.phase = Phase::Hold;
        self.pending = false;
    }
    #[cfg(test)]
    pub(super) fn intent(&mut self) {
        self.try_intent(window::host_boot).unwrap()
    }
    pub(super) fn try_intent(&mut self, read_host: impl FnOnce() -> Result<Uuid>) -> Result<()> {
        if self.next == StartPublic
            && !self.pending
            && self.rollback_id.is_none()
            && self.probe_window.is_none()
        {
            let host = read_host()?;
            if host.is_nil() {
                return Err(Failure::Process);
            }
            self.probe_window = Some(ProbeWindow::open(self, host));
        }
        self.pending = true;
        if self.next == Snapshot {
            self.pg_touched = true;
        }
        if self.next == PrepareCandidate {
            self.attempt = Some(Uuid::new_v4());
        }
        if self.next == StopNode {
            self.stopped_ms = Some(now());
        }
        Ok(())
    }
    fn finish(&mut self) {
        match self.next {
            Backup => self.backup_ms = Some(now()),
            Preflight => self.phase = Phase::Prepared,
            StopNode => self.phase = Phase::Stopped,
            ActivatePublic => self.switched = true,
            StartPublic => {
                self.public_live_ms = Some(now());
                self.phase = Phase::PublicActive;
            }
            StartPrimary => {
                self.work_live_ms = Some(now());
                self.phase = Phase::RustActive;
            }
            StartNode => {
                self.phase = Phase::NodeActive;
                self.returned_ms = Some(now());
            }
            _ => (),
        }
        self.pending = false;
        self.next = match self.next {
            StopAll if !self.switched => StartNode,
            _ => self.next.successor(),
        };
    }
    pub fn candidate_dir(&self, dir: &Path) -> Result<std::path::PathBuf> {
        Ok(dir.join(self.attempt.ok_or(Failure::Stale)?.to_string()))
    }
    pub fn exit(&self) -> u8 {
        if self.pending || self.next != Complete {
            20
        } else {
            0
        }
    }
    pub fn traffic(&self) -> &'static str {
        if self.pending
            && matches!(
                self.next,
                StopNode | StartPublic | StartPrimary | StopAll | StartNode
            )
        {
            return "probe-required";
        }
        match self.phase {
            Phase::Hold => "hold",
            Phase::NodeActive | Phase::Prepared => "node",
            Phase::Stopped => "stopped",
            Phase::PublicActive => "gateway-primary-503",
            Phase::RustActive => "gateway",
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
        intent.try_intent(window::host_boot)?;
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared_hash: Option<String>,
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
        let wid = if public { s.edge } else { s.wid };
        if self.cut_id == s.cut_id
            && self.cut_epoch == s.cut_epoch
            && self.wid == wid
            && !self.batch.is_nil()
            && valid_hash(&self.snapshot)
            && valid_hash(&self.source_hash)
            && match (public, self.prepared_hash.as_deref()) {
                (true, None) => true,
                (false, Some(hash)) => valid_hash(hash),
                _ => false,
            }
            && s.primary.as_ref() == Some(&self.snapshot)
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

/// Durable evidence for a single sealed import. The clock and relation
/// identities are PostgreSQL's, so comparing them needs no host clock sync.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Analysis {
    pub batch: Uuid,
    pub wid: Uuid,
    pub started_us: i64,
    pub relation_digest: String,
    pub tables: u64,
    pub elapsed_ms: u64,
}
impl Analysis {
    pub fn check(&self, proof: &ImportProof) -> Result<()> {
        if self.batch != proof.batch
            || self.wid != proof.wid
            || self.started_us <= 0
            || self.tables == 0
            || !valid_hash(&self.relation_digest)
        {
            return Err(Failure::Statistics);
        }
        Ok(())
    }
}
impl State {
    pub fn import_for(&self, public: bool) -> Result<&ImportProof> {
        let proof = if public {
            &self.public_import
        } else {
            &self.primary_import
        }
        .as_ref()
        .ok_or(Failure::Import)?;
        proof.check(self, public)?;
        Ok(proof)
    }
    pub fn analysis_for(&self, public: bool) -> Result<&Analysis> {
        let analysis = if public {
            &self.public_analysis
        } else {
            &self.primary_analysis
        }
        .as_ref()
        .ok_or(Failure::Statistics)?;
        analysis.check(self.import_for(public)?)?;
        Ok(analysis)
    }
}
