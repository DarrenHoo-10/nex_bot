use super::*;
use tokio::sync::Semaphore;

fn supervisor(slots: &Arc<Semaphore>) -> Supervisor {
    Supervisor {
        executable: "unused".into(),
        arguments: vec![],
        chat_slots: slots.clone(),
        maintenance_slots: Arc::new(Semaphore::new(1)),
        timeouts: Default::default(),
        grace: Duration::ZERO,
        prewarm: None,
        reaper: core_runner::supervisor::Reaper::new().unwrap(),
    }
}

#[tokio::test]
async fn old_and_rebuilt_dispatchers_follow_reaping_and_recover_full_concurrency() {
    let slots = Arc::new(Semaphore::new(2));
    let retained = supervisor(&slots);
    for rebuild in [false, true] {
        let reaping = slots.clone().try_acquire_owned().unwrap();
        let rebuilt = rebuild.then(|| supervisor(&slots));
        let lane = rebuilt.as_ref().unwrap_or(&retained);
        let first = lane.reserve(Mode::Answer).await.unwrap();
        assert_eq!(slots.available_permits(), 0);
        let next = retained.reserve(Mode::Answer);
        tokio::pin!(next);
        assert!(next.as_mut().now_or_never().is_none());
        let maintenance = lane.reserve(Mode::Maintain).await.unwrap();
        assert_eq!(lane.maintenance_slots.available_permits(), 0);
        drop(reaping);
        let second = next.await.unwrap();
        assert!(lane.reserve(Mode::Answer).now_or_never().is_none());
        drop((first, second, maintenance));
        assert_eq!(slots.available_permits(), 2);
        if let Some(lane) = rebuilt {
            lane.reaper.shutdown().await;
        }
    }
    retained.reaper.shutdown().await;
}

#[tokio::test]
async fn stop_and_revocation_wake_a_full_dispatcher() {
    let slots = Arc::new(Semaphore::new(1));
    let lane = supervisor(&slots);
    let held = lane.reserve(Mode::Answer).await.unwrap();
    for revoke in [false, true] {
        let mut queue = Queue::default();
        let mut watch = RuntimeWatch::new(Default::default());
        let stop = CancellationToken::new();
        let revoked = CancellationToken::new();
        let wait = queue.wait_for_slot(lane.reserve(Mode::Answer), &mut watch, &stop, &revoked);
        tokio::pin!(wait);
        assert!(wait.as_mut().now_or_never().is_none());
        if revoke {
            revoked.cancel();
            assert!(matches!(wait.await, Err(CoreError::StaleFence)));
        } else {
            stop.cancel();
            assert!(matches!(wait.await, Ok(None)));
        }
    }
    drop(held);
    assert_eq!(slots.available_permits(), 1);
    lane.reaper.shutdown().await;
}

#[tokio::test]
async fn waiting_for_real_capacity_does_not_claim_and_stop_invalidates_the_candidate() {
    use core_store::{domains::conversations::fixture::Local, postgres::fixture::isolated};
    isolated(|db| async move {
        let driver = super::super::tests::driver(&db).await;
        let supervisor = &driver.engine.supervisor;
        let reaping = supervisor.reserve(Mode::Answer).await.unwrap();
        let mut queue = Queue::default();
        {
            let launch = queue.launch(&driver, false);
            tokio::pin!(launch);
            assert!(
                timeout(Duration::from_millis(100), &mut launch)
                    .await
                    .is_err()
            );
            let state: (String, i64) = sqlx::query_as(
                "SELECT status,(SELECT count(*) FROM app.run_lease) FROM app.tasks WHERE id='t'",
            )
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert_eq!(state, ("queued".into(), 0));
            let mut tx = driver
                .store
                .write(&driver.ctx, &driver.fence)
                .await
                .unwrap();
            tx.stop_tasks(&["t".into()], "stop", &Local).await.unwrap();
            tx.commit().await.unwrap();
            assert!(matches!(
                timeout(Duration::from_secs(2), launch).await,
                Ok(Ok(Step::Rescan | Step::Empty))
            ));
        }
        drop(reaping);
        assert!(matches!(
            queue.launch(&driver, false).await,
            Ok(Step::Empty)
        ));
        assert!(queue.active.is_empty());
        let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM app.task_runs")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(runs, 0);
        assert_eq!(supervisor.chat_slots.available_permits(), 1);
        supervisor.reaper.shutdown().await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn failed_claim_and_worker_do_not_wait_for_a_long_sibling() {
    let mut queue = Queue::default();
    let slow = queue.active.spawn(std::future::pending());
    queue.running.insert(slow.id(), "slow".into());
    for (error, delay) in [
        (CoreError::Busy, 2),
        (CoreError::UnknownEffect, 4),
        (CoreError::Internal, 8),
        (CoreError::Timeout, 16),
        (CoreError::Internal, 30),
        (CoreError::Busy, 30),
        (CoreError::Timeout, 30),
        (CoreError::Internal, 30),
        (CoreError::Busy, 30),
    ] {
        let failed = queue.active.spawn(async move { Completion::Topic(error) });
        queue.running.insert(failed.id(), "bad".into());
        let joined = queue.active.join_next_with_id().await.unwrap();
        queue.finished(joined).unwrap();
        assert!(queue.database.is_none());
        let excluded = queue.excluded(Instant::now());
        assert!(excluded.iter().any(|k| k == "bad"));
        assert!(excluded.iter().any(|k| k == "slow"));
        assert!(!excluded.iter().any(|k| k == "ready"));
        assert_eq!(queue.retries["bad"].delay, Duration::from_secs(delay));
        tokio::time::advance(Duration::from_secs(delay)).await;
        assert_eq!(queue.excluded(Instant::now()), ["slow"]);
    }
    assert!(!slow.is_finished());
}

#[tokio::test(start_paused = true)]
async fn database_outage_backs_off_but_fence_loss_ends_dispatch() {
    let mut queue = Queue::default();
    let slow = queue.active.spawn(std::future::pending());
    queue.running.insert(slow.id(), "slow".into());
    queue.unavailable(CoreError::Busy).unwrap();
    let first = queue.database.as_ref().unwrap().at;
    assert_eq!(first, Instant::now() + RECHECK);
    tokio::time::advance(RECHECK).await;
    queue.unavailable(CoreError::Internal).unwrap();
    assert_eq!(queue.database.as_ref().unwrap().at, first + RECHECK * 2);
    assert_eq!(
        queue.unavailable(CoreError::StaleFence),
        Err(CoreError::StaleFence)
    );
    assert_eq!(
        queue.unavailable(CoreError::Forbidden),
        Err(CoreError::Forbidden)
    );
}

#[tokio::test(start_paused = true)]
async fn recall_backpressure_is_separate_and_retry_ids_expire() {
    let pool = RecallPool::default();
    let occupied = pool.preparing.try_acquire_many(4).unwrap();
    assert!(pool.preparing.try_acquire().is_err());
    let slots = Arc::new(Semaphore::new(1));
    let lane = supervisor(&slots);
    let ticket = lane.reserve(Mode::Answer).now_or_never().unwrap().unwrap();
    drop((ticket, occupied));
    pool.remember("task-input-1".into(), &["note:a".into()]);
    assert_eq!(pool.cached("task-input-1").unwrap(), ["note:a"]);
    assert!(pool.cached("task-input-2").is_none());
    tokio::time::advance(MAX_DELAY).await;
    assert!(pool.cached("task-input-1").is_none());
    lane.reaper.shutdown().await;
}
