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
        slots: Arc::new(Semaphore::new(1)),
        handshake: Duration::from_secs(8),
        heartbeat: Duration::from_millis(500),
        grace: Duration::from_millis(250),
    }
}

fn spec() -> RunSpec {
    let history: Snapshot = serde_json::from_value(json!({
        "events": [{"kind":"session_start","payload":{"model":"mock"},"seq":0,"event_id":"root","conversation_id":"c","created_ms":0,"schema_version":1}],
        "applied_input_ids":[],"consumed_input_ids":[],"progress_length":0,
        "checkpoint":{"conversation_id":"c","through":0,"branch_id":"main","branch_head":"root",
        "privacy_epoch":1,"model":"mock","pending_call_ids":[],"pending_input_ids":["i"]}
    })).unwrap();
    let start = serde_json::from_value(json!({
        "mode":"answer","taskId":"task","conversationId":"c","taskInputIds":["i"],"provider":"openai",
        "model":"mock","endpoint":"http://127.0.0.1:1","policyRef":"fixture","systemPrompt":"","volatilePrompt":"",
        "brokerOnly":false,"imageInput":true,"tools":[],"committedThrough":0,"deadline":4102444800000_i64,
        "contextWindow":100000,"maxOutputTokens":1000,"calibrationTrusted":false,"blocked":[],
        "restrictPrivateNetwork":false,"allowedPrivateModelHosts":[],
        "inputs":[{"eventId":"i","seq":1,"delivery":"prompt","requestHash":"hash","content":[{"type":"text","text":"hello"}]}]
    })).unwrap();
    RunSpec {
        context: workspace(Default::default(), 1).0,
        run_id: "attempt".into(),
        generation: 3,
        start,
        history,
    }
}

#[tokio::test]
async fn checkpoint_and_finish_require_two_durable_acks() {
    let supervisor = runner("substitute");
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
    assert_eq!(supervisor.slots.available_permits(), 1);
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
    let supervisor = runner("hang");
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
        handshake: Duration::from_secs(60),
        heartbeat: Duration::from_secs(5),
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
    while let Some(event) = timeout(Duration::from_secs(70), handle.events.recv())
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

#[tokio::test]
async fn model_permit_is_outstanding_until_matching_usage() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    let Some(supervisor) = pi() else { return };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut spec = spec();
    spec.start.endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let service = tokio::spawn(async move {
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
        let body = concat!(
            "data: {\"id\":\"answer\",\"model\":\"mock\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"}}]}\n\n",
            "data: {\"id\":\"answer\",\"model\":\"mock\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":1,\"total_tokens\":8}}\n\n",
            "data: [DONE]\n\n"
        );
        let wire = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(wire.as_bytes()).await.unwrap();
    });
    let mut handle = supervisor.start(spec, &call()).await.unwrap();
    let mut through = 0;
    let mut receipt = false;
    while let Some(event) = timeout(Duration::from_secs(70), handle.events.recv())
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
