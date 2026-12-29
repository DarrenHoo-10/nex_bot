//! This is a test target only. The supervisor retaining the actual children
//! survives a crashing controller and runs within one private test directory.
#![cfg(all(test, target_os = "linux"))]
use std::{
    env, fs,
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    process::ExitCode,
    time::Duration,
};

fn main() -> io::Result<ExitCode> {
    let path = env::current_exe()?;
    let root = path
        .parent()
        .and_then(|p| p.parent())
        .ok_or(io::ErrorKind::PermissionDenied)?;
    if !root
        .file_name()
        .is_some_and(|p| p.as_encoded_bytes().starts_with(b"nex-drill-"))
        || fs::read(root.join(".isolated"))? != b"synthetic"
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let mut peer = UnixStream::connect(root.join("run/launchd.sock"))?;
    peer.set_read_timeout(Some(Duration::from_secs(10)))?;
    peer.set_write_timeout(Some(Duration::from_secs(2)))?;
    for arg in env::args_os().skip(1) {
        peer.write_all(arg.as_encoded_bytes())?;
        peer.write_all(&[0])?;
    }
    peer.shutdown(Shutdown::Write)?;
    let mut status = [0];
    peer.read_exact(&mut status)?;
    if status[0] == 0 {
        io::copy(&mut peer, &mut io::stdout())?;
    } else {
        io::copy(&mut peer, &mut io::stderr())?;
    }
    Ok(ExitCode::from(status[0]))
}
