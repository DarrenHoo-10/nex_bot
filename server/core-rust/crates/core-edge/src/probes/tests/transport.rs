use super::*;
use axum::{
    body::Bytes,
    extract::Request as HttpRequest,
    http::HeaderMap,
    middleware::{Next, from_fn},
};
use core_domain::domains::identity::{Proof, hex, sha};
use core_wire::{
    cut_probe::{Message, Operation, PATH},
    domains::identity::{ENVELOPE, SIGNATURE},
    internal::{RouteEnvelope, RouteTarget, Target},
};
use tokio::{net::TcpListener, sync::Notify};

#[derive(Clone)]
struct Workspace {
    cut: Uuid,
    primary: Uuid,
    run: Uuid,
    key: Key,
    removals: mpsc::Sender<oneshot::Sender<Result<u64>>>,
}

async fn workspace(
    State(w): State<Workspace>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>> {
    let proof = Proof::decode(
        headers[ENVELOPE].to_str().unwrap(),
        headers[SIGNATURE].to_str().unwrap(),
    )
    .unwrap();
    let env: RouteEnvelope = serde_json::from_slice(proof.signed().raw).unwrap();
    w.key
        .verify(
            proof.signed(),
            &env,
            RouteTarget {
                target: Target::Workspace,
                wid: w.primary,
            },
            1,
            PATH,
        )
        .unwrap();
    assert!(
        env.nonce
            .contains(&format!("~cut-probe~{}.", hex(&sha(&body))))
    );
    let Message { cut_id, operation } = serde_json::from_slice(&body).unwrap();
    assert!(cut_id == w.cut);
    let Operation::Remove { id } = operation else {
        panic!("unexpected workspace request")
    };
    assert!(id == marker(w.cut, w.run));
    let (tx, rx) = oneshot::channel();
    w.removals.send(tx).await.unwrap();
    let count = rx.await.unwrap()?;
    Ok(Json(json!({"request_id":env.request_id,"data":count})))
}

fn backend(
    state: &Server,
    run: Uuid,
) -> (Router, Key, mpsc::Receiver<oneshot::Sender<Result<u64>>>) {
    let key = Key::new(&[42; 32]).unwrap();
    let (removals, queue) = mpsc::channel(4);
    let w = Workspace {
        cut: state.cut.permit.cut_id,
        primary: state.cut.primary,
        run,
        key: key.clone(),
        removals,
    };
    (
        Router::new().route(PATH, post(workspace)).with_state(w),
        key,
        queue,
    )
}

fn post_shutdown(client: &reqwest::Client, root: &str, payload: &[u8]) -> reqwest::RequestBuilder {
    client
        .post(format!("{root}/v1/probes/shutdown"))
        .header("content-type", "application/json")
        .body(payload.to_vec())
}

#[tokio::test]
async fn signed_bridge_survives_failure_and_waits_for_the_shutdown_response() {
    let (state, requests, samples, source, binding) = window_gate::setup();
    let run = Uuid::new_v4();
    publish(&samples, run);
    seed(&state, run, true).await;
    let payload =
        serde_json::to_vec(&window_gate::close_request(&state, binding, Uuid::new_v4())).unwrap();
    let (app, key, mut removals) = backend(&state, run);
    let w = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bridge = signed::Bridge::fixture(w.local_addr().unwrap().port(), key)
        .unwrap()
        .for_channel(&state);
    let worker = tokio::spawn(async move { axum::serve(w, app).await.unwrap() });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(6))
        .build()
        .unwrap();

    // Hold the successful response after dispatch has confirmed cleanup,
    // before hyper can write the body. G and the bridge must still be here.
    let reached = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let barrier = (reached.clone(), release.clone());
    let router = state
        .clone()
        .router()
        .layer(from_fn(move |req: HttpRequest, next: Next| {
            let (reached, release) = barrier.clone();
            async move {
                let reply = next.run(req).await;
                if reply.status().is_success() {
                    reached.notify_one();
                    release.notified().await;
                }
                reply
            }
        }));
    let server =
        tokio::spawn(bridge.serve_with(requests, lifecycle::serve_router(listener, router, state)));
    window_gate::transition(&source, binding, WindowState::Closing);
    let first = tokio::spawn(post_shutdown(&client, &root, &payload).send());
    timeout(Duration::from_secs(3), removals.recv())
        .await
        .unwrap()
        .unwrap()
        .send(Err(BUSY))
        .unwrap();
    assert_eq!(first.await.unwrap().unwrap().status(), BUSY);
    assert!(!server.is_finished());
    let retry = tokio::spawn(post_shutdown(&client, &root, &payload).send());
    let removal = timeout(Duration::from_secs(3), removals.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(!server.is_finished());
    removal.send(Ok(0)).unwrap();
    timeout(Duration::from_secs(2), reached.notified())
        .await
        .unwrap();
    tokio::task::yield_now().await;
    assert!(!server.is_finished() && !retry.is_finished());
    release.notify_one();
    let reply = retry.await.unwrap().unwrap();
    assert_eq!(reply.status(), 200);
    let value: Value = serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap();
    assert_eq!(value["data"]["closed"], true);
    assert!(!server.is_finished());
    // A lost response is retriable until the controller durably seals Closed.
    release.notify_one();
    let again = post_shutdown(&client, &root, &payload)
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), 200);
    let ack: Value = serde_json::from_slice(&again.bytes().await.unwrap()).unwrap();
    assert_eq!(value["data"], ack["data"]);
    window_gate::transition(&source, binding, WindowState::Closed);
    timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(removals.is_empty());
    worker.abort();
}

#[tokio::test]
async fn deadline_and_revocation_do_not_acknowledge_unconfirmed_cleanup() {
    for revoked in [true, false] {
        let (mut state, queue, samples) = fixture();
        if !revoked {
            Arc::get_mut(&mut state).unwrap().until =
                Some(Instant::now() + Duration::from_millis(100));
        }
        let run = Uuid::new_v4();
        publish(&samples, run);
        seed(&state, run, true).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let task = tokio::spawn(lifecycle::listen(listener, state.clone()));
        if revoked {
            state.cut.permit.revoked.cancel();
        }
        assert!(
            timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
        assert_eq!(shutdown(&state).await, Err(DENIED));
        assert!(state.registry.lock().unwrap().runs.contains_key(&run));
        assert!(queue.is_empty());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn unix_probe_directory_and_signed_bridge_drain_the_real_socket() {
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    };
    use tokio::net::UnixListener;
    let base = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("p{:016x}", Uuid::new_v4().as_u128() as u64));
    fs::create_dir(&base).unwrap();
    fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
    let root = base.join("run/probes");
    fs::create_dir_all(&root).unwrap();
    let uid = root.metadata().unwrap().uid();
    let path = root.join("probes.sock");
    let lock = root.join("probes.sock.lock");
    for mode in [0o500, 0o710, 0o1700] {
        fs::set_permissions(&root, fs::Permissions::from_mode(mode)).unwrap();
        let (state, _requests, _samples) = fixture();
        assert!(
            socket::serve(Arc::into_inner(state).unwrap(), &root, uid, uid)
                .await
                .is_err()
        );
        assert!(!path.exists() && !lock.exists());
    }
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let link = base.join("link");
    symlink(base.join("run"), &link).unwrap();
    for (bad, owner) in [(&root, uid.wrapping_add(1)), (&link.join("probes"), uid)] {
        let (state, _requests, _samples) = fixture();
        assert!(
            socket::serve(Arc::into_inner(state).unwrap(), bad, owner, uid)
                .await
                .is_err()
        );
        assert!(!path.exists() && !lock.exists());
    }
    fs::remove_file(link).unwrap();
    let other = UnixListener::bind(&path).unwrap();
    let (state, _requests, _samples) = fixture();
    assert!(
        socket::serve(Arc::into_inner(state).unwrap(), &root, uid, uid)
            .await
            .is_err()
    );
    assert!(path.exists());
    drop(other); // stale socket, safe to replace
    let (state, requests, samples, source, binding) = window_gate::setup();
    let run = Uuid::new_v4();
    publish(&samples, run);
    seed(&state, run, true).await;
    let payload =
        serde_json::to_vec(&window_gate::close_request(&state, binding, Uuid::new_v4())).unwrap();
    let (app, key, mut queue) = backend(&state, run);
    let workspace = base.join("w.sock");
    let w = UnixListener::bind(&workspace).unwrap();
    let worker = tokio::spawn(async move { axum::serve(w, app).await.unwrap() });
    let bridge = signed::Bridge::private(&workspace, key)
        .unwrap()
        .for_channel(&state);
    let dir = root.clone();
    let task = tokio::spawn(async move {
        bridge
            .serve_with(
                requests,
                socket::transport_fixture(Arc::into_inner(state).unwrap(), &dir, uid),
            )
            .await
    });
    timeout(Duration::from_secs(3), async {
        while !path
            .symlink_metadata()
            .is_ok_and(|m| m.uid() == uid && m.mode() & 0o7777 == 0o600)
            || tokio::net::UnixStream::connect(&path).await.is_err()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .unix_socket(path.clone())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    window_gate::transition(&source, binding, WindowState::Closing);
    for success in [false, true] {
        let reply = tokio::spawn(post_shutdown(&client, "http://localhost", &payload).send());
        let deletion = timeout(Duration::from_secs(3), queue.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(path.exists() && !task.is_finished());
        deletion
            .send(if success { Ok(0) } else { Err(BUSY) })
            .unwrap();
        let response = reply.await.unwrap().unwrap();
        if success {
            let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
            assert_eq!(body["data"]["closed"], true);
        } else {
            assert_eq!(response.status(), BUSY);
            assert!(path.exists());
        }
    }
    window_gate::transition(&source, binding, WindowState::Closed);
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!path.exists() && queue.is_empty());
    worker.abort();
    fs::remove_file(workspace).unwrap();
    fs::remove_file(lock).unwrap();
    fs::remove_dir(root).unwrap();
    fs::remove_dir(base.join("run")).unwrap();
    fs::remove_dir(base).unwrap();
}

#[tokio::test]
async fn dropping_listener_revokes_existing_channel_and_ends_its_pending_drain() {
    let (state, mut queue, samples) = fixture();
    let run = Uuid::new_v4();
    publish(&samples, run);
    seed(&state, run, true).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let serving = tokio::spawn(lifecycle::listen(listener, state.clone()));
    let payload = serde_json::to_vec(&input(&state, run, json!({}))).unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let req = tokio::spawn(post_shutdown(&client, &format!("http://{address}"), &payload).send());
    let _held = remove(&mut queue, &state, run).await;
    serving.abort();
    assert!(serving.await.unwrap_err().is_cancelled());
    assert!(state.stop.is_cancelled() && state.listener_gone.is_cancelled());
    assert_eq!(
        call(state.clone(), "open", Uuid::new_v4(), json!({})).await,
        Err(DENIED)
    );
    let response = timeout(Duration::from_secs(2), req).await.unwrap().unwrap();
    assert!(!response.is_ok_and(|r| r.status().is_success()));
    assert!(state.registry.lock().unwrap().runs.contains_key(&run));
}
