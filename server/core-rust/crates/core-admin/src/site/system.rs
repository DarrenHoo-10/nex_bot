//! Read a batch of observations instead of inferring an exit from one PID.
use super::*;
pub(super) const EDGE: &str = "system/cn.nexorai.core.edge";
pub(super) const WORK: &str = "system/cn.nexorai.core.workspace";
pub(super) const LEGACY: &str = "system/cn.nexorai.core.legacy";
pub(super) const PG: &str = "system/cn.nexorai.core.pg17";

pub(super) struct Mac;
pub(super) trait Machine {
    fn run(&self, tool: &str, args: &[&str]) -> Result<(i32, String, String)>;
    fn local_health(&self) -> Result<()>;
}
impl Machine for Mac {
    fn local_health(&self) -> Result<()> {
        use std::net::{SocketAddr, TcpStream};
        let addr = SocketAddr::from(([127, 0, 0, 1], 8799));
        let limit = Duration::from_secs(1);
        let mut socket = TcpStream::connect_timeout(&addr, limit).map_err(|_| Failure::Health)?;
        socket
            .set_read_timeout(Some(limit))
            .map_err(|_| Failure::Health)?;
        socket
            .set_write_timeout(Some(limit))
            .map_err(|_| Failure::Health)?;
        socket
            .write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1:8799\r\nConnection: close\r\n\r\n")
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
pub(super) fn job(m: &dyn Machine, id: &str) -> Result<Option<u32>> {
    let (code, out, err) = m.run("/bin/launchctl", &["print", id])?;
    if code == 113 && err.contains("Could not find service") {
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
    let body = checked(m, "/bin/launchctl", &["print-disabled", domain])?;
    Ok(body.lines().any(|line| {
        line.trim().split_once(" => ").is_some_and(|(key, value)| {
            key.trim_matches('"') == label && matches!(value, "disabled" | "true")
        })
    }))
}
pub(super) fn export_job(m: &dyn Machine) -> Result<()> {
    const JOB: &str = "system/cn.nexorai.core.export";
    // StartInterval jobs are idle between runs, so a PID is not required.
    if job(m, JOB)?.is_none() || disabled(m, JOB)? {
        return Err(Failure::InvalidConfig);
    }
    Ok(())
}

pub(super) fn listeners(m: &dyn Machine) -> Result<Option<u32>> {
    let text = lsof(m, &["-nP", "-a", "-iTCP:8799", "-sTCP:LISTEN", "-Fpn"])?;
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
    if lines.next() != Some("n127.0.0.1:8799") || lines.next().is_some() {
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

impl Session<'_> {
    fn gui(&self) -> String {
        format!("gui/{}/{}", self.ops.uid, self.ops.label)
    }
    fn family_path(&self) -> PathBuf {
        self.dir
            .join(format!("processes-{}.json", self.req.state.epoch()))
    }
    pub(super) fn capture(&self) -> Result<()> {
        let path = self.family_path();
        let mut family: Family = if path.try_exists().map_err(|_| Failure::Disk)? {
            files::json(&path)?
        } else {
            Family::default()
        };
        for id in [&self.gui(), EDGE, WORK, LEGACY] {
            if let Some(pid) = job(self.machine, id)?.filter(|p| *p > 1) {
                family.pids.insert(pid);
            }
        }
        if let Some(listener) = listeners(self.machine)? {
            family.pids.insert(listener);
        }
        family.include(&processes(self.machine)?);
        files::save(&path, &family)
    }
    pub(super) fn stop_gui(&self) -> Result<()> {
        self.current(false)?;
        let id = self.gui();
        checked(self.machine, "/bin/launchctl", &["disable", &id])?;
        if job(self.machine, &id)?.is_some() {
            checked(self.machine, "/bin/launchctl", &["bootout", &id])?;
        }
        Ok(())
    }
    pub(super) fn gui_absent(&self) -> Result<bool> {
        Ok(job(self.machine, &self.gui())?.unwrap_or(0) == 0 && listeners(self.machine)?.is_none())
    }
    pub(super) fn start_gui(&self) -> Result<()> {
        self.current(false)?;
        let id = self.gui();
        let (domain, _) = id.rsplit_once('/').ok_or(Failure::InvalidConfig)?;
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
        for id in [&self.gui(), EDGE, WORK, LEGACY] {
            if job(self.machine, id)?.is_some() || !disabled(self.machine, id)? {
                return Ok(false);
            }
        }
        let family: Family = files::json(&self.family_path())?;
        if !family.gone(&processes(self.machine)?) || listeners(self.machine)?.is_some() {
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
    pub(super) fn inspect(&self) -> Result<Health> {
        let s = &self.req.state;
        let m = self.machine;
        let owner = listeners(m)?;
        let gui = job(m, &self.gui())?;
        let edge = job(m, EDGE)?;
        let work = job(m, WORK)?;
        let legacy = job(m, LEGACY)?;
        let pg = job(m, PG)?;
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
        let mut health = Health {
            cut_id: s.cut_id,
            epoch: s.epoch(),
            observed_ms: now(),
            gateway: read(edge),
            workspace: read(work),
            node: read(gui.or(legacy)),
            postgres: read(pg),
            traffic,
            public_writer: Traffic::Hold,
            primary_writer: Traffic::Hold,
            node_tasks: 0,
            node_outbox: 0,
            node_unknown: 0,
            permit_live: false,
            other_accounts_healthy: 0,
            quarantined_accounts_denied: 0,
            retired_accounts: 0,
        };
        if !matches!(traffic, Traffic::Gateway | Traffic::Node) {
            return Ok(health);
        }
        if traffic == Traffic::Gateway
            && active(work)
            && !sockets(m, &self.ops.work_socket)?
                .iter()
                .any(|p| Some(*p) == work)
        {
            return Err(Failure::SingleWriter);
        }
        m.local_health()?;
        let (mut ctx, active, held, retired) = self.probe_context(traffic)?;
        ctx["listener_pid"] = json!(owner);
        ctx["traffic"] = json!(traffic);
        let result: Health = self.ops.probes.call("inspect", &ctx)?;
        if result.cut_id != s.cut_id
            || result.epoch != s.epoch()
            || result.traffic != traffic
            || !(0..=10_000).contains(&now().saturating_sub(result.observed_ms))
            || result.other_accounts_healthy as usize != active
            || result.quarantined_accounts_denied as usize != held
            || result.node != health.node
            || result.gateway != health.gateway
            || result.workspace != health.workspace
        {
            return Err(Failure::Uncertain);
        }
        health.primary_writer = result.primary_writer;
        health.public_writer = result.public_writer;
        health.permit_live = result.permit_live;
        health.node_tasks = result.node_tasks;
        health.node_outbox = result.node_outbox;
        health.node_unknown = result.node_unknown;
        health.other_accounts_healthy = result.other_accounts_healthy;
        health.quarantined_accounts_denied = result.quarantined_accounts_denied;
        health.retired_accounts = retired.try_into().map_err(|_| Failure::Isolation)?;
        Ok(health)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture(i32, &'static str, &'static str);
    impl Machine for Fixture {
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
        assert!(job(&Fixture(1, "", "failed"), EDGE).is_err());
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
