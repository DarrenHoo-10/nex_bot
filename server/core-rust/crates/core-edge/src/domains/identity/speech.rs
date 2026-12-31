//! D05's legacy leg. Only the signed private request carries the selected
//! session to N. Never forward arbitrary public headers or reconnect a stream.
use super::*;
use crate::domains::dictation::Relay;
use axum::{
    extract::ws::{Message as Public, WebSocket},
    http::{HeaderMap, HeaderValue},
};
use core_domain::domains::{dictation::Permits, sync_push::Pending};
use core_store::domains::identity::protection::{Action, Protection};
use core_wire::{
    domains::{
        dictation::{FRAME_LIMIT, PATH},
        identity::{ENVELOPE, SIGNATURE},
    },
    internal::{RouteTarget, Target},
};
use futures_util::{SinkExt, StreamExt};
use std::time::Duration;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::OwnedSemaphorePermit,
    time::timeout,
};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Error, Message, client::IntoClientRequest, protocol::WebSocketConfig},
};

pub(crate) const LEGACY_OWNER: &str = "legacy-dictation-owner";
const SEND: Duration = Duration::from_secs(5);
// N normally ends the stream after five minutes. Allow it time to flush.
const MAX_STREAM: Duration = Duration::from_secs(330);

// The gate owns the only permit pool. This bounded index links durable G
// revocations (credential digests or workspace ids) to its live sessions.
#[derive(Clone, Default)]
pub(super) struct Sessions(Arc<std::sync::Mutex<HashMap<Uuid, ActiveSpeech>>>);
struct ActiveSpeech {
    wid: Uuid,
    workspace: Uuid,
    session: String,
    digest: String,
    permits: Permits,
}
pub(crate) struct Subscription(Sessions, Uuid);
impl Drop for Subscription {
    fn drop(&mut self) {
        if let Ok(mut entries) = self.0.0.lock() {
            entries.remove(&self.1);
        }
    }
}
impl Sessions {
    fn subscribe(&self, id: Uuid, entry: ActiveSpeech) -> Result<Subscription> {
        let mut entries = self.0.lock().map_err(|_| CoreError::Internal)?;
        if entries.contains_key(&id) {
            return Err(CoreError::Conflict);
        }
        entries.insert(id, entry);
        Ok(Subscription(self.clone(), id))
    }
    fn cancel(&self, matches: impl Fn(&ActiveSpeech) -> bool) {
        if let Ok(entries) = self.0.lock() {
            for entry in entries.values().filter(|entry| matches(entry)) {
                entry.permits.revoke(entry.wid, &entry.session);
            }
        }
    }
    pub(super) fn isolate(&self, wid: Uuid) {
        self.cancel(|entry| entry.workspace == wid);
    }
    pub(super) async fn revocations(
        &self,
        tx: &mut PgWrite,
        changes: &[Protection],
    ) -> Result<Vec<(Uuid, String)>> {
        if self.0.lock().map_err(|_| CoreError::Busy)?.is_empty() {
            return Ok(Vec::new());
        }
        let digests: Vec<_> = changes
            .iter()
            .filter(|c| matches!(c.action, Action::Session))
            .map(|c| c.object.clone())
            .collect();
        if digests.is_empty() {
            return Ok(Vec::new());
        }
        tx.speech_revocations(&digests).await
    }
    pub(super) fn revoke(&self, changes: &[Protection], sessions: &[(Uuid, String)]) {
        self.cancel(|entry| {
            sessions
                .iter()
                .any(|(wid, id)| *wid == entry.wid && *id == entry.session)
                || changes.iter().any(|change| match change.action {
                    Action::Session => change.object == entry.digest,
                    Action::Isolate | Action::Deleted => {
                        change.object == entry.workspace.to_string()
                    }
                    _ => false,
                })
        });
    }
}

trait Socket: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Socket for T {}
struct SpeechRelay {
    node: WebSocketStream<Box<dyn Socket>>,
    gateway: Arc<Gateway>,
    connection: http::StreamContext,
    login: Locator,
    _subscription: Subscription,
    _capacity: OwnedSemaphorePermit,
}
impl Gateway {
    // Subscribe before the second credential check so revocation cannot slip
    // between authentication and publication of the live websocket.
    #[cfg(feature = "site")]
    pub(crate) async fn primary_speech(
        &self,
        ctx: &WorkspaceContext,
        headers: &HeaderMap,
        permits: &Permits,
    ) -> Result<Subscription> {
        let session = ctx.session().ok_or(CoreError::Unauthorized)?;
        let account = self.is_unified().then_some(ctx.wid());
        if (account.is_none() && ctx.wid() != self.ctx.wid())
            || !matches!(ctx.principal(),core_domain::access::Principal::User(id) if id=="local-owner")
        {
            return Err(CoreError::Forbidden);
        }
        let digest = hash(auth::credential(headers)?);
        let subscription = self.speech.subscribe(
            ctx.request_id(),
            ActiveSpeech {
                wid: ctx.wid(),
                workspace: account.unwrap_or(self.network.primary),
                session: session.id.clone(),
                digest: digest.clone(),
                permits: permits.clone(),
            },
        )?;
        self.bindings.protection.check(&digest)?;
        let live = if let Some(wid) = account {
            self.bindings.protection.check(&wid.to_string())?;
            self.live_session(account, session).await?
        } else {
            self.read()
                .await?
                .primary(Some(&digest), None)
                .await?
                .ok_or(CoreError::Unauthorized)?
        };
        if live.session != *session || live.digest != digest {
            return Err(CoreError::Unauthorized);
        }
        Ok(subscription)
    }

    pub(crate) async fn legacy_speech(
        self: &Arc<Self>,
        ctx: &WorkspaceContext,
        h: &HeaderMap,
        call: &Call,
        permits: &Permits,
        connection: http::StreamContext,
    ) -> Result<Box<dyn Relay>> {
        call.check()?;
        let session = ctx.session().ok_or(CoreError::Unauthorized)?;
        if h.get_all(header::AUTHORIZATION).iter().count() > 1
            || h.get(header::AUTHORIZATION)
                .is_some_and(|v| !v.as_bytes().starts_with(b"Bearer "))
        {
            return Err(CoreError::Unauthorized);
        }
        let token = auth::credential(h)?;
        let digest = hash(token);
        let wid = ctx.wid();
        let id = ctx.request_id();
        let subscription = self.speech.subscribe(
            id,
            ActiveSpeech {
                wid,
                workspace: wid,
                session: session.id.clone(),
                digest: digest.clone(),
                permits: permits.clone(),
            },
        )?;
        // Subscribe before rechecking: a logout between middleware and the
        // handshake either invalidates this read or cancels the ticket.
        self.bindings.protection.check(&digest)?;
        let live = self
            .read()
            .await?
            .legacy(&sha(token.as_bytes()))
            .await?
            .ok_or(CoreError::Unauthorized)?;
        if live.wid != wid || live.session != *session {
            return Err(CoreError::Unauthorized);
        }
        self.admit_legacy(wid).await?;
        let target = RouteTarget {
            wid,
            target: Target::Legacy,
        };
        let backend = &self.network.node;
        let capacity = backend.reserve()?;
        let (raw, sig) = backend
            .key
            .sign(&envelope(
                target,
                self.network.epoch,
                id,
                Some(session),
                format!("GET {PATH}"),
                PATH,
            )?)?
            .encode();
        let mut req = format!("ws://localhost{PATH}")
            .into_client_request()
            .map_err(|_| CoreError::Invalid)?;
        let out = req.headers_mut();
        out.insert(
            header::HOST,
            h.get(header::HOST).ok_or(CoreError::Forbidden)?.clone(),
        );
        if let Some(origin) = h.get(header::ORIGIN) {
            out.insert(header::ORIGIN, origin.clone());
        }
        let mut bearer = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| CoreError::Unauthorized)?;
        bearer.set_sensitive(true);
        out.insert(header::AUTHORIZATION, bearer);
        for (key, value) in [(ENVELOPE, raw), (SIGNATURE, sig)] {
            out.insert(
                key,
                HeaderValue::from_str(&value).map_err(|_| CoreError::Internal)?,
            );
        }
        let socket: Box<dyn Socket> = match &backend.endpoint {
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
        let (node, _) = client_async_with_config(req, socket, Some(config))
            .await
            .map_err(|e| match e {
                Error::Http(r) => match r.status().as_u16() {
                    401 => CoreError::Unauthorized,
                    403 => CoreError::Forbidden,
                    429 => CoreError::RateLimited,
                    _ => CoreError::Busy,
                },
                _ => CoreError::Busy,
            })?;
        call.check()?;
        Ok(Box::new(SpeechRelay {
            node,
            connection,
            gateway: self.clone(),
            login: live,
            _subscription: subscription,
            _capacity: capacity,
        }))
    }
}
impl Gateway {
    async fn speech_live(&self, login: &Locator) -> Result<()> {
        self.admit_legacy(login.wid).await?;
        let digest = self.read().await?.speech_digest(login).await?;
        // A replacement may have committed between the read and this check.
        if let Err(error) = self.bindings.protection.check(&digest) {
            if !matches!(error, CoreError::Unauthorized) {
                return Err(error);
            }
            let current = self.read().await?.speech_digest(login).await?;
            return self.bindings.protection.check(&current);
        }
        Ok(())
    }
    async fn watch_speech(&self, login: &Locator, stream: &http::StreamContext) -> Result<()> {
        let mut busy = false;
        loop {
            let delay = if busy {
                Duration::from_millis(200)
            } else {
                Duration::from_secs(5)
            };
            tokio::select! {
                biased;
                _ = stream.cancelled() => return Ok(()),
                _ = tokio::time::sleep(delay) => {}
            }
            let check =
                tokio::time::timeout_at(stream.operation().deadline, self.speech_live(login));
            tokio::select! {
                biased;
                _ = stream.cancelled() => return Ok(()),
                result = check => match result {
                    Ok(Ok(())) => busy=false,
                    Ok(Err(CoreError::Busy | CoreError::Timeout)) | Err(_) if !busy => busy=true,
                    other => return other.unwrap_or(Err(CoreError::Timeout)),
                }
            }
        }
    }
}
impl Relay for SpeechRelay {
    fn forward<'a>(self: Box<Self>, client: &'a mut WebSocket) -> Pending<'a, ()> {
        Box::pin(async move {
            let (mut to_node, mut from_node) = self.node.split();
            let (mut to_client, mut from_client) = client.split();
            let upload = async {
                while let Some(frame) = from_client.next().await {
                    let msg = match frame.map_err(|_| CoreError::Busy)? {
                        Public::Text(v) => Message::text(v.as_str()),
                        Public::Binary(v) => Message::Binary(v),
                        Public::Close(_) => break,
                        Public::Ping(_) | Public::Pong(_) => continue,
                    };
                    send_legacy_frame(to_node.send(msg)).await?;
                }
                Ok(())
            };
            let download = async {
                while let Some(frame) = from_node.next().await {
                    let msg = match frame.map_err(|_| CoreError::Busy)? {
                        Message::Text(v) => Public::Text(v.as_str().into()),
                        Message::Binary(v) => Public::Binary(v),
                        Message::Close(_) => break,
                        _ => continue,
                    };
                    send_legacy_frame(to_client.send(msg)).await?;
                }
                Ok(())
            };
            tokio::select! {
                _=tokio::time::sleep(MAX_STREAM)=>Err(CoreError::Timeout),
                result=self.gateway.watch_speech(&self.login, &self.connection)=>result,
                result=upload=>result,
                result=download=>result,
            }
        })
    }
}

#[cfg(test)]
impl Gateway {
    pub(crate) fn subscribe_fixture(
        &self,
        pool: &Permits,
        wid: Uuid,
        session: &str,
        credential: &str,
    ) -> Subscription {
        self.speech
            .subscribe(
                Uuid::new_v4(),
                ActiveSpeech {
                    wid,
                    workspace: wid,
                    session: session.to_owned(),
                    digest: hash(credential),
                    permits: pool.clone(),
                },
            )
            .unwrap()
    }
}

async fn send_legacy_frame<E>(
    send: impl Future<Output = std::result::Result<(), E>>,
) -> Result<()> {
    timeout(SEND, send)
        .await
        .map_err(|_| CoreError::Timeout)?
        .map_err(|_| CoreError::Busy)
}

#[cfg(test)]
#[tokio::test(start_paused = true)]
async fn legacy_speech_write_is_bounded_when_the_receiver_stops_reading() {
    use tokio::io::AsyncWriteExt;
    let (mut stream, _stalled_peer) = tokio::io::duplex(8);
    let err = timeout(
        Duration::from_secs(7),
        send_legacy_frame(stream.write_all(&[0u8; 256])),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err, CoreError::Timeout);
}
