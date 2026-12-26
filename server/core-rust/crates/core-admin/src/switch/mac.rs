//! Compiled on the drill host too. Only the installed macOS controller is
//! permitted to mutate system jobs. The PG and N jobs never follow W's health.
use super::*;
use std::{
    fs,
    process::{Command, Stdio},
};
const PREFIX: &str = "/Users/Shared/nexbot-local";
const EDGE: &str = "cn.nexorai.core.edge";
const WORK: &str = "cn.nexorai.core.workspace";
const NODE: &str = "cn.nexorai.core.legacy";
const DB: &str = "cn.nexorai.core.pg17";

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
pub fn jobs() -> [Option<bool>; 4] {
    [DB, NODE, EDGE, WORK].map(|label| {
        if cfg!(target_os = "macos") {
            ctl(&["print", &format!("system/{label}")]).ok()
        } else {
            None
        }
    })
}
fn ensure(label: &str) -> Result<()> {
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
    // A boot-blocked RunAtLoad job may still be registered after a reboot.
    // A kickstart without -k does not terminate an already running service.
    if !ctl(&["kickstart", &id])? {
        return Err(Failure::Process);
    }
    Ok(())
}
fn stop(label: &str) -> Result<()> {
    let id = format!("system/{label}");
    if !ctl(&["disable", &id])? {
        return Err(Failure::Process);
    }
    if ctl(&["print", &id])? {
        let _ = ctl(&["bootout", &id])?;
    }
    wait_unloaded(|| ctl(&["print", &id]), std::time::Duration::from_secs(65))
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
    fn ensure(&mut self, label: &str) -> Result<()>;
    fn stop(&mut self, label: &str) -> Result<()>;
    fn current_mode(&self, name: &str) -> Option<String>;
    fn write_permit(&mut self, s: &State, mode: &str, name: &str) -> Result<bool>;
}

struct MacOps;
impl LaunchOps for MacOps {
    fn ensure(&mut self, label: &str) -> Result<()> {
        ensure(label)
    }
    fn stop(&mut self, label: &str) -> Result<()> {
        stop(label)
    }
    fn current_mode(&self, name: &str) -> Option<String> {
        let target = Path::new(PREFIX).join("permits").join(name);
        if !fs::symlink_metadata(&target).is_ok_and(|m| m.is_file()) {
            return None;
        }
        let text = fs::read_to_string(&target).ok()?;
        let mode = text.split_whitespace().next()?.to_owned();
        Some(mode)
    }
    fn write_permit(&mut self, s: &State, mode: &str, name: &str) -> Result<bool> {
        let path = Path::new(PREFIX).join("permits");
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
        if name == "node-mode" {
            self.stop(NODE)?;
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
fn node(ops: &mut impl LaunchOps, s: &State, mode: &str) -> Result<()> {
    ops.write_permit(s, mode, "node-mode")?;
    ops.ensure(NODE)
}
fn fence_active_node(ops: &mut impl LaunchOps, s: &State) -> Result<()> {
    // Revoke any active/safe Node permit before activation or while stopping Rust.
    // Leave an already-scoped legacy-only permit untouched to avoid interrupting N.
    if !matches!(
        ops.current_mode("node-mode").as_deref(),
        Some("legacy-only" | "hold")
    ) {
        ops.write_permit(s, "hold", "node-mode")?;
    }
    Ok(())
}
fn reconcile_with(ops: &mut impl LaunchOps, s: &State) -> Result<()> {
    match s.next {
        Step::Backup => ops.ensure(DB),
        Step::Activate => fence_active_node(ops, s),
        Step::RoutePublic => {
            // Confirm old Node has completely exited before granting gateway or starting G.
            ops.write_permit(s, "legacy-only", "node-mode")?;
            ops.ensure(NODE)?;
            grant(ops, s, "gateway")?;
            ops.ensure(EDGE)
        }
        Step::EnableWork => {
            grant(ops, s, "workspace")?;
            ops.ensure(WORK)
        }
        Step::Hold => {
            grant(ops, s, "hold")?;
            fence_active_node(ops, s)
        }
        Step::RouteLegacy => node(ops, s, "legacy-only"),
        Step::StartSafe => node(ops, s, "node-safe"),
        Step::ResumeNode | Step::ResumeDomain => node(
            ops,
            s,
            if s.paused.is_empty() {
                "node-active"
            } else {
                "node-safe"
            },
        ),
        Step::Cancel => {
            grant(ops, s, "hold")?;
            node(ops, s, "node-active")
        }
        Step::StopRust => {
            grant(ops, s, "hold")?;
            let node_fence = fence_active_node(ops, s);
            let work = ops.stop(WORK);
            let edge = ops.stop(EDGE);
            node_fence.and(work).and(edge)
        }
        _ => Ok(()),
    }
}

pub fn reconcile(s: &State) -> Result<()> {
    if !cfg!(target_os = "macos") {
        return Err(Failure::Permission);
    }
    reconcile_with(&mut MacOps, s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Event {
        Ensure(String),
        Stop(String),
        Permit(String, String),
    }

    struct FakeOps {
        host_boot: Uuid,
        permits: BTreeMap<String, String>,
        events: Vec<Event>,
        fail_stop: Option<&'static str>,
    }
    impl FakeOps {
        fn new() -> Self {
            Self {
                host_boot: Uuid::new_v4(),
                permits: BTreeMap::new(),
                events: Vec::new(),
                fail_stop: None,
            }
        }
        fn reboot(&mut self) {
            self.host_boot = Uuid::new_v4();
        }
        fn seed_node_active(&mut self, s: &State) {
            self.permits.insert(
                "node-mode".into(),
                format!(
                    "node-active {} {} {} {}\n",
                    s.cut_id,
                    s.epoch(),
                    self.host_boot,
                    s.boot
                ),
            );
        }
    }
    impl LaunchOps for FakeOps {
        fn ensure(&mut self, label: &str) -> Result<()> {
            self.events.push(Event::Ensure(label.into()));
            Ok(())
        }
        fn stop(&mut self, label: &str) -> Result<()> {
            self.events.push(Event::Stop(label.into()));
            if self.fail_stop == Some(label) {
                return Err(Failure::Process);
            }
            Ok(())
        }
        fn current_mode(&self, name: &str) -> Option<String> {
            self.permits
                .get(name)?
                .split_whitespace()
                .next()
                .map(str::to_owned)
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
            if name == "node-mode" {
                self.stop(NODE)?;
            }
            self.permits.insert(name.into(), content);
            self.events.push(Event::Permit(name.into(), mode.into()));
            Ok(true)
        }
    }

    /// Mirrors ops/core-launch's load_permit + role gating contract.
    fn launch_allows(permits: &BTreeMap<String, String>, role: &str, host_boot: Uuid) -> Option<String> {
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
            "legacy" => matches!(*mode, "legacy-only" | "node-safe" | "node-active"),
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
    fn route_public_stops_old_node_before_granting_gateway_and_starting_edge() {
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), "a".repeat(64), 1).unwrap();
        s.next = Step::RoutePublic;
        let mut ops = FakeOps::new();
        ops.seed_node_active(&s);

        // If stopping old Node times out, gateway permit is never written and G never starts.
        ops.fail_stop = Some(NODE);
        assert_eq!(reconcile_with(&mut ops, &s), Err(Failure::Process));
        assert_eq!(ops.events, vec![Event::Stop(NODE.into())]);
        assert!(!ops.permits.contains_key("first-cut"));

        ops.fail_stop = None;
        ops.events.clear();
        reconcile_with(&mut ops, &s).unwrap();
        assert_eq!(
            ops.events,
            vec![
                Event::Stop(NODE.into()),
                Event::Permit("node-mode".into(), "legacy-only".into()),
                Event::Ensure(NODE.into()),
                Event::Permit("first-cut".into(), "gateway".into()),
                Event::Ensure(EDGE.into()),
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
        assert_eq!(launch_allows(&ops.permits, "workspace", ops.host_boot), None);
    }

    #[test]
    fn power_loss_reboot_and_truncated_permits_block_all_writers_at_every_step() {
        let steps = [
            Step::Drain,
            Step::FencePrimary,
            Step::FencePublic,
            Step::Activate,
            Step::RoutePublic,
            Step::EnableWork,
            Step::Hold,
            Step::StopRust,
            Step::Freeze,
            Step::RouteLegacy,
            Step::StartSafe,
            Step::ResumeNode,
        ];
        let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), "a".repeat(64), 1).unwrap();
        let mut ops = FakeOps::new();
        ops.seed_node_active(&s);

        for step in steps {
            if step == Step::Hold {
                s.switched = true;
                s.begin_return();
            }
            s.next = step;
            reconcile_with(&mut ops, &s).unwrap();

            // Immediately after Activate / Hold / StopRust (even before a reboot),
            // old node-active can never launch concurrently with Rust or during freeze.
            if matches!(step, Step::Activate | Step::Hold | Step::StopRust) {
                assert_ne!(
                    launch_allows(&ops.permits, "legacy", ops.host_boot).as_deref(),
                    Some("node-active"),
                    "node-active remained launchable at {step:?}"
                );
            }
            // Single-writer invariant on the live boot:
            let legacy = launch_allows(&ops.permits, "legacy", ops.host_boot);
            let edge = launch_allows(&ops.permits, "edge", ops.host_boot);
            let work = launch_allows(&ops.permits, "workspace", ops.host_boot);
            if matches!(legacy.as_deref(), Some("node-active" | "node-safe")) {
                assert!(edge.is_none() && work.is_none(), "dual writer at {step:?}");
            }

            // Simulate power loss + reboot (new kern.bootsessionuuid):
            // NONE of edge, workspace, or legacy may start until controller reconciles!
            let before_reboot = ops.permits.clone();
            ops.reboot();
            for role in ["edge", "workspace", "legacy"] {
                assert_eq!(
                    launch_allows(&before_reboot, role, ops.host_boot),
                    None,
                    "role {role} started on stale boot after power loss at {step:?}"
                );
            }
            // Re-reconciling after reboot re-binds permits to the new boot safely.
            reconcile_with(&mut ops, &s).unwrap();
        }

        // Truncated, empty, multi-line, or malformed permits are rejected for every role.
        let boot = ops.host_boot;
        for bad in [
            "",
            "node-active\n",
            "legacy-only\n",
            &format!("node-active {} 1\n", s.cut_id),
            &format!("node-active {} 0 {} {}\n", s.cut_id, boot, s.boot),
            &format!("node-active not-a-uuid 1 {} {}\n", boot, s.boot),
            &format!("node-active {} 1 {} {} extra\n", s.cut_id, boot, s.boot),
            &format!("node-active {} 1 {} {}", s.cut_id, boot, s.boot),
            &format!("node-active {} 1 {} {}\nsecond\n", s.cut_id, boot, s.boot),
            &format!("gateway {} 1\n", s.cut_id),
            &format!("hold {} 1 {} {}\n", s.cut_id, boot, s.boot),
        ] {
            let mut corrupted = BTreeMap::new();
            corrupted.insert("node-mode".into(), bad.to_owned());
            corrupted.insert("first-cut".into(), bad.to_owned());
            for role in ["edge", "workspace", "legacy"] {
                assert_eq!(
                    launch_allows(&corrupted, role, boot),
                    None,
                    "corrupted permit {bad:?} allowed {role}"
                );
            }
        }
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
            "#!/bin/sh\nif [ \"$2\" = '%u:%Lp' ]; then echo '0:644'; else echo '600'; fi\n",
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
        for f in [
            config.join("edge.json"),
            config.join("workspace.json"),
            legacy.join("config.json"),
            node_core.join("service.js"),
            node_core.join("return.js"),
        ] {
            fs::write(&f, "{}\n").unwrap();
            fs::set_permissions(&f, fs::Permissions::from_mode(0o444)).unwrap();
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

        let cut = Uuid::new_v4();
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
            let st = Command::new("/bin/sh").arg(&launcher).arg(role).status().unwrap();
            assert!(st.success(), "core-launch {role} exited {st}");
            fs::read_to_string(&ran).unwrap_or_default()
        };

        // 1. Truncated legacy permit ("node-active\n") must not launch
        set_permit("node-mode", "node-active\n");
        assert!(run_role("legacy").is_empty());

        // 2. Valid permit works on matching boot_a, fails immediately after reboot to boot_b
        set_permit("node-mode", &format!("node-active {cut} 1 {boot_a} {boot}\n"));
        set_permit("first-cut", &format!("workspace {cut} 1 {boot_a} {boot}\n"));
        // Note: if test itself runs as root, `[ ! -w "$permit" ]` is false for root on Linux!
        if nix::unistd::geteuid().as_raw() != 0 {
            assert!(run_role("legacy").contains("return.js node-active"));
            assert_eq!(run_role("edge").trim(), "edge");
            assert_eq!(run_role("workspace").trim(), "workspace");

            // Simulate power-loss reboot (new kern.bootsessionuuid)
            fs::write(&boot_file, format!("{boot_b}\n")).unwrap();
            assert!(run_role("legacy").is_empty());
            assert!(run_role("edge").is_empty());
            assert!(run_role("workspace").is_empty());

            // Extra trailing field or zero epoch or hold rejected
            fs::write(&boot_file, format!("{boot_a}\n")).unwrap();
            set_permit("node-mode", &format!("node-active {cut} 0 {boot_a} {boot}\n"));
            assert!(run_role("legacy").is_empty());
            set_permit("node-mode", &format!("node-active {cut} 1 {boot_a} {boot} junk\n"));
            assert!(run_role("legacy").is_empty());
            set_permit("node-mode", &format!("hold {cut} 1 {boot_a} {boot}\n"));
            assert!(run_role("legacy").is_empty());
        }

        let _ = fs::remove_dir_all(&root);
    }
}
