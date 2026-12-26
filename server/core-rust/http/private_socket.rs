use std::{
    fs, io,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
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
}

fn remove_same_socket(path: &Path, original: &fs::Metadata) -> io::Result<()> {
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
        // If a new launcher owns the directory, let it handle any stale name.
        if let Some(parent) = self.path.parent()
            && let Ok(dir) = fs::File::open(parent)
            && dir.try_lock().is_ok()
        {
            let _ = remove_same_socket(&self.path, &self.original);
        }
    }
}

pub async fn bind(variable: &'static str) -> io::Result<(UnixListener, BoundPath)> {
    let path = std::env::var_os(variable)
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other(format!("{variable} is required")))?;
    bind_path(path).await
}

async fn bind_path(path: PathBuf) -> io::Result<(UnixListener, BoundPath)> {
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
    let dir = fs::File::open(parent)?;
    dir.try_lock().map_err(io::Error::from)?;
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_socket() => {
            match timeout(Duration::from_secs(1), UnixStream::connect(&path)).await {
                Ok(Err(err)) if err.kind() == io::ErrorKind::ConnectionRefused => {
                    remove_same_socket(&path, &meta)?;
                }
                Ok(Err(err)) => return Err(err),
                _ => return Err(io::ErrorKind::AddrInUse.into()),
            }
        }
        Ok(_) => return Err(io::ErrorKind::AddrInUse.into()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let listener = UnixListener::bind(&path)?;
    let socket = BoundPath {
        original: fs::symlink_metadata(&path)?,
        path,
    };
    fs::set_permissions(&socket.path, fs::Permissions::from_mode(0o660))?;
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
        let lock = fs::File::open(&dir)?;
        lock.try_lock().map_err(io::Error::from)?;
        assert!(bind_path(path.clone()).await.is_err());
        assert!(path.exists());
        drop(lock);
        drop(bind_path(path.clone()).await?);
        assert!(!path.exists());
        fs::remove_dir(dir)
    }
}
