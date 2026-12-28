//! Run only on the throwaway WSL installation, with a fresh private fixture.
use super::*;
use std::{fs, os::unix::fs::PermissionsExt};
#[test]
#[ignore = "requires root and a disposable Linux drill build"]
fn timed_out_program_leaves_no_live_descendant() {
    assert!(nix::unistd::geteuid().is_root());
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|p| {
            p.file_name()
                .is_some_and(|s| s.as_encoded_bytes().starts_with(b"nex-drill-"))
        })
        .unwrap();
    assert_eq!(fs::read(root.join(".isolated")).unwrap(), b"synthetic");
    let dir = files::Temporary::dir(root).unwrap();
    let program = dir.path().join("timer");
    let receipt = dir.path().join("pid");
    let body = b"#!/bin/sh\n/bin/sleep 38 &\necho $! > \"$2\"\nwait\n";
    fs::write(&program, body).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let program = Program {
        path: program,
        sha256: digest(body),
    };
    let result = program.raw("timer", Some(&receipt), &Value::Null, 256);
    assert_eq!(result.unwrap_err(), Failure::Uncertain);
    let pid = fs::read_to_string(receipt)
        .unwrap()
        .trim()
        .parse::<u32>()
        .unwrap();
    let live =
        || fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "));
    let deadline = Instant::now() + Duration::from_secs(1);
    while live() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let survived = live();
    // No signal to an arbitrary PID. The private child is itself bounded.
    let cleanup = Instant::now() + Duration::from_secs(10);
    while live() && Instant::now() < cleanup {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!live(), "fixture failed to exit");
    assert!(!survived, "grandchild lived beyond program deadline");
}
