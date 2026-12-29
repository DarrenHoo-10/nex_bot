use super::*;
use Step::*;
use postgres::Change;

// Exercise the real driver at both sides of each external boundary.
macro_rules! action {
    ($call:expr) => {{
        #[cfg(test)]
        drill::point();
        let outcome = $call;
        #[cfg(test)]
        drill::point();
        outcome
    }};
}

fn freeze_time(start: Option<i64>, observed: i64, at: i64) -> Result<i64> {
    let start = start.filter(|t| *t > 0).ok_or(Failure::Stale)?;
    let frozen = at.max(observed).max(start);
    if frozen > at.saturating_add(limits::SKEW_MS) {
        return Err(Failure::Window);
    }
    Ok(frozen)
}

#[test]
fn confirmed_stop_uses_the_budget_floor_only_within_clock_tolerance() {
    let at = 20000;
    assert_eq!(freeze_time(Some(at + 4999), at - 1, at), Ok(at + 4999));
    assert_eq!(freeze_time(Some(at - 100), at + 5000, at), Ok(at + 5000));
    assert_eq!(freeze_time(Some(at + 5001), at, at), Err(Failure::Window));
    assert_eq!(freeze_time(Some(at - 30), at - 10, at), Ok(at));
    assert!(freeze_time(None, at, at).is_err());
}

/// Operations in the import service or host supervisor are keyed by
/// (cut_id,epoch,step). Only a positive "not started" probe permits apply.
pub trait Platform {
    fn database_id(&self) -> Result<i64>;
    fn reconcile_jobs(&mut self, s: &State) -> Result<()>;
    fn probe(&mut self, s: &State) -> Result<Option<Evidence>>;
    fn perform(&mut self, s: &State) -> Result<()>;
    fn supplement(&mut self, s: &State) -> Result<Supplement>;
    fn export_directory(&self) -> Result<std::path::PathBuf>;
    fn online_seals(&self, s: &State) -> Result<postgres::ScopedSeals>;
    fn capacity(&self) -> Result<(u64, u64)>;
    fn pg_backup(&mut self, dir: &Path, kind: &str, restore: bool) -> Result<String>;
    fn check_empty(&self, s: &State) -> Result<()>;
    fn retire_target(&self, s: &State) -> Result<()>;
    fn stopped_inventory(
        &self,
        s: &mut State,
        dir: &Path,
        source: &backup::Inventory,
    ) -> Result<backup::Inventory>;
    fn returning(&self, s: &State, candidate: &Path) -> Result<Accounts>;
    fn prepare_pg(&mut self, s: &State) -> Result<()>;
    fn analyze(&mut self, s: &State, public: bool, remaining_ms: u64) -> Result<Analysis>;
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
        let (total, free) = action!(self.platform.capacity())?;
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
            start.is_none_or(|t| (-limits::SKEW_MS..limit).contains(&now().saturating_sub(t)))
        };
        if !ok(s.stopped_ms, limits::PRIMARY_MS)
            || (s.public_live_ms.is_none() && !ok(s.stopped_ms, self.public_timeout_ms))
        {
            return Err(Failure::Window);
        }
        Ok(())
    }
    fn confirm(&mut self, s: &State) -> Result<Evidence> {
        let proof = match action!(self.platform.probe(s))? {
            Some(p) => p,
            None => {
                action!(self.platform.perform(s))?;
                action!(self.platform.probe(s))?.ok_or(Failure::Uncertain)?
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
        let others: BTreeSet<Uuid> = s.expected_accounts().keys().copied().collect();
        let bootstrap = mode::verify(self.root, s, &proof, self.supervisor_sha256, &others)?;
        if s.next == Preflight {
            let audit = proof.audit.as_ref().ok_or(Failure::Drill)?;
            let mut covered = audit.isolation.len();
            for drill in &audit.drills {
                let path = self.root.join("drills").join(format!("{}.json", drill.id));
                if files::hash(&path)? != drill.report_hash {
                    return Err(Failure::Drill);
                }
                let report: DrillReport = files::json(&path).map_err(|_| Failure::Drill)?;
                report.verify(drill, s, self.supervisor_sha256, &others)?;
                covered = covered.min(report.accounts.len());
            }
            action!(mode::save_coverage(&evidence, s, covered))?;
            if let Some(record) = bootstrap {
                action!(files::save(&evidence.join("bootstrap.json"), &record))?;
            }
        }
        if !limits::fresh(proof.observed_ms) {
            return Err(Failure::Stale);
        }
        action!(files::save(&path, &proof))?;
        Ok(proof)
    }
}
impl<T: Platform> Driver for Engine<'_, T> {
    fn execute(&mut self, s: &mut State, recover: bool) -> Result<()> {
        // Check the budget before granting write authority. Once the grant has
        // been attempted, recovery reconciles the same transaction, even if the
        // response was lost and the original outage window has elapsed.
        let reconciling_grant = recover && s.next == ActivatePrimary;
        if !reconciling_grant && s.next != StartPrimary {
            self.window(s)?;
        }
        let dir = files::generation(self.root, s)?;
        if matches!(s.next, StartPublic | StartPrimary)
            && (!s.switched
                || s.public_import.is_none()
                || s.next == StartPrimary && s.primary_import.is_none())
        {
            return Err(Failure::SingleWriter);
        }
        action!(self.platform.reconcile_jobs(s))?;
        match s.next {
            Backup => {
                let cluster = action!(self.platform.database_id())?;
                if s.pg_system_id.is_some_and(|p| p != cluster) {
                    return Err(Failure::Stale);
                }
                s.pg_system_id = Some(cluster);
                s.expected_files = self.inventory.count(s)?;
                self.budget(&dir)?;
                s.backup_hash = Some(action!(self.inventory.snapshot(&dir, s, "backup"))?);
                action!(backup::restore(&dir, s, true))?;
                s.before_pg = Some(action!(self.platform.pg_backup(&dir, "before", true))?);
            }
            Preflight => {
                action!(self.platform.check_empty(s))?;
                self.confirm(s)?;
            }
            StopNode => {
                // confirm() verifies and persists the stop evidence. The
                // completed step journals this instant before any extraction.
                let proof = self.confirm(s)?;
                s.directory_frozen_ms = Some(freeze_time(s.stopped_ms, proof.observed_ms, now())?);
                s.directory_at()?;
            }
            Snapshot => {
                s.directory_at()?;
                if Some(action!(self.platform.database_id())?) != s.pg_system_id {
                    return Err(Failure::Stale);
                }
                self.budget(&dir)?;
                self.confirm(s)?;
                let inventory = action!(self.platform.stopped_inventory(s, &dir, self.inventory))?;
                mode::stopped_coverage(&dir, s)?;
                s.primary = Some(action!(inventory.snapshot(&dir, s, "primary"))?);
                if !s.added().is_empty() {
                    s.additions_hash = Some(action!(inventory.snapshot(&dir, s, "additions"))?);
                }
                action!(protections::prepare(self.protection, s))?;
                action!(self.platform.prepare_pg(s))?;
            }
            ImportPublic | ImportPrimary => {
                let public = s.next == ImportPublic;
                if public {
                    s.directory_at()?;
                    backup::verify_additions(&dir, s)?;
                }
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
            AnalyzePublic | AnalyzePrimary => {
                let public = s.next == AnalyzePublic;
                let proof = s.import_for(public)?;
                let ceiling = if public {
                    self.public_timeout_ms
                } else {
                    limits::PRIMARY_MS
                };
                let elapsed = now().saturating_sub(s.stopped_ms.ok_or(Failure::Window)?);
                if !(-limits::SKEW_MS..ceiling).contains(&elapsed) {
                    return Err(Failure::Window);
                }
                let start = std::time::Instant::now();
                let mut analysis = action!(self.platform.analyze(
                    s,
                    public,
                    (ceiling - elapsed.max(0)) as u64
                ))?;
                analysis.elapsed_ms = start.elapsed().as_millis() as u64;
                analysis.check(proof)?;
                self.window(s)?;
                if public {
                    s.public_analysis = Some(analysis);
                } else {
                    s.primary_analysis = Some(analysis);
                }
            }
            ActivatePublic | ActivatePrimary => {
                let public = s.next == ActivatePublic;
                if Some(action!(self.platform.database_id())?) != s.pg_system_id {
                    return Err(Failure::Stale);
                }
                let proof = s.import_for(public)?;
                s.analysis_for(public)?;
                if proof.source_hash != backup::source_hash(&dir, s, public)? {
                    return Err(Failure::Import);
                }
                if s.before_pg.is_none() {
                    return Err(Failure::Backup);
                }
                backup::metadata(&dir, s, "backup", s.backup_hash.as_deref())?;
                self.confirm(s)?;
                if !reconciling_grant {
                    self.window(s)?;
                }
                action!(self.platform.switch_pg(
                    s,
                    if public {
                        Change::Public
                    } else {
                        Change::Primary
                    },
                ))
                .map_err(|e| if !public { Failure::GrantUncertain } else { e })?;
            }
            StartPublic => {
                self.confirm(s)?;
                if now().saturating_sub(s.stopped_ms.ok_or(Failure::Window)?)
                    > limits::SERVICE_GOAL_MS
                {
                    eprintln!("其他账号恢复已超过 60 秒目标，继续核对主区。");
                }
                self.window(s)?;
            }
            // Archiving after a verified takeover may be retried without
            // transferring traffic back across a completed cut.
            Archive => {
                self.budget(&dir)?;
                s.pg_backup = Some(action!(self.platform.pg_backup(&dir, "sealed", false))?);
            }
            StopAll => {
                // Each invocation starts with fresh physical observations.
                self.confirm(s)?;
                s.pg_offline = false;
                s.frozen_ms = None;
                if s.pg_touched || s.database_oid.is_some() {
                    match action!(self.platform.switch_pg(s, Change::Freeze)) {
                        Ok(()) => s.frozen_ms = Some(now()),
                        Err(Failure::Postgres) => {
                            s.pg_offline = true;
                            self.confirm(s)?;
                        }
                        Err(e) => return Err(e),
                    }
                }
                if !s.switched && s.prepared_accounts.is_none() && s.accounts_sha256.is_some() {
                    let data = self.inventory.main.parent().ok_or(Failure::InvalidConfig)?;
                    s.returned_accounts = Some(action!(self.platform.returning(s, data))?);
                }
            }
            PrepareCandidate => {
                if !s.pg_offline && s.frozen_ms.is_none() {
                    return Err(Failure::SingleWriter);
                }
                let candidate = action!(backup::restore(&dir, s, false))?;
                if !s.emergency {
                    let item = action!(self.platform.supplement(s))?;
                    item.check(s)?;
                    return_check::check_export(
                        &action!(self.platform.export_directory())?,
                        s,
                        &item,
                    )?;
                    s.supplement = Some(item);
                }
                let seals = if !s.pg_offline && !s.emergency {
                    Some(action!(self.platform.online_seals(s))?)
                } else {
                    None
                };
                let inputs = return_check::inputs(s, self.protection, seals.as_ref())?;
                let proof = self.confirm(s)?;
                let broken = protections::assess(self.protection, s)?.broken;
                let (files, hash, issues) =
                    return_check::verified(&candidate, &inputs, seals.as_ref(), &broken)?;
                if proof.report_hash.as_ref() != Some(&hash)
                    || inputs != return_check::inputs(s, self.protection, seals.as_ref())?
                {
                    return Err(Failure::Ledger);
                }
                s.returned_accounts = Some(action!(self.platform.returning(s, &candidate))?);
                s.log_issues = issues;
                s.report_hash = Some(hash);
                s.candidate = Some(files);
            }
            StartNode => {
                if s.switched && !files::armed(&dir.join(format!("armed-{}.json", s.epoch())))? {
                    let path = s.candidate_dir(&dir)?;
                    if s.candidate.as_ref() != Some(&return_check::Candidate::measure(&path)?)
                        || s.report_hash.as_ref() != Some(&return_check::reports_hash(&path)?)
                    {
                        return Err(Failure::Restore);
                    }
                }
                self.confirm(s)?;
            }
            Preserve => {
                // A lost PG connection after Node takeover must not reopen Rust.
                s.preserved = !s.needs_preservation()
                    || (!s.pg_offline
                        && action!(self.platform.retire_target(s)).is_ok()
                        && (!s.switched
                            || self.budget(&dir).is_ok()
                                && action!(self.platform.pg_backup(&dir, "returned", false))
                                    .is_ok()));
            }
            Complete => return Err(Failure::Stale),
            _ => {
                self.confirm(s)?;
            }
        }
        Ok(())
    }
}

pub fn rollback(j: &mut Journal, s: &mut State) -> Result<()> {
    if s.rollback_id.is_some() && matches!(s.next, StopAll | PrepareCandidate) {
        let mut retry = s.clone();
        retry.next = StopAll;
        retry.attempt = None;
        retry.frozen_ms = None;
        retry.pg_offline = false;
        retry.pending = false;
        retry.supplement = None;
        retry.candidate = None;
        retry.returned_accounts = None;
        retry.log_issues.clear();
        retry.report_hash = None;
        j.append(&retry)?;
        *s = retry;
    } else if s.rollback_id.is_none() {
        let mut hold = s.clone();
        hold.begin_return();
        j.append(&hold)?;
        *s = hold;
    }
    Ok(())
}
pub fn drive(j: &mut Journal, s: &mut State, d: &mut impl Driver) -> Result<()> {
    while s.next != Complete {
        let first_primary_check = s.next == ActivatePrimary && !s.pending;
        if let Err(e) = advance(j, s, d) {
            // Failure::Window is emitted only by the pre-grant guard. Once a
            // primary grant may have been attempted, even a new kind of error
            // from the driver must leave the decision to the operator.
            let expired_before_grant = first_primary_check && e == Failure::Window;
            if s.rollback_id.is_none()
                && (expired_before_grant
                    || matches!(
                        s.next,
                        StopNode
                            | Snapshot
                            | ImportPublic
                            | AnalyzePublic
                            | ActivatePublic
                            | StartPublic
                            | ImportPrimary
                            | AnalyzePrimary
                    ))
                && !matches!(
                    e,
                    Failure::Journal | Failure::Locked | Failure::Stale | Failure::GrantUncertain
                )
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
