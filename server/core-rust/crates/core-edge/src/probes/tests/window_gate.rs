use super::*;
type Source = Arc<Mutex<Option<ProbeWindow>>>;

fn binding(server: &Server) -> ProbeWindow {
    ProbeWindow {
        version: 1,
        cut_id: server.cut.permit.cut_id,
        cut_epoch: server.cut.permit.cut_epoch,
        host_boot: Uuid::new_v4(),
        boot: Uuid::new_v4(),
        issued_ms: now() - 1000,
        probe_deadline_ms: server.cut.probe_deadline_ms.unwrap(),
        state: WindowState::Open,
    }
}

fn reader(source: &Source) -> ReadWindow {
    let source = source.clone();
    Arc::new(move || *source.lock().unwrap())
}

pub(super) fn setup() -> (Server, Queue, watch::Sender<Sample>, Source, ProbeWindow) {
    let (state, queue, samples) = fixture();
    let w = binding(&state);
    let source = Arc::new(Mutex::new(Some(w)));
    let mut channel = Arc::into_inner(state)
        .unwrap()
        .bind_window(reader(&source))
        .unwrap();
    // TCP/in-memory fixtures have no Unix path. socket::serve installs its
    // own live descriptor check when serving the real listener.
    channel.listener_check = Some(Arc::new(|| true));
    (Arc::new(channel), queue, samples, source, w)
}

pub(super) fn transition(source: &Source, w: ProbeWindow, state: WindowState) {
    *source.lock().unwrap() = Some(ProbeWindow { state, ..w });
}

pub(super) fn close_request(state: &Server, w: ProbeWindow, id: Uuid) -> Input {
    let mut j = input(state, id, json!({"boot":w.boot,"host_boot":w.host_boot}));
    j.step = "archive".into();
    j
}

async fn archive(state: Server, req: Input) -> Result<Value> {
    let Json(reply) = dispatch(State(state), Path("shutdown".into()), Json(req)).await?;
    Ok(reply)
}

#[tokio::test]
async fn only_archive_closing_can_drain_and_replay_the_confirmed_receipt() {
    let (state, mut queue, samples, source, w) = setup();
    let run = Uuid::new_v4();
    publish(&samples, run);
    let details = seed(&state, run, true).await;
    let request = Uuid::new_v4();
    let shutdown = || archive(state.clone(), close_request(&state, w, request));
    assert!(matches!(shutdown().await, Err(DENIED)));
    assert!(!state.closing().unwrap());
    assert!(call(state.clone(), "measure", run, json!({})).await.is_ok());
    transition(&source, w, WindowState::Closing);
    for step in ["observe", "complete"] {
        let mut wrong = close_request(&state, w, request);
        wrong.step = step.into();
        assert!(matches!(archive(state.clone(), wrong).await, Err(DENIED)));
    }
    let mut wrong = close_request(&state, w, request);
    wrong.details["boot"] = json!(Uuid::new_v4());
    assert!(matches!(archive(state.clone(), wrong).await, Err(DENIED)));
    assert_eq!(call(state.clone(), "read", run, details).await, Err(DENIED));
    for op in ["open", "measure", "close"] {
        assert_eq!(
            call(state.clone(), op, Uuid::new_v4(), json!({})).await,
            Err(DENIED)
        );
    }
    assert!(queue.is_empty());
    let first = tokio::spawn(archive(state.clone(), close_request(&state, w, request)));
    remove(&mut queue, &state, run)
        .await
        .send(Err(BUSY))
        .unwrap();
    assert_eq!(first.await.unwrap(), Err(BUSY));
    assert!(!state.stop.is_cancelled() && !state.registry.lock().unwrap().acknowledged);
    let retry = tokio::spawn(archive(state.clone(), close_request(&state, w, request)));
    remove(&mut queue, &state, run).await.send(Ok(0)).unwrap();
    let valid = retry.await.unwrap().unwrap();
    assert_eq!(valid["run"], json!(request));
    assert_eq!(
        valid["data"],
        json!({"boot":w.boot,"host_boot":w.host_boot,"listener_pid":std::process::id(),
        "closed":true,"remaining_rows":0,"live_sessions":0})
    );
    assert!(!state.stop.is_cancelled());
    let replay = shutdown().await.unwrap();
    assert_eq!(replay["data"], valid["data"]);
    assert!(queue.is_empty());
    transition(&source, w, WindowState::Closed);
    assert_eq!(shutdown().await, Err(DENIED));
    transition(&source, w, WindowState::Open);
    assert!(!state.active());
}

#[tokio::test]
async fn closing_keeps_only_original_run_cleanup_and_never_reauthorizes() {
    let (state, mut queue, _samples, source, w) = setup();
    let run = Uuid::new_v4();
    seed(&state, run, true).await;
    transition(&source, w, WindowState::Closing);
    let task = tokio::spawn(call(state.clone(), "close", run, json!({})));
    remove(&mut queue, &state, run).await.send(Ok(0)).unwrap();
    let proof = task.await.unwrap().unwrap();
    assert_eq!(
        call(state.clone(), "close", run, json!({})).await.unwrap(),
        proof
    );
    transition(&source, w, WindowState::Open);
    assert_eq!(
        call(state.clone(), "open", run, json!({})).await,
        Err(DENIED)
    );
    assert!(!state.active() && queue.is_empty());
}

#[tokio::test]
async fn window_cannot_extend_or_resume_after_loss_or_generation_change() {
    let (server, _queue, _samples) = fixture();
    let w = binding(&server);
    let source = Arc::new(Mutex::new(None));
    assert!(window::Gate::start(&server.cut, reader(&source)).is_none());
    for invalid in [
        ProbeWindow { version: 2, ..w },
        ProbeWindow {
            cut_id: Uuid::new_v4(),
            ..w
        },
        ProbeWindow { cut_epoch: 2, ..w },
        ProbeWindow {
            state: WindowState::Closing,
            ..w
        },
        ProbeWindow {
            state: WindowState::Closed,
            ..w
        },
        ProbeWindow {
            boot: Uuid::nil(),
            ..w
        },
        ProbeWindow {
            host_boot: Uuid::nil(),
            ..w
        },
        ProbeWindow {
            issued_ms: now() + 30_000,
            ..w
        },
        ProbeWindow {
            issued_ms: w.probe_deadline_ms - MAX_WINDOW_MS - 1,
            ..w
        },
        ProbeWindow {
            probe_deadline_ms: w.probe_deadline_ms + 1,
            ..w
        },
    ] {
        *source.lock().unwrap() = Some(invalid);
        assert!(window::Gate::start(&server.cut, reader(&source)).is_none());
    }
    for replaced in [
        None,
        Some(ProbeWindow {
            boot: Uuid::new_v4(),
            ..w
        }),
        Some(ProbeWindow {
            host_boot: Uuid::new_v4(),
            ..w
        }),
        Some(ProbeWindow {
            probe_deadline_ms: w.probe_deadline_ms + 1,
            ..w
        }),
        Some(ProbeWindow {
            issued_ms: w.issued_ms + 1,
            ..w
        }),
    ] {
        *source.lock().unwrap() = Some(w);
        let gate = window::Gate::start(&server.cut, reader(&source)).unwrap();
        *source.lock().unwrap() = replaced;
        assert!(gate.current() == WindowState::Closed);
        *source.lock().unwrap() = Some(w);
        assert!(gate.current() == WindowState::Closed);
    }
}

#[test]
fn an_already_used_cut_cannot_be_reopened_after_listener_restart() {
    use std::fs::OpenOptions;
    let path = std::env::temp_dir().join(format!("probe-window-{}", Uuid::new_v4()));
    let mut lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    let cut = Uuid::new_v4();
    window::consume(&mut lock, cut).unwrap();
    drop(lock);
    let mut lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    assert_eq!(
        window::consume(&mut lock, cut).unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    window::consume(&mut lock, Uuid::new_v4()).unwrap();
    assert!(window::consume(&mut lock, cut).is_err());
    lock.set_len(3).unwrap();
    assert!(window::consume(&mut lock, Uuid::new_v4()).is_err());
    drop(lock);
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn a_closed_window_without_a_receipt_is_not_success_even_with_no_runs() {
    let (state, queue, _samples, source, w) = setup();
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = tokio::spawn(lifecycle::listen(socket, state.clone()));
    transition(&source, w, WindowState::Closed);
    assert!(
        timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert!(queue.is_empty() && !state.registry.lock().unwrap().acknowledged);
}

#[tokio::test]
async fn queued_create_and_cleanup_are_rechecked_at_the_signed_bridge() {
    for mode in [WindowState::Open, WindowState::Closing, WindowState::Closed] {
        let (state, requests, _samples, source, w) = setup();
        let backend = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bridge = signed::Bridge::fixture(
            backend.local_addr().unwrap().port(),
            Key::new(&[44; 32]).unwrap(),
        )
        .unwrap()
        .for_channel(&state);
        let id = marker(w.cut_id, Uuid::new_v4());
        let job = tokio::spawn(bridge.run(requests));
        transition(&source, w, mode);
        if mode == WindowState::Open {
            state.cut.permit.revoked.cancel();
        }
        assert!(matches!(
            state.ports.create_completed(&id).await,
            Err(DENIED)
        ));
        if mode == WindowState::Closing {
            state.lease_revoked.cancel();
        }
        assert_eq!(state.ports.delete_and_count(&id).await, Err(DENIED));
        assert!(
            timeout(Duration::from_millis(20), backend.accept())
                .await
                .is_err()
        );
        drop(state);
        job.await.unwrap();
    }
}

#[tokio::test]
async fn a_lost_window_after_cleanup_is_not_a_durable_close() {
    let (state, queue, _samples, source, w) = setup();
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = tokio::spawn(lifecycle::listen(socket, state.clone()));
    transition(&source, w, WindowState::Closing);
    let input = close_request(&state, w, Uuid::new_v4());
    let ack = archive(state.clone(), input).await.unwrap();
    assert_eq!(ack["data"]["remaining_rows"], 0);
    *source.lock().unwrap() = None;
    assert!(
        timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert!(!state.active() && queue.is_empty());
}

#[test]
fn window_wire_rejects_duplicate_unknown_and_missing_fields() {
    let (state, _queue, _samples) = fixture();
    let w = binding(&state);
    let raw = serde_json::to_string(&w).unwrap();
    assert!(serde_json::from_str::<ProbeWindow>(&raw).unwrap() == w);
    for extra in [r#""state":"open""#, r#""other":0"#] {
        let bad = format!("{{{extra},{}", &raw[1..]);
        assert!(serde_json::from_str::<ProbeWindow>(&bad).is_err());
    }
    let fields = json!(w);
    for key in fields.as_object().unwrap().keys() {
        let mut missing = fields.clone();
        missing.as_object_mut().unwrap().remove(key);
        assert!(serde_json::from_value::<ProbeWindow>(missing).is_err());
    }
}

#[tokio::test]
async fn archive_retry_is_bound_to_one_controller_run_and_current_listener() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (mut state, mut queue, _samples, source, w) = setup();
    let pinned = Arc::new(AtomicBool::new(true));
    let current = pinned.clone();
    Arc::get_mut(&mut state).unwrap().listener_check =
        Some(Arc::new(move || current.load(Ordering::SeqCst)));
    let business = Uuid::new_v4();
    let retired = Uuid::new_v4();
    let run = Uuid::new_v4();
    seed(&state, business, true).await;
    seed(&state, retired, false).await;
    transition(&source, w, WindowState::Closing);
    call(state.clone(), "close", retired, json!({}))
        .await
        .unwrap();
    assert_eq!(
        archive(state.clone(), close_request(&state, w, retired)).await,
        Err(DENIED)
    );
    let wrong_run = || archive(state.clone(), close_request(&state, w, Uuid::new_v4()));
    let request = || archive(state.clone(), close_request(&state, w, run));
    assert_eq!(
        archive(state.clone(), close_request(&state, w, business)).await,
        Err(DENIED)
    );
    let mut bad = close_request(&state, w, Uuid::new_v4());
    bad.details["host_boot"] = json!(Uuid::new_v4());
    assert_eq!(archive(state.clone(), bad).await, Err(DENIED));
    let mut bad = close_request(&state, w, Uuid::new_v4());
    bad.details["listener_pid"] = json!(std::process::id().wrapping_add(1));
    assert_eq!(archive(state.clone(), bad).await, Err(DENIED));
    pinned.store(false, Ordering::SeqCst);
    assert_eq!(wrong_run().await, Err(DENIED));
    assert!(state.registry.lock().unwrap().shutdown_run.is_none());
    pinned.store(true, Ordering::SeqCst);
    let first = tokio::spawn(request());
    let pending = remove(&mut queue, &state, business).await;
    assert_eq!(wrong_run().await, Err(DENIED));
    let mut second = Box::pin(request());
    tokio::select! {
        biased;
        _ = &mut second => panic!("second shutdown skipped the in-flight cleanup"),
        _ = tokio::task::yield_now() => (),
    }
    pending.send(Err(BUSY)).unwrap();
    assert_eq!(first.await.unwrap(), Err(BUSY));
    assert_eq!(second.await, Err(BUSY));
    assert_eq!(wrong_run().await, Err(DENIED));
    let retry = tokio::spawn(request());
    let pending = remove(&mut queue, &state, business).await;
    pinned.store(false, Ordering::SeqCst);
    pending.send(Ok(0)).unwrap();
    assert_eq!(retry.await.unwrap(), Err(DENIED));
    assert!(!state.registry.lock().unwrap().acknowledged);
    pinned.store(true, Ordering::SeqCst);
    let first = request().await.unwrap();
    assert_eq!(first["run"], json!(run));
    assert_eq!(first["data"]["listener_pid"], std::process::id());
    assert_eq!(wrong_run().await, Err(DENIED));
    tokio::time::sleep(Duration::from_millis(25)).await;
    let before = now();
    let again = request().await.unwrap();
    assert_eq!(first["data"], again["data"]);
    assert!(again["observed_ms"].as_i64().unwrap() >= before);
    assert!(again["observed_ms"].as_i64() > first["observed_ms"].as_i64());
    assert!(queue.is_empty());
    state.lease_revoked.cancel();
    assert_eq!(request().await, Err(DENIED));
}

#[tokio::test]
async fn raw_shutdown_details_reject_duplicate_keys_before_the_run_is_pinned() {
    let (state, queue, _samples, source, w) = setup();
    let valid = serde_json::to_string(&close_request(&state, w, Uuid::new_v4())).unwrap();
    let details = serde_json::to_string(&json!({"boot":w.boot,"host_boot":w.host_boot})).unwrap();
    assert!(valid.contains(&details));
    transition(&source, w, WindowState::Closing);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(lifecycle::listen(listener, state.clone()));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(4))
        .build()
        .unwrap();
    let send = |raw: String| {
        client
            .post(format!("http://{address}/v1/probes/shutdown"))
            .header("content-type", "application/json")
            .body(raw)
            .send()
    };
    for raw in [
        valid.replace(
            &details,
            &format!(r#"{{"boot":"{}",{}"#, w.boot, &details[1..]),
        ),
        valid.replace(
            &details,
            &format!(r#"{{"host_\u0062oot":"{}",{}"#, w.host_boot, &details[1..]),
        ),
        valid.replace(&details, "{}"),
        valid.replace(r#""rollback_id":null,"#, ""),
        valid.replace(
            r#""step":"archive""#,
            r#""step":"observe","step":"archive""#,
        ),
    ] {
        assert!(send(raw).await.unwrap().status().is_client_error());
        assert!(state.registry.lock().unwrap().shutdown_run.is_none());
    }
    let ok = send(valid).await.unwrap();
    assert_eq!(ok.status(), 200);
    let reply: Value = serde_json::from_slice(&ok.bytes().await.unwrap()).unwrap();
    assert_eq!(reply["data"]["remaining_rows"], 0);
    assert_eq!(reply["data"]["live_sessions"], 0);
    transition(&source, w, WindowState::Closed);
    timeout(Duration::from_secs(4), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(queue.is_empty());
}

#[test]
fn clock_corrections_use_a_fixed_high_water_and_never_extend_the_window() {
    let (mut state, _queue, _samples) = fixture();
    let mut w = binding(&state);
    let start = Instant::now();
    w.probe_deadline_ms = w.issued_ms + MAX_WINDOW_MS;
    Arc::get_mut(&mut state).unwrap().cut.probe_deadline_ms = Some(w.probe_deadline_ms);
    let source = Arc::new(Mutex::new(Some(w)));
    let start_at = |at| window::Gate::start_at(&state.cut, reader(&source), || (at, start));
    let issued = w.issued_ms;
    assert!(deadline_at(&state.cut, issued - 1, start).is_some());
    assert!(start_at(issued - CLOCK_TOLERANCE_MS - 1).is_none());
    let g = start_at(issued - 1).unwrap();
    assert_eq!(g.observe(|| (issued - 1, start)), WindowState::Closed);
    assert_eq!(g.observe(|| (issued, start)), WindowState::Open);
    let high = issued + 10_000;
    for at in [high, high - 1, high - 3_000, high - CLOCK_TOLERANCE_MS] {
        assert_eq!(g.observe(|| (at, start)), WindowState::Open);
    }
    assert_eq!(
        g.observe(|| (high - CLOCK_TOLERANCE_MS - 1, start)),
        WindowState::Closed
    );
    assert_eq!(g.observe(|| (high, start)), WindowState::Closed);
    assert!(!g.confirmed_closed());
    let g = start_at(issued - 1).unwrap();
    let end = start + Duration::from_millis(MAX_WINDOW_MS as u64);
    assert_eq!(
        g.observe(|| (w.probe_deadline_ms - 1, end)),
        WindowState::Closed
    );
    let g = start_at(issued).unwrap();
    assert_eq!(
        g.observe(|| (w.probe_deadline_ms, start)),
        WindowState::Closed
    );
    assert_eq!(
        g.observe(|| (w.probe_deadline_ms - 1, start)),
        WindowState::Closed
    );
}

#[tokio::test]
async fn deadline_before_next_monitor_tick_can_only_confirm_an_existing_ack() {
    for fault in ["ok", "missing_ack", "changed", "not_closed", "revoked"] {
        let (state, queue, _samples) = fixture();
        let mut w = binding(&state);
        w.probe_deadline_ms = now() + 350;
        let mut channel = Arc::into_inner(state).unwrap();
        channel.cut.probe_deadline_ms = Some(w.probe_deadline_ms);
        let source = Arc::new(Mutex::new(Some(w)));
        let mut channel = channel.bind_window(reader(&source)).unwrap();
        channel.listener_check = Some(Arc::new(|| true));
        let state = Arc::new(channel);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let task = tokio::spawn(lifecycle::listen(listener, state.clone()));
        transition(&source, w, WindowState::Closing);
        let run = Uuid::new_v4();
        if fault != "missing_ack" {
            let ack = archive(state.clone(), close_request(&state, w, run))
                .await
                .unwrap();
            assert!(ack["observed_ms"].as_i64().unwrap() < w.probe_deadline_ms);
        } else {
            assert_eq!(state.window(), WindowState::Closing);
        }
        let mut closed = w;
        if fault == "changed" {
            closed.boot = Uuid::new_v4();
        }
        if fault != "not_closed" {
            transition(&source, closed, WindowState::Closed);
        }
        if fault == "revoked" {
            state.lease_revoked.cancel();
        }
        let result = timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.is_ok(), fault == "ok", "{fault}");
        assert_eq!(
            archive(state.clone(), close_request(&state, w, run)).await,
            Err(DENIED)
        );
        assert!(queue.is_empty());
    }
}

async fn active_edge(db: &core_store::postgres::fixture::Database) -> Authority {
    use sqlx::Executor;
    db.admin
        .execute(
            "UPDATE control.workspace SET legacy_key='edge' WHERE legacy_key='one';
         SELECT control.provision(wid,login,'edge') FROM control.principal WHERE purpose='edge'",
        )
        .await
        .unwrap();
    let edge = db.edge_store().await;
    let context = core_store::test_support::workspace(db.wid, 1).0;
    let fence = context
        .claim(&edge, &core_store::postgres::fixture::call())
        .await
        .unwrap();
    Authority {
        edge,
        context,
        fence,
    }
}

fn for_edge(auth: &Authority, w: ProbeWindow, source: &Source) -> Channel<Live> {
    let permit = Permit {
        wid: auth.context.wid(),
        cut_id: w.cut_id,
        cut_epoch: w.cut_epoch,
        revoked: CancellationToken::new(),
    };
    let cut = Cut {
        permit,
        primary: Uuid::new_v4(),
        release: "test".into(),
        frozen: BTreeMap::new(),
        probe_deadline_ms: Some(w.probe_deadline_ms),
    };
    let (state, _queue, _samples) = fixture_with(
        cut,
        Some(Authority {
            edge: auth.edge.clone(),
            context: auth.context.clone(),
            fence: auth.fence.clone(),
        }),
    );
    Arc::into_inner(state)
        .unwrap()
        .bind_window(reader(source))
        .unwrap()
}

#[tokio::test]
async fn real_edge_first_use_is_not_recovered_from_files_or_from_a_committed_row() {
    use sqlx::Executor;
    core_store::postgres::fixture::isolated(|db|async move {
        let auth=active_edge(&db).await;
        let mut w=binding(&fixture().0);
        w.cut_id=db.cut;
        let source=Arc::new(Mutex::new(Some(w)));
        let channel=for_edge(&auth,w,&source);
        channel.wait_for_issue().await.unwrap();
        channel.consume_window().await.unwrap();
        // Simulate interruption immediately after the PG commit, before
        // creating anything on disk or accepting the first connection.
        drop(channel);
        for replacement in [w,ProbeWindow{boot:Uuid::new_v4(),host_boot:Uuid::new_v4(),..w}] {
            transition(&source,replacement,WindowState::Open);
            let channel=for_edge(&auth,replacement,&source);
            let err=channel.consume_window().await.unwrap_err();
            assert_eq!(err.kind(),std::io::ErrorKind::AlreadyExists);
        }
        auth.edge.validate(&auth.context,&auth.fence).await.unwrap();
        assert!(!auth.edge.revoked().is_cancelled());
        // If EXECUTE was lost, do not report that an older row was consumed.
        db.admin.execute("DO $$ DECLARE r name; BEGIN
           SELECT login INTO STRICT r FROM control.principal WHERE purpose='edge';
           EXECUTE format('REVOKE EXECUTE ON FUNCTION control.consume_probe(uuid,bigint,uuid,uuid,bigint,bigint,uuid,bigint) FROM %I',r);
           END $$").await.unwrap();
        transition(&source,w,WindowState::Open);
        let channel=for_edge(&auth,w,&source);
        assert_eq!(channel.consume_window().await.unwrap_err().kind(),std::io::ErrorKind::PermissionDenied);
        auth.edge.validate(&auth.context,&auth.fence).await.unwrap();
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM control.probe_use").fetch_one(&db.admin).await.unwrap(),1);
    }).await;
}

#[tokio::test]
async fn closed_or_revoked_before_first_use_does_not_consume() {
    core_store::postgres::fixture::isolated(|db| async move {
        let auth = active_edge(&db).await;
        let mut w = binding(&fixture().0);
        w.cut_id = db.cut;
        let source = Arc::new(Mutex::new(Some(w)));
        for phase in [WindowState::Open, WindowState::Closing, WindowState::Closed] {
            transition(&source, w, WindowState::Open);
            let channel = for_edge(&auth, w, &source);
            transition(&source, w, phase);
            if phase == WindowState::Open {
                channel.cut.permit.revoked.cancel();
            }
            assert!(channel.consume_window().await.is_err());
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM control.probe_use")
                .fetch_one(&db.admin)
                .await
                .unwrap(),
            0
        );
        auth.edge
            .validate(&auth.context, &auth.fence)
            .await
            .unwrap();
    })
    .await;
}

#[cfg(unix)]
#[tokio::test]
async fn real_listener_after_consumption_never_rebinds_when_lock_is_truncated_missing_or_replaced()
{
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
    };
    core_store::postgres::fixture::isolated(|db| async move {
        let auth = active_edge(&db).await;
        let mut w = binding(&fixture().0);
        w.cut_id = db.cut;
        let source = Arc::new(Mutex::new(Some(w)));
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("p{:016x}", Uuid::new_v4().as_u128() as u64));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let uid = root.metadata().unwrap().uid();
        let lock = root.join("probes.sock.lock");
        let path = root.join("probes.sock");
        let dir = root.clone();
        let channel = for_edge(&auth, w, &source);
        let job = tokio::spawn(async move { socket::serve(channel, &dir, uid, uid).await });
        timeout(Duration::from_secs(4), async {
            while tokio::net::UnixStream::connect(&path).await.is_err() {
                assert!(!job.is_finished());
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM control.probe_use")
                .fetch_one(&db.admin)
                .await
                .unwrap(),
            1
        );
        job.abort();
        assert!(job.await.unwrap_err().is_cancelled());
        assert!(!path.exists());
        for change in ["truncate", "unlink", "replace"] {
            match change {
                "truncate" => fs::OpenOptions::new()
                    .write(true)
                    .open(&lock)
                    .unwrap()
                    .set_len(0)
                    .unwrap(),
                "unlink" => fs::remove_file(&lock).unwrap(),
                _ => {
                    fs::remove_file(&lock).unwrap();
                    fs::write(&lock, [1u8; 16]).unwrap();
                    fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
                }
            }
            let err = timeout(
                Duration::from_secs(3),
                socket::serve(for_edge(&auth, w, &source), &root, uid, uid),
            )
            .await
            .unwrap()
            .unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
            assert!(!path.exists());
        }
        auth.edge
            .validate(&auth.context, &auth.fence)
            .await
            .unwrap();
        fs::remove_file(lock).unwrap();
        fs::remove_dir(root).unwrap();
    })
    .await;
}

#[tokio::test]
async fn a_failed_commit_never_opens_the_channel_or_retries_the_consume() {
    use sqlx::Executor;
    core_store::postgres::fixture::isolated(|db|async move {
        let auth=active_edge(&db).await;
        // The function returns true, but the deferred constraint rejects
        // COMMIT. A sequence counts attempts even across rollback.
        db.admin.execute("CREATE SEQUENCE control.test_probe_attempt;
            CREATE FUNCTION control.test_probe_commit() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER
            SET search_path=pg_catalog,pg_temp AS $$
            BEGIN
              PERFORM nextval('control.test_probe_attempt');
              RAISE EXCEPTION 'fixture commit rejected';
            END $$;
            REVOKE ALL ON FUNCTION control.test_probe_commit() FROM PUBLIC;
            CREATE CONSTRAINT TRIGGER test_commit AFTER INSERT ON control.probe_use
                DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION control.test_probe_commit()").await.unwrap();
        let mut w=binding(&fixture().0);
        w.cut_id=db.cut;
        let source=Arc::new(Mutex::new(Some(w)));
        let channel=for_edge(&auth,w,&source);
        let err=channel.consume_window().await.unwrap_err();
        assert_eq!(err.to_string(),"probe commit unconfirmed");
        let once:bool=sqlx::query_scalar("SELECT is_called AND last_value=1
           AND NOT EXISTS(SELECT FROM control.probe_use)
           AND NOT EXISTS(SELECT FROM control.authority WHERE first_write_at IS NOT NULL)
           FROM control.test_probe_attempt").fetch_one(&db.admin).await.unwrap();
        assert!(once);
        auth.edge.validate(&auth.context,&auth.fence).await.unwrap();
    }).await;
}

#[tokio::test]
async fn site_seal_requires_the_live_listeners_own_ack_and_does_not_revoke_service() {
    use core_domain::site::{Mode, Permit as SitePermit, WindowGuard};
    for fault in [
        "ok",
        "missing",
        "replaced",
        "no_ack",
        "writer_lost",
        "service_stopped",
    ] {
        let (state, queue, _samples) = fixture();
        let w = binding(&state);
        let permit = SitePermit {
            mode: Mode::Workspace,
            cut_id: w.cut_id,
            epoch: w.cut_epoch,
            host_boot: w.host_boot,
            boot: w.boot,
        };
        let at = std::time::Instant::now();
        let initial = serde_json::to_vec(&w).unwrap();
        let guard = WindowGuard::at_start(permit, &initial, now(), at).unwrap();
        let source = Arc::new(Mutex::new((guard, initial)));
        let read: ReadWindow = {
            let source = source.clone();
            Arc::new(move || {
                let mut locked = source.lock().unwrap();
                let (guard, bytes) = &mut *locked;
                let phase = guard.observe(bytes, now(), std::time::Instant::now())?;
                ProbeWindow::from_site(permit, (phase, guard.issued_ms(), guard.deadline_ms()))
            })
        };
        let mut channel = Arc::into_inner(state).unwrap().bind_window(read).unwrap();
        channel.listener_check = Some(Arc::new(|| true));
        let service = CancellationToken::new();
        let admission = service.child_token();
        channel.cut.permit.revoked = service.child_token();
        let state = Arc::new(channel);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let task = tokio::spawn(lifecycle::listen(listener, state.clone()));
        let closing = ProbeWindow {
            state: WindowState::Closing,
            ..w
        };
        source.lock().unwrap().1 = serde_json::to_vec(&closing).unwrap();
        assert_eq!(state.window(), WindowState::Closing);
        let id = Uuid::new_v4();
        if fault != "no_ack" {
            let ack = archive(state.clone(), close_request(&state, w, id))
                .await
                .unwrap();
            assert!(ack["observed_ms"].as_i64().unwrap() < w.probe_deadline_ms);
        }
        let mut closed = ProbeWindow {
            state: WindowState::Closed,
            ..w
        };
        if fault == "replaced" {
            closed.boot = Uuid::new_v4();
        }
        let bytes = if fault == "missing" {
            Vec::new()
        } else {
            serde_json::to_vec(&closed).unwrap()
        };
        {
            // The service monitor may read the terminal file before G.
            let mut locked = source.lock().unwrap();
            assert_eq!(
                locked.0.phase(&bytes, now(), std::time::Instant::now()),
                core_domain::site::Phase::Closed
            );
            locked.1 = bytes;
        }
        admission.cancel();
        if fault == "writer_lost" {
            state.lease_revoked.cancel();
        }
        if fault == "service_stopped" {
            service.cancel();
        }
        assert!(!state.active());
        assert!(
            archive(state.clone(), close_request(&state, w, id))
                .await
                .is_err()
        );
        let exit = timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(exit.is_ok(), fault == "ok", "{fault}");
        assert_eq!(service.is_cancelled(), fault == "service_stopped");
        assert!(queue.is_empty());
    }
}
