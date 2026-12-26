use super::*;
use Step::*;
use postgres::Change;

/// Operations in the import service or host supervisor are keyed by
/// (cut_id,epoch,step). Only a positive "not started" probe permits apply.
pub trait Platform {
    fn database_id(&self) -> Result<i64>;
    fn reconcile_jobs(&mut self, s: &State) -> Result<()>;
    fn probe(&mut self, s: &State) -> Result<Option<Evidence>>;
    fn perform(&mut self, s: &State) -> Result<()>;
    fn supplement(&mut self, s: &State) -> Result<Supplement>;
    fn capacity(&self) -> Result<(u64, u64)>;
    fn pg_backup(&mut self, dir: &Path, kind: &str, restore: bool) -> Result<String>;
    fn prepare_pg(&mut self, s: &State) -> Result<()>;
    fn switch_pg(&mut self, s: &State, change: Change) -> Result<()>;
}

pub struct Engine<'a, T> {
    pub platform: &'a mut T,
    pub root: &'a Path,
    pub protection: &'a ProtectionDirs,
    pub inventory: &'a backup::Inventory,
    pub supervisor_sha256: &'a str,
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
        if !ok(s.stopped_ms, 600_000)
            || (s.public_live_ms.is_none() && !ok(s.stopped_ms, self.public_timeout_ms))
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
        let others: BTreeSet<Uuid> = self.inventory.accounts.keys().copied().collect();
        proof.verify(s, self.supervisor_sha256, &others)?;
        if s.next == Preflight {
            let audit = proof.audit.as_ref().ok_or(Failure::Drill)?;
            for drill in &audit.drills {
                let path = self.root.join("drills").join(format!("{}.json", drill.id));
                if files::hash(&path)? != drill.report_hash {
                    return Err(Failure::Drill);
                }
                let report: DrillReport = files::json(&path).map_err(|_| Failure::Drill)?;
                report.verify(drill, s, self.supervisor_sha256, &others)?;
            }
        }
        Ok(proof)
    }
}
impl<T: Platform> Driver for Engine<'_, T> {
    fn execute(&mut self, s: &mut State, _recover: bool) -> Result<()> {
        self.window(s)?;
        let dir = files::generation(self.root, s)?;
        if matches!(s.next, StartPublic | StartPrimary)
            && (!s.switched
                || s.public_import.is_none()
                || s.next == StartPrimary && s.primary_import.is_none())
        {
            return Err(Failure::SingleWriter);
        }
        self.platform.reconcile_jobs(s)?;
        match s.next {
            Backup => {
                s.pg_system_id = Some(self.platform.database_id()?);
                s.expected_files = self.inventory.count(s)?;
                self.budget(&dir)?;
                s.backup_hash = Some(self.inventory.snapshot(&dir, s, "backup")?);
                backup::restore(&dir, s, true)?;
                s.before_pg = Some(self.platform.pg_backup(&dir, "before", true)?);
            }
            Snapshot => {
                if Some(self.platform.database_id()?) != s.pg_system_id {
                    return Err(Failure::Stale);
                }
                self.budget(&dir)?;
                self.confirm(s)?;
                s.primary = Some(self.inventory.snapshot(&dir, s, "primary")?);
                protections::prepare(self.protection, s)?;
                self.platform.prepare_pg(s)?;
            }
            ImportPublic | ImportPrimary => {
                let public = s.next == ImportPublic;
                let proof = self.confirm(s)?.report.ok_or(Failure::Import)?;
                proof.check(s, public)?;
                if proof.source_hash != backup::source_hash(&dir, s, public)? {
                    return Err(Failure::Import);
                }
                if public {
                    s.public_import = Some(proof);
                } else {
                    s.primary_import = Some(proof);
                }
            }
            ActivatePublic | ActivatePrimary => {
                let public = s.next == ActivatePublic;
                if Some(self.platform.database_id()?) != s.pg_system_id {
                    return Err(Failure::Stale);
                }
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
                if s.before_pg.is_none() {
                    return Err(Failure::Backup);
                }
                backup::metadata(&dir, s, "backup", s.backup_hash.as_deref())?;
                self.confirm(s)?;
                self.window(s)?;
                self.platform.switch_pg(
                    s,
                    if public {
                        Change::Public
                    } else {
                        Change::Primary
                    },
                )?;
            }
            // Archiving after a verified takeover may be retried without
            // transferring traffic back across a completed cut.
            Archive => {
                self.budget(&dir)?;
                s.pg_backup = Some(self.platform.pg_backup(&dir, "sealed", false)?);
            }
            Freeze => {
                // A DB outage is not an exit proof. Require a fresh process-tree
                // observation and a full lease interval *after* the last writer.
                s.pg_offline = match self.platform.switch_pg(s, Change::Freeze) {
                    Ok(()) => false,
                    Err(Failure::Postgres) => true,
                    Err(e) => return Err(e),
                };
                self.confirm(s)?;
            }
            Restore => {
                self.confirm(s)?;
                backup::restore(&dir, s, false)?;
            }
            Sanitize => {
                if !s.emergency {
                    let supplement = self.platform.supplement(s)?;
                    supplement.check(s)?;
                    s.supplement = Some(supplement);
                }
                if s.pg_offline && !s.emergency {
                    match protections::read(self.protection, s) {
                        Err(Failure::Ledger) => return Err(Failure::ProtectionUnavailable),
                        result => {
                            result?;
                        }
                    }
                }
                s.report_hash = self.confirm(s)?.report_hash;
            }
            Preserve => {
                // A lost PG connection after Node takeover must not reopen Rust.
                s.preserved = !s.switched
                    || (!s.pg_offline
                        && self.budget(&dir).is_ok()
                        && self.platform.pg_backup(&dir, "returned", false).is_ok());
            }
            Complete => return Err(Failure::Stale),
            _ => {
                self.confirm(s)?;
            }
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
                && !matches!(s.next, Backup | Preflight | Archive)
                && !matches!(e, Failure::Journal)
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
