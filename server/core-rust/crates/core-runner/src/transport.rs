use core_wire::runner::v1::{FailureCode, Frame, MAX_FRAME_BYTES, VERSION};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransportError {
    Disconnected,
    Protocol(FailureCode),
}

use TransportError::{Disconnected, Protocol};

fn validate(frame: &Frame) -> Result<(), TransportError> {
    if frame.v != VERSION {
        return Err(Protocol(FailureCode::UnsupportedVersion));
    }
    if frame.run.is_empty() {
        return Err(Protocol(FailureCode::InvalidFrame));
    }
    Ok(())
}

/// Abandon the pipe after a read or write failure, including cancellation.
/// The peer may already have consumed part of the length prefix.
pub async fn read_frame(reader: &mut (impl AsyncRead + Unpin)) -> Result<Frame, TransportError> {
    read_limited(reader, MAX_FRAME_BYTES).await
}
pub(crate) async fn read_limited(
    reader: &mut (impl AsyncRead + Unpin),
    limit: usize,
) -> Result<Frame, TransportError> {
    let size = reader.read_u32().await.map_err(|_| Disconnected)? as usize;
    if size > limit {
        return Err(Protocol(FailureCode::LimitExceeded));
    }
    let mut bytes = vec![0; size];
    reader
        .read_exact(&mut bytes)
        .await
        .map_err(|_| Disconnected)?;
    let frame = serde_json::from_slice(&bytes).map_err(|_| Protocol(FailureCode::InvalidFrame))?;
    validate(&frame)?;
    Ok(frame)
}

pub async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &Frame,
) -> Result<(), TransportError> {
    write_limited(writer, frame, MAX_FRAME_BYTES).await
}
pub(crate) async fn write_limited(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &Frame,
    limit: usize,
) -> Result<(), TransportError> {
    validate(frame)?;
    let bytes = serde_json::to_vec(frame).map_err(|_| Protocol(FailureCode::InvalidFrame))?;
    if bytes.len() > limit {
        return Err(Protocol(FailureCode::LimitExceeded));
    }
    writer
        .write_u32(bytes.len() as u32)
        .await
        .map_err(|_| Disconnected)?;
    writer.write_all(&bytes).await.map_err(|_| Disconnected)?;
    writer.flush().await.map_err(|_| Disconnected)
}
