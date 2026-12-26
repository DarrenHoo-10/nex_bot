use super::*;
use crate::http;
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
    revoke_first: std::sync::Mutex<Option<Permits>>,
    wid: Uuid,
    cancel: CancellationToken,
    received: AtomicUsize,
    started: mpsc::UnboundedSender<CancellationToken>,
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
            if let Some(permits) = self.revoke_first.lock().unwrap().take() {
                permits.revoke(self.wid, "test");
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
            // Observe the provider lifetime independently from both the
            // WebSocket close frame and the outbox's final transaction.
            let stopped = CancellationToken::new();
            self.started.send(stopped.clone()).unwrap();
            let _end = stopped.drop_guard();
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
const FRAME_WAIT: Duration = Duration::from_secs(5);
async fn frame(ws: &mut Client, stage: &str) -> Wire {
    let start = Instant::now();
    let frame = timeout(FRAME_WAIT, ws.next())
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {stage} after {:?}", start.elapsed()))
        .unwrap_or_else(|| panic!("EOF before {stage}"))
        .unwrap_or_else(|_| panic!("socket failed before {stage}"));
    eprintln!("D05 {stage} {:?}", start.elapsed());
    frame
}
async fn receive(ws: &mut Client, stage: &str) -> Value {
    let msg = frame(ws, stage).await;
    serde_json::from_str(msg.to_text().unwrap())
        .unwrap_or_else(|_| panic!("expected JSON for {stage}"))
}
async fn ready(
    ws: &mut Client,
    started: &mut mpsc::UnboundedReceiver<CancellationToken>,
    stage: &str,
) -> CancellationToken {
    // Both observations share one deadline. A slow begin() is distinguishable
    // from a notification lost after the provider began.
    let at = Instant::now();
    let deadline = at + FRAME_WAIT;
    let stopped = timeout_at(deadline, started.recv())
        .await
        .unwrap_or_else(|_| panic!("{stage} timed out before provider startup"))
        .expect("provider probe closed");
    let startup = at.elapsed();
    let value = timeout_at(deadline, receive(ws, stage))
        .await
        .unwrap_or_else(|_| panic!("{stage} timed out after provider started in {startup:?}"));
    assert_eq!(value, json!({"type":"ready"}), "{stage}");
    eprintln!("D05 {stage} startup {startup:?}");
    stopped
}
async fn closed(ws: &mut Client, stage: &str) {
    assert!(matches!(frame(ws, stage).await, Wire::Close(_)), "{stage}");
}
#[tokio::test]
async fn recorded_cancel_cannot_become_a_second_transcript() {
    use core_store::{postgres::fixture::call, test_support::workspace};
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let key = EffectKey::new("dictation", "fixture", "stt", 0).unwrap();
        tx.enqueue(Effect {
            wid: db.wid,
            kind: "dictation.fixture".into(),
            key,
            payload_ref: "session".into(),
            due_ms: 1,
        })
        .await
        .unwrap();
        let attempt = tx
            .claim_due("dictation.fixture", 1)
            .await
            .unwrap()
            .pop()
            .unwrap();
        tx.sending(&attempt).await.unwrap();
        tx.commit().await.unwrap();
        for _ in 0..2 {
            store
                .register_result(&ctx, &f, &DictationResult::Cancelled(&attempt))
                .await
                .unwrap();
        }
        assert_eq!(
            store
                .register_result(&ctx, &f, &DictationResult::Final(&attempt))
                .await,
            Err(CoreError::InputMismatch)
        );
        let rows:(i64,i64)=sqlx::query_as("SELECT count(*),count(*) FILTER(WHERE state='cancelled') FROM app.outbox JOIN control.effect_decision USING(wid,effect_key,attempt_id)").fetch_one(&db.admin).await.unwrap();
        assert_eq!(rows, (1, 1));
    }
    isolated(run).await;
}
#[tokio::test]
async fn isolated_stream_does_not_replay_after_disconnect() {
    isolated(|db| run_streams(db, false)).await
}

#[tokio::test]
async fn isolated_stream_shutdown_while_database_busy() {
    isolated(|db| run_streams(db, true)).await
}

async fn run_streams(db: Database, busy: bool) {
    let store = if busy {
        db.single_store().await
    } else {
        db.store().await
    };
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
    let (started, mut starts) = mpsc::unbounded_channel();
    let permits = Permits::default();
    let mock = Arc::new(Mock {
        revoke_first: std::sync::Mutex::new(Some(permits.clone())),
        started,
        wid: db.wid,
        cancel: CancellationToken::new(),
        received: AtomicUsize::new(0),
    });
    let stop = CancellationToken::new();
    let service = Dictation {
        permits,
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
    let (mut revoked, _) = connect().await.unwrap();
    assert_eq!(
        receive(&mut revoked, "revoked before activation").await,
        json!({"type":"error","code":"unauthorized"})
    );
    closed(&mut revoked, "revoked before activation close").await;
    let (mut first, _) = connect().await.unwrap();
    let (mut second, _) = connect().await.unwrap();
    assert!(
        matches!(connect().await,Err(tokio_tungstenite::tungstenite::Error::Http(res)) if res.status()==429)
    );
    first.send(Wire::text(START)).await.unwrap();
    let stopped = ready(&mut first, &mut starts, "first ready").await;
    first.send(Wire::binary(vec![0, 1, 0, 1])).await.unwrap();
    assert_eq!(receive(&mut first, "first partial").await["final"], false);
    let held = if busy {
        Some(db.single.acquire().await.unwrap())
    } else {
        None
    };
    drop(first);
    second.send(Wire::text(START)).await.unwrap();
    let disconnected = async {
        let at = Instant::now();
        timeout(FRAME_WAIT, stopped.cancelled())
            .await
            .expect("first provider survived disconnect");
        eprintln!("D05 first disconnect {:?}", at.elapsed());
    };
    let finished = if let Some(held) = held {
        // DB work for both streams is parked. Disconnect must already
        // have dropped the provider and released its permit.
        disconnected.await;
        assert!(starts.is_empty());
        let (mut pending, _) = connect().await.unwrap();
        pending.send(Wire::text(START)).await.unwrap();
        pending.send(Wire::text(CANCEL)).await.unwrap();
        closed(&mut pending, "cancel while waiting for database").await;
        assert!(starts.is_empty());
        drop(held);
        ready(&mut second, &mut starts, "second ready").await
    } else {
        // Retain the original overlap: never wait for disconnect before
        // observing the second stream's ready frame.
        tokio::join!(
            disconnected,
            ready(&mut second, &mut starts, "second ready")
        )
        .1
    };
    second.send(Wire::binary(vec![0, 0])).await.unwrap();
    assert_eq!(receive(&mut second, "second partial").await["text"], "临时");
    second.send(Wire::text(STOP)).await.unwrap();
    assert_eq!(
        receive(&mut second, "final").await,
        json!({"type":"transcript","final":true,"text":"定稿"})
    );
    closed(&mut second, "final close").await;
    assert!(finished.is_cancelled());
    let (mut cancel, _) = connect().await.unwrap();
    cancel.send(Wire::text(START)).await.unwrap();
    let cancelled = ready(&mut cancel, &mut starts, "cancel ready").await;
    cancel.send(Wire::text(CANCEL)).await.unwrap();
    closed(&mut cancel, "cancel close").await;
    assert!(cancelled.is_cancelled());
    let (mut revoked, _) = connect().await.unwrap();
    revoked.send(Wire::text(START)).await.unwrap();
    let revoked_end = ready(&mut revoked, &mut starts, "revoke ready").await;
    let held = if busy {
        Some(db.single.acquire().await.unwrap())
    } else {
        None
    };
    mock.cancel.cancel();
    assert_eq!(
        receive(&mut revoked, "revoke error").await,
        json!({"type":"error","code":"unauthorized"})
    );
    assert!(revoked_end.is_cancelled());
    // Cancellation in the shared upgrade wrapper used to drop record()
    // here. The close is independent of PG, but drain must wait for it.
    if busy {
        stop.cancel();
    }
    closed(&mut revoked, "revoke close").await;
    drop(held);
    stop.cancel();
    server.await.unwrap().unwrap();
    assert_eq!(mock.received.load(Ordering::SeqCst), 6);
    assert!(starts.is_empty());
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*),count(*) FILTER (WHERE state='sent'),
            count(*) FILTER (WHERE state='unknown') FROM app.outbox WHERE kind LIKE 'dictation.%'",
    )
    .fetch_one(&db.admin)
    .await
    .unwrap();
    // Explicit cancel is audited and terminal. The first disconnect can
    // commit before or after its replacement starts, but can never replay.
    assert_eq!((counts.0, counts.1), (4, 1));
    assert!((1..=2).contains(&counts.2));
    let closed:i64=sqlx::query_scalar("SELECT count(*) FROM app.outbox o JOIN control.effect_decision d USING(wid,effect_key,attempt_id)
          WHERE o.kind LIKE 'dictation.%' AND o.state='cancelled' AND d.actor='dictation-closed' AND d.decision='cancelled'")
        .fetch_one(&db.admin).await.unwrap();
    assert_eq!(closed + counts.2, 3);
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

#[tokio::test]
async fn recovery_continues_full_pages_without_another_utterance() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = core_store::test_support::workspace(db.wid, 1);
        let f = ctx
            .claim(&store, &core_store::postgres::fixture::call())
            .await
            .unwrap();
        db.seed(&store, &ctx, &f, &format!("INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
            INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at,claim_until,claim_epoch,attempt_id)
            SELECT app.current_wid(),'stream'||n,CASE WHEN n=131 THEN 'device.call' ELSE 'dictation.test' END,
                'session',CASE WHEN n%2=0 THEN 'claimed' ELSE 'sending' END,now(),
                CASE WHEN n=130 THEN now()+interval '1 minute' ELSE now()-interval '1 second' END,{},gen_random_uuid()
                FROM generate_series(1,131) n", f.epoch())).await;
        let auth = Arc::new(Mock {
            revoke_first: Default::default(),
            started: mpsc::unbounded_channel().0,
            wid: db.wid,
            cancel: CancellationToken::new(),
            received: AtomicUsize::new(0),
        });
        let state = AppState::new(
            Default::default(),
            http::Config {
                core_id: "public".into(),
                now: std::time::SystemTime::now,
            },
            store,
            auth,
        );
        let job = JOBS.iter().find(|j| j.name == "dictation.recover").unwrap();
        for (index, remaining) in [65_i64, 1, 0].into_iter().enumerate() {
            let due = (job.run)(jobs::Run {
                state: state.clone(),
                context: ctx.clone(),
                fence: f.clone(),
                stop: Default::default(),
                phase: if index == 0 {
                    jobs::Phase::Recover
                } else {
                    jobs::Phase::Tick
                },
            })
            .await
            .unwrap()
            .unwrap();
            assert_eq!(due <= Instant::now(), remaining > 0);
            let actual: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.outbox WHERE kind='dictation.test'
                AND claim_until<=clock_timestamp()",
            )
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(actual, remaining);
        }
        let counts: (i64, i64, i64) = sqlx::query_as(
            "SELECT count(*) FILTER(WHERE state='unknown'),
            count(*) FILTER(WHERE state='cancelled'),count(*) FILTER(WHERE claim_until IS NOT NULL)
            FROM app.outbox",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(counts, (65, 64, 2));
    }
    isolated(run).await;
}
