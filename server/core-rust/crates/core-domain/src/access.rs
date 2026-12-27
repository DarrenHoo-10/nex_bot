use crate::error::{CoreError, Result};
use crate::ports::Call;
use core_wire::internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget};
use core_wire::public::RouteId;
use ring::digest::{SHA256, digest};
use std::collections::BTreeSet;
use uuid::Uuid;

pub type WorkspaceId = Uuid;

#[derive(Clone, Eq, PartialEq)]
pub enum Principal {
    User(String),
    Device(String),
    ExternalBot(String),
    Callback(String),
    Job(String),
}

#[derive(Clone)]
pub struct WorkspaceContext {
    wid: WorkspaceId,
    principal: Principal,
    capabilities: BTreeSet<String>,
    cut_epoch: u64,
    session: Option<Session>,
    request_id: Uuid,
}

#[derive(Clone, Eq, PartialEq)]
pub struct Session {
    pub id: String,
    pub version: u64,
}

#[derive(Clone, Copy)]
pub struct SignedEnvelope<'a> {
    pub raw: &'a [u8],
    pub signature: &'a [u8],
}

/// The envelope is untrusted until the adapter verifies the signature on
/// signed.raw. Check destination, nonce and revocation before granting access.
#[non_exhaustive]
pub struct Verification<'a> {
    pub signed: SignedEnvelope<'a>,
    pub envelope: &'a RouteEnvelope,
}

pub trait GrantVerifier: Send + Sync {
    fn verify(
        &self,
        request: Verification<'_>,
        call: &Call,
    ) -> impl Future<Output = Result<Grant>> + Send;
}

/// Directory facts, issued only through the verification callback.
pub struct Grant {
    destination: RouteTarget,
    principal: Principal,
    capabilities: BTreeSet<String>,
    cut_epoch: u64,
    session: Option<Session>,
}

impl Verification<'_> {
    pub fn grant(
        self,
        destination: RouteTarget,
        principal: Principal,
        capabilities: BTreeSet<String>,
        cut_epoch: u64,
        session: Option<Session>,
    ) -> Grant {
        Grant {
            destination,
            principal,
            capabilities,
            cut_epoch,
            session,
        }
    }
}

impl<T: GrantVerifier> crate::ports::Authorize for T {
    async fn check(
        &self,
        signed: SignedEnvelope<'_>,
        method: &str,
        route: RouteId,
        call: &Call,
    ) -> Result<WorkspaceContext> {
        call.check()?;
        let envelope: RouteEnvelope =
            serde_json::from_slice(signed.raw).map_err(|_| CoreError::Unauthorized)?;
        if signed.signature.is_empty()
            || envelope.version != ROUTE_VERSION
            || envelope.nonce.trim().is_empty()
            || method.is_empty()
            || !route.0.starts_with('/')
            || envelope.route.split_once(' ') != Some((method, route.0))
            || envelope.request_id.is_nil()
            || envelope.wid.is_nil()
            || envelope.session_id.is_some() != envelope.session_version.is_some()
            || envelope
                .session_id
                .as_ref()
                .is_some_and(|id| id.trim().is_empty())
            || expired(&envelope)
        {
            return Err(CoreError::Unauthorized);
        }
        let request = Verification {
            signed,
            envelope: &envelope,
        };
        let grant = call.wait_for(self.verify(request, call)).await?;
        call.check()?;
        if grant.destination.wid != envelope.wid || grant.destination.target != envelope.target {
            return Err(CoreError::Forbidden);
        }
        if grant.cut_epoch != envelope.cut_epoch
            || matches!(grant.principal, Principal::User(_)) != grant.session.is_some()
            || grant.session.as_ref().map(|s| &s.id) != envelope.session_id.as_ref()
            || grant.session.as_ref().map(|s| s.version) != envelope.session_version
            || expired(&envelope)
        {
            return Err(CoreError::Unauthorized);
        }
        Ok(WorkspaceContext {
            wid: grant.destination.wid,
            principal: grant.principal,
            capabilities: grant.capabilities,
            cut_epoch: grant.cut_epoch,
            session: grant.session,
            request_id: envelope.request_id,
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
    pub fn session(&self) -> Option<&Session> {
        self.session.as_ref()
    }
    pub fn request_id(&self) -> Uuid {
        self.request_id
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
        let lease = call
            .wait_for(authority.claim(LeaseClaim(self), call))
            .await?;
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
        claim: LeaseClaim<'_>,
        call: &Call,
    ) -> impl Future<Output = Result<Lease>> + Send;
}

pub struct LeaseClaim<'a>(&'a WorkspaceContext);

impl<'a> LeaseClaim<'a> {
    pub fn context(&self) -> &'a WorkspaceContext {
        self.0
    }
    pub fn issue(self, cut_id: Uuid, owner_boot: Uuid, epoch: u64) -> Lease {
        Lease {
            wid: self.0.wid,
            cut_epoch: self.0.cut_epoch,
            cut_id,
            owner_boot,
            epoch,
        }
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct Lease {
    wid: WorkspaceId,
    cut_id: Uuid,
    cut_epoch: u64,
    owner_boot: Uuid,
    epoch: u64,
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

    pub fn native_workspace(wid: WorkspaceId, epoch: u64) -> (WorkspaceContext, WriteFence) {
        let (mut context, fence) = workspace(wid, epoch);
        context.capabilities.insert("native-bearer".into());
        (context, fence)
    }

    pub fn workspace(wid: WorkspaceId, epoch: u64) -> (WorkspaceContext, WriteFence) {
        let context = WorkspaceContext {
            wid,
            principal: Principal::User("fixture".into()),
            session: Some(Session {
                id: "fixture".into(),
                version: 1,
            }),
            request_id: Uuid::from_u128(1),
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
