use core_service::{http, router};
use std::io;
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> io::Result<()> {
    let shutdown = CancellationToken::new();
    #[cfg(unix)]
    let (listener, _socket) = private_socket::bind()?;
    // Windows development only. The production listener is a private socket.
    #[cfg(not(unix))]
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 8801)).await?;
    http::serve(
        listener,
        router(http::AppState::locked(shutdown.clone())),
        shutdown,
    )
    .await
}

#[cfg(unix)]
mod private_socket {
    use std::{
        fs, io,
        os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
        path::PathBuf,
    };
    use tokio::net::UnixListener;

    pub struct BoundPath {
        path: PathBuf,
        original: fs::Metadata,
    }

    impl Drop for BoundPath {
        fn drop(&mut self) {
            // Never remove another process's listener, even during shutdown.
            if let Ok(entry) = fs::symlink_metadata(&self.path)
                && entry.file_type().is_socket()
                && (entry.dev(), entry.ino()) == (self.original.dev(), self.original.ino())
            {
                let _ = fs::remove_file(&self.path);
            }
        }
    }

    pub fn bind() -> io::Result<(UnixListener, BoundPath)> {
        let path = std::env::var_os("CORE_SERVICE_SOCKET")
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other("CORE_SERVICE_SOCKET is required"))?;
        let parent = path
            .parent()
            .filter(|p| p.is_absolute())
            .ok_or_else(|| io::Error::other("private socket must use an absolute path"))?;
        if fs::metadata(parent)?.mode() & 0o027 != 0 {
            return Err(io::Error::other("socket directory must be private"));
        }
        let listener = UnixListener::bind(&path)?;
        let socket = BoundPath {
            original: fs::symlink_metadata(&path)?,
            path,
        };
        fs::set_permissions(&socket.path, fs::Permissions::from_mode(0o660))?;
        Ok((listener, socket))
    }
}
