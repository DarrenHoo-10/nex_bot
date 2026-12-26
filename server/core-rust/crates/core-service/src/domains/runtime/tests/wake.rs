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
        let changed=Bridge{chat:peer.chat.clone(),ports:peer.ports.clone(),adjacent:Changed};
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
