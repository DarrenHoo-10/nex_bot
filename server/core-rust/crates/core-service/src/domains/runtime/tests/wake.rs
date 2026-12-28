use super::*;
use core_domain::domains::runtime::contracts::DeviceWake;
use core_store::postgres::PgRead;
use devices::Runtime as _;

#[tokio::test]
async fn wake_uses_only_a_read_snapshot_then_send_rechecks_under_lock() {
    isolated(|db| async move {
        let d = driver(&db).await;
        let (_run, _, op) = registration::sending(&d).await;
        let peer = bridge();
        let mut tx = d.tx().await;
        let locked = peer.prepare(&mut tx, &op.call_id).await.unwrap();
        // The same rows and workflow advisory lock are held by a distinct
        // writer throughout the read. PgRead is REPEATABLE READ, READ ONLY.
        let mut read = d.store.read(&d.ctx).await.unwrap();
        let snapshot = peer.wake_operation(&mut read, &op.call_id).await.unwrap();
        assert_eq!(snapshot.id, locked.id);
        assert_eq!(snapshot.device, locked.device);
        assert_eq!(snapshot.task, locked.task);
        assert_eq!(snapshot.bot, locked.bot);
        assert_eq!(snapshot.conversation, locked.conversation);
        assert_eq!(snapshot.tool, locked.tool);
        assert_eq!(snapshot.envelope, locked.envelope);
        assert_eq!(snapshot.digest, locked.digest);
        assert_eq!(snapshot.args, locked.args);
        assert_eq!(snapshot.policy, locked.policy);
        assert_eq!(snapshot.phone_allowed, locked.phone_allowed);
        assert!(snapshot.running && snapshot.secret.is_none());
        tx.control_task(&op.task, false, &Local).await.unwrap();
        tx.commit().await.unwrap();
        // A repeatable snapshot remains readable but grants no send right.
        assert!(peer.wake_operation(&mut read, &op.call_id).await.is_ok());
        drop(read);
        let mut fresh = d.store.read(&d.ctx).await.unwrap();
        assert!(matches!(
            peer.wake_operation(&mut fresh, &op.call_id).await,
            Err(CoreError::NotFound)
        ));
        assert!(peer.prepare(&mut d.tx().await, &op.call_id).await.is_err());
    })
    .await;
}

struct Changed;
impl bridge::ToolPolicy<PgRead> for Changed {
    fn policy<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: &'a Operation,
        _: bool,
    ) -> Pending<'a, bridge::Policy> {
        Box::pin(async {
            Ok(bridge::Policy {
                bot_version: 1,
                resource_version: 2,
                local_active: Some(4),
                local_snapshot: Some(3),
                remember_disabled: false,
                mismatch: true,
                phone_allowed: false,
            })
        })
    }
    fn secret<'a>(&'a self, _: &'a mut PgRead, _: &'a Operation) -> Pending<'a, Option<Value>> {
        panic!("denied policy must not resolve credentials");
    }
}

#[tokio::test]
async fn wake_denied_missing_forgotten_and_expired_calls_are_indistinguishable() {
    isolated(|db|async move {
        let d=driver(&db).await;
        let (_,_,op)=registration::sending(&d).await;
        let peer=bridge();
        let changed=Bridge{organizers:peer.organizers.clone(),chat:peer.chat.clone(),ports:peer.ports.clone(),adjacent:Changed};
        let mut r=d.store.read(&d.ctx).await.unwrap();
        let missing=peer.wake_operation(&mut r,"absent").await.err();
        assert_eq!(missing,Some(CoreError::NotFound));
        assert_eq!(changed.wake_operation(&mut r,&op.call_id).await.err(),missing);
        drop(r);
        let shadow=db.shadow_store().await;
        let mut r=shadow.read(&d.ctx).await.unwrap();
        assert_eq!(peer.wake_operation(&mut r,&op.call_id).await.err(),missing);
        drop(r);
        db.seed(&d.store,&d.ctx,&d.fence,"INSERT INTO app.memory_forgotten_tasks VALUES(app.current_wid(),'t')").await;
        let mut r=d.store.read(&d.ctx).await.unwrap();
        assert_eq!(peer.wake_operation(&mut r,&op.call_id).await.err(),missing);
        drop(r);
        db.seed(&d.store,&d.ctx,&d.fence,"DELETE FROM app.memory_forgotten_tasks WHERE task_id='t'; UPDATE app.run_lease SET deadline_ms=1").await;
        let mut r=d.store.read(&d.ctx).await.unwrap();
        assert_eq!(peer.wake_operation(&mut r,&op.call_id).await.err(),missing);
        assert!(peer.prepare(&mut d.tx().await,&op.call_id).await.is_err());
    }).await;
}

pub(super) async fn caller(
    wid: uuid::Uuid,
    principal: core_domain::access::Principal,
    session: Option<&str>,
) -> Result<core_domain::access::WorkspaceContext> {
    use core_domain::{
        access::{Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification},
        ports::Authorize,
    };
    use core_wire::{
        internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
        public::RouteId,
    };
    struct Identity(Principal, Option<Session>);
    impl GrantVerifier for Identity {
        async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
            let wid = req.envelope.wid;
            Ok(req.grant(
                RouteTarget {
                    wid,
                    target: Target::Workspace,
                },
                self.0.clone(),
                Default::default(),
                1,
                self.1.clone(),
            ))
        }
    }
    let session = session.map(|id| Session {
        id: id.into(),
        version: 1,
    });
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: session.as_ref().map(|s| s.id.clone()),
        session_version: session.as_ref().map(|s| s.version),
        cut_epoch: 1,
        request_id: uuid::Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "fixture".into(),
    })
    .unwrap();
    Identity(principal, session)
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: b"fixture",
            },
            "POST",
            RouteId("/fixture"),
            &call(),
        )
        .await
}

#[tokio::test]
async fn wake_is_scoped_to_the_original_bot_device_owner_and_workspace() {
    use core_domain::access::Principal;
    isolated(|db| async move {
        let d = driver(&db).await;
        let (_, _, op) = registration::sending(&d).await;
        let peer = bridge();
        for (identity, session, allowed) in [
            (Principal::ExternalBot("b".into()), None, true),
            (Principal::ExternalBot("other-bot".into()), None, false),
            (Principal::Device("d".into()), None, true),
            (Principal::Device("other-device".into()), None, false),
            (Principal::User("fixture".into()), Some("owner"), true),
            (Principal::User("other-user".into()), Some("other"), false),
        ] {
            let ctx = caller(db.wid, identity, session).await.unwrap();
            let mut read = d.store.read(&ctx).await.unwrap();
            let missing = peer.wake_operation(&mut read, "missing").await.err();
            assert_eq!(missing, Some(CoreError::NotFound));
            let result = peer.wake_operation(&mut read, &op.call_id).await;
            if allowed {
                assert_eq!(result.unwrap().id, op.call_id);
            } else {
                assert_eq!(result.err(), missing);
                drop(read);
                let mut tx = d.store.write(&ctx, &d.fence).await.unwrap();
                assert!(peer.prepare(&mut tx, &op.call_id).await.is_err());
            }
        }
        // The authorization layer refuses a user session with no session ID.
        assert!(matches!(
            caller(db.wid, Principal::User("fixture".into()), None).await,
            Err(CoreError::Unauthorized)
        ));
        // Activate the second workspace through its own grant, so a missing
        // writer lease cannot masquerade as successful isolation.
        let other: uuid::Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let ctx = caller(other, Principal::User("fixture".into()), Some("owner"))
            .await
            .unwrap();
        ctx.claim(&db.other, &call()).await.unwrap();
        assert!(matches!(
            db.other.read(&d.ctx).await,
            Err(CoreError::Forbidden)
        ));
        let mut read = db.other.read(&ctx).await.unwrap();
        assert_eq!(
            peer.wake_operation(&mut read, &op.call_id).await.err(),
            Some(CoreError::NotFound)
        );
        assert_eq!(
            peer.wake_operation(&mut read, "missing").await.err(),
            Some(CoreError::NotFound)
        );
    })
    .await;
}

#[tokio::test]
async fn finance_session_cannot_wake_or_prepare_an_owner_device_call() {
    use core_domain::access::Principal;
    isolated(|db| async move {
        let d=driver(&db).await;
        let (_,_,op)=registration::sending(&d).await;
        let peer=bridge();
        let ctx=caller(db.wid,Principal::User("fixture".into()),Some("delegated")).await.unwrap();
        let mut read=d.store.read(&ctx).await.unwrap();
        assert!(peer.wake_operation(&mut read,&op.call_id).await.is_ok());
        drop(read);
        db.seed(&d.store,&d.ctx,&d.fence,"
            INSERT INTO app.stock_finance_bindings(wid,instance_id,issuer,subject,grant_id,lease,expires_at,connector_id)
            VALUES(app.current_wid(),'instance','issuer','subject','grant','lease',1,'connector');
            INSERT INTO app.stock_finance_sessions(wid,session_id,instance_id,grant_id,lease)
            VALUES(app.current_wid(),'delegated','instance','grant','lease')").await;
        let mut read=d.store.read(&ctx).await.unwrap();
        assert_eq!(peer.wake_operation(&mut read,&op.call_id).await.err(),Some(CoreError::NotFound));
        drop(read);
        let mut tx=d.store.write(&ctx,&d.fence).await.unwrap();
        assert_eq!(peer.prepare(&mut tx,&op.call_id).await.err(),Some(CoreError::Forbidden));
    }).await;
}
