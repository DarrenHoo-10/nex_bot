//! Only the root hook can measure the process table, original SQLite files,
//! disk and both live writers. No sample is stored in a service-readable file.
use super::*;
use std::os::unix::fs::MetadataExt;

pub(crate) struct Binding {
    pub root: PathBuf,
    pub cut: Uuid,
    pub epoch: u64,
    pub step: String,
    pub run: Uuid,
    pub edge: Uuid,
    pub wid: Uuid,
    pub release: String,
    pub snapshot: String,
    pub oid: i64,
    pub cluster: i64,
    pub listener: Option<u32>,
    pub active: Accounts,
    pub held: Accounts,
    pub timing: SampleTime,
}

pub(crate) fn publish(binding: Binding) -> Result<()> {
    let b = binding;
    b.timing.remaining(Instant::now())?;
    let site = Site::load(&b.root)?;
    let s = Journal::read(&b.root)?;
    site.bind(&s)?;
    if s.cut_id != b.cut
        || s.cut_epoch != b.epoch
        || s.wid != b.wid
        || s.edge != b.edge
        || s.release != b.release
        || s.primary.as_ref() != Some(&b.snapshot)
        || s.database_oid != Some(b.oid)
        || s.pg_system_id != Some(b.cluster)
        || !s.pending
        || s.rollback_id.is_some()
        || b.run.is_nil()
        || !matches!(
            s.next,
            Step::StartPublic
                | Step::ImportPrimary
                | Step::ActivatePrimary
                | Step::StartPrimary
                | Step::Observe
        )
        || serde_json::to_value(s.next).map_err(|_| Failure::Stale)? != b.step
    {
        return Err(Failure::Stale);
    }
    let mut ops = Operations::load(&b.root, &site)?;
    let scope = target::legacy_dir(&b.root, b.cut)?;
    ops.legacy_socket = scope.join(target::LEGACY_SOCKET);
    ops.legacy_directory = scope.join("legacy-directory.db");
    let dir = b.root.join(s.cut_id.to_string());
    let req = Request {
        version: 2,
        scope: "first-cut".into(),
        command: "probe".into(),
        root: b.root,
        state: s,
        epoch: b.epoch,
    };
    let session = Session {
        req: &req,
        site: &site,
        ops: &ops,
        machine: &Mac(site.mode),
        dir,
    };
    let seen = session.processes_now()?;
    if seen.traffic != Traffic::Gateway
        || b.listener.is_some() && b.listener != seen.owner
        || b.listener.is_none() && req.state.next != Step::Observe
    {
        return Err(Failure::SingleWriter);
    }
    let (_, actual) = session.probe_context(Traffic::Gateway)?;
    if actual.active != b.active || actual.held != b.held {
        return Err(Failure::Isolation);
    }
    session.gateway_measurement(&seen, b.timing, Some(b.run))?;
    let (_, after) = session.probe_context(Traffic::Gateway)?;
    if actual != after {
        return Err(Failure::Isolation);
    }
    Ok(())
}

pub(super) fn job_generation(session: &Session<'_>, seen: &Observed) -> Result<Vec<String>> {
    let m = session.machine;
    let base = Path::new(m.targets().base);
    let pg = &session.site.postgres.source;
    let pg_path = pg.socket.join(format!(".s.PGSQL.{}", pg.port));
    let mut generations = Vec::new();
    let mut ids = BTreeSet::new();
    let rows = system::processes(m)?;
    let pg_uid = m.probe_uid("_nex_pg")?;
    let edge_uid = m.probe_uid(&session.site.protection.edge.user)?;
    let work_uid = m.probe_uid(&session.site.protection.workspace.user)?;
    for (job, uid, file, sock) in [
        (
            0,
            edge_uid,
            base.join("current/bin/core-edge"),
            base.join("run/probes/health.sock"),
        ),
        (
            1,
            work_uid,
            base.join("current/bin/core-service"),
            session.ops.work_socket.clone(),
        ),
        (
            2,
            session.ops.uid,
            base.join("node/bin/node"),
            session.ops.legacy_socket.clone(),
        ),
        (
            3,
            pg_uid,
            PathBuf::from("/opt/homebrew/opt/postgresql@17/bin/postgres"),
            pg_path,
        ),
    ] {
        if job == 1 && seen.jobs[1].is_none() {
            continue;
        }
        let pid = seen.jobs[job]
            .filter(|p| *p > 1 && ids.insert(*p))
            .ok_or(Failure::SingleWriter)?;
        let row = rows
            .iter()
            .find(|r| r.pid == pid && r.uid == uid)
            .ok_or(Failure::SingleWriter)?;
        if uid == 0
            || (Path::new(&row.program) != file
                && (job != 3
                    || file.canonicalize().map_err(|_| Failure::Permission)?
                        != Path::new(&row.program)))
            || !system::sockets(m, &sock)?.contains(&pid)
        {
            return Err(Failure::SingleWriter);
        }
        let (code, line, err) = m.run("/bin/ps", &["-p", &pid.to_string(), "-o", "lstart="])?;
        if code != 0 || !err.is_empty() || line.trim().is_empty() || line.lines().count() != 1 {
            return Err(Failure::Uncertain);
        }
        let meta = sock.symlink_metadata().map_err(|_| Failure::Permission)?;
        use std::os::unix::fs::FileTypeExt;
        if !meta.file_type().is_socket() || meta.uid() != uid || meta.nlink() != 1 {
            return Err(Failure::Permission);
        }
        generations.push(format!(
            "{pid}/{}/{}/{}",
            meta.dev(),
            meta.ino(),
            line.trim()
        ));
    }
    Ok(generations)
}

pub(super) async fn resources(
    session: &Session<'_>,
    pool: &sqlx::PgPool,
    seen: &Observed,
    handles: u64,
) -> Result<Resources> {
    let (all,g,w,max):(i64,i64,i64,i64)=sqlx::query_as("SELECT count(*),
        count(*) FILTER(WHERE usename='nex_edge'),count(*) FILTER(WHERE usename='nex_workspace'),
        current_setting('max_connections')::bigint FROM pg_stat_activity WHERE backend_type='client backend'")
        .fetch_one(pool).await.map_err(postgres::pg)?;
    if max != 24 || g < 1 || w < 0 || all < g + w || seen.jobs[1].is_some() != (w > 0) {
        return Err(Failure::Health);
    }
    let (disk, free) = backup::space(&session.req.root)?;
    let margin = (10 * 1024u64.pow(3)).max(disk.div_ceil(100).saturating_mul(15));
    let mut usage = BTreeMap::new();
    let mut limits = BTreeMap::new();
    for (name, used, limit) in [
        ("pg_connections", all as u64, max as u64),
        ("edge_connections", g as u64, 2),
        ("workspace_connections", w as u64, 6),
        (
            "disk_bytes",
            disk.checked_sub(free).ok_or(Failure::Disk)?,
            disk.checked_sub(margin).ok_or(Failure::Disk)?,
        ),
    ] {
        usage.insert(name.to_owned(), used);
        limits.insert(name.to_owned(), limit);
    }
    // These are separate service budgets from core-launch, not aggregate
    // physical memory. Do not sum shared pages across processes.
    for (job, role, mib) in [(0, "edge", 384), (1, "workspace", 640)] {
        if let Some(pid) = seen.jobs[job] {
            let (code, out, err) = session
                .machine
                .run("/bin/ps", &["-p", &pid.to_string(), "-o", "rss="])?;
            let rss = out.trim().parse::<u64>().map_err(|_| Failure::Health)?;
            if code != 0 || !err.is_empty() || rss == 0 {
                return Err(Failure::Health);
            }
            usage.insert(format!("{role}_rss_kib"), rss);
            limits.insert(format!("{role}_rss_kib"), mib * 1024);
        }
    }
    let snapshot = files::hash(&session.dir.join("primary/manifest.json"))?;
    backup::source_hash(&session.dir, &session.req.state, false)?;
    Ok(Resources {
        snapshot,
        legacy_primary_handles: handles,
        usage,
        limits,
    })
}
