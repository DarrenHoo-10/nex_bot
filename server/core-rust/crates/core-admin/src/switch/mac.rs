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
fn grant(s: &State, mode: &str) -> Result<()> {
    permit(s, mode, "first-cut").map(|_| ())
}
fn node(s: &State, mode: &str) -> Result<()> {
    permit(s, mode, "node-mode")?;
    ensure(NODE)
}
fn permit(s: &State, mode: &str, name: &str) -> Result<bool> {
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
        stop(NODE)?;
    }
    let tmp = path.join(Uuid::new_v4().to_string());
    let mut file = files::create(&tmp)?;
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
    file.sync_all().map_err(|_| Failure::Disk)?;
    fs::rename(tmp, target).map_err(|_| Failure::Disk)?;
    files::sync_dir(&path)?;
    Ok(true)
}
pub fn reconcile(s: &State) -> Result<()> {
    if !cfg!(target_os = "macos") {
        return Err(Failure::Permission);
    }
    match s.next {
        Step::Backup => ensure(DB),
        Step::RoutePublic => {
            // The public listener must serve N even while W is starting.
            grant(s, "gateway")?;
            node(s, "legacy-only")?;
            ensure(EDGE)
        }
        Step::EnableWork => {
            grant(s, "workspace")?;
            ensure(WORK)
        }
        Step::Hold => grant(s, "hold"),
        Step::RouteLegacy => node(s, "legacy-only"),
        Step::StartSafe => node(s, "node-safe"),
        Step::ResumeNode => node(
            s,
            if s.paused.is_empty() {
                "node-active"
            } else {
                "node-safe"
            },
        ),
        Step::Cancel => {
            grant(s, "hold")?;
            node(s, "node-active")
        }
        Step::StopRust => {
            grant(s, "hold")?;
            let work = stop(WORK);
            let edge = stop(EDGE);
            work.and(edge)
        }
        _ => Ok(()),
    }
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
