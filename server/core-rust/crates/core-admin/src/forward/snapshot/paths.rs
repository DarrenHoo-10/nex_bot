//! Filesystem hardening, file-handle pinning, private staging directories, and
//! atomic non-overwriting publication for dual-database snapshots.
use super::SnapshotError;
use crate::forward::Source;
use ring::digest::{Context, SHA256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    time::SystemTime,
};
use uuid::Uuid;

pub(in crate::forward) const FORGET_JOURNAL_NAME: &str = "forget-journal.json";
const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

pub(super) fn validate_workspace_key(key: &str) -> Result<(), SnapshotError> {
    let ok = key.len() == 64
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if ok {
        Ok(())
    } else {
        Err(SnapshotError::InvalidInput)
    }
}

pub(super) fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[(b >> 4) as usize]));
        out.push(char::from(HEX[(b & 0x0f) as usize]));
    }
    out
}

pub(in crate::forward) fn sha256_bytes(bytes: &[u8]) -> String {
    let digest = ring::digest::digest(&SHA256, bytes);
    hex_lower(digest.as_ref())
}

fn reject_unsafe_components(path: &Path) -> Result<(), SnapshotError> {
    if path.as_os_str().is_empty() || !path.is_absolute() {
        return Err(SnapshotError::InvalidInput);
    }
    if path.to_str().is_some_and(|s| s.contains('\0')) {
        return Err(SnapshotError::InvalidInput);
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(SnapshotError::InvalidInput);
        }
    }
    Ok(())
}

pub(in crate::forward) fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}

fn canonical_parent_checked(
    path: &Path,
    missing_is_not_found: bool,
) -> Result<PathBuf, SnapshotError> {
    let name = path.file_name().ok_or(SnapshotError::InvalidInput)?;
    let parent = path.parent().ok_or(SnapshotError::InvalidInput)?;
    let parent_meta =
        fs::symlink_metadata(parent).map_err(|e| map_io_err(e, missing_is_not_found))?;
    if is_reparse_or_symlink(&parent_meta) || !parent_meta.is_dir() {
        return Err(SnapshotError::Permission);
    }
    let canonical_parent = parent
        .canonicalize()
        .map_err(|e| map_io_err(e, missing_is_not_found))?;
    Ok(canonical_parent.join(name))
}

fn map_io_err(err: io::Error, missing_is_not_found: bool) -> SnapshotError {
    match err.kind() {
        io::ErrorKind::NotFound if missing_is_not_found => SnapshotError::NotFound,
        io::ErrorKind::NotFound => SnapshotError::InvalidInput,
        io::ErrorKind::PermissionDenied => SnapshotError::Permission,
        _ => SnapshotError::Io,
    }
}

#[cfg(unix)]
fn check_owner_matches_euid(meta: &fs::Metadata) -> Result<(), SnapshotError> {
    use std::os::unix::fs::MetadataExt;
    let uid = nix::unistd::geteuid().as_raw();
    if meta.uid() != uid {
        return Err(SnapshotError::Permission);
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_owner_matches_euid(_meta: &fs::Metadata) -> Result<(), SnapshotError> {
    Ok(())
}

fn open_regular_readonly(path: &Path, missing_is_not_found: bool) -> Result<File, SnapshotError> {
    let meta = fs::symlink_metadata(path).map_err(|e| map_io_err(e, missing_is_not_found))?;
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return Err(SnapshotError::Permission);
    }
    check_owner_matches_euid(&meta)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options
        .open(path)
        .map_err(|e| map_io_err(e, missing_is_not_found))?;
    let opened = file.metadata().map_err(|_| SnapshotError::Io)?;
    if is_reparse_or_symlink(&opened) || !opened.is_file() {
        return Err(SnapshotError::Permission);
    }
    check_owner_matches_euid(&opened)?;
    Ok(file)
}

fn check_sidecars_regular(db_path: &Path) -> Result<(), SnapshotError> {
    for suffix in SIDECARS {
        let side = sidecar_path(db_path, suffix);
        match fs::symlink_metadata(&side) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(map_io_err(e, false)),
            Ok(meta) => {
                if is_reparse_or_symlink(&meta) || !meta.is_file() {
                    return Err(SnapshotError::Permission);
                }
                check_owner_matches_euid(&meta)?;
            }
        }
    }
    Ok(())
}

pub(in crate::forward) fn check_no_sidecars(db_path: &Path) -> Result<(), SnapshotError> {
    for suffix in SIDECARS {
        let side = sidecar_path(db_path, suffix);
        match fs::symlink_metadata(&side) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(SnapshotError::Integrity),
        }
    }
    Ok(())
}

fn sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut os = db_path.as_os_str().to_owned();
    os.push(suffix);
    PathBuf::from(os)
}

pub(super) struct WorkspacePaths {
    pub dir: PathBuf,
    pub core: PathBuf,
    pub runtime: PathBuf,
    pub forget_journal: PathBuf,
}

impl WorkspacePaths {
    pub(super) fn validate(
        workspace_dir: &Path,
        workspace_key: &str,
    ) -> Result<Self, SnapshotError> {
        validate_workspace_key(workspace_key)?;
        reject_unsafe_components(workspace_dir)?;
        let normalized = canonical_parent_checked(workspace_dir, true)?;
        let meta = fs::symlink_metadata(&normalized).map_err(|e| map_io_err(e, true))?;
        if is_reparse_or_symlink(&meta) || !meta.is_dir() {
            return Err(SnapshotError::Permission);
        }
        check_owner_matches_euid(&meta)?;
        let dir = normalized
            .canonicalize()
            .map_err(|_| SnapshotError::InvalidInput)?;
        let core = dir.join(Source::Core.filename());
        let runtime = dir.join(Source::Runtime.filename());
        let forget_journal = dir.join(FORGET_JOURNAL_NAME);
        // Ensure both files exist, are regular, owned, non-symlink, and distinct inodes.
        let core_pin = PinnedFile::open(&core)?;
        let runtime_pin = PinnedFile::open(&runtime)?;
        if core_pin.same_identity(&runtime_pin) {
            return Err(SnapshotError::InvalidInput);
        }
        check_sidecars_regular(&core)?;
        check_sidecars_regular(&runtime)?;
        Ok(Self {
            dir,
            core,
            runtime,
            forget_journal,
        })
    }
}

/// Pins an open file descriptor's inode/volume identity so TOCTOU file swaps
/// between metadata checks, SQLite open, and snapshot completion are caught.
pub(in crate::forward) struct PinnedFile {
    handle: same_file::Handle,
    length: u64,
    modified: SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
}

impl PinnedFile {
    pub(in crate::forward) fn open(path: &Path) -> Result<Self, SnapshotError> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let file = open_regular_readonly(path, true)?;
        let meta = file.metadata().map_err(|_| SnapshotError::Io)?;
        let modified = meta.modified().map_err(|_| SnapshotError::Io)?;
        let length = meta.len();
        #[cfg(unix)]
        let changed = (meta.ctime(), meta.ctime_nsec());
        let handle = same_file::Handle::from_file(file).map_err(|_| SnapshotError::Io)?;
        Ok(Self {
            handle,
            length,
            modified,
            #[cfg(unix)]
            changed,
        })
    }

    pub(in crate::forward) fn len(&self) -> u64 {
        self.length
    }

    pub(in crate::forward) fn same_identity(&self, other: &Self) -> bool {
        self.handle == other.handle
    }

    /// Confirms the path still resolves to the exact same underlying file inode
    /// (allowing live SQLite size/mtime changes while prohibiting file replacement).
    pub(super) fn verify_same_inode(&self, path: &Path) -> Result<(), SnapshotError> {
        let current = Self::open(path)?;
        if current.handle != self.handle {
            return Err(SnapshotError::Consistency);
        }
        check_sidecars_regular(path)?;
        Ok(())
    }

    /// Confirms a closed file has not changed inode, length, or timestamps.
    pub(in crate::forward) fn verify_unchanged(&self, path: &Path) -> Result<(), SnapshotError> {
        let current = Self::open(path)?;
        if current.handle != self.handle
            || current.length != self.length
            || current.modified != self.modified
        {
            return Err(SnapshotError::Consistency);
        }
        #[cfg(unix)]
        if current.changed != self.changed {
            return Err(SnapshotError::Consistency);
        }
        Ok(())
    }

    pub(in crate::forward) fn file(&self) -> &File {
        self.handle.as_file()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct JournalSnapshot {
    pub present: bool,
    pub sha256: Option<String>,
    pub bytes: u64,
}

impl JournalSnapshot {
    pub(super) fn probe(path: &Path) -> Result<Self, SnapshotError> {
        match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self {
                present: false,
                sha256: None,
                bytes: 0,
            }),
            Err(e) => Err(map_io_err(e, false)),
            Ok(meta) => {
                if is_reparse_or_symlink(&meta) || !meta.is_file() {
                    return Err(SnapshotError::Permission);
                }
                let pin = PinnedFile::open(path)?;
                let (bytes, sha256) = hash_file(pin.file())?;
                pin.verify_unchanged(path)?;
                Ok(Self {
                    present: true,
                    sha256: Some(sha256),
                    bytes,
                })
            }
        }
    }

    pub(super) fn meta(&self) -> super::ForgetJournalMeta {
        super::ForgetJournalMeta {
            present: self.present,
            sha256: self.sha256.clone(),
        }
    }
}

pub(in crate::forward) fn hash_file(mut file: &File) -> Result<(u64, String), SnapshotError> {
    let mut ctx = Context::new(&SHA256);
    let mut buf = [0u8; 65536];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(|_| SnapshotError::Io)?;
        if n == 0 {
            break;
        }
        total = total
            .checked_add(n as u64)
            .ok_or(SnapshotError::Integrity)?;
        ctx.update(&buf[..n]);
    }
    Ok((total, hex_lower(ctx.finish().as_ref())))
}

pub(super) fn hash_closed_file(path: &Path) -> Result<(u64, String), SnapshotError> {
    let pin = PinnedFile::open(path)?;
    let result = hash_file(pin.file())?;
    pin.verify_unchanged(path)?;
    Ok(result)
}

/// Builds a safe SQLite `file:` URI with `?mode=ro&immutable=1` strictly for
/// closed, private offline copies (never for live databases).
pub(super) fn closed_immutable_uri(path: &Path) -> Result<String, SnapshotError> {
    let mut uri = String::from("file:");
    #[cfg(windows)]
    let raw = {
        let s = path.to_str().ok_or(SnapshotError::InvalidInput)?;
        let s = s.strip_prefix(r"\\?\").unwrap_or(s);
        if s.as_bytes().get(1) != Some(&b':') {
            return Err(SnapshotError::InvalidInput);
        }
        uri.push('/');
        s.replace('\\', "/")
    };
    #[cfg(not(windows))]
    let raw = path.to_str().ok_or(SnapshotError::InvalidInput)?;
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || b"/:.-_~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            use std::fmt::Write;
            write!(uri, "%{byte:02X}").map_err(|_| SnapshotError::InvalidInput)?;
        }
    }
    uri.push_str("?mode=ro&immutable=1");
    Ok(uri)
}

#[cfg(unix)]
pub(super) fn sync_dir(dir: &Path) -> Result<(), SnapshotError> {
    let file = File::open(dir).map_err(|_| SnapshotError::Io)?;
    file.sync_all().map_err(|_| SnapshotError::Io)
}

#[cfg(not(unix))]
pub(super) fn sync_dir(_dir: &Path) -> Result<(), SnapshotError> {
    Ok(())
}

pub(super) fn sync_file(path: &Path) -> Result<(), SnapshotError> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|_| SnapshotError::Io)?;
    file.sync_all().map_err(|_| SnapshotError::Io)
}

/// Private temporary staging directory alongside `destination` for atomic,
/// non-overwriting publication. Cleans up automatically on drop if unpublished.
pub(super) struct StagingDir {
    parent: PathBuf,
    temp: PathBuf,
    destination: PathBuf,
    published: bool,
}

impl StagingDir {
    pub(super) fn prepare(ws: &WorkspacePaths, destination: &Path) -> Result<Self, SnapshotError> {
        reject_unsafe_components(destination)?;
        let dest = canonical_parent_checked(destination, false)?;
        let parent = dest
            .parent()
            .ok_or(SnapshotError::InvalidInput)?
            .to_path_buf();
        let parent_meta = fs::symlink_metadata(&parent).map_err(|e| map_io_err(e, false))?;
        if is_reparse_or_symlink(&parent_meta) || !parent_meta.is_dir() {
            return Err(SnapshotError::Permission);
        }
        check_owner_matches_euid(&parent_meta)?;

        // Destination must never overlap the live workspace directory.
        if dest == ws.dir || dest.starts_with(&ws.dir) || ws.dir.starts_with(&dest) {
            return Err(SnapshotError::InvalidInput);
        }
        // Never overwrite an existing snapshot or path.
        match fs::symlink_metadata(&dest) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(SnapshotError::InvalidInput),
        }

        let temp = parent.join(format!(".nex-snapshot-tmp-{}", Uuid::new_v4()));
        create_private_dir(&temp)?;
        Ok(Self {
            parent,
            temp,
            destination: dest,
            published: false,
        })
    }

    pub(super) fn create_private_file(&self, name: &str) -> Result<PathBuf, SnapshotError> {
        let path = self.temp.join(name);
        let file = create_private_new_file(&path)?;
        drop(file);
        Ok(path)
    }

    pub(super) fn write_private_bytes(
        &self,
        name: &str,
        bytes: &[u8],
    ) -> Result<PathBuf, SnapshotError> {
        let path = self.temp.join(name);
        let mut file = create_private_new_file(&path)?;
        file.write_all(bytes).map_err(|_| SnapshotError::Io)?;
        file.sync_all().map_err(|_| SnapshotError::Io)?;
        Ok(path)
    }

    pub(super) fn copy_journal(
        &self,
        path: &Path,
        expected: &JournalSnapshot,
    ) -> Result<(), SnapshotError> {
        if !expected.present {
            return Ok(());
        }
        let source = PinnedFile::open(path)?;
        let dest = self.temp.join(FORGET_JOURNAL_NAME);
        let mut file = create_private_new_file(&dest)?;
        let copied = io::copy(&mut source.file().take(expected.bytes), &mut file)
            .map_err(|_| SnapshotError::Io)?;
        file.sync_all().map_err(|_| SnapshotError::Io)?;
        drop(file);
        source.verify_unchanged(path)?;
        if copied != expected.bytes || JournalSnapshot::probe(&dest)? != *expected {
            return Err(SnapshotError::UnfinishedPrivacy);
        }
        Ok(())
    }

    pub(super) fn publish(mut self) -> Result<(), SnapshotError> {
        // Re-check right before publish so we never overwrite a concurrently created path.
        match fs::symlink_metadata(&self.destination) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(SnapshotError::InvalidInput),
        }
        sync_dir(&self.temp)?;
        fs::rename(&self.temp, &self.destination).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                SnapshotError::InvalidInput
            } else {
                SnapshotError::Io
            }
        })?;
        self.published = true;
        sync_dir(&self.parent)?;
        Ok(())
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        if self.published {
            return;
        }
        let _ = fs::remove_dir_all(&self.temp);
    }
}

fn create_private_dir(path: &Path) -> Result<(), SnapshotError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|_| SnapshotError::Io)?;
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(path).map_err(|_| SnapshotError::Io)?;
    }
    Ok(())
}

fn create_private_new_file(path: &Path) -> Result<File, SnapshotError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(|_| SnapshotError::Io)
}
