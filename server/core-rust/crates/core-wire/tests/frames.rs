use core_wire::public::{Delta, StreamFrame, TerminalFrame, TerminalKind};

#[test]
fn sse_deltas_have_no_durable_id() -> serde_json::Result<()> {
    let delta = StreamFrame::Delta(Delta {
        task_id: "t".into(),
        offset: 4,
        text: "a\nb".into(),
    });
    assert_eq!(
        delta.sse()?.as_deref(),
        Some("event: delta\ndata: {\"taskId\":\"t\",\"offset\":4,\"text\":\"a\\nb\"}\n\n")
    );
    assert_eq!(
        StreamFrame::Revoked.sse()?.as_deref(),
        Some("event: revoked\ndata: {}\n\n")
    );
    Ok(())
}

#[test]
fn terminal_header_is_little_endian_and_bounded() {
    let bytes = [1, 4, 3, 2, 1, 42];
    let frame = TerminalFrame::decode(&bytes).expect("valid frame");
    assert_eq!(frame.sid, 0x01020304);
    assert_eq!(frame.kind, TerminalKind::Output);
    assert_eq!(frame.encode().as_deref(), Some(bytes.as_slice()));
    assert!(TerminalFrame::decode(&bytes[..4]).is_none());
    assert!(TerminalFrame::decode(&[3, 0, 0, 0, 0]).is_none());
    assert!(TerminalFrame::decode(&vec![1; 6 + TerminalFrame::MAX_PAYLOAD]).is_none());
}
