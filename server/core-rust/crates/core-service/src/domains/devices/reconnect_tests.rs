use super::*;

#[derive(Clone, Copy, PartialEq)]
enum StopAt {
    BeforeHello,
    AlreadyCancelling,
    AfterSnapshot,
    Offline,
    Crash,
}

#[tokio::test]
async fn stop_on_installed_socket_waits_for_bound_and_reconciles_once() {
    isolated(|db| race(db, StopAt::BeforeHello)).await;
}

#[tokio::test]
async fn handshake_stop_is_not_repeated_by_concurrent_task_cancellation() {
    isolated(|db| race(db, StopAt::AlreadyCancelling)).await;
}

#[tokio::test]
async fn stop_after_hello_snapshot_joins_the_current_reconciliation_once() {
    isolated(|db| race(db, StopAt::AfterSnapshot)).await;
}

#[tokio::test]
async fn offline_and_crashed_stops_survive_writer_restart() {
    isolated(|db| race(db, StopAt::Offline)).await;
    isolated(|db| race(db, StopAt::Crash)).await;
}

async fn race(db: Database, when: StopAt) {
    let mut store = db.store().await;
    let (ctx, _) = workspace(db.wid, 1);
    let mut f = ctx.claim(&store, &call()).await.unwrap();
    db.seed(&store, &ctx, &f, SEED).await;
    let machine = "d".repeat(64);
    let (fixture, original) = pending_call(&db, &store, &ctx, &f, &machine, "interrupted").await;
    let mut tx = store.write(&ctx, &f).await.unwrap();
    tx.mark_interrupted(Some(&original.device), None, true, &fixture)
        .await
        .unwrap();
    let pair = tx
        .pair_device(&owner(), "test", None, "linux", Some(&machine), &[])
        .await
        .unwrap();
    assert_eq!(pair.device_id, original.device);
    tx.commit().await.unwrap();

    if when == StopAt::AlreadyCancelling {
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.tasks SET status='cancelling' WHERE id='task'",
        )
        .await;
    }
    if matches!(when, StopAt::Offline | StopAt::Crash) {
        if when == StopAt::Offline {
            Gateway::cancel_task(&device_app(&store, &ctx, &pair.device_id), &ctx, &f, "task")
                .await
                .unwrap();
        } else {
            // Crash exactly between committing the intent and finding a socket.
            let mut tx = store.write(&ctx, &f).await.unwrap();
            assert_eq!(
                tx.cancel_device_task("task", &fixture, None)
                    .await
                    .unwrap()
                    .targets
                    .len(),
                1
            );
            tx.commit().await.unwrap();
        }
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE boot IS NOT NULL")
          .execute(&db.admin).await.unwrap();
        store = db.fresh_store().await;
        f = ctx.claim(&store, &call()).await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.sweep_devices(true, &fixture).await.unwrap();
        tx.commit().await.unwrap();
    }

    let app = device_app(&store, &ctx, &pair.device_id);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = CancellationToken::new();
    let server = tokio::spawn(http::serve(
        listener,
        http::router(&[ROUTES], app.clone()),
        stop.clone(),
    ));
    let gateway = app.service::<Gateway>().unwrap();
    let mut node = open_device(addr, &pair.token).await;
    let conn = timeout(Duration::from_secs(5), async {
        loop {
            if let Some(c) = gateway.connection(&pair.device_id) {
                break c;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_ne!(conn.link.socket, original.socket);
    if when == StopAt::BeforeHello {
        conn.frame(json!({"type":"queued-before-hello"})).unwrap();
        Gateway::cancel_task(&app, &ctx, &f, "task").await.unwrap();
    }
    node.send(Wire::text(hello().to_string())).await.unwrap();
    assert_eq!(json_frame(&mut node).await["type"], "bound");
    let cancel = json!({"type":"cancel","callId":"interrupted","argumentHash":hash("{}")});
    if when != StopAt::AfterSnapshot {
        assert_eq!(json_frame(&mut node).await, cancel);
    }
    assert_eq!(json_frame(&mut node).await["type"], "reconcile");
    if when == StopAt::BeforeHello {
        assert_eq!(json_frame(&mut node).await["type"], "queued-before-hello");
    }
    if matches!(when, StopAt::AlreadyCancelling | StopAt::AfterSnapshot) {
        Gateway::cancel_task(&app, &ctx, &f, "task").await.unwrap();
        if when == StopAt::AfterSnapshot {
            assert_eq!(json_frame(&mut node).await, cancel);
            Gateway::cancel_task(&app, &ctx, &f, "task").await.unwrap();
        }
    }
    // A lower-priority marker proves the priority queue is empty. No sleeps.
    conn.frame(json!({"type":"end-of-check"})).unwrap();
    assert_eq!(json_frame(&mut node).await["type"], "end-of-check");
    assert!(conn.ready());
    drop(node);
    stop.cancel();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn failed_runtime_does_not_pin_a_dead_socket_or_block_reconciliation() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let (broken, old) = pending_call(&db, &store, &ctx, &f, &"b".repeat(64), "defer").await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(tx.device_disconnect(&old).await.unwrap());
        tx.interrupt_previous_calls(&old.device, &broken)
            .await
            .unwrap();
        assert!(tx.commit().await.unwrap().effects.is_empty());
        let mut read = store.read(&ctx).await.unwrap();
        assert!(
            read.devices(&owner(), Some(&old.device)).await.unwrap()[0]
                .connection
                .is_none()
        );
        assert_eq!(
            read.device_effect(&old.device, "defer").await.unwrap(),
            Some(EffectState::Sending)
        );
        drop(read);
        let mut next = old.clone();
        next.socket = Uuid::new_v4();
        let recovery = core_store::domains::runtime::bridge::DeviceRecovery;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.attach_device(&next).await.unwrap();
        tx.interrupt_previous_calls(&next.device, &recovery)
            .await
            .unwrap();
        let pending = tx.device_reconcile(&next, &recovery).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "defer");
        tx.commit().await.unwrap();
        store
            .register_result(
                &ctx,
                &f,
                &core_store::domains::devices::DeviceDisconnected(&old),
            )
            .await
            .unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        read.check_device_connection(&next).await.unwrap();
        assert_eq!(
            read.device_effect(&next.device, "defer").await.unwrap(),
            Some(EffectState::Unknown)
        );
        drop(read);
        db.seed(
            &store,
            &ctx,
            &f,
            "DELETE FROM app.device_dispatch WHERE id='defer'",
        )
        .await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(
            tx.device_reconcile(&next, &recovery)
                .await
                .unwrap()
                .is_empty()
        );
        tx.commit().await.unwrap();
        let status: String =
            sqlx::query_scalar("SELECT status FROM app.device_calls WHERE wid=$1 AND id='defer'")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(status, "unknown");
    })
    .await
}
