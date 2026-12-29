//! One validated DNS result set per hop. D22 owns redirects, retries and
//! cancellation. A TLS handshake must never count as sending a request.
use super::*;
use axum::http::{Request, header};
use core_domain::domains::{
    external_bots::{
        HEADER,
        net::{self, Fetch, Post, Received, Transmission, Transport},
    },
    todos::Pending,
};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use reqwest::Url;
use std::{
    net::IpAddr,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore, pki_types::ServerName},
};

pub(super) struct Network(TlsConnector);

struct Writer<'a, T>(T, &'a Transmission);
impl<T: AsyncRead + Unpin> AsyncRead for Writer<'_, T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        b: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, b)
    }
}
impl<T: AsyncWrite + Unpin> AsyncWrite for Writer<'_, T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        b: &[u8],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.0).poll_write(cx, b);
        if matches!(written,Poll::Ready(Ok(n)) if n>0) {
            self.1.mark_sent()
        }
        written
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

async fn exchange<T: AsyncRead + AsyncWrite + Unpin>(
    stream: T,
    sent: &Transmission,
    request: Request<Full<Bytes>>,
) -> Result<Received> {
    let (mut sender, conn) =
        hyper::client::conn::http1::handshake(TokioIo::new(Writer(stream, sent)))
            .await
            .map_err(|_| CoreError::Busy)?;
    let receive = async move {
        let mut response = sender
            .send_request(request)
            .await
            .map_err(|_| CoreError::UnknownEffect)?;
        let value = |key| {
            response
                .headers()
                .get(key)
                .and_then(|x| x.to_str().ok())
                .map(str::to_owned)
        };
        let status = response.status().as_u16();
        let location = value(header::LOCATION);
        let content_type = value(header::CONTENT_TYPE).unwrap_or_default();
        let mut bytes = Vec::new();
        const LIMIT: usize = 2 * 1024 * 1024;
        while let Some(frame) = response.body_mut().frame().await {
            if let Ok(chunk) = frame.map_err(|_| CoreError::UnknownEffect)?.into_data() {
                let n = (LIMIT + 1 - bytes.len()).min(chunk.len());
                bytes.extend_from_slice(&chunk[..n]);
                if bytes.len() > LIMIT {
                    break;
                }
            }
        }
        let truncated = bytes.len() > LIMIT;
        bytes.truncate(LIMIT);
        Ok(Received {
            status,
            location,
            content_type,
            text: String::from_utf8_lossy(&bytes).into_owned(),
            truncated,
        })
    };
    tokio::pin!(receive);
    tokio::select! {biased;
        result=&mut receive=>result,
        _=conn=>receive.await,
    }
}

impl Network {
    pub(super) fn new() -> Result<Self> {
        let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        // Use the same provider enabled in the pinned D17/D19 TLS stack.
        #[allow(deprecated)]
        let provider = tokio_rustls::rustls::crypto::ring::default_provider();
        let config = ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .map_err(|_| CoreError::Invalid)?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self(TlsConnector::from(Arc::new(config))))
    }
    async fn send(
        &self,
        url: &Url,
        addresses: Vec<IpAddr>,
        sent: &Transmission,
        req: axum::http::request::Builder,
        body: &[u8],
    ) -> Result<Received> {
        let port = url.port_or_known_default().ok_or(CoreError::Invalid)?;
        let endpoints = net::checked_dns(addresses)?
            .into_iter()
            .map(|ip| SocketAddr::new(ip, port))
            .collect::<Vec<_>>();
        let request = req
            .uri(&url[url::Position::BeforePath..url::Position::AfterQuery])
            .header(
                header::HOST,
                &url[url::Position::BeforeHost..url::Position::AfterPort],
            )
            .header(header::CONNECTION, "close")
            .header(header::ACCEPT_ENCODING, "identity")
            .body(Full::new(Bytes::copy_from_slice(body)))
            .map_err(|_| CoreError::Invalid)?;
        let stream = TcpStream::connect(&endpoints[..])
            .await
            .map_err(|_| CoreError::Busy)?;
        if url.scheme() == "https" {
            let host = url
                .host_str()
                .ok_or(CoreError::Invalid)?
                .trim_matches(['[', ']']);
            let name = ServerName::try_from(host.to_string()).map_err(|_| CoreError::Invalid)?;
            let tls = self
                .0
                .connect(name, stream)
                .await
                .map_err(|_| CoreError::Busy)?;
            exchange(tls, sent, request).await
        } else {
            exchange(stream, sent, request).await
        }
    }
}
impl Transport for Network {
    fn resolve<'a>(&'a self, host: &'a str) -> Pending<'a, Vec<IpAddr>> {
        Box::pin(async move {
            let ips = tokio::net::lookup_host((host, 443))
                .await
                .map_err(|_| CoreError::Busy)?
                .map(|s| s.ip())
                .collect();
            net::checked_dns(ips)
        })
    }
    fn post<'a>(&'a self, r: Post<'a>) -> Pending<'a, u16> {
        Box::pin(async move {
            let url = net::address(r.url.as_str(), true)?;
            let req = Request::builder()
                .method("POST")
                .header(header::CONTENT_TYPE, "application/json")
                .header(HEADER, r.signature);
            Ok(self
                .send(&url, r.addresses, r.transmission, req, r.raw)
                .await?
                .status)
        })
    }
    fn fetch<'a>(&'a self, r: Fetch<'a>) -> Pending<'a, Received> {
        Box::pin(async move {
            let url = net::address(r.url.as_str(), false)?;
            let mut req = Request::builder().method(r.method);
            for (key, val) in r.headers.as_object().ok_or(CoreError::Invalid)? {
                if matches!(
                    key.to_ascii_lowercase().as_str(),
                    "host"
                        | "connection"
                        | "content-length"
                        | "transfer-encoding"
                        | "upgrade"
                        | "proxy-authorization"
                        | "accept-encoding"
                ) {
                    return Err(CoreError::Forbidden);
                }
                req = req.header(key, val.as_str().ok_or(CoreError::Invalid)?);
            }
            self.send(
                &url,
                r.addresses,
                r.transmission,
                req,
                r.body.unwrap_or_default().as_bytes(),
            )
            .await
        })
    }
}
pub(super) fn install(
    state: http::AppState,
    origin: String,
    organizers: Arc<core_store::domains::runtime::bridge::Organizers>,
) -> Result<http::AppState> {
    let ports = state.service::<Arc<core_store::domains::runtime::bridge::Workspace>>()?;
    ports
        .devices
        .set(Arc::new(Live {
            gateway: Arc::downgrade(&state.service()?),
            protection: state.service()?,
            files: Arc::downgrade(&state.service()?),
        }))
        .map_err(|_| CoreError::Conflict)?;
    let groups = state.service::<domains::groups::Groups>()?;
    let mut bound = ports.bridge();
    bound.organizers = Some(organizers);
    Ok(state.with_service(domains::external_bots::External {
        port: Box::new(bound),
        reader: Box::new(ports.bridge()),
        origin,
        transport: Box::new(Network::new()?),
        groups: Some(groups),
        signals: Default::default(),
    }))
}

struct Live {
    gateway: std::sync::Weak<domains::devices::Gateway>,
    protection: Arc<core_store::domains::identity::protection::ProtectionLog>,
    files: std::sync::Weak<domains::attachments::Files>,
}
impl core_store::domains::runtime::bridge::LiveDevices for Live {
    fn protection(&self) -> &core_store::domains::identity::protection::ProtectionLog {
        &self.protection
    }
    fn object_key(&self, id: &str) -> Result<Option<String>> {
        self.files
            .upgrade()
            .ok_or(CoreError::MissingService)?
            .objects
            .as_ref()
            .map(|o| o.key(id))
            .transpose()
    }
    fn status(&self, id: &str, socket: Uuid) -> Result<(bool, serde_json::Value)> {
        self.gateway
            .upgrade()
            .ok_or(CoreError::Busy)?
            .external_status(id, socket)
    }
}
