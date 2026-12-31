use std::{
    fs, io,
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    net::{UnixListener, UnixStream},
    time::timeout,
};

pub struct BoundPath {
    path: PathBuf,
    original: fs::Metadata,
    _lock: fs::File,
}

pub(crate) fn remove_same_socket(path: &Path, original: &fs::Metadata) -> io::Result<()> {
    let entry = fs::symlink_metadata(path)?;
    if !entry.file_type().is_socket()
        || (entry.dev(), entry.ino()) != (original.dev(), original.ino())
    {
        return Err(io::ErrorKind::AddrInUse.into());
    }
    fs::remove_file(path)
}

impl Drop for BoundPath {
    fn drop(&mut self) {
        let _ = remove_same_socket(&self.path, &self.original);
    }
}

// Keep the lock inode across restarts. Unlinking it while contenders have
// open descriptors would allow two launchers to hold separate locks.
async fn lock_socket(path: &Path) -> io::Result<fs::File> {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(name)?;
    if !lock.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    for attempt in 0..=10 {
        match lock.try_lock().map_err(io::Error::from) {
            Ok(()) => return Ok(lock),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if attempt < 10 {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AddrInUse.into())
}

pub async fn bind(variable: &'static str) -> io::Result<(UnixListener, BoundPath)> {
    let path = std::env::var_os(variable)
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other(format!("{variable} is required")))?;
    bind_path(path).await
}

async fn bind_path(path: PathBuf) -> io::Result<(UnixListener, BoundPath)> {
    bind_with(path, |path| {
        fs::set_permissions(path, fs::Permissions::from_mode(0o660))
    })
    .await
}

/// Probe only after validating the private parent and establishing launch ownership.
pub(crate) async fn remove_stale_socket(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => {
            match timeout(Duration::from_secs(1), UnixStream::connect(path)).await {
                Ok(Err(err)) if err.kind() == io::ErrorKind::ConnectionRefused => {
                    remove_same_socket(path, &meta)?;
                }
                Ok(Err(err)) => return Err(err),
                _ => return Err(io::ErrorKind::AddrInUse.into()),
            }
        }
        Ok(_) => return Err(io::ErrorKind::AddrInUse.into()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    Ok(())
}

pub(crate) async fn bind_with(
    path: PathBuf,
    permissions: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<(UnixListener, BoundPath)> {
    let parent = path
        .parent()
        .filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::other("private socket must use an absolute path"))?;
    let entry = fs::symlink_metadata(parent)?;
    if !entry.is_dir() || entry.mode() & 0o027 != 0 {
        return Err(io::Error::other("socket directory must be private"));
    }
    // Serialize probe/unlink/bind across launchers. Never infer staleness
    // from a timeout, denied access, symlink or an unexpected connect error.
    let lock = lock_socket(&path).await?;
    remove_stale_socket(&path).await?;
    let listener = UnixListener::bind(&path)?;
    let socket = BoundPath {
        original: fs::symlink_metadata(&path)?,
        _lock: lock,
        path,
    };
    permissions(&socket.path)?;
    Ok((listener, socket))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, symlink};

    fn directory() -> PathBuf {
        let dir = PathBuf::from("/tmp").join(format!("core-{}", uuid::Uuid::new_v4()));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .expect("private fixture");
        dir
    }

    #[tokio::test]
    async fn replaces_only_refused_socket_and_preserves_live_listener() -> io::Result<()> {
        let dir = directory();
        let path = dir.join("w.sock");
        drop(UnixListener::bind(&path)?);
        let (listener, guard) = bind_path(path.clone()).await?;
        assert!(
            matches!(bind_path(path.clone()).await, Err(e) if e.kind()==io::ErrorKind::AddrInUse)
        );
        UnixStream::connect(&path).await?;
        fs::remove_file(&path)?;
        let replacement = UnixListener::bind(&path)?;
        drop(guard);
        UnixStream::connect(&path).await?;
        drop((listener, replacement));
        fs::remove_file(path)?;
        fs::remove_file(dir.join("w.sock.lock"))?;
        fs::remove_dir(dir)
    }

    #[tokio::test]
    async fn preserves_files_links_and_locked_socket() -> io::Result<()> {
        let dir = directory();
        let path = dir.join("g.sock");
        let link = dir.join("link");
        fs::write(&path, "fixture")?;
        symlink(&path, &link)?;
        assert!(bind_path(link.clone()).await.is_err());
        assert!(link.is_symlink());
        assert!(bind_path(path.clone()).await.is_err());
        assert_eq!(fs::read_to_string(&path)?, "fixture");
        fs::remove_file(link)?;
        fs::remove_file(&path)?;
        drop(UnixListener::bind(&path)?);
        let lock = lock_socket(&path).await?;
        assert!(bind_path(path.clone()).await.is_err());
        assert!(path.exists());
        drop(lock);
        drop(bind_path(path.clone()).await?);
        assert!(!path.exists());
        fs::remove_file(dir.join("g.sock.lock"))?;
        fs::remove_file(dir.join("link.lock"))?;
        fs::remove_dir(dir)
    }

    #[tokio::test]
    async fn concurrent_names_retry_and_failed_permissions_cleanup() -> io::Result<()> {
        let dir = directory();
        let path = dir.join("one.sock");
        let lock = lock_socket(&path).await?;
        let second = bind_path(dir.join("two.sock")).await?;
        let release = async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            drop(lock);
        };
        let (first, ()) = tokio::join!(bind_path(path.clone()), release);
        drop(first?);
        drop(second);
        let failed = bind_with(
            path.clone(),
            |_| Err(io::ErrorKind::PermissionDenied.into()),
        )
        .await;
        assert!(matches!(failed,Err(e) if e.kind()==io::ErrorKind::PermissionDenied));
        assert!(!path.exists());
        drop(UnixListener::bind(&path)?);
        let active = UnixListener::bind(dir.join("other.sock"))?;
        assert!(bind_path(dir.join("other.sock")).await.is_err());
        UnixStream::connect(dir.join("other.sock")).await?;
        drop(active);
        for name in [
            "one.sock",
            "one.sock.lock",
            "two.sock.lock",
            "other.sock",
            "other.sock.lock",
        ] {
            fs::remove_file(dir.join(name))?;
        }
        fs::remove_dir(dir)
    }
}
