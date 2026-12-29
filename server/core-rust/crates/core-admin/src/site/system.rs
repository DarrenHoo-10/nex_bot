//! Read a batch of observations instead of inferring an exit from one PID.
use super::*;
pub(super) fn readonly(command: &str, next: Step, traffic: Traffic) -> bool {
    traffic == Traffic::Gateway
        && (command == "status" || matches!(next, Step::Archive | Step::Complete))
}

pub(super) struct Mac(pub(super) mode::Mode);
pub(super) trait Machine: Sync {
    fn targets(&self) -> mode::Targets;
    fn run(&self, tool: &str, args: &[&str]) -> Result<(i32, String, String)>;
    fn local_health(&self) -> Result<()>;
    // The ordinary Node release has no authenticated per-workspace guard
    // contract. No public endpoint or SQL fallback is permitted here.
    fn guard(&self) -> Option<&dyn isolation::Guard> {
        None
    }
    fn probe_uid(&self, _user: &str) -> Result<u32> {
        #[cfg(unix)]
        return nix::unistd::User::from_name(_user)
            .ok()
            .flatten()
            .map(|user| user.uid.as_raw())
            .ok_or(Failure::Permission);
        #[cfg(not(unix))]
        Err(Failure::Permission)
    }
    fn service_ids(&self, _users: [&str; 2], _uid: u32) -> Result<BTreeSet<u32>> {
        Ok(BTreeSet::new())
    }
}
impl Machine for Mac {
    #[cfg(unix)]
    fn guard(&self) -> Option<&dyn isolation::Guard> {
        Some(self)
    }
    fn targets(&self) -> mode::Targets {
        self.0.targets()
    }
    #[cfg(target_os = "macos")]
    fn service_ids(&self, users: [&str; 2], uid: u32) -> Result<BTreeSet<u32>> {
        users
            .iter()
            .map(|name| {
                nix::unistd::User::from_name(name)
                    .map_err(|_| Failure::Permission)?
                    .filter(|u| u.uid.as_raw() != 0 && u.uid.as_raw() != uid)
                    .map(|u| u.uid.as_raw())
                    .ok_or(Failure::Permission)
            })
            .collect()
    }
    fn local_health(&self) -> Result<()> {
        use std::net::{SocketAddr, TcpStream};
        let addr = SocketAddr::from(([127, 0, 0, 1], self.targets().http));
        let limit = Duration::from_secs(1);
        let mut socket = TcpStream::connect_timeout(&addr, limit).map_err(|_| Failure::Health)?;
        socket
            .set_read_timeout(Some(limit))
            .map_err(|_| Failure::Health)?;
        socket
            .set_write_timeout(Some(limit))
            .map_err(|_| Failure::Health)?;
        socket
            .write_all(
                format!("GET /health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .map_err(|_| Failure::Health)?;
        let mut status = [0; 13];
        socket
            .read_exact(&mut status)
            .map_err(|_| Failure::Health)?;
        if &status != b"HTTP/1.1 200 " && &status != b"HTTP/1.0 200 " {
            return Err(Failure::Health);
        }
        Ok(())
    }
    fn run(&self, tool: &str, args: &[&str]) -> Result<(i32, String, String)> {
        let output = Command::new(tool)
            .args(args)
            .env_clear()
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .output()
            .map_err(|_| Failure::Uncertain)?;
        Ok((
            output.status.code().ok_or(Failure::Uncertain)?,
            String::from_utf8(output.stdout).map_err(|_| Failure::Uncertain)?,
            String::from_utf8(output.stderr).map_err(|_| Failure::Uncertain)?,
        ))
    }
}
fn checked(m: &dyn Machine, exe: &str, args: &[&str]) -> Result<String> {
    let (code, out, err) = m.run(exe, args)?;
    if code != 0 || !err.trim().is_empty() {
        return Err(Failure::Uncertain);
    }
    Ok(out)
}
pub(super) fn lsof(m: &dyn Machine, args: &[&str]) -> Result<String> {
    let args = std::iter::once("-w")
        .chain(args.iter().copied())
        .collect::<Vec<_>>();
    let (code, out, err) = m.run("/usr/sbin/lsof", &args)?;
    let unexpected = err
        .lines()
        .map(str::trim)
        .any(|line| !line.is_empty() && !line.starts_with("lsof: WARNING:"));
    if unexpected || !(code == 0 && !out.is_empty() || code == 1 && out.is_empty()) {
        return Err(Failure::Uncertain);
    }
    Ok(out)
}
fn missing_desktop(id: &str, code: i32, error: &str) -> bool {
    id.starts_with("gui/") && code != 0 && error.contains("Could not find domain for")
}
pub(super) fn job(m: &dyn Machine, id: &str) -> Result<Option<u32>> {
    let (code, out, err) = m.run("/bin/launchctl", &["print", id])?;
    if code == 113 && err.contains("Could not find service") || missing_desktop(id, code, &err) {
        return Ok(None);
    }
    if code != 0 || !err.trim().is_empty() {
        return Err(Failure::Uncertain);
    }
    let pid = out
        .lines()
        .find_map(|l| l.trim().strip_prefix("pid = "))
        .and_then(|v| v.parse().ok())
        .filter(|p| *p > 1);
    Ok(Some(pid.unwrap_or(0)))
}
pub(super) fn disabled(m: &dyn Machine, id: &str) -> Result<bool> {
    let (domain, label) = id.rsplit_once('/').ok_or(Failure::InvalidConfig)?;
    let (code, body, err) = m.run("/bin/launchctl", &["print-disabled", domain])?;
    if missing_desktop(id, code, &err) {
        return Ok(true);
    }
    if code != 0 || !err.trim().is_empty() {
        return Err(Failure::Uncertain);
    }
    Ok(body.lines().any(|line| {
        line.trim().split_once(" => ").is_some_and(|(key, value)| {
            key.trim_matches('"') == label && matches!(value, "disabled" | "true")
        })
    }))
}
pub(super) fn export_job(m: &dyn Machine) -> Result<()> {
    let export = m.targets().export;
    // StartInterval jobs are idle between runs, so a PID is not required.
    if job(m, export)?.is_none() || disabled(m, export)? {
        return Err(Failure::InvalidConfig);
    }
    Ok(())
}

pub(super) fn listeners(m: &dyn Machine) -> Result<Option<u32>> {
    let text = lsof(
        m,
        &[
            "-nP",
            "-a",
            &format!("-iTCP:{}", m.targets().http),
            "-sTCP:LISTEN",
            "-Fpn",
        ],
    )?;
    if text.is_empty() {
        return Ok(None);
    }
    // macOS includes an f record (file descriptor) even with -Fpn.
    let mut lines = text.lines().filter(|line| !line.starts_with('f'));
    let pid = lines
        .next()
        .and_then(|l| l.strip_prefix('p'))
        .and_then(|v| v.parse().ok())
        .filter(|p| *p > 1)
        .ok_or(Failure::Uncertain)?;
    let endpoint = format!("n127.0.0.1:{}", m.targets().http);
    if lines.next() != Some(endpoint.as_str()) || lines.any(|line| line != endpoint) {
        return Err(Failure::SingleWriter);
    }
    Ok(Some(pid))
}
pub(super) fn sockets(m: &dyn Machine, path: &Path) -> Result<BTreeSet<u32>> {
    let path = path.to_str().ok_or(Failure::InvalidConfig)?;
    let body = lsof(m, &["-nP", "-U", "-Fpn"])?;
    let mut owners = BTreeSet::new();
    let mut pid = None;
    for line in body.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse().ok();
        } else if line.strip_prefix('n') == Some(path) {
            owners.insert(pid.ok_or(Failure::Uncertain)?);
        }
    }
    Ok(owners)
}
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Family {
    pids: BTreeSet<u32>,
    groups: BTreeSet<u32>,
}
pub(super) struct Row {
    pub(super) pid: u32,
    pub(super) parent: u32,
    pub(super) group: u32,
    pub(super) uid: u32,
    pub(super) program: String,
}
pub(super) fn processes(m: &dyn Machine) -> Result<Vec<Row>> {
    let out = checked(m, "/bin/ps", &["-axo", "pid=,ppid=,pgid=,uid=,comm="])?;
    let rows: Vec<_> = out
        .lines()
        .map(|line| {
            let mut it = line.split_whitespace();
            let mut number = || {
                it.next()
                    .and_then(|v| v.parse().ok())
                    .ok_or(Failure::Uncertain)
            };
            Ok(Row {
                pid: number()?,
                parent: number()?,
                group: number()?,
                uid: number()?,
                program: it.collect::<Vec<_>>().join(" "),
            })
        })
        .collect::<Result<_>>()?;
    if !rows.iter().any(|r| r.pid == 1) {
        return Err(Failure::Uncertain);
    }
    Ok(rows)
}
pub(super) fn primary_closed(m: &dyn Machine, data: &Path) -> Result<()> {
    if primary_handles(m, data)? != 0 {
        return Err(Failure::SingleWriter);
    }
    Ok(())
}
pub(super) fn primary_handles(m: &dyn Machine, data: &Path) -> Result<u64> {
    let main = data.join("core.db");
    let runtime = data.join("runtime.db");
    for db in [&main, &runtime] {
        files::live_database(db)?;
    }
    let output = lsof(
        m,
        &[
            "-nP",
            "-t",
            main.to_str().ok_or(Failure::InvalidConfig)?,
            runtime.to_str().ok_or(Failure::InvalidConfig)?,
        ],
    )?;
    output.lines().try_fold(0u64, |count, line| {
        line.trim()
            .parse::<u32>()
            .ok()
            .filter(|pid| *pid > 0)
            .map(|_| count + 1)
            .ok_or(Failure::Uncertain)
    })
}

fn desktop(m: &dyn Machine, domain: &str) -> Result<()> {
    let (code, _, err) = m.run("/bin/launchctl", &["print", domain])?;
    if missing_desktop(domain, code, &err) {
        return Err(Failure::Desktop);
    }
    if code != 0 || !err.trim().is_empty() {
        return Err(Failure::Uncertain);
    }
    Ok(())
}

fn disable_gui(m: &dyn Machine, gui: &str) -> Result<()> {
    let (code, _, err) = m.run("/bin/launchctl", &["disable", gui])?;
    if !missing_desktop(gui, code, &err) && (code != 0 || !err.trim().is_empty()) {
        return Err(Failure::Process);
    }
    Ok(())
}

// launchctl may report EINPROGRESS (36) while a job is draining. Neither
// success nor failure of bootout proves that its process group is gone.
fn unload(m: &dyn Machine, ids: &[&str]) -> Result<()> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = ids
            .iter()
            .map(|id| {
                scope.spawn(move || {
                    if job(m, id)?.is_some() {
                        let _ = m.run("/bin/launchctl", &["bootout", id])?;
                    }
                    Ok(())
                })
            })
            .collect();
        for h in handles {
            h.join().map_err(|_| Failure::Process)??;
        }
        Ok(())
    })
}

// User 501 also runs unrelated desktop processes. Match this installation
// and Node service commands there. Service-only users must have no processes.
fn service_processes(m: &dyn Machine, uid: u32, users: [&str; 2]) -> Result<BTreeSet<u32>> {
    let out = checked(m, "/bin/ps", &["-awwxo", "pid=,uid=,user=,command="])?;
    let mut live = BTreeSet::new();
    // macOS may truncate the textual user column; resolve the account UIDs
    // independently and compare the numeric column as well.
    let ids = m.service_ids(users, uid)?;
    let mut init = false;
    for line in out.lines() {
        let mut fields = line.split_whitespace();
        let pid = fields
            .next()
            .and_then(|n| n.parse::<u32>().ok())
            .ok_or(Failure::Uncertain)?;
        let owner = fields
            .next()
            .and_then(|n| n.parse::<u32>().ok())
            .ok_or(Failure::Uncertain)?;
        let user = fields.next().ok_or(Failure::Uncertain)?;
        init |= pid == 1;
        let command = fields.next().unwrap_or("");
        let dedicated = users.contains(&user) || ids.contains(&owner);
        let binary = Path::new(command).file_name().and_then(|n| n.to_str());
        let rust = matches!(binary, Some("core-edge" | "core-service"))
            && Path::new(command).starts_with(m.targets().base);
        let node = owner == uid
            && binary == Some("node")
            && fields.any(|part| {
                part.contains("/nexbot/releases/")
                    || part == "service.js"
                    || part.ends_with("/service.js")
            });
        if dedicated || rust || node {
            live.insert(pid);
        }
    }
    if !init {
        return Err(Failure::Uncertain);
    }
    Ok(live)
}

impl Family {
    fn include(&mut self, rows: &[Row]) {
        loop {
            let before = self.pids.len();
            for row in rows {
                if self.pids.contains(&row.pid)
                    || self.pids.contains(&row.parent)
                    || self.groups.contains(&row.group)
                {
                    self.pids.insert(row.pid);
                    if row.group > 1 {
                        self.groups.insert(row.group);
                    }
                }
            }
            if before == self.pids.len() {
                break;
            }
        }
    }
    fn gone(&self, rows: &[Row]) -> bool {
        !rows
            .iter()
            .any(|r| self.pids.contains(&r.pid) || self.groups.contains(&r.group))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Observed {
    pub owner: Option<u32>,
    pub gui: Option<u32>,
    pub(super) jobs: [Option<u32>; 4],
    pub traffic: Traffic,
    pub gateway: Process,
    pub workspace: Process,
    pub node: Process,
    pub postgres: Process,
}

impl Session<'_> {
    fn gui(&self) -> String {
        format!("gui/{}/{}", self.ops.uid, self.ops.label)
    }
    fn family_path(&self) -> PathBuf {
        self.dir
            .join(format!("processes-{}.json", self.req.state.epoch()))
    }
    pub(super) fn live_services(&self) -> Result<BTreeSet<u32>> {
        service_processes(
            self.machine,
            self.ops.uid,
            [
                &self.site.protection.edge.user,
                &self.site.protection.workspace.user,
            ],
        )
    }
    pub(super) fn capture(&self) -> Result<()> {
        let gui = self.gui();
        disable_gui(self.machine, &gui)?;
        for id in [
            gui.as_str(),
            self.machine.targets().edge,
            self.machine.targets().workspace,
            self.machine.targets().legacy,
            self.machine.targets().export,
        ] {
            if !disabled(self.machine, id)? {
                return Err(Failure::SingleWriter);
            }
        }
        let path = self.family_path();
        let mut family: Family = if path.try_exists().map_err(|_| Failure::Disk)? {
            files::json(&path)?
        } else {
            Family::default()
        };
        for id in [
            &self.gui(),
            self.machine.targets().edge,
            self.machine.targets().workspace,
            self.machine.targets().legacy,
            self.machine.targets().export,
        ] {
            if let Some(pid) = job(self.machine, id)?.filter(|p| *p > 1) {
                family.pids.insert(pid);
            }
        }
        if let Some(listener) = listeners(self.machine)? {
            family.pids.insert(listener);
        }
        family.pids.extend(self.live_services()?);
        family.include(&processes(self.machine)?);
        files::save(&path, &family)
    }
    pub(super) fn unload_jobs(&self) -> Result<()> {
        self.current(false)?;
        unload(
            self.machine,
            &[
                &self.gui(),
                self.machine.targets().edge,
                self.machine.targets().workspace,
                self.machine.targets().legacy,
                self.machine.targets().export,
            ],
        )
    }
    pub(super) fn stop_gui(&self) -> Result<()> {
        self.current(false)?;
        self.capture()
    }
    pub(super) fn gui_absent(&self) -> Result<bool> {
        Ok(job(self.machine, &self.gui())?.unwrap_or(0) == 0 && listeners(self.machine)?.is_none())
    }
    pub(super) fn start_gui(&self) -> Result<()> {
        self.current(false)?;
        let id = self.gui();
        let (domain, _) = id.rsplit_once('/').ok_or(Failure::InvalidConfig)?;
        desktop(self.machine, domain)?;
        let plist = self.ops.plist.to_str().ok_or(Failure::Permission)?;
        if !self.ops.plist.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return Err(Failure::Permission);
        }
        checked(self.machine, "/bin/launchctl", &["enable", &id])?;
        if job(self.machine, &id)?.is_none() {
            checked(
                self.machine,
                "/bin/launchctl",
                &["bootstrap", domain, plist],
            )?;
        }
        if job(self.machine, &id)? == Some(0) {
            checked(self.machine, "/bin/launchctl", &["kickstart", &id])?;
        }
        Ok(())
    }
    pub(super) fn stopped(&self) -> Result<bool> {
        for id in [
            &self.gui(),
            self.machine.targets().edge,
            self.machine.targets().workspace,
            self.machine.targets().legacy,
            self.machine.targets().export,
        ] {
            if job(self.machine, id)?.is_some() || !disabled(self.machine, id)? {
                return Ok(false);
            }
        }
        let family: Family = files::json(&self.family_path())?;
        if !self.live_services()?.is_empty()
            || !family.gone(&processes(self.machine)?)
            || listeners(self.machine)?.is_some()
        {
            return Ok(false);
        }
        for path in [&self.ops.legacy_socket, &self.ops.work_socket] {
            if !sockets(self.machine, path)?.is_empty() {
                return Ok(false);
            }
        }
        let data = self.ops.data.to_str().ok_or(Failure::Permission)?;
        Ok(lsof(self.machine, &["-nP", "-t", "+D", data])?.is_empty())
    }
    pub(super) fn processes_now(&self) -> Result<Observed> {
        let m = self.machine;
        let owner = listeners(m)?;
        let gui = job(m, &self.gui())?;
        let edge = job(m, m.targets().edge)?;
        let work = job(m, m.targets().workspace)?;
        let legacy = job(m, m.targets().legacy)?;
        let pg = job(m, m.targets().database)?;
        let rows = processes(m)?;
        let active =
            |pid: Option<u32>| pid.is_some_and(|id| id > 1 && rows.iter().any(|r| r.pid == id));
        let node_process = rows.iter().find(|r| {
            Some(r.pid) == gui && r.uid == self.ops.uid && Path::new(&r.program) == self.ops.node
        });
        let traffic = if owner.is_some()
            && owner == gui
            && node_process.is_some()
            && edge.is_none()
            && legacy.is_none()
            && work.is_none()
        {
            Traffic::Node
        } else if owner.is_some()
            && owner == edge
            && gui.is_none()
            && active(edge)
            && active(legacy)
            && rows
                .iter()
                .any(|r| Some(r.pid) == legacy && r.uid == self.ops.uid)
            && sockets(m, &self.ops.legacy_socket)?
                .iter()
                .any(|p| Some(*p) == legacy)
        {
            Traffic::Gateway
        } else if owner.is_none() {
            Traffic::Hold
        } else {
            return Err(Failure::SingleWriter);
        };
        let read = |pid: Option<u32>| {
            if active(pid) {
                Process::Healthy
            } else if pid.is_none() {
                Process::Disabled
            } else {
                Process::Stopped
            }
        };
        Ok(Observed {
            owner,
            gui,
            jobs: [edge, work, legacy, pg],
            traffic,
            gateway: read(edge),
            workspace: read(work),
            node: read(gui.or(legacy)),
            postgres: read(pg),
        })
    }

    pub(super) fn inspect(&self) -> Result<Health> {
        #[cfg(unix)]
        let started = Instant::now();
        let stamp = now();
        let s = &self.req.state;
        let seen = self.processes_now()?;
        let traffic = seen.traffic;
        if traffic == Traffic::Hold {
            return Ok(Health {
                cut_id: s.cut_id,
                epoch: s.epoch(),
                observed_ms: stamp,
                traffic,
                gateway: seen.gateway,
                workspace: seen.workspace,
                node: seen.node,
                postgres: seen.postgres,
                public_writer: Traffic::Hold,
                primary_writer: Traffic::Hold,
                node_tasks: 0,
                node_outbox: 0,
                node_unknown: 0,
                permit_live: false,
                other_accounts_healthy: 0,
                quarantined_accounts_denied: 0,
                retired_accounts: 0,
            });
        }
        let m = self.machine;
        if traffic == Traffic::Gateway
            && seen.workspace == Process::Healthy
            && !sockets(m, &self.ops.work_socket)?
                .iter()
                .any(|p| Some(*p) == seen.jobs[1])
        {
            return Err(Failure::SingleWriter);
        }
        if traffic == Traffic::Gateway && matches!(s.next, Step::StartPublic | Step::Observe) {
            primary_closed(m, &self.ops.data)?;
        }
        if readonly(&self.req.command, s.next, traffic) {
            #[cfg(unix)]
            return self.gateway_measurement(
                &seen,
                health::SampleTime {
                    run: started,
                    start: started,
                    observed_ms: stamp,
                },
                None,
            );
            #[cfg(not(unix))]
            return Err(Failure::Permission);
        }
        m.local_health()?;
        let (ctx, roster, measured) = self.inspect_request(&seen, stamp)?;
        let result: Health = self.ops.probes.call("inspect", &ctx)?;
        if seen != self.processes_now()? || !limits::fresh(stamp) {
            return Err(Failure::Stale);
        }
        self.current(false)?;
        self.accept_inspection(&seen, &roster, measured.as_ref(), result)
    }

    pub(super) fn inspect_request(
        &self,
        seen: &Observed,
        stamp: i64,
    ) -> Result<(Value, accounts::Roster, Option<Health>)> {
        let (mut ctx, roster) = self.probe_context(seen.traffic)?;
        ctx["listener_pid"] = json!(seen.owner);
        ctx["traffic"] = json!(seen.traffic);
        let measured = if seen.traffic == Traffic::Node {
            let sample = self.node_sample(seen, &roster, stamp)?;
            ctx["node_facts"] = node_probe::encode(&sample, seen)?;
            Some(sample)
        } else {
            None
        };
        Ok((ctx, roster, measured))
    }

    pub(super) fn accept_inspection(
        &self,
        seen: &Observed,
        roster: &accounts::Roster,
        measured: Option<&Health>,
        mut result: Health,
    ) -> Result<Health> {
        let s = &self.req.state;
        if result.cut_id != s.cut_id
            || result.epoch != s.epoch()
            || result.traffic != seen.traffic
            || !limits::fresh(result.observed_ms)
            || result.other_accounts_healthy as usize != roster.active.len()
            || result.quarantined_accounts_denied as usize != roster.held.len()
            || result.postgres != seen.postgres
            || result.retired_accounts != 0
            || result.node != seen.node
            || result.gateway != seen.gateway
            || result.workspace != seen.workspace
            || (seen.traffic == Traffic::Node) != measured.is_some()
            || measured.is_some_and(|actual| actual != &result)
        {
            return Err(Failure::Uncertain);
        }
        if seen.traffic == Traffic::Node
            && install::pending(&self.ops.data, None, &self.ops.issuer)? != roster.node_pending
        {
            return Err(Failure::Isolation);
        }
        result.retired_accounts = roster.retired.try_into().map_err(|_| Failure::Isolation)?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture(i32, &'static str, &'static str);
    const EDGE: &str = "system/cn.nexorai.core.edge";
    impl Machine for Fixture {
        fn targets(&self) -> mode::Targets {
            mode::Mode::Production.targets()
        }
        fn local_health(&self) -> Result<()> {
            Ok(())
        }
        fn run(&self, _: &str, _: &[&str]) -> Result<(i32, String, String)> {
            Ok((self.0, self.1.into(), self.2.into()))
        }
    }
    #[test]
    fn export_schedule_must_be_loaded_and_enabled_even_when_idle() {
        export_job(&Fixture(0, "state = not running", "")).unwrap();
        assert_eq!(
            export_job(&Fixture(113, "", "Could not find service")),
            Err(Failure::InvalidConfig)
        );
        assert_eq!(
            export_job(&Fixture(0, "\"cn.nexorai.core.export\" => disabled", "")),
            Err(Failure::InvalidConfig)
        );
        assert!(export_job(&Fixture(1, "", "permission denied")).is_err());
    }
    #[test]
    fn no_listener_requires_a_clean_negative_observation() {
        assert_eq!(listeners(&Fixture(1, "", "")).unwrap(), None);
        assert!(listeners(&Fixture(1, "", "permission denied")).is_err());
        assert_eq!(
            listeners(&Fixture(0, "p70\nn127.0.0.1:8799\n", "")).unwrap(),
            Some(70)
        );
        for v in [
            "p70\nn*:8799\n",
            "p22\nn127.0.0.1:8799\np23\nn127.0.0.1:8799\n",
        ] {
            assert!(listeners(&Fixture(0, v, "")).is_err());
        }
        assert!(
            job(
                &Fixture(1, "", "failed"),
                mode::Mode::Production.targets().edge
            )
            .is_err()
        );
    }
    #[test]
    fn mac_listener_accepts_descriptor_records_and_only_known_warnings() {
        const SAMPLE: &str = "p70144\nf27\nn127.0.0.1:8799\n";
        const WARNING: &str = "lsof: WARNING: unable to stat a mounted volume\n";
        assert_eq!(listeners(&Fixture(0, SAMPLE, WARNING)), Ok(Some(70144)));
        assert_eq!(listeners(&Fixture(1, "", WARNING)), Ok(None));
        assert!(
            listeners(&Fixture(
                0,
                SAMPLE,
                "lsof: WARNING: note\npermission denied"
            ))
            .is_err()
        );
        assert!(listeners(&Fixture(0, "p70144\nf27\n", WARNING)).is_err());
        assert!(
            listeners(&Fixture(
                0,
                "p70144\nf27\nn127.0.0.1:8799\np70145\nf28\nn127.0.0.1:8799\n",
                ""
            ))
            .is_err()
        );
    }

    #[test]
    fn gui_sample_and_logged_out_desktop_have_distinct_start_rules() {
        let id = "gui/501/cn.nexorai.nexbot-core";
        let running = Fixture(
            0,
            "program = /usr/bin/caffeinate\npid = 70144\nstate = running\nexit timeout = 5\n",
            "",
        );
        assert_eq!(job(&running, id), Ok(Some(70144)));
        let rows = processes(&Fixture(
            0,
            "1 0 1 0 /sbin/launchd\n70144 1 70144 501 /usr/local/bin/node\n",
            "",
        ))
        .unwrap();
        assert_eq!(
            (rows[1].pid, rows[1].uid, rows[1].program.as_str()),
            (70144, 501, "/usr/local/bin/node")
        );
        let absent = Fixture(
            113,
            "",
            "Bad request.\nCould not find service \"cn.nexorai.nexbot-core\" in domain for user gui: 501",
        );
        assert_eq!(job(&absent, id), Ok(None));
        let logged_out = Fixture(125, "", "Could not find domain for user gui: 501");
        assert_eq!(job(&logged_out, id), Ok(None));
        assert_eq!(disabled(&logged_out, id), Ok(true));
        assert_eq!(desktop(&logged_out, "gui/501"), Err(Failure::Desktop));
        assert!(job(&logged_out, EDGE).is_err());
    }

    #[test]
    fn private_service_must_not_open_either_primary_database() {
        let d = files::Temporary::dir(&std::env::temp_dir()).unwrap();
        for name in ["core.db", "runtime.db"] {
            files::create(&d.path().join(name)).unwrap();
        }
        assert_eq!(
            primary_closed(&Fixture(0, "70144\n", ""), d.path()),
            Err(Failure::SingleWriter)
        );
        assert_eq!(primary_closed(&Fixture(1, "", ""), d.path()), Ok(()));
        assert!(primary_closed(&Fixture(1, "", "permission denied"), d.path()).is_err());
    }
    #[test]
    fn process_sweep_includes_unrecorded_writers_but_not_unrelated_node() {
        let sample = Fixture(
            0,
            "1 0 root /sbin/launchd\n2 501 gui /usr/local/bin/node editor.js\n3 501 gui /usr/local/bin/node /tmp/service.js start\n4 520 _nex_work helper\n5 521 _nex_edge agent\n6 501 gui /usr/local/bin/node /Users/gui/nexbot/releases/v1/src.js\n",
            "",
        );
        assert_eq!(
            service_processes(&sample, 501, ["_nex_edge", "_nex_work"]).unwrap(),
            BTreeSet::from([3, 4, 5, 6])
        );
    }
    #[test]
    fn asynchronous_bootout_is_not_an_exit_receipt() {
        struct Delayed(std::sync::atomic::AtomicU32);
        impl Machine for Delayed {
            fn targets(&self) -> mode::Targets {
                mode::Mode::Production.targets()
            }
            fn local_health(&self) -> Result<()> {
                unreachable!()
            }
            fn run(&self, _: &str, args: &[&str]) -> Result<(i32, String, String)> {
                use std::sync::atomic::Ordering::SeqCst;
                match args[0] {
                    "bootout" => {
                        self.0.store(2, SeqCst);
                        Ok((36, String::new(), "in progress".into()))
                    }
                    "print" if self.0.load(SeqCst) > 0 => {
                        self.0.fetch_sub(1, SeqCst);
                        Ok((0, "pid = 70144".into(), String::new()))
                    }
                    "print" => Ok((113, String::new(), "Could not find service".into())),
                    _ => unreachable!(),
                }
            }
        }
        let m = Delayed(std::sync::atomic::AtomicU32::new(1));
        unload(&m, &[EDGE]).unwrap();
        assert_eq!(job(&m, EDGE).unwrap(), Some(70144));
        assert_eq!(job(&m, EDGE).unwrap(), Some(70144));
        assert_eq!(job(&m, EDGE).unwrap(), None);
    }

    #[test]
    fn reparented_helpers_and_process_group_survivors_block_restore() {
        let mut family = Family::default();
        family.pids.insert(2);
        family.include(
            &processes(&Fixture(
                0,
                "1 0 1 0 init\n4 3 4 5 helper\n2 1 2 5 writer\n3 2 2 5 child\n",
                "",
            ))
            .unwrap(),
        );
        for row in [
            "1 0 1 0 init\n4 1 9 5 helper\n",
            "1 0 1 0 init\n7 1 2 5 lingering\n",
        ] {
            assert!(!family.gone(&processes(&Fixture(0, row, "")).unwrap()));
        }
    }
}
