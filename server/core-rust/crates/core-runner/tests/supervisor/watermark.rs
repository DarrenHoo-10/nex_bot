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
        "body":"prepared","historyThrough":through,"privacyEpoch":1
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
            "history_through":through,"keep_from":last,"summary":"rebuilt-cleanly","checkpoint":"cp"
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
fn prepared_tombstones_at_either_boundary_must_predate_the_watermark() {
    for reason in ["forgotten", "replaced", "deleted"] {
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
fn text(s: &str) -> serde_json::Value {
    json!({"kind":"assistant","payload":{"content":[{"type":"text","text":s}]}})
}
fn input(n: u64, s: &str) -> serde_json::Value {
    json!({"kind":"input","payload":{"content":[{"type":"text","text":s}],"input_seq":n,"delivery":"prompt","request_hash":"fixture"}})
}
fn withdraw(h: &mut Snapshot, id: &str, reason: &str) {
    let key = format!("r{}", h.checkpoint.through + 1);
    append(
        h,
        &key,
        json!({"kind":"redaction","payload":{"event_ids":[id],"reason":reason,"privacy_epoch":1}}),
    )
}
fn summary(first: u64, last: u64, water: u64, body: &str) -> serde_json::Value {
    json!({"kind":"summary","payload":{"from":first,"through":last,"history_through":water,"content":[{"type":"text","text":body}]}})
}
fn handover(source: &str, n: u64, keep: &str, water: u64, body: &str) -> serde_json::Value {
    json!({"kind":"handover","payload":{"from":n,"through":n,"source_first_id":source,"source_last_id":source,"source_first_ms":0,"source_last_ms":0,
    "history_through":water,"keep_from":keep,"summary":body,"checkpoint":"cp"}})
}

#[tokio::test]
async fn pi_prepares_again_after_deleting_the_old_first_entry() {
    use core_wire::runner::v1::{CompactMode, MaintainReason, Mode};
    let Some(supervisor) = pi() else { return };
    let mut run = spec();
    run.start.task_id = None;
    run.start.mode = Mode::Maintain;
    run.start.maintain_reason = Some(MaintainReason::Prepare);
    run.start.inputs.clear();
    run.start.task_input_ids.clear();
    let h = &mut run.history;
    h.checkpoint.pending_input_ids.clear();
    append(h, "e1", input(1, "private-old-input"));
    append(h, "e2", text("surviving-message"));
    let mut old = handover("e1", 1, "e2", 2, "private-old-summary");
    old["payload"]["through"] = json!(2);
    old["payload"]["source_last_id"] = json!("e2");
    append(h, "h1", old);
    withdraw(h, "e1", "deleted");
    append(h, "e5", input(2, "more material that should be summarized"));
    append(
        h,
        "e6",
        text("enough visible material to make the new handover shorter"),
    );
    run.start.committed_through = 6;
    let model = model(&mut run, false).await;
    let mut handle = supervisor.start(run, &call()).await.unwrap();
    let (mut usage, mut prepared) = (false, false);
    while let Some(event) = handle.events.recv().await {
        let (key, message) = match event {
            RunEvent::Checkpoint {
                request_id, seq, ..
            } => (
                Some(request_id),
                Message::Ack {
                    seq,
                    committed_through: 6,
                },
            ),
            RunEvent::Message(frame) => {
                let ack = Message::Ack {
                    seq: frame.seq,
                    committed_through: 6,
                };
                let reply=match frame.message{
                    Message::HandoverContext{..}=>Message::HandoverInfo(serde_json::from_value(json!({"gatheredAt":42,"notesSnapshot":{},"entryIndex":[],"jobReports":[]})).unwrap()),
                    Message::ModelPermitRequest{..}=>Message::ModelPermit{invoke_id:"fixture".into(),credential:"fixture-key".into(),expires_at:4102444800000,system_prompt:"safe".into(),volatile_prompt:"".into()},
                    Message::Usage(u)=>{usage=matches!(u.status,core_wire::runner::v1::ModelStatus::Succeeded);if frame.request_id.is_none(){continue}ack},
                    Message::Compact(c)=>{
                        assert!(matches!(c.compact_mode,CompactMode::Prepare));
                        assert_eq!((&*c.first_entry,&*c.last_entry,c.history_through),("e2","e6",6));
                        prepared=true;ack
                    }
                    Message::Finish{..}=>ack,
                    _=>panic!("unexpected preparation event")
                };
                (frame.request_id, reply)
            }
        };
        handle
            .commands
            .send(RunCommand {
                request_id: key,
                message,
            })
            .await
            .unwrap();
    }
    assert_eq!(handle.outcome.await.unwrap(), RunOutcome::Completed);
    assert!(usage && prepared);
    let request = model.await.unwrap();
    assert!(!request.contains("private-old"));
    assert!(request.contains("surviving-message"));
}

#[test]
fn stale_intermediate_and_in_flight_summaries_do_not_survive_even_outside_their_ranges() {
    for kind in ["summary", "handover"] {
        for late in [true, false] {
            let mut h = spec().history;
            append(&mut h, "e1", text("public"));
            append(&mut h, "h1", handover("e1", 1, "e1", 1, "safe"));
            append(&mut h, "e3", text("LEAKED-TOP-SECRET"));
            append(
                &mut h,
                "h2",
                handover("e3", 3, "e3", 3, "LEAKED-TOP-SECRET"),
            );
            append(&mut h, "e5", text("visible"));
            if late {
                withdraw(&mut h, "e3", "forgotten")
            }
            let mut third = if kind == "summary" {
                summary(5, 5, 5, "LEAKED-TOP-SECRET")
            } else {
                handover("e5", 5, "e5", 5, "LEAKED-TOP-SECRET")
            };
            // A missing watermark must fail closed on any ancestor hit.
            if !late {
                third["payload"]
                    .as_object_mut()
                    .unwrap()
                    .remove("history_through");
            }
            append(&mut h, "h3", third);
            if !late {
                withdraw(&mut h, "e3", "forgotten")
            }
            let mut saved = Some(prepared("e5", "e5", 5));
            h.project_for(&mut saved).unwrap();
            assert_eq!(h.checkpoint.summary_id.as_deref(), Some("h1"));
            assert!(
                !serde_json::to_string(&h)
                    .unwrap()
                    .contains("LEAKED-TOP-SECRET")
            );
            assert!(saved.is_none());
        }
    }
}

#[test]
fn imported_range_between_handovers_is_usable_without_prior_references() {
    let mut h = spec().history;
    append(&mut h, "e1", text("a"));
    append(&mut h, "h1", handover("e1", 1, "e1", 6, "one"));
    append(&mut h, "e3", text("b"));
    append(&mut h, "s2", summary(3, 3, 6, "legacy range summary"));
    append(&mut h, "e5", text("c"));
    append(&mut h, "h3", handover("e5", 5, "e1", 6, "three"));
    let mut duplicate = h.clone();
    duplicate.events[2].parent_id = None;
    assert_eq!(duplicate.project(), Err(SessionError::MissingParent));
    h.project().unwrap();
    assert_eq!(h.checkpoint.summary_id.as_deref(), Some("h3"));
    assert_eq!(
        h.events
            .iter()
            .filter(|r| matches!(r.event, Event::Handover { .. } | Event::Summary { .. }))
            .count(),
        3
    );
}

#[test]
fn excerpt_survives_only_if_generated_after_its_tool_half_was_stripped() {
    let mut h = spec().history;
    append(
        &mut h,
        "req",
        json!({"kind":"assistant","payload":{"content":[{"type":"text","text":"ok"},{"type":"tool_request","callId":"c","providerId":"p","name":"f","arguments":{"hidden":true}}]}}),
    );
    append(
        &mut h,
        "res",
        json!({"kind":"tool_result","payload":{"callId":"c","outcome":"succeeded","result":"hidden","media":[]}}),
    );
    withdraw(&mut h, "res", "deleted");
    for (id, water) in [("hidden", 2), ("clean", 3)] {
        append(
            &mut h,
            id,
            json!({"kind":"excerpt","payload":{"target_id":"req","history_through":water,"content":[{"type":"text","text":id}]}}),
        );
    }
    h.project().unwrap();
    assert!(matches!(h.events[3].event, Event::Redaction { .. }));
    assert!(matches!(h.events[4].event, Event::Redaction { .. }));
    assert!(matches!(h.events[5].event, Event::Excerpt { .. }));
    assert!(
        !serde_json::to_string(&h)
            .unwrap()
            .contains("\"text\":\"hidden\"")
    );
}

#[tokio::test]
async fn supervisor_rejects_precut_history() {
    let mut run = projected_history();
    run.history.project().unwrap();
    assert!(run.history.anchor.is_some());
    assert!(matches!(
        runner("inspect").start(run, &call()).await,
        Err(core_domain::CoreError::Invalid)
    ));
}

#[tokio::test]
async fn core_stamps_each_acked_delta_and_checks_branch_boundaries() {
    for mode in [
        "valid", "summary", "prepare", "sibling", "branch", "unknown", "time", "future", "hidden",
    ] {
        let mut run = projected_history();
        append(&mut run.history, "sibling", text("sibling"));
        run.history.events.last_mut().unwrap().parent_id = Some("i".into());
        run.history.checkpoint.branch_head = "continued".into();
        run.start.committed_through = 6;
        let mut handle = runner(&format!("water-{mode}"))
            .start(run, &call())
            .await
            .unwrap();
        match mode {
            "valid" | "summary" => {
                for n in 0..if mode == "valid" { 2 } else { 1 } {
                    let Some(RunEvent::Checkpoint {
                        snapshot,
                        seq,
                        request_id,
                        ..
                    }) = handle.events.recv().await
                    else {
                        panic!("expected checkpoint: {mode}")
                    };
                    match &snapshot.events[0].event {
                        Event::Handover {
                            history_through, ..
                        }
                        | Event::Summary {
                            history_through, ..
                        } => assert_eq!(*history_through, 5),
                        _ => panic!(),
                    }
                    if n == 0 && mode == "valid" {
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
            }
            "prepare" => {
                let Some(RunEvent::Message(f)) = handle.events.recv().await else {
                    panic!()
                };
                assert!(
                    matches!(f.message, Message::Compact(c) if c.history_through==6&&c.privacy_epoch==1)
                );
            }
            _ => {
                assert!(handle.events.recv().await.is_none(), "{mode}");
                assert_eq!(
                    handle.outcome.await.unwrap(),
                    RunOutcome::Recoverable(FailureCode::InvalidFrame),
                    "{mode}"
                );
                continue;
            }
        }
        handle.cancel.cancel();
        assert_eq!(handle.outcome.await.unwrap(), RunOutcome::Cancelled);
    }
}

// A summary deliberately copies every marker visible at generation. No
// coverage data is used to decide which markers may be present later.
#[tokio::test]
async fn random_forks_tool_pairs_and_concurrent_withdrawals() {
    use std::collections::{HashMap, HashSet};
    let random = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    for seed in [
        17,
        0x1234_abcd,
        random,
        random.rotate_left(15),
        random.rotate_left(33),
        random.rotate_left(43),
    ] {
        eprintln!("watermark seed {seed}");
        let mut state = seed;
        let mut roll = |n: usize| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 32) as usize % n
        };
        let mut h = spec().history;
        h.checkpoint.pending_input_ids.clear();
        let mut markers = HashMap::<String, String>::new();
        let mut forbidden = HashSet::<String>::new();
        let mut starts = vec![];
        let mut heads = vec!["root".to_owned()];
        let projected = |snapshot: &Snapshot,
                         saved: &mut Option<core_wire::runner::v1::PreparedHandover>,
                         erased: &HashSet<String>| {
            let mut view = snapshot.clone();
            view.project_for(saved).unwrap();
            let body = serde_json::to_string(&view).unwrap();
            for marker in erased {
                assert!(!body.contains(marker), "leak {seed} {marker}");
                assert!(
                    saved.as_ref().is_none_or(|p| !p.body.contains(marker)),
                    "prepared {seed} {marker}"
                );
            }
            view.project().unwrap();
            assert!(
                serde_json::to_string(&view).unwrap() == body,
                "repeat {seed}"
            );
            body
        };
        for round in 0..36 {
            if round > 0 && (round % 5 == 0 || roll(5) == 0) {
                let fork = &heads[roll(heads.len())];
                let id = format!("branch{round}");
                append(
                    &mut h,
                    &id,
                    json!({"kind":"branch","payload":{"from_event_id":fork,"branch_id":id}}),
                );
                h.events.last_mut().unwrap().parent_id = Some(fork.clone());
                h.checkpoint.branch_id = id;
            }
            let first = format!("user{round}");
            let marker = format!("@user{round}@");
            append(&mut h, &first, input(round as u64 + 1, &marker));
            markers.insert(first.clone(), marker);
            starts.push(first.clone());
            let request = format!("request{round}");
            let result = format!("result{round}");
            let tool = format!("@tool{round}@");
            append(
                &mut h,
                &request,
                json!({"kind":"assistant","payload":{"content":[{"type":"tool_request","name":"f","providerId":request,"callId":request,"arguments":{"value":tool}}]}}),
            );
            append(
                &mut h,
                &result,
                json!({"kind":"tool_result","payload":{"callId":request,"outcome":"succeeded","result":tool,"media":[]}}),
            );
            markers.insert(request.clone(), tool.clone());
            markers.insert(result.clone(), tool);
            let last = format!("tail{round}");
            append(&mut h, &last, text("visible tail"));
            let n = h.checkpoint.through;
            let body = projected(&h, &mut None, &forbidden);
            let visible = markers
                .values()
                .filter(|m| body.contains(m.as_str()))
                .cloned()
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(" ");
            let mut saved = prepared(&first, &last, n);
            saved.body = visible.clone();
            let late = roll(2) == 0;
            let target = match round % 5 {
                0 => starts[0].clone(),
                1 => request,
                2 => result,
                3 => starts[roll(starts.len())].clone(),
                _ => first.clone(),
            };
            let reason = ["forgotten", "replaced", "deleted"][(round + roll(3)) % 3];
            if late {
                withdraw(&mut h, &target, reason)
            }
            // Generate from the previous consistent read, even when written
            // after the withdrawal. The range excludes all earlier inputs.
            let note = if roll(2) == 0 {
                handover(&last, n, &last, n, &visible)
            } else {
                summary(n, n, n, &visible)
            };
            append(&mut h, &format!("stale{round}"), note);
            if !late {
                withdraw(&mut h, &target, reason)
            }
            forbidden.insert(markers[&target].clone());
            let body = projected(&h, &mut Some(saved), &forbidden);
            let visible = markers
                .values()
                .filter(|m| body.contains(m.as_str()))
                .cloned()
                .collect::<Vec<_>>()
                .join(" ");
            let visible = format!("clean-round-{round} {visible}");
            let watermark = h.checkpoint.through;
            let id = format!("rebuilt{round}");
            let mut saved = prepared(&last, &last, watermark);
            saved.body = visible.clone();
            let mut saved = Some(saved);
            append(&mut h, &id, handover(&last, n, &last, watermark, &visible));
            let actual = projected(&h, &mut saved, &forbidden);
            assert!(saved.is_some(), "{seed} round {round}");
            assert!(
                actual.contains(&format!("\"summary_id\":\"{id}\"")),
                "{seed} round {round}"
            );
            heads.push(id);
        }
        // Sample both a repeatable seed and a fresh one on the real adapter.
        if seed == 17 || seed == random {
            let Some(supervisor) = pi() else { continue };
            let mut run = spec();
            run.start.committed_through = h.checkpoint.through;
            run.start.inputs[0].seq = 1000;
            h.checkpoint
                .pending_input_ids
                .clone_from(&run.start.task_input_ids);
            run.history = h;
            let request = model_payload(&supervisor, run).await;
            assert!(request.contains("clean-round-35"));
            for marker in &forbidden {
                assert!(!request.contains(marker), "adapter leak {seed} {marker}");
            }
        }
    }
}
