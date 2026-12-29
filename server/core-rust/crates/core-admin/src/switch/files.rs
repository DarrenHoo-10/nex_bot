use super::*;
use serde::de::DeserializeOwned;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::PathBuf,
};

/// Serde structs also accept positional sequences. Wire and release
/// contracts require named objects. Preserve duplicate keys for the type's
/// deserializer instead of collapsing them into a JSON Value.
pub(crate) fn named<'de, D, T>(input: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    struct Named<T>(std::marker::PhantomData<T>);
    impl<'de, T: serde::Deserialize<'de>> serde::de::Visitor<'de> for Named<T> {
        type Value = T;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("named object")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            map: M,
        ) -> std::result::Result<T, M::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    input.deserialize_map(Named(std::marker::PhantomData))
}

/// Only ENOENT permits first publication. A dangling link or a malformed
/// entry is not evidence that the old process never started.
pub(crate) fn armed(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Ok(_) => private(path, false).map(|()| true),
        Err(_) => Err(Failure::Disk),
    }
}
pub fn private(path: &Path, dir: bool) -> Result<()> {
    checked(path, dir, false)
}
/// Live Node data files may be 0644 inside the owner's private directory.
/// This exception never applies to controller storage, backups or key files.
pub(crate) fn live_database(path: &Path) -> Result<()> {
    let parent = path.parent().ok_or(Failure::Permission)?;
    if parent.ends_with("deleted-workspaces")
        || parent
            .parent()
            .is_some_and(|p| p.ends_with("account-workspaces"))
    {
        live_directory(parent)?;
    } else {
        private(parent, true)?;
    }
    checked(path, false, true)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let owner = |p: &Path| {
            fs::symlink_metadata(p)
                .map(|m| m.uid())
                .map_err(|_| Failure::Permission)
        };
        if owner(path)? != owner(path.parent().ok_or(Failure::Permission)?)? {
            return Err(Failure::Permission);
        }
    }
    Ok(())
}
pub(crate) fn live_directory(path: &Path) -> Result<()> {
    let parent = path.parent().ok_or(Failure::Permission)?;
    private(parent, true)?;
    checked(path, true, true)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let owner = |p: &Path| {
            fs::symlink_metadata(p)
                .map(|m| m.uid())
                .map_err(|_| Failure::Permission)
        };
        if owner(path)? != owner(parent)? {
            return Err(Failure::Permission);
        }
    }
    Ok(())
}
fn checked(path: &Path, dir: bool, _live: bool) -> Result<()> {
    let m = fs::symlink_metadata(path).map_err(|_| Failure::Permission)?;
    if !(if dir { m.is_dir() } else { m.is_file() }) || !path.is_absolute() {
        return Err(Failure::Permission);
    }
    for parent in path.ancestors() {
        if fs::symlink_metadata(parent)
            .map_err(|_| Failure::Permission)?
            .is_symlink()
        {
            return Err(Failure::Permission);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let forbidden = if _live { 0o7022 } else { 0o077 };
        if m.mode() & forbidden != 0 || (!dir && m.nlink() != 1) {
            return Err(Failure::Permission);
        }
    }
    Ok(())
}
pub fn directory(path: &Path) -> Result<()> {
    if !path.exists() {
        let b = &mut fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(path).map_err(|_| Failure::Disk)?;
        sync_dir(path.parent().ok_or(Failure::Permission)?)?;
    }
    private(path, true)
}
pub fn full_sync(file: &File) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        nix::fcntl::fcntl(file, nix::fcntl::FcntlArg::F_FULLFSYNC)
            .map(|_| ())
            .map_err(std::io::Error::from)
    }
    #[cfg(not(target_os = "macos"))]
    {
        file.sync_all()
    }
}
pub fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)
        .and_then(|f| full_sync(&f))
        .map_err(|_| Failure::Disk)?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
pub fn create(path: &Path) -> Result<File> {
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    o.open(path).map_err(|_| Failure::Disk)
}
pub fn json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    private(path, false)?;
    read_json(path)
}
pub(crate) fn live_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    live_database(path)?;
    read_json(path)
}
fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let f = File::open(path).map_err(|_| Failure::Permission)?;
    if f.metadata().map_err(|_| Failure::Permission)?.len() > 16 * 1024 * 1024 {
        return Err(Failure::InvalidConfig);
    }
    serde_json::from_reader(std::io::BufReader::new(f)).map_err(|_| Failure::InvalidConfig)
}
/// Own only a fresh UUID path. Never remove a pre-existing directory, nor
/// the published destination after a rename.
pub struct Temporary(PathBuf);
impl Temporary {
    pub fn dir(parent: &Path) -> Result<Self> {
        let path = parent.join(Uuid::new_v4().to_string());
        let builder = &mut fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path).map_err(|_| Failure::Disk)?;
        Ok(Self(path))
    }
    pub fn file(path: PathBuf) -> Self {
        Self(path)
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for Temporary {
    fn drop(&mut self) {
        if self.0.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            let _ = fs::remove_dir_all(&self.0);
        } else {
            let _ = fs::remove_file(&self.0);
        }
    }
}
pub fn save<T: Serialize>(path: &Path, obj: &T) -> Result<()> {
    let parent = path.parent().ok_or(Failure::Permission)?;
    let temp = parent.join(Uuid::new_v4().to_string());
    let mut f = create(&temp)?;
    let _cleanup = Temporary(temp.clone());
    serde_json::to_writer(&mut f, obj).map_err(|_| Failure::Disk)?;
    f.flush()
        .and_then(|_| full_sync(&f))
        .map_err(|_| Failure::Disk)?;
    drop(f);
    fs::rename(&temp, path).map_err(|_| Failure::Disk)?;
    sync_dir(parent)
}
pub fn hash(path: &Path) -> Result<String> {
    private(path, false)?;
    file_hash(path)
}
pub(crate) fn live_hash(path: &Path) -> Result<String> {
    live_database(path)?;
    file_hash(path)
}
fn file_hash(path: &Path) -> Result<String> {
    let mut f = File::open(path).map_err(|_| Failure::Backup)?;
    hash_stream(&mut f)
}
pub(crate) fn hash_stream(f: &mut File) -> Result<String> {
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
pub fn copy(src: &Path, dst: &Path) -> Result<()> {
    private(src, false)?;
    copy_checked(src, dst)
}
pub(crate) fn copy_live(src: &Path, dst: &Path) -> Result<()> {
    live_database(src)?;
    copy_checked(src, dst)
}
fn copy_checked(src: &Path, dst: &Path) -> Result<()> {
    let mut f = File::open(src).map_err(|_| Failure::Backup)?;
    let mut out = create(dst)?;
    std::io::copy(&mut f, &mut out)
        .and_then(|_| full_sync(&out))
        .map_err(|_| Failure::Backup)?;
    if file_hash(src)? != hash(dst)? {
        return Err(Failure::Backup);
    }
    Ok(())
}
pub fn generation(root: &Path, s: &State) -> Result<PathBuf> {
    let dir = root.join(s.cut_id.to_string());
    directory(&dir)?;
    Ok(dir)
}

#[cfg(all(unix, test))]
mod permission_tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    #[test]
    fn node_umask_does_not_relax_control_files_or_authorize_aliases() {
        let d = Temporary::dir(&std::env::temp_dir()).unwrap();
        let file = d.path().join("core.db");
        fs::write(&file, b"fixture").unwrap();
        let mode = |m| fs::set_permissions(&file, fs::Permissions::from_mode(m)).unwrap();
        mode(0o644);
        live_database(&file).unwrap();
        assert!(private(&file, false).is_err());
        let link = d.path().join("alias");
        symlink(&file, &link).unwrap();
        assert!(live_database(&link).is_err());
        for bit in [0o020, 0o002] {
            mode(0o644 | bit);
            assert!(live_database(&file).is_err());
        }
        mode(0o600);
        fs::hard_link(&file, d.path().join("second")).unwrap();
        assert!(live_database(&file).is_err());
    }
}
