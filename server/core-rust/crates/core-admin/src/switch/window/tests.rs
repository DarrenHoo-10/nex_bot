use super::*;

fn state(host: Uuid) -> State {
    let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"test"), 8).unwrap();
    s.switched = true;
    s.next = Step::StartPublic;
    s.intent();
    s.probe_window.as_mut().unwrap().host_boot = Some(host);
    s
}

#[test]
fn window_binding_and_absolute_deadline_exclude_reboots_and_returns() {
    let host = Uuid::new_v4();
    let mut s = state(host);
    let marker = Marker::from_state(&s).unwrap();
    assert!(marker.live(host, marker.issued_ms));
    assert!(!marker.live(host, marker.issued_ms - 1));
    assert!(!marker.live(host, marker.probe_deadline_ms));
    assert!(!marker.live(Uuid::new_v4(), marker.issued_ms));
    let mut serialized = serde_json::to_value(marker).unwrap();
    assert_eq!(serialized.as_object().unwrap().len(), 8);
    assert_eq!(serialized["state"], "open");
    serialized["extra"] = serde_json::json!(0);
    assert!(serde_json::from_value::<Marker>(serialized).is_err());
    let mut longer = s.clone();
    longer.probe_window.as_mut().unwrap().probe_deadline_ms += 1;
    assert!(Marker::from_state(&longer).is_err());
    s.begin_return();
    assert_eq!(s.probe_window.unwrap().boot, marker.boot);
    assert!(Marker::from_state(&s).is_err());
}

#[cfg(windows)]
#[test]
fn closing_requires_archive_and_receipt_before_sealing_the_original_window() {
    let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let base = tmp.path();
    let root = base.join("control");
    let dir = base.join("permits");
    files::directory(&root).unwrap();
    files::directory(&dir).unwrap();
    let host = Uuid::new_v4();
    let mut s = state(host);
    let batch = files::generation(&root, &s).unwrap();
    let grant = |kind: &str, s: &State| {
        fs::write(
            dir.join("first-cut"),
            format!("{kind} {} {} {host} {}\n", s.cut_id, s.cut_epoch, s.boot),
        )
        .unwrap()
    };
    grant("gateway", &s);
    reserve(&root, &s).unwrap();
    issue(base, &s, host).unwrap();
    let issued = marker(&dir).unwrap().unwrap();
    issue(base, &s, host).unwrap();
    assert_eq!(marker(&dir).unwrap(), Some(issued));
    assert!(issue(base, &s, Uuid::new_v4()).is_err());
    assert_eq!(permit(base, &s, host), Ok(Permit::Gateway));
    grant("workspace", &s);
    s.next = Step::Observe;
    assert!(close_with(&root, &s, host, |_| panic!()).is_err());
    assert_eq!(marker(&dir).unwrap(), Some(issued));
    s.next = Step::Archive;
    let mut run = Uuid::nil();
    assert_eq!(
        close_with(&root, &s, host, |request| {
            assert_eq!(marker(&dir)?.unwrap().state, Stage::Closing);
            assert_eq!(request["step"], "archive");
            assert_eq!(
                request["details"],
                serde_json::json!({"boot":s.boot,"host_boot":host})
            );
            run = serde_json::from_value(request["run"].clone()).unwrap();
            let pinned: Issued = files::json(&batch.join("probe-issued.json"))?;
            listener(&batch, &pinned, Some((321, 4, 81)))?;
            Err(Failure::Health)
        }),
        Err(Failure::Health)
    );
    let receipt = |run| Receipt {
        cut_id: s.cut_id,
        epoch: s.cut_epoch,
        wid: s.wid,
        run,
        release: s.release.clone(),
        observed_ms: now(),
        data: Closed {
            closed: true,
            boot: s.boot,
            host_boot: host,
            listener_pid: 321,
            remaining_rows: 0,
            live_sessions: 0,
        },
    };
    assert!(close_with(&root, &s, host, |_| Ok(receipt(Uuid::new_v4()))).is_err());
    let pinned: Issued = files::json(&batch.join("probe-issued.json")).unwrap();
    assert_eq!(
        listener(&batch, &pinned, Some((321, 4, 82))),
        Err(Failure::Uncertain)
    );
    assert_eq!(
        listener(&batch, &pinned, Some((322, 4, 81))),
        Err(Failure::Uncertain)
    );
    let wrong = |_| {
        let mut bad = receipt(run);
        bad.data.listener_pid += 1;
        Ok(bad)
    };
    assert_eq!(close_with(&root, &s, host, wrong), Err(Failure::Uncertain));
    assert!(!batch.join("probe-closed.json").exists());
    assert_eq!(
        close_with(&root, &s, host, |_| {
            grant("hold", &s);
            Ok(receipt(run))
        }),
        Err(Failure::Uncertain)
    );
    grant("workspace", &s);
    assert!(!batch.join("probe-closed.json").exists());
    assert!(close_with(&root, &s, Uuid::new_v4(), |_| panic!()).is_err());
    assert_eq!(marker(&dir).unwrap().unwrap().state, Stage::Closing);
    close_with(&root, &s, host, |request| {
        assert_eq!(request["run"], serde_json::json!(run));
        Ok(receipt(run))
    })
    .unwrap();
    assert_eq!(marker(&dir).unwrap().unwrap().state, Stage::Closed);
    // Crash after receipt but before final marker sync.
    save(
        &dir,
        Marker {
            state: Stage::Closing,
            ..issued
        },
    )
    .unwrap();
    close_with(&root, &s, host, |_| panic!()).unwrap();
    close_with(&root, &s, Uuid::new_v4(), |_| panic!()).unwrap();
    assert_eq!(marker(&dir).unwrap().unwrap().state, Stage::Closed);
    fs::remove_file(batch.join("probe-closed.json")).unwrap();
    assert_eq!(
        close_with(&root, &s, host, |_| panic!()),
        Err(Failure::Uncertain)
    );
    s.next = Step::StartPublic;
    grant("gateway", &s);
    assert!(issue(base, &s, host).is_err());
    fs::remove_file(dir.join(NAME)).unwrap();
    assert!(issue(base, &s, host).is_err());
    assert!(!dir.join(NAME).exists());
}

#[test]
fn shutdown_is_bound_to_the_original_boot_and_actual_drain_counts() {
    use serde_json::json;
    let host = Uuid::new_v4();
    let state = state(host);
    let issued = Issued {
        marker: Marker::from_state(&state).unwrap(),
        run: Uuid::new_v4(),
        release: state.release.clone(),
        edge: state.edge,
        wid: state.wid,
    };
    let frame = json!({"cut_id":state.cut_id,"epoch":state.cut_epoch,"wid":state.wid,"run":issued.run,"release":state.release,"observed_ms":now(),
        "data":{"closed":true,"boot":state.boot,"host_boot":host,"listener_pid":709,"remaining_rows":0,"live_sessions":0}});
    let verify = |wire: &str| {
        serde_json::from_str::<ShutdownReply>(wire)
            .ok()
            .is_some_and(|r| issued.verify(&r.0).is_ok())
    };
    assert!(verify(&frame.to_string()));
    for (k, v) in [
        ("closed", json!(false)),
        ("boot", json!(Uuid::new_v4())),
        ("host_boot", json!(Uuid::new_v4())),
        ("listener_pid", json!(0)),
        ("remaining_rows", json!(1)),
        ("live_sessions", json!(2)),
        ("unknown", json!(false)),
    ] {
        let mut bad = frame.clone();
        bad["data"][k] = v;
        assert!(!verify(&bad.to_string()), "{k}");
    }
    assert!(!verify(
        &frame
            .to_string()
            .replace("\"closed\":true", "\"closed\":true,\"closed\":true")
    ));
    let mut positional = frame.clone();
    positional["data"] = json!([true, state.boot, host, 709, 0, 0]);
    assert!(!verify(&positional.to_string()));
    let outer = json!([
        state.cut_id,
        state.cut_epoch,
        state.wid,
        issued.run,
        state.release,
        now(),
        frame["data"]
    ]);
    assert!(!verify(&outer.to_string()));
    let mut old = frame.clone();
    old["data"] = json!({"closed":true});
    assert!(!verify(&old.to_string()));
}

#[test]
fn the_first_host_observation_is_mandatory_and_never_replaced() {
    let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"host"), 1).unwrap();
    s.next = Step::StartPublic;
    s.switched = true;
    let stopped = now() - 200;
    s.stopped_ms = Some(stopped);
    for result in [Err(Failure::Process), Ok(Uuid::nil())] {
        assert_eq!(s.try_intent(|| result), Err(Failure::Process));
        assert!(!s.pending && s.probe_window.is_none());
        assert_eq!(s.stopped_ms, Some(stopped));
    }
    let host = Uuid::new_v4();
    s.try_intent(|| Ok(host)).unwrap();
    let initial = s.probe_window.unwrap();
    assert_eq!(initial.host_boot, Some(host));
    s.try_intent(|| panic!("refreshed host boot")).unwrap();
    assert_eq!(s.probe_window, Some(initial));
}

#[cfg(windows)]
#[test]
fn only_the_original_unpublished_marker_can_complete_an_interrupted_issue() {
    let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let base = tmp.path();
    let root = base.join("control");
    let permits = base.join("permits");
    files::directory(&root).unwrap();
    files::directory(&permits).unwrap();
    let host = Uuid::new_v4();
    let s = state(host);
    let batch = files::generation(&root, &s).unwrap();
    let issued = Issued {
        marker: Marker::from_state(&s).unwrap(),
        run: Uuid::new_v4(),
        release: s.release.clone(),
        edge: s.edge,
        wid: s.wid,
    };
    fs::write(
        permits.join("first-cut"),
        format!("gateway {} {} {host} {}\n", s.cut_id, s.cut_epoch, s.boot),
    )
    .unwrap();
    let record = batch.join("probe-issued.json");
    save_bound(&batch, &unpublished(&issued), &issued.marker).unwrap();
    files::save(&record, &issued).unwrap();
    // Simulate a crash after issuing but before the publishing rename.
    issue(base, &s, host).unwrap();
    assert_eq!(files::json::<Issued>(&record).unwrap(), issued);
    assert_eq!(marker(&permits).unwrap(), Some(issued.marker));
    assert!(!batch.join(unpublished(&issued)).exists());
    issue(base, &s, host).unwrap();
    fs::remove_file(permits.join(NAME)).unwrap();
    assert_eq!(issue(base, &s, host), Err(Failure::Uncertain));
    assert!(!permits.join(NAME).exists());
    fs::remove_file(&record).unwrap();
    assert_eq!(issue(base, &s, host), Err(Failure::Uncertain));
    assert!(!record.exists() && !permits.join(NAME).exists());
}

#[test]
fn committed_intent_has_a_durable_private_run_before_any_attempt_to_publish() {
    let tmp = files::Temporary::dir(&std::env::temp_dir()).unwrap();
    let root = tmp.path();
    let mut s = State::new(Uuid::new_v4(), Uuid::new_v4(), digest(b"release"), 3).unwrap();
    s.next = Step::StartPublic;
    s.switched = true;
    let mut journal = Journal::init(root, &s).unwrap();
    s.intent();
    journal.append(&s).unwrap();
    let dir = root.join(s.cut_id.to_string());
    let record = dir.join("probe-issued.json");
    let issued: Issued = files::json(&record).unwrap();
    issued.check(&s).unwrap();
    assert_eq!(
        fs::read(dir.join(unpublished(&issued))).unwrap(),
        serde_json::to_vec(&issued.marker).unwrap()
    );
    fs::remove_file(&record).unwrap();
    journal.append(&s).unwrap();
    assert!(!record.exists());
}
