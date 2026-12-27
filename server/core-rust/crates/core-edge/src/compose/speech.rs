//! D05 forwards only bounded speech frames. A successful W upgrade must
//! precede G's public upgrade. Never pass browser credentials to W.
use super::*;
use crate::domains::dictation::{Gate, Proxy, Relay};
use axum::{
    extract::ws::{Message as Public, WebSocket},
    http::HeaderMap,
};
use core_domain::domains::dictation::Permits;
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

struct BackendSpeech {
    gateway: Arc<Gateway>,
    permits: Permits,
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
    gateway: Arc<Gateway>,
) -> Result<Gate> {
    let (_, host) = origin.split_once("://").ok_or(CoreError::Invalid)?;
    let permits = Permits::default();
    Ok(Gate {
        permits: permits.clone(),
        account_workspaces: true,
        proxy: Arc::new(BackendSpeech {
            gateway,
            permits,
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
        headers: &'a HeaderMap,
        call: &'a Call,
    ) -> Pending<'a, Box<dyn Relay>> {
        Box::pin(async move {
            call.check()?;
            let session = ctx.session().ok_or(CoreError::Unauthorized)?;
            let subscription = self
                .gateway
                .primary_speech(ctx, headers, &self.permits)
                .await?;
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
            Ok(Box::new(SpeechRelay {
                ws,
                _subscription: subscription,
            }) as Box<dyn Relay>)
        })
    }
}
trait Socket: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Socket for T {}
struct SpeechRelay {
    ws: WebSocketStream<Box<dyn Socket>>,
    _subscription: identity::speech::Subscription,
}
async fn send_frame<E>(send: impl Future<Output = std::result::Result<(), E>>) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(5), send)
        .await
        .map_err(|_| CoreError::Timeout)?
        .map_err(|_| CoreError::Busy)
}
impl Relay for SpeechRelay {
    fn forward<'a>(self: Box<Self>, client: &'a mut WebSocket) -> Pending<'a, ()> {
        Box::pin(async move {
            let (mut to_w, mut from_w) = self.ws.split();
            let (mut to_client, mut from_client) = client.split();
            let upload = async {
                while let Some(frame) = from_client.next().await {
                    let msg = match frame.map_err(|_| CoreError::Busy)? {
                        Public::Text(v) => Message::text(v.as_str()),
                        Public::Binary(v) => Message::Binary(v),
                        Public::Close(_) => break,
                        Public::Ping(_) | Public::Pong(_) => continue,
                    };
                    send_frame(to_w.send(msg)).await?;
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
                    send_frame(to_client.send(msg)).await?;
                }
                Ok(())
            };
            tokio::select! { result=upload=>result,result=download=>result }
        })
    }
}

#[cfg(test)]
#[tokio::test(start_paused = true)]
async fn stalled_frame_expires_in_five_seconds() {
    let started = tokio::time::Instant::now();
    assert_eq!(
        send_frame::<()>(std::future::pending()).await,
        Err(CoreError::Timeout)
    );
    assert_eq!(started.elapsed(), Duration::from_secs(5));
}
