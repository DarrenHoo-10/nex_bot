use core_domain::{
    access::test_support::workspace,
    ports::{Call, RunCommand, RunEvent, RunOutcome},
    session::v1::{Event, SessionError, Snapshot},
};
use core_runner::{RunSpec, Runner, supervisor::Supervisor};
use core_wire::runner::v1::{FailureCode, Message, PendingState};
use serde_json::json;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    sync::Semaphore,
    time::{Instant, timeout},
};
use tokio_util::sync::CancellationToken;

fn call() -> Call {
    Call {
        deadline: Instant::now() + Duration::from_secs(15),
        cancel: CancellationToken::new(),
    }
}

fn runner(mode: &str) -> Supervisor {
    let executable = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join(if cfg!(windows) { "node.exe" } else { "node" }))
        .find(|p| p.is_file())
        .expect("Node 24 on PATH");
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../pi-runner/test");
    let arguments = if mode == "substitute" {
        vec![fixture.join("substitute.ts").into_os_string()]
    } else {
        vec![fixture.join("peer.ts").into_os_string(), mode.into()]
    };
    Supervisor {
        executable,
        arguments,
        chat_slots: Arc::new(Semaphore::new(1)),
        maintenance_slots: Arc::new(Semaphore::new(1)),
        timeouts: Default::default(),
        prewarm: None,
        reaper: core_runner::supervisor::Reaper::new().unwrap(),
        grace: Duration::from_millis(250),
    }
}

fn spec() -> RunSpec {
    let history: Snapshot = serde_json::from_value(json!({
        "schema_version":1, "events": [{"kind":"session_start","payload":{"model":"mock"},"seq":0,"event_id":"root","conversation_id":"c","created_ms":0,"schema_version":1}],
        "applied_input_ids":[],"consumed_input_ids":[],"progress_length":0,
        "checkpoint":{"schema_version":1,"conversation_id":"c","through":0,"branch_id":"main","branch_head":"root",
        "privacy_epoch":1,"model":"mock","pending_call_ids":[],"pending_input_ids":["i"]}
    })).unwrap();
    let start = serde_json::from_value(json!({
        "mode":"answer","taskId":"task","conversationId":"c","taskInputIds":["i"],"provider":"openai",
        "model":"mock","endpoint":"http://127.0.0.1:1","policyRef":"fixture","systemPrompt":"","volatilePrompt":"",
        "apiProtocol":"openai_completions","authScheme":"bearer","imageInput":true,"tools":[],"committedThrough":0,"deadline":4102444800000_i64,
        "contextWindow":100000,"maxOutputTokens":1000,"calibrationTrusted":false,"blockedRanges":[],
        "restrictPrivateNetwork":false,"allowedPrivateModelHosts":[],
        "inputs":[{"eventId":"i","seq":1,"delivery":"prompt","requestHash":"hash","content":[{"type":"text","text":"hello"}]}]
    })).unwrap();
    RunSpec {
        pending_calls: Default::default(),
        context: workspace(Default::default(), 1).0,
        run_id: "attempt".into(),
        generation: 3,
        start,
        history,
    }
}

#[tokio::test]
async fn checkpoint_and_finish_require_two_durable_acks() {
    let mut supervisor = runner("substitute");
    supervisor.enable_pi_prewarm(CancellationToken::new());
    assert!(supervisor.prewarm.is_none());
    let mut handle = supervisor.start(spec(), &call()).await.unwrap();
    let RunEvent::Checkpoint {
        seq,
        request_id,
        snapshot,
        ..
    } = handle.events.recv().await.unwrap()
    else {
        panic!()
    };
    assert_eq!(snapshot.events.len(), 2);
    assert_eq!(snapshot.consumed_input_ids, ["i"]);
    assert!(
        timeout(Duration::from_millis(50), handle.events.recv())
            .await
            .is_err()
    );
    let ack = |seq| Message::Ack {
        seq,
        committed_through: snapshot.checkpoint.through,
    };
    handle
        .commands
        .send(RunCommand {
            request_id: Some(request_id),
            message: ack(seq),
        })
        .await
        .unwrap();
    let RunEvent::Message(frame) = handle.events.recv().await.unwrap() else {
        panic!()
    };
    assert!(matches!(frame.message, Message::Finish { .. }));
    handle
        .commands
        .send(RunCommand {
            request_id: frame.request_id,
            message: ack(frame.seq),
        })
        .await
        .unwrap();
    assert_eq!(handle.outcome.await.unwrap(), RunOutcome::Completed);
    assert_eq!(supervisor.chat_slots.available_permits(), 1);
}

#[tokio::test]
async fn interrupted_tools_never_default_to_retry() {
    for state in [PendingState::Approval, PendingState::Executing] {
        let supervisor = runner("substitute");
        let mut spec = spec();
        spec.start.tools =
            serde_json::from_value(json!([{"name":"fixture","description":"","inputSchema":{}}]))
                .unwrap();
        let mut handle = supervisor.start(spec, &call()).await.unwrap();
        let RunEvent::Checkpoint {
            seq,
            request_id,
            snapshot,
            ..
        } = handle.events.recv().await.unwrap()
        else {
            panic!()
        };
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
        let RunEvent::Message(frame) = handle.events.recv().await.unwrap() else {
            panic!()
        };
        let Message::ToolIntent { proposal, .. } = frame.message else {
            panic!()
        };
        handle
            .commands
            .send(RunCommand {
                request_id: frame.request_id,
                message: Message::ToolPending {
                    call_id: proposal.call_id,
                    state,
                },
            })
            .await
            .unwrap();
        // Closing the last writer orders cancellation after the pending-state update.
        drop(handle.commands);
        let expected = if state == PendingState::Approval {
            RunOutcome::AwaitingApproval
        } else {
            RunOutcome::UnknownEffect
        };
        assert_eq!(handle.outcome.await.unwrap(), expected);
    }
}

#[tokio::test]
async fn detects_gap_and_unexpected_eof() {
    for (mode, code) in [
        ("gap", FailureCode::SequenceGap),
        ("exit", FailureCode::Disconnected),
    ] {
        let handle = runner(mode).start(spec(), &call()).await.unwrap();
        assert_eq!(handle.outcome.await.unwrap(), RunOutcome::Recoverable(code));
    }
}

#[tokio::test]
async fn missing_pong_reaps_descendants() {
    let mut supervisor = runner("hang");
    supervisor.timeouts.heartbeat = Duration::from_millis(150);
    supervisor.timeouts.inactivity = Duration::from_millis(1600);
    let mut handle = supervisor.start(spec(), &call()).await.unwrap();
    let RunEvent::Message(frame) = handle.events.recv().await.unwrap() else {
        panic!()
    };
    let Message::TextDelta { text, .. } = frame.message else {
        panic!()
    };
    let pid: u32 = text.parse().unwrap();
    assert_eq!(
        handle.outcome.await.unwrap(),
        RunOutcome::Recoverable(FailureCode::HeartbeatTimeout)
    );
    let status = std::process::Command::new(supervisor.executable)
        .args(["-e","try { process.kill(+process.argv[1],0); process.exit(1) } catch (e) { if(e.code !== 'ESRCH') process.exit(2) }", &pid.to_string()])
        .status().unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn queued_until_cancel_grace_and_reap() {
    let supervisor = runner("hold");
    let mut first = supervisor.start(spec(), &call()).await.unwrap();
    assert!(first.events.recv().await.is_some());
    let call = call();
    let next = supervisor.start(spec(), &call);
    tokio::pin!(next);
    assert!(timeout(Duration::from_millis(30), &mut next).await.is_err());
    first.cancel.cancel();
    assert!(
        timeout(Duration::from_millis(100), &mut next)
            .await
            .is_err()
    );
    assert_eq!(first.outcome.await.unwrap(), RunOutcome::Cancelled);
    let second = next.await.unwrap();
    second.cancel.cancel();
    assert_eq!(second.outcome.await.unwrap(), RunOutcome::Cancelled);
}

#[test]
fn only_selected_lineage_survives_and_redactions_invalidate_summaries() {
    let mut history = spec().history;
    let root = history.events[0].clone();
    for (id, parent, body) in [
        (
            "other",
            "root",
            json!({"kind":"assistant","payload":{"content":[{"type":"text","text":"private"}]}}),
        ),
        (
            "target",
            "root",
            json!({"kind":"assistant","payload":{"content":[{"type":"text","text":"private"}]}}),
        ),
        (
            "summary",
            "target",
            json!({"kind":"summary","payload":{"from":1,"through":2,"content":[{"type":"text","text":"private"}]}}),
        ),
        (
            "withdraw",
            "other",
            json!({"kind":"redaction","payload":{"event_ids":["target"],"reason":"forgotten","privacy_epoch":1}}),
        ),
    ] {
        let mut event = root.clone();
        event.seq = history.events.len() as u64;
        event.parent_id = Some(parent.into());
        event.event_id = id.into();
        event.event = serde_json::from_value(body).unwrap();
        history.events.push(event);
    }
    history.checkpoint.through = 4;
    history.checkpoint.branch_head = "summary".into();
    history.checkpoint.summary_id = Some("summary".into());
    history.project().unwrap();
    assert_eq!(history.events.len(), 3);
    assert!(matches!(history.events[2].event, Event::Redaction { .. }));
    assert!(!serde_json::to_string(&history).unwrap().contains("private"));
    assert!(history.checkpoint.summary_id.is_none());
    history.events[1].parent_id = Some("missing".into());
    assert_eq!(history.project(), Err(SessionError::MissingParent));
}

fn pi() -> Option<Supervisor> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../pi-runner");
    if !root
        .join("../../../node_modules/@earendil-works/pi-coding-agent")
        .exists()
    {
        eprintln!("SKIP Pi: workspace dependencies unavailable");
        return None;
    }
    Some(Supervisor {
        arguments: vec![root.join("index.ts").into_os_string()],
        ..runner("substitute")
    })
}

#[tokio::test]
async fn taskless_maintenance_round_trip_with_real_adapter() {
    let Some(supervisor) = pi() else { return };
    let mut spec = spec();
    spec.start.task_id = None;
    spec.start.mode = core_wire::runner::v1::Mode::Maintain;
    spec.start.maintain_reason = Some(core_wire::runner::v1::MaintainReason::Budget);
    spec.start.inputs.clear();
    spec.history.checkpoint.pending_input_ids.clear();
    let mut handle = supervisor.start(spec, &call()).await.unwrap();
    let mut finished = false;
    while let Some(event) = timeout(Duration::from_secs(160), handle.events.recv())
        .await
        .unwrap()
    {
        let (request_id, seq) = match event {
            RunEvent::Checkpoint {
                request_id,
                seq,
                snapshot,
                ..
            } => {
                assert!(snapshot.events.is_empty());
                (Some(request_id), seq)
            }
            RunEvent::Message(frame) => {
                assert!(matches!(frame.message, Message::Finish { .. }));
                finished = true;
                (frame.request_id, frame.seq)
            }
        };
        handle
            .commands
            .send(RunCommand {
                request_id,
                message: Message::Ack {
                    seq,
                    committed_through: 0,
                },
            })
            .await
            .unwrap();
    }
    assert_eq!(handle.outcome.await.unwrap(), RunOutcome::Completed);
    assert!(finished);
}

async fn loopback() -> tokio::net::TcpListener {
    // The developer machine's ephemeral range overlaps Fetch's blocked ports.
    for _ in 0..32 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        if !matches!(
            listener.local_addr().unwrap().port(),
            1719 | 1720 | 1723 | 2049 | 3659 | 4045 | 4190 | 5060 | 5061 | 6000 | 6566 | 6665
                ..=6669 | 6679 | 6697 | 10080
        ) {
            return listener;
        }
    }
    panic!("No usable loopback port")
}

async fn model(spec: &mut RunSpec, propose: bool) -> tokio::task::JoinHandle<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let compact = spec.start.maintain_reason.is_some();
    let listener = loopback().await;
    spec.start.endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        loop {
            let n = stream.read_buf(&mut bytes).await.unwrap();
            assert!(n > 0 && bytes.len() < 1024 * 1024);
            if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                let header = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
                assert!(header.contains("authorization: bearer fixture-key"));
                let len: usize = header
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                if bytes.len() >= end + 4 + len {
                    break;
                }
            }
        }
        let body = if propose {
            concat!(
                "data: {\"id\":\"answer\",\"model\":\"mock\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"work\",\"tool_calls\":[{\"index\":0,\"id\":\"call-pi\",\"type\":\"function\",\"function\":{\"name\":\"broker\",\"arguments\":\"{\\\"action\\\":\\\"tool.search\\\"}\"}}]}}]}\n\n",
                "data: {\"id\":\"answer\",\"model\":\"mock\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":1,\"total_tokens\":8}}\n\n",
                "data: [DONE]\n\n"
            )
        } else {
            concat!(
                "data: {\"id\":\"answer\",\"model\":\"mock\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"}}]}\n\n",
                "data: {\"id\":\"answer\",\"model\":\"mock\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":1,\"total_tokens\":8}}\n\n",
                "data: [DONE]\n\n"
            )
        };
        let body = if compact {
            body.replace(r#""content":"ok""#, r###""content":"## Note\nKeep""###)
        } else {
            body.to_owned()
        };
        let wire = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(wire.as_bytes()).await.unwrap();
        String::from_utf8(bytes).unwrap()
    })
}

#[tokio::test]
async fn pi_answer_reports_the_granted_invocation_and_usage() {
    let Some(supervisor) = pi() else { return };
    let mut spec = spec();
    let service = model(&mut spec, false).await;
    let mut handle = supervisor.start(spec, &call()).await.unwrap();
    let mut through = 0;
    let mut receipt = false;
    while let Some(event) = timeout(Duration::from_secs(160), handle.events.recv())
        .await
        .unwrap()
    {
        let command = match event {
            RunEvent::Checkpoint {
                request_id,
                seq,
                snapshot,
                ..
            } => {
                through = snapshot.checkpoint.through;
                RunCommand {
                    request_id: Some(request_id),
                    message: Message::Ack {
                        seq,
                        committed_through: through,
                    },
                }
            }
            RunEvent::Message(frame) => {
                let message = match frame.message {
                    Message::ModelPermitRequest { .. } => Message::ModelPermit {
                        invoke_id: "invoke".into(),
                        credential: "fixture-key".into(),
                        expires_at: 4102444800000,
                        system_prompt: "fresh".into(),
                        volatile_prompt: "now".into(),
                    },
                    Message::TextDelta { .. } => continue,
                    Message::Usage(u) => {
                        assert_eq!(u.invoke_id, "invoke");
                        assert_eq!((u.input_tokens, u.output_tokens), (7, 1));
                        receipt = true;
                        continue;
                    }
                    Message::Finish {
                        consumed_input_ids, ..
                    } => {
                        assert!(receipt);
                        assert_eq!(consumed_input_ids, ["i"]);
                        Message::Ack {
                            seq: frame.seq,
                            committed_through: through,
                        }
                    }
                    _ => panic!("unexpected event"),
                };
                RunCommand {
                    request_id: frame.request_id,
                    message,
                }
            }
        };
        handle.commands.send(command).await.unwrap();
    }
    assert_eq!(handle.outcome.await.unwrap(), RunOutcome::Completed);
    service.await.unwrap();
}

fn append(snapshot: &mut Snapshot, id: &str, body: serde_json::Value) {
    let mut record = snapshot.events.last().unwrap().clone();
    record.parent_id = Some(record.event_id);
    record.event_id = id.into();
    record.seq += 1;
    record.event = serde_json::from_value(body).unwrap();
    snapshot.checkpoint.through = record.seq;
    snapshot.checkpoint.branch_head = record.event_id.clone();
    snapshot.events.push(record);
}

#[test]
fn revoked_tool_pairs_and_deleted_handover_boundary_keep_visible_tail() {
    for target in ["request", "result"] {
        let mut history = spec().history;
        append(
            &mut history,
            "request",
            json!({"kind":"tool_request","payload":{"callId":"call","providerId":"p","name":"lookup","arguments":{"secret":"removed"}}}),
        );
        append(
            &mut history,
            "result",
            json!({"kind":"tool_result","payload":{"callId":"call","outcome":"succeeded","result":"removed","media":[]}}),
        );
        append(
            &mut history,
            "keep",
            json!({"kind":"assistant","payload":{"content":[{"type":"text","text":"removed"}]}}),
        );
        append(
            &mut history,
            "visible",
            json!({"kind":"assistant","payload":{"content":[{"type":"text","text":"retained"}]}}),
        );
        append(
            &mut history,
            "note",
            json!({"kind":"handover","payload":{"from":0,"through":0,"source_first_id":"root","source_last_id":"root","source_first_ms":0,"source_last_ms":0,"keep_from":"keep","summary":"clean","checkpoint":"c"}}),
        );
        append(
            &mut history,
            "erase",
            json!({"kind":"redaction","payload":{"event_ids":[target,"keep"],"privacy_epoch":1,"reason":"deleted"}}),
        );
        let mut full = history.clone();
        full.events[5].event = Event::Notice {
            role: core_domain::session::v1::NoticeRole::System,
            content: vec![],
        };
        full.project().unwrap();
        assert!(!serde_json::to_string(&full).unwrap().contains("removed"));
        let mut old = history.clone();
        old.project().unwrap();
        assert!(old.checkpoint.summary_id.is_none());
        append(
            &mut history,
            "rebuilt",
            json!({"kind":"handover","payload":{"history_through":6,"from":1,"through":4,
            "source_first_id":"request","source_last_id":"visible","source_first_ms":0,"source_last_ms":0,"keep_from":"keep","summary":"clean","checkpoint":"c"}}),
        );
        history.project().unwrap();
        assert!(
            history
                .events
                .iter()
                .any(|e| matches!(&e.event, Event::Handover{keep_from,..} if keep_from=="visible"))
        );
        assert_eq!(history.events[0].event_id, "visible");
        history.validate_anchor().unwrap();
        history.checkpoint.privacy_epoch += 1;
        assert_eq!(
            history.validate_anchor(),
            Err(SessionError::InvalidCoverage)
        );
    }
}

#[test]
fn large_history_uses_only_the_verified_tail() {
    let mut history = spec().history;
    let count = 48;
    for i in 0..count {
        append(
            &mut history,
            &format!("old{i}"),
            json!({"kind":"assistant","payload":{"content":[]}}),
        );
        history.events.last_mut().unwrap().event = Event::Assistant {
            content: vec![core_wire::content::Content::Text {
                text: "a".repeat(1024 * 1024),
            }],
        };
    }
    append(
        &mut history,
        "tail",
        json!({"kind":"notice","payload":{"role":"system","content":[{"type":"text","text":"keep"}]}}),
    );
    append(
        &mut history,
        "summary",
        json!({"kind":"handover","payload":{"from":1,"through":count,"source_first_id":"old0","source_last_id":"old47","source_first_ms":0,"source_last_ms":0,"keep_from":"tail","summary":"retained context","checkpoint":"c"}}),
    );
    let start = Instant::now();
    history.project().unwrap();
    let bytes = serde_json::to_vec(&history).unwrap();
    eprintln!(
        "48 MiB projection: {:?}, {} bytes",
        start.elapsed(),
        bytes.len()
    );
    #[cfg(target_os = "linux")]
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status
            .lines()
            .filter(|s| s.starts_with("VmHWM:") || s.starts_with("VmRSS:"))
        {
            eprintln!("{line}");
        }
    }
    assert_eq!(history.events.len(), 2);
    assert!(bytes.len() < 2048);
    history.anchor.as_mut().unwrap().parent_seq += 1;
    assert!(history.validate_anchor().is_err());
}

#[tokio::test]
async fn uncompressed_history_larger_than_transfer_limit_can_start_maintenance() {
    let supervisor = runner("hold");
    let mut maintenance = spec();
    maintenance.start.mode = core_wire::runner::v1::Mode::Maintain;
    maintenance.start.maintain_reason = Some(core_wire::runner::v1::MaintainReason::Budget);
    maintenance.start.task_id = None;
    maintenance.start.inputs.clear();
    maintenance.history.checkpoint.pending_input_ids.clear();
    append(
        &mut maintenance.history,
        "large",
        json!({"kind":"assistant","payload":{"content":[]}}),
    );
    maintenance.history.events[1].event = Event::Assistant {
        content: vec![core_wire::content::Content::Text {
            text: "界".repeat(12 * 1024 * 1024),
        }],
    };
    maintenance.start.committed_through = 1;
    let mut bg = supervisor.start(maintenance, &call()).await.unwrap();
    assert!(bg.events.recv().await.is_some());
    assert_eq!(supervisor.maintenance_slots.available_permits(), 0);
    let mut chat = supervisor.start(spec(), &call()).await.unwrap();
    assert!(chat.events.recv().await.is_some());
    bg.cancel.cancel();
    chat.cancel.cancel();
    assert_eq!(chat.outcome.await.unwrap(), RunOutcome::Cancelled);
    assert_eq!(bg.outcome.await.unwrap(), RunOutcome::Cancelled);
}

#[tokio::test]
async fn supervisor_switches_engines_with_pending_calls_and_recovers_committed_finish() {
    use core_wire::runner::v1::{ToolOutcome, ToolResult};
    let Some(pi) = pi() else { return };
    let stub = runner("substitute");
    let mut history = spec().history;
    let mut ids = Vec::new();
    for stage in 0..4 {
        let mut run = spec();
        run.history = history.clone();
        run.generation = stage + 1;
        run.start.committed_through = history.checkpoint.through;
        run.pending_calls = history
            .checkpoint
            .pending_call_ids
            .iter()
            .map(|id| (id.clone(), PendingState::Settled))
            .collect();
        run.start.tools = if stage == 1 {
            serde_json::from_value(
                json!([{"name":"fixture","description":"fixture","inputSchema":{}}]),
            )
            .unwrap()
        } else {
            core_runner::tools::builtins().unwrap()
        };
        let service = if stage == 0 || stage == 2 {
            Some(model(&mut run, stage == 0).await)
        } else {
            None
        };
        let runner = if stage == 1 { &stub } else { &pi };
        let mut handle = runner.start(run, &call()).await.unwrap();
        let mut looked_up = false;
        while let Some(event) = timeout(Duration::from_secs(160), handle.events.recv())
            .await
            .unwrap()
        {
            let cmd = match event {
                RunEvent::Checkpoint {
                    request_id,
                    seq,
                    mut snapshot,
                    ..
                } => {
                    history.events.append(&mut snapshot.events);
                    snapshot.events = std::mem::take(&mut history.events);
                    history = *snapshot;
                    RunCommand {
                        request_id: Some(request_id),
                        message: Message::Ack {
                            seq,
                            committed_through: history.checkpoint.through,
                        },
                    }
                }
                RunEvent::Message(frame) => {
                    let message = match frame.message {
                        Message::ToolIntent { proposal, .. } => {
                            assert!(stage < 2);
                            assert_eq!(
                                history.checkpoint.pending_call_ids,
                                std::slice::from_ref(&proposal.call_id)
                            );
                            ids.push(proposal.call_id.clone());
                            handle
                                .commands
                                .send(RunCommand {
                                    request_id: frame.request_id,
                                    message: Message::ToolPending {
                                        call_id: proposal.call_id,
                                        state: PendingState::Approval,
                                    },
                                })
                                .await
                                .unwrap();
                            break;
                        }
                        Message::ToolLookup { call_id } => {
                            assert!(!looked_up && Some(&call_id) == ids.last());
                            looked_up = true;
                            Message::ToolResult(ToolResult {
                                call_id,
                                outcome: ToolOutcome::Succeeded,
                                result: json!({"receipt":stage}),
                                media: vec![],
                            })
                        }
                        Message::ModelPermitRequest { .. } => {
                            assert!(service.is_some());
                            Message::ModelPermit {
                                invoke_id: "invoke".into(),
                                credential: "fixture-key".into(),
                                expires_at: 4102444800000,
                                system_prompt: "fresh".into(),
                                volatile_prompt: "now".into(),
                            }
                        }
                        Message::Usage(_) | Message::TextDelta { .. } => continue,
                        Message::Finish {
                            consumed_input_ids, ..
                        } => {
                            assert_eq!(consumed_input_ids, ["i"]);
                            if stage == 2 {
                                break;
                            } // durable checkpoint, lost Finish Ack
                            assert_eq!(stage, 3);
                            Message::Ack {
                                seq: frame.seq,
                                committed_through: history.checkpoint.through,
                            }
                        }
                        _ => panic!("unexpected response"),
                    };
                    RunCommand {
                        request_id: frame.request_id,
                        message,
                    }
                }
            };
            handle.commands.send(cmd).await.unwrap();
        }
        drop(handle.commands);
        assert_eq!(
            handle.outcome.await.unwrap(),
            match stage {
                0 | 1 => RunOutcome::AwaitingApproval,
                2 => RunOutcome::Cancelled,
                _ => RunOutcome::Completed,
            }
        );
        assert_eq!(looked_up, stage == 1 || stage == 2);
        if let Some(service) = service {
            service.await.unwrap();
        }
    }
    assert_eq!(ids.len(), 2);
    assert_eq!(
        history
            .events
            .iter()
            .filter(|e| matches!(e.event, Event::Input { .. }))
            .count(),
        1
    );
    assert_eq!(
        history
            .events
            .iter()
            .filter(|e| matches!(e.event, Event::ToolResult(_)))
            .count(),
        2
    );
}

#[tokio::test]
async fn model_in_flight_is_cancellable_and_not_a_tool_effect() {
    let Some(pi) = pi() else { return };
    let listener = loopback().await;
    let mut run = spec();
    run.start.endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let mut handle = pi.start(run, &call()).await.unwrap();
    let RunEvent::Checkpoint {
        seq,
        request_id,
        snapshot,
        ..
    } = handle.events.recv().await.unwrap()
    else {
        panic!()
    };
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
    let RunEvent::Message(frame) = handle.events.recv().await.unwrap() else {
        panic!()
    };
    assert!(matches!(frame.message, Message::ModelPermitRequest { .. }));
    handle
        .commands
        .send(RunCommand {
            request_id: frame.request_id,
            message: Message::ModelPermit {
                invoke_id: "inflight".into(),
                credential: "fixture-key".into(),
                expires_at: 4102444800000,
                system_prompt: "fresh".into(),
                volatile_prompt: "now".into(),
            },
        })
        .await
        .unwrap();
    let _request = timeout(Duration::from_secs(5), listener.accept())
        .await
        .unwrap()
        .unwrap();
    handle.cancel.cancel();
    assert_eq!(handle.outcome.await.unwrap(), RunOutcome::Cancelled);
}

#[tokio::test]
async fn crash_and_rpc_before_or_after_ack_observe_commit_boundaries() {
    for mode in ["before-ack", "after-ack", "early-permit", "finish-exit"] {
        let mut handle = runner(mode).start(spec(), &call()).await.unwrap();
        let RunEvent::Checkpoint {
            seq, request_id, ..
        } = handle.events.recv().await.unwrap()
        else {
            panic!()
        };
        if mode == "after-ack" || mode == "finish-exit" {
            handle
                .commands
                .send(RunCommand {
                    request_id: Some(request_id),
                    message: Message::Ack {
                        seq,
                        committed_through: 0,
                    },
                })
                .await
                .unwrap();
        }
        if mode == "finish-exit" {
            let RunEvent::Message(frame) = handle.events.recv().await.unwrap() else {
                panic!()
            };
            assert!(matches!(frame.message, Message::Finish { .. }));
            handle
                .commands
                .send(RunCommand {
                    request_id: frame.request_id,
                    message: Message::Ack {
                        seq: frame.seq,
                        committed_through: 0,
                    },
                })
                .await
                .unwrap();
        }
        assert!(handle.events.recv().await.is_none());
        assert_eq!(
            handle.outcome.await.unwrap(),
            match mode {
                "early-permit" => RunOutcome::Recoverable(FailureCode::InvalidFrame),
                "finish-exit" => RunOutcome::Completed,
                _ => RunOutcome::Recoverable(FailureCode::Disconnected),
            }
        );
    }
}

fn resumed(state: PendingState) -> RunSpec {
    let mut run = spec();
    append(
        &mut run.history,
        "pending",
        json!({"kind":"tool_request","payload":{"callId":"resume","providerId":"call","name":"fixture","arguments":{}}}),
    );
    run.history
        .checkpoint
        .pending_call_ids
        .push("resume".into());
    run.pending_calls.insert("resume".into(), state);
    run.start.committed_through = 1;
    run
}

#[tokio::test]
async fn recovery_uses_authoritative_status_and_only_looks_up_unknown_effect() {
    for state in [
        PendingState::Approval,
        PendingState::Executing,
        PendingState::Settled,
    ] {
        let handle = runner("exit").start(resumed(state), &call()).await.unwrap();
        assert_eq!(
            handle.outcome.await.unwrap(),
            match state {
                PendingState::Approval => RunOutcome::AwaitingApproval,
                PendingState::Executing => RunOutcome::UnknownEffect,
                PendingState::Settled => RunOutcome::Recoverable(FailureCode::Disconnected),
            }
        );
    }
    let mut handle = runner("substitute")
        .start(resumed(PendingState::Settled), &call())
        .await
        .unwrap();
    let RunEvent::Message(frame) = handle.events.recv().await.unwrap() else {
        panic!()
    };
    let Message::ToolLookup { call_id } = frame.message else {
        panic!()
    };
    handle
        .commands
        .send(RunCommand {
            request_id: frame.request_id,
            message: Message::ToolResult(core_wire::runner::v1::ToolResult {
                call_id,
                outcome: core_wire::runner::v1::ToolOutcome::Unknown,
                result: json!({}),
                media: vec![],
            }),
        })
        .await
        .unwrap();
    assert!(handle.events.recv().await.is_none());
    assert_eq!(handle.outcome.await.unwrap(), RunOutcome::UnknownEffect);
}

#[cfg(unix)]
#[test]
fn group_cannot_outlive_early_leader_exit_or_runtime_drop() {
    use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
    for mode in ["orphan", "hang"] {
        let supervisor = runner(mode);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let pid = runtime.block_on(async {
            let mut handle = supervisor.start(spec(), &call()).await.unwrap();
            let RunEvent::Message(frame) = handle.events.recv().await.unwrap() else {
                panic!()
            };
            let Message::TextDelta { text, .. } = frame.message else {
                panic!()
            };
            if mode == "orphan" {
                assert_eq!(
                    handle.outcome.await.unwrap(),
                    RunOutcome::Recoverable(FailureCode::Disconnected)
                );
            }
            Pid::from_raw(text.parse().unwrap())
        });
        drop(runtime);
        let until = std::time::Instant::now() + Duration::from_secs(8);
        while supervisor.reaper.quarantined() > 0 && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(kill(pid, None), Err(Errno::ESRCH));
        assert_eq!(supervisor.chat_slots.available_permits(), 1);
    }
}

#[test]
fn core_owns_device_capability_mapping() {
    let tools = core_runner::tools::builtins().unwrap();
    assert_eq!(tools[0].name, "broker");
    let mut call = core_wire::runner::v1::ToolCall {
        call_id: "c".into(),
        provider_id: "p".into(),
        name: tools[1].name.clone(),
        arguments: Default::default(),
    };
    assert_eq!(
        core_runner::tools::action(&call).unwrap()["action"],
        "device.computer"
    );
    call.arguments.insert("action".into(), "spoof".into());
    assert!(core_runner::tools::action(&call).is_err());
}

#[tokio::test]
async fn hostile_peer_cannot_forge_results_reuse_calls_or_omit_pending_ids() {
    for mode in [
        "forge-result",
        "forge-maintain",
        "forge-reuse",
        "forge-missing-pending",
        "permit-finish",
    ] {
        let mut run = spec();
        match mode {
            "forge-result" => run = resumed(PendingState::Settled),
            "forge-maintain" => {
                run.start.mode = core_wire::runner::v1::Mode::Maintain;
                run.start.maintain_reason = Some(core_wire::runner::v1::MaintainReason::Prepare);
                run.start.inputs.clear();
            }
            "forge-reuse" => {
                append(
                    &mut run.history,
                    "prior",
                    json!({"kind":"tool_request","payload":{"callId":"stolen","providerId":"p","name":"fixture","arguments":{}}}),
                );
                append(
                    &mut run.history,
                    "forgot",
                    json!({"kind":"redaction","payload":{"event_ids":["prior"],"privacy_epoch":1,"reason":"forgotten"}}),
                );
                run.start.committed_through = 2;
            }
            _ => (),
        }
        let mut handle = runner(mode).start(run, &call()).await.unwrap();
        if mode == "permit-finish" {
            let RunEvent::Message(frame) = handle.events.recv().await.unwrap() else {
                panic!()
            };
            handle
                .commands
                .send(RunCommand {
                    request_id: frame.request_id,
                    message: Message::ModelPermit {
                        invoke_id: "invoke".into(),
                        credential: "fixture".into(),
                        expires_at: 4102444800000,
                        system_prompt: "".into(),
                        volatile_prompt: "".into(),
                    },
                })
                .await
                .unwrap();
        }
        assert!(
            timeout(Duration::from_secs(6), handle.events.recv())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            handle.outcome.await.unwrap(),
            RunOutcome::Recoverable(FailureCode::InvalidFrame),
            "{mode}"
        );
    }
}

#[tokio::test]
async fn late_input_cannot_reuse_a_tombstone_id() {
    let mut run = spec();
    append(
        &mut run.history,
        "withdraw",
        json!({"kind":"redaction","payload":{"event_ids":["reserved"],"privacy_epoch":1,"reason":"forgotten"}}),
    );
    run.start.committed_through = 1;
    let mut input = run.start.inputs[0].clone();
    input.event_id = "reserved".into();
    let mut handle = runner("hold").start(run, &call()).await.unwrap();
    assert!(handle.events.recv().await.is_some());
    handle
        .commands
        .send(RunCommand {
            request_id: None,
            message: Message::AddInput(input),
        })
        .await
        .unwrap();
    assert_eq!(
        handle.outcome.await.unwrap(),
        RunOutcome::Recoverable(FailureCode::InvalidFrame)
    );
}

#[tokio::test]
async fn silence_window_tolerates_late_init_missed_pings_and_slow_consumer() {
    for mode in ["late-init", "stalled", "backpressure"] {
        let mut supervisor = runner(mode);
        // Exercise multiple missed beats without reducing the production
        // inactivity, handshake, write or consumer budget.
        supervisor.timeouts.heartbeat = Duration::from_millis(80);
        let mut handle = supervisor.start(spec(), &call()).await.unwrap();
        let expected = match mode {
            "backpressure" => 24,
            "stalled" => 2,
            _ => 1,
        };
        for index in 0..expected {
            let Some(RunEvent::Message(frame)) = handle.events.recv().await else {
                panic!("premature disconnect {mode}")
            };
            assert!(matches!(frame.message, Message::TextDelta { .. }));
            if mode == "backpressure" && index == 0 {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        drop(handle.events);
        assert_eq!(handle.outcome.await.unwrap(), RunOutcome::Cancelled);
    }
}

#[tokio::test]
async fn no_initialized_times_out_in_handshake_and_parallel_permits_are_rejected() {
    let mut supervisor = runner("no-init");
    supervisor.timeouts.handshake = Duration::from_secs(2);
    let handle = supervisor.start(spec(), &call()).await.unwrap();
    assert_eq!(
        handle.outcome.await.unwrap(),
        RunOutcome::Recoverable(FailureCode::HandshakeTimeout)
    );
    let mut handle = runner("double-permit")
        .start(spec(), &call())
        .await
        .unwrap();
    assert!(matches!(
        handle.events.recv().await,
        Some(RunEvent::Message(_))
    ));
    assert!(handle.events.recv().await.is_none());
    assert_eq!(
        handle.outcome.await.unwrap(),
        RunOutcome::Recoverable(FailureCode::InvalidFrame)
    );
}

fn projected_history() -> RunSpec {
    let mut run = spec();
    let history = &mut run.history;
    history.checkpoint.pending_input_ids.clear();
    append(
        history,
        "old-delete",
        json!({"kind":"redaction","payload":{"event_ids":["elsewhere"],"reason":"replaced","privacy_epoch":1}}),
    );
    append(
        history,
        "i",
        json!({"kind":"input","payload":{"content":[{"type":"text","text":"hello"}],"input_seq":1,"request_hash":"hash","delivery":"prompt"}}),
    );
    append(
        history,
        "keep",
        json!({"kind":"assistant","payload":{"content":[{"type":"text","text":"kept"}]}}),
    );
    append(
        history,
        "h",
        json!({"kind":"handover","payload":{
            "from":2,"through":3,"source_first_id":"i","source_last_id":"keep","source_first_ms":0,"source_last_ms":0,
            "keep_from":"keep","summary":"earlier","checkpoint":"cp"
        }}),
    );
    append(
        history,
        "continued",
        json!({"kind":"assistant","payload":{"content":[{"type":"text","text":"tail"}]}}),
    );
    run.start.committed_through = history.checkpoint.through;
    run.start.prepared_handover = Some(
        serde_json::from_value(json!({
            "firstEntry":"i","lastEntry":"continued","startedAt":0,"endedAt":0,"createdAt":100,
            "body":"prepared","branchHead":"continued","historyThrough":5,"privacyEpoch":1
        }))
        .unwrap(),
    );
    run
}

#[tokio::test]
async fn prepared_scope_survives_unrelated_withdrawals_and_replay_of_cut_input() {
    for (id, prepared) in [("unrelated", true), ("i", false), ("h", false)] {
        let mut run = projected_history();
        let replay = run.start.inputs[0].clone();
        append(
            &mut run.history,
            "withdraw",
            json!({"kind":"redaction","payload":{"event_ids":[id],"reason":"forgotten","privacy_epoch":2}}),
        );
        run.history.checkpoint.privacy_epoch = 2;
        run.start.committed_through = 6;
        if id == "i" {
            run.start.inputs.clear();
        }
        let mut handle = runner("inspect").start(run, &call()).await.unwrap();
        let RunEvent::Message(frame) = handle.events.recv().await.unwrap() else {
            panic!()
        };
        let Message::TextDelta { text, .. } = frame.message else {
            panic!()
        };
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["prepared"], prepared);
        assert_eq!(value["inputs"], 0);
        if prepared {
            assert_eq!(value["first"], "keep");
            handle
                .commands
                .send(RunCommand {
                    request_id: None,
                    message: Message::AddInput(replay),
                })
                .await
                .unwrap();
            assert!(
                timeout(Duration::from_millis(120), handle.events.recv())
                    .await
                    .is_err()
            );
        }
        handle.cancel.cancel();
        assert_eq!(handle.outcome.await.unwrap(), RunOutcome::Cancelled);
    }
    let mut run = projected_history();
    run.start.inputs[0].request_hash = "conflict".into();
    assert!(runner("inspect").start(run, &call()).await.is_err());
}

#[test]
fn independent_redaction_never_becomes_the_first_retained_entry() {
    for kind in ["summary", "handover"] {
        let mut history = spec().history;
        append(
            &mut history,
            "first",
            json!({"kind":"assistant","payload":{"content":[]}}),
        );
        append(
            &mut history,
            "hide",
            json!({"kind":"redaction","payload":{"event_ids":["unrelated"],"privacy_epoch":1,"reason":"forgotten"}}),
        );
        append(
            &mut history,
            "tail",
            json!({"kind":"assistant","payload":{"content":[{"type":"text","text":"visible"}]}}),
        );
        append(
            &mut history,
            "s",
            json!({"kind":kind,"payload":{"from":1,"through":1,"content":[{"type":"text","text":"body"}],
          "source_first_id":"first","source_last_id":"first","source_first_ms":0,"source_last_ms":0,
          "keep_from":"hide","summary":"body","checkpoint":"cp"}}),
        );
        history.project().unwrap();
        assert_eq!(history.events[0].event_id, "tail");
        if let Event::Handover { keep_from, .. } = &history.events[1].event {
            assert_eq!(keep_from, "tail");
        }
    }
}

fn chained_history(target: &str, episodes: bool) -> RunSpec {
    let mut run = spec();
    let snapshot = &mut run.history;

    for index in 1..=3 {
        let source = format!("source-{index}");
        let tail = format!("tail-{index}");
        let note = format!("h-{index}");
        let private = if index == 1 { "origin-only" } else { "public" };
        append(
            snapshot,
            &source,
            json!({"kind":"assistant","payload":{"content":[{"type":"text","text":private}]}}),
        );
        append(
            snapshot,
            &tail,
            json!({"kind":"assistant","payload":{"content":[{"type":"text","text":tail}]}}),
        );
        let through = snapshot.checkpoint.through;
        let summary = if index == 1 {
            "origin-only"
        } else {
            "origin-only middle-only"
        };
        append(
            snapshot,
            &note,
            json!({"kind":"handover","payload":{
                "from":through-1,"through":through,"source_first_id":source,"source_first_ms":0,"source_last_id":tail,"source_last_ms":0,
                "history_through":through,"episode":episodes.then_some("episode"),"keep_from":tail,"checkpoint":"cp","summary":summary
            }}),
        );
    }
    append(
        snapshot,
        "latest",
        json!({"kind":"assistant","payload":{"content":[{"type":"text","text":"newer"}]}}),
    );
    append(
        snapshot,
        "s-4",
        json!({"kind":"summary","payload":{"from":10,"through":10,"content":[
        {"type":"text","text":"origin-only middle-only"}]}}),
    );
    append(
        snapshot,
        "redact",
        json!({"kind":"redaction","payload":{"event_ids":[target],"privacy_epoch":1,"reason":"forgotten"}}),
    );
    run.start.committed_through = snapshot.checkpoint.through;
    run
}

#[tokio::test]
async fn three_handovers_and_a_summary_cannot_reintroduce_forgotten_text_into_model_payload() {
    let Some(supervisor) = pi() else { return };
    for (target, episodes) in [("source-1", true), ("source-1", false), ("h-2", true)] {
        let run = chained_history(target, episodes);
        let mut projected = run.history.clone();
        projected.project().unwrap();
        assert_eq!(
            projected.checkpoint.summary_id.as_deref(),
            if target == "h-2" { Some("h-1") } else { None }
        );
        let payload = watermark::model_payload(&supervisor, run).await;
        assert!(!payload.contains("middle-only"));
        assert_eq!(payload.contains("origin-only"), target == "h-2");
        assert!(payload.contains("newer"));
    }
}

#[tokio::test]
async fn terminal_usage_and_failure_survive_exit_and_consumer_backpressure() {
    for cancel in [false, true] {
        let mut handle = runner("failure-exit").start(spec(), &call()).await.unwrap();
        let Some(RunEvent::Message(permit)) = handle.events.recv().await else {
            panic!()
        };
        assert!(matches!(permit.message, Message::ModelPermitRequest { .. }));
        handle
            .commands
            .send(RunCommand {
                request_id: permit.request_id,
                message: Message::ModelPermit {
                    invoke_id: "test".into(),
                    credential: "fixture".into(),
                    expires_at: 4102444800000,
                    system_prompt: String::new(),
                    volatile_prompt: String::new(),
                },
            })
            .await
            .unwrap();
        // The 16-slot queue is full, with Usage in send() and Failure on the pipe.
        tokio::time::sleep(Duration::from_millis(800)).await;
        if cancel {
            handle.cancel.cancel();
            assert_eq!(
                timeout(Duration::from_secs(3), handle.outcome)
                    .await
                    .unwrap()
                    .unwrap(),
                RunOutcome::Cancelled
            );
            continue;
        }
        for _ in 0..16 {
            assert!(
                matches!(handle.events.recv().await,Some(RunEvent::Message(f)) if matches!(f.message,Message::TextDelta{..}))
            );
        }
        assert!(
            matches!(handle.events.recv().await,Some(RunEvent::Message(f)) if matches!(&f.message,Message::Usage(u) if u.input_tokens == 42))
        );
        assert_eq!(
            handle.outcome.await.unwrap(),
            RunOutcome::Recoverable(FailureCode::AuthFailed)
        );
    }
}

#[tokio::test]
async fn inherited_stdout_is_bounded_at_idle_even_mid_prefix_and_under_trickle() {
    for mode in [
        "inherited-output",
        "inherited-prefix",
        "inherited-half",
        "inherited-trickle",
    ] {
        let supervisor = runner(mode);
        let mut handle = supervisor.start(spec(), &call()).await.unwrap();
        assert!(
            matches!(handle.events.recv().await,Some(RunEvent::Message(f)) if matches!(f.message,Message::TextDelta{..}))
        );
        let started = Instant::now();
        assert_eq!(
            timeout(Duration::from_secs(9), handle.outcome)
                .await
                .unwrap()
                .unwrap(),
            RunOutcome::Recoverable(FailureCode::Disconnected),
            "{mode}"
        );
        let elapsed = started.elapsed();
        let min = if mode == "inherited-trickle" {
            Duration::from_secs(4)
        } else {
            Duration::from_millis(320)
        };
        assert!(
            elapsed >= min,
            "{mode} returned at {elapsed:?} instead of exercising timeout"
        );
        assert_eq!(supervisor.chat_slots.available_permits(), 1);
    }
}

#[tokio::test]
async fn initialization_broken_stdin_drains_buffered_failure() {
    let mut h = runner("init-failure").start(spec(), &call()).await.unwrap();
    let Some(RunEvent::Message(f)) = h.events.recv().await else {
        panic!()
    };
    assert!(matches!(f.message, Message::MediaRead { .. }));
    let _ = h
        .commands
        .send(RunCommand {
            request_id: f.request_id,
            message: Message::Failure {
                code: FailureCode::MediaUnavailable,
            },
        })
        .await;
    assert_eq!(
        h.outcome.await.unwrap(),
        RunOutcome::Recoverable(FailureCode::AuthFailed)
    );
}

#[tokio::test]
async fn rejects_each_zero_timeout_before_starting_a_process() {
    for index in 0..5 {
        let mut supervisor = runner("exit");
        let t = &mut supervisor.timeouts;
        *[
            &mut t.handshake,
            &mut t.heartbeat,
            &mut t.inactivity,
            &mut t.write,
            &mut t.consumer,
        ][index] = Duration::ZERO;
        assert!(matches!(
            supervisor.start(spec(), &call()).await,
            Err(core_domain::CoreError::Invalid)
        ));
    }
}

#[path = "supervisor/watermark.rs"]
mod watermark;

#[tokio::test]
async fn reserved_failure_precedes_slow_reap_but_capacity_does_not() {
    use core_wire::runner::v1::Mode;
    let mut supervisor = runner("hold");
    let script = r#"
      import(require('node:url').pathToFileURL(process.argv[1])).then(({Pipe}) => {
        const pipe = new Pipe();
        pipe.onStart = () => {
          pipe.send('Initialized');
          pipe.send('Failure', {code:'rate_limited'});
          process.stdout.write('', () => Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 8000));
        };
        return pipe.listen('fixture');
      });
    "#;
    supervisor.arguments = vec![
        "-e".into(),
        script.into(),
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../pi-runner/protocol.ts")
            .into_os_string(),
    ];
    supervisor.grace = Duration::from_secs(4);
    let ticket = supervisor.reserve(Mode::Answer).await.unwrap();
    let mut handle = supervisor
        .start_reserved(spec(), &call(), ticket, || Ok(()))
        .unwrap();
    assert!(
        timeout(Duration::from_secs(10), handle.events.recv())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        handle.outcome.try_recv().unwrap(),
        RunOutcome::Recoverable(FailureCode::RateLimited)
    );
    assert_eq!(supervisor.chat_slots.available_permits(), 0);
    assert!(
        timeout(Duration::from_millis(50), supervisor.reserve(Mode::Answer))
            .await
            .is_err()
    );
    supervisor.reaper.shutdown().await;
    assert_eq!(supervisor.chat_slots.available_permits(), 1);
    assert_eq!(supervisor.reaper.quarantined(), 0);
}

#[tokio::test]
async fn queued_and_last_boundary_cancellation_never_launches_a_child() {
    use core_domain::CoreError;
    use core_wire::runner::v1::Mode;
    let supervisor = runner("hold");
    let ticket = supervisor.reserve(Mode::Answer).await.unwrap();
    let queued = call();
    let start = supervisor.start(spec(), &queued);
    tokio::pin!(start);
    assert!(
        timeout(Duration::from_millis(10), &mut start)
            .await
            .is_err()
    );
    queued.cancel.cancel();
    assert!(matches!(start.await, Err(CoreError::Busy)));
    assert!(matches!(
        supervisor.start_reserved(spec(), &call(), ticket, || Err(CoreError::StaleFence)),
        Err(CoreError::StaleFence)
    ));
    assert_eq!(supervisor.chat_slots.available_permits(), 1);
    assert_eq!(
        supervisor
            .reaper
            .workspace_children(core_domain::site::DRILL)
            .unwrap()
            .0,
        0
    );
    supervisor.reaper.shutdown().await;
}
