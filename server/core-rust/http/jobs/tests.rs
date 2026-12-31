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
        wake_topics: &[],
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
            wake_topics: &[],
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
            wake_topics: &[],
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
        wake_topics: &[],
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
        wake_topics: &[],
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
            cursor: (topic == "state").then_some(Cursor(1)),
        })
        .map_err(|_| ())
        .expect("notice");
    }
    assert!(timeout(Duration::from_secs(1), rx.recv()).await.is_err());
    tx.send(Notice {
        wid: WID,
        topic: "outbox",
        cursor: None,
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
            wake_topics: &[],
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
            wake_topics: &[],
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
            wake_topics: &[],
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
        wake_topics: &[],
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
            cursor: (topic == "state").then_some(Cursor(1)),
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

#[test]
fn concurrency_for_pool_size_enforces_floor_and_half_budget() {
    assert_eq!(
        JobConcurrency::for_pool_size(2)
            .semaphore()
            .available_permits(),
        4
    );
    assert_eq!(
        JobConcurrency::for_pool_size(8)
            .semaphore()
            .available_permits(),
        4
    );
    assert_eq!(
        JobConcurrency::for_pool_size(20)
            .semaphore()
            .available_permits(),
        10
    );
    assert_eq!(
        JobConcurrency::for_pool_size(64)
            .semaphore()
            .available_permits(),
        32
    );
}

#[test]
fn concurrency_for_host_caps_by_cpu_and_pool_budget() {
    assert_eq!(
        JobConcurrency::for_host(32, 2)
            .semaphore()
            .available_permits(),
        4
    );
    assert_eq!(
        JobConcurrency::for_host(32, 4)
            .semaphore()
            .available_permits(),
        8
    );
    assert_eq!(
        JobConcurrency::for_host(32, 16)
            .semaphore()
            .available_permits(),
        16
    );
    assert_eq!(
        JobConcurrency::for_host(4, 8)
            .semaphore()
            .available_permits(),
        2
    );
    assert_eq!(
        JobConcurrency::for_host(1, 1)
            .semaphore()
            .available_permits(),
        2
    );
}

#[test]
fn startup_stagger_tiers_separate_interactive_and_deferred_jobs() {
    for wid in [WID, Uuid::from_u128(10), Uuid::from_u128(11)] {
        assert!(is_interactive_startup_job(
            core_domain::domains::runtime::TOOLS
        ));
        assert!(is_deferred_startup_job(
            core_domain::domains::runtime::MAINTAIN
        ));
        let dispatch = startup_stagger(wid, "runtime.dispatch", &Schedule::LongDue);
        assert!(dispatch < MAX_INTERACTIVE_STARTUP_STAGGER);

        let exact = startup_stagger(wid, "routines.due", &Schedule::ExactDue);
        assert!(exact < MAX_INTERACTIVE_STARTUP_STAGGER);

        let health = startup_stagger(
            wid,
            "memory.health",
            &Schedule::Every(Duration::from_secs(300)),
        );
        assert!(health >= MIN_DEFERRED_STARTUP_STAGGER && health < MAX_DEFERRED_STARTUP_STAGGER);

        let matters = startup_stagger(wid, "library.matters", &Schedule::Due);
        assert!(matters >= MIN_DEFERRED_STARTUP_STAGGER && matters < MAX_DEFERRED_STARTUP_STAGGER);
    }
}

#[tokio::test(start_paused = true)]
async fn wake_topics_filter_ignores_state_and_wakes_on_explicit_topics() {
    const JOBS: &[Job] = &[Job {
        name: "push.send",
        owner: crate::OWNER,
        schedule: Schedule::Due,
        stop: Stop::Cancel,
        wake_topics: &["push.send", "push", "outbox"],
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
    let (tx, _) = broadcast::channel(16);
    let revoked = CancellationToken::new();
    let mut set = launch(&state, JOBS, &revoked, Some(&tx));
    let (_, start) = rx.recv().await.expect("initial tick");

    for topic in ["state", "cli.team", "memory.due"] {
        let _ = tx.send(Notice {
            wid: WID,
            topic,
            cursor: (topic == "state").then_some(Cursor(1)),
        });
    }
    assert!(timeout(Duration::from_secs(1), rx.recv()).await.is_err());

    let _ = tx.send(Notice {
        wid: WID,
        topic: "push",
        cursor: None,
    });
    let (_, woke_push) = rx.recv().await.expect("wake on push");
    assert_eq!(woke_push - start, Duration::from_secs(1));

    assert!(timeout(Duration::from_secs(1), rx.recv()).await.is_err());
    let _ = tx.send(Notice {
        wid: WID,
        topic: "outbox",
        cursor: None,
    });
    let (_, woke_outbox) = rx.recv().await.expect("wake on outbox");
    assert_eq!(woke_outbox - woke_push, Duration::from_secs(1));

    state.shutdown.cancel();
    assert!(matches!(set.join_next().await, Some(Ok(Ok(())))));
}

#[tokio::test(start_paused = true)]
async fn long_exact_due_honors_recovery_deadline_and_commit_wake() {
    const JOBS: &[Job] = &[Job {
        name: "cli.attention",
        owner: crate::OWNER,
        schedule: Schedule::LongExactDue,
        stop: Stop::Cancel,
        wake_topics: &[],
        run: |run| {
            Box::pin(async move {
                let now = Instant::now();
                run.state
                    .service::<Probe>()?
                    .events
                    .send((matches!(run.phase, Phase::Recover), now))
                    .unwrap();
                Ok(Some(now + Duration::from_millis(300)))
            })
        },
    }];
    let (state, _probe, mut rx) = fixture();
    let (tx, _) = broadcast::channel(8);
    let revoked = CancellationToken::new();
    let mut set = launch(&state, JOBS, &revoked, Some(&tx));
    let (recover, start) = rx.recv().await.unwrap();
    assert!(recover);
    assert_eq!(
        rx.recv().await.unwrap(),
        (false, start + Duration::from_millis(300))
    );
    assert_eq!(
        rx.recv().await.unwrap(),
        (false, start + Duration::from_millis(600))
    );
    let wake = Instant::now();
    tx.send(Notice {
        wid: WID,
        topic: "cli.attention",
        cursor: None,
    })
    .map_err(|_| ())
    .unwrap();
    assert_eq!(rx.recv().await.unwrap(), (false, wake));
    state.shutdown.cancel();
    assert!(matches!(set.join_next().await, Some(Ok(Ok(())))));
}

#[tokio::test(start_paused = true)]
async fn idle_due_job_backs_off_smoothly_and_resets_immediately_on_notice() {
    const JOBS: &[Job] = &[Job {
        name: "idle.worker",
        owner: crate::OWNER,
        schedule: Schedule::Due,
        stop: Stop::Cancel,
        wake_topics: &["idle.worker"],
        run: |run| {
            Box::pin(async move {
                if matches!(run.phase, Phase::Tick) {
                    run.state
                        .service::<Probe>()?
                        .events
                        .send((false, Instant::now()))
                        .expect("tick");
                }
                Ok(Some(Instant::now() + Duration::from_secs(5)))
            })
        },
    }];
    let (state, _probe, mut rx) = fixture();
    let (tx, _) = broadcast::channel(8);
    let revoked = CancellationToken::new();
    let mut set = launch(&state, JOBS, &revoked, Some(&tx));

    let (_, t0) = rx.recv().await.expect("t0");
    let (_, t1) = rx.recv().await.expect("t1");
    let (_, t2) = rx.recv().await.expect("t2");
    let (_, t3) = rx.recv().await.expect("t3");
    let (_, t4) = rx.recv().await.expect("t4");
    let (_, t5) = rx.recv().await.expect("t5");
    assert_eq!(t1 - t0, Duration::from_secs(5));
    assert_eq!(t2 - t1, Duration::from_secs(10));
    assert_eq!(t3 - t2, Duration::from_secs(20));
    assert_eq!(t4 - t3, Duration::from_secs(40));
    assert_eq!(t5 - t4, Duration::from_secs(80));

    // Next idle timer would sleep MAX_IDLE_BACKOFF (90s), but a matching notice
    // wakes immediately and resets the fallback interval back to 5s.
    sleep(Duration::from_millis(500)).await;
    let _ = tx.send(Notice {
        wid: WID,
        topic: "idle.worker",
        cursor: None,
    });
    let (_, t_woke) = rx.recv().await.expect("woke");
    assert_eq!(t_woke - t5, Duration::from_millis(500));
    let (_, t_after) = rx.recv().await.expect("reset");
    assert_eq!(t_after - t_woke, Duration::from_secs(5));

    state.shutdown.cancel();
    assert!(matches!(set.join_next().await, Some(Ok(Ok(())))));
}

#[tokio::test(start_paused = true)]
async fn concurrency_semaphore_bounds_parallel_ticks_and_unblocks_on_shutdown() {
    struct Gate {
        active: AtomicUsize,
        peak: AtomicUsize,
        release: tokio::sync::Notify,
    }
    const JOBS: &[Job] = &[
        Job {
            name: "bounded.a",
            owner: crate::OWNER,
            schedule: Schedule::Every(Duration::from_secs(60)),
            stop: Stop::Cancel,
            wake_topics: &[],
            run: |run| {
                Box::pin(async move {
                    if matches!(run.phase, Phase::Recover) {
                        return Ok(None);
                    }
                    let gate = run.state.service::<Gate>()?;
                    let cur = gate.active.fetch_add(1, Ordering::SeqCst) + 1;
                    gate.peak.fetch_max(cur, Ordering::SeqCst);
                    run.state
                        .service::<Probe>()?
                        .events
                        .send((false, Instant::now()))
                        .expect("entered");
                    gate.release.notified().await;
                    gate.active.fetch_sub(1, Ordering::SeqCst);
                    Ok(None)
                })
            },
        },
        Job {
            name: "bounded.b",
            owner: crate::OWNER,
            schedule: Schedule::Every(Duration::from_secs(60)),
            stop: Stop::Cancel,
            wake_topics: &[],
            run: |run| {
                Box::pin(async move {
                    if matches!(run.phase, Phase::Recover) {
                        return Ok(None);
                    }
                    let gate = run.state.service::<Gate>()?;
                    let cur = gate.active.fetch_add(1, Ordering::SeqCst) + 1;
                    gate.peak.fetch_max(cur, Ordering::SeqCst);
                    run.state
                        .service::<Probe>()?
                        .events
                        .send((false, Instant::now()))
                        .expect("entered");
                    gate.release.notified().await;
                    gate.active.fetch_sub(1, Ordering::SeqCst);
                    Ok(None)
                })
            },
        },
        Job {
            name: "long.lived",
            owner: crate::OWNER,
            schedule: Schedule::LongLived(Duration::from_secs(1)),
            stop: Stop::Cancel,
            wake_topics: &[],
            run: |run| {
                Box::pin(async move {
                    if matches!(run.phase, Phase::Tick) {
                        run.state
                            .service::<Probe>()?
                            .other
                            .fetch_add(1, Ordering::SeqCst);
                        run.stop.cancelled().await;
                    }
                    Ok(None)
                })
            },
        },
    ];
    let (base, probe, mut rx) = fixture();
    let gate = Arc::new(Gate {
        active: AtomicUsize::new(0),
        peak: AtomicUsize::new(0),
        release: tokio::sync::Notify::new(),
    });
    let limiter = JobConcurrency::new(Arc::new(tokio::sync::Semaphore::new(1)))
        .with_acquire_timeout(Duration::from_millis(100));
    let state = base.with_service_arc(gate.clone()).with_service(limiter);
    let revoked = CancellationToken::new();
    let mut set = launch(&state, JOBS, &revoked, None);

    // First bounded job enters; long-lived job also runs without taking the 1 permit.
    let _ = rx.recv().await.expect("first bounded");
    assert!(
        timeout(Duration::from_millis(150), rx.recv())
            .await
            .is_err()
    );
    assert_eq!(gate.peak.load(Ordering::SeqCst), 1);
    assert_eq!(probe.other.load(Ordering::SeqCst), 1);

    // Shutdown must unblock both the running job and the waiting sibling promptly.
    state.shutdown.cancel();
    gate.release.notify_waiters();
    timeout(Duration::from_secs(2), async {
        while let Some(res) = set.join_next().await {
            assert!(matches!(res, Ok(Ok(()))));
        }
    })
    .await
    .expect("clean bounded shutdown");
}

#[tokio::test(start_paused = true)]
async fn long_due_never_blocks_bounded_sibling_and_exact_due_keeps_deadline() {
    struct SyncGate {
        dispatch_started: tokio::sync::Notify,
        tool_done: tokio::sync::Notify,
    }
    const JOBS: &[Job] = &[
        Job {
            name: "runtime.dispatch.test",
            owner: crate::OWNER,
            schedule: Schedule::LongDue,
            stop: Stop::Cancel,
            wake_topics: &["runtime.dispatch.test"],
            run: |run| {
                Box::pin(async move {
                    if matches!(run.phase, Phase::Recover) {
                        return Ok(None);
                    }
                    let g = run.state.service::<SyncGate>()?;
                    g.dispatch_started.notify_one();
                    // Wait for sibling bounded tool job while active (must not deadlock on 1-permit limiter).
                    g.tool_done.notified().await;
                    run.state
                        .service::<Probe>()?
                        .other
                        .fetch_add(1, Ordering::SeqCst);
                    Ok(Some(Instant::now() + Duration::from_secs(60)))
                })
            },
        },
        Job {
            name: "runtime.tools.test",
            owner: crate::OWNER,
            schedule: Schedule::Due,
            stop: Stop::Cancel,
            wake_topics: &["runtime.tools.test"],
            run: |run| {
                Box::pin(async move {
                    if matches!(run.phase, Phase::Recover) {
                        return Ok(None);
                    }
                    let g = run.state.service::<SyncGate>()?;
                    g.dispatch_started.notified().await;
                    g.tool_done.notify_one();
                    Ok(Some(Instant::now() + Duration::from_secs(60)))
                })
            },
        },
        Job {
            name: "routines.exact.test",
            owner: crate::OWNER,
            schedule: Schedule::ExactDue,
            stop: Stop::Cancel,
            wake_topics: &["routines.exact.test"],
            run: |run| {
                Box::pin(async move {
                    if matches!(run.phase, Phase::Recover) {
                        return Ok(None);
                    }
                    let probe = run.state.service::<Probe>()?;
                    probe.events.send((false, Instant::now())).expect("event");
                    Ok(Some(Instant::now() + Duration::from_secs(10)))
                })
            },
        },
    ];
    let (base, probe, mut rx) = fixture();
    let g = Arc::new(SyncGate {
        dispatch_started: tokio::sync::Notify::new(),
        tool_done: tokio::sync::Notify::new(),
    });
    let limiter = JobConcurrency::new(Arc::new(tokio::sync::Semaphore::new(1)));
    let state = base.with_service_arc(g).with_service(limiter);
    let revoked = CancellationToken::new();
    let mut set = launch(&state, JOBS, &revoked, None);

    // Three consecutive timer wake-ups on ExactDue must all stay at exactly +10s (never stretched).
    let t1 = rx.recv().await.expect("tick1").1;
    let t2 = rx.recv().await.expect("tick2").1;
    let t3 = rx.recv().await.expect("tick3").1;
    assert_eq!(t2.saturating_duration_since(t1), Duration::from_secs(10));
    assert_eq!(t3.saturating_duration_since(t2), Duration::from_secs(10));
    assert_eq!(probe.other.load(Ordering::SeqCst), 1);

    state.shutdown.cancel();
    while let Some(res) = set.join_next().await {
        assert!(matches!(res, Ok(Ok(()))));
    }
}

#[tokio::test(start_paused = true)]
async fn contended_concurrency_semaphore_queues_cooperatively_without_busy_retry() {
    // Regression test: previously `acquire_job_permit` timed out after
    // `acquire_timeout`, dropped its FIFO slot, synthesized `CoreError::Busy`,
    // logged `failed (busy), retry in 250ms`, and slept 250ms. Cooperative FIFO
    // waiting must unblock siblings immediately upon permit release.
    const JOBS: &[Job] = &[
        Job {
            name: "contend.a",
            owner: crate::OWNER,
            schedule: Schedule::Every(Duration::from_secs(60)),
            stop: Stop::Cancel,
            wake_topics: &[],
            run: |run| {
                Box::pin(async move {
                    if matches!(run.phase, Phase::Recover) {
                        return Ok(None);
                    }
                    sleep(Duration::from_millis(200)).await;
                    run.state
                        .service::<Probe>()?
                        .events
                        .send((false, Instant::now()))
                        .expect("done a");
                    Ok(None)
                })
            },
        },
        Job {
            name: "contend.b",
            owner: crate::OWNER,
            schedule: Schedule::Every(Duration::from_secs(60)),
            stop: Stop::Cancel,
            wake_topics: &[],
            run: |run| {
                Box::pin(async move {
                    if matches!(run.phase, Phase::Recover) {
                        return Ok(None);
                    }
                    sleep(Duration::from_millis(200)).await;
                    run.state
                        .service::<Probe>()?
                        .events
                        .send((false, Instant::now()))
                        .expect("done b");
                    Ok(None)
                })
            },
        },
        Job {
            name: "contend.c",
            owner: crate::OWNER,
            schedule: Schedule::Every(Duration::from_secs(60)),
            stop: Stop::Cancel,
            wake_topics: &[],
            run: |run| {
                Box::pin(async move {
                    if matches!(run.phase, Phase::Recover) {
                        return Ok(None);
                    }
                    sleep(Duration::from_millis(200)).await;
                    run.state
                        .service::<Probe>()?
                        .events
                        .send((false, Instant::now()))
                        .expect("done c");
                    Ok(None)
                })
            },
        },
    ];
    let (base, _probe, mut rx) = fixture();
    // Hold duration (200ms) is 4x acquire_timeout (50ms). With the old timeout-to-Busy
    // behavior, queued siblings would fail at 50ms and incur >=250ms retry penalties.
    let limiter = JobConcurrency::new(Arc::new(tokio::sync::Semaphore::new(1)))
        .with_acquire_timeout(Duration::from_millis(50));
    let state = base.with_service(limiter);
    let revoked = CancellationToken::new();
    let start = Instant::now();
    let mut set = launch(&state, JOBS, &revoked, None);

    let (_, t1) = rx.recv().await.expect("first completed");
    let (_, t2) = rx.recv().await.expect("second completed");
    let (_, t3) = rx.recv().await.expect("third completed");
    // Three sequential 200ms ticks complete at exactly 200ms, 400ms, 600ms
    // with zero artificial Busy backoff delay.
    assert_eq!(t1 - start, Duration::from_millis(200));
    assert_eq!(t2 - start, Duration::from_millis(400));
    assert_eq!(t3 - start, Duration::from_millis(600));

    state.shutdown.cancel();
    while let Some(res) = set.join_next().await {
        assert!(matches!(res, Ok(Ok(()))));
    }
}

#[test]
fn startup_stagger_spreads_jobs_within_bounds_and_skips_long_lived() {
    assert_eq!(
        startup_stagger(
            WID,
            "feishu.private",
            &Schedule::LongLived(Duration::from_secs(1))
        ),
        Duration::ZERO
    );
    let short_every = startup_stagger(
        WID,
        "cli.queue",
        &Schedule::Every(Duration::from_millis(300)),
    );
    assert!(short_every < Duration::from_millis(300));

    let names = [
        "cli.attention",
        "cli.supervision",
        "cli.queue",
        "cli.team",
        "routines.due",
        "memory.due",
        "vault.wake",
        "wecom.collect",
    ];
    let mut distinct = std::collections::BTreeSet::new();
    for wid in [WID, Uuid::from_u128(10), Uuid::from_u128(11)] {
        for name in names {
            let d = startup_stagger(wid, name, &Schedule::Due);
            assert!(
                d < MAX_STARTUP_STAGGER,
                "{name} exceeded stagger cap: {d:?}"
            );
            distinct.insert(d);
        }
    }
    assert!(
        distinct.len() >= 12,
        "expected startup stagger to spread across window, got only {} distinct values",
        distinct.len()
    );
}

#[tokio::test(start_paused = true)]
async fn retry_jitter_and_transient_busy_log_suppression() {
    let job = Job {
        name: "cli.attention",
        owner: crate::OWNER,
        schedule: Schedule::Every(Duration::from_secs(1)),
        stop: Stop::Cancel,
        wake_topics: &[],
        run: |_| Box::pin(async { Ok(None) }),
    };

    // Single transient busy blip backs off with jitter and suppresses WARN when it recovers.
    let mut r1 = Retry::with_jitter(WID, job.name);
    let (d1, logged1) = r1.record_failure(&job, "busy");
    assert!(!logged1, "single transient busy blip must not spam WARN");
    assert!(d1 >= FIRST_RETRY && d1 < FIRST_RETRY + FIRST_RETRY / 2);
    r1.reset();
    let (d_after_reset, logged_after_reset) = r1.record_failure(&job, "busy");
    assert!(!logged_after_reset);
    assert!(d_after_reset >= FIRST_RETRY && d_after_reset < FIRST_RETRY + FIRST_RETRY / 2);

    // Consecutive busy failures emit WARN on the 2nd attempt and throttle for LOG_INTERVAL.
    let (d2, logged2) = r1.record_failure(&job, "busy");
    assert!(
        logged2,
        "sustained busy streak must emit WARN on 2nd failure"
    );
    assert!(d2 >= FIRST_RETRY * 2 && d2 < FIRST_RETRY * 3);
    let (d3, logged3) = r1.record_failure(&job, "busy");
    assert!(
        !logged3,
        "subsequent busy warns must be throttled by LOG_INTERVAL"
    );
    assert!(d3 >= FIRST_RETRY * 4 && d3 <= MAX_RETRY);
    tokio::time::advance(LOG_INTERVAL).await;
    let (_d4, logged4) = r1.record_failure(&job, "busy");
    assert!(logged4, "busy warn must resume after LOG_INTERVAL");

    // Non-busy errors always log immediately on the first attempt.
    let mut r_err = Retry::with_jitter(WID, "routines.due");
    let (_, logged_timeout) = r_err.record_failure(&job, "timeout");
    assert!(logged_timeout);
    let (_, logged_panic) = r_err.record_failure(&job, "panic");
    assert!(logged_panic);

    // Jitter spreads identical-attempt retries across distinct (wid, job.name) pairs.
    let mut delays = std::collections::BTreeSet::new();
    for i in 1u128..=16 {
        let mut r = Retry::with_jitter(Uuid::from_u128(i), "cli.queue");
        let (d, _) = r.record_failure(&job, "busy");
        assert!(d >= FIRST_RETRY && d < FIRST_RETRY + FIRST_RETRY / 2);
        delays.insert(d);
    }
    assert!(delays.len() >= 6, "expected jitter to spread retry delays");
}
