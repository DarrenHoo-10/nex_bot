//! Reopen both reports and the candidate in the controller. No boolean hook
//! result, including a successful process exit, authorizes publication.
use super::*;
use rusqlite::{Connection, OpenFlags};
use std::{collections::BTreeMap, fs};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Candidate {
    pub core: String,
    pub runtime: String,
    pub forget: Option<String>,
    pub intents: BTreeMap<String, String>,
}
impl Candidate {
    pub fn measure(path: &Path) -> Result<Self> {
        let journal = path.join("forget-journal.json");
        let mut intents = BTreeMap::new();
        let markers = path.join("deleted-workspaces");
        if markers.try_exists().map_err(|_| Failure::Restore)? {
            files::private(&markers, true)?;
            for entry in fs::read_dir(markers).map_err(|_| Failure::Restore)? {
                let path = entry.map_err(|_| Failure::Restore)?.path();
                let name = path
                    .file_name()
                    .and_then(|v| v.to_str())
                    .ok_or(Failure::Restore)?;
                if !name.strip_suffix(".json").is_some_and(valid_hash) {
                    return Err(Failure::Restore);
                }
                intents.insert(name.to_owned(), files::hash(&path)?);
            }
        }
        Ok(Self {
            core: files::hash(&path.join("core.db"))?,
            runtime: files::hash(&path.join("runtime.db"))?,
            forget: journal
                .try_exists()
                .map_err(|_| Failure::Restore)?
                .then(|| files::hash(&journal))
                .transpose()?,
            intents,
        })
    }
    pub fn installed(&self, path: &Path) -> Result<Self> {
        let journal = path.join("forget-journal.json");
        let mut intents = BTreeMap::new();
        for id in self.intents.keys() {
            intents.insert(
                id.clone(),
                files::live_hash(&path.join("deleted-workspaces").join(id))?,
            );
        }
        let actual = Self {
            core: files::live_hash(&path.join("core.db"))?,
            runtime: files::live_hash(&path.join("runtime.db"))?,
            forget: journal
                .try_exists()
                .map_err(|_| Failure::Restore)?
                .then(|| files::live_hash(&journal))
                .transpose()?,
            intents,
        };
        if *self != actual {
            return Err(Failure::Restore);
        }
        Ok(actual)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Inputs {
    cut_id: Uuid,
    cut_epoch: u64,
    rollback_id: Uuid,
    epoch: u64,
    attempt: Uuid,
    emergency: bool,
    offline: bool,
    supplement_sha256: Option<String>,
    protection: [Option<String>; 2],
    frozen_ms: Option<i64>,
    pg_system_id: String,
}
pub fn inputs(
    s: &State,
    dirs: &ProtectionDirs,
    seals: Option<&postgres::ScopedSeals>,
) -> Result<Inputs> {
    let mut sums = [None, None];
    for (i, scope) in [None, Some(s.wid)].into_iter().enumerate() {
        let path = dirs.path(s.cut_id, scope);
        if path.try_exists().map_err(|_| Failure::Ledger)? {
            sums[i] = Some(files::hash(&path)?);
        }
    }
    match protections::read(dirs, s) {
        Ok(records) => {
            if let Some(seals) = seals {
                for (scope, ids) in [(None, &seals.edge), (Some(s.wid), &seals.workspace)] {
                    let present: BTreeSet<_> = records
                        .iter()
                        .filter(|r| r.action.edge() == scope.is_none())
                        .map(|r| (&r.event_id, r.operation_id.as_ref()))
                        .collect();
                    if ids
                        .iter()
                        .any(|(event, op)| !present.contains(&(event, Some(op))))
                    {
                        return Err(Failure::Ledger);
                    }
                }
            }
        }
        Err(Failure::Ledger) if s.emergency || !s.pg_offline => (),
        Err(Failure::Ledger) => return Err(Failure::ProtectionUnavailable),
        Err(e) => return Err(e),
    }
    Ok(Inputs {
        cut_id: s.cut_id,
        cut_epoch: s.cut_epoch,
        rollback_id: s.rollback_id.ok_or(Failure::Stale)?,
        epoch: s.epoch(),
        attempt: s.attempt.ok_or(Failure::Stale)?,
        emergency: s.emergency,
        offline: s.pg_offline,
        supplement_sha256: s.supplement.as_ref().map(|e| e.sha256.clone()),
        protection: sums,
        frozen_ms: s.frozen_ms,
        pg_system_id: s.pg_system_id.ok_or(Failure::Stale)?.to_string(),
    })
}
pub fn check_export(root: &Path, s: &State, item: &Supplement) -> Result<()> {
    item.check(s)?;
    let file = root
        .join(format!("{}-{}", s.cut_id, s.cut_epoch))
        .join(format!("{}-{}.enc", item.captured_ms, item.sha256));
    if files::hash(&file).map_err(|_| Failure::ProtectionUnavailable)? != item.sha256 {
        return Err(Failure::ProtectionUnavailable);
    }
    Ok(())
}
pub const CHECKS: &[&str] = &[
    "deletions",
    "revocations",
    "forgotten",
    "tasks",
    "tools",
    "outbox",
    "dispatch",
    "delegations",
    "wakeups",
    "routines",
    "jobs",
    "foreign_keys",
    "integrity",
    "login",
    "decryption",
    "sync",
    "privacy",
];
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub kind: String,
    pub ok: bool,
    pub input: Inputs,
    pub files: Candidate,
    pub violations: BTreeMap<String, u64>,
    pub cursor_base: i64,
    pub privacy_base: i64,
    pub cursor: i64,
    pub privacy: i64,
}
pub fn reports_hash(dir: &Path) -> Result<String> {
    let sums = [
        files::hash(&dir.join("report.json"))?,
        files::hash(&dir.join("verify.json"))?,
    ];
    Ok(digest(sums.concat().as_bytes()))
}
fn sync(core: &Path) -> Result<(i64, i64)> {
    let db = Connection::open_with_flags(
        core,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| Failure::Restore)?;
    db.query_row("SELECT (SELECT coalesce(max(seq),0) FROM sync_events),privacy_epoch FROM sync_state WHERE id=1",[],|r|Ok((r.get(0)?,r.get(1)?))).map_err(|_|Failure::Restore)
}
pub fn verify(dir: &Path, input: &Inputs) -> Result<(Candidate, String)> {
    let candidate = Candidate::measure(dir)?;
    let source = dir
        .parent()
        .ok_or(Failure::Restore)?
        .join("primary/core.db");
    let (old_cursor, old_epoch) = sync(&source)?;
    let core = dir.join("core.db");
    let (cursor, privacy) = sync(&core)?;
    let db = Connection::open_with_flags(
        &core,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| Failure::Restore)?;
    let reset:bool=db.query_row("SELECT count(*)=1 AND min(seq)=(SELECT seq FROM sqlite_sequence WHERE name='sync_events') FROM sync_events",[],|r|r.get(0)).map_err(|_|Failure::Restore)?;
    if !reset || cursor > 9_007_199_254_740_991 || privacy > 9_007_199_254_740_991 {
        return Err(Failure::Ledger);
    }
    for (name, kind) in [("report.json", "sanitize"), ("verify.json", "verify")] {
        let r: Report = files::json(&dir.join(name)).map_err(|_| Failure::Ledger)?;
        if r.kind != kind
            || !r.ok
            || r.input != *input
            || r.files != candidate
            || CHECKS.iter().any(|k| r.violations.get(*k) != Some(&0))
            || r.violations.values().any(|v| *v != 0)
            || r.cursor_base < old_cursor
            || r.privacy_base < old_epoch
            || r.cursor_base.checked_add(1_000_000_000) != Some(cursor)
            || r.privacy_base.checked_add(1_000_000) != Some(privacy)
            || (r.cursor, r.privacy) != (cursor, privacy)
        {
            return Err(Failure::Ledger);
        }
    }
    for name in ["core.db", "runtime.db"] {
        crate::site::install::check_db(&dir.join(name))?;
    }
    Ok((candidate, reports_hash(dir)?))
}
