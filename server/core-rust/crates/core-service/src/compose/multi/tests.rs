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
    fn provision(&self, _: config::Entry) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }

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
    // Re-crashing on a fresh fixture and bumping straight to epoch 2 recovers on first try.
    let fixture2 = Arc::new(Fixture {
        crash: b,
        crash_epoch: 1,
        ..Default::default()
    });
    let h2 = host(fixture2.clone());
    assert_eq!(change(&h2, b, 1, "activate").await, 200);
    let stopping2 = h2.slots.read().await[&b].state.shutdown.clone();
    fixture2.crash_now.cancel();
    timeout(Duration::from_secs(3), stopping2.cancelled())
        .await
        .unwrap();
    assert_eq!(change(&h2, b, 2, "activate").await, 200);
    let recovered = h2
        .business_router()
        .oneshot(signed(&h2.incoming, b, 2, Method::GET, "/ping"))
        .await
        .unwrap();
    assert_eq!(recovered.status(), 200);
    h2.stop().await;
    h.stop().await;
    assert!(other.is_cancelled());
    assert!(h.slots.read().await.is_empty());
}

fn make_private_dir(path: &std::path::Path) {
    std::fs::create_dir_all(path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}

fn write_private_file(path: &std::path::Path, content: &[u8]) {
    std::fs::write(path, content).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[test]
fn signup_directory_is_private_idempotent_and_never_rotates_keys() {
    let temp = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    let base = temp.join(format!("signup-{}", Uuid::new_v4()));
    make_private_dir(&base);
    let [a, b, cut] = std::array::from_fn(|_| Uuid::new_v4());
    let provision = |wid, cut_id, fresh| {
        config::provision_directory(
            &base,
            config::Entry { wid, epoch: 3 },
            cut_id,
            "workspace-core".into(),
            "https://bot.nexorai.com.cn",
            fresh,
        )
    };
    assert!(provision(a, cut, false).is_err());
    provision(a, cut, true).unwrap();
    let dir = base.join(a.to_string());
    let key_path = dir.join("workspace_key");
    let (original, _) = admission::key(&key_path).unwrap();
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("workspace.json")).unwrap()).unwrap();
    assert_eq!(manifest["shared_db"], true);
    assert_eq!(manifest["cut_id"], cut.to_string());
    assert_eq!(manifest["cut_epoch"], 3);
    assert!(core_domain::site::account::valid_workspace_key(
        manifest["forward_workspace_key"].as_str().unwrap()
    ));
    provision(a, cut, false).unwrap();
    assert!(provision(a, Uuid::new_v4(), true).is_err());
    assert!(original.same_as(&admission::key(&key_path).unwrap().0));
    provision(b, cut, true).unwrap();
    assert!(
        !original.same_as(
            &admission::key(&base.join(b.to_string()).join("workspace_key"))
                .unwrap()
                .0
        )
    );
    std::fs::remove_file(&key_path).unwrap();
    assert!(provision(a, cut, true).is_err());
    assert!(!key_path.exists());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(base.join(b.to_string()), base.join(cut.to_string())).unwrap();
        assert!(provision(cut, Uuid::new_v4(), true).is_err());
    }
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn signed_provision_retries_persistence_before_acknowledging_ready() {
    let base = std::fs::canonicalize(std::env::temp_dir())
        .unwrap()
        .join(format!("signup-state-{}", Uuid::new_v4()));
    make_private_dir(&base);
    let path = base.join("state.json");
    let h = MultiWorkspaceHost::new_with_state(
        Arc::new(Fixture::default()),
        key(1),
        key(2),
        key(3),
        Some(StateStore::new(path.clone(), vec![])),
    )
    .unwrap();
    let wid = Uuid::new_v4();
    let url = format!("/internal/admin/workspaces/{wid}/provision");
    let wrong = signed(&h.incoming, wid, 1, Method::POST, &url);
    assert_eq!(h.admin_router().oneshot(wrong).await.unwrap().status(), 401);
    let mut body = signed(&h.admin, wid, 1, Method::POST, &url);
    *body.body_mut() = Body::from("{}");
    assert_eq!(h.admin_router().oneshot(body).await.unwrap().status(), 400);
    assert!(h.slots.read().await.is_empty());
    make_private_dir(&path);
    assert_eq!(change(&h, wid, 1, "provision").await, 503);
    std::fs::remove_dir(&path).unwrap();
    assert_eq!(change(&h, wid, 1, "provision").await, 200);
    assert_eq!(change(&h, wid, 1, "provision").await, 200);
    assert_eq!(
        config::load_state_file(&path).unwrap(),
        vec![config::Entry { wid, epoch: 1 }]
    );
    assert_eq!(change(&h, wid, 2, "provision").await, 409);
    h.stop().await;
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn validate_shared_workspace_url_accepts_valid_and_rejects_unsafe_urls() {
    for good in [
        "postgres://nex_shared:secret@127.0.0.1:5432/nexbot_shared",
        "postgresql://nex_runtime:pw@[::1]:56435/shared_main",
        "postgres://shared_app:pw@127.0.0.1:5432/shared-db_01",
    ] {
        assert!(
            admission::validate_shared_workspace_url(good, false).is_ok(),
            "{good}"
        );
        assert!(
            admission::validate_shared_workspace_url(good, true).is_err(),
            "pg_env must reject {good}"
        );
    }
    for bad in [
        "postgres://nex_edge:secret@127.0.0.1:5432/nexbot_shared",
        "postgres://postgres:secret@127.0.0.1:5432/nexbot_shared",
        "postgres://ws_import:secret@127.0.0.1:5432/nexbot_shared",
        "postgres://ws_shadow:secret@127.0.0.1:5432/nexbot_shared",
        "postgres://ws_admin:secret@127.0.0.1:5432/nexbot_shared",
        "postgres://nex_shared:secret@192.0.2.1:5432/nexbot_shared",
        "postgres://nex_shared:secret@localhost:5432/nexbot_shared",
        "postgres://nex_shared:secret@127.0.0.1:0/nexbot_shared",
        "postgres://nex_shared:secret@127.0.0.1/nexbot_shared",
        "postgres://nex_shared:secret@127.0.0.1:5432/nexbot_shared?sslmode=disable",
        "postgres://nex_shared:secret@127.0.0.1:5432/nexbot_shared#frag",
        "postgres://nex_shared@127.0.0.1:5432/nexbot_shared",
        "postgres://:secret@127.0.0.1:5432/nexbot_shared",
        "http://nex_shared:secret@127.0.0.1:5432/nexbot_shared",
        "postgres://nex_shared:secret@127.0.0.1:5432/",
        "postgres://nex_shared:secret@127.0.0.1:5432/a/b",
        "postgres://nex_shared:secret@127.0.0.1:5432/nexbot_shared\n",
    ] {
        assert!(
            admission::validate_shared_workspace_url(bad, false).is_err(),
            "{bad}"
        );
    }
}

#[cfg(feature = "account-canary")]
#[test]
fn multi_settings_rejects_account_canary_build() {
    let temp = std::fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    let base = temp.join(format!("multi-canary-cfg-{}", Uuid::new_v4()));
    let workspaces = base.join("workspaces");
    make_private_dir(&base);
    make_private_dir(&workspaces);
    for (name, byte) in [
        ("g_to_w", 11u8),
        ("w_to_g", 12u8),
        ("bridge", 13u8),
        ("admin_key", 14u8),
    ] {
        write_private_file(&base.join(name), &[byte; 32]);
    }
    let cfg_path = base.join("multi.json");
    write_private_file(
        &cfg_path,
        serde_json::json!({
            "listen": "127.0.0.1:26201",
            "admin_listen": "127.0.0.1:26202",
            "edge_internal": "127.0.0.1:26203",
            "core_id": "public-core",
            "origin": "https://bot.nexorai.com.cn",
            "g_to_w": base.join("g_to_w"),
            "w_to_g": base.join("w_to_g"),
            "bridge": base.join("bridge"),
            "admin_key": base.join("admin_key"),
            "workspaces_dir": workspaces,
            "workspaces": [],
        })
        .to_string()
        .as_bytes(),
    );
    assert!(config::load(&cfg_path).is_err());
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(not(feature = "account-canary"))]
#[test]
fn multi_settings_parses_shared_pool_and_state_file_and_rejects_invalid_values() {
    let temp = std::fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    let base = temp.join(format!("multi-cfg-{}", Uuid::new_v4()));
    let workspaces = base.join("workspaces");
    make_private_dir(&base);
    make_private_dir(&workspaces);
    for (name, byte) in [
        ("g_to_w", 11u8),
        ("w_to_g", 12u8),
        ("bridge", 13u8),
        ("admin_key", 14u8),
    ] {
        write_private_file(&base.join(name), &[byte; 32]);
    }
    let shared_url = base.join("shared_database_url");
    write_private_file(
        &shared_url,
        b"postgres://nex_shared:secret@127.0.0.1:5432/nexbot_shared\n",
    );
    let state_file = base.join("state.json");
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    write_private_file(
        &state_file,
        serde_json::json!({"workspaces":[{"wid":a,"epoch":3},{"wid":b,"epoch":1}]})
            .to_string()
            .as_bytes(),
    );

    let cfg_path = base.join("multi.json");
    let base_cfg = || {
        serde_json::json!({
            "listen": "127.0.0.1:26201",
            "admin_listen": "127.0.0.1:26202",
            "edge_internal": "127.0.0.1:26203",
            "core_id": "public-core",
            "origin": "https://bot.nexorai.com.cn",
            "g_to_w": base.join("g_to_w"),
            "w_to_g": base.join("w_to_g"),
            "bridge": base.join("bridge"),
            "admin_key": base.join("admin_key"),
            "workspaces_dir": workspaces,
            "workspaces": [{"wid": a, "epoch": 1}],
        })
    };

    // Legacy config without new optional fields still loads.
    write_private_file(&cfg_path, base_cfg().to_string().as_bytes());
    let (legacy_cfg, _) = config::load(&cfg_path).unwrap();
    assert!(legacy_cfg.shared_database_url.is_none());
    assert!(legacy_cfg.shared_pool_max_connections.is_none());
    assert!(legacy_cfg.shared_pool_idle_timeout_secs.is_none());
    assert!(legacy_cfg.max_background_job_concurrency.is_none());
    assert!(legacy_cfg.state_file.is_none());

    // Valid shared pool + state_file merges higher epoch from state_file.
    let mut full = base_cfg();
    full["shared_database_url"] = serde_json::json!(shared_url);
    full["shared_pool_max_connections"] = serde_json::json!(16);
    full["shared_pool_idle_timeout_secs"] = serde_json::json!(120);
    full["max_background_job_concurrency"] = serde_json::json!(4);
    full["state_file"] = serde_json::json!(state_file);
    write_private_file(&cfg_path, full.to_string().as_bytes());
    let (parsed, _) = config::load(&cfg_path).unwrap();
    assert_eq!(
        parsed.shared_database_url.as_deref(),
        Some(shared_url.as_path())
    );
    assert_eq!(parsed.shared_pool_max_connections, Some(16));
    assert_eq!(parsed.shared_pool_idle_timeout_secs, Some(120));
    assert_eq!(parsed.max_background_job_concurrency, Some(4));
    assert_eq!(parsed.state_file.as_deref(), Some(state_file.as_path()));
    assert_eq!(
        parsed.workspaces,
        vec![
            config::Entry { wid: a, epoch: 3 },
            config::Entry { wid: b, epoch: 1 },
        ]
    );

    // Reject out-of-range pool settings and unknown fields.
    for (field, bad) in [
        ("shared_pool_max_connections", serde_json::json!(0)),
        ("shared_pool_max_connections", serde_json::json!(65)),
        ("shared_pool_idle_timeout_secs", serde_json::json!(0)),
        ("shared_pool_idle_timeout_secs", serde_json::json!(3601)),
        ("max_background_job_concurrency", serde_json::json!(0)),
        ("max_background_job_concurrency", serde_json::json!(65)),
        ("unexpected_field", serde_json::json!(true)),
    ] {
        let mut invalid = full.clone();
        invalid[field] = bad;
        write_private_file(&cfg_path, invalid.to_string().as_bytes());
        assert!(config::load(&cfg_path).is_err(), "{field}");
    }

    // Reject unsafe shared_database_url content.
    let bad_url = base.join("bad_shared_url");
    write_private_file(
        &bad_url,
        b"postgres://nex_edge:secret@127.0.0.1:5432/nexbot_shared\n",
    );
    let mut invalid = full.clone();
    invalid["shared_database_url"] = serde_json::json!(bad_url);
    write_private_file(&cfg_path, invalid.to_string().as_bytes());
    assert!(config::load(&cfg_path).is_err());

    // Reject malformed state_file entry (epoch == 0).
    let bad_state = base.join("bad_state.json");
    write_private_file(
        &bad_state,
        serde_json::json!({"workspaces":[{"wid":a,"epoch":0}]})
            .to_string()
            .as_bytes(),
    );
    let mut invalid = full;
    invalid["state_file"] = serde_json::json!(bad_state);
    write_private_file(&cfg_path, invalid.to_string().as_bytes());
    assert!(config::load(&cfg_path).is_err());

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn state_file_persists_hot_activations_merges_higher_epoch_and_removes_on_deactivate() {
    let temp = std::fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    let base = temp.join(format!("multi-state-{}", Uuid::new_v4()));
    make_private_dir(&base);
    let state_file = base.join("state.json");
    assert!(config::load_state_file(&state_file).unwrap().is_empty());

    let [a, b, c] = std::array::from_fn(|_| Uuid::new_v4());
    let h1 = MultiWorkspaceHost::new_with_state(
        Arc::new(Fixture::default()),
        key(1),
        key(2),
        key(3),
        Some(StateStore::new(state_file.clone(), Vec::new())),
    )
    .unwrap();
    assert_eq!(change(&h1, a, 1, "activate").await, 200);
    assert_eq!(change(&h1, b, 2, "activate").await, 200);

    let persisted = config::load_state_file(&state_file).unwrap();
    assert_eq!(persisted.len(), 2);
    assert!(persisted.contains(&config::Entry { wid: a, epoch: 1 }));
    assert!(persisted.contains(&config::Entry { wid: b, epoch: 2 }));
    // Ensure atomic write leaves no temporary files behind.
    let leftovers: Vec<_> = std::fs::read_dir(&base)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(leftovers.is_empty());

    // Shutdown preserves state_file for restart recovery.
    h1.stop().await;
    let after_stop = config::load_state_file(&state_file).unwrap();
    assert_eq!(after_stop, persisted);

    // Restart merge picks the larger epoch per wid from either source.
    let merged_cfg_higher = config::merge_workspaces(
        &[
            config::Entry { wid: a, epoch: 3 },
            config::Entry { wid: c, epoch: 1 },
        ],
        &after_stop,
    );
    assert_eq!(
        merged_cfg_higher,
        vec![
            config::Entry { wid: a, epoch: 3 },
            config::Entry { wid: c, epoch: 1 },
            config::Entry { wid: b, epoch: 2 },
        ]
    );
    let merged_state_higher = config::merge_workspaces(
        &[
            config::Entry { wid: b, epoch: 1 },
            config::Entry { wid: c, epoch: 1 },
        ],
        &after_stop,
    );
    assert_eq!(
        merged_state_higher,
        vec![
            config::Entry { wid: b, epoch: 2 },
            config::Entry { wid: c, epoch: 1 },
            config::Entry { wid: a, epoch: 1 },
        ]
    );

    // Second host boots with persisted state, activates merged entries, then deactivates `b`.
    let h2 = MultiWorkspaceHost::new_with_state(
        Arc::new(Fixture::default()),
        key(1),
        key(2),
        key(3),
        Some(StateStore::new(state_file.clone(), after_stop)),
    )
    .unwrap();
    for entry in merged_cfg_higher {
        assert_eq!(h2.activate(entry).await, Ok(()));
    }
    assert_eq!(change(&h2, b, 2, "deactivate").await, 200);
    let final_persisted = config::load_state_file(&state_file).unwrap();
    assert_eq!(final_persisted.len(), 2);
    assert!(final_persisted.contains(&config::Entry { wid: a, epoch: 3 }));
    assert!(final_persisted.contains(&config::Entry { wid: c, epoch: 1 }));
    assert!(!final_persisted.iter().any(|e| e.wid == b));
    h2.stop().await;

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn startup_retries_transient_failures_skips_permanent_and_respects_deactivate() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FlakyFactory {
        prepare_busy: Uuid,
        prepare_busy_attempts: AtomicUsize,
        run_occupied: Uuid,
        run_occupied_attempts: AtomicUsize,
        permanent_invalid: Uuid,
        permanent_attempts: AtomicUsize,
        deactivated_target: Uuid,
        deactivated_attempts: AtomicUsize,
        first_round_done: CancellationToken,
    }

    impl Factory for FlakyFactory {
        fn prepare(
            &self,
            entry: config::Entry,
            revoked: CancellationToken,
            shutdown: CancellationToken,
        ) -> BoxFuture<'_, Result<Application>> {
            let wid = entry.wid;
            Box::pin(async move {
                if wid == self.prepare_busy {
                    let n = self.prepare_busy_attempts.fetch_add(1, Ordering::SeqCst) + 1;
                    if n <= 2 {
                        return Err(CoreError::Busy);
                    }
                } else if wid == self.permanent_invalid {
                    self.permanent_attempts.fetch_add(1, Ordering::SeqCst);
                    return Err(CoreError::Invalid);
                }
                let state = http::AppState::locked(shutdown)
                    .with_service(entry)
                    .with_service(revoked);
                let router = Router::new().fallback(move || async move { format!("{wid}:ok") });
                Ok(Application {
                    state: Arc::new(state),
                    router,
                })
            })
        }

        fn run(&self, state: Arc<http::AppState>, server: Server) -> Server {
            let wid = state.service::<config::Entry>().unwrap().wid;
            let run_occupied = self.run_occupied;
            let deactivated_target = self.deactivated_target;
            let fail_occupied = wid == run_occupied
                && self.run_occupied_attempts.fetch_add(1, Ordering::SeqCst) == 0;
            let fail_deactivated = if wid == deactivated_target {
                let n = self.deactivated_attempts.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    self.first_round_done.cancel();
                }
                n == 0
            } else {
                false
            };
            Box::pin(async move {
                if fail_occupied || fail_deactivated {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "workspace lease unavailable",
                    ));
                }
                server.await
            })
        }
    }

    let [a, b, c, d] = std::array::from_fn(|_| Uuid::new_v4());
    let factory = Arc::new(FlakyFactory {
        prepare_busy: a,
        prepare_busy_attempts: AtomicUsize::new(0),
        run_occupied: b,
        run_occupied_attempts: AtomicUsize::new(0),
        permanent_invalid: c,
        permanent_attempts: AtomicUsize::new(0),
        deactivated_target: d,
        deactivated_attempts: AtomicUsize::new(0),
        first_round_done: CancellationToken::new(),
    });
    let h = MultiWorkspaceHost::new(factory.clone(), key(1), key(2), key(3)).unwrap();
    let entries = [a, b, c, d]
        .into_iter()
        .map(|wid| config::Entry { wid, epoch: 1 })
        .collect();

    let h_admin = h.clone();
    let first_round = factory.first_round_done.clone();
    let admin_deactivate = async move {
        first_round.cancelled().await;
        assert_eq!(change(&h_admin, d, 1, "deactivate").await, 200);
    };
    let startup = activate_startup(
        &h,
        entries,
        Duration::from_millis(25),
        Duration::from_millis(50),
        Duration::from_secs(2),
    );
    tokio::join!(startup, admin_deactivate);

    assert_eq!(request(&h, a).await.status(), StatusCode::OK);
    assert_eq!(request(&h, b).await.status(), StatusCode::OK);
    assert_eq!(
        request(&h, c).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        request(&h, d).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(factory.prepare_busy_attempts.load(Ordering::SeqCst), 3);
    assert_eq!(factory.run_occupied_attempts.load(Ordering::SeqCst), 2);
    // Permanent config errors are never retried.
    assert_eq!(factory.permanent_attempts.load(Ordering::SeqCst), 1);
    // Admin-deactivated workspace is never resurrected by startup retries.
    assert_eq!(factory.deactivated_attempts.load(Ordering::SeqCst), 1);

    h.stop().await;
}
