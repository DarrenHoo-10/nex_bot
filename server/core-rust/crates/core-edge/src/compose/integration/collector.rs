//! Isolated device socket, real G/W authorization and a loopback TokenDance peer.
use super::*;
use core_service::domains::cli_environment::stats::Client;
use futures_util::{SinkExt, StreamExt};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message};

type Device = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

pub(super) async fn request(socket: &mut Device) -> Value {
    // An untrusted frame cannot select another device label or owner.
    let frame = json!({"type":"collector.bootstrap","deviceLabel":"other","subject":"other"});
    socket.send(Message::text(frame.to_string())).await.unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        while let Some(Ok(frame)) = socket.next().await {
            if frame.is_text() {
                let value: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                if value["type"] == "collector.bootstrap.result" {
                    return value;
                }
            }
        }
        panic!("missing bootstrap reply");
    })
    .await
    .unwrap()
}

pub(super) async fn counts(db: &Database, wid: Uuid) -> (i64, i64, i64, i64) {
    sqlx::query_as(
        "SELECT count(*), count(*) FILTER(WHERE state='sent'), count(*) FILTER(WHERE state='unknown'),
            count(*) FILTER(WHERE to_jsonb(o)::text LIKE '%synthetic-private%')
         FROM app.outbox o WHERE wid=$1 AND kind='device.collector'"
    ).bind(wid).fetch_one(&db.admin).await.unwrap()
}

async fn stats_response(headers: HeaderMap, uri: axum::http::Uri) -> Json<Value> {
    assert_eq!(headers["x-nex-user-id"], "one");
    assert_eq!(headers["x-nex-signature"].len(), 64);
    let endpoint = uri.path().strip_prefix("/td/api/internal/nex/").unwrap();
    Json(match endpoint {
        "summary" => json!({"metrics":{"tokenTotal":42}}),
        "calendar" => json!({"days":[]}),
        "hourly-distribution" => json!({"hours":[]}),
        "filter-options" => json!({"agents":["codex"]}),
        "trends/tokens" => json!({"points":[]}),
        "breakdowns/models" => json!({"items":[{"key":"example-model"}]}),
        "breakdowns/agents" => json!({"items":[]}),
        "skills" => json!({"items":[{"name":"example-skill","useCount":4}]}),
        "devices" => json!({"devices":[]}),
        "activity" => json!({"items":[{"agentId":"codex","tokenTotal":42}]}),
        "quotas" => {
            json!({"devices":[{"installationId":"sample","agents":[{"harnessId":"codex","status":"unavailable"}]}]})
        }
        _ => panic!("unexpected stats endpoint"),
    })
}

// Use the same injected peer as collector.bootstrap. No process environment
// or external service should affect the result of a workspace stats request.
pub(super) async fn check_dashboard(
    client: &reqwest::Client,
    origin: &str,
    token: &str,
    enabled: bool,
) {
    let base = format!("{origin}/api/cli-agents/stats");
    assert_eq!(
        client
            .get(format!("{base}/overview"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    for (tab, field, expected) in [
        ("overview", "/summary/totalTokens", json!(42)),
        ("models", "/models/0/key", json!("example-model")),
        ("skills", "/items/0/useCount", json!(4)),
        ("activity", "/items/0/agentId", json!("codex")),
        ("quotas", "/devices/0/installationId", json!("sample")),
    ] {
        let page = client
            .get(format!("{base}/{tab}?range=today"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(page["configured"], enabled, "{tab}");
        assert!(page.get("error").is_none(), "{tab}");
        if enabled {
            assert_eq!(page.pointer(field), Some(&expected), "{tab}");
        } else {
            assert!(page.pointer(field).is_none(), "{tab}");
        }
    }
}

pub(super) struct Probe {
    addr: SocketAddr,
    returned: Arc<AtomicUsize>,
    waiting: Arc<Notify>,
    release: Arc<Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Probe {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Probe {
    pub(super) async fn start() -> Self {
        let (listener, addr) = socket().await;
        let returned = Arc::new(AtomicUsize::new(0));
        let waiting = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let count = returned.clone();
        let entered = waiting.clone();
        let resume = release.clone();
        let handler = move |headers: HeaderMap, body: String| {
            let count = count.clone();
            let entered = entered.clone();
            let resume = resume.clone();
            async move {
                use core_domain::domains::identity::hex;
                assert_eq!(headers["x-nex-user-id"], "one");
                assert_eq!(
                    headers["host"],
                    format!("collector.invalid:{}", addr.port())
                );
                assert_eq!(body, json!({"deviceLabel":"synthetic"}).to_string());
                let stamp = headers["x-nex-timestamp"].to_str().unwrap();
                let data = format!(
                    "POST\n/api/internal/nex/collector-bootstrap\n{stamp}\none\n{}",
                    hex(&sha(body.as_bytes()))
                );
                let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, b"isolated-test");
                let signature = hex(ring::hmac::sign(&key, data.as_bytes()).as_ref());
                assert!(headers["x-nex-signature"] == signature);
                if count.load(Ordering::SeqCst) == 1 {
                    entered.notify_one();
                    resume.notified().await;
                }
                count.fetch_add(1, Ordering::SeqCst);
                Json(json!({
                    "userId":"provider-id",
                    "sessionToken":"synthetic-private-session",
                    "grantToken":"synthetic-private-grant",
                    "expiresAt":"2099-01-01T00:00:00Z",
                    "extra":"must-not-forward"
                }))
            }
        };
        let service = Router::new()
            .route("/td/api/internal/nex/collector-bootstrap", post(handler))
            .route("/td/api/internal/nex/{*endpoint}", get(stats_response));
        let task = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
        Self {
            addr,
            returned,
            waiting,
            release,
            task,
        }
    }

    pub(super) fn client(&self) -> Client {
        Client::new(
            &format!("http://collector.invalid:{}/td", self.addr.port()),
            zeroize::Zeroizing::new("isolated-test".into()),
            "127.0.0.1",
        )
        .unwrap()
        .with_public_base("https://public.invalid/td/")
        .unwrap()
    }

    pub(super) async fn check(&self, socket: &mut Device, db: &Database, wid: Uuid, token: &str) {
        let issued = request(socket).await;
        assert_eq!(issued["ok"], true);
        assert!(
            issued["payload"]
                == json!({
                    "apiBaseUrl":"https://public.invalid/td",
                    "sessionBearer":"synthetic-private-session",
                    "deviceGrantToken":"synthetic-private-grant",
                    "expiresAt":"2099-01-01T00:00:00Z",
                    "bindingStatusVersion":1
                })
        );
        assert_eq!(counts(db, wid).await, (1, 1, 0, 0));
        let replace = async {
            tokio::time::timeout(Duration::from_secs(8), self.waiting.notified())
                .await
                .unwrap();
            let (ctx, _) = core_store::test_support::workspace(wid, 1);
            let fence = ctx.claim(&db.other, &call()).await.unwrap();
            let next = db
                .other
                .read(&ctx)
                .await
                .unwrap()
                .device_token(token)
                .await
                .unwrap();
            let mut tx = db.other.write(&ctx, &fence).await.unwrap();
            tx.attach_device(&next).await.unwrap();
            tx.commit().await.unwrap();
            db.other
                .read(&ctx)
                .await
                .unwrap()
                .check_device_connection(&next)
                .await
                .unwrap();
            self.release.notify_one();
        };
        let (stale, ()) = tokio::join!(request(socket), replace);
        assert_eq!(stale["error"], "bootstrap_failed");
        assert!(stale.get("payload").is_none());
        assert_eq!(self.returned.load(Ordering::SeqCst), 2);
        assert_eq!(counts(db, wid).await, (2, 1, 1, 0));
    }
}

#[tokio::test]
async fn signed_collector_uses_bound_device_and_drops_stale_responses() {
    isolated(|db| scenario(db, End::Collector)).await;
}
