//! Preflight all leaves before creating the first. Existing paths are
//! immutable input to the plan, even if a previous install was interrupted.
use super::*;
use std::fs::OpenOptions;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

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
    if (dir && !m.is_dir()) || (!dir && !m.is_file()) {
        return Err("unexpected file type".into());
    }
    #[cfg(unix)]
    if m.uid() != user
        || (!dir && m.nlink() != 1)
        || (if mode == 0 {
            m.mode() & 0o022 != 0
        } else {
            m.mode() & 0o7777 != mode
        })
    {
        return Err("owner, permissions or link count".into());
    }
    #[cfg(not(unix))]
    let _ = (user, mode);
    Ok(())
}
pub(super) fn file(path: &Path, user: u32, mode: u32) -> Result<Vec<u8>> {
    check_node(path, false, user, mode)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let mut input = options.open(path).map_err(|_| "open")?;
    let mut data = Vec::new();
    std::io::Read::read_to_end(&mut input, &mut data).map_err(|_| "read")?;
    Ok(data)
}
pub(super) fn private_key(path: &Path, user: u32) -> Result<Zeroizing<Vec<u8>>> {
    let value = Zeroizing::new(file(path, user, 0o600)?);
    if value.len() != 32 || value.iter().all(|b| *b == 0) {
        return Err("invalid 32-byte key".into());
    }
    Ok(value)
}
enum Body {
    Directory,
    Bytes(Zeroizing<Vec<u8>>),
    Generate(String),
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
    pub(super) repair_acl: bool,
    pub(super) preflight: PathBuf,
    create: Vec<Item>,
    bad: Vec<String>,
    seen: std::collections::BTreeSet<PathBuf>,
}
impl Plan {
    pub(super) fn new(root: &Path) -> Self {
        Self {
            root: root.into(),
            repair_acl: false,
            preflight: PathBuf::new(),
            create: vec![],
            bad: vec![],
            seen: Default::default(),
        }
    }
    fn schedule(&mut self, path: PathBuf, uid: u32, gid: Option<u32>, mode: u32, body: Body) {
        let system_job = self.root == Path::new(BASE)
            && path.parent() == Some(Path::new("/Library/LaunchDaemons"))
            && path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.starts_with("cn.nexorai.core.") && s.ends_with(".plist"));
        if !(path.starts_with(&self.root) || system_job)
            || !self.seen.insert(path.clone())
            || parents(&path).is_err()
        {
            self.bad
                .push(format!("unsafe or repeated path {}", path.display()));
            return;
        }
        if !matches!(fs::symlink_metadata(&path), Err(ref e) if e.kind()==std::io::ErrorKind::NotFound)
        {
            let check = (|| -> Result<()> {
                check_node(&path, matches!(body, Body::Directory), uid, mode)?;
                #[cfg(unix)]
                if let Some(group) = gid
                    && fs::symlink_metadata(&path).map_err(|_| "stat")?.gid() != group
                {
                    return Err("group mismatch".into());
                }
                match body {
                    Body::Generate(_) => {
                        private_key(&path, uid)?;
                    }
                    Body::Bytes(expected) => {
                        let actual = Zeroizing::new(file(&path, uid, mode)?);
                        if expected != actual {
                            return Err("contents differ".into());
                        }
                    }
                    Body::Directory => {}
                }
                Ok(())
            })();
            if let Err(issue) = check {
                self.bad.push(format!("{} {issue}", path.display()));
            }
            return;
        }
        self.create.push(Item {
            path,
            uid,
            gid,
            mode,
            body,
        });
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
        let dir = if self.root == Path::new(BASE) {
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
    pub(super) fn key(&mut self, name: &str, uid: u32) {
        self.schedule(
            self.root.join(name),
            uid,
            None,
            0o600,
            Body::Generate(name.into()),
        );
    }
    pub(super) fn pair(&mut self, name: &str, user: u32) -> Result<()> {
        let from = format!("config/{name}.bin");
        let to = format!("{name}/signing.bin");
        let mut known = None;
        for (path, uid) in [(&from, user), (&to, GUI)] {
            if self
                .root
                .join(path)
                .try_exists()
                .map_err(|_| "signing metadata")?
            {
                let key = private_key(&self.root.join(path), uid)?;
                if known.as_ref().is_some_and(|k| k != &key) {
                    return Err("signing key conflict".into());
                }
                known = Some(key);
            }
        }
        for (path, uid) in [(&from, user), (&to, GUI)] {
            let body = known
                .clone()
                .map_or_else(|| Body::Generate(name.into()), Body::Bytes);
            self.schedule(self.root.join(path), uid, None, 0o600, body);
        }
        Ok(())
    }
    pub(super) fn preview(&mut self, bytes: Vec<u8>) {
        let name = format!("control/preflight/{}.json", sha(&bytes));
        self.preflight = self.root.join(&name);
        self.put(&name, ROOT, 0o600, bytes);
    }
    pub(super) fn legacy_acl(&mut self) -> Result<()> {
        let target = self.root.join("legacy");
        self.repair_acl = !target.try_exists().map_err(|_| "legacy metadata")?
            || !atomic::legacy_search(&target)?;
        Ok(())
    }
    pub(super) fn take_publication(&mut self) -> Self {
        let mut result = Self::new(&self.root);
        (result.create, self.create) =
            std::mem::take(&mut self.create)
                .into_iter()
                .partition(|item| {
                    item.path == self.root.join("control/site.json")
                        || item.path == self.root.join("ops/core-site")
                });
        result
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
    pub(super) fn apply(self) -> Result<()> {
        self.review()?;
        let mut generated = BTreeMap::new();
        for item in self.create {
            point("before item")?;
            let target = &item.path;
            let result = match item.body {
                Body::Directory => {
                    atomic::directory(target, item.uid, item.gid, item.mode, |_| Ok(()))
                }
                Body::Bytes(bytes) => atomic::publish(target, item.uid, item.mode, &bytes),
                Body::Generate(group) => {
                    let bytes = generated
                        .entry(group)
                        .or_insert_with(|| Zeroizing::new([0u8; 32]));
                    if bytes.iter().all(|b| *b == 0) {
                        SystemRandom::new()
                            .fill(bytes.as_mut())
                            .map_err(|_| "system random")?;
                        if bytes.iter().all(|b| *b == 0) {
                            return Err("system random".into());
                        }
                    }
                    atomic::publish(target, item.uid, item.mode, bytes.as_ref())
                }
            };
            result.map_err(|reason| format!("{} {reason}", target.display()))?;
            point("after item")?;
        }
        if self.repair_acl {
            point("before ACL")?;
            atomic::repair_legacy(&self.root.join("legacy"))?;
            point("after ACL")?;
        }
        Ok(())
    }
}
