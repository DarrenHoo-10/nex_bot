use super::*;
use axum::body::{Bytes, HttpBody};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use futures_util::future::BoxFuture;
use http_body::{Frame, SizeHint};
use std::{
    pin::Pin,
    task::{Context, Poll},
};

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

/// Axum erases the concrete body type. An exact size hint alone also
/// describes file and range streams. Only tag bytes materialized here.
#[derive(Clone, Copy)]
pub(super) struct Buffered;

pub(super) fn watch_body(response: Response, connection: StreamContext) -> Response {
    if response.body().is_end_stream()
        || (response.extensions().get::<Buffered>().is_some()
            && response.body().size_hint().exact().is_some())
    {
        return response;
    }
    let (parts, body) = response.into_parts();
    let watched = Watched {
        body,
        sse: media_type(&parts.headers, b"text/event-stream"),
        _guard: connection.cancel.clone().drop_guard(),
        cancelled: Box::pin(async move { connection.cancelled().await }),
        done: false,
    };
    Response::from_parts(parts, Body::new(watched))
}

struct Watched {
    body: Body,
    sse: bool,
    _guard: tokio_util::sync::DropGuard,
    cancelled: BoxFuture<'static, ()>,
    done: bool,
}

impl HttpBody for Watched {
    type Data = Bytes;
    type Error = axum::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        if self.is_end_stream() {
            return Poll::Ready(None);
        }
        if self.cancelled.as_mut().poll(cx).is_ready() {
            self.done = true;
            // A clean EOF terminates chunked transfer successfully. Only SSE
            // clients can recover from it by reconnecting at their cursor.
            return Poll::Ready(if self.sse {
                None
            } else {
                Some(Err(axum::Error::new(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "stream cancelled",
                ))))
            });
        }
        let frame = Pin::new(&mut self.body).poll_frame(cx);
        if matches!(frame, Poll::Ready(None | Some(Err(_)))) {
            self.done = true;
        }
        frame
    }
    fn is_end_stream(&self) -> bool {
        self.done || self.body.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        if self.done {
            SizeHint::with_exact(0)
        } else {
            self.body.size_hint()
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderMap;
    use http_body_util::BodyExt;

    struct RangeBody(u64);
    impl HttpBody for RangeBody {
        type Data = Bytes;
        type Error = io::Error;
        fn poll_frame(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
            if self.0 == 0 {
                return Poll::Pending;
            }
            self.0 -= 1;
            Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(b"x")))))
        }
        fn size_hint(&self) -> SizeHint {
            SizeHint::with_exact(self.0)
        }
    }

    #[tokio::test]
    async fn exact_range_stream_keeps_headers_and_hint_but_aborts_on_revocation() {
        let ctx = StreamContext::for_state(
            CancellationToken::new(),
            &AppState::locked(CancellationToken::new()),
            None,
        );
        let response = (
            StatusCode::PARTIAL_CONTENT,
            [
                (header::CONTENT_RANGE, "bytes 2-4/8"),
                (header::CONTENT_LENGTH, "3"),
            ],
            Body::new(RangeBody(3)),
        )
            .into_response();
        let mut response = watch_body(response, ctx.clone());
        assert_eq!(response.status(), 206);
        assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes 2-4/8");
        assert_eq!(response.headers()[header::CONTENT_LENGTH], "3");
        let body = response.body_mut();
        assert_eq!(body.size_hint().exact(), Some(3));
        assert!(body.frame().await.expect("frame").expect("data").is_data());
        assert_eq!(body.size_hint().exact(), Some(2));
        ctx.revoked.cancel();
        assert!(body.frame().await.expect("abort").is_err());
        assert!(body.is_end_stream());
        assert!(ctx.cancel.is_cancelled());
    }

    #[tokio::test]
    async fn cancellation_is_clean_eof_only_for_sse() {
        for is_sse in [true, false] {
            let shutdown = CancellationToken::new();
            let context = StreamContext::for_state(
                shutdown.child_token(),
                &AppState::locked(shutdown.clone()),
                None,
            );
            let content = if is_sse {
                "Text/Event-Stream; charset=utf-8"
            } else {
                "application/octet-stream"
            };
            let body =
                Body::from_stream(futures_util::stream::pending::<Result<Bytes, io::Error>>());
            let mut body = watch_body(
                ([(header::CONTENT_TYPE, content)], body).into_response(),
                context,
            )
            .into_body();
            shutdown.cancel();
            let frame = body.frame().await;
            if is_sse {
                assert!(frame.is_none());
            } else {
                let error = frame.expect("abort frame").expect_err("no clean EOF");
                assert!(error.to_string().contains("stream cancelled"));
            }
            assert!(body.frame().await.is_none());
        }
    }

    #[tokio::test]
    async fn explicit_length_does_not_hide_disconnect_and_trailers_are_forwarded() {
        let context = StreamContext::for_state(
            CancellationToken::new(),
            &AppState::locked(CancellationToken::new()),
            None,
        );
        let body = Body::from_stream(futures_util::stream::pending::<Result<Bytes, io::Error>>());
        let response = ([(header::CONTENT_LENGTH, "123")], body).into_response();
        let response = watch_body(response, context.clone());
        assert_eq!(response.headers()[header::CONTENT_LENGTH], "123");
        drop(response);
        assert!(context.cancel.is_cancelled());

        let context = StreamContext::for_state(
            CancellationToken::new(),
            &AppState::locked(CancellationToken::new()),
            None,
        );
        let mut headers = HeaderMap::new();
        headers.insert("x-complete", HeaderValue::from_static("yes"));
        let frames = futures_util::stream::iter([
            Ok::<_, io::Error>(Frame::data(Bytes::from_static(b"payload"))),
            Ok(Frame::trailers(headers)),
        ]);
        let body = Body::new(http_body_util::StreamBody::new(frames));
        let mut body = watch_body(body.into_response(), context).into_body();
        assert_eq!(
            body.frame()
                .await
                .expect("payload")
                .expect("frame")
                .into_data()
                .expect("data"),
            "payload"
        );
        let trailer = body
            .frame()
            .await
            .expect("trailer")
            .expect("frame")
            .into_trailers()
            .expect("headers");
        assert_eq!(trailer["x-complete"], "yes");
        assert!(body.frame().await.is_none());
    }
}
