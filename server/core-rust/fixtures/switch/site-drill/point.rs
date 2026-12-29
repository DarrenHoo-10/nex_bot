//! Linked only in the throwaway Linux source tree made by instrument.py.
//! The fixture process confirms the exact event before deciding whether to
//! interrupt, so dropped, reordered or missing observations fail the trial.
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    time::Duration,
};

pub(super) fn point(event: &str) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|p| {
            p.file_name()
                .is_some_and(|x| x.as_encoded_bytes().starts_with(b"nex-drill-"))
        })
        .expect("not a drill build");
    assert_eq!(std::fs::read(root.join(".isolated")).unwrap(), b"synthetic");
    let mut peer = UnixStream::connect(root.join("run/boundaries.sock")).unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    peer.write_all(event.as_bytes()).unwrap();
    peer.write_all(b"\n").unwrap();
    let mut code = [0];
    peer.read_exact(&mut code).unwrap();
    match code[0] {
        b'C' => (),
        b'X' => std::process::exit(86),
        _ => panic!("incomplete drill observation"),
    }
}
