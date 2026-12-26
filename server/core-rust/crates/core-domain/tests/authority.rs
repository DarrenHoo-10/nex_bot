use core_domain::{
    CoreError, Result,
    access::{Grant, GrantVerifier, Lease, LeaseAuthority, Principal, WorkspaceContext},
    ports::{Authorize, Call},
};
use core_wire::internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target, Uuid};
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

struct DirectoryFixture;

impl GrantVerifier for DirectoryFixture {
    async fn verify(&self, _: &RouteEnvelope, _: &Call) -> Result<Grant> {
        Ok(Grant {
            destination: RouteTarget {
                target: Target::Workspace,
                wid: Uuid::from_u128(1),
            },
            principal: Principal::User("fixture".into()),
            capabilities: ["read".into()].into(),
            cut_epoch: 3,
            session_id: "s".into(),
            session_version: 2,
        })
    }
}

struct Claim(u64);

impl LeaseAuthority for Claim {
    async fn claim(&self, context: &WorkspaceContext, _: &Call) -> Result<Lease> {
        Ok(Lease {
            wid: context.wid(),
            cut_id: Uuid::from_u128(2),
            cut_epoch: self.0,
            owner_boot: Uuid::from_u128(3),
            epoch: 7,
        })
    }
}

fn request() -> (RouteEnvelope, Call) {
    (
        RouteEnvelope {
            version: ROUTE_VERSION,
            target: Target::Workspace,
            wid: Uuid::from_u128(1),
            route: "GET /api/state".into(),
            session_id: "s".into(),
            session_version: 2,
            cut_epoch: 3,
            request_id: "q".into(),
            deadline: i64::MAX,
            nonce: "n".into(),
        },
        Call {
            deadline: Instant::now() + Duration::from_secs(5),
            cancel: CancellationToken::new(),
        },
    )
}

#[tokio::test]
async fn grant_and_lease_must_agree_with_the_verified_route() -> Result<()> {
    let (mut envelope, call) = request();
    let ctx = DirectoryFixture.check(&envelope, &call).await?;
    assert!(ctx.capabilities().contains("read"));
    assert_eq!(ctx.claim(&Claim(3), &call).await?.epoch(), 7);
    assert!(matches!(
        ctx.claim(&Claim(2), &call).await,
        Err(CoreError::StaleFence)
    ));
    envelope.wid = Uuid::from_u128(4);
    assert!(matches!(
        DirectoryFixture.check(&envelope, &call).await,
        Err(CoreError::Forbidden)
    ));
    envelope.wid = ctx.wid();
    envelope.session_version -= 1;
    assert!(matches!(
        DirectoryFixture.check(&envelope, &call).await,
        Err(CoreError::Unauthorized)
    ));
    Ok(())
}

#[tokio::test]
async fn expiration_and_cancellation_fail_closed() {
    let (mut envelope, call) = request();
    envelope.deadline = 0;
    assert!(matches!(
        DirectoryFixture.check(&envelope, &call).await,
        Err(CoreError::Unauthorized)
    ));
    envelope.deadline = i64::MAX;
    call.cancel.cancel();
    assert!(matches!(
        DirectoryFixture.check(&envelope, &call).await,
        Err(CoreError::Busy)
    ));
}
