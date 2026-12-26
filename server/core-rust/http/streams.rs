use super::*;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use futures_util::{StreamExt, future::BoxFuture};

/// A connection owns cancellation, never an expiring request deadline.
#[derive(Clone)]
pub struct StreamContext {
    cancel: CancellationToken,
}
impl StreamContext {
    pub(super) fn new(cancel: CancellationToken) -> Self {
        Self { cancel }
    }

    pub fn operation(&self) -> Call {
        Call {
            deadline: Instant::now() + Duration::from_secs(5),
            cancel: self.cancel.child_token(),
        }
    }

    pub async fn cancelled(&self) {
        self.cancel.cancelled().await;
    }
}

pub(super) fn close_sse(response: Response, cancel: CancellationToken) -> Response {
    if !response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|v| v.as_bytes().starts_with(b"text/event-stream"))
    {
        return response;
    }
    let (parts, body) = response.into_parts();
    // The stream owns the guard: dropping a disconnected response cancels
    // outstanding checks even if another clone still holds the context.
    let guard = cancel.clone().drop_guard();
    let stream = body.into_data_stream().take_until(async move {
        let _guard = guard;
        cancel.cancelled().await;
    });
    Response::from_parts(parts, Body::from_stream(stream))
}

/// Axum upgrades are detached from its HTTP server. The receiver in serve
/// drains only after every outstanding upgrade drops its sender.
#[derive(Clone)]
pub struct Drain(pub(super) tokio::sync::mpsc::Sender<()>);

/// The handshake is bounded, the upgraded session is independent of the
/// request deadline. Retain ownership of the socket for a shutdown close.
pub fn websocket(
    upgrade: WebSocketUpgrade,
    stream: StreamContext,
    drain: Drain,
    run: impl for<'a> FnOnce(&'a mut WebSocket) -> BoxFuture<'a, ()> + Send + 'static,
) -> Response {
    let guard = stream.cancel.clone().drop_guard();
    upgrade.on_upgrade(move |mut socket| async move {
        let _guard = guard;
        let _lifetime = drain.0;
        tokio::select! {
            biased;
            ()=stream.cancelled()=>{},
            ()=run(&mut socket)=>{},
        }
        let _ = timeout(Duration::from_secs(1), socket.send(Message::Close(None))).await;
    })
}
