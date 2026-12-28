//! Drop privileges only in the disposable SQLite/access worker. Apple
//! targets deliberately do not expose initgroups in nix 0.32. Use the
//! system launcher's isolated stdlib before exec of our root-only binary,
//! then independently verify the actual group set after setgid/setuid.
use super::*;
use std::collections::BTreeSet;
const GUI: u32 = 501;

#[cfg(target_os = "macos")]
pub(super) fn bootstrap(exe: &Path) -> std::process::Command {
    const SET_GROUPS: &str = r#"
import os, pwd, sys
if os.getuid() or os.geteuid():
    raise SystemExit(20)
a=pwd.getpwuid(501)
if a.pw_uid != 501 or not a.pw_gid:
    raise SystemExit(20)
os.initgroups(a.pw_name,a.pw_gid)
os.execve(sys.argv[1],[sys.argv[1],"site","node-sqlite"],{})
"#;
    let mut cmd = std::process::Command::new("/usr/bin/python3");
    cmd.current_dir("/")
        .args(["-I", "-S", "-B", "-c", SET_GROUPS])
        .arg(exe);
    cmd
}

#[cfg(any(target_os = "macos", test))]
fn parse_groups(bytes: &[u8]) -> Result<BTreeSet<u32>> {
    let text = std::str::from_utf8(bytes).map_err(|_| Failure::Permission)?;
    if text.lines().count() != 1 {
        return Err(Failure::Permission);
    }
    text.split_ascii_whitespace()
        .map(|v| v.parse::<u32>().map_err(|_| Failure::Permission))
        .collect()
}
#[cfg(target_os = "macos")]
fn groups(account: bool) -> Result<BTreeSet<u32>> {
    let mut cmd = std::process::Command::new("/usr/bin/id");
    cmd.env_clear().current_dir("/").arg("-G");
    if account {
        cmd.arg("501");
    }
    let out = cmd.output().map_err(|_| Failure::Permission)?;
    if !out.status.success() || !out.stderr.is_empty() {
        return Err(Failure::Permission);
    }
    parse_groups(&out.stdout)
}

fn check(
    primary: u32,
    uid: [u32; 2],
    gid: [u32; 2],
    actual: &BTreeSet<u32>,
    expected: &BTreeSet<u32>,
) -> Result<()> {
    if primary == 0
        || uid != [GUI; 2]
        || gid != [primary; 2]
        || !expected.contains(&primary)
        || expected.contains(&0)
        || expected != actual
    {
        return Err(Failure::Permission);
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn enter() -> Result<()> {
    use nix::unistd::{Uid, User, getegid, geteuid, getgid, getuid, setgid, setuid};
    if !geteuid().is_root() || !getuid().is_root() {
        return Err(Failure::Permission);
    }
    let user = User::from_uid(Uid::from_raw(GUI))
        .map_err(|_| Failure::Permission)?
        .ok_or(Failure::Permission)?;
    if user.gid.as_raw() == 0 || user.uid.as_raw() != GUI {
        return Err(Failure::Permission);
    }
    #[cfg(target_os = "linux")]
    let expected = {
        use nix::unistd::{getgrouplist, initgroups};
        let name = std::ffi::CString::new(user.name).map_err(|_| Failure::Permission)?;
        let list = getgrouplist(&name, user.gid).map_err(|_| Failure::Permission)?;
        initgroups(&name, user.gid).map_err(|_| Failure::Permission)?;
        list.into_iter().map(|g| g.as_raw()).collect()
    };
    #[cfg(target_os = "macos")]
    let expected = groups(true)?;
    setgid(user.gid).map_err(|_| Failure::Permission)?;
    setuid(user.uid).map_err(|_| Failure::Permission)?;
    #[cfg(target_os = "linux")]
    let actual = nix::unistd::getgroups()
        .map_err(|_| Failure::Permission)?
        .into_iter()
        .map(|g| g.as_raw())
        .collect();
    #[cfg(target_os = "macos")]
    let actual = groups(false)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    return check(
        user.gid.as_raw(),
        [getuid().as_raw(), geteuid().as_raw()],
        [getgid().as_raw(), getegid().as_raw()],
        &actual,
        &expected,
    );
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    Err(Failure::Permission)
}

#[cfg(test)]
#[test]
fn return_access_requires_real_and_effective_gui_identity_and_exact_groups() {
    let expected = parse_groups(b"20 80 501\n").unwrap();
    let valid = parse_groups(b"80 20 501\n").unwrap();
    check(20, [501; 2], [20; 2], &valid, &expected).unwrap();
    for args in [
        ([0, 501], [20; 2], valid.clone()),
        ([501, 0], [20; 2], valid.clone()),
        ([501; 2], [0, 20], valid.clone()),
        ([501; 2], [20, 0], valid.clone()),
        ([501; 2], [20; 2], BTreeSet::from([20, 501])),
        ([501; 2], [20; 2], BTreeSet::from([0, 20, 80, 501])),
    ] {
        assert!(check(20, args.0, args.1, &args.2, &expected).is_err());
    }
    assert!(parse_groups(b"20 wheel").is_err());
    assert!(parse_groups(b"20\n80").is_err());
}
