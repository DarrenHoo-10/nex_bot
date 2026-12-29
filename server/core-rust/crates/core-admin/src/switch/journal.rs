use super::*;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::fs::{File, OpenOptions};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ChainRow {
    pub n: i64,
    pub body: String,
    pub checksum: String,
}

pub struct Journal {
    db: Connection,
    _lock: File,
    tip: String,
    root: std::path::PathBuf,
}
const START: &str = "first-cut/v1";
fn open(path: &Path, write: bool) -> Result<Connection> {
    let flags = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(path, flags).map_err(|_| Failure::Journal)?;
    db.busy_timeout(std::time::Duration::from_secs(2))
        .map_err(|_| Failure::Journal)?;
    let settings = if write {
        "PRAGMA synchronous=FULL; PRAGMA fullfsync=ON; PRAGMA journal_mode=DELETE;"
    } else {
        "PRAGMA query_only=ON;"
    };
    db.execute_batch(settings).map_err(|_| Failure::Journal)?;
    Ok(db)
}
// Older histories remain readable for rollback. Missing times cannot be
// reconstructed from a retry, an outage budget or an importer receipt.
fn check_transition(prev: Option<&State>, s: &State, writing: bool) -> Result<()> {
    check_window(prev, s, writing)?;
    if let Some(old) = prev.filter(|old| old.directory_frozen_ms.is_some()) {
        if old.cut_id != s.cut_id {
            return if new_cut(old, s) {
                Ok(())
            } else {
                Err(Failure::Journal)
            };
        }
        if old.cut_epoch != s.cut_epoch || old.directory_frozen_ms != s.directory_frozen_ms {
            return Err(Failure::Journal);
        }
    } else if let Some(at) = s.directory_frozen_ms {
        let old = prev.ok_or(Failure::Journal)?;
        if old.next != Step::StopNode
            || !old.pending
            || old.rollback_id.is_some()
            || s.next != Step::Snapshot
            || s.phase != Phase::Stopped
            || s.pending
            || s.rollback_id.is_some()
            || (old.cut_id, old.cut_epoch, old.boot, old.stopped_ms)
                != (s.cut_id, s.cut_epoch, s.boot, s.stopped_ms)
            || !s.stopped_ms.is_some_and(|start| start > 0 && at >= start)
            || writing && s.directory_at().is_err()
        {
            return Err(Failure::Journal);
        }
    } else if writing
        && prev.is_some_and(|old| old.next == Step::StopNode && old.pending)
        && s.next == Step::Snapshot
    {
        return Err(Failure::Journal);
    }
    Ok(())
}

fn new_cut(old: &State, s: &State) -> bool {
    old.rollback_id.is_some()
        && old.next == Step::Complete
        && !old.pending
        && old.cut_epoch.checked_add(2) == Some(s.cut_epoch)
        && s.next == Step::Backup
        && !s.pending
        && s.rollback_id.is_none()
        && s.probe_window.is_none()
        && s.directory_frozen_ms.is_none()
}

fn check_window(prev: Option<&State>, s: &State, writing: bool) -> Result<()> {
    let opening = s.next == Step::StartPublic && s.pending;
    let prior = prev.filter(|old| old.probe_window.is_some());
    if let Some(old) = prior {
        if s.cut_id != old.cut_id {
            return if new_cut(old, s) {
                Ok(())
            } else {
                Err(Failure::Journal)
            };
        }
        if s.probe_window != old.probe_window
            || old.rollback_id.is_some() && (s.rollback_id != old.rollback_id || s.boot != old.boot)
        {
            return Err(Failure::Journal);
        }
    }
    let Some(w) = s.probe_window else {
        return if writing && opening {
            Err(Failure::Journal)
        } else {
            Ok(())
        };
    };
    if w.cut_id != s.cut_id
        || w.cut_id.is_nil()
        || w.cut_epoch != s.cut_epoch
        || w.cut_epoch == 0
        || w.boot.is_nil()
        || s.boot.is_nil()
        || (s.rollback_id.is_none() && w.boot != s.boot)
        || (s.rollback_id.is_some() && w.boot == s.boot)
        || w.opened_ms <= 0
        || !(1..=ProbeWindow::MAX_MS).contains(&w.probe_deadline_ms.saturating_sub(w.opened_ms))
    {
        return Err(Failure::Journal);
    }
    if prior.is_none() {
        let old = prev.ok_or(Failure::Journal)?;
        if !opening
            || (writing && w.host_boot.is_none_or(|host| host.is_nil()))
            || s.rollback_id.is_some()
            || old.rollback_id.is_some()
            || old.next != Step::StartPublic
            || old.pending
            || (old.cut_id, old.cut_epoch, old.boot) != (w.cut_id, w.cut_epoch, w.boot)
            || (writing && w.opened_ms > now())
        {
            return Err(Failure::Journal);
        }
    }
    Ok(())
}

pub(crate) fn verify_chain(rows: &[ChainRow], expected_tip: &str) -> Result<(State, Vec<State>)> {
    if rows.is_empty() {
        return Err(Failure::Journal);
    }
    let mut tip = START.to_owned();
    let mut states = Vec::with_capacity(rows.len());
    for (expected, row) in (1i64..).zip(rows.iter()) {
        if row.n != expected || digest(format!("{tip}\n{}", row.body).as_bytes()) != row.checksum {
            return Err(Failure::Journal);
        }
        let parsed: State = serde_json::from_str(&row.body).map_err(|_| Failure::Journal)?;
        parsed.check_roster().map_err(|_| Failure::Journal)?;
        check_transition(states.last(), &parsed, false)?;
        states.push(parsed);
        tip = row.checksum.clone();
    }
    if tip != expected_tip {
        return Err(Failure::Journal);
    }
    let final_state = states.last().cloned().ok_or(Failure::Journal)?;
    Ok((final_state, states))
}
fn load_chain(db: &Connection) -> Result<(State, String, Vec<ChainRow>)> {
    let mut stmt = db
        .prepare("SELECT n,body,checksum FROM changes ORDER BY n")
        .map_err(|_| Failure::Journal)?;
    let mut rows = stmt.query([]).map_err(|_| Failure::Journal)?;
    let mut tip = START.to_owned();
    let mut state = None;
    let mut chain = Vec::new();
    let mut expected = 1i64;
    while let Some(row) = rows.next().map_err(|_| Failure::Journal)? {
        let n: i64 = row.get(0).map_err(|_| Failure::Journal)?;
        let body: String = row.get(1).map_err(|_| Failure::Journal)?;
        let hash: String = row.get(2).map_err(|_| Failure::Journal)?;
        if n != expected || digest(format!("{tip}\n{body}").as_bytes()) != hash {
            return Err(Failure::Journal);
        }
        let parsed = serde_json::from_str(&body).map_err(|_| Failure::Journal)?;
        check_transition(state.as_ref(), &parsed, false)?;
        state = Some(parsed);
        chain.push(ChainRow {
            n,
            body,
            checksum: hash.clone(),
        });
        tip = hash;
        expected += 1;
    }
    let state: State = state.ok_or(Failure::Journal)?;
    state.check_roster().map_err(|_| Failure::Journal)?;
    Ok((state, tip, chain))
}
fn load(db: &Connection) -> Result<(State, String)> {
    let (state, tip, _) = load_chain(db)?;
    Ok((state, tip))
}
fn open_private(path: &Path, allow_create: bool) -> Result<File> {
    if allow_create {
        let mut create = OpenOptions::new();
        create.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            create.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        match create.open(path) {
            Ok(file) => return Ok(file),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(Failure::Journal),
        }
    }
    files::private(path, false)?;
    let mut existing = OpenOptions::new();
    existing.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        existing.custom_flags(libc::O_NOFOLLOW);
    }
    existing.open(path).map_err(|_| Failure::Journal)
}
fn same_initial(existing: &State, incoming: &State) -> Result<bool> {
    let mut normalized = incoming.clone();
    normalized.cut_id = existing.cut_id;
    normalized.started = existing.started;
    normalized.boot = existing.boot;
    let left = serde_json::to_value(existing).map_err(|_| Failure::Journal)?;
    let right = serde_json::to_value(&normalized).map_err(|_| Failure::Journal)?;
    Ok(left == right)
}
impl Journal {
    fn locked(root: &Path, create: bool) -> Result<Self> {
        let path = root.join("handoff.db");
        let lock = root.join("switch.lock");
        if !create {
            files::private(&path, false)?;
        }
        let file = open_private(&lock, create)?;
        file.try_lock().map_err(|_| Failure::Locked)?;
        if create {
            drop(open_private(&path, true)?);
        }
        let db = open(&path, true)?;
        Ok(Self {
            db,
            _lock: file,
            tip: START.to_owned(),
            root: root.to_owned(),
        })
    }
    pub(super) fn root(&self) -> &Path {
        &self.root
    }
    pub(super) fn state(&self) -> Result<State> {
        load(&self.db).map(|p| p.0)
    }
    pub fn init(root: &Path, s: &State) -> Result<Self> {
        let mut j = Self::locked(root, true)?;
        let foreign: bool =
            j.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE tbl_name <> 'changes')",
                [],
                |r| r.get(0),
            )
            .map_err(|_| Failure::Journal)?;
        if foreign {
            return Err(Failure::Journal);
        }
        j.db.execute_batch("CREATE TABLE IF NOT EXISTS changes(n INTEGER PRIMARY KEY,body TEXT NOT NULL,checksum TEXT NOT NULL UNIQUE) STRICT;")
            .map_err(|_| Failure::Journal)?;
        let rows: i64 =
            j.db.query_row("SELECT count(*) FROM changes", [], |r| r.get(0))
                .map_err(|_| Failure::Journal)?;
        if rows == 0 {
            j.append(s)?;
        } else {
            let (existing, tip, chain) = load_chain(&j.db)?;
            if chain.len() != 1 || !same_initial(&existing, s)? {
                return Err(Failure::Stale);
            }
            j.tip = tip;
        }
        files::sync_dir(root).map_err(|_| Failure::Journal)?;
        Ok(j)
    }
    pub fn read(root: &Path) -> Result<State> {
        files::private(&root.join("handoff.db"), false)?;
        load(&open(&root.join("handoff.db"), false)?).map(|p| p.0)
    }
    pub fn export_chain(root: &Path) -> Result<(State, String, Vec<ChainRow>)> {
        files::private(&root.join("handoff.db"), false)?;
        load_chain(&open(&root.join("handoff.db"), false)?)
    }
    pub fn resume(root: &Path) -> Result<(Self, State)> {
        let mut j = Self::locked(root, false)?;
        let (s, tip) = load(&j.db)?;
        j.tip = tip;
        Ok((j, s))
    }
    pub fn append(&mut self, state: &State) -> Result<()> {
        #[cfg(test)]
        drill::point();
        let data = serde_json::to_string(state).map_err(|_| Failure::Journal)?;
        let hash = digest(format!("{}\n{data}", self.tip).as_bytes());
        let tx = self.db.transaction().map_err(|_| Failure::Journal)?;
        let last: Option<(String, String)> = tx
            .query_row(
                "SELECT checksum,body FROM changes ORDER BY n DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|_| Failure::Journal)?;
        if last.as_ref().map(|r| r.0.as_str()).unwrap_or(START) != self.tip {
            return Err(Failure::Stale);
        }
        let prev = last
            .map(|(_, body)| serde_json::from_str(&body))
            .transpose()
            .map_err(|_| Failure::Journal)?;
        check_transition(prev.as_ref(), state, true)?;
        if state.next == Step::StartPublic
            && state.pending
            && prev.as_ref().is_some_and(|s| s.probe_window.is_none())
        {
            window::reserve(&self.root, state)?;
        }
        tx.execute(
            "INSERT INTO changes(body,checksum) VALUES(?1,?2)",
            params![data, hash],
        )
        .map_err(|_| Failure::Journal)?;
        tx.commit().map_err(|_| Failure::Journal)?;
        self.tip = hash;
        #[cfg(test)]
        drill::point();
        Ok(())
    }
}
