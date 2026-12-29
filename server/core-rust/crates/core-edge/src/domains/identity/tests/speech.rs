use super::*;
use crate::domains::dictation::{Gate, Proxy, Relay};
use axum::extract::ws::{Message as Frame, WebSocketUpgrade};
use core_domain::domains::dictation::{GLOBAL_LIMIT, Permits};
use core_wire::{
    domains::dictation::PATH,
    internal::{RouteEnvelope, RouteTarget, Target},
};
use futures_util::{SinkExt, StreamExt};
use std::time::Duration;
use tokio::time::timeout;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{Message, client::IntoClientRequest},
};

type ClientSocket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
struct Primary;
impl Proxy for Primary {
    fn origin_for(&self, host: &str) -> Option<String> {
        (host == "example.org").then(|| "https://example.org".into())
    }
    fn handshake<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a HeaderMap,
        _: &'a Call,
    ) -> Pending<'a, Box<dyn Relay>> {
        panic!("legacy dictation must never contact the primary")
    }
}
#[derive(Default)]
struct Node {
    opens: AtomicUsize,
    closed: AtomicUsize,
    restart: tokio::sync::Notify,
}
struct Harness {
    f: Fixture,
    node: Arc<Node>,
    addr: SocketAddr,
    pool: Permits,
    locator: Locator,
    stop: CancellationToken,
}
impl Harness {
    async fn new(db: &Database) -> Self {
        let node = Arc::new(Node::default());
        let peer = node.clone();
        let backend = Router::new().route(
            PATH,
            get(move |h: HeaderMap, upgrade: WebSocketUpgrade| {
                let peer = peer.clone();
                async move {
                    let proof = Proof::decode(
                        h[ENVELOPE].to_str().unwrap(),
                        h[SIGNATURE].to_str().unwrap(),
                    )
                    .unwrap();
                    let env: RouteEnvelope = serde_json::from_slice(proof.signed().raw).unwrap();
                    key(2)
                        .verify(
                            proof.signed(),
                            &env,
                            RouteTarget {
                                wid: env.wid,
                                target: Target::Legacy,
                            },
                            1,
                            PATH,
                        )
                        .unwrap();
                    assert_eq!(env.route, format!("GET {PATH}"));
                    assert_eq!(env.session_id.as_deref(), Some("old-session"));
                    assert_eq!(env.session_version, Some(1));
                    assert_eq!(h["host"], "example.org");
                    assert_eq!(h["authorization"], "Bearer old-session");
                    assert!(!h.contains_key("cookie") && !h.contains_key("x-test-private"));
                    peer.opens.fetch_add(1, SeqCst);
                    upgrade.on_upgrade(move |mut ws| async move {
                        ws.send(Frame::Text(env.wid.to_string().into()))
                            .await
                            .unwrap();
                        loop {
                            let frame = tokio::select! {
                                _=peer.restart.notified()=>break,
                                x=ws.recv()=>x,
                            };
                            match frame {
                                Some(Ok(Frame::Binary(data))) => {
                                    assert_eq!(data.as_ref(), [0, 2, 0, 4]);
                                    ws.send(Frame::Text(
                                        r#"{"type":"final","text":"你好"}"#.into(),
                                    ))
                                    .await
                                    .unwrap();
                                }
                                Some(Ok(Frame::Text(v))) if v == "flood" => {
                                    let payload = axum::body::Bytes::from(vec![4; 16384]);
                                    while ws.send(Frame::Binary(payload.clone())).await.is_ok() {}
                                    break;
                                }
                                Some(Ok(Frame::Text(v))) => {
                                    if ws.send(Frame::Text(v)).await.is_err() {
                                        break;
                                    }
                                }
                                _ => break,
                            }
                        }
                        peer.closed.fetch_add(1, SeqCst);
                    })
                }
            }),
        );
        let backend = backend
            .route(
                "/internal/legacy/refresh",
                post(|| async {
                    Json(Login {
                        token: "legacy-next".into(),
                        session_id: "old-session".into(),
                        expires_at: now() + MONTH,
                        core_id: "core".into(),
                        protocol: "native-v1".into(),
                        version: 1,
                        needs_nickname: false,
                    })
                }),
            )
            .route(
                "/internal/legacy/confirm",
                post(|| async { Json(json!({"ok":true})) }),
            );
        let mut f = fixture_with_receivers(db, Arc::new(Dependencies), Some(backend)).await;
        let locator = seed_old(&f, "old-session").await;
        let pool = Permits::default();
        let stop = CancellationToken::new();
        let state = f.g.clone().install(stop.clone()).0.with_service(Gate {
            permits: pool.clone(),
            proxy: Arc::new(Primary),
            account_workspaces: true,
        });
        let (listener, addr) = socket().await;
        f.servers.push(serve(listener, crate::router(state)));
        Self {
            f,
            node,
            addr,
            pool,
            locator,
            stop,
        }
    }
    fn request(&self, cookie: bool) -> axum::http::Request<()> {
        let mut r = format!("ws://{}{PATH}", self.addr)
            .into_client_request()
            .unwrap();
        let h = r.headers_mut();
        h.insert("host", "example.org".parse().unwrap());
        h.insert("x-test-private", "hidden".parse().unwrap());
        if cookie {
            h.insert("origin", "https://example.org".parse().unwrap());
            h.insert("cookie", "unrelated=1; nex=old-session".parse().unwrap());
        } else {
            h.insert("authorization", "Bearer old-session".parse().unwrap());
        }
        r
    }
    async fn open(&self, cookie: bool) -> ClientSocket {
        let (mut ws, _) = tokio_tungstenite::connect_async(self.request(cookie))
            .await
            .unwrap();
        assert_eq!(
            ws.next().await.unwrap().unwrap(),
            Message::text(self.locator.wid.to_string())
        );
        ws
    }
    async fn released(&self, count: usize) {
        timeout(Duration::from_secs(2), async {
            while self.node.closed.load(SeqCst) < count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let _all = self.f.g.network.node.limit_for_test().await;
            let _slots: Vec<_> = (0..GLOBAL_LIMIT)
                .map(|_| {
                    self.pool
                        .acquire(Uuid::new_v4(), "other", Uuid::new_v4(), 2)
                        .unwrap()
                })
                .collect();
        })
        .await
        .unwrap()
    }
}
async fn closed(ws: &mut ClientSocket) {
    timeout(Duration::from_secs(2), async {
        while let Some(Ok(frame)) = ws.next().await {
            assert!(!frame.is_text(), "unexpected stream event {frame:?}");
            if frame.is_close() {
                return;
            }
        }
    })
    .await
    .unwrap();
}
async fn unauthorized(ws: &mut ClientSocket) {
    assert_eq!(
        timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        Message::text(r#"{"type":"error","code":"unauthorized"}"#)
    );
    closed(ws).await;
}

#[tokio::test]
async fn signed_legacy_transcription_shares_global_quota_and_checks_origin() {
    isolated(|db| async move {
        let h = Harness::new(&db).await;
        let mut bad = h.request(true);
        bad.headers_mut().remove("origin");
        bad.headers_mut().remove("cookie");
        assert!(matches!(tokio_tungstenite::connect_async(bad).await,
            Err(tokio_tungstenite::tungstenite::Error::Http(r)) if r.status()==403));
        run(&h.f.public, req(PATH, "old-session", None), 404).await;
        let mut stock = h.request(false);
        stock
            .headers_mut()
            .insert("authorization", "Bearer stock_synthetic".parse().unwrap());
        assert!(matches!(tokio_tungstenite::connect_async(stock).await,
            Err(tokio_tungstenite::tungstenite::Error::Http(r)) if r.status()==403));
        let mut ws = h.open(true).await;
        let slots: Vec<_> = (1..GLOBAL_LIMIT)
            .map(|_| {
                h.pool
                    .acquire(Uuid::new_v4(), "primary", Uuid::new_v4(), 2)
                    .unwrap()
            })
            .collect();
        assert!(matches!(
            h.pool.acquire(Uuid::new_v4(), "primary", Uuid::new_v4(), 2),
            Err(CoreError::RateLimited)
        ));
        drop(slots);
        ws.send(Message::text("start")).await.unwrap();
        assert_eq!(ws.next().await.unwrap().unwrap(), Message::text("start"));
        ws.send(Message::binary(vec![0, 2, 0, 4])).await.unwrap();
        assert_eq!(
            ws.next().await.unwrap().unwrap(),
            Message::text(r#"{"type":"final","text":"你好"}"#)
        );
        drop(ws);
        h.released(1).await;
        assert_eq!(h.node.opens.load(SeqCst), 1);
    })
    .await
}

#[tokio::test]
async fn logout_and_account_deletion_close_both_speech_legs_without_node_delivery() {
    isolated(|db| async move {
        let h = Harness::new(&db).await;
        let mut ws = h.open(false).await;
        h.f.g.logout_local("old-session", &call()).await.unwrap();
        unauthorized(&mut ws).await;
        h.released(1).await;
    })
    .await;
    isolated(|db| async move {
        let h = Harness::new(&db).await;
        let mut ws = h.open(true).await;
        let mut tx = h.f.g.write(&call()).await.unwrap();
        tx.lock_owner().await.unwrap();
        tx.block_subject(&h.locator).await.unwrap();
        tx.tombstone(&h.locator).await.unwrap();
        h.f.g.protected_commit(tx).await.unwrap();
        unauthorized(&mut ws).await;
        h.released(1).await;
    })
    .await;
}

#[tokio::test]
async fn rotation_keeps_speaking_but_logout_of_the_new_token_is_immediate() {
    isolated(|db| async move {
        let h = Harness::new(&db).await;
        let mut ws = h.open(false).await;
        run(
            &h.f.public,
            req("/api/auth/refresh", "old-session", Some(json!({}))),
            200,
        )
        .await;
        assert!(alive(&h.f, "legacy-next").await);
        assert!(!alive(&h.f, "old-session").await);
        tokio::time::sleep(Duration::from_millis(5500)).await;
        ws.send(Message::text("continue")).await.unwrap();
        assert_eq!(ws.next().await.unwrap().unwrap(), Message::text("continue"));
        h.f.g.logout_local("legacy-next", &call()).await.unwrap();
        unauthorized(&mut ws).await;
        h.released(1).await;
    })
    .await
}

#[tokio::test]
async fn speech_expiry_sends_one_error_but_unavailable_storage_and_shutdown_do_not() {
    for expired in [true, false] {
        isolated(move |db| async move {
            let h = Harness::new(&db).await;
            let mut ws = h.open(false).await;
            if expired {
                let g = &h.f.g;
                let fence = g.ctx.claim(&g.store, &call()).await.unwrap();
                db.seed(
                    &g.store,
                    &g.ctx,
                    &fence,
                    &format!(
                        "UPDATE control.route SET expires_at=clock_timestamp()
                        WHERE wid=app.current_wid() AND kind='session' AND target_wid='{}'",
                        h.locator.wid
                    ),
                )
                .await;
            } else {
                let mut tx = h.f.g.write(&call()).await.unwrap();
                tx.start_identity_effect(
                    &Uuid::new_v4().to_string(),
                    "delete",
                    &h.locator.wid.to_string(),
                )
                .await
                .unwrap();
                tx.commit().await.unwrap();
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
            if expired {
                unauthorized(&mut ws).await;
            } else {
                closed(&mut ws).await;
            }
            h.released(1).await;
        })
        .await;
    }
    isolated(|db| async move {
        let h = Harness::new(&db).await;
        let mut ws = h.open(false).await;
        h.stop.cancel();
        closed(&mut ws).await;
        h.released(1).await;
    })
    .await;
}

#[tokio::test]
async fn unresponsive_node_cannot_hold_speech_quota_past_the_absolute_limit() {
    isolated(|db| async move {
        let h = Harness::new(&db).await;
        let mut ws = h.open(false).await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(331)).await;
        tokio::time::resume();
        closed(&mut ws).await;
        h.released(1).await;
    })
    .await;
}

#[tokio::test]
async fn node_restart_ends_speech_without_reconnect_and_releases_quota() {
    isolated(|db| async move {
        let h = Harness::new(&db).await;
        let mut ws = h.open(false).await;
        h.node.restart.notify_one();
        closed(&mut ws).await;
        h.released(1).await;
        assert_eq!(h.node.opens.load(SeqCst), 1);
        drop(h.open(false).await);
        h.released(2).await;
    })
    .await
}

#[tokio::test]
async fn blocked_speech_client_loses_its_permit_after_five_seconds() {
    isolated(|db| async move {
        let h = Harness::new(&db).await;
        let mut ws = h.open(false).await;
        let start = tokio::time::Instant::now();
        ws.send(Message::text("flood")).await.unwrap();
        timeout(Duration::from_secs(9), async {
            while h.node.closed.load(SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert!(start.elapsed() >= Duration::from_secs(5));
        h.released(1).await;
        drop(ws);
    })
    .await
}

#[cfg(feature = "local-compose")]
#[tokio::test]
async fn primary_logout_cancels_the_admitted_speech_before_delivery() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let active =
            f.g.read()
                .await
                .unwrap()
                .primary(Some(&hash("synthetic")), None)
                .await
                .unwrap()
                .unwrap();
        let ctx = auth::local(
            f.g.ctx.wid(),
            1,
            Uuid::new_v4(),
            Principal::User("local-owner".into()),
            Some(active.session.clone()),
            Default::default(),
            &call(),
        )
        .await
        .unwrap();
        let pool = Permits::default();
        let ticket = pool
            .acquire(ctx.wid(), &active.session.id, ctx.request_id(), 2)
            .unwrap();
        let request = req(PATH, "synthetic", None);
        let _subscription =
            f.g.primary_speech(&ctx, request.headers(), &pool)
                .await
                .unwrap();
        ticket.activate().unwrap();
        assert!(!ticket.cancelled.is_cancelled());
        // Rotating the credential preserves the session and the stream.
        // A subsequent logout protects the new digest, not the one admitted.
        let mut tx = f.g.write(&call()).await.unwrap();
        let next = hash("rotated-primary");
        tx.rotate(&active, &next, active.expires + 1).await.unwrap();
        f.g.commit_login(tx, &next).await.unwrap();
        assert!(!ticket.cancelled.is_cancelled());
        run(
            &f.public,
            req("/api/auth/logout", "rotated-primary", Some(json!({}))),
            200,
        )
        .await;
        assert!(ticket.cancelled.is_cancelled());
    })
    .await
}
