//! Read only the live Node installation after process ownership has been established.
//! Never use a backup, a candidate, an old report or a client credential here.
use super::*;
use accounts::Roster;
use std::fs;
use system::Observed;

fn no_permit(dir: &Path) -> Result<()> {
    fn trusted(meta: &fs::Metadata, dir: bool) -> bool {
        if !(if dir { meta.is_dir() } else { meta.is_file() }) {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.uid() != nix::unistd::geteuid().as_raw()
                || meta.mode() & 0o022 != 0
                || !dir && meta.nlink() != 1
            {
                return false;
            }
        }
        true
    }
    if !dir.symlink_metadata().is_ok_and(|m| trusted(&m, true)) {
        return Err(Failure::Permission);
    }
    for name in ["first-cut", "node-mode"] {
        let path = dir.join(name);
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Ok(m) if trusted(&m, false) && m.len() <= 512 => (),
            _ => return Err(Failure::Permission),
        }
        let text = fs::read_to_string(&path).map_err(|_| Failure::Permission)?;
        let fields = text.split_ascii_whitespace().collect::<Vec<_>>();
        let ["hold", cut, epoch, machine, boot] = fields.as_slice() else {
            return Err(Failure::SingleWriter);
        };
        if !epoch.parse::<u64>().is_ok_and(|n| n > 0)
            || [cut, machine, boot]
                .iter()
                .any(|v| !Uuid::parse_str(v).is_ok_and(|id| !id.is_nil()))
        {
            return Err(Failure::Permission);
        }
    }
    Ok(())
}

// lsof's "a" belongs to one descriptor. Do not carry its mode over to
// another descriptor or assume that any opener has write access.
fn writers(text: &str, expected: &BTreeSet<PathBuf>, pid: u32) -> Result<()> {
    let mut seen = BTreeSet::new();
    let mut process = None;
    let mut descriptor = false;
    let mut access = None;
    for line in text.lines() {
        if let Some(p) = line.strip_prefix('p') {
            process = Some(p.parse::<u32>().map_err(|_| Failure::Uncertain)?);
            descriptor = false;
            access = None;
        } else if line.starts_with('f') && process.is_some() {
            descriptor = true;
            access = None;
        } else if let Some(mode) = line.strip_prefix('a') {
            if !descriptor || access.replace(mode).is_some() {
                return Err(Failure::Uncertain);
            }
        } else if let Some(path) = line.strip_prefix('n') {
            let path = Path::new(path);
            if !expected.contains(path) || !descriptor {
                return Err(Failure::Uncertain);
            }
            match access.take() {
                Some("u") if process == Some(pid) => {
                    seen.insert(path.to_owned());
                }
                Some("r") => (),
                _ => return Err(Failure::SingleWriter),
            }
            descriptor = false;
        } else {
            return Err(Failure::Uncertain);
        }
    }
    if seen != *expected {
        return Err(Failure::NodeWriterUnavailable);
    }
    Ok(())
}

fn verify_open(machine: &dyn Machine, files: &BTreeSet<PathBuf>, pid: u32) -> Result<()> {
    let mut args = vec!["-nP", "-Fpfan", "--"];
    for path in files {
        args.push(path.to_str().ok_or(Failure::InvalidConfig)?);
    }
    writers(&system::lsof(machine, &args)?, files, pid)
}

fn activity(dir: &Path, expected: &str, issuer: &str) -> Result<node_db::Activity> {
    let a: node_db::Activity = node_db::query(
        &dir.join("core.db"),
        node_db::Query::Activity(issuer.into()),
        false,
    )
    .map_err(|_| Failure::NodeActivityUnavailable)?;
    if a.key != expected || a.public.is_empty() {
        return Err(Failure::Isolation);
    }
    Ok(a)
}

impl Session<'_> {
    pub(super) fn node_sample(&self, seen: &Observed, roster: &Roster, at: i64) -> Result<Health> {
        let s = &self.req.state;
        let pid = seen
            .owner
            .filter(|pid| *pid > 1 && Some(*pid) == seen.gui)
            .ok_or(Failure::SingleWriter)?;
        let returning = s.rollback_id.is_some();
        if seen.traffic != Traffic::Node
            || seen.node != Process::Healthy
            || seen.gateway != Process::Disabled
            || seen.workspace != Process::Disabled
            || self.live_services()? != BTreeSet::from([pid])
            || if returning {
                !matches!(s.next, Step::StartNode | Step::Preserve | Step::Complete)
            } else {
                s.switched || !matches!(s.next, Step::Backup | Step::Preflight | Step::StopNode)
            }
        {
            return Err(Failure::SingleWriter);
        }
        let permits = self
            .req
            .root
            .parent()
            .ok_or(Failure::Permission)?
            .join("permits");
        no_permit(&permits)?;
        let ops = self.ops;
        let plan = self.guard_plan(None)?;
        let inventory = returning.then(|| self.inventory(None)).transpose()?;
        if let Some(current) = &inventory {
            self.check_armed_guard(plan.as_ref(), current)?;
        }
        if let Some(p) = &plan {
            p.check_roster(s, roster)?;
        } else if !roster.held.is_empty() || !roster.node_pending.is_empty() {
            return Err(Failure::Isolation);
        }
        let mut dirs = vec![(&ops.primary_account, ops.data.clone(), false)];
        dirs.extend(
            roster
                .active
                .values()
                .map(|key| (key, ops.data.join("account-workspaces").join(key), true)),
        );
        if let Some(inv) = &inventory {
            dirs.extend(
                inv.additional(s)
                    .map(|key| (key, ops.data.join("account-workspaces").join(key), false)),
            );
        }
        let mut paths = BTreeSet::new();
        for (_, dir, _) in &dirs {
            for name in ["core.db", "runtime.db"] {
                let path = dir.join(name);
                files::live_database(&path)?;
                if !paths.insert(path) {
                    return Err(Failure::Isolation);
                }
            }
        }
        verify_open(self.machine, &paths, pid)?;
        let mut public = BTreeSet::new();
        let mut tasks = 0_u64;
        let mut outbox = 0_u64;
        let mut unknown = 0_u64;
        let mut healthy = 0_u32;
        for (key, dir, counted) in dirs {
            let a = activity(&dir, key, &ops.issuer)?;
            if !public.insert(a.public) {
                return Err(Failure::Isolation);
            }
            tasks = tasks.checked_add(a.tasks).ok_or(Failure::Health)?;
            outbox = outbox.checked_add(a.outbox).ok_or(Failure::Health)?;
            unknown = unknown.checked_add(a.unknown).ok_or(Failure::Health)?;
            if counted {
                healthy = healthy.checked_add(1).ok_or(Failure::Health)?;
            }
        }
        let denied = if let Some(p) = &plan {
            p.measure(self, pid, roster)?
        } else {
            0
        };
        verify_open(self.machine, &paths, pid)?;
        if self.guard_plan(None)? != plan
            || returning.then(|| self.inventory(None)).transpose()? != inventory
        {
            return Err(Failure::Isolation);
        }
        no_permit(&permits)?;
        if self.live_services()? != BTreeSet::from([pid]) || !limits::fresh(at) {
            return Err(Failure::Stale);
        }
        Ok(Health {
            cut_id: s.cut_id,
            epoch: s.epoch(),
            observed_ms: at,
            traffic: Traffic::Node,
            node: seen.node,
            gateway: seen.gateway,
            workspace: seen.workspace,
            postgres: seen.postgres,
            primary_writer: Traffic::Node,
            public_writer: Traffic::Node,
            permit_live: false,
            node_tasks: tasks,
            node_outbox: outbox,
            node_unknown: unknown,
            other_accounts_healthy: healthy,
            quarantined_accounts_denied: denied,
            retired_accounts: 0,
        })
    }
}

pub(super) fn encode(sample: &Health, seen: &Observed) -> Result<Value> {
    let mut facts = serde_json::to_value(sample).map_err(|_| Failure::Health)?;
    let obj = facts.as_object_mut().ok_or(Failure::Health)?;
    obj.remove("traffic");
    obj.remove("retired_accounts");
    facts["listener_pid"] = json!(seen.owner);
    facts["node_job_pid"] = json!(seen.gui);
    Ok(facts)
}
