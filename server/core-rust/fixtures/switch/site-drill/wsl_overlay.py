"""Bind the disposable instrumented copy to its one Linux rehearsal root."""
from pathlib import Path
import os

from wsl_site import private, within


def overlay(root):
    private(root)
    if (root / ".git").exists():
        raise ValueError("a throwaway archive is required")
    src = root / "server/core-rust/crates/core-admin/src"
    changes = {}
    uid = os.getuid()
    pg = root / "pg/usr/lib/postgresql/17/bin"
    lib = root / "pg/usr/lib/x86_64-linux-gnu"
    switch = "switch/"
    owner = switch + "target/owner"

    def edit(module, old, new, count=1):
        path = within(root, src / (module + ".rs"))
        if path.stat().st_nlink != 1 or path.stat().st_uid != uid:
            raise ValueError("unsafe archive")
        text = changes.get(path, path.read_text())
        if text.count(old) != count:
            raise ValueError(f"adapter no longer matches {module}: {old[:36]}")
        changes[path] = text.replace(old, new)

    # The Linux build refuses all other installations. No runtime root flag or env override.
    edit(switch + "mod", "mod point;", f"""mod point;

pub(crate) fn rehearsal() -> bool {{
    let root = Path::new("{root}");
    use std::os::unix::fs::MetadataExt;
    cfg!(all(target_os="linux", feature="isolated-site-drill"))
        && nix::unistd::geteuid().as_raw() == {uid}
        && root.canonicalize().as_deref().ok() == Some(root)
        && root.metadata().is_ok_and(|m| m.uid()=={uid} && m.mode() & 0o7777 == 0o700)
        && std::fs::read(root.join(".isolated")).is_ok_and(|data|data == b"synthetic")
}}""")
    edit(switch + "mode", 'pub const DRILL: &str = "/Users/Shared/nexbot-drill";',
         f'pub const DRILL: &str = "{root}";')
    edit(switch + "host", "if nix::unistd::geteuid().as_raw() != 0 {",
         'if !rehearsal() || root != Path::new(mode::DRILL).join("control") {')
    edit(switch + "host", ".uid()\n                    != 0", f".uid()\n                    != {uid}")
    edit(switch + "mode", "m.uid() != 0", f"m.uid() != {uid}", 2)
    edit("site/mod", "m.uid() != 0", f"m.uid() != {uid}")
    edit("site/mod", 'if !cfg!(target_os = "macos") {', "if !rehearsal() {")
    # Capture only fixed command names, never the requests or probe results.
    edit("site/mod", "        let log = diagnostics::open(action, input)?;", r"""
        if matches!(action, "preflight" | "admission" | "primary" | "public") {
            let name = if action == "admission" && config.is_some() { "publish" } else { action };
            let mut trace = std::fs::OpenOptions::new().append(true)
                .open(Path::new(mode::DRILL).join("run/import-order")).map_err(|_| Failure::Disk)?;
            writeln!(trace, "{name}").map_err(|_| Failure::Disk)?;
        }
        let log = diagnostics::open(action, input)?;""")
    edit(switch + "mac", 'if cfg!(target_os = "macos") {',
         "if mode == mode::Mode::Drill && rehearsal() {")
    edit(switch + "mac", 'if !cfg!(target_os = "macos") {',
         "if mode != mode::Mode::Drill || !rehearsal() {")
    edit(switch + "mac", 'Command::new("/bin/launchctl")', f'Command::new("{root}/bin/launchctl")')
    edit(switch + "mac", '"/Library/LaunchDaemons/{label}.plist"', f'"{root}/launchd/{{label}}.plist"')
    edit(switch + "mac", "m.uid() != 0", f"m.uid() != {uid}")
    edit(switch + "mac", "file.set_permissions(fs::Permissions::from_mode(0o644))",
         "file.set_permissions(fs::Permissions::from_mode(0o444))")
    edit(switch + "mac", 'Command::new("/usr/sbin/sysctl")\n            .args(["-n", "kern.bootsessionuuid"])',
         'Command::new("/bin/cat").arg("/proc/sys/kernel/random/boot_id")')
    edit("site/system", "let output = Command::new(tool)", f"""let tool = match tool {{
            "/bin/launchctl" => "{root}/bin/launchctl",
            "/usr/sbin/lsof" => "/usr/bin/lsof",
            "/bin/ps" => "/bin/ps",
            _ => return Err(Failure::Permission),
        }};
        let output = Command::new(tool)""")
    edit("site/system", '&["-axo", "pid=,ppid=,pgid=,uid=,comm="]',
         '&["-e", "-ww", "-o", "pid=,ppid=,pgid=,uid=,exe="]')
    edit("site/system", '&["-awwxo", "pid=,uid=,user=,command="]',
         '&["-e", "-ww", "-o", "pid=,uid=,user=,args="]')
    edit("site/system", "line.strip_prefix('n') == Some(path)",
         """line.strip_prefix('n').is_some_and(|n| n == path ||
             n.strip_prefix(path).is_some_and(|s| s == " type=STREAM" || s.starts_with(" type=STREAM (")))""")

    # initdb, peer login and the process running the controller all use the fixture uid.
    # The bootstrap SQL role is still distinct from controller, runtime and import logins.
    edit(owner, 'if !cfg!(target_os = "macos")',
         'if !rehearsal() || site.mode != mode::Mode::Drill')
    edit(owner, '"/opt/homebrew/opt/postgresql@17/bin"', f'"{pg}"')
    edit(owner, ".uid()\n            != 0", f".uid()\n            != {uid}")
    edit(owner, '"/Users/Shared/nexbot-local/run/pg",\n                "-p",\n                "55432",',
         f'"{root}/run/pg",\n                "-p",\n                "56432",')
    edit(owner, 'let mut cmd = Command::new("/usr/bin/sudo");',
         """if !rehearsal() || !(tool == format!("{BIN}/psql") || tool == "/usr/bin/env") {
        return Err(Failure::Permission);
    }
    let mut cmd = Command::new(tool);""")
    edit(owner, """.args([
            "-n",
            "-u",
            "_nex_pg",
            "--",
            "/usr/bin/env",
            &format!("PGAPPNAME={tag}"),
            tool,
        ])""", f""".env("PGAPPNAME",tag)
        .env("LD_LIBRARY_PATH","{lib}")""")
    edit(switch + "postgres", '.env("PGHOST", &cluster.socket)',
         f'.env("LD_LIBRARY_PATH","{lib}").env("PGHOST", &cluster.socket)')
    changes[within(root, src / (owner + ".rs"))] += "\n" + Path(__file__).with_name("wsl_check.rs").read_text()
    for path, text in changes.items():
        path.write_text(text)
