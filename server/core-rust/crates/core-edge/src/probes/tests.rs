mod transport;
mod window_gate;
use super::*;
use core_domain::domains::identity::Key;
use live::{Live, Request, Sample, Work};
use tokio::sync::{mpsc, oneshot};

type Server = Arc<Channel<Live>>;
type Queue = mpsc::Receiver<Request>;

fn fixture() -> (Server, Queue, watch::Sender<Sample>) {
    let cut = Cut {
        permit: Permit {
            wid: Uuid::new_v4(),
            cut_id: Uuid::new_v4(),
            cut_epoch: 1,
            revoked: CancellationToken::new(),
        },
        primary: Uuid::new_v4(),
        release: "test".into(),
        frozen: BTreeMap::new(),
        probe_deadline_ms: Some(now() + 60_000),
    };
    fixture_with(cut, None)
}

fn fixture_with(cut: Cut, authority: Option<Authority>) -> (Server, Queue, watch::Sender<Sample>) {
    let (samples, rx) = watch::channel(Sample {
        request_id: Uuid::new_v4(),
        cut_id: cut.permit.cut_id,
        epoch: cut.permit.cut_epoch,
        at: Instant::now(),
        health: Measurement {
            listener_pid: std::process::id(),
            traffic: Traffic::Gateway,
            public_writer: Traffic::Gateway,
            primary_writer: Traffic::Gateway,
            node: Process::Healthy,
            gateway: Process::Healthy,
            workspace: Process::Healthy,
            postgres: Process::Healthy,
            permit_live: true,
            node_tasks: 0,
            node_outbox: 0,
            node_unknown: 0,
            wrong_routes: 0,
            dual_writers: 0,
        },
        held_primary_status: None,
        resources: None,
        routes: BTreeMap::new(),
    });
    let (out, queue) = mpsc::channel(16);
    let live = Live::new(&cut, rx, out);
    let node = Node::fixture(1, Key::new(&[31; 32]).unwrap()).unwrap();
    let channel = match authority {
        Some(auth) => Channel::new(cut, live, node, auth),
        None => Channel::fixture(cut, live, node),
    };
    (Arc::new(channel), queue, samples)
}

fn publish(samples: &watch::Sender<Sample>, run: Uuid) {
    assert!(!run.is_nil());
    samples.send_modify(|sample| {
        sample.request_id = run;
        sample.at = Instant::now();
    });
}

#[tokio::test]
async fn dispatch_reads_only_a_fresh_sample_from_its_own_run() {
    let (server, _queue, samples) = fixture();
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    let measure = |run| call(server.clone(), "measure", run, json!({}));
    publish(&samples, a);
    assert!(server.ports.measure().await.is_err());
    let (first, other) = tokio::join!(measure(a), measure(b));
    first.unwrap();
    assert!(other.is_err());
    publish(&samples, b);
    let (late, second) = tokio::join!(measure(a), measure(b));
    assert!(late.is_err());
    second.unwrap();
    samples.send_modify(|s| s.at -= Duration::from_secs(6));
    assert!(measure(b).await.is_err());
    samples.send_modify(|s| s.at = Instant::now() + Duration::from_secs(1));
    assert!(measure(b).await.is_err());
    publish(&samples, b);
    samples.send_modify(|s| s.epoch += 1);
    assert!(measure(b).await.is_err());
    samples.send_modify(|s| {
        s.epoch -= 1;
        s.cut_id = Uuid::new_v4();
    });
    assert!(measure(b).await.is_err());
    samples.send_modify(|s| {
        s.cut_id = server.cut.permit.cut_id;
        s.request_id = Uuid::nil();
    });
    assert!(
        live::RUN
            .scope(Uuid::nil(), server.ports.measure())
            .await
            .is_err()
    );
    publish(&samples, b);
    measure(b).await.unwrap();
    drop(samples);
    assert!(measure(b).await.is_err());
}

#[tokio::test]
async fn sample_loss_does_not_prevent_delete_close_or_shutdown() {
    let (server, mut queue, samples) = fixture();
    let run = Uuid::new_v4();
    publish(&samples, run);
    let details = seed(&server, run, true).await;
    drop(samples);
    let deletion = tokio::spawn(call(server.clone(), "todo-delete", run, details));
    remove(&mut queue, &server, run).await.send(Ok(0)).unwrap();
    deletion.await.unwrap().unwrap();
    call(server.clone(), "close", run, json!({})).await.unwrap();
    shutdown(&server).await.unwrap();
    assert!(queue.is_empty());
}

fn input(server: &Server, run: Uuid, details: Value) -> Input {
    let c = &server.cut;
    Input {
        cut_id: c.permit.cut_id,
        edge: c.permit.wid,
        wid: c.primary,
        version: 2,
        run,
        epoch: 1,
        cut_epoch: 1,
        rollback_id: None,
        release: c.release.clone(),
        step: "observe".into(),
        details,
    }
}

async fn call(server: Server, op: &'static str, run: Uuid, details: Value) -> Result<Value> {
    let j = input(&server, run, details);
    let Json(reply) = dispatch(State(server), Path(op.into()), Json(j)).await?;
    Ok(reply["data"].clone())
}

fn shutdown(server: &Server) -> impl Future<Output = Result<Value>> + use<> {
    call(server.clone(), "shutdown", Uuid::new_v4(), json!({}))
}

async fn seed(server: &Server, run: Uuid, dirty: bool) -> Value {
    let grant = Uuid::new_v4();
    let entry = server.run(run, "observe", false).unwrap().unwrap();
    let mut r = entry.lock().await;
    r.grant = Some(grant);
    r.dirty = dirty;
    r.created = dirty;
    json!({"session":grant})
}

async fn next(queue: &mut Queue) -> Work {
    timeout(Duration::from_secs(2), queue.recv())
        .await
        .unwrap()
        .unwrap()
        .operation
}

async fn remove(queue: &mut Queue, server: &Server, run: Uuid) -> oneshot::Sender<Result<u64>> {
    let Work::Remove(id, reply) = next(queue).await else {
        panic!("expected remove")
    };
    assert!(id == marker(server.cut.permit.cut_id, run));
    reply
}

#[tokio::test]
async fn first_failure_keeps_only_failed_run_and_retry_never_reopens_admission() {
    let (server, mut queue, samples) = fixture();
    let ids = [Uuid::from_u128(1), Uuid::from_u128(2)];
    for id in ids {
        publish(&samples, id);
        seed(&server, id, true).await;
    }
    let mut bad = input(&server, Uuid::new_v4(), json!({}));
    bad.cut_id = Uuid::new_v4();
    assert_eq!(server.handle("shutdown", &bad).await, Err(DENIED));
    assert!(!server.closing().unwrap());

    let first = tokio::spawn(shutdown(&server));
    remove(&mut queue, &server, ids[0])
        .await
        .send(Err(BUSY))
        .unwrap();
    remove(&mut queue, &server, ids[1])
        .await
        .send(Ok(0))
        .unwrap();
    assert_eq!(first.await.unwrap(), Err(BUSY));
    assert!(server.closing().unwrap() && !server.stop.is_cancelled());
    {
        let registry = server.registry.lock().unwrap();
        assert_eq!(registry.runs.len(), 1);
        assert!(registry.runs.contains_key(&ids[0]));
    }
    assert_eq!(
        call(server.clone(), "open", Uuid::new_v4(), json!({})).await,
        Err(DENIED)
    );
    let closed = call(server.clone(), "close", ids[1], json!({}))
        .await
        .unwrap();
    assert_eq!(closed["remaining_rows"], 0);
    assert_eq!(server.registry.lock().unwrap().runs.len(), 1);
    let retry = tokio::spawn(shutdown(&server));
    remove(&mut queue, &server, ids[0])
        .await
        .send(Ok(0))
        .unwrap();
    assert_eq!(retry.await.unwrap().unwrap()["closed"], true);
    assert!(queue.is_empty() && server.stop.is_cancelled());
    assert!(server.registry.lock().unwrap().runs.is_empty());
}

#[tokio::test]
async fn concurrent_shutdown_waits_for_late_create_and_shares_one_remove() {
    let (server, mut queue, samples) = fixture();
    let run = Uuid::new_v4();
    let other = Uuid::new_v4();
    publish(&samples, run);
    let session = seed(&server, run, false).await;
    let second = seed(&server, other, false).await;
    let create = tokio::spawn(call(server.clone(), "todo-create", run, session));
    let Work::Complete(id, reply) = next(&mut queue).await else {
        panic!("expected create")
    };
    let a = tokio::spawn(shutdown(&server));
    timeout(Duration::from_secs(1), async {
        while !server.closing().unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut b = Box::pin(shutdown(&server));
    tokio::select! {
        biased;
        _ = &mut b => panic!("shutdown replied before the pending create"),
        _ = tokio::task::yield_now() => (),
    }
    assert_eq!(
        call(server.clone(), "todo-create", other, second).await,
        Err(DENIED)
    );
    assert_eq!(
        call(server.clone(), "measure", Uuid::new_v4(), json!({})).await,
        Err(DENIED)
    );
    assert_eq!(server.registry.lock().unwrap().runs.len(), 2);
    assert!(queue.is_empty() && !server.stop.is_cancelled());
    assert!(
        reply
            .send(Ok(Todo {
                id,
                done: true,
                cursor: 1,
                boot: Uuid::new_v4()
            }))
            .is_ok()
    );
    create.await.unwrap().unwrap();
    let receipt = remove(&mut queue, &server, run).await;
    assert!(!server.stop.is_cancelled());
    receipt.send(Ok(0)).unwrap();
    for reply in [a.await.unwrap(), b.await] {
        assert_eq!(reply.unwrap()["closed"], true);
    }
    assert!(queue.is_empty() && server.registry.lock().unwrap().runs.is_empty());
}

#[tokio::test]
async fn dispatch_timeout_keeps_the_pending_cleanup_and_requires_a_new_acknowledgement() {
    let (server, mut queue, samples) = fixture();
    let run = Uuid::new_v4();
    publish(&samples, run);
    seed(&server, run, true).await;
    let first = tokio::spawn(shutdown(&server));
    let receipt = remove(&mut queue, &server, run).await;
    assert_eq!(first.await.unwrap(), Err(BUSY));
    assert!(server.closing().unwrap() && !server.stop.is_cancelled());
    let retry = tokio::spawn(shutdown(&server));
    receipt.send(Ok(0)).unwrap();
    assert_eq!(retry.await.unwrap().unwrap()["closed"], true);
    assert!(queue.is_empty());
}

#[tokio::test]
async fn cancelled_expiry_pass_and_close_resume_the_same_receipt() {
    let (server, mut queue, samples) = fixture();
    let run = Uuid::new_v4();
    publish(&samples, run);
    seed(&server, run, true).await;
    let entry = server.run(run, "observe", false).unwrap().unwrap();
    entry.lock().await.expires = Instant::now();
    let state = server.clone();
    let monitor = tokio::spawn(async move { state.reap(false).await });
    let receipt = remove(&mut queue, &server, run).await;
    monitor.abort();
    assert!(monitor.await.unwrap_err().is_cancelled());
    let close = tokio::spawn(call(server.clone(), "close", run, json!({})));
    receipt.send(Ok(0)).unwrap();
    assert_eq!(close.await.unwrap().unwrap()["remaining_rows"], 0);
    assert!(shutdown(&server).await.is_ok() && queue.is_empty());
}

#[tokio::test]
async fn explicit_close_can_retry_the_unconfirmed_run_but_cannot_create_another() {
    let (server, mut queue, samples) = fixture();
    let run = Uuid::new_v4();
    publish(&samples, run);
    seed(&server, run, true).await;
    let first = tokio::spawn(shutdown(&server));
    remove(&mut queue, &server, run).await.send(Ok(1)).unwrap();
    assert_eq!(first.await.unwrap(), Err(DENIED));
    assert!(!server.stop.is_cancelled());
    let close = tokio::spawn(call(server.clone(), "close", run, json!({})));
    remove(&mut queue, &server, run).await.send(Ok(0)).unwrap();
    assert_eq!(close.await.unwrap().unwrap()["sealed"], true);
    assert!(server.registry.lock().unwrap().runs.is_empty());
    assert_eq!(
        call(server.clone(), "open", run, json!({})).await,
        Err(DENIED)
    );
    assert_eq!(shutdown(&server).await.unwrap()["closed"], true);
    assert!(queue.is_empty());
}

#[tokio::test]
async fn expired_grant_does_not_accept_a_late_create_or_lose_its_cleanup() {
    let (server, mut queue, samples) = fixture();
    let run = Uuid::new_v4();
    publish(&samples, run);
    let details = seed(&server, run, false).await;
    let writing = tokio::spawn(call(server.clone(), "todo-create", run, details));
    let Work::Complete(id, reply) = next(&mut queue).await else {
        panic!("expected create")
    };
    server.lease_revoked.cancel();
    assert_eq!(writing.await.unwrap(), Err(DENIED));
    assert!(
        reply
            .send(Ok(Todo {
                id,
                done: true,
                cursor: 1,
                boot: Uuid::new_v4()
            }))
            .is_err()
    );
    assert_eq!(shutdown(&server).await, Err(DENIED));
    let state = server.clone();
    let sweep = tokio::spawn(async move { state.drain().await });
    remove(&mut queue, &server, run).await.send(Ok(0)).unwrap();
    sweep.await.unwrap().unwrap();
    assert!(server.registry.lock().unwrap().runs.is_empty());
}
