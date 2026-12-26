use super::*;

pub(super) async fn model_payload(supervisor: &Supervisor, mut run: RunSpec) -> String {
    let service = model(&mut run, false).await;
    let mut handle = supervisor.start(run, &call()).await.unwrap();
    let mut through = 0;
    while let Some(event) = handle.events.recv().await {
        let (request_id, message) = match event {
            RunEvent::Checkpoint {
                seq,
                request_id,
                snapshot,
                ..
            } => {
                through = snapshot.checkpoint.through;
                (
                    Some(request_id),
                    Message::Ack {
                        seq,
                        committed_through: through,
                    },
                )
            }
            RunEvent::Message(frame) => match frame.message {
                Message::ModelPermitRequest { .. } => (
                    frame.request_id,
                    Message::ModelPermit {
                        invoke_id: "test".into(),
                        credential: "fixture-key".into(),
                        expires_at: 4102444800000,
                        system_prompt: "safe".into(),
                        volatile_prompt: "".into(),
                    },
                ),
                Message::Finish { .. } => (
                    frame.request_id,
                    Message::Ack {
                        seq: frame.seq,
                        committed_through: through,
                    },
                ),
                Message::Usage(_) | Message::TextDelta { .. } => continue,
                _ => panic!("unexpected message"),
            },
        };
        handle
            .commands
            .send(RunCommand {
                request_id,
                message,
            })
            .await
            .unwrap();
    }
    assert_eq!(handle.outcome.await.unwrap(), RunOutcome::Completed);
    service.await.unwrap()
}

fn prepared(first: &str, last: &str, through: u64) -> core_wire::runner::v1::PreparedHandover {
    serde_json::from_value(json!({
        "firstEntry":first,"lastEntry":last,"startedAt":0,"endedAt":0,"createdAt":100,
        "body":"prepared","historyThrough":through,"privacyEpoch":1,"mergedSummaryIds":[]
    }))
    .unwrap()
}

fn clean_handover(history: &mut Snapshot, first: &str, from: u64, last: &str) {
    let through = history.checkpoint.through;
    append(
        history,
        "clean",
        json!({"kind":"handover","payload":{
            "from":from,"through":through,"source_first_id":first,"source_last_id":last,"source_first_ms":0,"source_last_ms":0,
            "merged_summary_ids":[],"keep_from":last,"summary":"rebuilt-cleanly","checkpoint":"cp"
        }}),
    );
}

#[test]
fn clean_rebuild_survives_transitive_revocations_and_visible_tombstone_boundaries() {
    let mut history = chained_history("source-1", true).history;
    append(
        &mut history,
        "more",
        json!({"kind":"assistant","payload":{"content":[]}}),
    );
    let mut pending = Some(prepared("source-1", "more", history.checkpoint.through));
    clean_handover(&mut history, "source-1", 1, "more");
    history.project_for(&mut pending).unwrap();
    assert_eq!(history.checkpoint.summary_id.as_deref(), Some("clean"));
    assert!(pending.is_some());
    assert!(
        !serde_json::to_string(&history)
            .unwrap()
            .contains("origin-only")
    );
    let mut history = chained_history("source-1", false).history;
    let mut pending = Some(prepared("source-1", "latest", 11));
    history.project_for(&mut pending).unwrap();
    assert!(pending.is_none());
}

#[test]
fn old_tool_and_excerpt_withdrawals_do_not_poison_future_compactions() {
    for target in ["req", "res", "text", "missing"] {
        let mut h = spec().history;
        append(
            &mut h,
            "first",
            json!({"kind":"assistant","payload":{"content":[]}}),
        );
        append(
            &mut h,
            "req",
            json!({"kind":"assistant","payload":{"content":[{"type":"text","text":"ok"},{"type":"tool_request","callId":"c","providerId":"p","name":"f","arguments":{}}]}}),
        );
        if target != "missing" {
            append(
                &mut h,
                "res",
                json!({"kind":"tool_result","payload":{"callId":"c","outcome":"succeeded","result":{},"media":[]}}),
            );
        }
        append(
            &mut h,
            "text",
            json!({"kind":"assistant","payload":{"content":[]}}),
        );
        append(
            &mut h,
            "ex",
            json!({"kind":"excerpt","payload":{"target_id":"text","content":[{"type":"text","text":"edited"}]}}),
        );
        append(
            &mut h,
            "erase",
            json!({"kind":"redaction","payload":{"event_ids":[target],"privacy_epoch":1,"reason":"deleted"}}),
        );
        append(
            &mut h,
            "more",
            json!({"kind":"assistant","payload":{"content":[]}}),
        );
        let mut pending = Some(prepared("first", "more", h.checkpoint.through));
        clean_handover(&mut h, "first", 1, "more");
        h.project_for(&mut pending).unwrap();
        assert_eq!(
            h.checkpoint.summary_id.as_deref(),
            Some("clean"),
            "{target}"
        );
        assert!(pending.is_some());
    }
}

#[test]
fn omitted_predecessors_never_authorize_a_partial_rebuild() {
    for kind in ["summary", "handover"] {
        let mut h = projected_history().history;
        append(
            &mut h,
            "partial",
            json!({"kind":kind,"payload":{
          "from":5,"through":5,"content":[{"type":"text","text":"private-copy"}],
          "source_first_id":"continued","source_last_id":"continued","source_first_ms":0,"source_last_ms":0,
          "merged_summary_ids":[],"keep_from":"continued","summary":"private-copy","checkpoint":"cp"}}),
        );
        let mut pending = Some(prepared("continued", "continued", 5));
        append(
            &mut h,
            "erase",
            json!({"kind":"redaction","payload":{"event_ids":["i"],"privacy_epoch":1,"reason":"forgotten"}}),
        );
        h.project_for(&mut pending).unwrap();
        assert!(!serde_json::to_string(&h).unwrap().contains("private-copy"));
        assert!(pending.is_none());
    }
}

#[tokio::test]
async fn checkpoints_and_prepare_must_prove_predecessors_on_the_selected_branch() {
    for mode in [
        "omitted",
        "summary",
        "prepared",
        "empty",
        "time",
        "missing",
        "sibling",
        "continued",
        "later",
        "next",
        "valid",
    ] {
        let mut run = projected_history();
        // A real summary with a smaller seq, outside the selected parent chain.
        append(
            &mut run.history,
            "sibling",
            json!({"kind":"summary","payload":{"from":2,"through":2,"content":[]}}),
        );
        run.history.events.last_mut().unwrap().parent_id = Some("i".into());
        run.history.checkpoint.branch_head = "continued".into();
        run.start.committed_through = 6;
        let mut handle = runner(&format!("lineage-{mode}"))
            .start(run, &call())
            .await
            .unwrap();
        if mode == "valid" {
            for expected in ["next", "second"] {
                let Some(RunEvent::Checkpoint {
                    seq,
                    request_id,
                    snapshot,
                    ..
                }) = timeout(Duration::from_secs(6), handle.events.recv())
                    .await
                    .unwrap()
                else {
                    panic!("expected checkpoint")
                };
                assert_eq!(snapshot.checkpoint.branch_head, expected);
                if expected == "next" {
                    handle
                        .commands
                        .send(RunCommand {
                            request_id: Some(request_id),
                            message: Message::Ack {
                                seq,
                                committed_through: snapshot.checkpoint.through,
                            },
                        })
                        .await
                        .unwrap();
                }
            }
            handle.cancel.cancel();
            assert_eq!(handle.outcome.await.unwrap(), RunOutcome::Cancelled);
        } else {
            assert!(
                timeout(Duration::from_secs(6), handle.events.recv())
                    .await
                    .unwrap()
                    .is_none(),
                "{mode}"
            );
            assert_eq!(
                handle.outcome.await.unwrap(),
                RunOutcome::Recoverable(FailureCode::InvalidFrame),
                "{mode}"
            );
        }
    }
}

#[test]
fn legacy_import_links_only_parent_chain_and_propagates_redaction() {
    use core_domain::session::v1::link_legacy_handovers;
    let mut h = projected_history().history;
    append(
        &mut h,
        "range",
        json!({"kind":"summary","payload":{"from":5,"through":5,"content":[{"type":"summary_ref","eventId":"h"}]}}),
    );
    append(
        &mut h,
        "fork",
        json!({"kind":"branch","payload":{"from_event_id":"continued","branch_id":"side"}}),
    );
    h.events.last_mut().unwrap().parent_id = Some("continued".into());
    let legacy = json!({"kind":"handover","payload":{
        "from":5,"through":5,"source_first_id":"continued","source_last_id":"continued","source_first_ms":0,"source_last_ms":0,
        "merged_summary_ids":[],"keep_from":"continued","summary":"copy","checkpoint":"cp"
    }});
    append(&mut h, "side", legacy.clone());
    append(&mut h, "main", legacy.clone());
    h.events.last_mut().unwrap().parent_id = Some("range".into());
    append(&mut h, "newer", legacy);
    link_legacy_handovers(&mut h.events).unwrap();
    link_legacy_handovers(&mut h.events).unwrap();
    for (index, expected) in [(8, "h"), (9, "range"), (10, "main")] {
        assert_eq!(
            h.events[index].event.dependencies().collect::<Vec<_>>(),
            [expected]
        );
    }
    let mut untouched = h.clone();
    untouched.project().unwrap();
    assert_eq!(untouched.checkpoint.summary_id.as_deref(), Some("newer"));
    append(
        &mut h,
        "erase",
        json!({"kind":"redaction","payload":{"event_ids":["i"],"privacy_epoch":1,"reason":"forgotten"}}),
    );
    h.project().unwrap();
    assert!(h.checkpoint.summary_id.is_none());
    assert!(!serde_json::to_string(&h).unwrap().contains("copy"));
}

#[tokio::test]
async fn seeded_branches_hide_forgotten_text_and_preserve_rebuilt_history() {
    // Xorshift64, with a stable seed and bounded history. Keep stale bodies
    // on disk in the fixture so a leak in any projection is observable.
    let mut seed = 0x6a62_9318_243f_67d1_u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut history = spec().history;
    let text = |body: &str| json!({"kind":"assistant","payload":{"content":[{"type":"text","text":body}]}});
    append(&mut history, "begin", text("public"));
    let mut last_clean = None;
    let mut before_clean = None;
    for round in 1..=32 {
        let hidden = format!("forgotten-canary-{}", next());
        if next() % 2 == 0 {
            let parent = history.checkpoint.branch_head.clone();
            let branch = format!("fork-{round}");
            append(&mut history, &format!("sibling-{round}"), text(&hidden));
            append(
                &mut history,
                &branch,
                json!({"kind":"branch","payload":{"from_event_id":parent,"branch_id":branch}}),
            );
            history.events.last_mut().unwrap().parent_id = Some(parent);
            history.checkpoint.branch_id = branch;
        }
        let original = format!("source-{round}");
        append(&mut history, &original, text(&hidden));
        let mut previous = last_clean.clone();
        for step in 0..(2 + next() % 5) {
            let tail = format!("tail-{round}-{step}");
            let key = format!("digest-{round}-{step}");
            for n in 0..next() % 3 {
                append(
                    &mut history,
                    &format!("reply-{round}-{step}-{n}"),
                    text("public response"),
                );
            }
            append(&mut history, &tail, text("public tail"));
            // All digests repeat the private text. The first covers the
            // original, later ones either link it or omit the required edge.
            let end = history.checkpoint.through;
            let first = if step == 0 { &original } else { &tail };
            let from = history
                .events
                .iter()
                .rev()
                .find(|e| &e.event_id == first)
                .unwrap()
                .seq;
            let refs: Vec<String> = previous
                .into_iter()
                .filter(|_| step == 0 || next() % 3 != 0)
                .collect();
            let event = if next() % 2 == 0 {
                json!({"kind":"handover","payload":{"from":from,"through":end,"source_first_id":first,"source_last_id":tail,
                  "source_first_ms":0,"source_last_ms":0,"merged_summary_ids":refs,"keep_from":tail,
                  "summary":hidden,"episode":(next()%2==0).then_some("closed"),"checkpoint":"cp"}})
            } else {
                let mut content = vec![json!({"type":"text","text":hidden})];
                content.extend(
                    refs.iter()
                        .map(|id| json!({"type":"summary_ref","eventId":id})),
                );
                json!({"kind":"summary","payload":{"from":from,"through":end,"content":content}})
            };
            append(&mut history, &key, event);
            previous = Some(key);
        }
        let reason = ["forgotten", "replaced", "deleted"][(next() % 3) as usize];
        append(
            &mut history,
            &format!("erase-{round}"),
            json!({"kind":"redaction","payload":{"event_ids":[original],"privacy_epoch":round,"reason":reason}}),
        );
        history.checkpoint.privacy_epoch = round;
        let safe = format!("retained-{round}");
        append(&mut history, &safe, text(&safe));
        let mut view = history.clone();
        view.project().unwrap();
        assert_eq!(view.checkpoint.summary_id, last_clean, "round {round}");
        assert!(
            !serde_json::to_string(&view)
                .unwrap()
                .contains("forgotten-canary-")
        );
        if round == 32 {
            before_clean = Some(history.clone());
        }
        let mut p = prepared("begin", &safe, history.checkpoint.through);
        p.privacy_epoch = round;
        let mut pending = Some(p);
        clean_handover(&mut history, "begin", 1, &safe);
        let key = format!("rebuilt-{round}");
        history.events.last_mut().unwrap().event_id = key.clone();
        history.checkpoint.branch_head = key.clone();
        last_clean = Some(key);
        let mut view = history.clone();
        view.project_for(&mut pending).unwrap();
        assert!(pending.is_some());
        assert_eq!(view.checkpoint.summary_id, last_clean);
        assert!(
            !serde_json::to_string(&view)
                .unwrap()
                .contains("forgotten-canary-")
        );
    }
    let supervisor = pi().expect("Pi dependencies for model payload regression");
    for history in [before_clean.unwrap(), history] {
        let mut run = spec();
        run.start.committed_through = history.checkpoint.through;
        run.history = history;
        let payload = model_payload(&supervisor, run).await;
        assert!(!payload.contains("forgotten-canary-"));
        assert!(payload.contains("retained-32"));
        assert!(payload.contains("rebuilt-cleanly"));
    }
}

#[test]
fn prepared_tombstones_at_either_boundary_must_predate_the_watermark() {
    for reason in ["forgotten", "replaced"] {
        for id in ["first", "last"] {
            let mut h = spec().history;
            for boundary in ["first", "last"] {
                append(
                    &mut h,
                    boundary,
                    json!({"kind":"assistant","payload":{"content":[]}}),
                );
            }
            append(
                &mut h,
                "mask",
                json!({"kind":"redaction","payload":{"event_ids":[id],"reason":reason,"privacy_epoch":1}}),
            );
            for water in [2, 3] {
                let mut p = Some(prepared("first", "last", water));
                h.clone().project_for(&mut p).unwrap();
                assert_eq!(p.is_some(), water == 3, "{reason} {id}");
            }
        }
    }
}

#[test]
fn future_missing_and_cyclic_edges_fail_closed_in_stored_history() {
    for target in ["future", "unknown", "self", "continued"] {
        let mut h = projected_history().history;
        append(
            &mut h,
            "self",
            json!({"kind":"summary","payload":{"from":5,"through":5,"content":[
            {"type":"summary_ref","eventId":target},{"type":"text","text":"unproven"}]}}),
        );
        append(
            &mut h,
            "future",
            json!({"kind":"summary","payload":{"from":5,"through":5,"content":[
            {"type":"summary_ref","eventId":"self"},{"type":"text","text":"unproven"}]}}),
        );
        h.project().unwrap();
        assert_eq!(h.checkpoint.summary_id.as_deref(), Some("h"));
        assert!(!serde_json::to_string(&h).unwrap().contains("unproven"));
    }
}
