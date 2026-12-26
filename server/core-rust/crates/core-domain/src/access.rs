use crate::error::{CoreError, Result};
use crate::ports::Call;
use core_wire::internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget};
use ring::digest::{SHA256, digest};
use std::collections::BTreeSet;
use uuid::Uuid;

pub type WorkspaceId = Uuid;

#[derive(Clone, Eq, PartialEq)]
pub enum Principal {
    User(String),
    Device(String),
    ExternalBot(String),
    Job(String),
}

#[derive(Clone)]
pub struct WorkspaceContext {
    wid: WorkspaceId,
    principal: Principal,
    capabilities: BTreeSet<String>,
    cut_epoch: u64,
}

/// Implemented by the local verifier, which checks signature, route, nonce,
/// revocation, session version and expiry against its own trusted state.
pub trait GrantVerifier: Send + Sync {
    fn verify(
        &self,
        envelope: &RouteEnvelope,
        call: &Call,
    ) -> impl Future<Output = Result<Grant>> + Send;
}

/// Facts read from the verifier's directory. Never populated by serde.
pub struct Grant {
    pub destination: RouteTarget,
    pub principal: Principal,
    pub capabilities: BTreeSet<String>,
    pub cut_epoch: u64,
    pub session_id: String,
    pub session_version: u64,
}

impl<T: GrantVerifier> crate::ports::Authorize for T {
    async fn check(&self, envelope: &RouteEnvelope, call: &Call) -> Result<WorkspaceContext> {
        call.check()?;
        if envelope.version != ROUTE_VERSION
            || envelope.nonce.is_empty()
            || envelope.route.is_empty()
            || envelope.request_id.is_empty()
            || envelope.wid.is_nil()
            || expired(envelope)
        {
            return Err(CoreError::Unauthorized);
        }
        let grant = call.wait_for(self.verify(envelope, call)).await?;
        call.check()?;
        if grant.destination.wid != envelope.wid || grant.destination.target != envelope.target {
            return Err(CoreError::Forbidden);
        }
        if grant.cut_epoch != envelope.cut_epoch
            || grant.session_id != envelope.session_id
            || grant.session_version != envelope.session_version
            || expired(envelope)
        {
            return Err(CoreError::Unauthorized);
        }
        Ok(WorkspaceContext {
            wid: grant.destination.wid,
            principal: grant.principal,
            capabilities: grant.capabilities,
            cut_epoch: grant.cut_epoch,
        })
    }
}

fn expired(envelope: &RouteEnvelope) -> bool {
    i128::from(envelope.deadline) * 1_000_000
        <= time::OffsetDateTime::now_utc().unix_timestamp_nanos()
}

impl WorkspaceContext {
    pub fn wid(&self) -> WorkspaceId {
        self.wid
    }
    pub fn principal(&self) -> &Principal {
        &self.principal
    }
    pub fn capabilities(&self) -> &BTreeSet<String> {
        &self.capabilities
    }
    pub fn cut_epoch(&self) -> u64 {
        self.cut_epoch
    }

    /// Only a successful authority claim can issue a fence. The store must
    /// lock and recheck the authority row on every subsequent write.
    pub async fn claim(&self, authority: &impl LeaseAuthority, call: &Call) -> Result<WriteFence> {
        call.check()?;
        let lease = call.wait_for(authority.claim(self, call)).await?;
        call.check()?;
        if lease.wid != self.wid
            || lease.cut_epoch != self.cut_epoch
            || lease.owner_boot.is_nil()
            || lease.cut_id.is_nil()
        {
            return Err(CoreError::StaleFence);
        }
        Ok(WriteFence(lease))
    }
}

pub trait LeaseAuthority: Send + Sync {
    fn claim(
        &self,
        context: &WorkspaceContext,
        call: &Call,
    ) -> impl Future<Output = Result<Lease>> + Send;
}

#[derive(Clone, Eq, PartialEq)]
pub struct Lease {
    pub wid: WorkspaceId,
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub owner_boot: Uuid,
    pub epoch: u64,
}

#[derive(Clone, Eq, PartialEq)]
pub struct WriteFence(Lease);

impl WriteFence {
    pub fn wid(&self) -> WorkspaceId {
        self.0.wid
    }
    pub fn cut_id(&self) -> Uuid {
        self.0.cut_id
    }
    pub fn cut_epoch(&self) -> u64 {
        self.0.cut_epoch
    }
    pub fn owner_boot(&self) -> Uuid {
        self.0.owner_boot
    }
    pub fn epoch(&self) -> u64 {
        self.0.epoch
    }
}

#[derive(Clone, Eq, Hash, PartialEq)]
pub struct EffectKey(String);

impl EffectKey {
    /// Only stable business identifiers participate. Lengths disambiguate
    /// composite identifiers containing separators. Workspace is the other PK column.
    pub fn new(kind: &str, operation_id: &str, destination: &str, part: u32) -> Result<Self> {
        if [kind, operation_id, destination]
            .iter()
            .any(|s| s.trim().is_empty())
        {
            return Err(CoreError::Invalid);
        }
        Ok(Self(format!(
            "{}:{kind}{}:{operation_id}{}:{destination}:{part}",
            kind.len(),
            operation_id.len(),
            destination.len()
        )))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Rehydrate an outbox key after restart without changing its representation.
    pub fn from_stored(value: &str) -> Result<Self> {
        fn field(input: &str) -> Option<(&str, &str)> {
            let (size, rest) = input.split_once(':')?;
            rest.split_at_checked(size.parse().ok()?)
        }
        let (kind, rest) = field(value).ok_or(CoreError::Invalid)?;
        let (operation, rest) = field(rest).ok_or(CoreError::Invalid)?;
        let (destination, rest) = field(rest).ok_or(CoreError::Invalid)?;
        let part = rest
            .strip_prefix(':')
            .and_then(|n| n.parse().ok())
            .ok_or(CoreError::Invalid)?;
        let key = Self::new(kind, operation, destination, part)?;
        if key.as_str() != value {
            return Err(CoreError::Invalid);
        }
        Ok(key)
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct RequestHash([u8; 32]);

impl RequestHash {
    /// Callers supply the exact legacy byte sequence, before any JSON re-encoding.
    pub fn of(bytes: &[u8]) -> Self {
        let mut hash = [0; 32];
        hash.copy_from_slice(digest(&SHA256, bytes).as_ref());
        Self(hash)
    }

    pub fn bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

#[cfg(feature = "test-support")]
pub mod test_support {
    use super::*;

    pub fn workspace(wid: WorkspaceId, epoch: u64) -> (WorkspaceContext, WriteFence) {
        let context = WorkspaceContext {
            wid,
            principal: Principal::User("fixture".into()),
            capabilities: BTreeSet::new(),
            cut_epoch: 1,
        };
        let fence = WriteFence(Lease {
            wid,
            cut_id: Uuid::from_u128(1),
            cut_epoch: 1,
            owner_boot: Uuid::from_u128(u128::from(epoch) + 1),
            epoch,
        });
        (context, fence)
    }
}
