//! An optional, one-shot probe window. The five-field permit is still the
//! only launch authority. Nothing here is needed to start the original Node.
use super::*;
use std::{
    fs,
    io::{Read, Write},
    path::PathBuf,
};

const NAME: &str = "probe-window.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Open,
    Closing,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    version: u8,
    cut_id: Uuid,
    cut_epoch: u64,
    host_boot: Uuid,
    boot: Uuid,
    issued_ms: i64,
    probe_deadline_ms: i64,
    state: Stage,
}

impl Marker {
    fn from_state(s: &State) -> Result<Self> {
        let w = s.probe_window.ok_or(Failure::Stale)?;
        let host_boot = w.host_boot.ok_or(Failure::Stale)?;
        if host_boot.is_nil()
            || w.boot.is_nil()
            || w.cut_id.is_nil()
            || w.cut_epoch == 0
            || s.rollback_id.is_some()
            || (w.cut_id, w.cut_epoch, w.boot) != (s.cut_id, s.cut_epoch, s.boot)
            || w.opened_ms <= 0
            || !(1..=ProbeWindow::MAX_MS).contains(&w.probe_deadline_ms.saturating_sub(w.opened_ms))
        {
            return Err(Failure::Stale);
        }
        Ok(Self {
            version: 1,
            cut_id: w.cut_id,
            cut_epoch: w.cut_epoch,
            host_boot,
            boot: w.boot,
            issued_ms: w.opened_ms,
            probe_deadline_ms: w.probe_deadline_ms,
            state: Stage::Open,
        })
    }
    fn live(&self, host: Uuid, at: i64) -> bool {
        self.host_boot == host && (self.issued_ms..self.probe_deadline_ms).contains(&at)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Issued {
    marker: Marker,
    run: Uuid,
    release: String,
    edge: Uuid,
    wid: Uuid,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    cut_id: Uuid,
    epoch: u64,
    wid: Uuid,
    run: Uuid,
    release: String,
    observed_ms: i64,
    #[serde(deserialize_with = "files::named")]
    data: Closed,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Closed {
    closed: bool,
    boot: Uuid,
    host_boot: Uuid,
    listener_pid: u32,
    remaining_rows: u64,
    live_sessions: u64,
}

impl Issued {
    fn check(&self, s: &State) -> Result<()> {
        if self.marker != Marker::from_state(s)?
            || self.run.is_nil()
            || self.release != s.release
            || self.edge != s.edge
            || self.wid != s.wid
        {
            return Err(Failure::Stale);
        }
        Ok(())
    }
    fn verify(&self, r: &Receipt) -> Result<()> {
        let m = &self.marker;
        if !r.data.closed
            || r.data.boot != m.boot
            || r.data.host_boot != m.host_boot
            || r.data.listener_pid <= 1
            || r.data.remaining_rows != 0
            || r.data.live_sessions != 0
            || r.cut_id != m.cut_id
            || r.epoch != m.cut_epoch
            || r.run != self.run
            || r.wid != self.wid
            || r.release != self.release
            || !(m.issued_ms..m.probe_deadline_ms).contains(&r.observed_ms)
        {
            return Err(Failure::Uncertain);
        }
        Ok(())
    }
}

// The isolated driver supplies a stable synthetic host identity; it still
// exercises the same issuance, binding and clock checks as the real driver.
#[cfg(test)]
pub(crate) fn host_boot() -> Result<Uuid> {
    static HOST: std::sync::OnceLock<Uuid> = std::sync::OnceLock::new();
    Ok(*HOST.get_or_init(Uuid::new_v4))
}
#[cfg(not(test))]
pub(crate) fn host_boot() -> Result<Uuid> {
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "kern.bootsessionuuid"])
            .output()
            .map_err(|_| Failure::Process)?;
        if out.status.success() {
            return std::str::from_utf8(&out.stdout)
                .ok()
                .and_then(|v| Uuid::parse_str(v.trim()).ok())
                .filter(|v| !v.is_nil())
                .ok_or(Failure::Process);
        }
    }
    Err(Failure::Process)
}

pub(crate) fn permits(base: &Path) -> Result<PathBuf> {
    let path = base.join("permits");
    if !base.is_absolute()
        || !path
            .ancestors()
            .all(|p| p.symlink_metadata().is_ok_and(|m| m.is_dir()))
    {
        return Err(Failure::Permission);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        for dir in [base, path.as_path()] {
            let m = dir.symlink_metadata().map_err(|_| Failure::Permission)?;
            if m.uid() != 0 || m.mode() & 0o022 != 0 {
                return Err(Failure::Permission);
            }
        }
    }
    Ok(path)
}

pub(crate) fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    let mut op = fs::OpenOptions::new();
    op.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        op.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Ok(m) if m.is_file() => (),
        _ => return Err(Failure::Permission),
    }
    let file = op.open(path).map_err(|_| Failure::Permission)?;
    let m = file.metadata().map_err(|_| Failure::Permission)?;
    if !m.is_file() || m.len() > 4096 {
        return Err(Failure::Permission);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.uid() != 0 || m.nlink() != 1 || m.mode() & 0o7777 != 0o644 {
            return Err(Failure::Permission);
        }
    }
    let mut bytes = Vec::new();
    file.take(4097)
        .read_to_end(&mut bytes)
        .map_err(|_| Failure::Permission)?;
    if bytes.len() as u64 != m.len() {
        return Err(Failure::Stale);
    }
    Ok(Some(bytes))
}

fn save(dir: &Path, marker: Marker) -> Result<()> {
    save_bound(dir, NAME, &marker)
}

pub(crate) fn save_bound(dir: &Path, name: &str, marker: &impl Serialize) -> Result<()> {
    let tmp = dir.join(Uuid::new_v4().to_string());
    let _clean = files::Temporary::file(tmp.clone());
    let mut f = files::create(&tmp)?;
    serde_json::to_writer(&mut f, &marker).map_err(|_| Failure::Disk)?;
    f.flush().map_err(|_| Failure::Disk)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(fs::Permissions::from_mode(0o644))
            .map_err(|_| Failure::Permission)?;
    }
    files::full_sync(&f).map_err(|_| Failure::Disk)?;
    drop(f);
    fs::rename(tmp, dir.join(name)).map_err(|_| Failure::Disk)?;
    files::sync_dir(dir)
}

fn marker(dir: &Path) -> Result<Option<Marker>> {
    read(&dir.join(NAME))?
        .map(|raw| serde_json::from_slice(&raw).map_err(|_| Failure::Stale))
        .transpose()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Permit {
    Gateway,
    Workspace,
}

fn mode(base: &Path, name: &str, s: &State, host: Uuid) -> Result<String> {
    let bytes = read(&permits(base)?.join(name))?.ok_or(Failure::Permission)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| Failure::Permission)?;
    let fields: Vec<_> = text
        .strip_suffix('\n')
        .ok_or(Failure::Permission)?
        .split(' ')
        .collect();
    let [mode, cut, epoch, machine, boot] = fields.as_slice() else {
        return Err(Failure::Permission);
    };
    if host.is_nil()
        || s.rollback_id.is_some()
        || s.boot.is_nil()
        || s.cut_id.is_nil()
        || s.cut_epoch == 0
        || *cut != s.cut_id.to_string()
        || *epoch != s.cut_epoch.to_string()
        || *boot != s.boot.to_string()
        || !machine.eq_ignore_ascii_case(&host.to_string())
    {
        return Err(Failure::Stale);
    }
    Ok((*mode).to_owned())
}

#[cfg(unix)]
pub(crate) fn service_permit(base: &Path, s: &State, host: Uuid) -> Result<Permit> {
    if mode(base, "node-mode", s, host)? != "legacy-only" {
        return Err(Failure::Permission);
    }
    permit(base, s, host)
}

pub(crate) fn permit(base: &Path, s: &State, host: Uuid) -> Result<Permit> {
    match mode(base, "first-cut", s, host)?.as_str() {
        "gateway" => Ok(Permit::Gateway),
        "workspace" => Ok(Permit::Workspace),
        _ => Err(Failure::Permission),
    }
}

#[cfg(unix)]
pub(crate) fn sampling(base: &Path, s: &State, host: Uuid) -> Result<()> {
    let expected = Marker::from_state(s)?;
    if !s.pending
        || matches!(s.next, Step::Archive | Step::Complete)
        || !expected.live(host, now())
        || marker(&permits(base)?)? != Some(expected)
    {
        return Err(Failure::Window);
    }
    let issued: Issued = files::json(
        &base
            .join("control")
            .join(s.cut_id.to_string())
            .join("probe-issued.json"),
    )?;
    issued.check(s)
}
/// Only the journal's first transition to a pending StartPublic may
/// prepare a run. Publication happens strictly after the journal commit.
/// A crash before commit can leave private files, never a public marker.
pub(super) fn reserve(root: &Path, s: &State) -> Result<()> {
    if s.next != Step::StartPublic || !s.pending || s.rollback_id.is_some() {
        return Err(Failure::Stale);
    }
    let batch = files::generation(root, s)?;
    let record = batch.join("probe-issued.json");
    let marker = Marker::from_state(s)?;
    if files::armed(&record)? {
        let old: Issued = files::json(&record)?;
        if old.marker.cut_id != s.cut_id
            || old.marker.boot != s.boot
            || old.marker.cut_epoch != s.cut_epoch
            || old.release != s.release
            || old.edge != s.edge
            || old.wid != s.wid
            || old.run.is_nil()
            || read(&batch.join(unpublished(&old)))?.as_deref()
                != Some(
                    serde_json::to_vec(&old.marker)
                        .map_err(|_| Failure::Journal)?
                        .as_slice(),
                )
        {
            return Err(Failure::Uncertain);
        }
        if old.marker == marker {
            return Ok(());
        }
    }
    let issued = Issued {
        marker,
        run: Uuid::new_v4(),
        release: s.release.clone(),
        edge: s.edge,
        wid: s.wid,
    };
    save_bound(&batch, &unpublished(&issued), &issued.marker)?;
    files::save(&record, &issued)
}

pub(super) fn issue(base: &Path, s: &State, host: Uuid) -> Result<()> {
    if s.next != Step::StartPublic || !s.pending || permit(base, s, host)? != Permit::Gateway {
        return Err(Failure::Stale);
    }
    let marker_from_journal = Marker::from_state(s)?;
    if !marker_from_journal.live(host, now()) {
        return Err(Failure::Window);
    }
    let dir = permits(base)?;
    let batch = base.join("control").join(s.cut_id.to_string());
    files::private(&batch, true)?;
    let record = batch.join("probe-issued.json");
    if !files::armed(&record)? {
        return Err(Failure::Uncertain);
    }
    let issued: Issued = files::json(&record)?;
    issued.check(s)?;
    publish_once(&batch, &dir, &issued, host)
}

fn unpublished(issued: &Issued) -> String {
    format!("probe-unpublished-{}.json", issued.run)
}

fn publish_once(batch: &Path, dir: &Path, issued: &Issued, host: Uuid) -> Result<()> {
    let from = batch.join(unpublished(issued));
    let current = marker(dir)?;
    let pending = read(&from)?;
    if current == Some(issued.marker) && pending.is_none() {
        return Ok(());
    }
    if current
        .is_some_and(|m| m.cut_id == issued.marker.cut_id || m.cut_epoch >= issued.marker.cut_epoch)
        || pending.as_deref()
            != Some(
                serde_json::to_vec(&issued.marker)
                    .map_err(|_| Failure::InvalidConfig)?
                    .as_slice(),
            )
    {
        return Err(Failure::Uncertain);
    }
    if !issued.marker.live(host, now()) {
        return Err(Failure::Window);
    }
    fs::rename(from, dir.join(NAME)).map_err(|_| Failure::Disk)?;
    files::sync_dir(dir)?;
    files::sync_dir(batch)?;
    if marker(dir)? != Some(issued.marker) {
        return Err(Failure::Uncertain);
    }
    Ok(())
}

#[derive(Deserialize)]
struct ShutdownReply(#[serde(deserialize_with = "files::named")] Receipt);

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Listener {
    cut_id: Uuid,
    epoch: u64,
    boot: Uuid,
    host_boot: Uuid,
    run: Uuid,
    pid: u32,
    dev: u64,
    ino: u64,
}

fn listener(batch: &Path, issued: &Issued, observed: Option<(u32, u64, u64)>) -> Result<u32> {
    let pin = batch.join("probe-closing-process.json");
    let m = &issued.marker;
    if !files::armed(&pin)? {
        let (pid, dev, ino) = observed.ok_or(Failure::Uncertain)?;
        if pid <= 1 || ino == 0 {
            return Err(Failure::Uncertain);
        }
        files::save(
            &pin,
            &Listener {
                cut_id: m.cut_id,
                epoch: m.cut_epoch,
                boot: m.boot,
                host_boot: m.host_boot,
                run: issued.run,
                pid,
                dev,
                ino,
            },
        )?;
    }
    let stored: Listener = files::json(&pin)?;
    if stored.cut_id != m.cut_id
        || stored.epoch != m.cut_epoch
        || stored.boot != m.boot
        || stored.host_boot != m.host_boot
        || stored.run != issued.run
        || stored.pid <= 1
        || stored.ino == 0
        || observed.is_some_and(|id| id != (stored.pid, stored.dev, stored.ino))
    {
        return Err(Failure::Uncertain);
    }
    Ok(stored.pid)
}

fn verify_pinned(batch: &Path, issued: &Issued, r: &Receipt) -> Result<()> {
    issued.verify(r)?;
    if listener(batch, issued, None)? != r.data.listener_pid {
        return Err(Failure::Uncertain);
    }
    Ok(())
}

pub(super) fn close(root: &Path, site: &host::Site, s: &State) -> Result<()> {
    site.bind(s)?;
    if root != Path::new(site.mode.targets().base).join("control") {
        return Err(Failure::Permission);
    }
    let durable = Journal::read(root)?;
    if durable.next != Step::Archive
        || !durable.pending
        || durable.rollback_id.is_some()
        || (
            durable.cut_id,
            durable.cut_epoch,
            durable.probe_window,
            durable.boot,
        ) != (s.cut_id, s.cut_epoch, s.probe_window, s.boot)
    {
        return Err(Failure::Stale);
    }
    #[cfg(unix)]
    let started = std::time::Instant::now();
    close_with(root, s, host_boot()?, |request| {
        #[cfg(unix)]
        {
            let endpoint = crate::probes::endpoint::Endpoint::service(
                root,
                site,
                s,
                crate::probes::endpoint::Socket::Window,
            )?;
            let batch = root.join(s.cut_id.to_string());
            let identity = endpoint.process_binding(site)?;
            let issued: Issued = files::json(&batch.join("probe-issued.json"))?;
            issued.check(s)?;
            listener(&batch, &issued, Some(identity))?;
            let receipt = postgres::run(async {
                use std::time::Duration;
                tokio::time::timeout(
                    Duration::from_secs(7).saturating_sub(started.elapsed()),
                    async {
                        let pool = site.postgres.source.pool().await?;
                        let fences = crate::site::health::shutdown_fences(&pool, s).await?;
                        let ShutdownReply(r) = tokio::time::timeout(
                            Duration::from_secs(3),
                            endpoint.post("shutdown", request),
                        )
                        .await
                        .map_err(|_| Failure::Uncertain)?
                        .map_err(|_| Failure::Uncertain)?;
                        if r.data.listener_pid != identity.0
                            || crate::site::health::shutdown_fences(&pool, s).await? != fences
                        {
                            return Err(Failure::Uncertain);
                        }
                        Ok(r)
                    },
                )
                .await
                .map_err(|_| Failure::Uncertain)?
            })?;
            if endpoint.process_binding(site)? != identity
                || started.elapsed() > std::time::Duration::from_secs(7)
                || receipt.data.host_boot != host_boot()?
            {
                return Err(Failure::Uncertain);
            }
            Ok(receipt)
        }
        #[cfg(not(unix))]
        {
            let _ = request;
            Err(Failure::Permission)
        }
    })
}

fn close_with(
    root: &Path,
    s: &State,
    host: Uuid,
    send: impl FnOnce(serde_json::Value) -> Result<Receipt>,
) -> Result<()> {
    if s.next != Step::Archive || !s.pending || s.rollback_id.is_some() {
        return Err(Failure::Stale);
    }
    let base = root.parent().ok_or(Failure::Permission)?;
    let dir = permits(base)?;
    let batch = root.join(s.cut_id.to_string());
    let record = batch.join("probe-issued.json");
    if !files::armed(&record)? {
        return Err(Failure::Uncertain);
    }
    let issued: Issued = files::json(&record)?;
    issued.check(s)?;
    let original = issued.marker;
    let current = marker(&dir)?.ok_or(Failure::Uncertain)?;
    if (Marker {
        state: Stage::Open,
        ..current
    }) != original
    {
        return Err(Failure::Stale);
    }
    let receipt = batch.join("probe-closed.json");
    if files::armed(&receipt)? {
        verify_pinned(&batch, &issued, &files::json(&receipt)?)?;
        if current.state == Stage::Closed {
            return Ok(());
        }
        if current.state != Stage::Closing {
            return Err(Failure::Uncertain);
        }
    } else {
        if current.state == Stage::Closed {
            return Err(Failure::Uncertain);
        }
        if current.state == Stage::Open {
            save(
                &dir,
                Marker {
                    state: Stage::Closing,
                    ..original
                },
            )?;
        }
        let before = now();
        if !original.live(host, before) || permit(base, s, host)? != Permit::Workspace {
            return Err(Failure::Uncertain);
        }
        let r = send(
            serde_json::json!({"version":2,"cut_id":s.cut_id,"cut_epoch":s.cut_epoch,"epoch":s.cut_epoch,
            "rollback_id":null,"release":s.release,"edge":s.edge,"run":issued.run,"wid":s.wid,"step":"archive","details":{"boot":original.boot,"host_boot":original.host_boot}}),
        )?;
        verify_pinned(&batch, &issued, &r)?;
        let after = now();
        let closing = Marker {
            state: Stage::Closing,
            ..original
        };
        if marker(&dir)? != Some(closing)
            || !original.live(host, after)
            || !(before..=after).contains(&r.observed_ms)
            // Dispatch already happened. Revocation or an unreadable permit
            // now leaves the drain unconfirmed; never persist this reply.
            || permit(base, s, host) != Ok(Permit::Workspace)
        {
            return Err(Failure::Uncertain);
        }
        files::save(&receipt, &r)?;
    }
    save(
        &dir,
        Marker {
            state: Stage::Closed,
            ..original
        },
    )
}

#[cfg(test)]
mod tests;
