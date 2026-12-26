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
fn integrity(file: &Path) -> Result<()> {
    private(file, false)?;
    let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| Failure::Restore)?;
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
    create(dst)?;
    {
        let from = Connection::open_with_flags(src, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|_| Failure::Backup)?;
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
#[derive(Debug, Clone, Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct RuntimeStamp {
    size: u64,
    header: String,
    wal_size: u64,
    wal_hash: String,
}
fn hash_regular(path: &Path) -> Result<String> {
    use std::io::Read;
    let m = fs::symlink_metadata(path).map_err(|_| Failure::Backup)?;
    if !m.is_file() {
        return Err(Failure::Permission);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.nlink() != 1 {
            return Err(Failure::Permission);
        }
    }
    let mut o = OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW);
    }
    let mut f = o.open(path).map_err(|_| Failure::Backup)?;
    let mut h = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = [0; 65536];
    loop {
        let n = f.read(&mut buf).map_err(|_| Failure::Backup)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}
fn runtime_stamp(path: &Path) -> Result<RuntimeStamp> {
    use std::io::Read;
    private(path, false)?;
    let mut f = fs::File::open(path).map_err(|_| Failure::Backup)?;
    let size = f.metadata().map_err(|_| Failure::Backup)?.len();
    let mut buf = [0u8; 100];
    let n = f.read(&mut buf).map_err(|_| Failure::Backup)?;
    let header: String = buf[..n].iter().map(|b| format!("{b:02x}")).collect();
    let mut wal_os = path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal_path = PathBuf::from(wal_os);
    let (wal_size, wal_hash) = match fs::symlink_metadata(&wal_path) {
        Ok(m) => {
            if !m.is_file() {
                return Err(Failure::Permission);
            }
            let wsize = m.len();
            let whash = if wsize > 0 {
                hash_regular(&wal_path)?
            } else {
                String::new()
            };
            (wsize, whash)
        }
        Err(_) => (0, String::new()),
    };
    Ok(RuntimeStamp {
        size,
        header,
        wal_size,
        wal_hash,
    })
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
    #[serde(default)]
    runtime_stamp: Option<RuntimeStamp>,
}
impl Inventory {
    pub fn count(&self, s: &State) -> Result<u64> {
        Ok(self.sources(s, true)?.len() as u64)
    }
    fn sources(&self, s: &State, full: bool) -> Result<BTreeMap<String, &PathBuf>> {
        if self.accounts.is_empty()
            || [s.wid, s.edge, Uuid::nil()]
                .iter()
                .any(|id| self.accounts.contains_key(id))
        {
            return Err(Failure::Isolation);
        }
        let mut src = BTreeMap::from([
            ("core.db".into(), &self.main),
            ("runtime.db".into(), &self.runtime),
        ]);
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
            .map(|p| fs::canonicalize(p).map_err(|_| Failure::Permission))
            .collect::<Result<_>>()?;
        if distinct.len() != src.len() {
            return Err(Failure::Isolation);
        }
        Ok(src)
    }
    pub fn snapshot(&self, dir: &Path, s: &State, kind: &str) -> Result<String> {
        let full = kind == "backup";
        let dest = dir.join(kind);
        let mut sources = self.sources(s, full)?;
        if kind == "public" {
            // Confirm live runtime.db remained untouched since FencePrimary/SnapshotPrimary
            // before reusing primary/runtime.db across the public write-pause window.
            let primary_dir = dir.join("primary");
            let primary_manifest = verify(&primary_dir, s, "primary")?;
            let live_stamp = runtime_stamp(&self.runtime)?;
            if primary_manifest.runtime_stamp.as_ref() != Some(&live_stamp) {
                return Err(Failure::SingleWriter);
            }
            sources.remove("runtime.db");
        }
        if !dest.exists() {
            let stage = Temporary::dir(dir)?;
            let tmp = stage.path();
            let mut entries = BTreeMap::new();
            let mut sizes = BTreeMap::new();
            for (id, path) in &sources {
                let target = tmp.join(id);
                if id.ends_with(".db") {
                    sqlite(path, &target)?
                } else {
                    copy(path, &target)?
                }
                entries.insert(id.clone(), hash(&target)?);
                sizes.insert(
                    id.clone(),
                    target.metadata().map_err(|_| Failure::Backup)?.len(),
                );
            }
            let stamp = (kind == "primary")
                .then(|| runtime_stamp(&self.runtime))
                .transpose()?;
            let manifest = Manifest {
                cut: s.cut_id,
                epoch: s.cut_epoch,
                release: s.release.clone(),
                kind: kind.to_owned(),
                entries,
                sizes,
                runtime_stamp: stamp,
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
pub fn source_hash(base: &Path, s: &State, public: bool) -> Result<String> {
    let (kind, expected) = if public {
        ("public", &s.public)
    } else {
        ("primary", &s.primary)
    };
    let dir = base.join(kind);
    let path = dir.join("manifest.json");
    if Some(hash(&path)?) != *expected {
        return Err(Failure::Import);
    }
    let m: Manifest = json(&path)?;
    if m.kind != kind
        || m.cut != s.cut_id
        || m.epoch != s.cut_epoch
        || m.release != s.release
        || m.entries.len() != if public { 1 } else { 2 }
    {
        return Err(Failure::Import);
    }
    let mut combined = Vec::new();
    for name in ["core.db", "runtime.db"].into_iter().take(m.entries.len()) {
        let hex = m
            .entries
            .get(name)
            .filter(|v| valid_hash(v))
            .ok_or(Failure::Import)?;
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
    let kind = if drill { "backup" } else { "public" };
    let source = dir.join(kind);
    let mut manifest = verify(&source, s, kind)?;
    let expected = if drill { &s.backup_hash } else { &s.public };
    if Some(hash(&source.join("manifest.json"))?) != *expected {
        return Err(Failure::Restore);
    }
    // The runtime was fenced with the primary before the public pause.
    let runtime = dir.join("primary/runtime.db");
    if !drill {
        let primary = dir.join("primary");
        if Some(hash(&primary.join("manifest.json"))?) != s.primary {
            return Err(Failure::Restore);
        }
        let p = verify(&primary, s, "primary")?;
        manifest.entries.insert(
            "runtime.db".into(),
            p.entries.get("runtime.db").ok_or(Failure::Restore)?.clone(),
        );
    }
    let dst = dir.join(if drill {
        "restored".into()
    } else {
        s.rollback_id.ok_or(Failure::Stale)?.to_string()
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
        if !drill && !matches!(id.as_str(), "core.db" | "runtime.db") {
            return Err(Failure::Restore);
        }
        let file = tmp.join(id);
        let input = if !drill && id == "runtime.db" {
            runtime.clone()
        } else {
            source.join(id)
        };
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
