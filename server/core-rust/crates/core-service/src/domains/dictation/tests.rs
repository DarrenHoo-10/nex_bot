use super::*;
use uuid::Uuid;
#[tokio::test(start_paused = true)]
async fn pending_and_active_permits() {
    let permits = Permits::default();
    let capacity = Arc::new(tokio::sync::Semaphore::new(MAX_QUEUE));
    let held = queued(vec![0; MAX_QUEUE], &capacity).unwrap();
    assert!(matches!(
        queued(vec![0; 2], &capacity),
        Err(CoreError::Busy)
    ));
    drop(held);
    assert_eq!(capacity.available_permits(), MAX_QUEUE);
    let w = Uuid::new_v4();
    let slot = || permits.acquire(w, "login", Uuid::new_v4(), 2);
    let pending = slot().unwrap();
    let active = slot().unwrap();
    active.activate().unwrap();
    assert!(matches!(slot(), Err(CoreError::RateLimited)));
    tokio::time::advance(HANDSHAKE).await;
    assert!(pending.activate().is_err());
    let next = slot().unwrap();
    next.activate().unwrap();
    let mut other = vec![];
    for _ in 0..6 {
        other.push(
            permits
                .acquire(Uuid::new_v4(), "login", Uuid::new_v4(), 2)
                .unwrap(),
        )
    }
    assert!(
        permits
            .acquire(Uuid::new_v4(), "s", Uuid::new_v4(), 2)
            .is_err()
    );
    permits.revoke(w, "login");
    assert!(active.cancelled.is_cancelled() && next.cancelled.is_cancelled());
    assert!(!other[0].cancelled.is_cancelled());
    drop(other);
    assert!(slot().is_ok())
}
const START: &str = r#"{"type":"start","version":1}"#;
const STOP: &str = r#"{"type":"stop"}"#;
const CANCEL: &str = r#"{"type":"cancel"}"#;
#[tokio::test(start_paused = true)]
async fn phase_limits_and_late_frames() {
    let mut s = Stream::default();
    assert!(matches!(
        s.audio(&[0, 0]),
        Action::End(Some(Event::Error {
            code: Failure::Invalid
        }))
    ));
    assert!(matches!(s.command(START), Action::Start));
    assert!(matches!(s.command(START), Action::End(_)));
    assert!(matches!(
        s.provider(Event::Ready),
        Action::Send(Event::Ready)
    ));
    assert!(matches!(s.audio(&[1]), Action::End(_)));
    assert!(matches!(s.audio(&[0, 0]), Action::Audio(_, false)));
    tokio::time::advance(IDLE).await;
    assert!(matches!(
        s.timeout(),
        Action::End(Some(Event::Error {
            code: Failure::Timeout
        }))
    ));
    let mut s = Stream::default();
    s.command(START);
    s.provider(Event::Ready);
    for _ in 0..299 {
        s.audio(&[0; 32000]);
    }
    assert!(matches!(s.audio(&[0;32768]),Action::Audio(bytes,true) if bytes.len()==32000));
    assert!(matches!(s.command(STOP), Action::Ignore));
    assert!(matches!(s.audio(&[1, 0]), Action::Ignore));
    assert_eq!(s.next_timeout(), Instant::now() + FINAL);
    assert!(matches!(s.command(CANCEL), Action::End(None)));
}

use core_domain::{
    access::{Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification},
    ports::{Authorize, Call},
};
use core_store::postgres::fixture::{Database, isolated};
use core_wire::{
    internal::{RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio_tungstenite::tungstenite::Message as Wire;
use tokio_util::sync::CancellationToken;
struct Mock {
    wid: Uuid,
    cancel: CancellationToken,
    received: AtomicUsize,
}
impl GrantVerifier for Mock {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.wid,
                target: Target::Workspace,
            },
            Principal::User("test".into()),
            Default::default(),
            1,
            Some(Session {
                id: "test".into(),
                version: 1,
            }),
        ))
    }
}
impl http::RequestAuth for Mock {
    fn authorize<'a>(
        &'a self,
        route: RouteId,
        _: &'a axum::http::request::Parts,
        call: &'a Call,
    ) -> Pending<'a, WorkspaceContext> {
        Box::pin(async move {
            let request = RouteEnvelope {
                version: 1,
                target: Target::Workspace,
                wid: self.wid,
                route: format!("GET {}", route.0),
                session_id: Some("test".into()),
                session_version: Some(1),
                cut_epoch: 1,
                request_id: Uuid::new_v4(),
                deadline: now_ms() + 10000,
                nonce: Uuid::new_v4().to_string(),
            };
            self.check(
                SignedEnvelope {
                    raw: &serde_json::to_vec(&request).unwrap(),
                    signature: b"test",
                },
                "GET",
                route,
                call,
            )
            .await
        })
    }
}
impl Access for Mock {
    fn session<'a>(&'a self, ctx: &'a WorkspaceContext, _: &'a Call) -> Pending<'a, Login> {
        Box::pin(async move {
            if ctx.wid() != self.wid {
                return Err(CoreError::Forbidden);
            }
            Ok(Login {
                expires_at: now_ms() + 60000,
                revoked: self.cancel.clone(),
            })
        })
    }
}
impl Provider for Mock {
    fn recognize<'a>(
        &'a self,
        mut input: mpsc::Receiver<Input>,
        events: mpsc::Sender<Event>,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            emit(&events, Event::Ready).await?;
            while let Some(action) = input.recv().await {
                match action {
                    Input::Audio(data, _permit) => {
                        self.received.fetch_add(data.len(), Ordering::SeqCst);
                        emit(
                            &events,
                            Event::Transcript {
                                text: "临时".into(),
                                last: false,
                            },
                        )
                        .await?
                    }
                    Input::Finish => {
                        return emit(
                            &events,
                            Event::Transcript {
                                text: "定稿".into(),
                                last: true,
                            },
                        )
                        .await;
                    }
                }
            }
            Err(CoreError::Busy)
        })
    }
    fn warmup(&self) -> Pending<'_, ()> {
        Box::pin(async { Err(CoreError::Busy) })
    }
}
type Client =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
async fn receive(ws: &mut Client) -> Value {
    let msg = timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_str(msg.to_text().unwrap()).unwrap()
}
#[tokio::test]
async fn isolated_stream_does_not_replay_after_disconnect() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = core_store::test_support::workspace(db.wid, 1);
        let f = ctx
            .claim(&store, &core_store::postgres::fixture::call())
            .await
            .unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let mock = Arc::new(Mock {
            wid: db.wid,
            cancel: CancellationToken::new(),
            received: AtomicUsize::new(0),
        });
        let stop = CancellationToken::new();
        let service = Dictation {
            permits: Permits::default(),
            account_workspaces: true,
            access: mock.clone(),
            provider: Some(mock.clone()),
        };
        let app = AppState::new(
            stop.clone(),
            http::Config {
                core_id: "public".into(),
                now: std::time::SystemTime::now,
            },
            store,
            mock.clone(),
        )
        .with_service(service);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}{}", listener.local_addr().unwrap(), PATH);
        let server = tokio::spawn(http::serve(
            listener,
            http::router(&[ROUTES], app),
            stop.clone(),
        ));
        let connect = || tokio_tungstenite::connect_async(&url);
        let (mut first, _) = connect().await.unwrap();
        let (mut second, _) = connect().await.unwrap();
        assert!(
            matches!(connect().await,Err(tokio_tungstenite::tungstenite::Error::Http(res)) if res.status()==429)
        );
        first.send(Wire::text(START)).await.unwrap();
        assert_eq!(receive(&mut first).await, json!({"type":"ready"}));
        first.send(Wire::binary(vec![0, 1, 0, 1])).await.unwrap();
        assert_eq!(receive(&mut first).await["final"], false);
        drop(first);
        second.send(Wire::text(START)).await.unwrap();
        assert_eq!(receive(&mut second).await["type"], "ready");
        second.send(Wire::binary(vec![0, 0])).await.unwrap();
        assert_eq!(receive(&mut second).await["text"], "临时");
        second.send(Wire::text(STOP)).await.unwrap();
        assert_eq!(
            receive(&mut second).await,
            json!({"type":"transcript","final":true,"text":"定稿"})
        );
        second.next().await;
        let (mut cancel, _) = connect().await.unwrap();
        cancel.send(Wire::text(START)).await.unwrap();
        assert_eq!(receive(&mut cancel).await["type"], "ready");
        cancel.send(Wire::text(CANCEL)).await.unwrap();
        assert!(matches!(cancel.next().await, Some(Ok(Wire::Close(_)))));
        let (mut revoked, _) = connect().await.unwrap();
        revoked.send(Wire::text(START)).await.unwrap();
        assert_eq!(receive(&mut revoked).await["type"], "ready");
        mock.cancel.cancel();
        assert_eq!(
            receive(&mut revoked).await,
            json!({"type":"error","code":"unauthorized"})
        );
        revoked.next().await;
        stop.cancel();
        server.await.unwrap().unwrap();
        assert_eq!(mock.received.load(Ordering::SeqCst), 6);
        let counts:(i64,i64)=sqlx::query_as("SELECT count(*) FILTER (WHERE state='sent'),count(*) FILTER (WHERE state='unknown') FROM app.outbox WHERE kind LIKE 'dictation.%'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(counts, (1, 3));
    }
    isolated(run).await
}

#[tokio::test(start_paused = true)]
async fn burst_preserves_finish_and_stalled_consumer_times_out() {
    let capacity = Arc::new(tokio::sync::Semaphore::new(MAX_QUEUE));
    let (audio, mut rx) = audio_queue();
    for _ in 0..MAX_QUEUE / 2 {
        assert!(
            audio
                .try_send(queued(vec![0, 1], &capacity).unwrap())
                .is_ok()
        );
    }
    assert_eq!(capacity.available_permits(), 0);
    assert!(audio.try_send(Input::Finish).is_ok());
    drop(audio);
    let mut seen = 0;
    while let Some(input) = rx.recv().await {
        match input {
            Input::Audio(sample, _) => seen += sample.len(),
            Input::Finish => assert_eq!(seen, MAX_QUEUE),
        }
    }
    assert_eq!(seen, MAX_QUEUE);
    assert_eq!(capacity.available_permits(), MAX_QUEUE);
    let (events, _stalled) = mpsc::channel(1);
    emit(&events, Event::Ready).await.unwrap();
    assert_eq!(emit(&events, Event::Ready).await, Err(CoreError::Timeout));
}
