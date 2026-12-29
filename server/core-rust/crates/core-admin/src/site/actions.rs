use super::*;
use crate::mapping::identity::directory::{Frozen, prepare_stopped_directory};
use Fact::*;
use Step::*;
use core_domain::domains::identity::Key;
use std::fs;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Admission {
    facts: BTreeSet<Fact>,
    audit: Audit,
    cut_id: Uuid,
    epoch: u64,
    release: String,
    observed_ms: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Armed {
    rollback: Uuid,
    attempt: Option<Uuid>,
    report: Option<String>,
    installed: Option<return_check::Candidate>,
    #[serde(default)]
    restart: Option<return_check::Restart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    isolation: Option<isolation::Plan>,
    inventory: return_inventory::Inventory,
}
impl Armed {
    fn load(path: &Path, s: &State) -> Result<Self> {
        let r: Self = files::json(path)?;
        if Some(r.rollback) != s.rollback_id
            || r.attempt != s.attempt
            || r.report != s.report_hash
            || r.installed != s.candidate
        {
            return Err(Failure::Stale);
        }
        Ok(r)
    }
}
// The mapper records the extraction instant on every directory row. An
// otherwise well-formed directory from a different freeze is not reusable.
fn check_directory_time(dir: &Path, frozen: i64) -> Result<()> {
    let path = dir.join("edge-routes.sqlite");
    files::private(&path, false)?;
    let db = node_db::immutable(&path)?;
    let matches: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM accounts) AND NOT EXISTS(
          SELECT 1 FROM accounts WHERE verified_at IS NOT ?1)",
            [frozen],
            |r| r.get(0),
        )
        .map_err(|_| Failure::Import)?;
    if !matches {
        return Err(Failure::Stale);
    }
    Ok(())
}

impl Session<'_> {
    fn readiness(&self, dir: &Path) -> Result<()> {
        install::check_node_keys(&self.ops.data, &self.ops.vault, &self.ops.edge_root)?;
        if dir == self.ops.data || self.req.state.next == Preflight {
            if self.req.state.next == Preflight {
                install::check_accounts_mode(&self.ops.data, &self.ops.issuer, false)?;
            } else {
                install::check_accounts(&self.ops.data, &self.ops.issuer)?;
            }
        } else {
            install::preflight_candidate(dir, &self.ops.data, &self.ops.issuer)?;
        }
        let mut ctx = self.context();
        ctx["candidate"] = json!(dir);
        ctx["vault"] = json!(self.ops.vault);
        if !self.ops.cleaner.call::<bool>("decrypt-probe", &ctx)? {
            return Err(Failure::Permission);
        }
        Ok(())
    }
    fn admission(&self, proof: &mut Evidence) -> Result<()> {
        #[cfg(unix)]
        self.verify_return_capability()?;
        let s = &self.req.state;
        runtime::check(&self.req.root, self.site, self.ops, s)?;
        self.readiness(&self.dir.join("restored"))?;
        if *install::key(&self.ops.export_key)? == *install::key(&self.ops.vault)? {
            return Err(Failure::Permission);
        }
        Key::load(&self.ops.routing_key).map_err(|_| Failure::Permission)?;
        self.export_preflight()?;
        postgres::run(async {
            let pool = self.site.postgres.source.pool().await?;
            {
                // The controller pool has one connection. Release it before ANALYZE preflight.
                let mut conn = pool.acquire().await.map_err(postgres::pg)?;
                crate::import::commands::verify_control_role(&mut conn)
                    .await
                    .map_err(|_| Failure::Permission)?;
            }
            postgres::analysis_preflight(&pool).await
        })?;
        let ready: bool = self.ops.importer.call("preflight", &self.context())?;
        if !ready {
            return Err(Failure::Import);
        }
        let h = self.inspect()?;
        if h.traffic != Traffic::Node
            || h.primary_writer != Traffic::Node
            || h.public_writer != Traffic::Node
            || h.node_tasks != 0
            || h.node_outbox != 0
            || h.node_unknown != 0
            || h.permit_live
        {
            return Err(Failure::SingleWriter);
        }
        self.publish_admission(&h)?;
        let mut ctx = self.context();
        ctx["backup_hash"] = json!(s.backup_hash);
        ctx["pg_hash"] = json!(s.before_pg);
        let report: Admission = self.ops.probes.call("admission", &ctx)?;
        if report.cut_id != s.cut_id
            || report.epoch != s.epoch()
            || report.release != s.release
            || !limits::fresh(report.observed_ms)
        {
            return Err(Failure::Stale);
        }
        proof.audit = Some(report.audit);
        proof.facts.extend(report.facts);
        proof
            .facts
            .extend([NodeOnly, NoTasks, RootKeyMatched, MappingReady]);
        Ok(())
    }
    fn public_inputs(&self) -> Result<()> {
        let s = &self.req.state;
        let frozen = s.directory_at()?;
        if s.prepared_accounts.is_none() {
            return Err(Failure::Stale);
        }
        let out = self.dir.join("public");
        if out.try_exists().map_err(|_| Failure::Disk)? {
            files::private(&out, true)?;
            for n in ["edge-primary.sqlite", "edge-routes.sqlite"] {
                files::private(&out.join(n), false)?;
            }
            check_directory_time(&out, frozen)?;
            backup::source_hash(&self.dir, s, true)?;
            backup::wecom::verified(&out, s)?;
            return Ok(());
        }
        if s.next != Step::ImportPublic
            || !s.pending
            || s.switched
            || s.rollback_id.is_some()
            || s.phase != Phase::Stopped
        {
            return Err(Failure::Stale);
        }
        let key = Key::load(&self.ops.routing_key).map_err(|_| Failure::Permission)?;
        let inv = self.site.inventory.for_accounts(&s.accounts)?;
        let main = backup::stopped_owner_source(&self.dir, s)?;
        let primary = Frozen {
            path: &main,
            target: self.site.wid,
            account: &self.ops.primary_account,
        };
        let mut legacy = Vec::new();
        for (id, path) in &inv.accounts {
            accounts::projection_source(path).map_err(|_| Failure::Account(*id))?;
            let account = s.accounts.get(id).ok_or(Failure::Account(*id))?;
            legacy.push(Frozen {
                path,
                target: *id,
                account,
            });
        }
        let list: Vec<_> = legacy.iter().map(|f| (f.target, f.account)).collect();
        let stage = files::Temporary::dir(&self.dir)?;
        prepare_stopped_directory(
            stage.path(),
            &primary,
            &legacy,
            &list,
            &self.ops.issuer,
            frozen,
            &key,
        )
        .map_err(|_| Failure::Import)?;
        check_directory_time(stage.path(), frozen)?;
        backup::bind_public(stage.path(), s)?;
        backup::wecom::stage(
            stage.path(),
            s,
            &primary,
            &legacy,
            crate::mapping::wecom::stopped_inventory,
        )?;
        files::sync_dir(stage.path())?;
        fs::rename(stage.path(), out).map_err(|_| Failure::Disk)?;
        files::sync_dir(&self.dir)
    }
    fn imported(&self, public: bool, apply: bool) -> Result<Option<ImportProof>> {
        let s = &self.req.state;
        let action = if public { "public" } else { "primary" };
        let receipt = self.dir.join(format!("import-{action}.json"));
        let proof: ImportProof = if receipt.try_exists().map_err(|_| Failure::Disk)? {
            if public {
                check_directory_time(&self.dir.join("public"), s.directory_at()?)?;
                backup::wecom::verified(&self.dir.join("public"), s)?;
            }
            files::json(&receipt)?
        } else {
            if !apply {
                return Ok(None);
            }
            if public {
                self.public_inputs()?;
                if install::stopped_accounts(
                    &self.dir.join("public/edge-routes.sqlite"),
                    &self.ops.issuer,
                    s.wid,
                )? != s.accounts
                {
                    return Err(Failure::Isolation);
                }
            }
            let mut ctx = self.context();
            ctx["source_hash"] = json!(backup::source_hash(&self.dir, s, public)?);
            ctx["inputs"] = if public {
                json!([
                    self.dir.join("public/edge-primary.sqlite"),
                    self.dir.join("public/edge-routes.sqlite")
                ])
            } else {
                json!([
                    self.dir.join("primary/core.db"),
                    self.dir.join("primary/runtime.db")
                ])
            };
            self.current(false)?;
            // The importer resumes by (cut, wid, source_hash). No external
            // delivery is ever triggered by a replay of the same import.
            let p: ImportProof = self.ops.importer.call(action, &ctx)?;
            p.check(s, public)?;
            self.current(false)?;
            files::save(&receipt, &p)?;
            p
        };
        proof.check(s, public)?;
        if proof.source_hash != backup::source_hash(&self.dir, s, public)? {
            return Err(Failure::Import);
        }
        Ok(Some(proof))
    }
    fn candidate(&self) -> Result<PathBuf> {
        self.req.state.candidate_dir(&self.dir)
    }
    fn cleaner_context(&self, dir: &Path, report: &Path) -> Value {
        let s = &self.req.state;
        let mut ctx = self.context();
        ctx["candidate"] = json!(dir);
        ctx["report"] = json!(report);
        ctx["legacy_directory"] = json!(self.ops.legacy_directory);
        ctx["logs"] = json!([
            self.site.protection.path(s.cut_id, None),
            self.site.protection.path(s.cut_id, Some(s.wid))
        ]);
        ctx["emergency"] = json!(s.emergency);
        ctx["offline"] = json!(s.pg_offline);
        ctx["exported_ms"] = json!(s.supplement.as_ref().map(|v| v.captured_ms));
        ctx
    }
    fn prepare_candidate(&self) -> Result<String> {
        let s = &self.req.state;
        let dir = self.candidate()?;
        let inputs = return_check::inputs(s, &self.site.protection, None)?;
        if backup::source_hash(&self.dir, s, true)? != s.import_for(true)?.source_hash {
            return Err(Failure::Import);
        }
        let accounts = install::stopped_accounts(
            &self.dir.join("public/edge-routes.sqlite"),
            &self.ops.issuer,
            s.wid,
        )?;
        if accounts != s.accounts {
            return Err(Failure::Isolation);
        }
        let retired_subjects = install::retain_retirements(&self.ops.data, &self.ops.issuer)?;
        for (kind, name) in [("sanitize", "report.json"), ("verify", "verify.json")] {
            self.current(false)?;
            let mut ctx = self.cleaner_context(&dir, &dir.join(name));
            self.attach_selection(&mut ctx)?;
            ctx["retired_subjects"] = json!(retired_subjects);
            ctx["input"] = json!(inputs);
            ctx["required_checks"] = json!(return_check::CHECKS);
            if !self.ops.cleaner.call::<bool>(kind, &ctx)? {
                return Err(Failure::Restore);
            }
            if kind == "sanitize" {
                let _: return_check::Report = files::json(&dir.join(name))?;
            }
        }
        self.readiness(&dir)?;
        let (_, hash) = return_check::verify(&dir, &inputs)?;
        self.preflight_return(Some(&dir))?;
        files::save(&dir.join("done.json"), &hash)?;
        Ok(hash)
    }
    pub(super) fn check_armed_guard(
        &self,
        current: Option<&isolation::Plan>,
        inventory: &return_inventory::Inventory,
    ) -> Result<()> {
        let s = &self.req.state;
        if s.rollback_id.is_none() {
            return Ok(());
        }
        let path = self.dir.join(format!("armed-{}.json", s.epoch()));
        if !files::armed(&path)? {
            if s.abandoned_before_stop() && current.is_some() {
                return Err(Failure::NodeIsolationProbeUnavailable);
            }
            return if current.is_none() {
                Ok(())
            } else {
                Err(Failure::Stale)
            };
        }
        let record = Armed::load(&path, s)?;
        inventory.follows(&record.inventory)?;
        if record.isolation.is_none() && current.is_some() {
            return Err(Failure::Isolation);
        }
        if let Some(original) = record.isolation {
            if current.is_none_or(|p| p.gate_sha256 != original.gate_sha256) {
                return Err(Failure::Isolation);
            }
            // A live account may have completed deletion since takeover.
            // Marker removal alone must never release a previously held key.
            let missing: Vec<_> = original
                .pending
                .keys()
                .filter(|key| !current.is_some_and(|p| p.pending.contains_key(*key)))
                .collect();
            if !missing.is_empty() {
                let retired = install::tombstones_mode(&self.ops.data, &self.ops.issuer, false)?;
                for key in missing {
                    if !retired.contains(key)
                        || !matches!(self.ops.data.join("account-workspaces").join(key).symlink_metadata(),
                        Err(e) if e.kind()==std::io::ErrorKind::NotFound)
                    {
                        return Err(Failure::Isolation);
                    }
                }
            }
        }
        Ok(())
    }

    fn start(&self) -> Result<()> {
        let s = &self.req.state;
        let armed = self.dir.join(format!("armed-{}.json", s.epoch()));
        let restart = files::armed(&armed)?;
        if restart {
            Armed::load(&armed, s)?;
            self.stop_gui()?;
            self.wait_stopped(true)?;
        } else if !self.stopped()? {
            return Err(Failure::SingleWriter);
        }
        self.stage_stopped(restart, |dir| self.readiness(dir))?;
        self.start_gui()
    }

    /// Called after the stop proof. A lost launch receipt or a restart must
    /// never select the candidate branch, even if the marker changes mid-call.
    pub(super) fn stage_stopped(
        &self,
        restart: bool,
        ready: impl Fn(&Path) -> Result<()>,
    ) -> Result<()> {
        let s = &self.req.state;
        let armed = self.dir.join(format!("armed-{}.json", s.epoch()));
        if restart != files::armed(&armed)? {
            return Err(Failure::Stale);
        }
        if !restart {
            let (projected, inventory) = if s.switched {
                let dir = self.candidate()?;
                let expected = s.candidate.as_ref().ok_or(Failure::Restore)?;
                if &return_check::Candidate::measure(&dir)? != expected
                    || Some(return_check::reports_hash(&dir)?) != s.report_hash
                {
                    return Err(Failure::Restore);
                }
                ready(&dir)?;
                let plan = self.preflight_return(Some(&dir))?;
                let inventory = self.pin_inventory(Some(&dir))?;
                self.current(false)?;
                if let Some(p) = &plan {
                    p.publish(self)?;
                }
                install::publish_candidate(&dir, &self.ops.data, &self.ops.issuer)?;
                (plan, inventory)
            } else {
                let plan = self.guard_plan(None)?;
                let inventory = self.pin_inventory(None)?;
                self.current(false)?;
                if let Some(p) = &plan {
                    p.publish(self)?;
                }
                install::original(&self.ops.data, &ready)?;
                (plan, inventory)
            };
            let installed = if let Some(expected) = &s.candidate {
                Some(expected.installed(&self.ops.data)?)
            } else {
                None
            };
            if s.switched {
                ready(&self.ops.data)?;
            }
            if self.preflight_return(None)? != projected || self.inventory(None)? != inventory {
                return Err(Failure::Isolation);
            }
            self.current(false)?;
            if let Some(p) = &projected {
                p.publish(self)?;
            }
            // After this durable point, a boot may have accepted writes.
            // Never replace the live files on a lost response or a retry.
            files::save(
                &armed,
                &Armed {
                    rollback: s.rollback_id.ok_or(Failure::Stale)?,
                    attempt: s.attempt,
                    report: s.report_hash.clone(),
                    installed,
                    restart: None,
                    isolation: projected,
                    inventory,
                },
            )?;
        } else {
            // A crash between enabling and bootstrapping the job cannot
            // authorize a second publication. Re-prove isolation first.
            let mut receipt = Armed::load(&armed, s)?;
            // There may be new Node writes since the first launch. Checkpoint
            // those databases in place, never copy the original candidate again.
            let plan = self.guard_plan(None)?;
            let before = self.inventory(None)?;
            self.check_armed_guard(plan.as_ref(), &before)?;
            install::original(&self.ops.data, &ready)?;
            if self.guard_plan(None)? != plan {
                return Err(Failure::Stale);
            }
            let after = self.inventory(None)?;
            if before != after {
                return Err(Failure::Isolation);
            }
            self.check_armed_guard(plan.as_ref(), &after)?;
            if let Some(p) = &plan {
                p.publish(self)?;
            }
            // The first build binding and held evidence survive later retirements.
            receipt.inventory = after;
            receipt.restart = Some(return_check::Restart::measure(&self.ops.data)?);
            self.current(false)?;
            files::save(&armed, &receipt)?;
        }
        Ok(())
    }
    fn wait_stopped(&self, apply: bool) -> Result<bool> {
        if self.stopped()? {
            return Ok(true);
        }
        if !apply {
            return Ok(false);
        }
        self.unload_jobs()?;
        let deadline = Instant::now() + limits::DRAIN;
        while !self.stopped()? {
            if Instant::now() >= deadline {
                return Err(Failure::Uncertain);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(true)
    }
    fn ready(&self, traffic: Traffic, primary: bool) -> Result<()> {
        let end = Instant::now() + Duration::from_secs(11);
        loop {
            let inspection = self.inspect();
            if let Err(
                e @ (Failure::Account(_)
                | Failure::AccountDirectory { .. }
                | Failure::Isolation
                | Failure::NodeIsolationProbeUnavailable),
            ) = inspection
            {
                return Err(e);
            }
            if let Ok(ref h) = inspection
                && h.traffic == traffic
                && h.public_writer == traffic
                && h.accounted() == self.req.state.expected_accounts().len()
                && h.permit_live == (traffic == Traffic::Gateway)
                && (if primary {
                    h.primary_writer == traffic
                } else {
                    h.primary_writer == Traffic::Hold
                })
            {
                return Ok(());
            }
            if Instant::now() >= end {
                return Err(inspection.err().unwrap_or(Failure::Health));
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    }
    fn observe(&self, apply: bool) -> Result<Option<Evidence>> {
        let s = &self.req.state;
        let mut proof = Evidence {
            cut_id: s.cut_id,
            epoch: s.epoch(),
            release: s.release.clone(),
            step: s.next,
            observed_ms: now(),
            facts: BTreeSet::new(),
            stop: None,
            installed: None,
            restart: None,
            other_accounts: s.expected_accounts().keys().copied().collect(),
            report_hash: s.report_hash.clone(),
            report: None,
            audit: None,
        };
        if matches!(
            s.next,
            StopNode | Snapshot | ImportPublic | ActivatePublic | StopAll | PrepareCandidate
        ) {
            if matches!(s.next, StopNode | StopAll) {
                if !self.wait_stopped(apply)? {
                    return Ok(None);
                }
            } else if !self.stopped()? {
                return Err(Failure::SingleWriter);
            }
            proof.stop = Some(StopProof {
                processes: 0,
                loaded_jobs: 0,
                listeners: 0,
                open_files: 0,
                disabled_jobs: 5,
            });
            proof.facts.extend([
                PermitRevoked,
                AutostartDisabled,
                WritersStopped,
                PortFree,
                FilesClosed,
                PrivateChannelClosed,
            ]);
        }
        if matches!(
            s.next,
            StartPublic | ImportPrimary | ActivatePrimary | StartPrimary | Observe
        ) {
            let primary = matches!(s.next, StartPrimary | Observe);
            self.ready(Traffic::Gateway, primary)?;
            proof.facts.extend([
                GatewayOnly,
                LegacyPrivate,
                DirectoryChecked,
                if primary {
                    WorkEnabled
                } else {
                    PrimaryUnavailable
                },
            ]);
        }
        match s.next {
            Preflight => self.admission(&mut proof)?,
            ImportPublic | ImportPrimary => {
                proof.report = self.imported(s.next == ImportPublic, apply)?;
                if proof.report.is_none() {
                    return Ok(None);
                }
            }
            Observe => {
                if !self
                    .ops
                    .probes
                    .call::<bool>("observe", &self.probe_context(Traffic::Gateway)?.0)?
                {
                    return Err(Failure::Health);
                }
                proof.facts.extend([LegacyPrimaryUnchanged, NoRedline]);
            }
            StopAll if s.pg_offline => {
                std::thread::sleep(limits::LEASE);
                if !self.stopped()? {
                    return Err(Failure::SingleWriter);
                }
                proof.facts.insert(LeaseExpired);
            }
            PrepareCandidate => {
                let done = self.candidate()?.join("done.json");
                if done.try_exists().map_err(|_| Failure::Disk)? {
                    proof.report_hash = Some(files::json(&done)?);
                } else if apply {
                    proof.report_hash = Some(self.prepare_candidate()?);
                } else {
                    return Ok(None);
                }
                proof.facts.extend([Sanitized, QueriesPassed]);
            }
            StartNode => {
                let armed = self.dir.join(format!("armed-{}.json", s.epoch()));
                if !files::armed(&armed)? || self.gui_absent()? {
                    if !apply {
                        return Ok(None);
                    }
                    self.start()?;
                }
                let receipt = Armed::load(&armed, s)?;
                self.ready(Traffic::Node, true)?;
                if let Some(restart) = receipt.restart {
                    proof.restart = Some(restart);
                } else {
                    proof.installed = receipt.installed;
                }
                proof.facts.extend([
                    NodeOnly,
                    NodeProbed,
                    PermitRevoked,
                    WorkspaceDirsClean,
                    RootKeyDecrypted,
                    DeletedDirsChecked,
                    SidecarsClean,
                ]);
            }
            _ => (),
        }
        proof.observed_ms = now();
        Ok(Some(proof))
    }
    pub(super) fn dispatch(&self) -> Result<Value> {
        let s = &self.req.state;
        match self.req.command.as_str() {
            "status" => Ok(json!(self.inspect()?)),
            "capture" => {
                #[cfg(unix)]
                if s.next == Step::StopNode {
                    self.verify_return_capability()?;
                }
                self.capture()?;
                Ok(json!(true))
            }
            "supplement" => match self.supplement() {
                Ok(item) => Ok(json!(item)),
                Err(Failure::ProtectionUnavailable) => Ok(Value::Null),
                Err(e) => Err(e),
            },
            "probe" => Ok(match self.observe(false)? {
                Some(proof) => json!({"result":"applied","proof":proof}),
                None => {
                    json!({"result":"absent","cut_id":s.cut_id,"epoch":s.epoch(),"step":s.next})
                }
            }),
            "perform" => Ok(json!(self.observe(true)?.is_some())),
            _ => Err(Failure::Usage),
        }
    }
}

#[cfg(test)]
mod freeze;
