//! This gate conveys no write authority. A fresh challenge over the
//! authenticated ordinary service socket is required on every inspection.
use super::*;

#[cfg(unix)]
#[derive(Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(deny_unknown_fields)]
struct Gate {
    version: u8,
    cut_id: Uuid,
    rollback_id: Uuid,
    epoch: u64,
    boot: Uuid,
    base: PathBuf,
    data: PathBuf,
    release: String,
    service_sha256: String,
    workspaces_sha256: String,
}
#[derive(Deserialize)]
struct Manifest {
    #[serde(rename = "nodeReturn", deserialize_with = "files::named")]
    image: Image,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Image {
    version: u8,
    service_sha256: String,
    workspaces_sha256: String,
}

impl Image {
    fn verify(bytes: &[u8], release: &str, service: &str, workspaces: &str) -> Result<Self> {
        let err = Failure::NodeIsolationProbeUnavailable;
        let mut parser = serde_json::Deserializer::from_slice(bytes);
        let m: Manifest = files::named(&mut parser)
            .and_then(|m| parser.end().map(|_| m))
            .map_err(|_| Failure::NodeIsolationProbeUnavailable)?;
        let i = m.image;
        if digest(bytes) != release
            || i.version != 1
            || !valid_hash(service)
            || !valid_hash(workspaces)
            || i.service_sha256 != service
            || i.workspaces_sha256 != workspaces
        {
            return Err(err);
        }
        Ok(i)
    }
}

#[cfg(unix)]
mod process;
#[cfg(unix)]
mod unix {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const MARKER: &str = "node-return.json";

    fn bytes(path: &Path, owner: u32, max: u64) -> Result<Vec<u8>> {
        if !legacy_env::legacy_file(path, owner) {
            return Err(Failure::Permission);
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| Failure::Permission)?;
        let m = file.metadata().map_err(|_| Failure::Permission)?;
        if m.uid() != owner
            || !m.is_file()
            || m.mode() & 0o7022 != 0
            || m.nlink() != 1
            || m.len() == 0
            || m.len() > max
        {
            return Err(Failure::Permission);
        }
        let mut raw = Vec::new();
        file.take(max + 1)
            .read_to_end(&mut raw)
            .map_err(|_| Failure::Permission)?;
        if raw.len() as u64 != m.len() {
            return Err(Failure::Stale);
        }
        Ok(raw)
    }

    fn image(mode: mode::Mode, ops: &Operations, s: &State) -> Result<(PathBuf, Image)> {
        let base = Path::new(mode.targets().base);
        let service =
            legacy_env::return_service(base, mode, &ops.label, &ops.plist, &ops.data, ops.uid)
                .map_err(|e| e.failure)?;

        let owner = if mode == mode::Mode::Drill {
            0
        } else {
            ops.uid
        };
        window::permits(base)?;
        let m = bytes(&base.join("current/manifest.json"), 0, 1 << 20)?;
        let selected = selected_pair(&m, &s.release, &service, owner)?;
        Ok((service, selected))
    }

    fn selected_pair(manifest: &[u8], release: &str, service: &Path, owner: u32) -> Result<Image> {
        if !service.ends_with("core/service.js") {
            return Err(Failure::Permission);
        }
        let parent = service.parent().ok_or(Failure::Permission)?;
        Image::verify(
            manifest,
            release,
            &digest(&bytes(service, owner, 64 << 20)?),
            &digest(&bytes(&parent.join("workspaces.js"), owner, 64 << 20)?),
        )
    }

    // Setup has no cut state yet. Use the very same opens and image checks
    // as ordinary handback without requiring a running controller or gate.
    pub(in crate::site) fn verify_launcher_pair(
        manifest: &[u8],
        release: &str,
        service: &Path,
        owner: u32,
    ) -> Result<()> {
        selected_pair(manifest, release, service, owner).map(drop)
    }

    pub(in crate::site) fn verify_selected_image(
        mode: mode::Mode,
        ops: &Operations,
        s: &State,
    ) -> Result<()> {
        image(mode, ops, s)
            .map(|_| ())
            .map_err(|_| Failure::NodeIsolationProbeUnavailable)
    }

    fn socket(base: &Path, uid: u32) -> Result<PathBuf> {
        let dir = base.join("legacy");
        if !legacy_env::private(&dir, true, Some(uid)) {
            return Err(Failure::Permission);
        }
        Ok(dir.join("node-return.sock"))
    }

    fn socket_id(path: &Path, uid: u32) -> Result<(u64, u64)> {
        let m = path.symlink_metadata().map_err(|_| Failure::Health)?;
        if !m.file_type().is_socket()
            || m.uid() != uid
            || m.mode() & 0o7777 != 0o600
            || m.nlink() != 1
        {
            return Err(Failure::Permission);
        }
        Ok((m.dev(), m.ino()))
    }

    fn access(base: &Path) -> Result<()> {
        if node_db::delegated(base, node_db::Query::ReturnAccess, None)? != Value::Bool(true) {
            return Err(Failure::Permission);
        }
        Ok(())
    }
    fn gate(mode: mode::Mode, ops: &Operations, s: &State) -> Result<Gate> {
        let (_, i) = image(mode, ops, s).map_err(|_| Failure::NodeIsolationProbeUnavailable)?;
        let base = PathBuf::from(mode.targets().base);
        access(&base)?;
        let socket = socket(&base, ops.uid)?;
        match socket.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Ok(_) => {
                socket_id(&socket, ops.uid)?;
            }
            _ => return Err(Failure::Permission),
        }
        if s.cut_id.is_nil() || s.boot.is_nil() || s.epoch() > 9_007_199_254_740_991 {
            return Err(Failure::Stale);
        }
        Ok(Gate {
            version: 1,
            cut_id: s.cut_id,
            rollback_id: s
                .rollback_id
                .filter(|id| !id.is_nil())
                .ok_or(Failure::Stale)?,
            epoch: s.epoch(),
            boot: s.boot,
            base,
            data: ops.data.clone(),
            release: s.release.clone(),
            service_sha256: i.service_sha256,
            workspaces_sha256: i.workspaces_sha256,
        })
    }

    impl Session<'_> {
        pub(in crate::site) fn verify_return_capability(&self) -> Result<()> {
            let (service, _) = image(self.site.mode, self.ops, &self.req.state)
                .map_err(|_| Failure::NodeIsolationProbeUnavailable)?;
            let base = Path::new(self.site.mode.targets().base);
            access(base)?;
            socket(base, self.ops.uid)?;
            if let Some(pid) = system::listeners(self.machine)? {
                process::check(self.machine, pid, self.ops, self.site.mode, &service)?;
            } else if self.req.state.next != Step::StopNode || !self.gui_absent()? {
                return Err(Failure::SingleWriter);
            }
            Ok(())
        }
    }

    fn read(dir: &Path) -> Result<Option<Gate>> {
        window::read(&dir.join(MARKER))?
            .map(|raw| {
                let g: Gate = serde_json::from_slice(&raw).map_err(|_| Failure::Stale)?;
                if serde_json::to_vec(&g).map_err(|_| Failure::Stale)? != raw {
                    return Err(Failure::Stale);
                }
                Ok(g)
            })
            .transpose()
    }

    pub(crate) fn cleanup(root: &Path, site: &Site, s: &State) -> Result<()> {
        let base = Path::new(site.mode.targets().base);
        if root != base.join("control") || s.rollback_id.is_some() {
            return Ok(());
        }
        let dir = window::permits(base)?;
        if let Some(g) = read(&dir)? {
            if g.base != base
                || g.data != site.inventory.main.parent().ok_or(Failure::Permission)?
                || g.epoch.checked_add(1) != Some(s.cut_epoch)
                || g.cut_id == s.cut_id
                || g.rollback_id.is_nil()
            {
                return Err(Failure::Stale);
            }
            fs::remove_file(dir.join(MARKER)).map_err(|_| Failure::Disk)?;
            files::sync_dir(&dir)?;
        }
        Ok(())
    }

    impl isolation::Guard for Mac {
        fn prepare(&self, ops: &Operations, s: &State) -> Result<String> {
            let gate = gate(self.0, ops, s)?;
            Ok(digest(
                &serde_json::to_vec(&gate).map_err(|_| Failure::Isolation)?,
            ))
        }
        fn publish(&self, ops: &Operations, s: &State, expected: &str) -> Result<()> {
            let g = gate(self.0, ops, s)?;
            let dir = window::permits(&g.base)?;
            if digest(&serde_json::to_vec(&g).map_err(|_| Failure::Isolation)?) != expected {
                return Err(Failure::Stale);
            }
            if let Some(old) = read(&dir)? {
                if old != g {
                    return Err(Failure::Stale);
                }
            } else {
                window::save_bound(&dir, MARKER, &g)?;
            }
            access(&g.base)?;
            if read(&dir)?.as_ref() != Some(&g) {
                return Err(Failure::Stale);
            }
            Ok(())
        }
        fn inspect(&self, request: &[u8]) -> Result<isolation::PeerReply> {
            let base = Path::new(self.targets().base);
            let dir = window::permits(base)?;
            let g = read(&dir)?.ok_or(Failure::Stale)?;
            let q: Value = serde_json::from_slice(request).map_err(|_| Failure::Isolation)?;
            let id = q["pid"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or(Failure::Isolation)?;
            if q["gate_sha256"] != digest(&serde_json::to_vec(&g).map_err(|_| Failure::Stale)?)
                || g.base != base
            {
                return Err(Failure::Stale);
            }
            let root = base.join("control");
            let site = Site::load(&root)?;
            let ops = Operations::load(&root, &site)?;
            let uid = ops.uid;
            let state = Journal::read(&root)?;
            site.bind(&state)?;
            if (g.cut_id, g.rollback_id, g.epoch, g.boot)
                != (
                    state.cut_id,
                    state.rollback_id.ok_or(Failure::Stale)?,
                    state.epoch(),
                    state.boot,
                )
            {
                return Err(Failure::Stale);
            }
            let path = socket(base, uid)?;
            let fingerprint = || -> Result<_> {
                let (service, image) = image(self.0, &ops, &state)?;
                if image.service_sha256 != g.service_sha256
                    || image.workspaces_sha256 != g.workspaces_sha256
                {
                    return Err(Failure::Stale);
                }
                let instance = process::check(self, id, &ops, self.0, &service)?;
                let holder = system::sockets(self, &path)?;
                if holder.is_empty() {
                    return Err(Failure::Health);
                }
                if holder != BTreeSet::from([id]) || read(&dir)?.as_ref() != Some(&g) {
                    return Err(Failure::Isolation);
                }
                Ok((service, instance, socket_id(&path, uid)?))
            };
            let before = fingerprint()?;
            let reply = postgres::run(exchange(&path, uid, id, request))?;
            if before != fingerprint()? {
                return Err(Failure::Stale);
            }
            Ok(reply)
        }
    }

    async fn exchange(
        path: &Path,
        uid: u32,
        pid: u32,
        request: &[u8],
    ) -> Result<isolation::PeerReply> {
        tokio::time::timeout(Duration::from_secs(2), async {
            let mut stream = tokio::net::UnixStream::connect(path)
                .await
                .map_err(|_| Failure::Health)?;
            let peer = stream.peer_cred().map_err(|_| Failure::Permission)?;
            let peer_pid = peer
                .pid()
                .and_then(|id| u32::try_from(id).ok())
                .ok_or(Failure::Permission)?;
            if peer.uid() != uid || peer_pid != pid {
                return Err(Failure::Permission);
            }
            stream
                .write_all(request)
                .await
                .map_err(|_| Failure::Health)?;
            stream.write_all(b"\n").await.map_err(|_| Failure::Health)?;
            let mut body = Vec::new();
            stream
                .take(1_048_577)
                .read_to_end(&mut body)
                .await
                .map_err(|_| Failure::Health)?;
            if body.len() > 1 << 20 || body.pop() != Some(b'\n') || body.contains(&b'\n') {
                return Err(Failure::Isolation);
            }
            Ok(isolation::PeerReply {
                uid: peer.uid(),
                pid: peer_pid,
                body,
            })
        })
        .await
        .map_err(|_| Failure::Health)?
    }
    #[cfg(test)]
    #[test]
    fn selected_launcher_pair_is_independent_of_staged_node_and_gateway_material() {
        use std::os::unix::fs::symlink;
        let tmp = files::Temporary::dir(Path::new("/tmp")).unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let owner = root.metadata().unwrap().uid();
        let chosen = root.join("desktop/nexbot/releases/release-fixture/core");
        let copy = root.join("base/node/core");
        let entry = chosen.join("service.js");
        for dir in [&chosen, &copy] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("service.js"), b"entry").unwrap();
            fs::write(dir.join("workspaces.js"), b"workspaces").unwrap();
        }
        let manifest = serde_json::to_vec(&json!({"nodeReturn":{"version":1,
            "serviceSha256":digest(b"entry"),"workspacesSha256":digest(b"workspaces")}}))
        .unwrap();
        let release = digest(&manifest);
        let verify = || selected_pair(&manifest, &release, &entry, owner);
        verify().unwrap();
        assert!(selected_pair(&manifest, &digest(b"other"), &entry, owner).is_err());
        assert!(selected_pair(&manifest, &release, &entry, owner.wrapping_add(1)).is_err());
        for name in ["service.js", "workspaces.js"] {
            let actual = chosen.join(name);
            let original = fs::read(&actual).unwrap();
            fs::write(&actual, b"different").unwrap();
            assert!(verify().is_err(), "{name}");
            fs::remove_file(&actual).unwrap();
            assert!(verify().is_err());
            symlink(copy.join(name), &actual).unwrap();
            assert!(verify().is_err());
            fs::remove_file(&actual).unwrap();
            fs::write(&actual, original).unwrap();
            verify().unwrap();
        }
        // Handback has only the authenticated release and actual pair.
        // Neither UI nor G/W/PG nor the legacy-only image is involved.
        fs::rename(&copy, root.join("unavailable")).unwrap();
        verify().unwrap();
    }

    #[cfg(test)]
    #[test]
    fn return_socket_uses_actual_peer_credentials_and_one_bounded_frame() {
        use std::os::unix::{fs::PermissionsExt, net::UnixListener};
        let tmp = files::Temporary::dir(Path::new("/tmp")).unwrap();
        let path = tmp.path().join("proof.sock");
        let listener = UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let uid = nix::unistd::geteuid().as_raw();
        let pid = std::process::id();
        assert!(socket_id(&path, uid.wrapping_add(1)).is_err());
        socket_id(&path, uid).unwrap();
        let responder = std::thread::spawn(move || {
            for (n, mut stream) in listener.incoming().take(4).map(|s| s.unwrap()).enumerate() {
                let mut line = [0; 3];
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                if n < 2 {
                    assert_eq!(stream.read(&mut line).unwrap(), 0);
                    continue;
                }
                stream.read_exact(&mut line).unwrap();
                assert_eq!(&line, b"{}\n");
                stream
                    .write_all(if n == 2 { b"{}\n{}\n" } else { b"{}\n" })
                    .unwrap();
            }
        });
        for (u, p) in [(uid, pid + 1), (uid.wrapping_add(1), pid), (uid, pid)] {
            assert!(postgres::run(exchange(&path, u, p, b"{}")).is_err());
        }
        let reply = postgres::run(exchange(&path, uid, pid, b"{}")).unwrap();
        assert_eq!(
            (reply.uid, reply.pid, reply.body.as_slice()),
            (uid, pid, &b"{}"[..])
        );
        responder.join().unwrap();
    }
}
#[cfg(unix)]
pub(crate) use unix::cleanup;
#[cfg(unix)]
pub(super) use unix::{verify_launcher_pair, verify_selected_image};

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn return_manifest_pins_both_binaries_and_rejects_duplicate_or_extra_claims() {
        let service = digest(b"entry");
        let workspace = digest(b"workspaces");
        let image = json!({"version":1,"serviceSha256":service,"workspacesSha256":workspace});
        let valid = format!(r#"{{"nodeReturn":{image}}}"#);
        let check = |data: &str, ws: &str| {
            Image::verify(data.as_bytes(), &digest(data.as_bytes()), &service, ws)
        };
        check(&valid, &workspace).unwrap();
        assert!(check(&valid, &service).is_err());
        assert!(check("{}", &workspace).is_err());
        let tuple = json!({"nodeReturn":[1,service,workspace]});
        assert!(check(&tuple.to_string(), &workspace).is_err());
        assert!(
            check(
                &format!(r#"{{"nodeReturn":{image},"nodeReturn":{image}}}"#),
                &workspace
            )
            .is_err()
        );
        assert!(
            check(
                &valid.replace("\"version\":1", "\"version\":1,\"version\":1"),
                &workspace
            )
            .is_err()
        );
        assert!(
            check(
                &valid.replace("\"version\":1", "\"version\":1,\"extra\":1"),
                &workspace
            )
            .is_err()
        );
    }
}
