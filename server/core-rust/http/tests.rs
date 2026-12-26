use super::*;
use axum::{
    body::to_bytes,
    http::Request as HttpRequest,
    routing::{get, post},
};
use serde_json::{Value, json};
use tower::ServiceExt;

fn app() -> Router {
    router(
        &[&[
            Route::new("/api/cli-agents/fixture", Timeout::Normal, || {
                get(|| async { ApiError(CoreError::Busy) })
            })
            .public()
            .errors(errors::cli),
            Route::new("/api/cli-agents/translate", Timeout::Normal, || {
                post(|| async { ApiError(CoreError::CLI_TRANSLATION_FAILED) })
            })
            .public()
            .errors(errors::cli),
            Route::new("/expired", Timeout::Normal, || {
                get(|| async {
                    (StatusCode::GONE, "二维码已失效，请回到 NexBot 重新生成。")
                })
            })
            .public(),
            Route::new("/api/fixture", Timeout::Normal, || {
                post(|_: LegacyJson<Value>| async { ApiError(CoreError::Forbidden) })
            })
            .public(),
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
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        body(response).await,
        body(errors::api(CoreError::Busy)).await
    );
    for render in [
        errors::cli,
        errors::cli_media_upload,
        errors::cli_attachment,
    ] {
        assert_eq!(
            render(CoreError::Busy).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(render(CoreError::Conflict).status(), StatusCode::CONFLICT);
        let busy = render(CoreError::Cli {
            code: core_wire::public::CliErrorCode::Busy,
            message: "".into(),
        });
        assert_eq!(busy.status(), StatusCode::CONFLICT);
        assert_eq!(
            body(busy).await,
            json!({"error":"上一个操作还没完成","code":"busy"})
        );
    }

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
        &[&[Route::new("/private", Timeout::Normal, || {
            get(|| async { StatusCode::OK })
        })]],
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
        &[&[Route::new("/events", Timeout::Stream, || {
            get(|Required(ctx): Required<StreamContext>| async move {
                let data = stream::once(async move {
                    let old = ctx.operation();
                    tokio::time::sleep(Duration::from_secs(100)).await;
                    assert_eq!(old.check(), Err(CoreError::Timeout));
                    assert_eq!(ctx.operation().check(), Ok(()));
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
    use axum::extract::ws::{Message, WebSocketUpgrade};
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::Message as Client;
    let stop = CancellationToken::new();
    let app = router(
        &[&[Route::new("/ws", Timeout::Stream, || {
            get(
                |upgrade: WebSocketUpgrade, Required(ctx): Required<StreamContext>| async move {
                    websocket(upgrade, ctx.clone(), move |socket| {
                        Box::pin(async move {
                            tokio::time::sleep(Duration::from_secs(100)).await;
                            assert_eq!(ctx.operation().check(), Ok(()));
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

fn fixture(routes: &[Route]) -> Router {
    router(&[routes], AppState::locked(CancellationToken::new()))
}

async fn send(app: &Router, request: Request) -> Response {
    app.clone().oneshot(request).await.expect("response")
}

fn unreadable() -> Body {
    Body::from_stream(futures_util::stream::poll_fn::<
        Result<axum::body::Bytes, io::Error>,
        _,
    >(|_| {
        panic!("must reject before polling the request body")
    }))
}

#[tokio::test]
async fn plain_text_errors_pass_through_and_extractors_never_echo_input() {
    let app = fixture(&[
        Route::new("/file", Timeout::Normal, || {
            get(|| async {
                (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "文件超过 8 MB，请在电脑上打开",
                )
            })
        })
        .public()
        .errors(errors::cli),
        Route::new("/site", Timeout::Normal, || {
            get(|| async { (StatusCode::BAD_REQUEST, "Bad path") })
        })
        .public(),
        Route::new("/path/{id}", Timeout::Normal, || {
            get(|_: LegacyPath<u64>| async { StatusCode::OK })
        })
        .public(),
        Route::new("/query", Timeout::Normal, || {
            get(|_: LegacyQuery<std::collections::HashMap<String, u64>>| async { StatusCode::OK })
        })
        .public(),
    ]);
    for (url, status, expected) in [
        ("/file", 413, "文件超过 8 MB，请在电脑上打开"),
        ("/site", 400, "Bad path"),
    ] {
        let response = send(
            &app,
            HttpRequest::get(url).body(Body::empty()).expect("fixture"),
        )
        .await;
        assert_eq!(response.status(), status);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/plain; charset=utf-8"
        );
        assert_eq!(
            to_bytes(response.into_body(), 256).await.expect("plain"),
            expected
        );
    }
    for url in ["/path/private", "/query?id=private"] {
        let response = send(
            &app,
            HttpRequest::get(url).body(Body::empty()).expect("fixture"),
        )
        .await;
        assert_eq!(response.status(), 400);
        assert_eq!(
            body(response).await,
            json!({"error":"请求失败，请稍后重试"})
        );
    }
}

#[tokio::test]
async fn auth_and_csrf_precede_size_checks_and_body_polling() {
    async fn upload(_: LegacyJson<Value>) -> StatusCode {
        StatusCode::OK
    }
    let app = fixture(&[
        Route::new("/private", Timeout::Upload, || post(upload)).body_limit(36_000_000),
        Route::new("/attach", Timeout::Upload, || post(upload))
            .public()
            .csrf(Csrf::SameSite(""))
            .errors(errors::cli_attachment),
        Route::new("/account", Timeout::Normal, || post(upload))
            .public()
            .csrf(Csrf::Json("无效的账号请求")),
    ]);
    for (path, site, status, expected) in [
        ("/private", "same-origin", 401, "登录已过期，请重新登录"),
        ("/attach", "cross-site", 403, "没有权限执行这个操作"),
        ("/account", "same-origin", 403, "无效的账号请求"),
    ] {
        for declared in [false, true] {
            let mut request = HttpRequest::post(path).header("sec-fetch-site", site);
            if declared {
                request = request.header(header::CONTENT_LENGTH, "40000000");
            }
            let response = send(&app, request.body(unreadable()).expect("fixture")).await;
            assert_eq!(response.status(), status);
            assert_eq!(body(response).await, json!({"error":expected}));
        }
    }
    let request = |site| {
        HttpRequest::post("/account")
            .header("sec-fetch-site", site)
            .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
            .body(Body::from("{}"))
            .expect("fixture")
    };
    assert_eq!(send(&app, request("same-origin")).await.status(), 200);
    assert_eq!(send(&app, request("cross-site")).await.status(), 403);
}

#[tokio::test]
async fn object_only_json_preserves_bytes_and_vault_accepts_blank() {
    let app = fixture(&[
        Route::new("/normal", Timeout::Normal, || {
            post(|json: LegacyJson<Value>| async move { json.raw })
        })
        .public()
        .errors(errors::cli),
        Route::new("/vault", Timeout::Normal, || {
            post(|json: VaultJson<Value>| async move {
                legacy(LegacyResponse {
                    status: 200,
                    body: json.value,
                })
            })
        })
        .public()
        .errors(errors::vault),
    ]);
    for content_type in [None, Some("text/plain")] {
        let mut req = HttpRequest::post("/normal");
        if let Some(t) = content_type {
            req = req.header(header::CONTENT_TYPE, t);
        }
        let raw = "  { \"x\": 1 }\n";
        let response = send(&app, req.body(Body::from(raw)).expect("fixture")).await;
        assert_eq!(to_bytes(response.into_body(), 256).await.expect("raw"), raw);
    }
    for payload in ["", "  \n", "null", "42", "[]", "{", "true", "\"x\""] {
        for path in ["/normal", "/vault"] {
            let response = send(
                &app,
                HttpRequest::post(path)
                    .body(Body::from(payload))
                    .expect("fixture"),
            )
            .await;
            if path == "/vault" && payload.trim().is_empty() {
                assert_eq!(response.status(), 200);
                assert_eq!(body(response).await, json!({}));
            } else {
                let message = if path == "/vault" {
                    "请求格式无效"
                } else {
                    "请求失败，请稍后重试"
                };
                assert_eq!(response.status(), 400);
                assert_eq!(body(response).await, json!({"error":message}));
            }
        }
    }
}

#[tokio::test]
async fn github_checks_monitor_before_read_and_uses_its_own_errors() {
    async fn hook(
        LegacyPath(id): LegacyPath<String>,
        bytes: BoundedBody,
    ) -> Result<StatusCode, ApiError> {
        if id == "missing" {
            return Err(CoreError::NotFound.into());
        }
        let raw = bytes.read().await?;
        Err(match &raw[..] {
            b"fail" => CoreError::TooLarge,
            b"sig" => CoreError::Forbidden,
            _ => CoreError::Invalid,
        }
        .into())
    }
    let app = fixture(&[
        Route::new("/hooks/github/{monitor}", Timeout::Normal, || post(hook))
            .public()
            .body_limit(4)
            .errors(errors::github),
    ]);
    for (id, content, status, reason) in [
        ("missing", unreadable(), 404, "unknown monitor"),
        ("known", Body::from("large"), 413, "payload too large"),
        ("known", Body::from("fail"), 413, "payload too large"),
        ("known", Body::from("sig"), 401, "bad signature"),
        ("known", Body::from("[]"), 400, "bad payload"),
        (
            "known",
            Body::from_stream(futures_util::stream::once(async {
                Err::<String, _>(io::Error::other("private"))
            })),
            400,
            "webhook failure",
        ),
    ] {
        let mut request = HttpRequest::post(format!("/hooks/github/{id}"));
        if id == "missing" {
            request = request.header(header::CONTENT_LENGTH, "1000");
        }
        let response = send(&app, request.body(content).expect("fixture")).await;
        assert_eq!(response.status(), status);
        assert_eq!(
            body(response).await,
            json!({"accepted":false,"reason":reason})
        );
    }
}

#[tokio::test]
async fn route_limit_handles_declared_and_chunked_overflow() {
    use axum::body::Bytes;
    use futures_util::stream;
    for (limit, render, status, expected) in [
        (
            8_390_656,
            errors::api as fn(CoreError) -> Response,
            400,
            json!({"error":"请求过大"}),
        ),
        (
            15_000_000,
            errors::image_upload,
            400,
            json!({"error":"图片不能超过 10 MB"}),
        ),
        (36_000_000, errors::api, 400, json!({"error":"请求过大"})),
        (64_000, errors::vault, 413, json!({"error":"请求体过大"})),
        (
            25 * 1024 * 1024,
            errors::cli_media_upload,
            413,
            json!({"error":"视频不能超过 25 MB","code":"too_large"}),
        ),
        (
            8 * 1024 * 1024,
            errors::cli_attachment,
            413,
            json!({"error":"附件不能超过 8 MB","code":"too_large"}),
        ),
    ] {
        let route = Route::new("/upload", Timeout::Upload, || {
            post(|bytes: BoundedBody| async move { bytes.read().await.map(|_| StatusCode::OK) })
        })
        .public()
        .errors(render);
        let response = send(
            &fixture(&[route.body_limit(limit)]),
            HttpRequest::post("/upload")
                .header(header::CONTENT_LENGTH, limit + 1)
                .body(unreadable())
                .expect("fixture"),
        )
        .await;
        assert_eq!(response.status(), status);
        assert_eq!(body(response).await, expected);
        let chunks = stream::iter([
            Ok::<_, io::Error>(Bytes::from_static(b"ab")),
            Ok(Bytes::from_static(b"c")),
        ]);
        let response = send(
            &fixture(&[route.body_limit(2)]),
            HttpRequest::post("/upload")
                .body(Body::from_stream(chunks))
                .expect("fixture"),
        )
        .await;
        assert_eq!(response.status(), status);
        assert_eq!(body(response).await, expected);
    }
}

#[tokio::test]
async fn special_errors_are_opt_in_per_method_and_support_dynamic_copy() {
    use core_wire::public::CliErrorCode;
    let app = fixture(&[
        Route::new("/api/cli-agents/images/{id}", Timeout::Normal, || {
            get(|| async { ApiError(CoreError::NotFound) })
        })
        .public()
        .errors(errors::cli_image),
        Route::new("/api/cli-agents/images/{id}", Timeout::Normal, || {
            post(|| async { ApiError(CoreError::NotFound) })
        })
        .public()
        .errors(errors::cli),
        Route::new("/api/input", Timeout::Normal, || {
            post(|| async { ApiError(CoreError::InputMismatch) })
        })
        .public()
        .errors(errors::conversation_input),
        Route::new("/topic", Timeout::Normal, || {
            post(|| async { ApiError(CoreError::InputMismatch) })
        })
        .public()
        .errors(errors::topic_input),
        Route::new("/switch", Timeout::Normal, || {
            post(|| async {
                ApiError(CoreError::Cli {
                    code: CliErrorCode::Busy,
                    message: format!("handoff_start_unknown:{}", 7).into(),
                })
            })
        })
        .public()
        .errors(errors::cli),
    ]);
    for (method, path, status, expected) in [
        (
            "GET",
            "/api/cli-agents/images/1",
            404,
            json!({"error":"图片不存在"}),
        ),
        (
            "POST",
            "/api/cli-agents/images/1",
            404,
            json!({"error":"会话不存在","code":"not_found"}),
        ),
        (
            "POST",
            "/api/input",
            400,
            json!({"error":"消息标识已用于不同内容"}),
        ),
        (
            "POST",
            "/topic",
            400,
            json!({"error":"同一消息 ID 的请求不同"}),
        ),
        (
            "POST",
            "/switch",
            409,
            json!({"error":"handoff_start_unknown:7","code":"busy"}),
        ),
    ] {
        let response = send(
            &app,
            HttpRequest::builder()
                .uri(path)
                .method(method)
                .body(Body::empty())
                .expect("fixture"),
        )
        .await;
        assert_eq!(response.status(), status);
        assert_eq!(body(response).await, expected);
    }
}

#[tokio::test(start_paused = true)]
async fn route_deadlines_bound_handshakes_but_allow_long_calls_and_uploads() {
    for (mode, seconds, status) in [
        (Timeout::Normal, 91, 408),
        (Timeout::Long, 301, 200),
        (Timeout::Long, 331, 408),
        (Timeout::Upload, 500, 200),
        (Timeout::Upload, 601, 408),
        (Timeout::Stream, 91, 408),
    ] {
        let app = fixture(&[Route::new("/wait/{seconds}", mode, || {
            get(|LegacyPath(seconds): LegacyPath<u64>| async move {
                tokio::time::sleep(Duration::from_secs(seconds)).await;
                StatusCode::OK
            })
        })
        .public()]);
        let response = send(
            &app,
            HttpRequest::get(format!("/wait/{seconds}"))
                .body(Body::empty())
                .expect("fixture"),
        )
        .await;
        assert_eq!(response.status(), status);
    }
}

#[tokio::test(start_paused = true)]
async fn drain_timeout_exits_normally_but_io_errors_propagate() {
    let start = Instant::now();
    assert!(drain_until_timeout(std::future::pending()).await.is_ok());
    assert_eq!(start.elapsed(), DRAIN_TIMEOUT);
    assert!(
        drain_until_timeout(async { Err(io::Error::other("fixture")) })
            .await
            .is_err()
    );
}

#[tokio::test]
async fn disconnect_cancels_stream_operations_without_stopping_server() {
    let stop = CancellationToken::new();
    let cancel = stop.child_token();
    let ctx = StreamContext::for_state(cancel, &AppState::locked(stop.clone()), None);
    let op = ctx.operation();
    let response = (
        [(header::CONTENT_TYPE, "text/event-stream")],
        Body::from_stream(futures_util::stream::pending::<Result<String, io::Error>>()),
    )
        .into_response();
    drop(streams::watch_body(response, ctx));
    assert_eq!(op.check(), Err(CoreError::Busy));
    assert!(!stop.is_cancelled());
}

#[cfg(not(unix))]
#[tokio::test]
async fn private_listener_rejects_public_addresses() {
    assert!(bind_loopback(([0, 0, 0, 0], 0).into()).await.is_err());
    let listener = bind_loopback(([127, 0, 0, 1], 0).into())
        .await
        .expect("loopback");
    assert_ne!(listener.local_addr().expect("address").port(), 0);
}

#[test]
fn configured_address_overrides_loopback_default_and_invalid_values_fail_closed() {
    assert_eq!(
        parse_addr("CORE_EDGE_ADDR", 8800, Err(std::env::VarError::NotPresent)).expect("default"),
        ([127, 0, 0, 1], 8800).into()
    );
    assert_eq!(
        parse_addr("CORE_EDGE_ADDR", 8800, Ok("[::1]:0".into())).expect("configured"),
        ([0, 0, 0, 0, 0, 0, 0, 1], 0).into()
    );
    assert!(parse_addr("CORE_EDGE_ADDR", 8800, Ok("malformed".into())).is_err());
}

#[tokio::test]
async fn raw_forwarders_are_bounded_without_prebuffering() {
    use futures_util::StreamExt;
    let app = fixture(&[Route::new("/proxy", Timeout::Upload, || {
        post(|request: Request| async move {
            let mut frames = request.into_body().into_data_stream();
            let first = frames.next().await.expect("frame").expect("within limit");
            assert_eq!(first, "ab");
            assert!(matches!(frames.next().await, Some(Err(_))));
            StatusCode::NO_CONTENT
        })
    })
    .public()
    .body_limit(2)]);
    let body = Body::from_stream(futures_util::stream::iter([
        Ok::<_, io::Error>("ab"),
        Ok("c"),
    ]));
    assert_eq!(
        send(
            &app,
            HttpRequest::post("/proxy").body(body).expect("fixture")
        )
        .await
        .status(),
        204
    );
}

#[tokio::test]
async fn missing_context_and_services_have_safe_diagnostics() {
    use core_domain::access::{WorkspaceContext, WriteFence};
    let app = fixture(&[
        Route::new("/context", Timeout::Normal, || {
            get(|_: Required<WorkspaceContext>| async {})
        })
        .public(),
        Route::new("/fence", Timeout::Normal, || {
            get(|_: Required<WriteFence>| async {})
        })
        .public(),
        Route::new("/stream", Timeout::Normal, || {
            get(|_: Required<StreamContext>| async {})
        })
        .public(),
        Route::new("/call", Timeout::Stream, || {
            get(|_: Required<Call>| async {})
        })
        .public(),
        Route::new("/service", Timeout::Normal, || {
            get(|State(state): State<AppState>| async move {
                state
                    .service::<String>()
                    .map(|_| StatusCode::OK)
                    .map_err(ApiError)
            })
        })
        .public(),
    ]);
    for path in ["/context", "/fence", "/stream", "/call", "/service"] {
        let response = send(
            &app,
            HttpRequest::get(path).body(Body::empty()).expect("request"),
        )
        .await;
        assert_eq!(response.status(), 503);
        assert_eq!(
            body(response).await,
            json!({"error":"服务暂时不可用，可能正在更新，请稍后重试"})
        );
    }
    let state = AppState::locked(CancellationToken::new())
        .with_service(String::from("one"))
        .with_service(2u32);
    assert_eq!(
        *state.clone().service::<String>().expect("configured"),
        "one"
    );
    assert_eq!(*state.service::<u32>().expect("other"), 2);
    assert!(matches!(
        state.service::<u64>(),
        Err(CoreError::MissingService)
    ));
}

#[tokio::test]
async fn cli_typed_json_distinguishes_invalid_fields_from_syntax() {
    #[derive(serde::Deserialize)]
    struct Input {
        count: u64,
    }
    let app = fixture(&[Route::new("/cli", Timeout::Normal, || {
        post(|v: LegacyJson<Input>| async move { v.value.count.to_string() })
    })
    .public()
    .errors(errors::cli)]);
    for (payload, data) in [
        ("{}", true),
        (r#"{"count":"x"}"#, true),
        (r#"{"count":"x","b":}"#, false),
        ("[]", false),
        ("{", false),
    ] {
        let response = send(
            &app,
            HttpRequest::post("/cli")
                .body(Body::from(payload))
                .expect("request"),
        )
        .await;
        assert_eq!(response.status(), 400);
        assert_eq!(
            body(response).await,
            if data {
                json!({"error":"参数不合法","code":"invalid"})
            } else {
                json!({"error":"请求失败，请稍后重试"})
            }
        );
    }
}

#[tokio::test]
async fn streaming_download_cancels_on_disconnect_and_bytes_keep_length() {
    use axum::body::HttpBody;
    let app = fixture(&[
        Route::new("/download", Timeout::Long, || {
            get(|Required(call): Required<Call>| async move {
                let mut response =
                    Body::from_stream(futures_util::stream::pending::<Result<String, io::Error>>())
                        .into_response();
                response.extensions_mut().insert(call);
                response
            })
        })
        .public(),
        Route::new("/fixed", Timeout::Normal, || get(|| async { "bytes" })).public(),
    ]);
    let mut response = send(
        &app,
        HttpRequest::get("/download")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    let call = response
        .extensions_mut()
        .remove::<Call>()
        .expect("operation");
    assert!(!call.cancel.is_cancelled());
    drop(response);
    assert!(call.cancel.is_cancelled());
    let response = send(
        &app,
        HttpRequest::get("/fixed")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(response.body().size_hint().exact(), Some(5));
    assert_eq!(response.headers()[header::CONTENT_LENGTH], "5");
}

#[tokio::test]
async fn bounded_stream_checks_length_first_and_reports_chunk_overflow() {
    use futures_util::{StreamExt, stream};
    async fn upload(input: BoundedBody) -> Result<StatusCode, ApiError> {
        let mut parts = input.into_stream()?;
        let mut length = 0;
        while let Some(chunk) = parts.next().await {
            length += chunk?.len();
        }
        assert_eq!(length, 4);
        Ok(StatusCode::NO_CONTENT)
    }
    let app = fixture(&[Route::new("/stream", Timeout::Upload, || post(upload))
        .body_limit(4)
        .public()
        .errors(errors::cli_attachment)]);
    let declared = HttpRequest::post("/stream")
        .header(header::CONTENT_LENGTH, "5")
        .body(unreadable())
        .expect("request");
    assert_eq!(send(&app, declared).await.status(), 413);
    for (last, status) in [("cd", 204), ("cde", 413)] {
        let data = Body::from_stream(stream::iter([Ok::<_, io::Error>("ab"), Ok(last)]));
        let response = send(
            &app,
            HttpRequest::post("/stream").body(data).expect("request"),
        )
        .await;
        assert_eq!(response.status(), status);
        if status == 413 {
            assert_eq!(
                body(response).await,
                json!({"error":"附件不能超过 8 MB","code":"too_large"})
            );
        }
    }
}

#[tokio::test]
async fn csrf_accepts_mixed_case_json_with_parameters() {
    let app = fixture(&[Route::new("/csrf", Timeout::Normal, || {
        post(|_: LegacyJson<Value>| async { StatusCode::NO_CONTENT })
    })
    .public()
    .csrf(Csrf::Json(""))]);
    for (mime, status) in [
        ("Application/JSON", 204),
        ("APPLICATION/json; charset=UTF-8", 204),
        ("text/plain", 403),
    ] {
        let req = HttpRequest::post("/csrf")
            .header(header::CONTENT_TYPE, mime)
            .body(Body::from("{}"))
            .expect("request");
        assert_eq!(send(&app, req).await.status(), status);
    }
}

#[tokio::test]
async fn interrupted_http1_download_never_sends_a_successful_chunk_terminator() {
    use futures_util::{StreamExt, stream};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let stop = CancellationToken::new();
    let app = router(
        &[&[Route::new("/download", Timeout::Long, || {
            get(|| async {
                Body::from_stream(
                    stream::once(async { Ok::<_, io::Error>("part") }).chain(stream::pending()),
                )
            })
        })
        .public()]],
        AppState::locked(stop.clone()),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let addr = listener.local_addr().expect("address");
    let server = tokio::spawn(serve(listener, app, stop.clone()));
    timeout(Duration::from_secs(5), async {
        let mut client = tokio::net::TcpStream::connect(addr).await.expect("client");
        client
            .write_all(b"GET /download HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .expect("request");
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"part\r\n") {
            let n = client.read_buf(&mut bytes).await.expect("first chunk");
            assert_ne!(n, 0);
        }
        assert!(
            String::from_utf8_lossy(&bytes)
                .to_lowercase()
                .contains("transfer-encoding: chunked")
        );
        stop.cancel();
        if let Err(error) = client.read_to_end(&mut bytes).await {
            assert!(matches!(
                error.kind(),
                io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
            ));
        }
        assert!(!bytes.ends_with(b"0\r\n\r\n"));
        server.await.expect("join").expect("drain");
    })
    .await
    .expect("bounded");
}
