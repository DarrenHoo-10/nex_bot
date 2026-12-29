use super::*;
use axum::{
    body::{Body, to_bytes},
    extract::{Request, WebSocketUpgrade},
    http::Method,
    response::Response,
    routing::get,
};
use core_wire::domains::identity::{ENVELOPE, SIGNATURE};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
use tower::ServiceExt;

#[derive(Default)]
struct Fixture {
    slow: Uuid,
    started: CancellationToken,
    release: CancellationToken,
    fail: Uuid,
    crash: Uuid,
    crash_epoch: u64,
    crash_now: CancellationToken,
}

impl Factory for Fixture {
    fn prepare(
        &self,
        entry: config::Entry,
        revoked: CancellationToken,
        shutdown: CancellationToken,
    ) -> BoxFuture<'_, Result<Application>> {
        Box::pin(async move {
            let wid = entry.wid;
            let stop = shutdown.clone();
            let router = Router::new()
                .route(
                    "/events",
                    get(|| async {
                        let stream = futures_util::stream::iter(["one", "two"].map(|data| {
                            Ok::<_, std::convert::Infallible>(
                                axum::response::sse::Event::default().data(data),
                            )
                        }));
                        axum::response::Sse::new(stream)
                    }),
                )
                .route(
                    "/ws",
                    get(move |ws: WebSocketUpgrade| async move {
                        ws.on_upgrade(move |mut socket| async move {
                            loop {
                                tokio::select! {
                                    () = stop.cancelled() => break,
                                    msg = socket.recv() => {
                                        let Some(Ok(msg)) = msg else { break };
                                        if socket.send(msg).await.is_err() { break; }
                                    }
                                }
                            }
                        })
                    }),
                )
                .fallback(move |req: Request| async move {
                    assert!(req.headers().contains_key(ENVELOPE));
                    let body = to_bytes(req.into_body(), 64).await.unwrap();
                    format!("{wid}:{}", String::from_utf8_lossy(&body))
                });
            let state = http::AppState::locked(shutdown)
                .with_service(entry)
                .with_service(revoked);
            Ok(Application {
                state: Arc::new(state),
                router,
            })
        })
    }

    fn run(&self, state: Arc<http::AppState>, server: Server) -> Server {
        let entry = *state.service::<config::Entry>().unwrap();
        let wid = entry.wid;
        let release = self.release.clone();
        let started = self.started.clone();
        let crash_now = self.crash_now.clone();
        let (slow, fail, crash, crash_epoch) = (self.slow, self.fail, self.crash, self.crash_epoch);
        Box::pin(async move {
            if wid == fail {
                return Err(io::Error::other("recovery failed"));
            }
            if wid == slow {
                started.cancel();
                release.cancelled().await;
            }
            let should_crash = wid == crash && (crash_epoch == 0 || entry.epoch == crash_epoch);
            tokio::select! {
                () = crash_now.cancelled(), if should_crash => Err(io::Error::other("lease lost")),
                result = server => result,
            }
        })
    }
}

fn key(n: u8) -> Key {
    Key::new(&[n; 32]).unwrap()
}
fn host(f: Arc<Fixture>) -> Arc<MultiWorkspaceHost> {
    MultiWorkspaceHost::new(f, key(1), key(2), key(3)).unwrap()
}
fn signed(key: &Key, wid: Uuid, epoch: u64, method: Method, path: &str) -> Request {
    let env = envelope(
        RouteTarget {
            target: Target::Workspace,
            wid,
        },
        epoch,
        Uuid::new_v4(),
        None,
        format!("{method} {path}"),
        path,
    )
    .unwrap();
    let (raw, sig) = key.sign(&env).unwrap().encode();
    Request::builder()
        .method(method)
        .uri(path)
        .header(ENVELOPE, raw)
        .header(SIGNATURE, sig)
        .body(Body::empty())
        .unwrap()
}

async fn change(h: &Arc<MultiWorkspaceHost>, wid: Uuid, epoch: u64, action: &str) -> StatusCode {
    let path = format!("/internal/admin/workspaces/{wid}/{action}");
    let req = signed(&h.admin, wid, epoch, Method::POST, &path);
    h.admin_router().oneshot(req).await.unwrap().status()
}

async fn request(h: &Arc<MultiWorkspaceHost>, wid: Uuid) -> Response {
    let mut req = signed(&h.incoming, wid, 1, Method::POST, "/data?q=1");
    *req.body_mut() = Body::from("payload");
    h.business_router().oneshot(req).await.unwrap()
}

async fn check(h: &Arc<MultiWorkspaceHost>, wid: Uuid) {
    let response = request(h, wid).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 128).await.unwrap();
    assert_eq!(body, format!("{wid}:payload"));
}

#[tokio::test]
async fn signed_dispatch_isolates_slots_and_rejects_tampering() {
    let h = host(Default::default());
    let [a, b] = [Uuid::new_v4(), Uuid::new_v4()];
    for wid in [a, b] {
        assert_eq!(change(&h, wid, 1, "activate").await, 200);
    }
    tokio::join!(check(&h, a), check(&h, b));
    assert_eq!(request(&h, Uuid::new_v4()).await.status(), 503);
    let sign = |wid| signed(&h.incoming, wid, 1, Method::GET, "/x");
    let mut swapped = sign(a);
    swapped
        .headers_mut()
        .insert(ENVELOPE, sign(b).headers()[ENVELOPE].clone());
    let mut duplicate = sign(a);
    duplicate
        .headers_mut()
        .append(SIGNATURE, sign(b).headers()[SIGNATURE].clone());
    let mut changed = sign(a);
    *changed.uri_mut() = "/x?q=1".parse().unwrap();
    let mut legacy = sign(a);
    let env = envelope(
        RouteTarget {
            target: Target::Legacy,
            wid: a,
        },
        1,
        Uuid::new_v4(),
        None,
        "GET /x".into(),
        "/x",
    )
    .unwrap();
    let (raw, sig) = h.incoming.sign(&env).unwrap().encode();
    legacy.headers_mut().insert(ENVELOPE, raw.parse().unwrap());
    legacy.headers_mut().insert(SIGNATURE, sig.parse().unwrap());
    for bad in [
        swapped,
        duplicate,
        changed,
        legacy,
        signed(&h.admin, a, 1, Method::GET, "/x"),
    ] {
        assert_eq!(
            h.business_router().oneshot(bad).await.unwrap().status(),
            401
        );
    }
    let stale = signed(&h.incoming, a, 2, Method::GET, "/x");
    assert_eq!(
        h.business_router().oneshot(stale).await.unwrap().status(),
        403
    );
    h.stop().await;
}

#[tokio::test]
async fn admin_is_separate_epoch_bound_and_replay_protected() {
    let h = host(Default::default());
    let a = Uuid::new_v4();
    let path = format!("/internal/admin/workspaces/{a}/activate");
    let post = |k: &Key| signed(k, a, 1, Method::POST, &path);
    assert_eq!(
        h.admin_router()
            .oneshot(post(&h.incoming))
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        h.business_router()
            .oneshot(post(&h.admin))
            .await
            .unwrap()
            .status(),
        401
    );
    let mut replay = post(&h.admin);
    let req = post(&h.admin);
    *replay.headers_mut() = req.headers().clone();
    assert_eq!(h.admin_router().oneshot(req).await.unwrap().status(), 200);
    assert_eq!(
        h.admin_router().oneshot(replay).await.unwrap().status(),
        401
    );
    assert_eq!(change(&h, a, 1, "activate").await, 200);
    assert_eq!(change(&h, a, 2, "activate").await, 409);
    assert_eq!(change(&h, a, 2, "deactivate").await, 409);
    let req = signed(
        &h.admin,
        Uuid::nil(),
        0,
        Method::GET,
        "/internal/admin/workspaces",
    );
    let response = h.admin_router().oneshot(req).await.unwrap();
    let body = to_bytes(response.into_body(), 512).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
        serde_json::json!({"workspaces":[{"wid":a,"epoch":1,"ready":true}]})
    );
    h.stop().await;
}

async fn socket(
    h: &MultiWorkspaceHost,
    addr: SocketAddr,
    wid: Uuid,
) -> tokio_tungstenite::WebSocketStream<tokio::net::TcpStream> {
    let mut req = format!("ws://{addr}/ws").into_client_request().unwrap();
    let proof = signed(&h.incoming, wid, 1, Method::GET, "/ws");
    req.headers_mut().extend(proof.headers().clone());
    let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    tokio_tungstenite::client_async(req, tcp).await.unwrap().0
}

#[tokio::test]
async fn hot_activation_preserves_live_sockets_and_deactivation_drains_only_b() {
    timeout(Duration::from_secs(10), async {
        let [a, b, c, d] = std::array::from_fn(|_| Uuid::new_v4());
        let fixture = Arc::new(Fixture {
            slow: c,
            fail: d,
            ..Default::default()
        });
        let h = host(fixture.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let service = tokio::spawn(transport::serve(
            listener,
            h.business_router(),
            h.shutdown.clone(),
        ));
        for wid in [a, b] {
            assert_eq!(change(&h, wid, 1, "activate").await, 200);
        }
        let mut first = socket(&h, addr, a).await;
        let mut second = socket(&h, addr, b).await;
        let mut events = h
            .business_router()
            .oneshot(signed(&h.incoming, a, 1, Method::GET, "/events"))
            .await
            .unwrap()
            .into_body()
            .into_data_stream();
        assert_eq!(events.next().await.unwrap().unwrap(), "data: one\n\n");
        let msg = Message::Text("live".into());
        let activation = change(&h, c, 1, "activate");
        let traffic = async {
            fixture.started.cancelled().await;
            assert_eq!(request(&h, c).await.status(), 503);
            tokio::join!(check(&h, a), check(&h, b));
            for ws in [&mut first, &mut second] {
                ws.send(msg.clone()).await.unwrap();
                assert_eq!(ws.next().await.unwrap().unwrap(), msg);
            }
            fixture.release.cancel();
        };
        let (status, ()) = tokio::join!(activation, traffic);
        assert_eq!(status, 200);
        check(&h, c).await;
        assert_eq!(events.next().await.unwrap().unwrap(), "data: two\n\n");
        drop(events);
        let state = h.slots.read().await[&b].state.clone();
        let revoked = state.service::<CancellationToken>().unwrap();
        let held = request(&h, b).await;
        let stop = change(&h, b, 1, "deactivate");
        let drain = async {
            state.shutdown.cancelled().await;
            assert_eq!(request(&h, b).await.status(), 503);
            assert!(!revoked.is_cancelled());
            tokio::join!(check(&h, a), check(&h, c));
            drop(held);
        };
        let (status, ()) = tokio::join!(stop, drain);
        assert_eq!(status, 200);
        assert!(revoked.is_cancelled());
        assert!(!matches!(second.next().await, Some(Ok(Message::Text(_)))));
        assert_eq!(change(&h, d, 1, "activate").await, 503);
        assert!(!h.slots.read().await.contains_key(&d));
        tokio::join!(check(&h, a), check(&h, c));
        first.send(msg.clone()).await.unwrap();
        assert_eq!(first.next().await.unwrap().unwrap(), msg);
        h.stop().await;
        service.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn supervisor_failure_closes_only_its_own_slot_and_root_drains_the_rest() {
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let fixture = Arc::new(Fixture {
        crash: b,
        crash_epoch: 1,
        ..Default::default()
    });
    let h = host(fixture.clone());
    for wid in [a, b] {
        assert_eq!(change(&h, wid, 1, "activate").await, 200);
    }
    let stopping = h.slots.read().await[&b].state.shutdown.clone();
    let other = h.slots.read().await[&a].state.shutdown.clone();
    fixture.crash_now.cancel();
    timeout(Duration::from_secs(3), stopping.cancelled())
        .await
        .unwrap();
    assert_eq!(request(&h, b).await.status(), 503);
    check(&h, a).await;
    assert!(!h.shutdown.is_cancelled());
    // Deactivating a crashed slot cleans up cleanly with 200.
    assert_eq!(change(&h, b, 1, "deactivate").await, 200);
    // Re-activating crashed epoch 1 and bumping straight to epoch 2 both recover on first try.
    assert_eq!(change(&h, b, 1, "activate").await, 200);
    let stopping2 = h.slots.read().await[&b].state.shutdown.clone();
    timeout(Duration::from_secs(3), stopping2.cancelled())
        .await
        .unwrap();
    assert_eq!(change(&h, b, 2, "activate").await, 200);
    let recovered = h
        .business_router()
        .oneshot(signed(&h.incoming, b, 2, Method::GET, "/ping"))
        .await
        .unwrap();
    assert_eq!(recovered.status(), 200);
    h.stop().await;
    assert!(other.is_cancelled());
    assert!(h.slots.read().await.is_empty());
}
