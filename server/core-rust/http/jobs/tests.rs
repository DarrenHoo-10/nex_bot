use super::*;
use core_store::{events::Cursor, postgres::Notice, test_support::workspace};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::{broadcast, mpsc};
use uuid::Uuid;

#[tokio::test]
async fn invalid_registry_or_grant_never_activates_the_store() {
    use crate::http::{Config, RequestAuth, supervise_with};
    struct NoRequests;
    impl RequestAuth for NoRequests {
        fn authorize<'a>(
            &'a self,
            _: core_wire::public::RouteId,
            _: &'a axum::http::request::Parts,
            _: &'a Call,
        ) -> BoxFuture<'a, Result<WorkspaceContext>> {
            panic!("no request should be served during failed startup")
        }
    }
    const JOBS: &[Job] = &[Job {
        name: "test-start",
        owner: crate::OWNER,
        schedule: Schedule::Due,
        stop: Stop::Cancel,
        run: |_| panic!("no job should run during failed startup"),
    }];
    core_store::postgres::fixture::isolated(|db| async move {
        let state = AppState::new(
            CancellationToken::new(),
            Config {
                core_id: "fixture".into(),
                now: std::time::SystemTime::now,
            },
            db.store().await,
            Arc::new(NoRequests),
        );
        let lease = || {
            sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT jsonb_build_array((SELECT jsonb_agg(a ORDER BY wid) FROM control.authority a),
                                       (SELECT jsonb_agg(l ORDER BY wid) FROM control.lease l))"
        ).fetch_one(&db.admin)
        };
        let initial = lease().await.unwrap();
        let never = || async { panic!("server polled before successful startup") };
        assert!(supervise_with(&state, &[JOBS], never()).await.is_err());
        let state = state.with_service(Authorization(workspace(db.wid, 1).0));
        assert!(supervise_with(&state, &[JOBS], never()).await.is_err());
        let err = supervise_with(&state, &[JOBS, JOBS], never())
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "invalid job registration");
        assert_eq!(lease().await.unwrap(), initial);
    })
    .await;
}

const WID: Uuid = Uuid::from_u128(9);
struct Probe {
    count: AtomicUsize,
    other: AtomicUsize,
    events: mpsc::UnboundedSender<(bool, Instant)>,
}
fn fixture() -> (
    AppState,
    Arc<Probe>,
    mpsc::UnboundedReceiver<(bool, Instant)>,
) {
    let (events, rx) = mpsc::unbounded_channel();
    let state = AppState::locked(CancellationToken::new()).with_service(Probe {
        count: AtomicUsize::new(0),
        other: AtomicUsize::new(0),
        events,
    });
    let probe = state.service::<Probe>().expect("probe");
    (state, probe, rx)
}

fn launch(
    state: &AppState,
    jobs: &'static [Job],
    revoked: &CancellationToken,
    notices: Option<&broadcast::Sender<Notice>>,
) -> JoinSet<Result<()>> {
    let mut set = JoinSet::new();
    for job in jobs {
        let (ctx, fence) = workspace(WID, 1);
        set.spawn(run_loop(
            state.clone(),
            ctx,
            fence,
            job,
            revoked.clone(),
            notices.map(|tx| tx.subscribe()),
        ));
    }
    set
}

#[tokio::test(start_paused = true)]
async fn retries_and_panics_are_local_and_preserve_recovery_order() {
    const JOBS: &[Job] = &[
        Job {
            name: "unstable",
            owner: crate::OWNER,
            schedule: Schedule::Every(Duration::from_secs(60)),
            stop: Stop::Cancel,
            run: |run| {
                let probe = run.state.service::<Probe>().expect("probe");
                let attempt = probe.count.fetch_add(1, Ordering::SeqCst);
                probe
                    .events
                    .send((matches!(run.phase, Phase::Recover), Instant::now()))
                    .expect("event");
                if attempt == 5 {
                    panic!("constructor panic")
                }
                Box::pin(async move {
                    match attempt {
                        0 => Err(CoreError::Busy),
                        1 => Err(CoreError::StaleFence),
                        3 => panic!("poll panic"),
                        7 => Err(CoreError::Timeout),
                        _ => Ok(None),
                    }
                })
            },
        },
        Job {
            name: "healthy",
            owner: crate::OWNER,
            schedule: Schedule::Every(Duration::from_millis(100)),
            stop: Stop::Cancel,
            run: |run| {
                Box::pin(async move {
                    run.state
                        .service::<Probe>()?
                        .other
                        .fetch_add(1, Ordering::SeqCst);
                    Ok(None)
                })
            },
        },
    ];
    let (state, probe, mut rx) = fixture();
    let revoked = CancellationToken::new();
    let set = launch(&state, JOBS, &revoked, None);
    let server = async {
        let start = Instant::now();
        let mut events = Vec::new();
        for _ in 0..9 {
            let (recover, time) = rx.recv().await.expect("attempt");
            events.push((recover, (time - start).as_millis()));
        }
        assert_eq!(
            events,
            [
                (true, 0),
                (true, 250),
                (true, 750),
                (false, 750),
                (true, 1000),
                (false, 1000),
                (true, 1250),
                (false, 1250),
                (false, 1500)
            ]
        );
        assert!(probe.other.load(Ordering::SeqCst) >= 10);
        assert!(!state.shutdown.is_cancelled() && !revoked.is_cancelled());
        Ok(())
    };
    timeout(
        Duration::from_secs(4),
        serve_with_jobs(&state.shutdown, revoked.clone(), set, server),
    )
    .await
    .expect("bounded")
    .expect("healthy server");
}

#[tokio::test(start_paused = true)]
async fn bounded_retry_and_log_throttling_are_independent() {
    let job = Job {
        name: "persistent",
        owner: crate::OWNER,
        schedule: Schedule::Due,
        stop: Stop::Cancel,
        run: |_| Box::pin(async { Ok(None) }),
    };
    let mut retry = Retry::new();
    assert_eq!(retry.failed(&job, "busy"), FIRST_RETRY);
    let first = retry.next_log;
    let panic_start = retry.next_panic;
    retry.failed(&job, "panic");
    assert!(retry.next_panic > panic_start);
    let panic_limit = retry.next_panic;
    retry.failed(&job, "panic");
    assert_eq!(retry.next_panic, panic_limit);
    for _ in 0..12 {
        assert!(retry.failed(&job, "busy") <= MAX_RETRY);
        assert_eq!(retry.next_log, first);
    }
    tokio::time::advance(LOG_INTERVAL).await;
    assert_eq!(retry.failed(&job, "busy"), MAX_RETRY);
    assert!(retry.next_log > first);
}

#[tokio::test(start_paused = true)]
async fn due_wakes_only_for_matching_commits_and_keeps_deadline() {
    const JOBS: &[Job] = &[Job {
        name: "outbox",
        owner: crate::OWNER,
        schedule: Schedule::Due,
        stop: Stop::Cancel,
        run: |run| {
            Box::pin(async move {
                if matches!(run.phase, Phase::Tick) {
                    run.state
                        .service::<Probe>()?
                        .events
                        .send((false, Instant::now()))
                        .expect("tick");
                }
                Ok(Some(Instant::now() + Duration::from_secs(60)))
            })
        },
    }];
    let (state, _probe, mut rx) = fixture();
    let (tx, _) = broadcast::channel(8);
    let revoked = CancellationToken::new();
    let mut set = launch(&state, JOBS, &revoked, Some(&tx));
    let (_, start) = rx.recv().await.expect("first");
    for (wid, topic) in [(Uuid::nil(), "outbox"), (WID, "state")] {
        tx.send(Notice {
            wid,
            topic,
            cursor: Cursor(1),
        })
        .map_err(|_| ())
        .expect("notice");
    }
    assert!(timeout(Duration::from_secs(1), rx.recv()).await.is_err());
    tx.send(Notice {
        wid: WID,
        topic: "outbox",
        cursor: Cursor(2),
    })
    .map_err(|_| ())
    .expect("matched");
    let (_, woke) = rx.recv().await.expect("early");
    assert_eq!(woke - start, Duration::from_secs(1));
    let (_, due) = rx.recv().await.expect("fallback");
    assert_eq!(due - woke, Duration::from_secs(60));
    revoked.cancel();
    assert!(matches!(
        set.join_next().await,
        Some(Ok(Err(CoreError::StaleFence)))
    ));
}

#[tokio::test(start_paused = true)]
async fn error_and_http_failure_still_drain_all_siblings() {
    const JOBS: &[Job] = &[
        Job {
            name: "fails",
            owner: crate::OWNER,
            schedule: Schedule::Due,
            stop: Stop::Drain(Duration::from_secs(1)),
            run: |run| {
                Box::pin(async move {
                    run.state
                        .service::<Probe>()?
                        .events
                        .send((true, Instant::now()))
                        .expect("started");
                    run.stop.cancelled().await;
                    Err(CoreError::Internal)
                })
            },
        },
        Job {
            name: "times_out",
            owner: crate::OWNER,
            schedule: Schedule::Due,
            stop: Stop::Drain(Duration::from_secs(1)),
            run: |run| {
                Box::pin(async move {
                    run.state
                        .service::<Probe>()?
                        .events
                        .send((true, Instant::now()))
                        .expect("started");
                    std::future::pending().await
                })
            },
        },
        Job {
            name: "saves",
            owner: crate::OWNER,
            schedule: Schedule::Due,
            stop: Stop::Drain(Duration::from_secs(5)),
            run: |run| {
                Box::pin(async move {
                    let probe = run.state.service::<Probe>()?;
                    probe.events.send((true, Instant::now())).expect("started");
                    run.stop.cancelled().await;
                    sleep(Duration::from_secs(3)).await;
                    probe.other.fetch_add(1, Ordering::SeqCst);
                    Ok(None)
                })
            },
        },
    ];
    for fail_http in [false, true] {
        let (state, probe, mut rx) = fixture();
        let revoked = CancellationToken::new();
        let set = launch(&state, JOBS, &revoked, None);
        let server = async {
            for _ in JOBS {
                rx.recv().await.expect("all started");
            }
            if fail_http {
                Err(std::io::Error::other("http failure"))
            } else {
                Ok(())
            }
        };
        let result = serve_with_jobs(&state.shutdown, revoked, set, server)
            .await
            .expect_err("aggregate");
        assert_eq!(probe.other.load(Ordering::SeqCst), 1);
        assert_eq!(
            result.to_string(),
            if fail_http {
                "http failure"
            } else {
                "2 background jobs failed during drain"
            }
        );
    }
}

#[tokio::test(start_paused = true)]
async fn busy_due_jobs_coalesce_wakes_without_resetting_backoff() {
    const JOBS: &[Job] = &[Job {
        name: "outbox",
        owner: crate::OWNER,
        schedule: Schedule::Due,
        stop: Stop::Cancel,
        run: |run| {
            Box::pin(async move {
                let probe = run.state.service::<Probe>()?;
                probe
                    .events
                    .send((matches!(run.phase, Phase::Recover), Instant::now()))
                    .expect("attempt");
                match probe.count.fetch_add(1, Ordering::SeqCst) {
                    0 => Ok(None),
                    3 => Err(CoreError::Timeout),
                    _ => Err(CoreError::Busy),
                }
            })
        },
    }];
    let (state, _, mut rx) = fixture();
    let (tx, _) = broadcast::channel(8);
    let revoked = CancellationToken::new();
    let mut set = launch(&state, JOBS, &revoked, Some(&tx));
    let notify = |topic| {
        tx.send(Notice {
            wid: WID,
            topic,
            cursor: Cursor(1),
        })
        .ok()
        .expect("notice");
    };
    assert!(rx.recv().await.expect("recover").0);
    let (_, start) = rx.recv().await.expect("first");
    let (_, retry) = rx.recv().await.expect("timer");
    assert_eq!(retry - start, FIRST_RETRY);
    for _ in 0..30 {
        notify("outbox");
    }
    // A burst cannot beat the backoff while it is still short.
    let (_, early) = rx.recv().await.expect("one wake");
    assert_eq!(early - retry, FIRST_RETRY * 2);
    let (_, third) = rx.recv().await.expect("backoff grows");
    assert_eq!(third - early, FIRST_RETRY * 4);
    let (_, fourth) = rx.recv().await.expect("backoff grows");
    assert_eq!(fourth - third, FIRST_RETRY * 8);
    // Now 4 s: new work ends it early, other topics do not.
    notify("unrelated");
    notify("outbox");
    let (_, woke) = rx.recv().await.expect("wake after cooldown");
    assert_eq!(woke - fourth, WAKE_RETRY);
    notify("unrelated");
    let (_, due) = rx.recv().await.expect("continued backoff");
    assert_eq!(due - woke, FIRST_RETRY * 32);
    // Lost notices count as new work: the database has to be read again.
    for _ in 0..30 {
        notify("unrelated");
    }
    let (_, reread) = rx.recv().await.expect("lagged");
    assert_eq!(reread - due, WAKE_RETRY);
    state.shutdown.cancel();
    assert!(matches!(set.join_next().await, Some(Ok(Ok(())))));
}
