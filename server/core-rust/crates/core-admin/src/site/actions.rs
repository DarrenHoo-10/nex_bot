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
struct Checked {
    cut_id: Uuid,
    rollback_id: Uuid,
    epoch: u64,
    emergency: bool,
    supplement: Option<String>,
    hash: String,
    report: String,
}
fn tree_hash(dir: &Path) -> Result<String> {
    fn walk(base: &Path, dir: &Path, rows: &mut BTreeMap<PathBuf, String>) -> Result<()> {
        files::private(dir, true)?;
        for e in fs::read_dir(dir).map_err(|_| Failure::Restore)? {
            let path = e.map_err(|_| Failure::Restore)?.path();
            let rel = path.strip_prefix(base).map_err(|_| Failure::Restore)?;
            if rel == Path::new("deleted-workspaces") {
                walk(base, &path, rows)?;
            } else {
                rows.insert(rel.to_owned(), files::hash(&path)?);
            }
        }
        Ok(())
    }
    let mut entries = BTreeMap::new();
    walk(dir, dir, &mut entries)?;
    Ok(digest(
        &serde_json::to_vec(&entries).map_err(|_| Failure::Restore)?,
    ))
}
impl Session<'_> {
    fn readiness(&self, dir: &Path) -> Result<()> {
        let vault = install::key(&self.ops.vault)?;
        let edge = install::key(&self.ops.edge_root)?;
        if *vault != *edge {
            return Err(Failure::Permission);
        }
        install::check_accounts(&self.ops.data)?;
        let mut ctx = self.context();
        ctx["candidate"] = json!(dir);
        ctx["vault"] = json!(self.ops.vault);
        if !self.ops.cleaner.call::<bool>("decrypt-probe", &ctx)? {
            return Err(Failure::Permission);
        }
        Ok(())
    }
    fn admission(&self, proof: &mut Evidence) -> Result<()> {
        let s = &self.req.state;
        self.readiness(&self.dir.join("restored"))?;
        if *install::key(&self.ops.export_key)? == *install::key(&self.ops.vault)? {
            return Err(Failure::Permission);
        }
        Key::load(&self.ops.routing_key).map_err(|_| Failure::Permission)?;
        self.export_preflight()?;
        let ready: bool = self.ops.importer.call("preflight", &self.context())?;
        if !ready {
            return Err(Failure::Import);
        }
        let h = self.inspect()?;
        if h.traffic != Traffic::Node
            || h.primary_writer != Traffic::Node
            || h.public_writer != Traffic::Node
            || h.node_tasks != 0
            || h.permit_live
            || h.other_accounts_healthy != 12
        {
            return Err(Failure::SingleWriter);
        }
        let mut ctx = self.context();
        ctx["backup_hash"] = json!(s.backup_hash);
        ctx["pg_hash"] = json!(s.before_pg);
        let report: Admission = self.ops.probes.call("admission", &ctx)?;
        if report.cut_id != s.cut_id
            || report.epoch != s.epoch()
            || report.release != s.release
            || !(0..=60_000).contains(&now().saturating_sub(report.observed_ms))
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
        let out = self.dir.join("public");
        if out.try_exists().map_err(|_| Failure::Disk)? {
            files::private(&out, true)?;
            for n in ["edge-primary.sqlite", "edge-routes.sqlite"] {
                files::private(&out.join(n), false)?;
            }
            return Ok(());
        }
        let key = Key::load(&self.ops.routing_key).map_err(|_| Failure::Permission)?;
        let inv = &self.site.inventory;
        let main = self.dir.join("primary/core.db");
        let primary = Frozen {
            path: &main,
            target: self.site.wid,
            account: &self.ops.primary_account,
        };
        let mut legacy = Vec::new();
        for (id, path) in &inv.accounts {
            files::private(path, false)?;
            let account = self.ops.accounts.get(id).ok_or(Failure::Isolation)?;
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
            self.req.state.stopped_ms.ok_or(Failure::Stale)?,
            &key,
        )
        .map_err(|_| Failure::Import)?;
        files::sync_dir(stage.path())?;
        fs::rename(stage.path(), out).map_err(|_| Failure::Disk)?;
        files::sync_dir(&self.dir)
    }
    fn imported(&self, public: bool, apply: bool) -> Result<Option<ImportProof>> {
        let s = &self.req.state;
        let action = if public { "public" } else { "primary" };
        let receipt = self.dir.join(format!("import-{action}.json"));
        let proof: ImportProof = if receipt.try_exists().map_err(|_| Failure::Disk)? {
            files::json(&receipt)?
        } else {
            if !apply {
                return Ok(None);
            }
            if public {
                self.public_inputs()?;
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
    pub(super) fn candidate(&self) -> Result<PathBuf> {
        Ok(self.dir.join(
            self.req
                .state
                .rollback_id
                .ok_or(Failure::Stale)?
                .to_string(),
        ))
    }
    fn checked(&self) -> Result<Checked> {
        let s = &self.req.state;
        let candidate = self.candidate()?.join("verified");
        let sealed: Checked = files::json(&candidate.join("checked.json"))?;
        if sealed.cut_id != s.cut_id
            || Some(sealed.rollback_id) != s.rollback_id
            || sealed.epoch != s.epoch()
            || sealed.emergency != s.emergency
            || sealed.supplement != s.supplement.as_ref().map(|v| v.sha256.clone())
            || sealed.hash != tree_hash(&candidate.join("clean"))?
            || sealed.report != files::hash(&candidate.join("report.json"))?
            || s.report_hash.as_ref().is_some_and(|r| r != &sealed.report)
        {
            return Err(Failure::Restore);
        }
        Ok(sealed)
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
    fn sanitize(&self) -> Result<()> {
        let s = &self.req.state;
        let original = self.candidate()?;
        let stage = files::Temporary::dir(&original)?;
        let copy = stage.path().join("clean");
        files::directory(&copy)?;
        for name in ["core.db", "runtime.db", "forget-journal.json"] {
            let src = original.join(name);
            if name == "forget-journal.json" && !src.try_exists().map_err(|_| Failure::Restore)? {
                continue;
            }
            files::copy(&src, &copy.join(name))?;
        }
        let report = stage.path().join("report.json");
        let mut ctx = self.cleaner_context(&copy, &report);
        self.attach_selection(&mut ctx)?;
        if !self.ops.cleaner.call::<bool>("sanitize", &ctx)? {
            return Err(Failure::Restore);
        }
        self.current(false)?;
        let checked = Checked {
            cut_id: s.cut_id,
            epoch: s.epoch(),
            rollback_id: s.rollback_id.ok_or(Failure::Stale)?,
            emergency: s.emergency,
            supplement: s.supplement.as_ref().map(|v| v.sha256.clone()),
            report: files::hash(&report)?,
            hash: tree_hash(&copy)?,
        };
        files::save(&stage.path().join("checked.json"), &checked)?;
        if let Some(item) = &s.supplement {
            files::save(&stage.path().join("selection.json"), item)?;
        }
        let sealed = original.join("verified");
        fs::rename(stage.path(), sealed).map_err(|_| Failure::Disk)?;
        files::sync_dir(&original)
    }
    fn verify(&self) -> Result<Checked> {
        let checked = self.checked()?;
        let dir = self.candidate()?.join("verified");
        let clean = dir.join("clean");
        let mut ctx = self.cleaner_context(&clean, &dir.join("report.json"));
        self.attach_selection(&mut ctx)?;
        if !self.ops.cleaner.call::<bool>("verify", &ctx)? {
            return Err(Failure::Restore);
        }
        for name in ["core.db", "runtime.db"] {
            install::check_db(&clean.join(name))?;
        }
        if tree_hash(&clean)? != checked.hash {
            return Err(Failure::Restore);
        }
        Ok(checked)
    }
    fn start(&self) -> Result<()> {
        let s = &self.req.state;
        let armed = self.dir.join(format!("armed-{}.json", s.epoch()));
        if !armed.try_exists().map_err(|_| Failure::Disk)? {
            if !self.stopped()? {
                return Err(Failure::SingleWriter);
            }
            if s.switched {
                self.checked()?;
                self.current(false)?;
                install::publish_candidate(
                    &self.candidate()?.join("verified/clean"),
                    &self.ops.data,
                    &self.ops.issuer,
                )?;
            }
            self.readiness(&self.ops.data)?;
            // After this durable point, a boot may have accepted writes.
            // Never replace the live files on a lost response or a retry.
            files::save(&armed, &s.rollback_id.ok_or(Failure::Stale)?)?;
        } else {
            // A crash between enabling and bootstrapping the job cannot
            // authorize a second publication. Re-prove isolation first.
            if !self.stopped()? {
                self.stop_gui()?;
                if !self.stopped()? {
                    return Err(Failure::SingleWriter);
                }
            }
            if Some(files::json::<Uuid>(&armed)?) != s.rollback_id {
                return Err(Failure::Stale);
            }
            self.readiness(&self.ops.data)?;
        }
        self.start_gui()
    }
    fn wait_stopped(&self, apply: bool) -> Result<bool> {
        if self.stopped()? {
            return Ok(true);
        }
        if !apply {
            return Ok(false);
        }
        self.stop_gui()?;
        let deadline = Instant::now() + Duration::from_secs(7);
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
            if let Ok(h) = self.inspect()
                && h.traffic == traffic
                && h.public_writer == traffic
                && h.other_accounts_healthy == 12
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
                return Err(Failure::Health);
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
            other_accounts: self.ops.accounts.keys().copied().collect(),
            report_hash: s.report_hash.clone(),
            report: None,
            audit: None,
        };
        if matches!(
            s.next,
            StopNode
                | Snapshot
                | ImportPublic
                | ActivatePublic
                | StopAll
                | Freeze
                | Restore
                | Sanitize
                | VerifyReturn
        ) {
            if matches!(s.next, StopNode | StopAll) {
                if !self.wait_stopped(apply)? {
                    return Ok(None);
                }
            } else if !self.stopped()? {
                return Err(Failure::SingleWriter);
            }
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
                if !self.ops.probes.call::<bool>("observe", &self.context())? {
                    return Err(Failure::Health);
                }
                proof.facts.extend([LegacyPrimaryUnchanged, NoRedline]);
            }
            Freeze if s.pg_offline => {
                std::thread::sleep(Duration::from_secs(16));
                if !self.stopped()? {
                    return Err(Failure::SingleWriter);
                }
                proof.facts.insert(LeaseExpired);
            }
            Sanitize => {
                let published = self.candidate()?.join("verified");
                if !published.try_exists().map_err(|_| Failure::Disk)? {
                    if !apply {
                        return Ok(None);
                    }
                    self.sanitize()?;
                }
                proof.report_hash = Some(self.checked()?.report);
                proof.facts.insert(Sanitized);
            }
            VerifyReturn => {
                self.verify()?;
                proof.facts.insert(QueriesPassed);
            }
            StartNode => {
                let armed = self.dir.join(format!("armed-{}.json", s.epoch()));
                if !armed.try_exists().map_err(|_| Failure::Disk)? || self.gui_absent()? {
                    if !apply {
                        return Ok(None);
                    }
                    self.start()?;
                }
                if Some(files::json::<Uuid>(&armed)?) != s.rollback_id {
                    return Err(Failure::Stale);
                }
                self.ready(Traffic::Node, true)?;
                proof.facts.extend([NodeOnly, NodeProbed, PermitRevoked]);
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
