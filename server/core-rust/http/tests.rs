use super::*;
use axum::{
    Json,
    http::Request as HttpRequest,
    routing::{get, post},
};
use serde_json::{Value, json};
use tower::ServiceExt;

fn app() -> Router {
    router(
        &[&[
            Route {
                access: Access::Public,
                path: "/api/cli-agents/fixture",
                methods: || get(|| async { ApiError(CoreError::Busy) }),
            },
            Route {
                access: Access::Public,
                path: "/api/cli-agents/translate",
                methods: || post(|| async { ApiError(CoreError::CLI_TRANSLATION_FAILED) }),
            },
            Route {
                access: Access::Public,
                path: "/expired",
                methods: || {
                    get(|| async {
                        (StatusCode::GONE, "二维码已失效，请回到 NexBot 重新生成。")
                    })
                },
            },
            Route {
                access: Access::Public,
                path: "/api/fixture",
                methods: || {
                    post(|Json(_): Json<serde_json::Map<String, Value>>| async {
                        ApiError(CoreError::Forbidden)
                    })
                },
            },
        ]],
        AppState::locked(CancellationToken::new()),
    )
}

#[tokio::test]
async fn explicit_translation_failure_and_expired_scan_preserve_status() {
    let request = HttpRequest::post("/api/cli-agents/translate")
        .body(Body::empty())
        .expect("fixture");
    let response = app().oneshot(request).await.expect("infallible service");
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body(response).await, json!({"error":"翻译失败"}));
    let request = HttpRequest::get("/expired")
        .body(Body::empty())
        .expect("fixture");
    let response = app().oneshot(request).await.expect("infallible service");
    assert_eq!(response.status(), StatusCode::GONE);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
}

async fn body(response: Response) -> Value {
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/json; charset=utf-8"
    );
    let bytes = to_bytes(response.into_body(), 2048)
        .await
        .expect("bounded legacy body");
    serde_json::from_slice(&bytes).expect("legacy JSON")
}

#[tokio::test]
async fn unknown_path_and_method_are_not_session_lookups() {
    for (method, path) in [("GET", "/api/cli-agents/missing"), ("PUT", "/api/fixture")] {
        let request = HttpRequest::builder()
            .uri(path)
            .method(method)
            .header("x-request-id", "untrusted")
            .body(Body::empty())
            .expect("fixture");
        let response = app().oneshot(request).await.expect("infallible service");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_ne!(response.headers()["x-request-id"], "untrusted");
        assert_eq!(
            body(response).await,
            json!({"error":"当前服务版本不支持这个功能"})
        );
    }
    let request = HttpRequest::get("/absent")
        .body(Body::empty())
        .expect("fixture");
    let response = app().oneshot(request).await.expect("infallible service");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(
        to_bytes(response.into_body(), 1)
            .await
            .expect("empty")
            .is_empty()
    );
}

#[tokio::test]
async fn maps_route_errors_and_hides_extractor_details() {
    let request = HttpRequest::get("/api/cli-agents/fixture")
        .body(Body::empty())
        .expect("fixture");
    let response = app().oneshot(request).await.expect("infallible service");
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        body(response).await,
        json!({"error":"上一个操作还没完成","code":"busy"})
    );

    for (payload, error) in [
        (b"[]".to_vec(), "请求失败，请稍后重试"),
        (vec![0; 256001], "请求过大"),
    ] {
        let request = HttpRequest::post("/api/fixture")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(payload))
            .expect("fixture");
        let response = app().oneshot(request).await.expect("infallible service");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(body(response).await, json!({"error":error}));
    }
}

#[tokio::test]
async fn authorization_is_required_by_default() {
    let app = router(
        &[&[Route::new("/private", || get(|| async { StatusCode::OK }))]],
        AppState::locked(CancellationToken::new()),
    );
    let response = app
        .oneshot(
            HttpRequest::get("/private")
                .body(Body::empty())
                .expect("fixture"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test(start_paused = true)]
async fn sse_survives_request_timeout_and_drains_on_shutdown() {
    use futures_util::{StreamExt, stream};
    let stop = CancellationToken::new();
    let app = router(
        &[&[Route::new("/events", || {
            get(|| async {
                let data = stream::once(async {
                    tokio::time::sleep(Duration::from_secs(100)).await;
                    Ok::<_, io::Error>("data: x\n\n")
                })
                .chain(stream::pending());
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    Body::from_stream(data),
                )
            })
        })
        .public()]],
        AppState::locked(stop.clone()),
    );
    let response = app
        .oneshot(
            HttpRequest::get("/events")
                .body(Body::empty())
                .expect("fixture"),
        )
        .await
        .expect("response");
    let mut stream = response.into_body().into_data_stream();
    assert_eq!(
        stream.next().await.expect("data").expect("bytes"),
        "data: x\n\n"
    );
    stop.cancel();
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn websocket_survives_deadline_and_sends_close_on_shutdown() {
    use axum::{
        Extension,
        extract::ws::{Message, WebSocketUpgrade},
    };
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::Message as Client;
    let stop = CancellationToken::new();
    let app = router(
        &[&[Route::new("/ws", || {
            get(
                |upgrade: WebSocketUpgrade,
                 Extension(call): Extension<Call>,
                 Extension(drain): Extension<Drain>| async move {
                    websocket(upgrade, call, drain, |socket| {
                        Box::pin(async move {
                            tokio::time::sleep(Duration::from_secs(100)).await;
                            socket
                                .send(Message::Text("alive".into()))
                                .await
                                .expect("send");
                            std::future::pending().await
                        })
                    })
                },
            )
        })
        .public()]],
        AppState::locked(stop.clone()),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("fixture");
    let addr = listener.local_addr().expect("address");
    let server = tokio::spawn(serve(listener, app, stop.clone()));
    let (mut client, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
        .await
        .expect("upgrade");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(101)).await;
    tokio::time::resume();
    assert!(matches!(client.next().await, Some(Ok(Client::Text(_)))));
    stop.cancel();
    server.await.expect("join").expect("drained");
    assert!(matches!(client.next().await, Some(Ok(Client::Close(_)))));
}
