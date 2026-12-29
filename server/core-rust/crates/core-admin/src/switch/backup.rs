pub mod wecom;
use super::*;
use files::*;
use rusqlite::{Connection, OpenFlags, backup::Backup};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    pub main: PathBuf,
    pub runtime: PathBuf,
    pub forget_journal: PathBuf,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub accounts: BTreeMap<Uuid, PathBuf>,
    /// Runtime companions of legacy workspaces, plus other explicitly
    /// inventoried SQLite stores (node ledgers, the N directory, etc.).
    pub databases: BTreeMap<String, PathBuf>,
    /// Explicitly enumerated config, object version inventory, deletion
    /// intents and protected control files. Never traverse a data root.
    pub files: BTreeMap<String, PathBuf>,
    pub budget: Budget,
}
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    pub pg: u64,
    pub wal: u64,
    pub staging: u64,
    pub backups: u64,
    pub restore: u64,
    pub growth: u64,
}
impl Budget {
    pub fn check(&self, total: u64, free: u64) -> Result<u64> {
        let mut required = (10 * 1024u64.pow(3)).max(total.div_ceil(100).saturating_mul(15));
        for n in [
            self.pg,
            self.wal,
            self.staging,
            self.backups,
            self.restore,
            self.growth,
        ] {
            if n == 0 {
                return Err(Failure::Disk);
            }
            required = required.checked_add(n).ok_or(Failure::Disk)?;
        }
        if free > total || free < required {
            return Err(Failure::Disk);
        }
        Ok(required)
    }
}
pub fn space(root: &Path) -> Result<(u64, u64)> {
    let out = std::process::Command::new("/bin/df")
        .arg("-Pk")
        .arg(root)
        .env_clear()
        .env("LC_ALL", "C")
        .output()
        .map_err(|_| Failure::Disk)?;
    if !out.status.success() {
        return Err(Failure::Disk);
    }
    let line = std::str::from_utf8(&out.stdout)
        .map_err(|_| Failure::Disk)?
        .lines()
        .nth(1)
        .ok_or(Failure::Disk)?;
    let bytes = |i| {
        line.split_whitespace()
            .nth(i)
            .and_then(|s| s.parse::<u64>().ok())
            .and_then(|b| b.checked_mul(1024))
            .ok_or(Failure::Disk)
    };
    Ok((bytes(1)?, bytes(3)?))
}
/// Called exclusively after the entire Node process group and all open
/// handles are gone. Do not silently take a stale main-file-only snapshot.
pub(crate) fn checkpoint(path: &Path) -> Result<()> {
    live_database(path)?;
    if !node_db::local(path)? {
        return node_db::delegated(path, node_db::Query::Checkpoint, None).map(|_| ());
    }
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    let wal = Path::new(&wal);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut side = path.as_os_str().to_owned();
        side.push(suffix);
        let side = Path::new(&side);
        if side.try_exists().map_err(|_| Failure::Backup)? {
            live_database(side)?;
        }
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| Failure::Backup)?;
    db.busy_timeout(Duration::ZERO)
        .map_err(|_| Failure::Backup)?;
    let (busy, pages, flushed): (i64, i64, i64) = db
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(|_| Failure::Backup)?;
    db.close().map_err(|_| Failure::Backup)?;
    if busy != 0
        || pages != flushed
        || pages > 0
        || wal.try_exists().map_err(|_| Failure::Backup)?
            && wal.metadata().map_err(|_| Failure::Backup)?.len() != 0
    {
        return Err(Failure::SingleWriter);
    }
    Ok(())
}
fn integrity(file: &Path) -> Result<()> {
    private(file, false)?;
    let db = node_db::immutable(file)?;
    let ok: String = db
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(|_| Failure::Restore)?;
    let broken: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_check)",
            [],
            |r| r.get(0),
        )
        .map_err(|_| Failure::Restore)?;
    if ok != "ok" || broken {
        return Err(Failure::Restore);
    }
    Ok(())
}
pub fn sqlite(src: &Path, dst: &Path) -> Result<()> {
    private(src, false)?;
    copy_database(src, dst, false)
}
pub(crate) fn copy_database(src: &Path, dst: &Path, closed: bool) -> Result<()> {
    if !closed && !node_db::local(src)? {
        node_db::delegated(src, node_db::Query::Copy, Some(dst))?;
        return integrity(dst);
    }
    create(dst)?;
    {
        let from = if closed {
            node_db::immutable(src)?
        } else {
            node_db::online(src)?
        };
        from.busy_timeout(Duration::from_secs(2))
            .map_err(|_| Failure::Backup)?;
        let mut to = Connection::open_with_flags(dst, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(|_| Failure::Backup)?;
        to.execute_batch("PRAGMA synchronous=FULL; PRAGMA fullfsync=ON;")
            .map_err(|_| Failure::Backup)?;
        let backup = Backup::new(&from, &mut to).map_err(|_| Failure::Backup)?;
        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            if Instant::now() > deadline {
                return Err(Failure::Backup);
            }
            use rusqlite::backup::StepResult;
            match backup.step(512) {
                Ok(StepResult::Done) => break,
                Ok(StepResult::More) => continue,
                Ok(StepResult::Busy | StepResult::Locked) => (),
                Err(e)
                    if matches!(
                        e.sqlite_error_code(),
                        Some(
                            rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                        )
                    ) => {}
                _ => return Err(Failure::Backup),
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        drop(backup);
        // Normalize WAL-mode copies to DELETE so read-only integrity checks never
        // leave -shm/-wal sidecars inside backup or restored directories.
        to.execute_batch("PRAGMA journal_mode=DELETE;")
            .map_err(|_| Failure::Backup)?;
    }
    OpenOptions::new()
        .write(true)
        .open(dst)
        .and_then(|f| full_sync(&f))
        .map_err(|_| Failure::Backup)?;
    integrity(dst)
}
#[derive(Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Manifest {
    cut: Uuid,
    epoch: u64,
    release: String,
    kind: String,
    entries: BTreeMap<String, String>,
    sizes: BTreeMap<String, u64>,
}
impl Inventory {
    pub(crate) fn for_accounts(&self, accounts: &Accounts) -> Result<Self> {
        let base = self
            .main
            .parent()
            .ok_or(Failure::InvalidConfig)?
            .join("account-workspaces");
        let mut inv = self.clone();
        inv.accounts.clear();
        inv.databases.retain(|_, file| !file.starts_with(&base));
        for (id, key) in accounts {
            if !valid_hash(key) {
                return Err(Failure::Account(*id));
            }
            inv.accounts.insert(*id, base.join(key).join("core.db"));
            if inv
                .databases
                .insert(
                    format!("runtime_{}", id.simple()),
                    base.join(key).join("runtime.db"),
                )
                .is_some()
            {
                return Err(Failure::Isolation);
            }
        }
        Ok(inv)
    }

    fn additions(&self, s: &State) -> Result<BTreeMap<String, &PathBuf>> {
        let mut files = BTreeMap::new();
        for id in s.added().keys() {
            let runtime = format!("runtime_{}", id.simple());
            files.insert(
                format!("{id}.db"),
                self.accounts.get(id).ok_or(Failure::Account(*id))?,
            );
            files.insert(
                format!("db_{runtime}.db"),
                self.databases.get(&runtime).ok_or(Failure::Account(*id))?,
            );
        }
        Ok(files)
    }

    fn account_for(&self, path: &Path) -> Option<Uuid> {
        self.accounts.iter().find_map(|(id, db)| {
            (db == path
                || (path.file_name() == Some("runtime.db".as_ref())
                    && db.parent() == path.parent()))
            .then_some(*id)
        })
    }

    pub fn count(&self, s: &State) -> Result<u64> {
        Ok(self.sources(s, true)?.len() as u64)
    }
    fn sources(&self, s: &State, full: bool) -> Result<BTreeMap<String, &PathBuf>> {
        if [s.wid, s.edge, Uuid::nil()]
            .iter()
            .any(|id| self.accounts.contains_key(id))
        {
            return Err(Failure::Isolation);
        }
        let mut src = BTreeMap::from([
            ("core.db".into(), &self.main),
            ("runtime.db".into(), &self.runtime),
        ]);
        if self
            .forget_journal
            .try_exists()
            .map_err(|_| Failure::Backup)?
        {
            src.insert("forget-journal.json".into(), &self.forget_journal);
        }
        if full {
            for (id, path) in &self.accounts {
                src.insert(format!("{id}.db"), path);
            }
            for (name, path) in &self.databases {
                if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                {
                    return Err(Failure::InvalidConfig);
                }
                src.insert(format!("db_{name}.db"), path);
            }
            for name in [
                "configuration",
                "object_versions",
                "deletion_intents",
                "handoff",
                "protection",
            ] {
                if !self.files.contains_key(name) {
                    return Err(Failure::Backup);
                }
            }
            for (id, path) in &self.files {
                if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
                    return Err(Failure::InvalidConfig);
                }
                src.insert(format!("asset_{id}"), path);
            }
        }
        let distinct: BTreeSet<_> = src
            .values()
            .map(|p| {
                fs::canonicalize(p).map_err(|_| {
                    self.account_for(p)
                        .map_or(Failure::Permission, Failure::Account)
                })
            })
            .collect::<Result<_>>()?;
        if distinct.len() != src.len() {
            return Err(Failure::Isolation);
        }
        Ok(src)
    }
    pub fn snapshot(&self, dir: &Path, s: &State, kind: &str) -> Result<String> {
        let full = kind == "backup";
        let dest = dir.join(kind);
        if !matches!(kind, "backup" | "primary" | "additions") {
            return Err(Failure::Backup);
        }
        let sources = if kind == "additions" {
            self.additions(s)?
        } else {
            self.sources(s, full)?
        };
        if !dest.exists() {
            if kind == "primary" {
                checkpoint(&self.main)?;
                checkpoint(&self.runtime)?;
                for (id, db) in &self.accounts {
                    checkpoint(db).map_err(|_| Failure::Account(*id))?;
                }
                for db in self.databases.values() {
                    checkpoint(db)
                        .map_err(|reason| self.account_for(db).map_or(reason, Failure::Account))?;
                }
            }
            let stage = Temporary::dir(dir)?;
            let tmp = stage.path();
            let mut entries = BTreeMap::new();
            let mut sizes = BTreeMap::new();
            for (id, path) in &sources {
                let target = tmp.join(id);
                if id.ends_with(".db") {
                    if **path == self.main || **path == self.runtime {
                        live_database(path)?;
                        copy_database(path, &target, !full)?;
                    } else if let Some(id) = self.account_for(path) {
                        live_database(path)
                            .and_then(|()| copy_database(path, &target, !full))
                            .map_err(|_| Failure::Account(id))?;
                    } else {
                        sqlite(path, &target)?
                    }
                } else if id == "forget-journal.json" {
                    copy_live(path, &target)?;
                } else {
                    copy(path, &target)?
                }
                entries.insert(id.clone(), hash(&target)?);
                sizes.insert(
                    id.clone(),
                    target.metadata().map_err(|_| Failure::Backup)?.len(),
                );
            }
            let manifest = Manifest {
                cut: s.cut_id,
                epoch: s.cut_epoch,
                release: s.release.clone(),
                kind: kind.to_owned(),
                entries,
                sizes,
            };
            save(&tmp.join("manifest.json"), &manifest)?;
            fs::rename(tmp, &dest).map_err(|_| Failure::Disk)?;
            sync_dir(dir)?;
            return hash(&dest.join("manifest.json"));
        }
        let result = verify(&dest, s, kind)?;
        if result.entries.keys().ne(sources.keys()) {
            return Err(Failure::Backup);
        }
        hash(&dest.join("manifest.json"))
    }
}
pub(super) fn verify_additions(dir: &Path, s: &State) -> Result<()> {
    if !s.added().is_empty() {
        let path = dir.join("additions");
        let manifest = verify(&path, s, "additions")?;
        if Some(hash(&path.join("manifest.json"))?) != s.additions_hash
            || manifest.entries.len() != s.added().len() * 2
        {
            return Err(Failure::Backup);
        }
    }
    Ok(())
}
pub(crate) fn stopped_owner_source(base: &Path, s: &State) -> Result<PathBuf> {
    metadata(base, s, "primary", s.primary.as_deref())?;
    let dir = base.join("primary");
    let m: Manifest = json(&dir.join("manifest.json"))?;
    let path = dir.join("core.db");
    if m.entries.get("core.db") != Some(&hash(&path)?) {
        return Err(Failure::Backup);
    }
    Ok(path)
}

pub(super) fn metadata(base: &Path, s: &State, kind: &str, expected: Option<&str>) -> Result<()> {
    let dir = base.join(kind);
    let path = dir.join("manifest.json");
    if Some(hash(&path)?.as_str()) != expected {
        return Err(Failure::Backup);
    }
    let m: Manifest = json(&path)?;
    if m.cut != s.cut_id || m.epoch != s.cut_epoch || m.kind != kind || m.release != s.release {
        return Err(Failure::Stale);
    }
    for (key, size) in m.sizes {
        let file = dir.join(key);
        private(&file, false)?;
        if file.metadata().map_err(|_| Failure::Backup)?.len() != size {
            return Err(Failure::Backup);
        }
    }
    Ok(())
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct PublicInput {
    cut_id: Uuid,
    cut_epoch: u64,
    edge: Uuid,
    snapshot: String,
    identity: String,
    routes: String,
}
fn public_input(dir: &Path, s: &State) -> Result<PublicInput> {
    Ok(PublicInput {
        cut_id: s.cut_id,
        cut_epoch: s.cut_epoch,
        edge: s.edge,
        snapshot: s.primary.clone().ok_or(Failure::Import)?,
        identity: hash(&dir.join("edge-primary.sqlite"))?,
        routes: hash(&dir.join("edge-routes.sqlite"))?,
    })
}
pub(crate) fn bind_public(dir: &Path, s: &State) -> Result<()> {
    save(&dir.join("inputs.json"), &public_input(dir, s)?)
}
pub fn source_hash(base: &Path, s: &State, public: bool) -> Result<String> {
    let dir = base.join("primary");
    metadata(base, s, "primary", s.primary.as_deref())?;
    let m: Manifest = json(&dir.join("manifest.json"))?;
    let mut combined = Vec::new();
    let public_files = if public {
        let public = base.join("public");
        let pin: PublicInput = json(&public.join("inputs.json")).map_err(|_| Failure::Import)?;
        if pin != public_input(&public, s)? {
            return Err(Failure::Import);
        }
        Some(pin)
    } else {
        None
    };
    let names = if public {
        ["edge-primary.sqlite", "edge-routes.sqlite"]
    } else {
        ["core.db", "runtime.db"]
    };
    for name in names {
        let hex = if let Some(pin) = &public_files {
            if name == "edge-primary.sqlite" {
                pin.identity.clone()
            } else {
                pin.routes.clone()
            }
        } else {
            m.entries
                .get(name)
                .filter(|v| valid_hash(v))
                .ok_or(Failure::Import)?
                .clone()
        };
        for i in (0..64).step_by(2) {
            combined.push(u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| Failure::Import)?);
        }
    }
    Ok(digest(&combined))
}
fn verify(dir: &Path, s: &State, kind: &str) -> Result<Manifest> {
    private(dir, true)?;
    let manifest: Manifest = json(&dir.join("manifest.json"))?;
    if manifest.cut != s.cut_id
        || manifest.epoch != s.cut_epoch
        || manifest.release != s.release
        || manifest.kind != kind
        || manifest.entries.is_empty()
    {
        return Err(Failure::Stale);
    }
    for (name, sum) in &manifest.entries {
        if !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
            || name.starts_with('.')
            || hash(&dir.join(name))? != *sum
        {
            return Err(Failure::Backup);
        }
    }
    Ok(manifest)
}
/// Restore to a new private candidate. The only account databases selected
/// for actual return are the two frozen primary files. Never copy back N.
pub fn restore(dir: &Path, s: &State, drill: bool) -> Result<PathBuf> {
    let kind = if drill { "backup" } else { "primary" };
    let source = dir.join(kind);
    let manifest = verify(&source, s, kind)?;
    let expected = if drill { &s.backup_hash } else { &s.primary };
    if Some(hash(&source.join("manifest.json"))?) != *expected {
        return Err(Failure::Restore);
    }
    if !drill
        && (!manifest.entries.contains_key("core.db")
            || !manifest.entries.contains_key("runtime.db"))
    {
        return Err(Failure::Restore);
    }
    let dst = dir.join(if drill {
        "restored".into()
    } else {
        s.attempt.ok_or(Failure::Stale)?.to_string()
    });
    if dst.exists() {
        private(&dst, true)?;
        for (name, sum) in &manifest.entries {
            let copy = dst.join(name);
            if hash(&copy)? != *sum {
                return Err(Failure::Restore);
            }
            if name.ends_with(".db") {
                integrity(&copy)?;
            }
        }
        return Ok(dst);
    }
    let stage = Temporary::dir(dir)?;
    let tmp = stage.path();
    for id in manifest.entries.keys() {
        if !drill
            && !matches!(
                id.as_str(),
                "core.db" | "runtime.db" | "forget-journal.json"
            )
        {
            return Err(Failure::Restore);
        }
        let file = tmp.join(id);
        let input = source.join(id);
        copy(&input, &file)?;
        if id.ends_with(".db") {
            integrity(&file)?;
        }
    }
    sync_dir(tmp)?;
    fs::rename(tmp, &dst).map_err(|_| Failure::Disk)?;
    sync_dir(dir)?;
    Ok(dst)
}
