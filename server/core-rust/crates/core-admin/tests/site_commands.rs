//! The only command substitutes in the site drill. The simulator stays in
//! the fixture directory and persists launchd/process state across calls.
use rusqlite::Connection;
use std::{fs, path::PathBuf, process::Command};
use uuid::Uuid;

const COMMANDS: &str = include_str!("../../../fixtures/switch/site-drill/commands.py");
const GUI: &str = "gui/501/cn.nexorai.nexbot-core";

struct Commands(PathBuf);
impl Commands {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("nex-drill-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("bin")).unwrap();
        fs::write(root.join(".isolated"), b"synthetic").unwrap();
        for name in ["commands.py", "launchctl", "lsof", "ps", "kill"] {
            fs::write(root.join("bin").join(name), COMMANDS).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(
                    root.join("bin").join(name),
                    fs::Permissions::from_mode(0o700),
                )
                .unwrap();
            }
        }
        let fixture = Self(root);
        fixture.run("commands.py", &["init"], 0);
        fixture
    }
    fn run(&self, exe: &str, args: &[&str], rc: i32) -> (String, String) {
        let output = Command::new(if cfg!(windows) { "python" } else { "python3" })
            .args(["-I", "-B"])
            .arg(self.0.join("bin").join(exe))
            .args(args)
            .current_dir(&self.0)
            .output()
            .expect("scripted command");
        let err = String::from_utf8(output.stderr)
            .unwrap()
            .replace("\r\n", "\n");
        assert_eq!(output.status.code(), Some(rc), "{exe}: {err}");
        (
            String::from_utf8(output.stdout)
                .unwrap()
                .replace("\r\n", "\n"),
            err,
        )
    }
    fn db(&self) -> Connection {
        Connection::open(self.0.join("sim.sqlite")).unwrap()
    }
}
impl Drop for Commands {
    fn drop(&mut self) {
        if self.0.parent() == Some(std::env::temp_dir().as_path())
            && self.0.join(".isolated").is_file()
        {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}

#[test]
fn captured_mac_output_and_delayed_bootout_survive_new_processes() {
    let cmds = Commands::new();
    let listener = ["-w", "-nP", "-a", "-iTCP:8799", "-sTCP:LISTEN", "-Fpn"];
    let ps = ["-axo", "pid=,ppid=,pgid=,uid=,comm="];
    let (body, err) = cmds.run("lsof", &listener, 0);
    assert_eq!(body, "p70144\nf27\nn127.0.0.1:8799\n");
    assert!(err.starts_with("lsof: WARNING:"));
    let status = cmds.run("launchctl", &["print", GUI], 0).0;
    assert!(status.contains("program = /usr/bin/caffeinate"));
    assert!(status.contains("pid = 70144"));
    assert!(status.contains("state = running"));
    assert!(status.contains("exit timeout = 5"));
    cmds.run("launchctl", &["disable", GUI], 0);
    cmds.run("launchctl", &["bootout", GUI], 36);
    assert!(
        cmds.run("launchctl", &["print", GUI], 113)
            .1
            .contains("Could not find service")
    );
    for _ in 0..2 {
        assert!(
            cmds.run("ps", &ps, 0)
                .0
                .contains("70144 1 70144 501 /usr/local/bin/node")
        );
    }
    let after = cmds.run("ps", &ps, 0).0;
    assert!(!after.contains("70144"));
    assert!(after.contains("79900 1 79900 501 /usr/local/bin/node"));
    cmds.run("lsof", &listener, 1);
    cmds.run("kill", &["-0", "70144"], 1);
    cmds.db()
        .execute("UPDATE scenario SET value=0 WHERE k='desktop'", [])
        .unwrap();
    assert!(
        cmds.run("launchctl", &["print", "gui/501"], 113)
            .1
            .contains("Could not find domain for")
    );
}

#[test]
fn simulator_records_transient_dual_writers_even_after_a_later_stop() {
    let cmds = Commands::new();
    let job = "system/cn.nexorai.core.workspace";
    cmds.run("launchctl", &["enable", job], 0);
    cmds.run(
        "launchctl",
        &[
            "bootstrap",
            "system",
            "/fixture/cn.nexorai.core.workspace.plist",
        ],
        0,
    );
    cmds.run("kill", &["-TERM", "-70202"], 0);
    cmds.run("kill", &["-0", "70202"], 1);
    let overlap: i64 = cmds
        .db()
        .query_row(
            "SELECT count(*) FROM events WHERE old_writer AND rust_writer",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(overlap, 1);
}
