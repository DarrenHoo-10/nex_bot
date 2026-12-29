//! Supplemental evidence for handback. The cut roster and its denominator
//! never grow. Live registrations have their own identity and completeness proof.
use super::*;
use std::fs;

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Inventory {
    cut: Uuid,
    epoch: u64,
    rollback: Uuid,
    attempt: Option<Uuid>,
    candidate: Option<return_check::Candidate>,
    roster: Option<String>,
    enrolled: Accounts,
    holds: BTreeMap<Uuid, bool>,
    registry: bool,
    // Only filesystem identity is stable across checkpoints and normal writes.
    // Never open an isolated workspace to fingerprint its contents.
    files: BTreeMap<String, [(u64, u64); 3]>,
    active: BTreeMap<String, String>,
    pending: install::Pending,
    unused: BTreeSet<String>,
    retired: BTreeSet<String>,
}

fn workspace_files(path: &Path) -> Result<[(u64, u64); 3]> {
    fn identity(path: &Path, directory: bool) -> Result<(u64, u64)> {
        let meta = path.symlink_metadata().map_err(|_| Failure::Isolation)?;
        if !(if directory {
            meta.is_dir()
        } else {
            meta.is_file()
        }) {
            return Err(Failure::Isolation);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if !directory && meta.nlink() != 1 {
                return Err(Failure::Isolation);
            }
            Ok((meta.dev(), meta.ino()))
        }
        #[cfg(not(unix))]
        {
            // The non-Unix fixture has no production service adapter.
            let at = meta
                .created()
                .map_err(|_| Failure::Isolation)?
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| Failure::Isolation)?;
            Ok((at.as_secs(), at.subsec_nanos().into()))
        }
    }
    Ok([
        identity(path, true)?,
        identity(&path.join("core.db"), false)?,
        identity(&path.join("runtime.db"), false)?,
    ])
}

impl Inventory {
    pub(super) fn additional<'a>(&'a self, s: &State) -> impl Iterator<Item = &'a String> {
        let known: BTreeSet<_> = s.expected_accounts().values().cloned().collect();
        self.active.keys().filter(move |key| !known.contains(*key))
    }

    // A directory disappearing is never a retirement receipt. A retired key
    // cannot come back. Allow new ordinary registrations after takeover.
    pub(super) fn follows(&self, old: &Self) -> Result<()> {
        if (self.cut, self.epoch, self.rollback, self.attempt)
            != (old.cut, old.epoch, old.rollback, old.attempt)
            || self.roster != old.roster
            || self.candidate != old.candidate
            || self.enrolled != old.enrolled
            || self.registry != old.registry
            || self.holds != old.holds
            || !old.retired.is_subset(&self.retired)
            || old.files.iter().any(|(key, files)| {
                !self.retired.contains(key) && self.files.get(key) != Some(files)
            })
            || old.active.iter().any(|(k, v)| {
                !self.retired.contains(k)
                    && !self.pending.contains_key(k)
                    && self.active.get(k) != Some(v)
            })
            || old
                .pending
                .keys()
                .any(|k| !self.retired.contains(k) && !self.pending.contains_key(k))
            || old.unused.iter().any(|k| {
                !self.unused.contains(k)
                    && !self.active.contains_key(k)
                    && !self.pending.contains_key(k)
                    && !self.retired.contains(k)
            })
        {
            return Err(Failure::Isolation);
        }
        Ok(())
    }
}

impl Session<'_> {
    pub(super) fn inventory(&self, candidate: Option<&Path>) -> Result<Inventory> {
        let s = &self.req.state;
        s.check_roster()?;
        let ops = self.ops;
        let root = ops.data.join("account-workspaces");
        accounts::directory(&root, ops.uid)?;
        let mut live = BTreeSet::new();
        for dir in fs::read_dir(&root).map_err(|_| Failure::Isolation)? {
            let entry = dir.map_err(|_| Failure::Isolation)?;
            let k = entry
                .file_name()
                .into_string()
                .map_err(|_| Failure::Isolation)?;
            if !valid_hash(&k)
                || k == ops.primary_account
                || !entry.file_type().is_ok_and(|t| t.is_dir())
                || !live.insert(k)
            {
                return Err(Failure::Isolation);
            }
        }
        let pending = install::pending(&ops.data, candidate, &ops.issuer)?;
        let retired = install::tombstones_mode(
            candidate.unwrap_or(&ops.data),
            &ops.issuer,
            candidate.is_some(),
        )?;
        if candidate.is_none() {
            install::check_accounts_mode(&ops.data, &ops.issuer, false)?;
        }
        if retired.contains(&ops.primary_account)
            || pending
                .keys()
                .any(|k| !live.contains(k) || retired.contains(k))
        {
            return Err(Failure::Isolation);
        }
        let registry = match ops.legacy_directory.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Ok(_) => true,
            _ => return Err(Failure::Permission),
        };
        if !registry && s.public_live_ms.is_some() {
            return Err(Failure::Isolation);
        }
        let (enrolled, holds): (Accounts, BTreeMap<Uuid, bool>) = if registry {
            if ops.legacy_directory
                != target::legacy_dir(&self.req.root, s.cut_id)?.join("legacy-directory.db")
            {
                return Err(Failure::Stale);
            }
            files::live_database(&ops.legacy_directory)?;
            node_db::query(
                &ops.legacy_directory,
                node_db::Query::Enrollment(ops.issuer.clone()),
                false,
            )?
        } else {
            Default::default()
        };
        let mut known = BTreeMap::new();
        for (id, key) in s.accounts.iter().chain(&enrolled) {
            if *id == s.wid
                || *id == s.edge
                || key == &ops.primary_account
                || !valid_hash(key)
                || s.accounts.get(id).is_some_and(|old| old != key)
                || known.insert(key.clone(), *id).is_some()
                || !live.contains(key) && !retired.contains(key)
            {
                return Err(Failure::Isolation);
            }
        }
        for (id, held) in &holds {
            let key = s
                .accounts
                .get(id)
                .or_else(|| enrolled.get(id))
                .ok_or(Failure::Isolation)?;
            if *held && !pending.contains_key(key) && !retired.contains(key) {
                return Err(Failure::Isolation);
            }
        }
        let mut files = BTreeMap::new();
        let mut unused = BTreeSet::new();
        let mut active = BTreeMap::new();
        let mut owners = BTreeSet::new();
        let armed = files::armed(&self.dir.join(format!("armed-{}.json", s.epoch())))?;
        for key in live {
            if retired.contains(&key) {
                // Only the verified publication may still have to move the original.
                if candidate.is_none() {
                    return Err(Failure::Isolation);
                }
                continue;
            }
            files.insert(key.clone(), workspace_files(&root.join(&key))?);
            let wid = known.get(&key);
            // A sealed directory cannot gain an unregistered user while ordinary
            // Node is stopped, even if the entire registry has disappeared.
            let unregistered = !armed && wid.is_none() && s.prepared_accounts.is_some();
            if pending.contains_key(&key) {
                if unregistered {
                    return Err(Failure::Isolation);
                }
                continue;
            }
            let registration = wid
                .copied()
                .filter(|id| enrolled.contains_key(id))
                .map(|id| (id, armed));
            let owner = accounts::registered_identity(
                &root.join(&key),
                &ops.issuer,
                &key,
                ops.uid,
                false,
                registration,
            )?;
            if let Some(public) = owner {
                if unregistered
                    || !owners.insert(public.clone())
                    || wid.is_some_and(|id| enrolled.contains_key(id) && id.to_string() != public)
                {
                    return Err(Failure::Isolation);
                }
                active.insert(key, public);
            } else {
                if wid.is_some_and(|id| s.accounts.contains_key(id)) {
                    return Err(Failure::Isolation);
                }
                unused.insert(key);
            }
        }
        Ok(Inventory {
            cut: s.cut_id,
            epoch: s.epoch(),
            rollback: s.rollback_id.ok_or(Failure::Stale)?,
            attempt: s.attempt,
            candidate: s.candidate.clone(),
            roster: s.accounts_sha256.clone(),
            enrolled,
            holds,
            registry,
            files,
            active,
            pending,
            unused,
            retired,
        })
    }

    pub(super) fn pin_inventory(&self, candidate: Option<&Path>) -> Result<Inventory> {
        let observed = self.inventory(candidate)?;
        let file = self.dir.join(format!(
            "return-inventory-{}-{}.json",
            observed.epoch,
            observed.attempt.unwrap_or(observed.rollback)
        ));
        if files::armed(&file)? {
            let prior: Inventory = files::json(&file)?;
            if prior != observed {
                return Err(Failure::Stale);
            }
        } else {
            files::save(&file, &observed)?;
        }
        Ok(observed)
    }
}
