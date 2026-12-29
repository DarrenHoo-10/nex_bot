use super::*;
use std::{
    fs, io,
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path as FsPath, PathBuf},
};
use tokio::net::{UnixListener, UnixStream, unix::SocketAddr};

struct Listener(UnixListener, u32);
impl axum::serve::Listener for Listener {
    type Io = UnixStream;
    type Addr = SocketAddr;
    async fn accept(&mut self) -> (UnixStream, SocketAddr) {
        loop {
            match self.0.accept().await {
                Ok((socket, addr)) if socket.peer_cred().is_ok_and(|cred| cred.uid() == self.1) => {
                    return (socket, addr);
                }
                Ok(_) => {}
                Err(_) => tokio::time::sleep(Duration::from_millis(30)).await,
            }
        }
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.0.local_addr()
    }
}
struct Socket {
    path: PathBuf,
    dev: u64,
    ino: u64,
    held: Held,
}
struct Held {
    lock: fs::File,
    service_uid: u32,
    root_id: (u64, u64),
    lock_len: u64,
}
impl Held {
    fn check(&self, root: &FsPath) -> io::Result<()> {
        if root_id(root, self.service_uid)? != self.root_id
            || verify_lock(root, &self.lock, self.service_uid)? != self.lock_len
        {
            return Err(denied());
        }
        Ok(())
    }
    fn record(&mut self, root: &FsPath, cut: Uuid) -> io::Result<()> {
        self.check(root)?;
        window::consume(&mut self.lock, cut)?;
        self.lock_len = self.lock_len.checked_add(16).ok_or_else(denied)?;
        self.check(root)?;
        fs::File::open(root)?.sync_all()?;
        self.check(root)
    }
}
impl Socket {
    fn current(&self) -> io::Result<()> {
        self.held.check(self.path.parent().ok_or_else(denied)?)?;
        let m = self.path.symlink_metadata()?;
        if !m.file_type().is_socket()
            || m.nlink() != 1
            || m.mode() & 0o7777 != 0o600
            || m.uid() != self.held.service_uid
            || (m.dev(), m.ino()) != (self.dev, self.ino)
        {
            return Err(denied());
        }
        Ok(())
    }
}
impl Drop for Socket {
    fn drop(&mut self) {
        if self
            .path
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_socket() && (m.dev(), m.ino()) == (self.dev, self.ino))
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}
fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}
fn root_id(root: &FsPath, service_uid: u32) -> io::Result<(u64, u64)> {
    let meta = root.symlink_metadata()?;
    if !root.is_absolute()
        || !meta.is_dir()
        || meta.uid() != service_uid
        || meta.mode() & 0o7777 != 0o700
        || root
            .components()
            .any(|part| part == std::path::Component::ParentDir)
        || root
            .ancestors()
            .any(|p| p.symlink_metadata().map_or(true, |m| m.is_symlink()))
    {
        return Err(denied());
    }
    Ok((meta.dev(), meta.ino()))
}
fn verify_lock(root: &FsPath, lock: &fs::File, uid: u32) -> io::Result<u64> {
    let held = lock.metadata()?;
    let named = root.join("probes.sock.lock").symlink_metadata()?;
    if !held.is_file()
        || !named.is_file()
        || held.uid() != uid
        || named.uid() != uid
        || held.nlink() != 1
        || named.nlink() != 1
        || held.mode() & 0o7777 != 0o600
        || named.mode() & 0o7777 != 0o600
        || held.len() != named.len()
        || (held.dev(), held.ino()) != (named.dev(), named.ino())
    {
        return Err(denied());
    }
    Ok(held.len())
}
async fn hold(root: &FsPath, service_uid: u32) -> io::Result<Held> {
    let root_id = root_id(root, service_uid)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .mode(0o600)
        .open(root.join("probes.sock.lock"))?;
    let meta = lock.metadata()?;
    if !meta.is_file() || meta.uid() != service_uid || meta.nlink() != 1 || meta.mode() & 0o077 != 0
    {
        return Err(denied());
    }
    lock.try_lock().map_err(io::Error::from)?;
    let lock_len = verify_lock(root, &lock, service_uid)?;
    let held = Held {
        root_id,
        service_uid,
        lock,
        lock_len,
    };
    held.check(root)?;
    let path = root.join("probes.sock");
    match path.symlink_metadata() {
        Ok(m) if m.file_type().is_socket() && m.uid() == service_uid => {
            if !matches!(timeout(Duration::from_secs(1),UnixStream::connect(&path)).await,
                Ok(Err(e)) if e.kind()==io::ErrorKind::ConnectionRefused)
            {
                return Err(io::ErrorKind::AddrInUse.into());
            }
            let stale = path.symlink_metadata()?;
            if !stale.file_type().is_socket()
                || stale.uid() != service_uid
                || (m.dev(), m.ino()) != (stale.dev(), stale.ino())
            {
                return Err(denied());
            }
            held.check(root)?;
            fs::remove_file(&path)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        _ => return Err(denied()),
    }
    held.check(root)?;
    Ok(held)
}

fn bind(held: Held, root: &FsPath, controller_uid: u32) -> io::Result<(Listener, Socket)> {
    held.check(root)?;
    let path = root.join("probes.sock");
    let socket = UnixListener::bind(&path)?;
    let meta = path.symlink_metadata()?;
    let guard = Socket {
        path: path.clone(),
        dev: meta.dev(),
        ino: meta.ino(),
        held,
    };
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    guard.current()?;
    Ok((Listener(socket, controller_uid), guard))
}

pub async fn serve<P: Ports>(
    channel: Channel<P>,
    root: &FsPath,
    service_uid: u32,
    controller_uid: u32,
) -> io::Result<()> {
    channel.wait_for_issue().await?;
    let held = hold(root, service_uid).await?;
    if channel.gate.is_some() {
        // Neither a socket nor a backlog is exposed before the unique
        // database insert has been synchronously committed. No retries.
        channel.consume_window().await?;
    }
    serve_held(channel, root, controller_uid, held).await
}

async fn serve_held<P: Ports>(
    mut channel: Channel<P>,
    root: &FsPath,
    controller_uid: u32,
    mut held: Held,
) -> io::Result<()> {
    if channel.gate.is_some() {
        held.record(root, channel.cut.permit.cut_id)?;
    }
    channel.recheck_open().await?;
    let (listener, guard) = bind(held, root, controller_uid)?;
    guard.current()?;
    let guard = Arc::new(guard);
    let pinned = Arc::downgrade(&guard);
    channel.listener_check = Some(Arc::new(move || {
        pinned.upgrade().is_some_and(|s| s.current().is_ok())
    }));
    let result = lifecycle::listen(listener, Arc::new(channel)).await;
    drop(guard);
    result
}

// The no-database signed transport fixture exercises the Unix listener
// independently of the real PG admission test below.
#[cfg(test)]
pub(super) async fn transport_fixture<P: Ports>(
    channel: Channel<P>,
    root: &FsPath,
    uid: u32,
) -> io::Result<()> {
    assert!(channel.authority.is_none());
    serve_held(channel, root, uid, hold(root, uid).await?).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn locked_name_and_open_descriptor_must_remain_the_same_object() {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("l{:016x}", Uuid::new_v4().as_u128() as u64));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let uid = root.metadata().unwrap().uid();
        let (listener, mut guard) = bind(hold(&root, uid).await.unwrap(), &root, uid).unwrap();
        let lock = root.join("probes.sock.lock");
        let other = root.join("duplicate");
        guard.current().unwrap();
        fs::hard_link(&lock, &other).unwrap();
        assert!(guard.current().is_err());
        fs::remove_file(&other).unwrap();
        guard.current().unwrap();
        guard.held.record(&root, Uuid::new_v4()).unwrap();
        guard.current().unwrap();
        guard.held.lock.set_len(0).unwrap();
        assert!(guard.current().is_err());
        fs::remove_file(&lock).unwrap();
        assert!(guard.current().is_err());
        let replaced = fs::OpenOptions::new()
            .create_new(true)
            .mode(0o600)
            .write(true)
            .open(&lock)
            .unwrap();
        replaced.set_len(16).unwrap();
        assert!(guard.current().is_err());
        drop(replaced);
        drop(listener);
        drop(guard);
        fs::remove_file(lock).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
