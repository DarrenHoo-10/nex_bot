use super::*;
use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::Request,
    response::IntoResponse,
};
use provider::{Completion, Task};
use std::{
    convert::Infallible,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use tokio::{net::TcpListener, sync::mpsc};

/// The answer switches to an RFC 1918 address immediately after the
/// initial lookup. Fail any unexpected in-probe lookup before a test can
/// accidentally connect to an actual LAN.
#[derive(Default)]
struct ChangedDns {
    lookups: AtomicUsize,
    finished: AtomicBool,
}
impl Resolve for ChangedDns {
    fn resolve(&self, name: Name) -> Resolving {
        assert_eq!(name.as_str(), "localhost");
        let ip = if self.lookups.fetch_add(1, Ordering::SeqCst) == 0 {
            [127, 0, 0, 1]
        } else {
            assert!(
                self.finished.load(Ordering::SeqCst),
                "unexpected DNS lookup during probe"
            );
            [10, 23, 45, 67]
        };
        Box::pin(async move {
            let addr = SocketAddr::from((ip, 0));
            Ok(Box::new(std::iter::once(addr)) as Addrs)
        })
    }
}

#[derive(Default)]
struct Calls {
    requests: AtomicUsize,
    sse: Mutex<Option<mpsc::UnboundedSender<Bytes>>>,
    expected_token: String,
}
pub(crate) struct Fixture {
    pub(crate) url: String,
    calls: Arc<Calls>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Fixture {
    pub(crate) async fn start(token: &str, other: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("loopback");
        let url = format!(
            "http://localhost:{}",
            listener.local_addr().expect("address").port()
        );
        let calls = Arc::new(Calls {
            expected_token: token.into(),
            ..Default::default()
        });
        let state = calls.clone();
        let other = other.to_owned();
        let app = Router::new().fallback(move |request: Request| {
            let state = state.clone();
            let other = other.clone();
            async move { serve(request, &state, &other).await }
        });
        let server =
            tokio::spawn(async move { axum::serve(listener, app).await.expect("fixture") });
        Self { url, calls, server }
    }
    pub(crate) fn count(&self) -> usize {
        self.calls.requests.load(Ordering::SeqCst)
    }
    async fn probe(&self, http: &dyn Transport, path: &str, mode: &str) -> Completion {
        let task = Task {
            provider: "mcp".into(),
            operation: "test".into(),
            now: 0,
            args: json!({"url":format!("{}{path}",self.url),"transport":mode,"credential":self.calls.expected_token}),
        };
        let config = Config {
            origin: self.url.clone(),
            allow_private: true,
            github: None,
            google: None,
        };
        provider::execute(http, &config, &task).await
    }
}

async fn serve(request: Request, calls: &Calls, other: &str) -> Response {
    calls.requests.fetch_add(1, Ordering::SeqCst);
    let expected =
        (!calls.expected_token.is_empty()).then(|| format!("Bearer {}", calls.expected_token));
    assert_eq!(
        request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok()),
        expected.as_deref()
    );
    let path = request.uri().path();
    if path == "/redirect" {
        return (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, "/unexpected")],
        )
            .into_response();
    }
    if request.method() == Method::GET {
        let (tx, rx) = mpsc::unbounded_channel();
        let endpoint = if path == "/cross" {
            format!("{other}/unexpected")
        } else {
            "/messages?session=fixture".to_owned()
        };
        tx.send(Bytes::from_static(b"event: end"))
            .expect("event type");
        tx.send(Bytes::from(format!("point\r\ndata: {endpoint}\r\n\r\n")))
            .expect("endpoint");
        *calls.sse.lock().expect("stream") = Some(tx);
        let stream = futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv()
                .await
                .map(|chunk| (Ok::<Bytes, Infallible>(chunk), rx))
        });
        return (
            [(header::CONTENT_TYPE, "text/event-stream")],
            Body::from_stream(stream),
        )
            .into_response();
    }
    if request.method() == Method::DELETE {
        assert_eq!(request.headers()["mcp-session-id"], "test-session");
        return StatusCode::NO_CONTENT.into_response();
    }
    let sse = path == "/messages";
    if sse {
        assert_eq!(request.uri().query(), Some("session=fixture"));
    }
    let (parts, body) = request.into_parts();
    let rpc: Value =
        serde_json::from_slice(&to_bytes(body, 8192).await.expect("body")).expect("rpc");
    if rpc["method"] != "initialize" {
        if !sse {
            assert_eq!(parts.headers["mcp-session-id"], "test-session");
        }
        assert_eq!(parts.headers["mcp-protocol-version"], "2025-06-18");
    }
    let result = match rpc["method"].as_str().expect("method") {
        "initialize" => json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}),
        "notifications/initialized" => return StatusCode::ACCEPTED.into_response(),
        "tools/list" if rpc["params"]["cursor"].is_null() => {
            json!({"tools":[{"name":"first","inputSchema":{"type":"object"}}],"nextCursor":"second-page"})
        }
        "tools/list" => {
            assert_eq!(rpc["params"]["cursor"], "second-page");
            json!({"tools":[{"name":"second","inputSchema":{"type":"object"}}]})
        }
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let reply = json!({"jsonrpc":"2.0","id":rpc["id"],"result":result});
    if sse {
        calls
            .sse
            .lock()
            .expect("stream")
            .as_ref()
            .expect("GET")
            .send(Bytes::from(format!("data: {reply}\n\n")))
            .expect("event");
        return StatusCode::ACCEPTED.into_response();
    }
    if rpc["method"] == "tools/list" {
        return (
            [(header::CONTENT_TYPE, "text/event-stream")],
            format!(": keepalive\n\nevent: message\ndata: {reply}\n\n"),
        )
            .into_response();
    }
    ([("mcp-session-id", "test-session")], axum::Json(reply)).into_response()
}

#[tokio::test]
async fn checked_dns_is_pinned_when_the_next_answer_changes() {
    for (mode, path, count) in [("http", "/mcp", 5), ("sse", "/sse", 5)] {
        let server = Fixture::start("fixture-key", "").await;
        let dns = Arc::new(ChangedDns::default());
        let http = Http::with_resolver(dns.clone());
        let Completion::Value(value) = server.probe(&http, path, mode).await else {
            panic!("probe failed: {mode}")
        };
        assert_eq!(value["tools"][1]["name"], "second");
        assert_eq!(server.count(), count);
        assert_eq!(dns.lookups.load(Ordering::SeqCst), 1);
        dns.finished.store(true, Ordering::SeqCst);
        let changed = http.resolve("localhost").await.expect("changed DNS");
        assert_eq!(changed, [IpAddr::from([10, 23, 45, 67])]);
        assert!(core_domain::domains::external_bots::net::checked_dns(changed).is_err());
    }
}
#[tokio::test]
async fn redirects_are_not_followed_even_on_the_same_origin() {
    for mode in ["http", "sse"] {
        let server = Fixture::start("fixture-key", "").await;
        assert!(matches!(
            server.probe(&Http::default(), "/redirect", mode).await,
            Completion::Failed(_)
        ));
        assert_eq!(server.count(), 1);
    }
}
#[tokio::test]
async fn sse_endpoint_cannot_change_origin_even_without_a_token() {
    let other = Fixture::start("", "").await;
    for token in ["", "fixture-key"] {
        let server = Fixture::start(token, &other.url).await;
        assert!(matches!(
            server.probe(&Http::default(), "/cross", "sse").await,
            Completion::Failed(_)
        ));
        assert_eq!(server.count(), 1);
        assert_eq!(other.count(), 0);
    }
}

/// Test-only destination substitution. Real request encoding, pinned DNS,
/// send, read limits and decoding run against a loopback listener.
pub(crate) struct Loopback(pub(crate) Url);
impl Transport for Loopback {
    fn request<'a>(&'a self, req: provider::Request) -> Pending<'a, provider::Reply> {
        Box::pin(async move {
            assert_eq!(self.0.host_str(), Some("localhost"));
            Http::default()
                .send_pinned(self.0.clone(), &[IpAddr::from([127, 0, 0, 1])], req)
                .await
        })
    }
    fn resolve<'a>(&'a self, host: &'a str) -> Pending<'a, Vec<IpAddr>> {
        assert_eq!(host, "localhost");
        Box::pin(async { Ok(vec![IpAddr::from([127, 0, 0, 1])]) })
    }
    fn mcp<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: provider::McpCredentials<'a>,
        _: Vec<IpAddr>,
    ) -> Pending<'a, Value> {
        // Deliberately omit before_send. The worker must reject the result.
        Box::pin(async { Ok(json!([])) })
    }
}

#[tokio::test]
async fn an_unpinned_name_cannot_fall_back_to_dns() {
    let remote = Fixture::start("", "").await;
    let mut checked = Url::parse(&remote.url).unwrap();
    checked.set_host(Some("approved.invalid")).unwrap();
    let http = Http::with_resolver(Arc::new(ChangedDns::default()));
    let client = http
        .pinned(&checked, &[IpAddr::from([127, 0, 0, 1])])
        .unwrap();
    let error = client
        .get(&remote.url)
        .send()
        .await
        .expect_err("unlisted host");
    assert!(matches!(network(error), CoreError::Invalid));
    assert_eq!(http.resolver.lookups.load(Ordering::SeqCst), 0);
    assert_eq!(remote.count(), 0);
}

#[tokio::test]
async fn pinned_client_does_not_reuse_idle_connections() {
    use axum::extract::ConnectInfo;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!(
        "http://localhost:{}/",
        listener.local_addr().unwrap().port()
    ))
    .unwrap();
    let app = Router::new().fallback(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move {
        peer.port().to_string()
    });
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap()
    });
    let client = Http::default()
        .pinned(&url, &[IpAddr::from([127, 0, 0, 1])])
        .unwrap();
    let peer = async || {
        let response = client.get(url.clone()).send().await.unwrap();
        body(response, 16).await.unwrap()
    };
    let first = peer().await;
    tokio::task::yield_now().await;
    assert_ne!(first, peer().await);
    server.abort();
}

#[tokio::test]
async fn mcp_stays_direct_pinned_while_fixed_oauth_hosts_use_proxy() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy = core_domain::outbound::ProxyConfig::from_parts(
        Some(&format!("http://{proxy_addr}")),
        Some(&format!("http://{proxy_addr}")),
        Some("direct.example.test"),
    );

    // 1. Custom MCP probe ignores HTTP_PROXY/HTTPS_PROXY and connects strictly direct + pinned.
    let server = Fixture::start("fixture-key", "").await;
    let dns = Arc::new(ChangedDns::default());
    let http = Http::with_proxy(dns.clone(), proxy.clone());
    let Completion::Value(value) = server.probe(&http, "/mcp", "http").await else {
        panic!("direct MCP probe should succeed without consulting proxy")
    };
    assert_eq!(value["tools"][1]["name"], "second");
    assert_eq!(dns.lookups.load(Ordering::SeqCst), 1);

    // 2. Dynamic vetted/pinned clients always enforce RejectDns and never fall back to proxy.
    let target = Url::parse("http://mcp.example.test/rpc").unwrap();
    assert!(http.pinned(&target, &[]).is_err());
    assert!(
        http.pinned(
            &Url::parse("http://93.184.216.34/rpc").unwrap(),
            &[IpAddr::from([1, 1, 1, 1])]
        )
        .is_err()
    );
    let direct_client = http
        .pinned(&target, &[IpAddr::from([127, 0, 0, 1])])
        .unwrap();
    let err = direct_client
        .get("http://other.example.test/rpc")
        .send()
        .await
        .expect_err("pinned client must reject unpinned hostname");
    assert!(matches!(network(err), CoreError::Invalid));

    // 3. Fixed first-party OAuth/API hosts (github.com/api.github.com/google) honor ProxyConfig.
    let api_url = Url::parse("https://api.github.com/user").unwrap();
    let proxy_cfg = http.proxy_config();
    let selected_proxy = proxy_cfg
        .proxy_for(&api_url)
        .expect("api.github.com should route via HTTPS_PROXY");
    assert_eq!(selected_proxy.port(), Some(proxy_addr.port()));

    let proxy_task = tokio::spawn(async move {
        let (mut stream, _) = proxy_listener.accept().await.unwrap();
        let mut buf = [0u8; 2048];
        let n = stream.read(&mut buf).await.unwrap();
        let req = String::from_utf8_lossy(&buf[..n]);
        assert!(
            req.starts_with("CONNECT api.github.com:443 HTTP/1.1"),
            "expected CONNECT tunnel for fixed GitHub API host, got: {req}"
        );
        stream
            .write_all(
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
    });
    let err = match http
        .exchange(provider::Request {
            method: "GET",
            url: api_url.to_string(),
            headers: json!({}),
            body: Value::Null,
            limit: 1024,
        })
        .await
    {
        Ok(_) => panic!("stub 502 proxy response should fail cleanly"),
        Err(err) => err,
    };
    assert!(matches!(err, CoreError::Invalid | CoreError::UnknownEffect));
    proxy_task.await.unwrap();
}
