use crate::access::{EffectKey, WorkspaceContext, WorkspaceId};
use crate::error::{CoreError, Result};
pub use core_wire::internal::{DeliveryAck, RouteEnvelope, RouteTarget};
use core_wire::runner::v1::StartRun;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct Call {
    pub deadline: Instant,
    pub cancel: CancellationToken,
}

impl Call {
    // Only for local, cancellable authority checks. An interrupted external
    // delivery must enter reconciliation, never a generic timeout retry.
    pub(crate) async fn wait_for<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(CoreError::Busy),
            () = tokio::time::sleep_until(self.deadline) => Err(CoreError::Timeout),
            result = work => result,
        }
    }

    pub fn check(&self) -> Result<()> {
        if self.cancel.is_cancelled() {
            Err(CoreError::Busy)
        } else if Instant::now() >= self.deadline {
            Err(CoreError::Timeout)
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CredentialKind {
    Session,
    Device,
    DevicePair,
    ExternalBot,
    ExternalPair,
    Signal,
    OAuthState,
    Callback,
    Ticket,
}

pub struct CredentialRef {
    pub kind: CredentialKind,
    pub digest: [u8; 32],
}

#[derive(Clone, Eq, PartialEq)]
pub struct Effect {
    pub wid: WorkspaceId,
    pub key: EffectKey,
    pub kind: String,
    pub payload_ref: String,
    pub due_ms: i64,
}

pub struct RunSpec {
    pub context: WorkspaceContext,
    pub task_id: String,
    pub run_id: String,
    pub generation: u64,
    pub start: StartRun,
}

pub struct RunHandle {
    pub run_id: String,
    pub generation: u64,
    pub cancel: CancellationToken,
}

pub trait Directory: Send + Sync {
    fn resolve(
        &self,
        credential: &CredentialRef,
        call: &Call,
    ) -> impl Future<Output = Result<RouteTarget>> + Send;
}

pub trait Authorize: Send + Sync {
    fn check(
        &self,
        signed: crate::access::SignedEnvelope<'_>,
        method: &str,
        route: core_wire::public::RouteId,
        call: &Call,
    ) -> impl Future<Output = Result<WorkspaceContext>> + Send;
}

pub trait Channel: Send + Sync {
    fn deliver(
        &self,
        effect: &Effect,
        call: &Call,
    ) -> impl Future<Output = Result<DeliveryAck>> + Send;
}

pub trait Runner: Send + Sync {
    fn start(&self, spec: RunSpec, call: &Call) -> impl Future<Output = Result<RunHandle>> + Send;
}
