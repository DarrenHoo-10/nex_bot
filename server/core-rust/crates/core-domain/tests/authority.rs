use core_domain::{
    CoreError, Result,
    access::{
        Grant, GrantVerifier, Lease, LeaseAuthority, LeaseClaim, Principal, Session,
        SignedEnvelope, Verification,
    },
    ports::{Authorize, Call},
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target, Uuid},
    public::RouteId,
};
use ring::hmac;
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

struct DirectoryFixture(Principal);

fn key() -> hmac::Key {
    hmac::Key::new(hmac::HMAC_SHA256, b"synthetic test key")
}

impl GrantVerifier for DirectoryFixture {
    async fn verify(&self, request: Verification<'_>, _: &Call) -> Result<Grant> {
        hmac::verify(&key(), request.signed.raw, request.signed.signature)
            .map_err(|_| CoreError::Unauthorized)?;
        let session = matches!(self.0, Principal::User(_)).then(|| Session {
            id: "s".into(),
            version: 2,
        });
        Ok(request.grant(
            RouteTarget {
                target: Target::Workspace,
                wid: Uuid::from_u128(1),
            },
            self.0.clone(),
            ["read".into()].into(),
            3,
            session,
        ))
    }
}

struct Claim(Uuid);

impl LeaseAuthority for Claim {
    async fn claim(&self, claim: LeaseClaim<'_>, _: &Call) -> Result<Lease> {
        assert_eq!(claim.context().cut_epoch(), 3);
        Ok(claim.issue(Uuid::from_u128(2), self.0, 7))
    }
}

fn request() -> (RouteEnvelope, Call) {
    (
        RouteEnvelope {
            version: ROUTE_VERSION,
            target: Target::Workspace,
            wid: Uuid::from_u128(1),
            route: "GET /api/{id}".into(),
            session_id: Some("s".into()),
            session_version: Some(2),
            cut_epoch: 3,
            request_id: Uuid::from_u128(8),
            deadline: i64::MAX,
            nonce: "n".into(),
        },
        Call {
            deadline: Instant::now() + Duration::from_secs(5),
            cancel: CancellationToken::new(),
        },
    )
}

const ROUTE: RouteId = RouteId("/api/{id}");

fn user() -> DirectoryFixture {
    DirectoryFixture(Principal::User("fixture".into()))
}

fn sign(env: &RouteEnvelope) -> (Vec<u8>, hmac::Tag) {
    let bytes = serde_json::to_vec_pretty(env).expect("fixture");
    let tag = hmac::sign(&key(), &bytes);
    (bytes, tag)
}

async fn check(
    env: &RouteEnvelope,
    call: &Call,
    verifier: &DirectoryFixture,
) -> Result<core_domain::access::WorkspaceContext> {
    let (raw, tag) = sign(env);
    verifier
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: tag.as_ref(),
            },
            "GET",
            ROUTE,
            call,
        )
        .await
}

#[tokio::test]
async fn verify_original_bytes_and_bind_method_and_template() {
    let (env, call) = request();
    let (mut raw, tag) = sign(&env);
    let signed = SignedEnvelope {
        raw: &raw,
        signature: tag.as_ref(),
    };
    for (method, route) in [("POST", ROUTE), ("GET", RouteId("/api/other"))] {
        assert!(matches!(
            user().check(signed, method, route, &call).await,
            Err(CoreError::Unauthorized)
        ));
    }
    raw.push(b' ');
    assert!(matches!(
        user()
            .check(
                SignedEnvelope {
                    raw: &raw,
                    signature: tag.as_ref()
                },
                "GET",
                ROUTE,
                &call
            )
            .await,
        Err(CoreError::Unauthorized)
    ));
}

#[tokio::test]
async fn grant_and_lease_must_agree_with_the_verified_route() -> Result<()> {
    let (mut envelope, call) = request();
    let ctx = check(&envelope, &call, &user()).await?;
    assert!(ctx.capabilities().contains("read"));
    assert_eq!(
        ctx.session().map(|s| (s.id.as_str(), s.version)),
        Some(("s", 2))
    );
    assert_eq!(ctx.request_id(), envelope.request_id);
    assert_eq!(
        ctx.claim(&Claim(Uuid::from_u128(3)), &call).await?.epoch(),
        7
    );
    assert!(matches!(
        ctx.claim(&Claim(Uuid::nil()), &call).await,
        Err(CoreError::StaleFence)
    ));
    envelope.wid = Uuid::from_u128(4);
    assert!(matches!(
        check(&envelope, &call, &user()).await,
        Err(CoreError::Forbidden)
    ));
    envelope.wid = ctx.wid();
    envelope.session_version = Some(1);
    assert!(matches!(
        check(&envelope, &call, &user()).await,
        Err(CoreError::Unauthorized)
    ));
    Ok(())
}

#[tokio::test]
async fn only_user_grants_have_a_complete_session() -> Result<()> {
    let (mut env, call) = request();
    for (id, version) in [
        (Some(""), Some(2)),
        (None, Some(2)),
        (Some("s"), None),
        (None, None),
    ] {
        env.session_id = id.map(String::from);
        env.session_version = version;
        assert!(matches!(
            check(&env, &call, &user()).await,
            Err(CoreError::Unauthorized)
        ));
    }
    for principal in [
        Principal::Device("d".into()),
        Principal::ExternalBot("b".into()),
        Principal::Callback("monitor".into()),
    ] {
        let verifier = DirectoryFixture(principal);
        let ctx = check(&env, &call, &verifier).await?;
        assert!(ctx.principal() == &verifier.0 && ctx.session().is_none());
        assert!(matches!(
            check(&request().0, &call, &verifier).await,
            Err(CoreError::Unauthorized)
        ));
    }
    Ok(())
}

#[tokio::test]
async fn expiration_and_cancellation_fail_closed() {
    let (mut envelope, call) = request();
    envelope.deadline = 0;
    assert!(matches!(
        check(&envelope, &call, &user()).await,
        Err(CoreError::Unauthorized)
    ));
    envelope.deadline = i64::MAX;
    call.cancel.cancel();
    assert!(matches!(
        check(&envelope, &call, &user()).await,
        Err(CoreError::Busy)
    ));
}
