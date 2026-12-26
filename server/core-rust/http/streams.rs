use super::*;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use futures_util::{StreamExt, future::BoxFuture};

pub(super) fn close_sse(response: Response, cancel: CancellationToken) -> Response {
    if !response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|v| v.as_bytes().starts_with(b"text/event-stream"))
    {
        return response;
    }
    let (parts, body) = response.into_parts();
    let stream = body.into_data_stream().take_until(cancel.cancelled_owned());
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
    call: Call,
    drain: Drain,
    run: impl for<'a> FnOnce(&'a mut WebSocket) -> BoxFuture<'a, ()> + Send + 'static,
) -> Response {
    upgrade.on_upgrade(move |mut socket| async move {
        let _lifetime = drain.0;
        tokio::select! {
            biased;
            ()=call.cancel.cancelled()=>{},
            ()=run(&mut socket)=>{},
        }
        let _ = timeout(Duration::from_secs(1), socket.send(Message::Close(None))).await;
    })
}
