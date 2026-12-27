//! D25 shares the existing FIFO and single WebSocket writer. One deadline
//! covers queue residence and the actual sink flush.
use super::*;
use futures_util::{Sink, SinkExt};

const BUDGET: Duration = Duration::from_secs(5);

pub(super) enum Frame {
    Untracked(Message),
    Confirmed {
        frame: Message,
        deadline: Instant,
        start: oneshot::Sender<oneshot::Receiver<()>>,
    },
}

impl Gateway {
    /// The DCP handshake supplies both the device grant and its fence.
    /// Neither may be reconstructed from a CLI frame or a replacement socket.
    #[cfg(feature = "local-compose")]
    pub(crate) fn cli_identity(
        &self,
        id: &str,
        socket: Uuid,
    ) -> Result<(WorkspaceContext, WriteFence)> {
        let c = self
            .connection(id)
            .filter(|c| {
                c.link.socket == socket && !c.cli_eof.is_cancelled() && !c.shutdown.is_cancelled()
            })
            .ok_or(CoreError::Forbidden)?;
        let live = c.live.lock().map_err(|_| CoreError::Internal)?;
        live.cli_identity.clone().ok_or(CoreError::Forbidden)
    }

    pub(super) fn cli_target(
        &self,
        id: &str,
        socket: Uuid,
        frame: &Message,
    ) -> Result<Arc<Connection>> {
        let c = self
            .connection(id)
            .filter(|c| c.link.socket == socket && c.live.lock().is_ok_and(|l| l.cli))
            .ok_or(CoreError::Forbidden)?;
        if !match frame {
            Message::Binary(_) => true,
            Message::Text(s) => serde_json::from_str::<Value>(s)
                .ok()
                .is_some_and(|v| v["type"].as_str().is_some_and(|s| s.starts_with("cli."))),
            _ => false,
        } {
            return Err(CoreError::Invalid);
        }
        Ok(c)
    }

    /// Ok confirms sink.send (including flush) on this exact socket.
    /// UnknownEffect means the writer started and delivery is uncertain.
    /// Every other error guarantees this frame was never passed to the sink.
    /// Call outside transactions. Dropping a queued wait withdraws the frame.
    pub async fn cli_send_confirmed(&self, id: &str, socket: Uuid, frame: Message) -> Result<()> {
        let deadline = Instant::now() + BUDGET;
        let c = self.cli_target(id, socket, &frame)?;
        if let Some(error) = c.write_failure(deadline) {
            return Err(error);
        }
        let (start, started) = oneshot::channel();
        c.cli_data
            .try_send(Frame::Confirmed {
                frame,
                deadline,
                start,
            })
            .map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => CoreError::Busy,
                mpsc::error::TrySendError::Closed(_) => CoreError::Forbidden,
            })?;
        let flushed = c.confirmation(started, deadline).await?;
        c.confirmation(flushed, deadline)
            .await
            .map_err(|_| CoreError::UnknownEffect)
    }

    // Serialize both handoffs with socket replacement. No lock spans an await.
    fn on_current<T>(&self, c: &Connection, signal: impl FnOnce() -> T) -> Option<T> {
        let links = self.links.lock().ok()?;
        let current = links.get(&c.link.device)?;
        if !std::ptr::eq(current.as_ref(), c)
            || c.stop.is_cancelled()
            || c.shutdown.is_cancelled()
            || c.cli_eof.is_cancelled()
        {
            return None;
        }
        Some(signal())
    }

    /// False retires a failed or stalled writer. Skip a cancelled queued
    /// frame so later traffic can continue using a healthy connection.
    pub(super) async fn write_cli<S: Sink<Message> + Unpin>(
        &self,
        c: &Connection,
        item: Frame,
        sink: &mut S,
    ) -> bool {
        let (frame, deadline, completion) = match item {
            Frame::Untracked(frame) => (frame, Instant::now() + BUDGET, None),
            Frame::Confirmed {
                frame,
                deadline,
                start,
            } => {
                if !c.live.lock().is_ok_and(|s| s.cli) {
                    return true;
                }
                let (complete, flushed) = oneshot::channel();
                // Losing to close() or a dropped caller forbids any write.
                match self.on_current(c, || {
                    Instant::now() < deadline && start.send(flushed).is_ok()
                }) {
                    None => return false,
                    Some(false) => return true,
                    Some(true) => (frame, deadline, Some(complete)),
                }
            }
        };
        let written = tokio::select! {
            biased;
            ()=c.stop.cancelled()=>false,
            ()=c.shutdown.cancelled()=>false,
            ()=c.cli_eof.cancelled()=>false,
            ()=tokio::time::sleep_until(deadline)=>false,
            result=sink.send(frame)=>result.is_ok(),
        };
        if !written {
            return false;
        }
        if let Some(complete) = completion {
            return self
                .on_current(c, || {
                    if Instant::now() < deadline {
                        let _ = complete.send(());
                    }
                })
                .is_some();
        }
        true
    }
}

impl Connection {
    fn write_failure(&self, deadline: Instant) -> Option<CoreError> {
        if self.shutdown.is_cancelled() {
            Some(CoreError::StaleFence)
        } else if self.stop.is_cancelled() || self.cli_eof.is_cancelled() {
            Some(CoreError::Forbidden)
        } else if Instant::now() >= deadline {
            Some(CoreError::Timeout)
        } else {
            None
        }
    }

    async fn confirmation<T>(&self, mut rx: oneshot::Receiver<T>, deadline: Instant) -> Result<T> {
        let lost = || self.write_failure(deadline).unwrap_or(CoreError::Forbidden);
        tokio::select! {
            biased;
            value=&mut rx=>return value.map_err(|_|lost()),
            ()=self.shutdown.cancelled()=>{},
            ()=self.stop.cancelled()=>{},
            ()=self.cli_eof.cancelled()=>{},
            ()=tokio::time::sleep_until(deadline)=>{},
        }
        // The writer may have won the race just before cancellation. Close
        // first, then consume any signal that was already accepted by send().
        rx.close();
        rx.try_recv().map_err(|_| lost())
    }
}
