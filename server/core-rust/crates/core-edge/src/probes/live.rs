//! Composition inputs. G consumes the local monitor's latest measurements
//! and delegates only the six enumerated operations to the W service port.
//! No W database login or user session crosses into G.
use super::*;
use tokio::sync::{mpsc, oneshot};

// Scope is polled only by dispatch. Background cleanup never needs a sample.
tokio::task_local! {
    pub(super) static RUN: Uuid;
}

pub struct Sample {
    pub request_id: Uuid,
    pub cut_id: Uuid,
    pub epoch: u64,
    pub at: Instant,
    pub health: Measurement,
    /// Actual G response when the primary route is on hold and W is absent.
    pub held_primary_status: Option<u16>,
    pub resources: Option<Resources>,
    pub routes: BTreeMap<Uuid, LegacyRoute>,
}
pub enum Work {
    Status(oneshot::Sender<Result<u16>>),
    Read(oneshot::Sender<Result<Readings>>),
    Handshake(oneshot::Sender<Result<u16>>),
    Complete(String, oneshot::Sender<Result<Todo>>),
    Event(Todo, oneshot::Sender<Result<Todo>>),
    Remove(String, oneshot::Sender<Result<u64>>),
}
pub struct Request {
    pub cut_id: Uuid,
    pub epoch: u64,
    pub primary: Uuid,
    pub operation: Work,
}
impl Request {
    /// The private W bridge supplies its own current scope, independent
    /// of the request. Process this bounded queue serially so a close
    /// always follows a timed-out create, even if its receipt was lost.
    pub async fn dispatch(self, scope: (Uuid, u64, Uuid), host: &impl Ports) -> Result<()> {
        require((self.cut_id, self.epoch, self.primary) == scope)?;
        match self.operation {
            Work::Status(reply) => {
                let _ = reply.send(host.primary_status().await);
            }
            Work::Read(reply) => {
                let _ = reply.send(host.read().await);
            }
            Work::Handshake(reply) => {
                let _ = reply.send(host.dictation_handshake().await);
            }
            Work::Complete(id, reply) => {
                let _ = reply.send(host.create_completed(&id).await);
            }
            Work::Event(row, reply) => {
                let _ = reply.send(host.sync_event(&row).await);
            }
            Work::Remove(id, reply) => {
                let _ = reply.send(host.delete_and_count(&id).await);
            }
        }
        Ok(())
    }
}

// Site startup has no sample until root completes an authenticated
// measurement. Dropping a refresh must not leave the old sample usable.
pub type UpgradeReply = std::pin::Pin<Box<dyn Future<Output = Result<u16>> + Send>>;
pub type Upgrade = Arc<dyn Fn(Uuid) -> UpgradeReply + Send + Sync>;
pub enum Samples {
    Bound(watch::Receiver<Sample>),
    Site {
        updates: watch::Receiver<Option<Sample>>,
        upgrade: Upgrade,
        open: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    },
}
impl From<watch::Receiver<Sample>> for Samples {
    fn from(rx: watch::Receiver<Sample>) -> Self {
        Self::Bound(rx)
    }
}
pub struct Live {
    cut_id: Uuid,
    epoch: u64,
    primary: Uuid,
    samples: Samples,
    workspace: mpsc::Sender<Request>,
}
impl Live {
    pub fn new(cut: &Cut, samples: impl Into<Samples>, workspace: mpsc::Sender<Request>) -> Self {
        Self {
            cut_id: cut.permit.cut_id,
            epoch: cut.permit.cut_epoch,
            primary: cut.primary,
            samples: samples.into(),
            workspace,
        }
    }
    fn latest<T>(&self, read: impl FnOnce(&Sample) -> Result<T>) -> Result<T> {
        match &self.samples {
            Samples::Bound(rx) => self.checked(&rx.borrow(), rx.has_changed().is_ok(), read),
            Samples::Site { updates, open, .. } => {
                require(open())?;
                let current = updates.borrow();
                self.checked(
                    current.as_ref().ok_or(BUSY)?,
                    updates.has_changed().is_ok(),
                    read,
                )
            }
        }
    }
    fn checked<T>(
        &self,
        sample: &Sample,
        alive: bool,
        read: impl FnOnce(&Sample) -> Result<T>,
    ) -> Result<T> {
        require(
            alive
                && !sample.request_id.is_nil()
                && RUN.try_with(|run| *run).ok() == Some(sample.request_id)
                && sample.cut_id == self.cut_id
                && sample.epoch == self.epoch
                && Instant::now()
                    .checked_duration_since(sample.at)
                    .is_some_and(|d| d <= Duration::from_secs(5)),
        )?;
        read(sample)
    }
    async fn request<T>(&self, op: impl FnOnce(oneshot::Sender<Result<T>>) -> Work) -> Result<T> {
        let (tx, rx) = oneshot::channel();
        self.workspace
            .try_send(Request {
                cut_id: self.cut_id,
                epoch: self.epoch,
                primary: self.primary,
                operation: op(tx),
            })
            .map_err(|_| BUSY)?;
        rx.await.map_err(|_| BUSY)?
    }
}
impl Ports for Live {
    async fn measure(&self) -> Result<Measurement> {
        self.latest(|sample| {
            require(
                sample.health.listener_pid == std::process::id()
                    && sample.health.traffic == Traffic::Gateway,
            )?;
            Ok(sample.health.clone())
        })
    }
    async fn resources(&self) -> Result<Resources> {
        self.latest(|s| s.resources.clone().ok_or(BUSY))
    }
    async fn legacy_route(&self, wid: Uuid) -> Result<LegacyRoute> {
        self.latest(|s| s.routes.get(&wid).cloned().ok_or(DENIED))
    }
    async fn primary_status(&self) -> Result<u16> {
        let held = self.latest(|sample| {
            if sample.health.primary_writer == Traffic::Hold {
                require(matches!(sample.health.workspace, Process::Disabled))?;
                return sample.held_primary_status.map(Some).ok_or(BUSY);
            }
            Ok(None)
        })?;
        if let Some(status) = held {
            return Ok(status);
        }
        self.request(Work::Status).await
    }
    async fn read(&self) -> Result<Readings> {
        self.request(Work::Read).await
    }
    async fn dictation_handshake(&self) -> Result<u16> {
        if let Samples::Site { upgrade, .. } = &self.samples {
            let run = RUN.try_with(|r| *r).map_err(|_| DENIED)?;
            require(!run.is_nil())?;
            return upgrade(run).await;
        }
        self.request(Work::Handshake).await
    }
    async fn create_completed(&self, id: &str) -> Result<Todo> {
        self.request(|r| Work::Complete(id.to_owned(), r)).await
    }
    async fn sync_event(&self, event: &Todo) -> Result<Todo> {
        self.request(|r| Work::Event(event.clone(), r)).await
    }
    async fn delete_and_count(&self, id: &str) -> Result<u64> {
        self.request(|r| Work::Remove(id.to_owned(), r)).await
    }
}
