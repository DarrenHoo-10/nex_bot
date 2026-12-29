//! G owns this directory. It never needs access to the journal or control keys.
use super::*;
use http_body_util::{BodyExt, Full};
use hyper::{Request, body::Bytes, client::conn::http1};
use hyper_util::rt::TokioIo;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use tokio::{net::UnixStream, task::JoinSet};
use zeroize::Zeroizing;

pub(crate) enum Socket {
    Window,
    Health,
}

pub(crate) struct Endpoint {
    socket: PathBuf,
    uid: u32,
    file: (u64, u64),
    pid: Option<u32>,
}

fn fixed_base(control: &Path) -> Result<&'static Path> {
    use crate::switch::mode::{DRILL, PRODUCTION};
    [PRODUCTION, DRILL]
        .into_iter()
        .map(Path::new)
        .find(|base| control == base.join("control"))
        .ok_or(INPUT)
}

fn directory(path: &Path) -> Result<(u32, u32)> {
    let meta = path.symlink_metadata().map_err(|_| LIVE)?;
    require(meta.is_dir(), LIVE)?;
    Ok((meta.uid(), meta.mode() & 0o7777))
}

fn layout(
    base: &Path,
    batch: Option<Uuid>,
    uid: u32,
    stat: impl Fn(&Path) -> Result<(u32, u32)>,
) -> Result<PathBuf> {
    let control = base.join("control");
    let run = base.join("run");
    let dir = run.join("probes");
    require(
        uid != 0
            && base.is_absolute()
            && base
                .ancestors()
                .all(|p| p.symlink_metadata().is_ok_and(|m| m.is_dir()))
            && stat(base)? == (0, 0o700)
            && stat(&control)? == (0, 0o700)
            && stat(&run)? == (0, 0o755)
            && stat(&dir)? == (uid, 0o700),
        LIVE,
    )?;
    if let Some(id) = batch {
        require(stat(&control.join(id.to_string()))? == (0, 0o700), LIVE)?;
    }
    Ok(dir.join("probes.sock"))
}

fn identity(path: &Path, uid: u32) -> Result<(u64, u64)> {
    let parent = path.parent().ok_or(INPUT)?;
    require(
        parent
            .ancestors()
            .all(|p| p.symlink_metadata().is_ok_and(|m| m.is_dir()))
            && directory(parent)? == (uid, 0o700),
        LIVE,
    )?;
    let m = path.symlink_metadata().map_err(|_| LIVE)?;
    require(
        m.file_type().is_socket() && m.uid() == uid && m.mode() & 0o7777 == 0o600 && m.nlink() == 1,
        LIVE,
    )?;
    Ok((m.dev(), m.ino()))
}

pub(crate) fn preflight(base: &Path, uid: u32) -> Result<()> {
    let socket = layout(base, None, uid, directory)?;
    optional_socket(&socket, uid)?;
    optional_socket(&socket.with_file_name("health.sock"), uid)
}

fn optional_socket(socket: &Path, uid: u32) -> Result<()> {
    match socket.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(_) => identity(socket, uid).map(|_| ()),
        Err(_) => Err(LIVE),
    }
}

impl Endpoint {
    pub(crate) fn service(
        root: &Path,
        site: &crate::switch::host::Site,
        s: &crate::switch::State,
        channel: Socket,
    ) -> crate::switch::Result<Self> {
        use crate::switch::Failure;
        let base = fixed_base(root).map_err(|_| Failure::Permission)?;
        let uid = crate::site::legacy_env::system_uid(&site.protection.edge.user)
            .ok_or(Failure::Permission)?;
        if !nix::unistd::geteuid().is_root() || base != Path::new(site.mode.targets().base) {
            return Err(Failure::Permission);
        }
        site.bind(s)?;
        let path = layout(base, Some(s.cut_id), uid, directory).map_err(|_| Failure::Permission)?;
        let socket = match channel {
            Socket::Window => path,
            Socket::Health => path.with_file_name("health.sock"),
        };
        if matches!(socket.symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
            return Err(Failure::Uncertain);
        }
        let pid = crate::site::owned_probe(site, &socket)?;
        let file = identity(&socket, uid).map_err(|_| {
            if matches!(socket.symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
            {
                Failure::Uncertain
            } else {
                Failure::Permission
            }
        })?;
        Ok(Self {
            socket,
            uid,
            file,
            pid: Some(pid),
        })
    }

    pub(super) fn installed(ctx: &Context) -> Result<Self> {
        let base = fixed_base(&ctx.root)?;
        let uid = ctx.probe_uid.ok_or(INPUT)?;
        require(
            nix::unistd::geteuid().is_root()
                && ctx.batch_root == ctx.root.join(ctx.cut_id.to_string()),
            INPUT,
        )?;
        let socket = layout(base, Some(ctx.cut_id), uid, directory)?;
        let site = crate::switch::host::Site::load(&ctx.root).map_err(|_| INPUT)?;
        require(
            Path::new(site.mode.targets().base) == base
                && site.wid == ctx.wid
                && site.edge == ctx.edge
                && site.release == ctx.release
                && crate::site::legacy_env::system_uid(&site.protection.edge.user) == Some(uid),
            INPUT,
        )?;
        let pid = crate::site::owned_probe(&site, &socket).map_err(|_| LIVE)?;
        let mut pinned = Self::pin(socket, uid)?;
        pinned.pid = Some(pid);
        Ok(pinned)
    }

    pub(super) fn pin(socket: PathBuf, uid: u32) -> Result<Self> {
        let file = identity(&socket, uid)?;
        Ok(Self {
            socket,
            uid,
            file,
            pid: None,
        })
    }

    async fn stream(&self) -> Result<UnixStream> {
        require(identity(&self.socket, self.uid)? == self.file, LIVE)?;
        let stream = timeout(Duration::from_secs(1), UnixStream::connect(&self.socket))
            .await
            .map_err(|_| LIVE)?
            .map_err(|_| LIVE)?;
        // Verify the descriptor that will carry HTTP, not a separate test connection.
        let peer = stream.peer_cred().map_err(|_| LIVE)?;
        require(
            peer.uid() == self.uid
                && self
                    .pid
                    .is_none_or(|p| peer.pid().and_then(|id| u32::try_from(id).ok()) == Some(p))
                && identity(&self.socket, self.uid)? == self.file,
            LIVE,
        )?;
        Ok(stream)
    }

    pub(crate) fn process_binding(
        &self,
        site: &crate::switch::host::Site,
    ) -> crate::switch::Result<(u32, u64, u64)> {
        use crate::switch::Failure;
        let pid = crate::site::owned_probe(site, &self.socket)?;
        if self.pid != Some(pid)
            || identity(&self.socket, self.uid).map_err(|_| Failure::Uncertain)? != self.file
        {
            return Err(Failure::Uncertain);
        }
        Ok((pid, self.file.0, self.file.1))
    }
    pub(crate) async fn post<T: serde::de::DeserializeOwned>(
        &self,
        op: &str,
        input: Value,
    ) -> Result<T> {
        require(!self.socket.ends_with("health.sock"), LIVE)?;
        let data = self
            .exchange(
                &format!("/v1/probes/{op}"),
                input.to_string().into_bytes(),
                4 << 20,
            )
            .await?;
        require(identity(&self.socket, self.uid)? == self.file, LIVE)?;
        serde_json::from_slice(&data).map_err(|_| LIVE)
    }

    pub(crate) async fn health(&self, request: Vec<u8>) -> Result<Zeroizing<Vec<u8>>> {
        require(
            self.socket.ends_with("health.sock") && request.len() <= 4096,
            LIVE,
        )?;
        let bytes = self
            .exchange("/v1/health/inspect", request, 1 << 20)
            .await?;
        require(identity(&self.socket, self.uid)? == self.file, LIVE)?;
        Ok(bytes)
    }

    async fn exchange(
        &self,
        path: &str,
        input: Vec<u8>,
        limit: usize,
    ) -> Result<Zeroizing<Vec<u8>>> {
        let stream = self.stream().await?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|_| LIVE)?;
        // Drop cancels the driver if the caller times out while reading.
        let mut driver = JoinSet::new();
        driver.spawn(connection);
        let request = Request::post(path)
            .header("host", "localhost")
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from(input)))
            .map_err(|_| LIVE)?;
        let response = sender.send_request(request).await.map_err(|_| LIVE)?;
        require(response.status() == 200, LIVE)?;
        if matches!(path, "/v1/health/inspect" | "/v1/probes/shutdown") {
            let mut types = response
                .headers()
                .get_all(hyper::header::CONTENT_TYPE)
                .iter();
            require(
                types
                    .next()
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.split(';').next())
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
                    && types.next().is_none(),
                LIVE,
            )?;
        }
        let mut data = Zeroizing::new(Vec::new());
        let mut body = response.into_body();
        while let Some(frame) = body.frame().await {
            let chunk = frame.map_err(|_| LIVE)?.into_data().map_err(|_| LIVE)?;
            require(data.len() + chunk.len() <= limit, LIVE)?;
            data.extend_from_slice(&chunk);
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn fixed_control_and_batch_remain_separate_from_the_edge_uid() {
        let cut = Uuid::new_v4();
        let root = crate::switch::files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let base = root.path().canonicalize().unwrap();
        let socket = base.join("run/probes/probes.sock");
        assert!(fixed_base(&base.join("control")).is_err());
        for prefix in [crate::switch::mode::DRILL, crate::switch::mode::PRODUCTION] {
            assert_eq!(
                fixed_base(&Path::new(prefix).join("control")).unwrap(),
                Path::new(prefix)
            );
        }
        // Model only the five directory stat results. The same production predicate
        // checks all mode bits and disjoint identities, also on non-root CI hosts.
        let mut dirs = BTreeMap::from([
            (base.clone(), (0, 0o700)),
            (base.join("control"), (0, 0o700)),
            (base.join("control").join(cut.to_string()), (0, 0o700)),
            (base.join("run"), (0, 0o755)),
            (base.join("run/probes"), (71, 0o700)),
        ]);
        let check = |uid, dirs: &BTreeMap<PathBuf, (u32, u32)>| {
            layout(&base, Some(cut), uid, |p| dirs.get(p).copied().ok_or(INPUT))
        };
        assert_eq!(check(71, &dirs).unwrap(), socket);
        assert!(check(0, &dirs).is_err());
        assert!(check(72, &dirs).is_err());
        for (path, attr) in dirs.clone() {
            for wrong in [
                (if attr.0 == 0 { 71 } else { 0 }, attr.1),
                (attr.0, attr.1 | 0o020),
            ] {
                dirs.insert(path.clone(), wrong);
                assert!(check(71, &dirs).is_err());
            }
            dirs.insert(path, attr);
        }
        dirs.insert(base.join("run/probes"), (71, 0o750));
        assert!(check(71, &dirs).is_err());
    }

    #[tokio::test]
    async fn unix_path_is_optional_until_start_then_pinned_on_every_request() {
        let root = crate::switch::files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let base = root.path().canonicalize().unwrap();
        let dir = base.join("probes");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let uid = dir.metadata().unwrap().uid();
        let path = dir.join("probes.sock");
        assert!(optional_socket(&path, uid).is_ok());
        assert!(Endpoint::pin(path.clone(), uid).is_err());
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let pinned = Endpoint::pin(path.clone(), uid).unwrap();
        symlink(&dir, base.join("redirect")).unwrap();
        assert!(Endpoint::pin(base.join("redirect/probes.sock"), uid).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o660)).unwrap();
        assert!(pinned.stream().await.is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::rename(&path, dir.join("old")).unwrap();
        let _other = tokio::net::UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(pinned.stream().await.is_err());
        drop(listener);
    }

    #[tokio::test]
    async fn health_socket_sends_only_the_fixed_read_only_request() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let tmp = crate::switch::files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let path = dir.join("health.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let peer = Endpoint::pin(path, dir.metadata().unwrap().uid()).unwrap();
        let sample: Value =
            serde_json::from_str(include_str!("../../../../fixtures/switch/health-v1.json"))
                .unwrap();
        assert!(peer.post::<Value>("open", json!({})).await.is_err());
        let request = serde_json::to_vec(&sample["request"]).unwrap();
        let response = sample["response"].to_string();
        let expected = request.clone();
        let serve = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            while !bytes.ends_with(b"\r\n\r\n") && bytes.len() < 4096 {
                bytes.push(socket.read_u8().await.unwrap());
            }
            assert!(bytes.starts_with(b"POST /v1/health/inspect HTTP/1.1\r\n"));
            let mut body = vec![0; expected.len()];
            socket.read_exact(&mut body).await.unwrap();
            assert_eq!(body, expected);
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).as_bytes()).await.unwrap();
        };
        let exchange = async { tokio::join!(serve, peer.health(request)) };
        let (_, reply) = timeout(Duration::from_secs(2), exchange).await.unwrap();
        assert_eq!(&reply.unwrap()[..], response.as_bytes());
    }

    #[tokio::test]
    async fn shutdown_requires_one_json_content_type_on_the_pinned_connection() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let tmp = crate::switch::files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let path = dir.join("probes.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut endpoint = Endpoint::pin(path, dir.metadata().unwrap().uid()).unwrap();
        endpoint.pid = Some(std::process::id());
        for (header, ok) in [
            ("Content-Type: application/json; charset=utf-8\r\n", true),
            ("", false),
            ("Content-Type: text/plain\r\n", false),
            (
                "Content-Type: application/json\r\nContent-Type: text/plain\r\n",
                false,
            ),
        ] {
            let serve = async {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = vec![];
                while !buf.ends_with(b"\r\n\r\n{}") && buf.len() < 4096 {
                    buf.push(stream.read_u8().await.unwrap());
                }
                assert!(buf.starts_with(b"POST /v1/probes/shutdown HTTP/1.1\r\n"));
                stream.write_all(format!("HTTP/1.1 200 OK\r\n{header}Content-Length: 2\r\nConnection: close\r\n\r\n{{}}").as_bytes()).await.unwrap();
            };
            let (_, result) = timeout(Duration::from_secs(2), async {
                tokio::join!(serve, endpoint.post::<Value>("shutdown", json!({})))
            })
            .await
            .unwrap();
            assert_eq!(result.is_ok(), ok);
        }
    }

    #[tokio::test]
    async fn shutdown_rejects_listener_replacement_during_a_response() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let tmp = crate::switch::files::Temporary::dir(&std::env::temp_dir()).unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let path = dir.join("probes.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut endpoint = Endpoint::pin(path.clone(), dir.metadata().unwrap().uid()).unwrap();
        endpoint.pid = Some(std::process::id());
        let serve = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut headers = Vec::new();
            while !headers.ends_with(b"\r\n\r\n") && headers.len() < 4096 {
                headers.push(stream.read_u8().await.unwrap());
            }
            assert!(headers.starts_with(b"POST /v1/probes/shutdown HTTP/1.1\r\n"));
            let mut body = [0u8; 2];
            stream.read_exact(&mut body).await.unwrap();
            fs::rename(&path, dir.join("old.sock")).unwrap();
            let _new = tokio::net::UnixListener::bind(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await.unwrap();
        };
        let (_, reply) = timeout(Duration::from_secs(2), async {
            tokio::join!(serve, endpoint.post::<Value>("shutdown", json!({})))
        })
        .await
        .unwrap();
        assert!(reply.is_err());
        endpoint = Endpoint::pin(dir.join("old.sock"), dir.metadata().unwrap().uid()).unwrap();
        endpoint.pid = Some(std::process::id() + 1);
        assert!(endpoint.stream().await.is_err());
    }
}
