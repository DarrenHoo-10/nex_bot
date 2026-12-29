//! Compiled on the drill host too. Only the installed macOS controller is
//! permitted to mutate system jobs. The PG and N jobs never follow W's health.
use super::*;
use std::{
    fs,
    process::{Command, Stdio},
};
#[cfg(test)]
const WORK: &str = "cn.nexorai.core.workspace";
#[cfg(test)]
const EXPORT: &str = "cn.nexorai.core.export";
#[cfg(test)]
const DB: &str = "cn.nexorai.core.pg17";
#[cfg(test)]
const EDGE: &str = "cn.nexorai.core.edge";
#[cfg(test)]
const NODE: &str = "cn.nexorai.core.legacy";
fn ctl(args: &[&str]) -> Result<bool> {
    let status = Command::new("/bin/launchctl")
        .env_clear()
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| Failure::Process)?;
    Ok(status.success())
}
pub fn jobs(mode: mode::Mode) -> [Option<bool>; 4] {
    mode.targets().labels().map(|label| {
        if cfg!(target_os = "macos") {
            ctl(&["print", &format!("system/{label}")]).ok()
        } else {
            None
        }
    })
}
fn ensure(label: &str, export: &str) -> Result<()> {
    let id = format!("system/{label}");
    if !ctl(&["enable", &id])? {
        return Err(Failure::Process);
    }
    if !ctl(&["print", &id])? {
        let path = format!("/Library/LaunchDaemons/{label}.plist");
        if !ctl(&["bootstrap", "system", &path])? && !ctl(&["print", &id])? {
            return Err(Failure::Process);
        }
    }
    // An idle StartInterval job must not be run again on every reconciliation.
    if label == export {
        return Ok(());
    }
    // A boot-blocked RunAtLoad job may still be registered after a reboot.
    // A kickstart without -k does not terminate an already running service.
    if !ctl(&["kickstart", &id])? {
        return Err(Failure::Process);
    }
    Ok(())
}
fn stop(label: &str, deadline: std::time::Instant) -> Result<()> {
    let id = format!("system/{label}");
    if !ctl(&["disable", &id])? {
        return Err(Failure::Process);
    }
    if ctl(&["print", &id])? {
        let _ = ctl(&["bootout", &id])?;
    }
    wait_unloaded(
        || ctl(&["print", &id]),
        deadline.saturating_duration_since(std::time::Instant::now()),
    )
}
fn wait_unloaded(
    mut loaded: impl FnMut() -> Result<bool>,
    limit: std::time::Duration,
) -> Result<()> {
    let end = std::time::Instant::now() + limit;
    while loaded()? {
        if std::time::Instant::now() >= end {
            return Err(Failure::Process);
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    Ok(())
}

trait LaunchOps {
    fn targets(&self) -> mode::Targets;
    fn ensure(&mut self, label: &str) -> Result<()>;
    fn stop(&mut self, label: &str) -> Result<()>;
    fn disable_all(&mut self) -> Result<()>;
    fn window(&self, s: &State) -> Result<()>;
    fn write_permit(&mut self, s: &State, mode: &str, name: &str) -> Result<bool>;
}

struct MacOps {
    targets: mode::Targets,
    deadline: std::time::Instant,
}
impl LaunchOps for MacOps {
    fn window(&self, s: &State) -> Result<()> {
        window::issue(Path::new(self.targets.base), s, window::host_boot()?)
    }
    fn targets(&self) -> mode::Targets {
        self.targets
    }
    fn ensure(&mut self, label: &str) -> Result<()> {
        ensure(label, self.targets.export_label())
    }
    fn stop(&mut self, label: &str) -> Result<()> {
        stop(label, self.deadline)
    }
    fn disable_all(&mut self) -> Result<()> {
        // The GUI job is disabled in the same hook that takes the final PID
        // snapshot. No bootout is issued before all five disables are observed.
        let mut ok = true;
        let [_, node, edge, work] = self.targets.labels();
        for label in [work, edge, node, self.targets.export_label()] {
            ok &= ctl(&["disable", &format!("system/{label}")])?;
        }
        if !ok {
            return Err(Failure::Process);
        }
        Ok(())
    }
    fn write_permit(&mut self, s: &State, mode: &str, name: &str) -> Result<bool> {
        let path = Path::new(self.targets.base).join("permits");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let m = fs::symlink_metadata(&path).map_err(|_| Failure::Permission)?;
            if !m.is_dir() || m.uid() != 0 || m.mode() & 0o022 != 0 {
                return Err(Failure::Permission);
            }
        }
        let boot = Command::new("/usr/sbin/sysctl")
            .args(["-n", "kern.bootsessionuuid"])
            .output()
            .map_err(|_| Failure::Process)?;
        let host = std::str::from_utf8(&boot.stdout)
            .map_err(|_| Failure::Process)?
            .trim();
        if !boot.status.success() || Uuid::parse_str(host).is_err() {
            return Err(Failure::Process);
        }
        let target = path.join(name);
        let content = format!("{} {} {} {} {}\n", mode, s.cut_id, s.epoch(), host, s.boot);
        if fs::symlink_metadata(&target).is_ok_and(|m| m.is_file())
            && fs::read_to_string(&target).is_ok_and(|v| v == content)
        {
            return Ok(false);
        }
        if name == "node-mode" && mode != "hold" {
            self.stop(self.targets.labels()[1])?;
        }
        let tmp = path.join(Uuid::new_v4().to_string());
        let mut file = files::create(&tmp)?;
        let _cleanup = files::Temporary::file(tmp.clone());
        use std::io::Write;
        writeln!(
            file,
            "{} {} {} {} {}",
            mode,
            s.cut_id,
            s.epoch(),
            host,
            s.boot
        )
        .map_err(|_| Failure::Disk)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o644))
                .map_err(|_| Failure::Permission)?;
        }
        files::full_sync(&file).map_err(|_| Failure::Disk)?;
        drop(file);
        fs::rename(tmp, target).map_err(|_| Failure::Disk)?;
        files::sync_dir(&path)?;
        Ok(true)
    }
}

fn grant(ops: &mut impl LaunchOps, s: &State, mode: &str) -> Result<()> {
    ops.write_permit(s, mode, "first-cut").map(|_| ())
}
fn reconcile_with(ops: &mut impl LaunchOps, s: &State) -> Result<()> {
    let [db, node, edge, work] = ops.targets().labels();
    let export = ops.targets().export_label();
    match s.next {
        Step::Backup | Step::Preflight => {
            ops.ensure(db)?;
            ops.ensure(export)
        }
        Step::Snapshot | Step::ImportPublic | Step::AnalyzePublic | Step::ActivatePublic => {
            ops.ensure(db)
        }
        Step::ImportPrimary
        | Step::AnalyzePrimary
        | Step::ActivatePrimary
        | Step::StartPrimary
        | Step::Observe
        | Step::Archive
            if s.switched =>
        {
            ops.ensure(db)?;
            ops.write_permit(s, "legacy-only", "node-mode")?;
            ops.ensure(node)?;
            let main = matches!(s.next, Step::StartPrimary | Step::Observe | Step::Archive);
            grant(ops, s, if main { "workspace" } else { "gateway" })?;
            ops.ensure(edge)?;
            ops.ensure(export)?;
            if main {
                ops.ensure(work)?;
            }
            Ok(())
        }
        Step::StartPublic => {
            ops.ensure(db)?;
            ops.write_permit(s, "legacy-only", "node-mode")?;
            ops.ensure(node)?;
            grant(ops, s, "gateway")?;
            ops.window(s)?;
            ops.ensure(edge)?;
            ops.ensure(export)
        }
        Step::StartPrimary
        | Step::ImportPrimary
        | Step::AnalyzePrimary
        | Step::ActivatePrimary
        | Step::Observe
        | Step::Archive => Err(Failure::SingleWriter),
        Step::StopNode | Step::StopAll => {
            let revoke = grant(ops, s, "hold");
            let private = ops.write_permit(s, "hold", "node-mode");
            revoke.and(private).and(ops.disable_all())
        }
        _ => Ok(()),
    }
}

pub fn reconcile(s: &State, mode: mode::Mode) -> Result<()> {
    if !cfg!(target_os = "macos") {
        return Err(Failure::Permission);
    }
    reconcile_with(
        &mut MacOps {
            targets: mode.targets(),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(8),
        },
        s,
    )
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Event {
        Ensure(String),
        Stop(String),
        Disable(String),
        Permit(String, String),
    }

    pub(crate) struct FakeOps {
        host_boot: Uuid,
        permits: BTreeMap<String, String>,
        events: Vec<Event>,
        fail_stop: Option<&'static str>,
    }
    impl FakeOps {
        pub(crate) fn new() -> Self {
            Self {
                host_boot: Uuid::new_v4(),
                permits: BTreeMap::new(),
                events: Vec::new(),
                fail_stop: None,
            }
        }
        pub(crate) fn run(&mut self, s: &State) -> Result<()> {
            reconcile_with(self, s)?;
            for role in ["edge", "workspace", "legacy"] {
                let active = launch_allows(&self.permits, role, self.host_boot).is_some();
                if matches!(s.next, Step::StopAll | Step::StopNode) {
                    assert!(!active);
                }
                if matches!(
                    s.next,
                    Step::StartPublic
                        | Step::ImportPrimary
                        | Step::AnalyzePrimary
                        | Step::ActivatePrimary
                ) {
                    assert_eq!(active, role != "workspace");
                }
                if matches!(s.next, Step::StartPrimary | Step::Observe | Step::Archive) {
                    assert!(active);
                }
            }
            Ok(())
        }
        pub(crate) fn reboot(&mut self) {
            self.host_boot = Uuid::new_v4();
        }
    }
    impl LaunchOps for FakeOps {
        fn window(&self, s: &State) -> Result<()> {
            assert_eq!(s.next, Step::StartPublic);
            Ok(())
        }
        fn targets(&self) -> mode::Targets {
            mode::Mode::Production.targets()
        }
        fn ensure(&mut self, label: &str) -> Result<()> {
            drill::point();
            self.events.push(Event::Ensure(label.into()));
            drill::point();
            Ok(())
        }
        fn stop(&mut self, label: &str) -> Result<()> {
            drill::point();
            self.events.push(Event::Stop(label.into()));
            drill::point();
            if self.fail_stop == Some(label) {
                return Err(Failure::Process);
            }
            Ok(())
        }
        fn disable_all(&mut self) -> Result<()> {
            for id in [WORK, EDGE, NODE, EXPORT] {
                drill::point();
                self.events.push(Event::Disable(id.into()));
                drill::point();
            }
            if self.fail_stop.is_some() {
                Err(Failure::Process)
            } else {
                Ok(())
            }
        }
        fn write_permit(&mut self, s: &State, mode: &str, name: &str) -> Result<bool> {
            let content = format!(
                "{} {} {} {} {}\n",
                mode,
                s.cut_id,
                s.epoch(),
                self.host_boot,
                s.boot
            );
            if self.permits.get(name).is_some_and(|v| v == &content) {
                return Ok(false);
            }
            if name == "node-mode" && mode != "hold" {
                self.stop(NODE)?;
            }
            drill::point();
            self.permits.insert(name.into(), content);
            drill::point();
            self.events.push(Event::Permit(name.into(), mode.into()));
            Ok(true)
        }
    }

    /// Mirrors ops/core-launch's load_permit + role gating contract.
    fn launch_allows(
        permits: &BTreeMap<String, String>,
        role: &str,
        host_boot: Uuid,
    ) -> Option<String> {
        let name = match role {
            "edge" | "workspace" => "first-cut",
            "legacy" => "node-mode",
            _ => return None,
        };
        let raw = permits.get(name)?;
        if raw.bytes().filter(|&b| b == b'\n').count() != 1 || !raw.ends_with('\n') {
            return None;
        }
        let line = raw.trim_end_matches('\n');
        let parts: Vec<_> = line.split_whitespace().collect();
        if parts.len() != 5 {
            return None;
        }
        let [mode, cut, epoch, machine, boot] = parts.as_slice() else {
            return None;
        };
        Uuid::parse_str(cut).ok()?;
        let ep: u64 = epoch.parse().ok()?;
        if ep == 0 {
            return None;
        }
        if Uuid::parse_str(machine).ok()? != host_boot {
            return None;
        }
        Uuid::parse_str(boot).ok()?;
        let ok = match role {
            "edge" => matches!(*mode, "gateway" | "workspace"),
            "workspace" => *mode == "workspace",
            "legacy" => *mode == "legacy-only",
            _ => false,
        };
        ok.then(|| (*mode).to_owned())
    }

    #[test]
    fn bootout_waits_for_drain_and_times_out_closed() {
        let mut calls = 0;
        wait_unloaded(
            || {
                calls += 1;
                Ok(calls < 3)
            },
            std::time::Duration::from_secs(3),
        )
        .unwrap();
        assert_eq!(calls, 3);
        assert_eq!(
            wait_unloaded(|| Ok(true), std::time::Duration::ZERO),
            Err(Failure::Process)
        );
    }

    #[test]
    fn start_public_stops_old_node_before_granting_gateway_and_starting_edge() {
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), "a".repeat(64), 1).unwrap();
        s.next = Step::StartPublic;
        let mut ops = FakeOps::new();

        // If stopping old Node times out, gateway permit is never written and G never starts.
        ops.fail_stop = Some(NODE);
        assert_eq!(reconcile_with(&mut ops, &s), Err(Failure::Process));
        assert_eq!(
            ops.events,
            vec![Event::Ensure(DB.into()), Event::Stop(NODE.into())]
        );
        assert!(!ops.permits.contains_key("first-cut"));

        ops.fail_stop = None;
        ops.events.clear();
        reconcile_with(&mut ops, &s).unwrap();
        assert_eq!(
            ops.events,
            vec![
                Event::Ensure(DB.into()),
                Event::Stop(NODE.into()),
                Event::Permit("node-mode".into(), "legacy-only".into()),
                Event::Ensure(NODE.into()),
                Event::Permit("first-cut".into(), "gateway".into()),
                Event::Ensure(EDGE.into()),
                Event::Ensure(EXPORT.into()),
            ]
        );
        assert_eq!(
            launch_allows(&ops.permits, "legacy", ops.host_boot).as_deref(),
            Some("legacy-only")
        );
        assert_eq!(
            launch_allows(&ops.permits, "edge", ops.host_boot).as_deref(),
            Some("gateway")
        );
        assert_eq!(
            launch_allows(&ops.permits, "workspace", ops.host_boot),
            None
        );
    }

    #[test]
    fn restart_and_rollback_deny_every_writer() {
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), "a".repeat(64), 1).unwrap();
        let mut ops = FakeOps::new();
        s.switched = true;
        for step in [Step::StartPublic, Step::StartPrimary] {
            s.next = step;
            reconcile_with(&mut ops, &s).unwrap();
            ops.reboot();
            for role in ["legacy", "workspace", "edge"] {
                assert_eq!(launch_allows(&ops.permits, role, ops.host_boot), None);
            }
        }
        s.begin_return();
        reconcile_with(&mut ops, &s).unwrap();
        for role in ["legacy", "workspace", "edge"] {
            assert_eq!(launch_allows(&ops.permits, role, ops.host_boot), None);
        }
        for name in ["first-cut", "node-mode"] {
            ops.permits.insert(name.into(), "workspace".into());
        }
        assert_eq!(launch_allows(&ops.permits, "edge", ops.host_boot), None);
    }

    #[cfg(unix)]
    #[test]
    fn core_launch_shell_script_enforces_boot_uuid_and_all_fields_on_every_branch() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("launch-sh-{}", Uuid::new_v4()));
        let bin = root.join("bin");
        let permits = root.join("permits");
        let config = root.join("config");
        let legacy = root.join("legacy");
        let log_edge = root.join("log/edge");
        let log_work = root.join("log/workspace");
        let log_legacy = root.join("log/legacy");
        let cur_bin = root.join("current/bin");
        let node_bin = root.join("node/bin");
        let node_core = root.join("node/core");
        for d in [
            &bin,
            &permits,
            &config,
            &legacy,
            &log_edge,
            &log_work,
            &log_legacy,
            &cur_bin,
            &node_bin,
            &node_core,
        ] {
            fs::create_dir_all(d).unwrap();
        }
        let ran = root.join("ran.log");
        let boot_file = root.join("boot_uuid");
        let boot_a = Uuid::new_v4().to_string();
        let boot_b = Uuid::new_v4().to_string();
        fs::write(&boot_file, format!("{boot_a}\n")).unwrap();

        let write_exec = |path: &Path, body: &str| {
            fs::write(path, body).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        // Mock sysctl + BSD stat (-f) + target binaries
        write_exec(
            &bin.join("sysctl"),
            &format!("#!/bin/sh\ncat '{}'\n", boot_file.display()),
        );
        write_exec(
            &bin.join("stat"),
            "#!/bin/sh\nif [ \"$2\" = '%u:%Lp' ]; then echo '0:644'; elif [ \"$2\" = '%u:%l:%Lp' ]; then if [ \"$(PATH=/usr/bin:/bin uname -s)\" = Darwin ]; then PATH=/usr/bin:/bin stat -f '%u:%l:%Lp' \"$3\"; else PATH=/usr/bin:/bin stat -c '%u:%h:%a' \"$3\"; fi; else echo '600'; fi\n",
        );
        write_exec(
            &cur_bin.join("core-edge"),
            &format!("#!/bin/sh\necho edge >> '{}'\n", ran.display()),
        );
        write_exec(
            &cur_bin.join("core-service"),
            &format!("#!/bin/sh\necho workspace >> '{}'\n", ran.display()),
        );
        write_exec(
            &node_bin.join("node"),
            &format!("#!/bin/sh\necho \"node:$*\" >> '{}'\n", ran.display()),
        );
        let cut = Uuid::new_v4();
        fs::create_dir_all(legacy.join(format!("cuts/{cut}"))).unwrap();
        for f in [
            config.join(format!("edge-{cut}.json")),
            config.join(format!("workspace-{cut}.json")),
            legacy.join(format!("cuts/{cut}/config.json")),
            node_core.join("service.js"),
        ] {
            fs::write(&f, "{}\n").unwrap();
            fs::set_permissions(&f, fs::Permissions::from_mode(0o444)).unwrap();
        }
        for f in [
            config.join("edge.env"),
            config.join("workspace.env"),
            legacy.join("legacy.env"),
        ] {
            fs::write(&f, b"").unwrap();
            fs::set_permissions(&f, fs::Permissions::from_mode(0o600)).unwrap();
        }

        // Adapt base & PATH in a temp copy of the real ops/core-launch script
        let script = include_str!("../../../../ops/core-launch")
            .replace("\r\n", "\n")
            .replace(
                "PATH=/usr/bin:/bin:/usr/sbin:/sbin",
                &format!("PATH={}:/usr/bin:/bin:/usr/sbin:/sbin", bin.display()),
            )
            .replace(
                "base=/Users/Shared/nexbot-local",
                &format!("base={}", root.display()),
            );
        let launcher = root.join("core-launch");
        write_exec(&launcher, &script);

        let boot = Uuid::new_v4();
        let set_permit = |name: &str, body: &str| {
            let p = permits.join(name);
            let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o644));
            fs::write(&p, body).unwrap();
            // Simulate root-owned non-writable permit for non-root service user
            fs::set_permissions(&p, fs::Permissions::from_mode(0o444)).unwrap();
        };
        let run_role = |role: &str| {
            let _ = fs::remove_file(&ran);
            let st = Command::new("/bin/sh")
                .arg(&launcher)
                .arg(role)
                .status()
                .unwrap();
            assert!(st.success(), "core-launch {role} exited {st}");
            fs::read_to_string(&ran).unwrap_or_default()
        };

        // 1. Truncated legacy permit ("legacy-only\n") must not launch
        set_permit("node-mode", "legacy-only\n");
        assert!(run_role("legacy").is_empty());

        // 2. Valid permit works on matching boot_a, fails immediately after reboot to boot_b
        set_permit(
            "node-mode",
            &format!("legacy-only {cut} 1 {boot_a} {boot}\n"),
        );
        set_permit("first-cut", &format!("workspace {cut} 1 {boot_a} {boot}\n"));
        // Note: if test itself runs as root, `[ ! -w "$permit" ]` is false for root on Linux!
        if nix::unistd::geteuid().as_raw() != 0 {
            assert!(run_role("legacy").contains("service.js start --legacy-only"));
            assert_eq!(run_role("edge").trim(), "edge");
            assert_eq!(run_role("workspace").trim(), "workspace");

            // Simulate power-loss reboot (new kern.bootsessionuuid)
            fs::write(&boot_file, format!("{boot_b}\n")).unwrap();
            assert!(run_role("legacy").is_empty());
            assert!(run_role("edge").is_empty());
            assert!(run_role("workspace").is_empty());

            // Extra trailing field or zero epoch or hold rejected
            fs::write(&boot_file, format!("{boot_a}\n")).unwrap();
            set_permit(
                "node-mode",
                &format!("legacy-only {cut} 0 {boot_a} {boot}\n"),
            );
            assert!(run_role("legacy").is_empty());
            set_permit(
                "node-mode",
                &format!("legacy-only {cut} 1 {boot_a} {boot} junk\n"),
            );
            assert!(run_role("legacy").is_empty());
            set_permit("node-mode", &format!("hold {cut} 1 {boot_a} {boot}\n"));
            assert!(run_role("legacy").is_empty());
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn core_launch_loads_strict_env_without_execution_and_exports_config_vars() {
        use std::os::unix::fs::PermissionsExt;
        if nix::unistd::geteuid().as_raw() == 0 {
            return;
        }
        let root = std::env::temp_dir().join(format!("launch-env-{}", Uuid::new_v4()));
        let bin = root.join("bin");
        let permits = root.join("permits");
        let config = root.join("config");
        let legacy = root.join("legacy");
        let log_edge = root.join("log/edge");
        let log_work = root.join("log/workspace");
        let log_legacy = root.join("log/legacy");
        let cur_bin = root.join("current/bin");
        let node_bin = root.join("node/bin");
        let node_core = root.join("node/core");
        for d in [
            &bin,
            &permits,
            &config,
            &legacy,
            &log_edge,
            &log_work,
            &log_legacy,
            &cur_bin,
            &node_bin,
            &node_core,
        ] {
            fs::create_dir_all(d).unwrap();
        }

        let boot_a = Uuid::new_v4().to_string();
        let boot = Uuid::new_v4();
        let cut = Uuid::new_v4();
        let captured = root.join("captured.txt");
        let pwn_marker = root.join("must-never-exist");
        let write_exec = |path: &Path, body: &str| {
            fs::write(path, body).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        write_exec(
            &bin.join("sysctl"),
            &format!("#!/bin/sh\necho '{boot_a}'\n"),
        );
        write_exec(
            &bin.join("stat"),
            "#!/bin/sh\nif [ \"$2\" = '%u:%Lp' ]; then echo '0:644'; elif [ \"$2\" = '%u:%l:%Lp' ]; then if [ \"$(PATH=/usr/bin:/bin uname -s)\" = Darwin ]; then PATH=/usr/bin:/bin stat -f '%u:%l:%Lp' \"$3\"; else PATH=/usr/bin:/bin stat -c '%u:%h:%a' \"$3\"; fi; else echo '600'; fi\n",
        );
        write_exec(
            &cur_bin.join("core-edge"),
            &format!(
                "#!/bin/sh\nprintf 'CFG=%s\\nALIAS=%s\\nTZ=%s\\nMETA=%s\\nEQ=%s\\n' \"$CORE_EDGE_CONFIG\" \"$CORE_CONFIG_FILE\" \"${{TZ:-}}\" \"${{OSS_BUCKET:-}}\" \"${{OSS_ENDPOINT:-}}\" > '{}'\n",
                captured.display()
            ),
        );
        write_exec(
            &cur_bin.join("core-service"),
            &format!(
                "#!/bin/sh\nprintf 'CFG=%s\\nALIAS=%s\\nSTT=%s\\nCN=[%s]\\nBS=[%s]\\nSP=[%s]\\n' \"$CORE_SERVICE_CONFIG\" \"$CORE_CONFIG_FILE\" \"${{NEXBOT_DICTATION_PROVIDER:-}}\" \"${{NEXBOT_DICTATION_HOTWORDS:-}}\" \"${{OSS_ENDPOINT:-}}\" \"${{OSS_BUCKET:-}}\" > '{}'\n",
                captured.display()
            ),
        );
        write_exec(
            &node_bin.join("node"),
            &format!(
                "#!/bin/sh\nprintf 'PATH=%s\\nPROXY=%s\\n' \"$PATH\" \"${{NODE_USE_ENV_PROXY:-}}\" > '{}'\n",
                captured.display()
            ),
        );

        fs::create_dir_all(legacy.join(format!("cuts/{cut}"))).unwrap();
        for f in [
            config.join(format!("edge-{cut}.json")),
            config.join(format!("workspace-{cut}.json")),
            legacy.join(format!("cuts/{cut}/config.json")),
            node_core.join("service.js"),
        ] {
            fs::write(&f, "{}\n").unwrap();
            fs::set_permissions(&f, fs::Permissions::from_mode(0o444)).unwrap();
        }
        for (name, body) in [
            ("first-cut", format!("workspace {cut} 1 {boot_a} {boot}\n")),
            (
                "node-mode",
                format!("legacy-only {cut} 1 {boot_a} {boot}\n"),
            ),
        ] {
            let p = permits.join(name);
            fs::write(&p, body).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o444)).unwrap();
        }

        let script = include_str!("../../../../ops/core-launch")
            .replace("\r\n", "\n")
            .replace(
                "PATH=/usr/bin:/bin:/usr/sbin:/sbin",
                &format!("PATH={}:/usr/bin:/bin:/usr/sbin:/sbin", bin.display()),
            )
            .replace(
                "base=/Users/Shared/nexbot-local",
                &format!("base={}", root.display()),
            );
        let launcher = root.join("core-launch");
        write_exec(&launcher, &script);

        let run = |role: &str| {
            let _ = fs::remove_file(&captured);
            let _ = fs::remove_file(root.join(format!("log/{role}/starts.log")));
            let out = Command::new("/bin/sh")
                .arg(&launcher)
                .arg(role)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "core-launch {role} exited {}",
                out.status
            );
            let log =
                fs::read_to_string(root.join(format!("log/{role}/starts.log"))).unwrap_or_default();
            let err = String::from_utf8_lossy(&out.stderr).into_owned();
            let cap = fs::read_to_string(&captured).ok();
            (cap, log, err)
        };

        // 1. Edge: exports CORE_EDGE_CONFIG + CORE_CONFIG_FILE and preserves shell metacharacters
        //    literally without executing them (0400 mode accepted).
        let meta_val = format!(
            "$(touch '{}') `touch '{}'` ; touch '{}' $HOME 'q' \"d\"",
            pwn_marker.display(),
            pwn_marker.display(),
            pwn_marker.display()
        );
        let edge_env = config.join("edge.env");
        fs::write(
            &edge_env,
            format!("TZ=Asia/Shanghai\nOSS_BUCKET={meta_val}\nOSS_ENDPOINT=a=b=c\n"),
        )
        .unwrap();
        fs::set_permissions(&edge_env, fs::Permissions::from_mode(0o400)).unwrap();
        let (cap, _, _) = run("edge");
        let cap = cap.expect("edge should launch with valid 0400 env file");
        assert!(!pwn_marker.exists(), "env value must never be executed");
        let expected_edge_cfg = config.join(format!("edge-{cut}.json"));
        assert!(cap.contains(&format!("CFG={}\n", expected_edge_cfg.display())));
        assert!(cap.contains(&format!("ALIAS={}\n", expected_edge_cfg.display())));
        assert!(cap.contains("TZ=Asia/Shanghai\n"));
        assert!(cap.contains(&format!("META={meta_val}\n")));
        assert!(cap.contains("EQ=a=b=c\n"));

        // 2. Workspace: exports CORE_SERVICE_CONFIG + CORE_CONFIG_FILE and preserves
        //    Chinese UTF-8, backslashes, and leading/trailing spaces verbatim.
        let work_env = config.join("workspace.env");
        fs::write(
            &work_env,
            "NEXBOT_DICTATION_PROVIDER=google\nNEXBOT_DICTATION_HOTWORDS=中文热词,测试\nOSS_ENDPOINT=a\\b\\\\c\\n\nOSS_BUCKET=  leading and trailing  \n",
        )
        .unwrap();
        fs::set_permissions(&work_env, fs::Permissions::from_mode(0o600)).unwrap();
        let (cap, _, _) = run("workspace");
        let cap = cap.expect("workspace should launch");
        let expected_work_cfg = config.join(format!("workspace-{cut}.json"));
        assert!(cap.contains(&format!("CFG={}\n", expected_work_cfg.display())));
        assert!(cap.contains(&format!("ALIAS={}\n", expected_work_cfg.display())));
        assert!(cap.contains("STT=google\n"));
        assert!(cap.contains("CN=[中文热词,测试]\n"));
        assert!(cap.contains("BS=[a\\b\\\\c\\n]\n"));
        assert!(cap.contains("SP=[  leading and trailing  ]\n"));

        // 3. Legacy: exports PATH from legacy.env right before exec, plus legacy runtime keys.
        let legacy_env = legacy.join("legacy.env");
        fs::write(
            &legacy_env,
            "NODE_USE_ENV_PROXY=1\nPATH=/opt/homebrew/bin:/usr/bin:/bin\n",
        )
        .unwrap();
        fs::set_permissions(&legacy_env, fs::Permissions::from_mode(0o600)).unwrap();
        let (cap, _, _) = run("legacy");
        let cap = cap.expect("legacy should launch");
        assert!(cap.contains("PATH=/opt/homebrew/bin:/usr/bin:/bin\n"));
        assert!(cap.contains("PROXY=1\n"));

        // 4. Refusal checks: missing, symlink, bad mode, hard link, bad syntax, duplicate,
        //    forbidden keys, and unsafe legacy PATH all refuse without leaking values.
        let _ = fs::set_permissions(&edge_env, fs::Permissions::from_mode(0o600));
        fs::remove_file(&edge_env).unwrap();
        let (cap, log, err) = run("edge");
        assert!(cap.is_none());
        assert!(log.contains("env=missing") && err.contains("missing"));

        let target = root.join("real-edge.env");
        fs::write(&target, "TZ=UTC\n").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&target, &edge_env).unwrap();
        let (cap, log, _) = run("edge");
        assert!(cap.is_none());
        assert!(log.contains("env=missing"));
        fs::remove_file(&edge_env).unwrap();

        fs::write(&edge_env, "TZ=secret-val-mode\n").unwrap();
        fs::set_permissions(&edge_env, fs::Permissions::from_mode(0o644)).unwrap();
        let (cap, log, err) = run("edge");
        assert!(cap.is_none());
        assert!(log.contains("env=permissions") && !log.contains("secret-val-mode"));
        assert!(!err.contains("secret-val-mode"));

        fs::set_permissions(&edge_env, fs::Permissions::from_mode(0o600)).unwrap();
        let alias = root.join("edge-hardlink.env");
        fs::hard_link(&edge_env, &alias).unwrap();
        let (cap, log, _) = run("edge");
        assert!(cap.is_none());
        assert!(log.contains("env=permissions"));
        fs::remove_file(&alias).unwrap();

        let overlong_env = format!("{}=secret-long-key\n", "K".repeat(129));
        for (bad_body, expected_tag) in [
            ("NO_EQUALS_SECRET_VAL\n", "env=format"),
            ("# comment-secret\nTZ=UTC\n", "env=format"),
            ("# TZ=comment-secret\n", "env=key"),
            ("\nTZ=UTC\n", "env=format"),
            ("TZ=UTC\r\n", "env=format"),
            ("TZ=UTC\tsecret\n", "env=format"),
            ("TZ=no-trailing-newline-secret", "env=format"),
            ("1BAD=secret-key-val\n", "env=key"),
            ("export TZ=secret-export-val\n", "env=key"),
            (overlong_env.as_str(), "env=key"),
            ("TZ=secret-a\nTZ=secret-b\n", "env=duplicate:TZ"),
            (
                "CORE_EDGE_CONFIG=/tmp/secret-evil\n",
                "env=forbidden:CORE_EDGE_CONFIG",
            ),
            ("PGHOST=/tmp/secret-pg\n", "env=forbidden:PGHOST"),
            (
                "DYLD_INSERT_LIBRARIES=/tmp/secret-lib\n",
                "env=forbidden:DYLD_INSERT_LIBRARIES",
            ),
            ("PATH=/opt/homebrew/bin\n", "env=forbidden:PATH"),
        ] {
            fs::write(&edge_env, bad_body).unwrap();
            fs::set_permissions(&edge_env, fs::Permissions::from_mode(0o600)).unwrap();
            let (cap, log, err) = run("edge");
            assert!(cap.is_none(), "should refuse {bad_body:?}");
            assert!(
                log.contains(expected_tag),
                "expected {expected_tag} in {log:?} for {bad_body:?}"
            );
            assert!(!log.contains("secret"), "value leaked in log: {log}");
            assert!(!err.contains("secret"), "value leaked in stderr: {err}");
        }

        for bad_path in [
            "PATH=relative/secret-bin\n",
            "PATH=/usr/bin/../secret-tmp\n",
            "PATH=:/usr/bin\n",
            "PATH=/usr/bin:\n",
        ] {
            fs::write(&legacy_env, bad_path).unwrap();
            fs::set_permissions(&legacy_env, fs::Permissions::from_mode(0o600)).unwrap();
            let (cap, log, err) = run("legacy");
            assert!(cap.is_none(), "should refuse {bad_path:?}");
            assert!(log.contains("env=invalid:PATH"), "{log:?}");
            assert!(!log.contains("secret") && !err.contains("secret"));
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn review_revoke_before_waiting_and_reissue_on_restart() {
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 1).unwrap();
        let mut ops = FakeOps::new();
        s.next = Step::StartPublic;
        reconcile_with(&mut ops, &s).unwrap();
        ops.reboot();
        s.next = Step::ImportPrimary;
        s.switched = true;
        reconcile_with(&mut ops, &s).unwrap();
        assert!(launch_allows(&ops.permits, "edge", ops.host_boot).is_some());
        ops.fail_stop = Some(NODE);
        s.begin_return();
        ops.events.clear();
        assert!(reconcile_with(&mut ops, &s).is_err());
        assert_eq!(
            ops.events,
            vec![
                Event::Permit("first-cut".into(), "hold".into()),
                Event::Permit("node-mode".into(), "hold".into()),
                Event::Disable(WORK.into()),
                Event::Disable(EDGE.into()),
                Event::Disable(NODE.into()),
                Event::Disable(EXPORT.into())
            ]
        );
        assert_eq!(launch_allows(&ops.permits, "legacy", ops.host_boot), None);
    }
}
