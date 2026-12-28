//! Preflight all leaves before creating the first. Existing paths are
//! immutable input to the plan, even if a previous install was interrupted.
use super::*;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::{fs::OpenOptions, io::Read};

pub(super) fn parents(path: &Path) -> Result<()> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("invalid absolute path".into());
    }
    for p in path.ancestors() {
        match fs::symlink_metadata(p) {
            Ok(m) if m.is_symlink() => return Err("linked path".into()),
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err("path metadata".into());
            }
            _ => {}
        }
    }
    Ok(())
}
pub(super) fn check_node(path: &Path, dir: bool, user: u32, mode: u32) -> Result<()> {
    parents(path)?;
    let m = fs::symlink_metadata(path).map_err(|_| "required path missing")?;
    check_metadata(&m, dir, user, mode)
}
fn check_metadata(m: &fs::Metadata, dir: bool, user: u32, mode: u32) -> Result<()> {
    if (dir && !m.is_dir()) || (!dir && !m.is_file()) {
        return Err("unexpected file type".into());
    }
    #[cfg(unix)]
    if !allowed(dir, user, mode, m.uid(), m.mode(), m.nlink()) {
        return Err("owner, permissions or link count".into());
    }
    #[cfg(not(unix))]
    let _ = (user, mode);
    Ok(())
}
#[cfg(any(unix, test))]
fn allowed(dir: bool, user: u32, mode: u32, owner: u32, actual: u32, links: u64) -> bool {
    user == owner
        && (dir || links == 1)
        && if mode == 0 {
            actual & 0o022 == 0
        } else {
            actual & 0o7777 == mode
        }
}

#[test]
fn supply_posix_permissions_require_exact_owner_mode_and_single_link() {
    assert!(allowed(false, 71, 0o600, 71, 0o100600, 1));
    for (owner, mode, links) in [
        (72, 0o600, 1),
        (71, 0o640, 1),
        (71, 0o400, 1),
        (71, 0o4600, 1),
        (71, 0o600, 2),
    ] {
        assert!(!allowed(false, 71, 0o600, owner, mode, links));
    }
    assert!(allowed(false, ROOT, 0, ROOT, 0o644, 1));
    assert!(!allowed(false, ROOT, 0, ROOT, 0o664, 1));
    assert!(!allowed(true, ROOT, 0, 71, 0o755, 2));
}

pub(super) fn open(path: &Path, user: u32, mode: u32) -> Result<fs::File> {
    check_node(path, false, user, mode)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let input = options.open(path).map_err(|_| "open")?;
    check_metadata(
        &input.metadata().map_err(|_| "file metadata")?,
        false,
        user,
        mode,
    )?;
    Ok(input)
}
pub(super) fn file(path: &Path, user: u32, mode: u32) -> Result<Vec<u8>> {
    let mut input = open(path, user, mode)?;
    let mut data = Vec::new();
    std::io::Read::read_to_end(&mut input, &mut data).map_err(|_| "read")?;
    Ok(data)
}
pub(super) fn private_key(path: &Path, user: u32) -> Result<Zeroizing<Vec<u8>>> {
    use std::io::Read;
    let mut value = Zeroizing::new(Vec::with_capacity(33));
    open(path, user, 0o600)?
        .take(33)
        .read_to_end(&mut value)
        .map_err(|_| "key read")?;
    if value.len() != 32 || value.iter().all(|b| *b == 0) {
        return Err("invalid 32-byte key".into());
    }
    Ok(value)
}
enum Body {
    Directory,
    Log,
    Seed(Zeroizing<Vec<u8>>),
    Bytes(Zeroizing<Vec<u8>>),
}

// Remember what was trusted before staging, including inputs outside the
// installation tree. Never rebuild the expected bytes from a later read.
enum Expected {
    Directory,
    Migrations(std::collections::BTreeSet<PathBuf>),
    Log,
    File(u64, digest::Digest),
    Absent,
}

fn migration_paths(dir: &Path) -> Result<std::collections::BTreeSet<PathBuf>> {
    let mut paths = std::collections::BTreeSet::new();
    for entry in fs::read_dir(dir).map_err(|_| "migration directory")? {
        let path = entry.map_err(|_| "migration entry")?.path();
        if path.extension().is_some_and(|e| e == "sql") {
            paths.insert(path);
        }
    }
    Ok(paths)
}
struct Check {
    path: PathBuf,
    uid: u32,
    gid: Option<u32>,
    mode: u32,
    expected: Expected,
}
impl Check {
    fn verify(&self) -> Result<()> {
        let path = &self.path;
        match &self.expected {
            Expected::Migrations(paths) => {
                check_node(path, true, self.uid, self.mode)?;
                if migration_paths(path)? != *paths {
                    return Err("migration set changed".into());
                }
            }
            Expected::Absent => {
                parents(path)?;
                if !matches!(fs::symlink_metadata(path), Err(e) if e.kind()==std::io::ErrorKind::NotFound)
                {
                    return Err("unexpected installation file".into());
                }
            }
            Expected::Directory => {
                check_node(path, true, self.uid, self.mode)?;
                #[cfg(unix)]
                if let Some(group) = self.gid
                    && fs::symlink_metadata(path).map_err(|_| "stat")?.gid() != group
                {
                    return Err("group mismatch".into());
                }
                #[cfg(not(unix))]
                let _ = self.gid;
            }
            Expected::Log => check_node(path, false, self.uid, self.mode)?,
            Expected::File(len, sum) => {
                let input = open(path, self.uid, self.mode)?;
                #[cfg(windows)]
                if winapi_util::file::information(&input)
                    .map_err(|_| "link count")?
                    .number_of_links()
                    != 1
                {
                    return Err("linked installation file".into());
                }
                if input.metadata().map_err(|_| "file metadata")?.len() != *len
                    || fingerprint(input, *len)?.as_ref() != sum.as_ref()
                {
                    return Err("contents differ".into());
                }
            }
        }
        Ok(())
    }
}

fn fingerprint(input: fs::File, len: u64) -> Result<digest::Digest> {
    let mut input = input.take(len.saturating_add(1));
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut block = Zeroizing::new([0u8; 16384]);
    loop {
        let n = input
            .read(block.as_mut())
            .map_err(|_| "read installation file")?;
        if n == 0 {
            break;
        }
        hash.update(&block[..n]);
    }
    if input.limit() != 1 {
        return Err("installation file changed length".into());
    }
    Ok(hash.finish())
}
struct Item {
    path: PathBuf,
    uid: u32,
    gid: Option<u32>,
    mode: u32,
    body: Body,
}
pub(super) struct Plan {
    root: PathBuf,
    pub(super) repair_acl: Vec<&'static str>,
    pub(super) preflight: PathBuf,
    create: Vec<Item>,
    checks: Vec<Check>,
    gap: Option<PathBuf>,
    bad: Vec<String>,
    seen: std::collections::BTreeSet<PathBuf>,
}
impl Plan {
    pub(super) fn new(root: &Path) -> Self {
        Self {
            root: root.into(),
            repair_acl: Vec::new(),
            preflight: PathBuf::new(),
            create: vec![],
            checks: vec![],
            gap: None,
            bad: vec![],
            seen: Default::default(),
        }
    }
    fn schedule(&mut self, path: PathBuf, uid: u32, gid: Option<u32>, mode: u32, body: Body) {
        let system_job = [PRODUCTION, DRILL].iter().any(|site| {
            site.root_matches(&self.root)
                && path.parent() == Some(Path::new("/Library/LaunchDaemons"))
                && path.file_name().and_then(|s| s.to_str()).is_some_and(|s| {
                    s.starts_with(&format!("{}.", site.prefix)) && s.ends_with(".plist")
                })
        });
        if !(path.starts_with(&self.root) || system_job)
            || !self.seen.insert(path.clone())
            || parents(&path).is_err()
        {
            self.bad
                .push(format!("unsafe or repeated path {}", path.display()));
            return;
        }
        let missing =
            matches!(fs::symlink_metadata(&path), Err(e) if e.kind()==std::io::ErrorKind::NotFound);
        // core-site is rendered alongside the scripts, but these two files
        // actually publish last. Only an uninterrupted prefix may exist.
        let publication = self.publication(&path);
        if missing && !publication && path != self.preflight && !matches!(body, Body::Log) {
            self.gap.get_or_insert_with(|| path.clone());
        } else if !missing && !publication && matches!(body, Body::Bytes(_)) {
            self.checkpoint();
        }
        let expected = match &body {
            _ if publication && missing => Expected::Absent,
            Body::Directory => Expected::Directory,
            Body::Log => Expected::Log,
            Body::Bytes(data) | Body::Seed(data) => {
                Expected::File(data.len() as u64, digest::digest(&digest::SHA256, data))
            }
        };
        let check = Check {
            path: path.clone(),
            uid,
            gid,
            mode,
            expected,
        };
        if !missing && let Err(issue) = check.verify() {
            self.bad.push(format!("{} {issue}", path.display()));
        }
        self.checks.push(check);
        if missing {
            self.create.push(Item {
                path,
                uid,
                gid,
                mode,
                body,
            });
        }
    }
    fn publication(&self, path: &Path) -> bool {
        path == self.root.join("control/site.json") || path == self.root.join("ops/core-site")
    }
    pub(super) fn checkpoint(&mut self) {
        if let Some(path) = self.gap.take() {
            self.bad.push(format!(
                "missing earlier installation item {}",
                path.display()
            ));
        }
    }
    pub(super) fn log(&mut self, name: &str, uid: u32) {
        self.schedule(self.root.join(name), uid, None, 0o600, Body::Log);
    }
    // A partial signing key pair is an input until service-keys.json exists.
    pub(super) fn seed(&mut self, name: &str, uid: u32, bytes: Vec<u8>) {
        self.schedule(
            self.root.join(name),
            uid,
            None,
            0o600,
            Body::Seed(Zeroizing::new(bytes)),
        );
    }
    pub(super) fn absent(&mut self, name: &str) -> Result<()> {
        let check = Check {
            path: self.root.join(name),
            uid: ROOT,
            gid: None,
            mode: 0,
            expected: Expected::Absent,
        };
        check.verify()?;
        self.checks.push(check);
        Ok(())
    }
    pub(super) fn source(&mut self, path: &Path, uid: u32, mode: u32) -> Result<Vec<u8>> {
        let data = file(path, uid, mode)?;
        self.checks.push(Check {
            path: path.to_owned(),
            uid,
            gid: None,
            mode,
            expected: Expected::File(data.len() as u64, digest::digest(&digest::SHA256, &data)),
        });
        Ok(data)
    }
    pub(super) fn pin_file(&mut self, path: &Path, uid: u32, mode: u32) -> Result<()> {
        let input = open(path, uid, mode)?;
        let len = input.metadata().map_err(|_| "input size")?.len();
        self.checks.push(Check {
            path: path.to_owned(),
            uid,
            gid: None,
            mode,
            expected: Expected::File(len, fingerprint(input, len)?),
        });
        Ok(())
    }
    pub(super) fn migrations(&mut self) -> Result<()> {
        let path = self.root.join("current/migrations");
        check_node(&path, true, ROOT, 0o755)?;
        let paths = migration_paths(&path)?;
        for sql in &paths {
            self.pin_file(sql, ROOT, 0o644)
                .map_err(|_| "migration permissions")?;
        }
        self.checks.push(Check {
            path,
            uid: ROOT,
            gid: None,
            mode: 0o755,
            expected: Expected::Migrations(paths),
        });
        Ok(())
    }
    pub(super) fn recheck(&self) -> Result<()> {
        for check in &self.checks {
            check
                .verify()
                .map_err(|_| "installation input changed before publication")?;
        }
        Ok(())
    }
    pub(super) fn dir(&mut self, name: &str, uid: u32, mode: u32) {
        self.schedule(self.root.join(name), uid, None, mode, Body::Directory);
    }
    pub(super) fn socket_dir(&mut self, name: &str, uid: u32, group: u32) {
        self.schedule(
            self.root.join(name),
            uid,
            Some(group),
            0o750,
            Body::Directory,
        );
    }
    pub(super) fn put(&mut self, name: &str, uid: u32, mode: u32, bytes: Vec<u8>) {
        self.schedule(
            self.root.join(name),
            uid,
            None,
            mode,
            Body::Bytes(Zeroizing::new(bytes)),
        );
    }
    pub(super) fn daemon(&mut self, name: &str, body: Vec<u8>) {
        let dir = if [PRODUCTION, DRILL]
            .iter()
            .any(|site| site.root_matches(&self.root))
        {
            PathBuf::from("/Library/LaunchDaemons")
        } else {
            self.root.join("launchd")
        };
        self.schedule(
            dir.join(name),
            ROOT,
            None,
            0o644,
            Body::Bytes(Zeroizing::new(body)),
        );
    }
    pub(super) fn config(&mut self, name: &str, uid: u32, json: &Value) -> Result<String> {
        let data = encode(json)?;
        let hash = sha(&data);
        self.put(name, uid, 0o600, data);
        Ok(hash)
    }
    pub(super) fn preview(&mut self, bytes: Vec<u8>) {
        let name = format!("control/preflight/{}.json", sha(&bytes));
        self.preflight = self.root.join(&name);
        self.put(&name, ROOT, 0o600, bytes);
    }
    pub(super) fn legacy_acl(&mut self) -> Result<()> {
        // Inspect both even if the parent already needs repair. Do not let
        // a missing ACL on one directory mask unrelated access on the other.
        for name in ["legacy", "legacy/cuts"] {
            let target = self.root.join(name);
            if !target.try_exists().map_err(|_| "legacy metadata")?
                || !atomic::legacy_search(&target)?
            {
                self.repair_acl.push(name);
            }
        }
        Ok(())
    }
    pub(super) fn take_publication(&mut self) -> Self {
        let mut result = Self::new(&self.root);
        (result.create, self.create) = std::mem::take(&mut self.create)
            .into_iter()
            .partition(|item| self.publication(&item.path));
        result
    }
    pub(super) fn reject(&mut self, issue: String) {
        self.bad.push(issue);
    }
    pub(super) fn review(&self) -> Result<Vec<String>> {
        if !self.bad.is_empty() {
            return Err(self.bad.join(", "));
        }
        Ok(self
            .create
            .iter()
            .map(|i| {
                format!(
                    "{} uid={}{} mode={:04o}",
                    i.path.display(),
                    i.uid,
                    i.gid.map(|gid| format!(" gid={gid}")).unwrap_or_default(),
                    i.mode
                )
            })
            .collect())
    }
    pub(super) fn apply(&mut self) -> Result<()> {
        self.review()?;
        for item in std::mem::take(&mut self.create) {
            point("before item")?;
            let target = &item.path;
            let result = match item.body {
                Body::Directory => {
                    atomic::directory(target, item.uid, item.gid, item.mode, |_| Ok(()))
                }
                Body::Bytes(bytes) | Body::Seed(bytes) => {
                    atomic::publish(target, item.uid, item.mode, &bytes)
                }
                Body::Log => atomic::publish(target, item.uid, item.mode, &[]),
            };
            result.map_err(|reason| format!("{} {reason}", target.display()))?;
            point("after item")?;
        }
        for name in std::mem::take(&mut self.repair_acl) {
            point("before ACL")?;
            atomic::repair_legacy(&self.root.join(name))?;
            point("after ACL")?;
        }
        Ok(())
    }
}
