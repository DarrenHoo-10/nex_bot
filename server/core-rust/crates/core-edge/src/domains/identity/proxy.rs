use super::*;
use axum::body::Bytes;
use axum::{
    body::{Body, to_bytes},
    extract::Request,
    http::{HeaderMap, HeaderValue, Uri, header},
};
use core_wire::{
    domains::identity::{ENVELOPE, Login, SIGNATURE},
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

pub enum Endpoint {
    #[cfg(unix)]
    Unix(std::path::PathBuf),
    Loopback(std::net::SocketAddr),
}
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
    async fn send(&self, req: Request) -> Result<Response> {
        let permit = self
            .limit
            .clone()
            .try_acquire_owned()
            .map_err(|_| CoreError::Busy)?;
        match &self.endpoint {
            #[cfg(unix)]
            Endpoint::Unix(p) => {
                send(
                    tokio::net::UnixStream::connect(p)
                        .await
                        .map_err(|_| CoreError::Busy)?,
                    req,
                    permit,
                )
                .await
            }
            Endpoint::Loopback(a) => {
                send(
                    tokio::net::TcpStream::connect(a)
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
async fn send<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static>(
    stream: S,
    req: Request,
    permit: OwnedSemaphorePermit,
) -> Result<Response> {
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|_| CoreError::Busy)?;
    let driver = Driver {
        task: tokio::spawn(async move {
            let _ = connection.await;
        }),
        _permit: permit,
    };
    let response = sender
        .send_request(req)
        .await
        .map_err(|_| CoreError::Busy)?;
    let (mut parts, body) = response.into_parts();
    strip(&mut parts.headers);
    Ok(Response::from_parts(
        parts,
        Body::new(Forward {
            body,
            _driver: driver,
        }),
    ))
}
fn strip(h: &mut HeaderMap) {
    let hop = h
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|s| s.to_str().ok())
        .flat_map(|s| s.split(','))
        .map(|s| s.trim().to_string())
        .collect::<Vec<_>>();
    for n in hop {
        h.remove(n);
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
        "x-request-id",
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
pub struct Network {
    pub primary: Uuid,
    pub epoch: u64,
    pub legacy: HashSet<Uuid>,
    pub workspace: Backend,
    pub node: Backend,
    pub return_key: Key,
    templates: matchit::Router<&'static str>,
}
impl Network {
    /// Static API paths need no catalogue. Parameterized paths must use W's
    /// registered templates, never a template supplied in a client header.
    pub fn new(
        primary: Uuid,
        epoch: u64,
        legacy: HashSet<Uuid>,
        workspace: Backend,
        node: Backend,
        return_key: Key,
        paths: &[&'static str],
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
        let mut templates = matchit::Router::new();
        for &path in paths {
            templates
                .insert(path, path)
                .map_err(|_| CoreError::Invalid)?;
        }
        Ok(Self {
            primary,
            epoch,
            legacy,
            workspace,
            node,
            return_key,
            templates,
        })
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
        let (parts, body) = req.into_parts();
        let uri = parts.uri.path_and_query().ok_or(CoreError::Invalid)?;
        let path = uri.path();
        if !path.starts_with("/api/")
            || path.contains("//")
            || path.contains('\\')
            || path.split('/').any(|s| matches!(s, "." | ".."))
            || path.to_ascii_lowercase().contains("%2e")
        {
            return Err(CoreError::Invalid);
        }
        let template = self.templates.at(path).map(|m| *m.value).unwrap_or(path);
        let target = identity.target(self.primary);
        let backend = match target.target {
            Target::Workspace => &self.workspace,
            Target::Legacy if self.legacy.contains(&target.wid) => &self.node,
            _ => return Err(CoreError::Forbidden),
        };
        let env = envelope(
            target,
            self.epoch,
            id,
            Some(identity.session()),
            format!("{} {template}", parts.method),
            uri.as_str(),
        )?;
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
        let h = out.headers_mut();
        *h = parts.headers;
        strip(h);
        if target.target == Target::Workspace {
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
                    HeaderValue::from_str(&s).map_err(|_| CoreError::Unauthorized)?,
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
        backend.send(out).await
    }
}
impl Gateway {
    pub(super) async fn legacy_forward(
        &self,
        l: Locator,
        req: Request,
        id: Uuid,
        call: &Call,
    ) -> Result<Response> {
        let path = req.uri().path().to_string();
        let refresh = path == "/api/auth/refresh";
        let logout = matches!(path.as_str(), "/api/auth/logout" | "/api/client/logout");
        let digest = if refresh || logout {
            hash(auth::credential(req.headers())?)
        } else {
            String::new()
        };
        if logout {
            let mut tx = self.write(call).await?;
            tx.block_credential(&digest, l.session.version).await?;
            self.protected_commit(tx).await?;
        }
        let target = Resolved::Old(l);
        let response = self.network.forward(&target, req, id).await?;
        if !refresh || !response.status().is_success() {
            return Ok(response);
        }
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 64000).await.map_err(|_| CoreError::Busy)?;
        let login: Login = serde_json::from_slice(&bytes).map_err(|_| CoreError::Busy)?;
        let Resolved::Old(mut l) = target else {
            return Err(CoreError::Internal);
        };
        if login.session_id != l.session.id || login.core_id != self.core_id {
            return Err(CoreError::Forbidden);
        }
        if hash(&login.token) != digest {
            let mut tx = self.write(call).await?;
            tx.block_credential(&digest, l.session.version).await?;
            l.session.version += 1;
            tx.record_legacy(&l, &sha(login.token.as_bytes()), login.expires_at)
                .await?;
            self.protected_commit(tx).await?;
        }
        Ok(Response::from_parts(parts, Body::from(bytes)))
    }
}

#[cfg(test)]
impl Backend {
    pub(super) async fn limit_for_test(&self) -> OwnedSemaphorePermit {
        self.limit.clone().acquire_many_owned(10).await.unwrap()
    }
}
