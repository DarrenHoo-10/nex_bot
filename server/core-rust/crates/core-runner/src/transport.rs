use core_wire::runner::v1::{FailureCode, Frame, MAX_FRAME_BYTES, VERSION};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransportError {
    Disconnected,
    Protocol(FailureCode),
}

use TransportError::{Disconnected, Protocol};
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

// A descendant can inherit stdout. Only bound stalled reads after leader exit,
// never time spent handing an already decoded frame to Core. Each new byte
// renews the idle window, including inside a length prefix or large frame.
const EXIT_IDLE: Duration = Duration::from_millis(350);
// Charge only time spent reading after exit across all prefixes and bodies.
// Five seconds leaves room to drain a buffered frame without letting an
// inherited descriptor retain a slot by dripping a byte every 300 ms.
pub(crate) const EXIT_BUDGET: Duration = Duration::from_secs(5);

async fn fill(
    reader: &mut (impl AsyncRead + Unpin),
    mut bytes: &mut [u8],
    exited: &CancellationToken,
    remaining: &mut Duration,
) -> Result<(), TransportError> {
    while !bytes.is_empty() {
        let read = reader.read(bytes);
        tokio::pin!(read);
        let n = tokio::select! {
            biased;
            () = exited.cancelled() => {
                if remaining.is_zero(){return Err(Disconnected)}
                let begin=Instant::now();
                let result=tokio::time::timeout(EXIT_IDLE.min(*remaining),read).await.map_err(|_|Disconnected)?;
                *remaining=remaining.saturating_sub(begin.elapsed());
                result
            }
            result = &mut read => result,
        }.map_err(|_| Disconnected)?;
        if n == 0 {
            return Err(Disconnected);
        }
        bytes = &mut bytes[n..];
    }
    Ok(())
}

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
    let mut budget = EXIT_BUDGET;
    read_limited(
        reader,
        MAX_FRAME_BYTES,
        &CancellationToken::new(),
        &mut budget,
    )
    .await
}
pub(crate) async fn read_limited(
    reader: &mut (impl AsyncRead + Unpin),
    limit: usize,
    exited: &CancellationToken,
    remaining: &mut Duration,
) -> Result<Frame, TransportError> {
    let mut prefix = [0; 4];
    fill(reader, &mut prefix, exited, remaining).await?;
    let size = u32::from_be_bytes(prefix) as usize;
    if size > limit {
        return Err(Protocol(FailureCode::LimitExceeded));
    }
    let mut bytes = vec![0; size];
    fill(reader, &mut bytes, exited, remaining).await?;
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
