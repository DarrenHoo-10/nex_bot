use super::routing::{Check, Lifetime};
use super::*;
use axum::body::Bytes;
use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, HeaderValue, Method, Uri, header},
};
use core_wire::{
    domains::identity::{ENVELOPE, SIGNATURE},
    internal::{RouteTarget, Target},
};
use http_body::{Body as HttpBody, Frame, SizeHint};
use hyper_util::rt::TokioIo;
use std::{
    collections::HashSet,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[derive(Clone)]
pub enum Endpoint {
    #[cfg(unix)]
    Unix(std::path::PathBuf),
    Loopback(std::net::SocketAddr),
}
#[derive(Clone)]
pub struct Backend {
    pub endpoint: Endpoint,
    pub key: Key,
    limit: Arc<Semaphore>,
}
impl Backend {
    pub fn new(endpoint: Endpoint, key: Key, limit: usize) -> Result<Self> {
        match &endpoint {
            #[cfg(unix)]
            Endpoint::Unix(p) if !p.is_absolute() => return Err(CoreError::Invalid),
            Endpoint::Loopback(a) if !a.ip().is_loopback() => return Err(CoreError::Invalid),
            _ => {}
        }
        if !(1..=65536).contains(&limit) {
            return Err(CoreError::Invalid);
        }
        Ok(Self {
            endpoint,
            key,
            limit: Arc::new(Semaphore::new(limit)),
        })
    }
    pub(super) fn reserve(&self) -> Result<OwnedSemaphorePermit> {
        self.limit
            .clone()
            .try_acquire_owned()
            .map_err(|_| CoreError::Busy)
    }
    pub(crate) async fn send(&self, req: Request) -> Result<Response> {
        let permit = self.reserve()?;
        match &self.endpoint {
            #[cfg(unix)]
            Endpoint::Unix(p) => {
                send(
                    bounded_connect(tokio::net::UnixStream::connect(p))
                        .await
                        .map_err(|_| CoreError::Busy)?,
                    req,
                    permit,
                )
                .await
            }
            Endpoint::Loopback(a) => {
                send(
                    bounded_connect(tokio::net::TcpStream::connect(a))
                        .await
                        .map_err(|_| CoreError::Busy)?,
                    req,
                    permit,
                )
                .await
            }
        }
    }
}
pub(super) async fn bounded_connect<T>(
    work: impl Future<Output = std::io::Result<T>>,
) -> std::io::Result<T> {
    tokio::time::timeout(std::time::Duration::from_secs(3), work)
        .await
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))?
}
struct Driver {
    task: tokio::task::JoinHandle<()>,
    _permit: OwnedSemaphorePermit,
}
impl Drop for Driver {
    fn drop(&mut self) {
        self.task.abort();
    }
}
struct Forward {
    body: hyper::body::Incoming,
    _driver: Driver,
}
impl HttpBody for Forward {
    type Data = Bytes;
    type Error = hyper::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Bytes>, Self::Error>>> {
        Pin::new(&mut self.body).poll_frame(cx)
    }
    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}
pub(super) async fn send<
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
>(
    stream: S,
    mut req: Request,
    permit: OwnedSemaphorePermit,
) -> Result<Response> {
    let (mut sender, connection) = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        hyper::client::conn::http1::handshake(TokioIo::new(stream)),
    )
    .await
    .map_err(|_| CoreError::Busy)?
    .map_err(|_| CoreError::Busy)?;
    let lifetime = req.extensions_mut().remove::<Lifetime>();
    let down = req.extensions_mut().remove::<hyper::upgrade::OnUpgrade>();
    let passthrough = req.extensions_mut().remove::<passthrough::Relay>();
    let idle = lifetime.clone();
    let driver = Driver {
        task: tokio::spawn(async move {
            let run = connection.with_upgrades();
            if let Some(watch) = idle {
                tokio::select! {_=watch.expired()=>{},_=run=>{}}
            } else {
                let _ = run.await;
            }
        }),
        _permit: permit,
    };
    let mut response = sender
        .send_request(req)
        .await
        .map_err(|_| CoreError::Busy)?;
    if response.status() == 101 {
        let downstream = down.ok_or(CoreError::Forbidden)?;
        if lifetime.is_none() && passthrough.is_none() {
            return Err(CoreError::Forbidden);
        }
        if !is_ws(response.headers()) {
            return Err(CoreError::Forbidden);
        }
        // Do not send the public 101 until the private upgrade succeeded.
        let upstream = hyper::upgrade::on(&mut response)
            .await
            .map_err(|_| CoreError::Busy)?;
        let (mut parts, _) = response.into_parts();
        if passthrough.is_some() {
            strip_hop(&mut parts.headers);
        } else {
            strip(&mut parts.headers);
        }
        ws_headers(&mut parts.headers);
        tokio::spawn(async move {
            let _hold = driver;
            let relay = async {
                let Ok(client) = downstream.await else { return };
                let (mut client_in, mut client_out) = tokio::io::split(TokioIo::new(client));
                let (mut backend_in, mut backend_out) = tokio::io::split(TokioIo::new(upstream));
                // A TCP half-close is terminal for a WebSocket. Dropping
                // both halves promptly also releases a blocked opposite write.
                tokio::select! {
                    _=tokio::io::copy(&mut client_in,&mut backend_out)=>{},
                    _=tokio::io::copy(&mut backend_in,&mut client_out)=>{},
                }
            };
            if let Some(watch) = lifetime {
                tokio::select! {_=watch.expired()=>{},_=relay=>{}}
            } else if let Some(watch) = passthrough {
                tokio::select! {_=watch.cancelled()=>{},_=relay=>{}}
            }
        });
        return Ok(Response::from_parts(parts, Body::empty()));
    }
    let (mut parts, body) = response.into_parts();
    if passthrough.is_some() {
        strip_hop(&mut parts.headers);
    } else {
        strip(&mut parts.headers);
    }
    if parts
        .headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.starts_with("text/event-stream"))
    {
        parts
            .headers
            .insert("x-accel-buffering", HeaderValue::from_static("no"));
    }
    Ok(Response::from_parts(
        parts,
        Body::new(Forward {
            body,
            _driver: driver,
        }),
    ))
}
pub(super) fn is_ws(h: &HeaderMap) -> bool {
    h.get(header::UPGRADE)
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"websocket"))
        && h.get_all(header::CONNECTION)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .any(|v| v.trim().eq_ignore_ascii_case("upgrade"))
}
pub(super) fn ws_headers(h: &mut HeaderMap) {
    h.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    h.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
}
pub(super) fn strip_hop(h: &mut HeaderMap) {
    let hop = h
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|s| s.to_str().ok())
        .flat_map(|s| s.split(','))
        .map(|s| s.trim().to_string())
        .collect::<Vec<_>>();
    for n in hop {
        if !matches!(
            n.to_ascii_lowercase().as_str(),
            "host"
                | "authorization"
                | "cookie"
                | "content-length"
                | "content-security-policy"
                | "referrer-policy"
                | "content-type"
                | "x-content-type-options"
        ) {
            h.remove(n);
        }
    }
    for n in [
        "connection",
        "proxy-connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        h.remove(n);
    }
}
fn strip(h: &mut HeaderMap) {
    strip_hop(h);
    for n in [
        "x-request-id",
        "native-bearer",
        "x-native-bearer",
        "x-nexbot-native-bearer",
    ] {
        h.remove(n);
    }
    let private = h
        .keys()
        .filter(|n| {
            n.as_str().starts_with("x-nex-") || n.as_str().starts_with("x-nexbot-internal-")
        })
        .cloned()
        .collect::<Vec<_>>();
    for n in private {
        h.remove(n);
    }
}
#[derive(Default)]
struct Templates(HashMap<Method, matchit::Router<&'static str>>);
#[test]
fn proxy_template_methods_must_be_uppercase() {
    for method in ["get", "Get", "pATCH", ""] {
        assert!(matches!(
            Templates::new(&[(method, "/api/items/{id}")]),
            Err(CoreError::Invalid)
        ));
    }
}
#[test]
fn static_siblings_only_win_for_their_registered_methods() {
    let routes = Templates::new(&[
        ("POST", "/api/ext/v1/cli/sessions/start"),
        ("GET", "/api/ext/v1/cli/sessions/{id}"),
        ("GET", "/api/ext/v1/memory/recall"),
        ("GET", "/api/ext/v1/memory/{id}"),
        ("PATCH", "/api/ext/v1/memory/{id}"),
        ("POST", "/api/ext/v1/secrets/request"),
        ("PATCH", "/api/ext/v1/secrets/{id}"),
        ("DELETE", "/api/ext/v1/secrets/{id}"),
        ("POST", "/api/attachments/archive"),
        ("GET", "/api/attachments/{id}"),
    ])
    .unwrap();
    for (method, path, template, other) in [
        (
            Method::GET,
            "/api/ext/v1/cli/sessions/start",
            "/api/ext/v1/cli/sessions/{id}",
            Method::POST,
        ),
        (
            Method::PATCH,
            "/api/ext/v1/memory/recall",
            "/api/ext/v1/memory/{id}",
            Method::GET,
        ),
        (
            Method::PATCH,
            "/api/ext/v1/secrets/request",
            "/api/ext/v1/secrets/{id}",
            Method::POST,
        ),
        (
            Method::DELETE,
            "/api/ext/v1/secrets/request",
            "/api/ext/v1/secrets/{id}",
            Method::POST,
        ),
        (
            Method::GET,
            "/api/attachments/archive",
            "/api/attachments/{id}",
            Method::POST,
        ),
    ] {
        assert_eq!(routes.resolve(&method, path), template);
        assert_eq!(routes.resolve(&other, path), path);
        assert_eq!(routes.resolve(&Method::PUT, path), path);
    }
    assert_eq!(
        routes.resolve(&Method::HEAD, "/api/attachments/archive"),
        "/api/attachments/{id}"
    );
}
impl Templates {
    fn new(routes: &[(&'static str, &'static str)]) -> Result<Self> {
        let mut templates = Self::default();
        for &(method, path) in routes {
            // "get" would be accepted as an unknown method and never match.
            if !method.bytes().all(|b| b.is_ascii_uppercase()) {
                return Err(CoreError::Invalid);
            }
            let method = Method::from_bytes(method.as_bytes()).map_err(|_| CoreError::Invalid)?;
            templates
                .0
                .entry(method)
                .or_default()
                .insert(path, path)
                .map_err(|_| CoreError::Invalid)?;
        }
        Ok(templates)
    }
    fn resolve<'a>(&self, method: &Method, path: &'a str) -> &'a str {
        let lookup = |m: &Method| self.0.get(m)?.at(path).ok().map(|matched| *matched.value);
        lookup(method)
            .or_else(|| {
                if method == Method::HEAD {
                    lookup(&Method::GET)
                } else {
                    None
                }
            })
            .unwrap_or(path)
    }
}
pub struct Network {
    pub primary: Uuid,
    pub epoch: u64,
    pub legacy: HashSet<Uuid>,
    pub(super) enrolled: Arc<std::sync::RwLock<HashSet<Uuid>>>,
    pub workspace: Backend,
    pub node: Backend,
    pub return_key: Key,
    templates: Templates,
    pub(super) unified: bool,
    primary_mode: Option<Box<dyn Fn() -> Result<core_domain::site::Mode> + Send + Sync>>,
}
impl Network {
    #[cfg(test)]
    pub(super) fn probe_template(&self, method: &Method, path: &'static str) -> &'static str {
        self.templates.resolve(method, path)
    }
    /// Register W's (method, template) pairs, including static siblings.
    /// Resolve the method before path specificity when signing the route.
    pub fn new(
        primary: Uuid,
        epoch: u64,
        legacy: HashSet<Uuid>,
        workspace: Backend,
        node: Backend,
        return_key: Key,
        routes: &[(&'static str, &'static str)],
    ) -> Result<Self> {
        if workspace.key.same_as(&node.key)
            || workspace.key.same_as(&return_key)
            || node.key.same_as(&return_key)
            || primary.is_nil()
            || legacy.contains(&primary)
            || legacy.contains(&Uuid::nil())
        {
            return Err(CoreError::Invalid);
        }
        let templates = Templates::new(routes)?;
        Ok(Self {
            primary,
            epoch,
            legacy,
            enrolled: Default::default(),
            workspace,
            node,
            return_key,
            templates,
            unified: false,
            primary_mode: None,
        })
    }
    pub(super) fn is_legacy(&self, wid: Uuid) -> bool {
        self.legacy.contains(&wid) || self.enrolled.read().is_ok_and(|set| set.contains(&wid))
    }
    pub fn with_primary_mode(
        mut self,
        check: impl Fn() -> Result<core_domain::site::Mode> + Send + Sync + 'static,
    ) -> Self {
        self.primary_mode = Some(Box::new(check));
        self
    }
    pub(super) fn primary_service(&self) -> Result<&Backend> {
        if let Some(mode) = &self.primary_mode
            && mode()? == core_domain::site::Mode::Gateway
        {
            return Err(CoreError::MissingService);
        }
        Ok(&self.workspace)
    }
    pub(crate) fn wecom_bridge_backends(&self) -> Result<(Backend, Backend, u64)> {
        Ok((
            Backend::new(self.node.endpoint.clone(), self.node.key.clone(), 1)?,
            Backend::new(self.node.endpoint.clone(), self.node.key.clone(), 4)?,
            self.epoch,
        ))
    }
    pub fn main(&self) -> RouteTarget {
        RouteTarget {
            wid: self.primary,
            target: Target::Workspace,
        }
    }
    pub(super) async fn forward(
        &self,
        identity: &Resolved,
        req: Request,
        id: Uuid,
    ) -> Result<Response> {
        let check = Check::Session {
            session: identity.session().clone(),
            digest: String::new(),
        };
        self.route(identity.target(self.primary), &check, req, id)
            .await
    }
    pub(super) async fn route(
        &self,
        target: RouteTarget,
        check: &Check,
        req: Request,
        id: Uuid,
    ) -> Result<Response> {
        let (mut parts, body) = req.into_parts();
        let uri = parts.uri.path_and_query().ok_or(CoreError::Invalid)?;
        let path = uri.path();
        if !(path.starts_with("/api/")
            || path.starts_with("/feishu/s/")
            || path.starts_with("/hooks/github/")
            || path == "/dcp/v1/connect")
            || path.contains("//")
            || path.contains('\\')
            || path.split('/').any(|s| matches!(s, "." | ".."))
            || path.to_ascii_lowercase().contains("%2e")
        {
            return Err(CoreError::Invalid);
        }
        let template = self.templates.resolve(&parts.method, path);

        let backend = match target.target {
            Target::Workspace if self.unified || target.wid == self.primary => {
                self.primary_service()?
            }
            Target::Legacy if !self.unified && self.is_legacy(target.wid) => &self.node,
            _ => return Err(CoreError::Forbidden),
        };
        let session = match check {
            Check::Session { session, .. } => Some(session),
            _ => None,
        };
        let mut env = envelope(
            target,
            self.epoch,
            id,
            session,
            format!("{} {template}", parts.method),
            uri.as_str(),
        )?;
        if let Check::Resource {
            kind,
            digest,
            version,
        } = check
        {
            let (salt, uri) = env.nonce.split_once('.').ok_or(CoreError::Internal)?;
            env.nonce = format!("{salt}~{kind}~{digest}~{version}.{uri}");
        }
        if target.target == Target::Workspace
            && let Check::Session { digest, .. } = check
            && parts.headers.get_all(header::AUTHORIZATION).iter().count() == 1
            && parts
                .headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.strip_prefix("Bearer "))
                .is_some_and(|token| hash(token) == *digest)
        {
            let (salt, uri) = env.nonce.split_once('.').ok_or(CoreError::Internal)?;
            env.nonce = format!("{salt}~native.{uri}");
        } else if target.target == Target::Workspace
            && parts.method == "POST"
            && matches!(
                path,
                "/api/client/push/register" | "/api/client/push/unregister"
            )
        {
            // Even a disabled delivery service requires a native login.
            // Reject browser sessions before the W availability check.
            return Err(CoreError::Legacy {
                status: 403,
                message: "仅限本人登录的客户端".into(),
                code: None,
            });
        }
        let (raw, sig) = backend.key.sign(&env)?.encode();
        let mut out = Request::builder()
            .method(parts.method)
            .uri(
                Uri::builder()
                    .path_and_query(uri.clone())
                    .build()
                    .map_err(|_| CoreError::Invalid)?,
            )
            .body(body)
            .map_err(|_| CoreError::Invalid)?;
        let upgrade = is_ws(&parts.headers);
        if let Some(watch) = parts.extensions.remove::<Lifetime>() {
            out.extensions_mut().insert(watch);
        }
        if upgrade {
            if !matches!(
                path,
                "/api/computer/stream"
                    | "/api/cli-agents/stream"
                    | "/api/dictation/stream"
                    | "/dcp/v1/connect"
            ) || out.method() != "GET"
            {
                return Err(CoreError::Forbidden);
            }
            let transport = parts
                .extensions
                .remove::<hyper::upgrade::OnUpgrade>()
                .ok_or(CoreError::Invalid)?;
            out.extensions_mut().insert(transport);
        }
        let h = out.headers_mut();
        *h = parts.headers;
        strip(h);
        for k in [
            "x-real-ip",
            "cf-connecting-ip",
            "x-forwarded-for",
            "forwarded",
        ] {
            h.remove(k);
        }
        if let Some(ip) = parts.extensions.get::<Peer>().and_then(|peer| peer.ip) {
            h.insert(
                "x-nex-client-ip",
                HeaderValue::from_str(&ip.to_string()).map_err(|_| CoreError::Invalid)?,
            );
        }
        if upgrade {
            ws_headers(h)
        }
        if let Check::Resource { kind, .. } = check {
            h.remove(header::COOKIE);
            if !matches!(kind.as_str(), "device" | "ext") {
                h.remove(header::AUTHORIZATION);
            }
            if kind != "signal" {
                h.remove("x-nexbot-signal-key");
            }
        } else if target.target == Target::Workspace {
            h.remove(header::COOKIE);
            h.remove(header::AUTHORIZATION);
        } else {
            // Forward only the authenticated cookie. Never send a bootstrap cookie.
            let cookie = if !h.contains_key(header::AUTHORIZATION) {
                auth::credential(h).ok().map(|v| format!("nex={v}"))
            } else {
                None
            };
            h.remove(header::COOKIE);
            if let Some(s) = cookie {
                h.insert(
                    header::COOKIE,
                    HeaderValue::from_str(&s).map_err(|_| CoreError::Busy)?,
                );
            }
        }
        h.insert(
            ENVELOPE,
            HeaderValue::from_str(&raw).map_err(|_| CoreError::Internal)?,
        );
        h.insert(
            SIGNATURE,
            HeaderValue::from_str(&sig).map_err(|_| CoreError::Internal)?,
        );
        uploads::Upload::for_path(path).forward(backend, out).await
    }
}
impl Gateway {}

#[cfg(test)]
impl Backend {
    pub(super) async fn limit_for_test(&self) -> OwnedSemaphorePermit {
        self.limit.clone().acquire_many_owned(10).await.unwrap()
    }
}
