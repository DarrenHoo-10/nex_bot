use core_runner::transport::{TransportError, read_frame, write_frame};
use core_wire::runner::v1::{FailureCode, Frame, MAX_FRAME_BYTES, Message};

#[tokio::test]
async fn reads_and_writes_big_endian_framing() -> Result<(), TransportError> {
    let frame = Frame {
        v: 1,
        run: "r".into(),
        generation: 3,
        seq: 8,
        request_id: Some("q".into()),
        message: Message::Ack {
            seq: 7,
            committed_through: 4,
        },
    };
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &frame).await?;
    assert_eq!(bytes[..4], ((bytes.len() - 4) as u32).to_be_bytes());
    let decoded = read_frame(&mut bytes.as_slice()).await?;
    assert_eq!(decoded.request_id.as_deref(), Some("q"));
    assert!(matches!(
        decoded.message,
        Message::Ack {
            seq: 7,
            committed_through: 4
        }
    ));
    Ok(())
}

#[tokio::test]
async fn rejects_oversize_before_allocating_payload() {
    let header = (MAX_FRAME_BYTES as u32 + 1).to_be_bytes();
    assert!(matches!(
        read_frame(&mut header.as_slice()).await,
        Err(TransportError::Protocol(FailureCode::LimitExceeded))
    ));
}
