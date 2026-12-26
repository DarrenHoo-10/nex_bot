use super::*;
use Step::*;
use returning::ReturnProvider;

/// Operations in the import service or host supervisor are keyed by
/// (cut_id,epoch,step). Only a positive "not started" probe permits apply.
pub trait Platform: ReturnProvider {
    fn database_id(&self) -> Result<i64>;
    fn reconcile_jobs(&mut self, s: &State) -> Result<()>;
    fn probe(&mut self, s: &State) -> Result<Option<Evidence>>;
    fn perform(&mut self, s: &State) -> Result<()>;
    fn capacity(&self) -> Result<(u64, u64)>;
    fn pg_backup(&mut self, dir: &Path, kind: &str, restore: bool) -> Result<String>;
    fn prepare_pg(&mut self, s: &State, public: bool) -> Result<()>;
    fn switch_pg(&mut self, s: &State, activate: bool) -> Result<()>;
}

pub struct Engine<'a, T> {
    pub platform: &'a mut T,
    pub root: &'a Path,
    pub protection: &'a ProtectionDirs,
    pub inventory: &'a backup::Inventory,
    pub public_timeout_ms: i64,
}
impl<T: Platform> Engine<'_, T> {
    fn budget(&self, dir: &Path) -> Result<()> {
        let (total, free) = self.platform.capacity()?;
        let budget = &self.inventory.budget;
        let mut remaining = budget.clone();
        for (kind, allowance) in [
            ("backup", &mut remaining.backups),
            ("restored", &mut remaining.restore),
        ] {
            let path = dir.join(kind);
            if !path.exists() {
                continue;
            }
            files::private(&path, true)?;
            for entry in std::fs::read_dir(path).map_err(|_| Failure::Disk)? {
                let path = entry.map_err(|_| Failure::Disk)?.path();
                files::private(&path, false)?;
                *allowance = allowance
                    .saturating_sub(path.metadata().map_err(|_| Failure::Disk)?.len())
                    .max(1);
            }
        }
        remaining.check(total, free).map(|_| ())
    }
    fn window(&self, s: &State) -> Result<()> {
        if s.rollback_id.is_some() || s.work_live_ms.is_some() {
            return Ok(());
        }
        let ok = |start: Option<i64>, limit: i64| {
            start.is_none_or(|t| (0..limit).contains(&now().saturating_sub(t)))
        };
        if !ok(s.drain_ms, 600_000)
            || (s.public_live_ms.is_none() && !ok(s.public_ms, self.public_timeout_ms))
        {
            return Err(Failure::Window);
        }
        Ok(())
    }
    fn confirm(&mut self, s: &State) -> Result<Evidence> {
        let proof = match self.platform.probe(s)? {
            Some(p) => p,
            None => {
                self.platform.perform(s)?;
                self.platform.probe(s)?.ok_or(Failure::Uncertain)?
            }
        };
        self.record(s, proof)
    }
    fn record(&self, s: &State, proof: Evidence) -> Result<Evidence> {
        let evidence = files::generation(self.root, s)?.join("evidence");
        files::directory(&evidence)?;
        let path = evidence.join(format!(
            "{}-{:?}-{}.json",
            s.epoch(),
            s.next,
            Uuid::new_v4()
        ));
        files::save(&path, &proof)?;
        proof.verify(s, &self.inventory.accounts.keys().copied().collect())?;
        if matches!(s.next, Preflight | Verify | Ready | Activate) {
            let audit = proof.audit.as_ref().ok_or(Failure::Drill)?;
            for drill in &audit.drills {
                let path = self.root.join("drills").join(format!("{}.json", drill.id));
                if files::hash(&path)? != drill.report_hash {
                    return Err(Failure::Drill);
                }
                let report: State = files::json(&path)?;
                if report.cut_id != drill.id
                    || report.rollback_id.is_none()
                    || !report.switched
                    || report.pg_offline != drill.offline
                    || report.wid != s.wid
                    || report.edge != s.edge
                    || report.pg_system_id != s.pg_system_id
                    || report.release != s.release
                    || report.config_digest != s.config_digest
                    || report.exit() != drill.result
                    || report.paused != drill.paused
                    || report.started > drill.completed_ms
                    || drill.completed_ms.saturating_sub(report.started) > 86_400_000
                    || !matches!(report.phase, Phase::NodeActive | Phase::NodeSafe)
                {
                    return Err(Failure::Drill);
                }
            }
        }
        Ok(proof)
    }
}
impl<T: Platform> Driver for Engine<'_, T> {
    fn execute(&mut self, s: &mut State, _recover: bool) -> Result<()> {
        self.window(s)?;
        if !matches!(s.next, StartSafe | RouteLegacy) {
            self.platform.reconcile_jobs(s)?;
        }
        let dir = files::generation(self.root, s)?;
        match s.next {
            Backup => {
                s.pg_system_id = Some(self.platform.database_id()?);
                s.expected_files = self.inventory.count(s)?;
                self.budget(&dir)?;
                s.backup_hash = Some(self.inventory.snapshot(&dir, s, "backup")?);
                backup::restore(&dir, s, true)?;
                s.before_pg = Some(self.platform.pg_backup(&dir, "before", true)?);
            }
            SnapshotPrimary | SnapshotPublic => {
                self.budget(&dir)?;
                let public = s.next == SnapshotPublic;
                // A repeated snapshot may reuse only a fully published and
                // verified image. The public snapshot is taken after both fences.
                self.confirm(s)?;
                if public {
                    s.public = Some(self.inventory.snapshot(&dir, s, "public")?);
                } else {
                    s.primary = Some(self.inventory.snapshot(&dir, s, "primary")?);
                }
                self.platform.prepare_pg(s, public)?;
                return self.window(s);
            }
            ArchivePrimary => {
                for (kind, expected) in [("backup", &s.backup_hash), ("primary", &s.primary)] {
                    if expected.as_ref() != Some(&self.inventory.snapshot(&dir, s, kind)?) {
                        return Err(Failure::Backup);
                    }
                }
                if s.before_pg.as_ref() != Some(&self.platform.pg_backup(&dir, "before", false)?) {
                    return Err(Failure::Backup);
                }
                self.budget(&dir)?;
                s.primary_pg = Some(self.platform.pg_backup(&dir, "primary_pg", false)?);
                return self.window(s);
            }
            ArchiveSealed => {
                if s.primary_pg.is_none() || s.public_import.is_none() || s.work_live_ms.is_none()
                {
                    return Err(Failure::Backup);
                }
                self.budget(&dir)?;
                s.pg_backup = Some(self.platform.pg_backup(&dir, "sealed", false)?);
                return Ok(());
            }
            Observe => {
                if s.pg_backup.is_none() {
                    return Err(Failure::Backup);
                }
            }
            Verify => {
                protections::prepare(self.protection, s)?;
                for public in [false, true] {
                    let proof = if public {
                        &s.public_import
                    } else {
                        &s.primary_import
                    }
                    .as_ref()
                    .ok_or(Failure::Import)?;
                    proof.check(s, public)?;
                    if proof.source_hash != backup::source_hash(&dir, s, public)? {
                        return Err(Failure::Import);
                    }
                }
            }
            RouteLegacy => {
                // Prepare a scoped denial ledger before any public request.
                // The primary remains fenced until its candidate is verified.
                let path = dir.join(format!(
                    "legacy-{}.db",
                    s.rollback_id.ok_or(Failure::Stale)?
                ));
                if !path.exists() {
                    files::create(&path)?;
                }
                files::private(&path, false)?;
                let mut db = rusqlite::Connection::open_with_flags(
                    &path,
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
                )
                .map_err(|_| Failure::Ledger)?;
                returning::initialize(&db, s)?;
                let seals = self.platform.seals(s)?;
                protections::replay(self.protection, s, &mut db, seals.as_ref(), false)?;
                db.close().map_err(|_| Failure::Ledger)?;
                self.platform.reconcile_jobs(s)?;
            }
            Restore => {
                self.confirm(s)?;
                backup::restore(&dir, s, false)?;
                return Ok(());
            }
            PrepareReturn => {
                self.confirm(s)?;
                return returning::prepare_return(&dir, self.protection, s, self.platform);
            }
            StartSafe => {
                let candidate = dir.join(s.rollback_id.ok_or(Failure::Stale)?.to_string());
                let path = candidate.join("return.json");
                if s.policy.as_ref() != Some(&files::hash(&path)?) {
                    return Err(Failure::Ledger);
                }
                let p: returning::Policy = files::json(&path)?;
                if p.cut_id != s.cut_id
                    || p.boot != s.boot
                    || Some(p.rollback_id) != s.rollback_id
                    || p.epoch != s.epoch()
                    || p.paused != s.paused
                {
                    return Err(Failure::Stale);
                }
                // A completed safe boot may have changed the candidate. Probe
                // that boot first, then check both files before a new start.
                if let Some(proof) = self.platform.probe(s)? {
                    return self.record(s, proof).map(|_| ());
                }
                if files::hash(&candidate.join("core.db"))? != p.candidate_hash
                    || files::hash(&candidate.join("runtime.db"))? != p.runtime_hash
                {
                    return Err(Failure::Restore);
                }
                self.platform.reconcile_jobs(s)?;
            }
            Preserve if !s.pg_offline => {
                // Node has already taken over. A late PG failure is reported
                // and retried by preserve, never an excuse to switch back.
                s.preserved = self.budget(&dir).is_ok()
                    && self.platform.pg_backup(&dir, "returned", false).is_ok();
            }
            _ => (),
        }
        let proof = self.confirm(s)?;
        match s.next {
            Preflight => {
                s.resource_digest = Some(proof.audit.as_ref().ok_or(Failure::Drill)?.inventory()?)
            }
            ImportPrimary | ImportPublic => {
                let p = proof.report.ok_or(Failure::Import)?;
                p.check(s, s.next == ImportPublic)?;
                if p.source_hash != backup::source_hash(&dir, s, s.next == ImportPublic)? {
                    return Err(Failure::Import);
                }
                if s.next == ImportPublic {
                    s.public_import = Some(p)
                } else {
                    s.primary_import = Some(p)
                }
            }
            Activate => {
                if Some(self.platform.database_id()?) != s.pg_system_id {
                    return Err(Failure::Stale);
                }
                if s.phase != Phase::RustReady
                    || s.primary_pg.is_none()
                    || s.before_pg.is_none()
                {
                    return Err(Failure::Backup);
                }
                for (kind, expected) in [
                    ("backup", &s.backup_hash),
                    ("primary", &s.primary),
                    ("public", &s.public),
                ] {
                    backup::metadata(&dir, s, kind, expected.as_deref())?;
                }
                self.window(s)?;
                self.platform.switch_pg(s, true)?;
            }
            Freeze => {
                s.pg_offline = proof.facts.contains(&Fact::PgOffline);
                if !s.pg_offline {
                    match self.platform.switch_pg(s, false) {
                        Ok(()) => (),
                        Err(Failure::Postgres) => s.pg_offline = true,
                        Err(e) => return Err(e),
                    }
                }
            }
            _ => (),
        }
        self.window(s)
    }
}

pub fn rollback(j: &mut Journal, s: &mut State) -> Result<()> {
    if s.rollback_id.is_none() {
        let mut hold = s.clone();
        hold.begin_return();
        j.append(&hold)?;
        *s = hold;
    }
    Ok(())
}
pub fn drive(j: &mut Journal, s: &mut State, d: &mut impl Driver) -> Result<()> {
    while s.next != Complete {
        if let Err(e) = advance(j, s, d) {
            if s.rollback_id.is_none()
                && !matches!(s.next, Backup | Preflight)
                && !matches!(e, Failure::Journal | Failure::Locked | Failure::Stale)
            {
                // Persist HOLD before any cancellation. Once activation was
                // attempted a rollback always fences both writers and Pi.
                rollback(j, s)?;
                while s.next != Complete {
                    advance(j, s, d)?;
                }
            }
            return Err(e);
        }
    }
    Ok(())
}
