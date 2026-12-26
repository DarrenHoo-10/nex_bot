use super::*;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use futures_util::{StreamExt, future::BoxFuture};

/// A connection owns cancellation, never an expiring request deadline.
#[derive(Clone)]
pub struct StreamContext {
    cancel: CancellationToken,
    revoked: CancellationToken,
    _drain: Option<Drain>,
}
impl StreamContext {
    pub(super) fn for_state(
        cancel: CancellationToken,
        state: &AppState,
        drain: Option<Drain>,
    ) -> Self {
        Self {
            cancel,
            _drain: drain,
            revoked: state.store().map(|s| s.revoked()).unwrap_or_default(),
        }
    }

    pub fn operation(&self) -> Call {
        Call {
            deadline: Instant::now() + Duration::from_secs(5),
            cancel: self.cancel.child_token(),
        }
    }

    pub async fn cancelled(&self) {
        tokio::select! {
            ()=self.cancel.cancelled()=>{},
            ()=self.revoked.cancelled()=>{self.cancel.cancel();}
        }
    }
}

pub(super) fn watch_body(response: Response, connection: StreamContext) -> Response {
    use axum::body::HttpBody;
    use http_body_util::{BodyStream, StreamBody};
    if response.body().size_hint().exact().is_some()
        || response.headers().contains_key(header::CONTENT_LENGTH)
    {
        return response;
    }
    let (parts, body) = response.into_parts();
    // The stream owns the guard: dropping a disconnected response cancels
    // outstanding checks even if another clone still holds the context.
    let guard = connection.cancel.clone().drop_guard();
    let stream = BodyStream::new(body).take_until(async move {
        let _guard = guard;
        connection.cancelled().await;
    });
    Response::from_parts(parts, Body::new(StreamBody::new(stream)))
}

/// Axum upgrades are detached from its HTTP server. The receiver in serve
/// drains only after every outstanding upgrade drops its sender.
#[derive(Clone)]
pub(super) struct Drain {
    pub(super) _sender: tokio::sync::mpsc::Sender<()>,
}

/// The handshake is bounded, the upgraded session is independent of the
/// request deadline. Retain ownership of the socket for a shutdown close.
pub fn websocket(
    upgrade: WebSocketUpgrade,
    stream: StreamContext,
    run: impl for<'a> FnOnce(&'a mut WebSocket) -> BoxFuture<'a, ()> + Send + 'static,
) -> Response {
    let guard = stream.cancel.clone().drop_guard();
    upgrade.on_upgrade(move |mut socket| async move {
        let _guard = guard;
        tokio::select! {
            biased;
            ()=stream.cancelled()=>{},
            ()=run(&mut socket)=>{},
        }
        let _ = timeout(Duration::from_secs(1), socket.send(Message::Close(None))).await;
    })
}
