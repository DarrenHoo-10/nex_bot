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
        let http = Http(dns.clone());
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
