//! Pinned local installation. This is separate from local-compose's test
//! database and loopback issuer. Never materialize credentials in logs.
use core_domain::domains::identity::now;
use core_domain::site::{self, Permit, Phase, Role, WindowGuard};
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}
fn fixed(file: &Path) -> io::Result<()> {
    if !file.is_absolute()
        || file
            .components()
            .any(|t| matches!(t, std::path::Component::ParentDir))
        || file
            .ancestors()
            .any(|p| p.symlink_metadata().map_or(true, |m| m.is_symlink()))
    {
        return Err(denied());
    }
    Ok(())
}
fn regular(path: &Path, uid: u32, mode: Option<u32>, max: u64) -> io::Result<Zeroizing<Vec<u8>>> {
    fixed(path)?;
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let m = f.metadata()?;
    if !m.is_file()
        || m.uid() != uid
        || m.nlink() != 1
        || m.len() == 0
        || m.len() > max
        || mode.map_or(m.mode() & 0o022 != 0, |v| m.mode() & 0o7777 != v)
    {
        return Err(denied());
    }
    let mut bytes = Zeroizing::new(Vec::new());
    f.take(max + 1).read_to_end(&mut bytes)?;
    let after = path.symlink_metadata()?;
    if bytes.len() as u64 != m.len()
        || (
            after.dev(),
            after.ino(),
            after.mode(),
            after.uid(),
            after.nlink(),
        ) != (m.dev(), m.ino(), m.mode(), uid, 1)
    {
        return Err(denied());
    }
    Ok(bytes)
}
fn directory(path: &Path, uid: u32, mode: Option<u32>) -> io::Result<()> {
    fixed(path)?;
    let m = path.symlink_metadata()?;
    if !m.is_dir()
        || m.uid() != uid
        || mode.map_or(m.mode() & 0o022 != 0, |n| m.mode() & 0o7777 != n)
    {
        return Err(denied());
    }
    Ok(())
}
fn sys(path: &str, args: &[&str]) -> io::Result<String> {
    let r = std::process::Command::new(path)
        .args(args)
        .env_clear()
        .output()?;
    if !r.status.success() || r.stdout.len() > 80 {
        return Err(denied());
    }
    Ok(std::str::from_utf8(&r.stdout)
        .map_err(|_| denied())?
        .trim()
        .into())
}
fn service_uid(role: Role) -> io::Result<u32> {
    let name = if role == Role::Edge {
        "_nex_edge"
    } else {
        "_nex_work"
    };
    sys("/usr/bin/id", &["-u", name])?
        .parse::<u32>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(denied)
}
fn host_boot() -> io::Result<Uuid> {
    Uuid::parse_str(&sys("/usr/sbin/sysctl", &["-n", "kern.bootsessionuuid"])?)
        .map_err(|_| denied())
}

#[derive(Clone)]
pub struct Launch {
    pub base: PathBuf,
    pub role: Role,
    pub uid: u32,
    pub permit: Permit,
    pub revoked: CancellationToken,
    pub temporary: CancellationToken,
    window: Arc<Mutex<Option<WindowGuard>>>,
    mode: Arc<Mutex<Permit>>,
}
impl Launch {
    pub fn peer_uid(&self, role: Role) -> io::Result<u32> {
        service_uid(role)
    }
    pub fn load(role: Role) -> io::Result<Self> {
        let file = std::env::var_os("CORE_PERMIT_FILE")
            .map(PathBuf::from)
            .ok_or_else(denied)?;
        let base = site::base(&file).ok_or_else(denied)?;
        let uid = service_uid(role)?;
        if sys("/usr/bin/id", &["-u"])? != uid.to_string() {
            return Err(denied());
        }
        for (path, mode) in [
            ("", 0o700),
            ("permits", 0o755),
            ("config", 0o711),
            ("run", 0o755),
            ("recovery", 0o711),
        ] {
            directory(&base.join(path), 0, Some(mode))?;
        }
        directory(&base.join("current"), 0, None)?;
        let permit = Permit::parse(&regular(&file, 0, Some(0o644), 256)?, role, host_boot()?)
            .ok_or_else(denied)?;
        let window = regular(
            &base.join("permits/probe-window.json"),
            0,
            Some(0o644),
            1024,
        )
        .ok()
        .and_then(|v| WindowGuard::at_start(permit, &v, now(), Instant::now()));
        let revoked = CancellationToken::new();
        let temporary = revoked.child_token();
        if window.is_none() {
            temporary.cancel();
        }
        Ok(Self {
            base,
            role,
            uid,
            permit,
            revoked,
            temporary,
            window: Arc::new(Mutex::new(window)),
            mode: Arc::new(Mutex::new(permit)),
        })
    }
    pub fn config<T: serde::de::DeserializeOwned>(&self) -> io::Result<T> {
        let file = self.role.config(&self.base, self.permit.cut_id);
        let name = if self.role == Role::Edge {
            "CORE_EDGE_CONFIG"
        } else {
            "CORE_SERVICE_CONFIG"
        };
        for k in ["CORE_CONFIG_FILE", name] {
            if std::env::var_os(k).as_deref() != Some(file.as_os_str()) {
                return Err(denied());
            }
        }
        let m = file.symlink_metadata()?.mode() & 0o7777;
        if !matches!(m, 0o400 | 0o600) {
            return Err(denied());
        }
        serde_json::from_slice(&regular(&file, self.uid, Some(m), 4 * 1024 * 1024)?)
            .map_err(|_| denied())
    }
    pub fn release(&self, expected: &str, ui: Option<&Path>) -> io::Result<()> {
        use site::release::{self, Manifest};
        let current = self.base.join("current");
        let path = current.join("manifest.json");
        let bytes = regular(&path, 0, None, release::MANIFEST_BYTES)?;
        let manifest = Manifest::pinned(&bytes, expected)?;
        if ui.is_some() != (self.role == Role::Edge)
            || path.symlink_metadata()?.mode() & 0o7000 != 0
        {
            return Err(denied());
        }
        release::check_acl(&[current, path])?;
        if let Some(ui) = ui {
            release::check_acl(&[ui.to_owned()])?;
            manifest.verify_ui(
                ui,
                |dir| {
                    directory(dir, 0, None)?;
                    if dir.symlink_metadata()?.mode() & 0o7001 != 1 {
                        return Err(denied());
                    }
                    Ok(())
                },
                |file| {
                    fixed(file)?;
                    let f = fs::OpenOptions::new()
                        .read(true)
                        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                        .open(file)?;
                    let m = f.metadata()?;
                    if !m.is_file() || m.uid() != 0 || m.nlink() != 1 || m.mode() & 0o7026 != 4 {
                        return Err(denied());
                    }
                    Ok(f)
                },
            )?;
        }
        let role = self.role.name();
        directory(
            &self.base.join("recovery").join(role),
            self.uid,
            Some(0o700),
        )?;
        if self.role == Role::Edge {
            directory(&self.base.join("run/probes"), self.uid, Some(0o700))?;
        }
        Ok(())
    }
    pub fn config_bytes(&self, path: &Path, limit: u64) -> io::Result<Zeroizing<Vec<u8>>> {
        let mode = path.symlink_metadata()?.mode() & 0o7777;
        if !matches!(mode, 0o400 | 0o600) {
            return Err(denied());
        }
        regular(path, self.uid, Some(mode), limit)
    }
    pub fn private_bytes(&self, file: &Path, limit: u64) -> io::Result<Zeroizing<Vec<u8>>> {
        regular(file, self.uid, Some(0o600), limit)
    }
    pub fn keys<const N: usize>(&self, files: [&Path; N]) -> io::Result<Zeroizing<[[u8; 32]; N]>> {
        let mut keys = Zeroizing::new([[0u8; 32]; N]);
        for (i, path) in files.into_iter().enumerate() {
            let bytes = self.private_bytes(path, 32)?;
            if bytes.len() != 32
                || bytes.iter().all(|&b| b == 0)
                || keys[..i].iter().any(|k| k.as_slice() == bytes.as_slice())
            {
                return Err(denied());
            }
            keys[i].copy_from_slice(&bytes);
        }
        Ok(keys)
    }
    pub fn listener(&self, name: &str, path: &Path) -> io::Result<()> {
        if std::env::var_os(name).as_deref() != Some(path.as_os_str()) {
            return Err(denied());
        }
        directory(path.parent().ok_or_else(denied)?, self.uid, Some(0o750))
    }
    pub fn postgres(&self, cfg: &site::config::Postgres) -> io::Result<()> {
        let uid = sys("/usr/bin/id", &["-u", "_nex_pg"])?
            .parse::<u32>()
            .map_err(|_| denied())?;
        if uid == 0 || uid == self.uid || cfg.socket != self.base.join("run/pg") {
            return Err(denied());
        }
        directory(&cfg.socket, uid, Some(0o750))?;
        self.peer_socket(
            &cfg.socket.join(format!(".s.PGSQL.{}", cfg.port)),
            uid,
            0o770,
        )
    }
    pub fn peer_socket(&self, path: &Path, uid: u32, mode: u32) -> io::Result<()> {
        fixed(path)?;
        let m = path.symlink_metadata()?;
        if !m.file_type().is_socket() || m.uid() != uid || m.mode() & 0o7777 != mode {
            return Err(denied());
        }
        Ok(())
    }
    pub fn current(&self) -> io::Result<Permit> {
        if self.revoked.is_cancelled() {
            return Err(denied());
        }
        let mut prior = self.mode.lock().map_err(|_| denied())?;
        let p = regular(&self.base.join("permits/first-cut"), 0, Some(0o644), 256)
            .ok()
            .and_then(|v| Permit::parse(&v, self.role, self.permit.host_boot))
            .filter(|p| prior.continues(p));
        if let Some(p) = p {
            *prior = p;
            Ok(p)
        } else {
            self.revoked.cancel();
            Err(denied())
        }
    }
    pub fn phase(&self) -> Phase {
        // Check the service permit even when the temporary window is over.
        if self.current().is_err() || self.temporary.is_cancelled() {
            return Phase::Closed;
        }
        self.observation()
            .filter(|(_, issued, deadline)| (*issued..*deadline).contains(&now()))
            .map_or(Phase::Closed, |(phase, ..)| phase)
    }
    /// Only the shutdown reader needs to distinguish a terminal failure
    /// from an explicit controller seal. Recheck the original protected file
    /// even if the service monitor noticed the seal first.
    pub fn window(&self) -> Option<(Phase, i64, i64)> {
        self.current().ok()?;
        self.observation()
    }
    fn observation(&self) -> Option<(Phase, i64, i64)> {
        let result = self.window.lock().ok().and_then(|mut holder| {
            let guard = holder.as_mut()?;
            let bytes = regular(
                &self.base.join("permits/probe-window.json"),
                0,
                Some(0o644),
                1024,
            )
            .ok();
            let phase = guard.observe(
                bytes.as_ref().map_or(&[][..], |raw| raw.as_slice()),
                now(),
                Instant::now(),
            )?;
            Some((phase, guard.issued_ms(), guard.deadline_ms()))
        });
        if matches!(result, None | Some((Phase::Closed, ..))) {
            self.temporary.cancel();
        }
        result
    }
    pub fn deadline(&self) -> Option<i64> {
        // Register the listener while waiting for a small clock correction.
        // Per-request checks and the G admission gate still wait for issuance.
        let (phase, _, deadline) = self.window()?;
        (phase != Phase::Closed && !self.temporary.is_cancelled()).then_some(deadline)
    }
    pub async fn guard(&self, work: impl Future<Output = io::Result<()>>) -> io::Result<()> {
        self.current()?;
        let monitor = async {
            loop {
                tokio::time::sleep(Duration::from_millis(200)).await;
                let launch = self.clone();
                if !matches!(
                    tokio::task::spawn_blocking(move || launch.phase()).await,
                    Ok(_)
                ) || self.revoked.is_cancelled()
                {
                    self.revoked.cancel();
                    break;
                }
            }
        };
        tokio::pin!(work);
        tokio::select! {r=&mut work=>r,()=monitor=>work.await}
    }
}
