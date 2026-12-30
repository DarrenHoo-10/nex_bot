use super::*;

fn run() -> Run {
    Run {
        id: "run".into(),
        generation: 3,
        task: Some("t".into()),
        bot: "b".into(),
        conversation: "c".into(),
        runtime: "r".into(),
        deadline: now() + 1_800_000,
        through: 0,
    }
}

#[tokio::test]
async fn abort_and_panic_leave_one_retry_even_if_the_handoff_is_cancelled() {
    let scope = Arc::new(Scope::default());
    let worker = scope.register(run()).unwrap();
    assert!(scope.take_exit().is_none());
    assert!(scope.register(run()).is_none());
    let replacement = scope
        .register(Run {
            generation: 4,
            ..run()
        })
        .unwrap();
    let handle = tokio::spawn(async move {
        let _worker = worker;
        std::future::pending::<()>().await;
    });
    handle.abort();
    assert!(handle.await.unwrap_err().is_cancelled());
    timeout(Duration::from_secs(1), scope.wake.notified())
        .await
        .unwrap();
    assert!(scope.register(run()).is_none());
    let retry = scope.take_exit().unwrap();
    assert!(
        tokio::spawn(async move {
            let _retry = retry;
            panic!("synthetic exit");
        })
        .await
        .unwrap_err()
        .is_panic()
    );
    let retry = scope.take_exit().unwrap();
    assert_eq!(retry.exit.as_ref().unwrap().run.generation, 3);
    retry.settled();
    assert!(scope.take_exit().is_none());
    replacement.settled();
    assert!(scope.entries().owned.is_empty());
}

#[cfg(feature = "local-compose")]
mod postgres;
