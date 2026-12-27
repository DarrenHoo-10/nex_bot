//! D05 forwards only bounded speech frames. A successful W upgrade must
//! precede G's public upgrade. Never pass browser credentials to W.
use super::*;
use crate::domains::dictation::{Gate, Proxy, Relay};
use axum::{
    extract::ws::{Message as Public, WebSocket},
    http::HeaderMap,
};
use core_domain::{
    access::WorkspaceContext,
    domains::{identity::envelope, sync_push::Pending},
};
use core_wire::{
    domains::{
        dictation::{FRAME_LIMIT, PATH},
        identity::{ENVELOPE, SIGNATURE},
    },
    internal::{RouteTarget, Target},
};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Message, client::IntoClientRequest, protocol::WebSocketConfig},
};

/// D02 owns the W/N decision in the composed gateway. Keep all other
/// public registrations and the normal security layer intact.
pub(super) fn router(state: &http::AppState) -> axum::Router {
    let local: Vec<_> = crate::domains::REGISTRY
        .iter()
        .flat_map(|routes| routes.iter().copied())
        .map(|route| {
            if route.path() == PATH {
                http::Route::new(PATH, http::Timeout::Stream, || {
                    axum::routing::get(identity::speech)
                })
                .public()
            } else {
                route
            }
        })
        .collect();
    crate::public_routes(
        state,
        &[&local],
        identity::PROXY_ROUTES,
        crate::domains::public_assets::STATIC_ROUTES,
        identity::PUBLIC_SECURITY,
    )
}

struct BackendSpeech {
    host: String,
    origin: String,
    endpoint: Endpoint,
    key: Key,
    target: RouteTarget,
    epoch: u64,
}
pub(super) fn gate(
    origin: &str,
    endpoint: Endpoint,
    key: Key,
    wid: Uuid,
    epoch: u64,
) -> Result<Gate> {
    let (_, host) = origin.split_once("://").ok_or(CoreError::Invalid)?;
    Ok(Gate {
        permits: Default::default(),
        account_workspaces: true,
        proxy: Arc::new(BackendSpeech {
            host: host.to_owned(),
            origin: origin.into(),
            endpoint,
            key,
            target: RouteTarget {
                wid,
                target: Target::Workspace,
            },
            epoch,
        }),
    })
}
impl Proxy for BackendSpeech {
    fn origin_for(&self, host: &str) -> Option<String> {
        host.eq_ignore_ascii_case(&self.host)
            .then(|| self.origin.clone())
    }
    fn handshake<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        _: &'a HeaderMap,
        call: &'a Call,
    ) -> Pending<'a, Box<dyn Relay>> {
        Box::pin(async move {
            call.check()?;
            let session = ctx.session().ok_or(CoreError::Unauthorized)?;
            let proof = self.key.sign(&envelope(
                self.target,
                self.epoch,
                ctx.request_id(),
                Some(session),
                format!("GET {PATH}"),
                PATH,
            )?)?;
            let (raw, sig) = proof.encode();
            let mut req = format!("ws://localhost{PATH}")
                .into_client_request()
                .map_err(|_| CoreError::Internal)?;
            for (field, value) in [(ENVELOPE, raw), (SIGNATURE, sig)] {
                req.headers_mut()
                    .insert(field, value.parse().map_err(|_| CoreError::Internal)?);
            }
            let stream: Box<dyn Socket> = match &self.endpoint {
                Endpoint::Loopback(addr) => Box::new(
                    tokio::net::TcpStream::connect(addr)
                        .await
                        .map_err(|_| CoreError::Busy)?,
                ),
                #[cfg(unix)]
                Endpoint::Unix(path) => Box::new(
                    tokio::net::UnixStream::connect(path)
                        .await
                        .map_err(|_| CoreError::Busy)?,
                ),
            };
            let config = WebSocketConfig::default()
                .max_frame_size(Some(FRAME_LIMIT))
                .max_message_size(Some(FRAME_LIMIT));
            let (ws, _) = client_async_with_config(req, stream, Some(config))
                .await
                .map_err(|_| CoreError::Busy)?;
            call.check()?;
            Ok(Box::new(SpeechRelay(ws)) as Box<dyn Relay>)
        })
    }
}
trait Socket: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Socket for T {}
struct SpeechRelay(WebSocketStream<Box<dyn Socket>>);
impl Relay for SpeechRelay {
    fn forward<'a>(self: Box<Self>, client: &'a mut WebSocket) -> Pending<'a, ()> {
        Box::pin(async move {
            let (mut to_w, mut from_w) = self.0.split();
            let (mut to_client, mut from_client) = client.split();
            let upload = async {
                while let Some(frame) = from_client.next().await {
                    let msg = match frame.map_err(|_| CoreError::Busy)? {
                        Public::Text(v) => Message::text(v.as_str()),
                        Public::Binary(v) => Message::Binary(v),
                        Public::Close(_) => break,
                        Public::Ping(_) | Public::Pong(_) => continue,
                    };
                    to_w.send(msg).await.map_err(|_| CoreError::Busy)?;
                }
                Ok(())
            };
            let download = async {
                while let Some(frame) = from_w.next().await {
                    let msg = match frame.map_err(|_| CoreError::Busy)? {
                        Message::Text(v) => Public::Text(v.as_str().into()),
                        Message::Binary(v) => Public::Binary(v),
                        Message::Close(_) => break,
                        _ => continue,
                    };
                    to_client.send(msg).await.map_err(|_| CoreError::Busy)?;
                }
                Ok(())
            };
            tokio::select! { result=upload=>result,result=download=>result }
        })
    }
}
