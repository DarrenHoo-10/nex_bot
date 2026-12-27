//! Host hooks run as group leaders. All descendants of a supervised hook
//! stay in that group, so timing out the outer hook also cancels Node. A
//! standalone tool (including a scheduled export) owns a fresh child group.
use std::process::{Child, Command};

pub(crate) fn configure(_command: &mut Command) -> bool {
    #[cfg(unix)]
    {
        use nix::unistd::{getpgrp, getpid};
        use std::os::unix::process::CommandExt;
        if std::env::var_os("NEX_SWITCH_HOOK_GROUP").as_deref() == Some("1".as_ref())
            && getpgrp() == getpid()
            && getpid().as_raw() > 1
        {
            return true;
        }
        _command.process_group(0);
    }
    false
}
pub(crate) fn terminate(process: &mut Child, _hook_group: bool) {
    #[cfg(unix)]
    {
        use nix::{
            sys::signal::{Signal, killpg},
            unistd::{Pid, getpid},
        };
        // On an inner deadline the hook itself is cancelled, too. The
        // controller lives outside this group and records a failed action.
        let group = if _hook_group {
            getpid()
        } else {
            Pid::from_raw(process.id() as i32)
        };
        if group.as_raw() > 1 {
            let _ = killpg(group, Signal::SIGKILL);
        }
    }
    let _ = process.kill();
    let _ = process.wait();
}

#[cfg(all(test, unix))]
#[test]
fn timeout_closes_descendant_pipe_even_when_leader_exits_first() {
    use std::io::Read;
    let mut cmd = Command::new("/bin/sh");
    let shared = configure(&mut cmd);
    assert!(!shared);
    let mut child = cmd
        .args(["-c", "sleep 30 & echo ready; exit 0"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = child.stdout.take().unwrap();
    let mut ready = [0; 6];
    pipe.read_exact(&mut ready).unwrap();
    assert_eq!(&ready, b"ready\n");
    child.wait().unwrap();
    terminate(&mut child, false);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(pipe.read(&mut ready).unwrap()).unwrap());
    assert_eq!(
        rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap(),
        0
    );
}
