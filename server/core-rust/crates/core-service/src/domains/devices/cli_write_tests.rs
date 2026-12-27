use super::*;
use futures_util::{Sink, poll};
use tokio::io::{AsyncReadExt, DuplexStream, duplex};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Error, protocol::Role},
};

struct TestCli;
impl Cli for TestCli {
    fn online(&self, _: &str, _: Uuid, _: Option<&Value>, _: Option<Uuid>) {}
    fn message(&self, _: &str, _: Uuid, _: Option<Value>, _: Option<&[u8]>) -> Result<()> {
        Ok(())
    }
    fn offline(&self, _: &str, _: Uuid) {}
    fn synced(&self, _: &str, _: Uuid) {}
}

#[tokio::test]
async fn confirmed_and_legacy_frames_use_the_bound_dcp_socket_in_order() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let pair = tx
            .pair_device(&owner(), "test", None, "linux", None, &[])
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let device = &pair.device_id;
        let app = device_app_with_ports(&store, &ctx, device, None, Some(Arc::new(TestCli)));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let server = tokio::spawn(http::serve(
            listener,
            http::router(&[ROUTES], app.clone()),
            stop.clone(),
        ));
        let g = app.service::<Gateway>().unwrap();
        let mut node = open_device(addr, &pair.token).await;
        let mut v = hello();
        v["cliAgents"] = json!({"version":1,"engines":["pi"],
            "terminal":{"name":"herdr-core","version":"1","ready":true}});
        node.send(Wire::text(v.to_string())).await.unwrap();
        assert_eq!(json_frame(&mut node).await["type"], "bound");
        let socket = g.connection(device).unwrap().link.socket;
        let first = json!({"type":"cli.reply","id":"first"});
        let second = json!({"type":"cli.reply","id":"confirmed"});
        g.cli_send(device, socket, message(first.clone())).unwrap();
        g.cli_send_confirmed(device, socket, message(second.clone()))
            .await
            .unwrap();
        assert_eq!(json_frame(&mut node).await, first);
        assert_eq!(json_frame(&mut node).await, second);
        drop(node);
        stop.cancel();
        server.await.unwrap().unwrap();
    }
    isolated(run).await
}

fn channel() -> (Arc<Connection>, mpsc::Receiver<cli_write::Frame>) {
    let (mut c, _) = connection(Link {
        device: "dev".into(),
        credential: "cred".into(),
        generation: 1,
        socket: Uuid::new_v4(),
        phone: false,
        session: None,
    });
    let (tx, rx) = mpsc::channel(2);
    Arc::get_mut(&mut c).unwrap().cli_data = tx;
    c.live.lock().unwrap().cli = true;
    (c, rx)
}

fn setup() -> (Gateway, Arc<Connection>, mpsc::Receiver<cli_write::Frame>) {
    let (c, rx) = channel();
    let s = Arc::new(Fixture {
        ctx: workspace(Uuid::new_v4(), 1).0,
        device: c.link.device.clone(),
        count: AtomicUsize::new(0),
    });
    let g = fixture_gateway(s, None, Some(Arc::new(TestCli)));
    g.links
        .lock()
        .unwrap()
        .insert(c.link.device.clone(), c.clone());
    (g, c, rx)
}

// A real WebSocket flush fills this tiny transport deterministically, without
// depending on the platform TCP send buffer or scheduling a slow reader.
async fn websocket() -> (impl Sink<Message> + Unpin, DuplexStream) {
    let (transport, peer) = duplex(64);
    let server = WebSocketStream::from_raw_socket(transport, Role::Server, None).await;
    let sink = server.with(|frame: Message| {
        let Message::Binary(bytes) = frame else {
            panic!("expected binary frame")
        };
        std::future::ready(Ok::<_, Error>(Wire::Binary(bytes)))
    });
    (sink, peer)
}

fn large() -> Message {
    Message::Binary(Bytes::from(vec![7; 4096]))
}

#[tokio::test(start_paused = true)]
async fn queued_close_eof_replacement_and_shutdown_are_definitely_unsent() {
    for mode in ["close", "eof", "replace", "shutdown"] {
        let (g, c, mut rx) = setup();
        let mut waiting = Box::pin(g.cli_send_confirmed("dev", c.link.socket, large()));
        assert!(poll!(&mut waiting).is_pending());
        let (mut sink, mut peer) = websocket().await;
        match mode {
            "close" => assert!(g.close_socket("dev", c.link.socket)),
            "eof" => c.cli_eof.cancel(),
            "replace" => {
                g.links.lock().unwrap().insert("dev".into(), channel().0);
            }
            _ => c.shutdown.cancel(),
        }
        if mode == "replace" {
            // Even in the short window before old.stop.cancel(), a map
            // change alone must prevent a queued write on the old socket.
            assert!(!g.write_cli(&c, rx.recv().await.unwrap(), &mut sink).await);
            assert_eq!(waiting.await, Err(CoreError::Forbidden));
        } else {
            // The caller can finish before the writer drains its queue.
            let error = if mode == "shutdown" {
                CoreError::StaleFence
            } else {
                CoreError::Forbidden
            };
            assert_eq!(poll!(&mut waiting), std::task::Poll::Ready(Err(error)));
            assert!(!g.write_cli(&c, rx.recv().await.unwrap(), &mut sink).await);
        }
        drop(sink);
        assert_eq!(
            peer.read_u8().await.unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
    }
}

#[tokio::test(start_paused = true)]
async fn expired_or_withdrawn_frames_never_reach_the_sink_or_block_later_frames() {
    let (g, c, mut rx) = setup();
    let socket = c.link.socket;
    let mut expired = Box::pin(g.cli_send_confirmed("dev", socket, large()));
    let mut withdrawn = Box::pin(g.cli_send_confirmed("dev", socket, large()));
    assert!(poll!(&mut withdrawn).is_pending());
    assert!(poll!(&mut expired).is_pending());
    assert_eq!(
        g.cli_send_confirmed("dev", socket, large()).await,
        Err(CoreError::Busy)
    );
    drop(withdrawn);
    let (mut sink, peer) = websocket().await;
    // The first item is withdrawn while both deadlines are still live.
    assert!(g.write_cli(&c, rx.recv().await.unwrap(), &mut sink).await);
    assert!(poll!(&mut expired).is_pending());
    assert_eq!(expired.await, Err(CoreError::Timeout));
    assert!(g.write_cli(&c, rx.recv().await.unwrap(), &mut sink).await);
    let next = Bytes::from_static(b"next");
    g.cli_send("dev", socket, Message::Binary(next.clone()))
        .unwrap();
    assert!(g.write_cli(&c, rx.recv().await.unwrap(), &mut sink).await);
    let mut client = WebSocketStream::from_raw_socket(peer, Role::Client, None).await;
    assert_eq!(client.next().await.unwrap().unwrap(), Wire::Binary(next));
}

#[tokio::test(start_paused = true)]
async fn only_a_full_flush_on_the_current_socket_confirms_the_frame() {
    for replace in [false, true] {
        let (g, c, mut rx) = setup();
        let (mut sink, peer) = websocket().await;
        let mut client = WebSocketStream::from_raw_socket(peer, Role::Client, None).await;
        let mut waiting = Box::pin(g.cli_send_confirmed("dev", c.link.socket, large()));
        assert!(poll!(&mut waiting).is_pending());
        let item = rx.recv().await.unwrap();
        assert!(poll!(&mut waiting).is_pending());
        let mut write = Box::pin(g.write_cli(&c, item, &mut sink));
        assert!(poll!(&mut write).is_pending());
        assert!(poll!(&mut waiting).is_pending());
        if replace {
            // Between the map swap and cancellation of the old socket.
            g.links.lock().unwrap().insert("dev".into(), channel().0);
        }
        let (alive, frame) = tokio::join!(write, client.next());
        assert_eq!(
            frame.unwrap().unwrap(),
            Wire::Binary(Bytes::from(vec![7; 4096]))
        );
        assert_eq!(alive, !replace);
        if alive {
            // A slow confirmation consumer must not hold up another frame.
            let next = Bytes::from_static(b"later");
            g.cli_send("dev", c.link.socket, Message::Binary(next.clone()))
                .unwrap();
            assert!(g.write_cli(&c, rx.recv().await.unwrap(), &mut sink).await);
            assert_eq!(client.next().await.unwrap().unwrap(), Wire::Binary(next));
        }
        assert_eq!(
            waiting.await,
            if replace {
                Err(CoreError::UnknownEffect)
            } else {
                Ok(())
            }
        );
    }
}

#[tokio::test(start_paused = true)]
async fn disconnect_or_shutdown_after_partial_write_is_uncertain() {
    for shutdown in [false, true] {
        let (g, c, mut rx) = setup();
        let (mut sink, mut peer) = websocket().await;
        let mut waiting = Box::pin(g.cli_send_confirmed("dev", c.link.socket, large()));
        assert!(poll!(&mut waiting).is_pending());
        let mut write = Box::pin(g.write_cli(&c, rx.recv().await.unwrap(), &mut sink));
        assert!(poll!(&mut write).is_pending());
        assert_eq!(peer.read_u8().await.unwrap(), 0x82);
        if shutdown {
            c.shutdown.cancel();
        } else {
            drop(peer);
        }
        assert!(!write.await);
        assert_eq!(waiting.await, Err(CoreError::UnknownEffect));
    }
}

#[tokio::test(start_paused = true)]
async fn unread_peer_gets_only_the_remaining_write_budget() {
    let (g, c, mut rx) = setup();
    let (mut sink, _peer) = websocket().await;
    let start = Instant::now();
    let mut waiting = Box::pin(g.cli_send_confirmed("dev", c.link.socket, large()));
    assert!(poll!(&mut waiting).is_pending());
    tokio::time::advance(Duration::from_secs(2)).await;
    let mut write = Box::pin(g.write_cli(&c, rx.recv().await.unwrap(), &mut sink));
    assert!(poll!(&mut write).is_pending());
    // Do not poll the caller between handoff and timeout.
    let mut queued = Box::pin(g.cli_send_confirmed("dev", c.link.socket, large()));
    assert!(poll!(&mut queued).is_pending());
    assert!(!write.await);
    assert_eq!(start.elapsed(), Duration::from_secs(5));
    c.stop.cancel();
    assert_eq!(waiting.await, Err(CoreError::UnknownEffect));
    assert_eq!(queued.await, Err(CoreError::Forbidden));
}
