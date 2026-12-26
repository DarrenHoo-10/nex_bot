use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{Database, call, isolated},
};
use core_domain::domains::todos::Pending;
use core_domain::{
    access::{
        Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification, WorkspaceContext,
    },
    ports::{Authorize, Call},
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
struct Owner(Uuid);
impl GrantVerifier for Owner {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::User("local-owner".into()),
            Default::default(),
            1,
            Some(Session {
                id: "owner".into(),
                version: 1,
            }),
        ))
    }
}
async fn context(wid: Uuid) -> WorkspaceContext {
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: Some("owner".into()),
        session_version: Some(1),
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "test".into(),
    })
    .expect("request");
    Owner(wid)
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
        .expect("authorized")
}
const SEED:&str="INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','local-owner','active'),(app.current_wid(),'c','personal','local-owner','active'),(app.current_wid(),'d','personal','local-owner','active');
INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'b','local-owner');";

struct Adapter;
impl Runtime<PgWrite> for Adapter {
    fn ensure<'a>(&'a self, _: &'a mut PgWrite, b: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            if b == "b" {
                Ok(())
            } else {
                Err(CoreError::Forbidden)
            }
        })
    }
    fn evidence<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, Evidence> {
        Box::pin(async {
            Ok(Evidence {
                has_run: true,
                delegated: false,
                tools: vec!["device.read".into()],
            })
        })
    }
    fn start<'a>(&'a self, tx: &'a mut PgWrite, w: Work<'a>) -> Pending<'a, Admission> {
        Box::pin(async move {
            let wid = tx.context().wid();
            sqlx::query("INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES($1,$2,$3,'local-owner','open')").bind(wid).bind(w.source).bind(w.bot).execute(tx.connection()).await.map_err(db_error)?;
            sqlx::query("INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at) VALUES($1,$2,$3,'local-owner',$2,'queued',1,100)").bind(wid).bind(w.source).bind(w.bot).execute(tx.connection()).await.map_err(db_error)?;
            Ok(Admission::Started(w.source.into()))
        })
    }
    fn cancel<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'static str) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Conflict) })
    }
    fn report<'a>(&'a self, _: &'a mut PgWrite, t: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            assert!(t.starts_with("routine:"));
            Ok(())
        })
    }
    fn audit<'a>(
        &'a self,
        _: &'a mut PgWrite,
        a: &'static str,
        _: &'a str,
        _: Value,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            assert!(a.starts_with("routine."));
            Ok(())
        })
    }
}

#[tokio::test]
async fn dst_collapse_restart_and_one_dispatch() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &fence, SEED).await;
        assert!(db.other.write(&ctx, &fence).await.is_err());
        let denied = crate::test_support::workspace(db.wid, 1).0;
        assert!(
            store
                .read(&denied)
                .await
                .expect("read")
                .routines()
                .await
                .is_err()
        );
        let mut tx = store.write(&ctx, &fence).await.expect("write");
        // Node fixtures from app.test.ts 919-920: first 01:30 at fall-back, nonexistent 02:30 at spring-forward.
        for (time, after, next) in [
            ("01:30", 1793511000000i64, 1793601000000i64),
            ("02:30", 1772949600000, 1773037800000),
        ] {
            assert_eq!(
                tx.next_daily(time, "America/New_York", after)
                    .await
                    .expect("next"),
                next
            );
        }
        let body = json!({"botId":"b","id":"r","name":"sample","prompt":"test","scheduleKind":"interval","intervalMinutes":5});
        tx.configure_routine(&Adapter, &body, "UTC")
            .await
            .expect("interval");
        assert!(tx.configure_routine(&Adapter, &body, "UTC").await.is_err());
        let due = tx.routines().await.expect("list")[0]["next_due_at"]
            .as_i64()
            .expect("due");
        tx.commit().await.expect("commit");
        let now = due + 7 * DAY + 1000;
        let tick = async |at: i64| {
            let mut tx = store.write(&ctx, &fence).await?;
            tx.routines_lock().await?;
            tx.routine_tick_at(&Adapter, at).await?;
            tx.commit().await?;
            Ok::<(), CoreError>(())
        };
        let (a, b) = tokio::join!(tick(now), tick(now));
        a.expect("first");
        b.expect("replay");
        tick(due).await.expect("clock rollback");
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1").bind(db.wid).execute(&db.admin).await.expect("expire");
        let store = db.fresh_store().await;
        let fence = ctx.claim(&store, &call()).await.expect("takeover");
        let mut tx = store.write(&ctx, &fence).await.expect("resume");
        tx.tick_routines(&Adapter).await.expect("recovery");
        let list = tx.recent_occurrences().await.expect("occurrences");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["scheduled_at"], now - 1000);
        assert_eq!(list[0]["attempt"], 1);
        let task = s(&list[0], "task_id").expect("task");
        sqlx::query("UPDATE app.tasks SET ended_at=$3,status='failed',result_summary='fetch failed' WHERE wid=$1 AND id=$2")
     .bind(db.wid).bind(task).bind(now).execute(tx.connection()).await.expect("fail");
        tx.settle_routine(&Adapter, task).await.expect("settle");
        assert_eq!(
            tx.recent_occurrences().await.expect("list")[0]["retry_at"],
            now + 15000
        );
        tx.routine_tick_at(&Adapter, now + 15000)
            .await
            .expect("retry");
        assert_eq!(
            tx.recent_occurrences().await.expect("list")[0]["attempt"],
            2
        );
        assert!(
            !Evidence {
                has_run: true,
                delegated: false,
                tools: vec!["device.exec".into()]
            }
            .retryable("fetch failed")
        );
        tx.change_routine(
            &Adapter,
            "toggle",
            &json!({"id":"r","version":1,"enabled":false}),
            "UTC",
        )
        .await
        .expect("paused");
        for _ in 0..2 {
            tx.change_routine(&Adapter, "run", &json!({"id":"r","clientId":"one"}), "UTC")
                .await
                .expect("manual");
        }
        assert_eq!(
            tx.routine_cutover()
                .await
                .expect("handover")
                .manual_ids
                .len(),
            1
        );
        tx.commit().await.expect("done");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn imported_slot_cannot_dispatch_again_even_with_a_stale_cursor() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &fence, SEED).await;
        assert!(db.other.write(&ctx, &fence).await.is_err());
        db.seed(&store,&ctx,&fence,"INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
            VALUES(app.current_wid(),'old-conv','b','local-owner','open');
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
            VALUES(app.current_wid(),'old-task','b','local-owner','old-conv','succeeded',1,300002,300001);
            INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind)
            VALUES(app.current_wid(),'legacy','b','plan','test','interval',300000,'UTC',1,300001,1,1,'monitor');
            INSERT INTO app.routine_occurrences(wid,id,routine_id,routine_version,scheduled_at,status,task_id,created_at,name,prompt,task_kind,trigger_source,attempt,max_attempts)
            VALUES(app.current_wid(),'slot','legacy',1,300001,'succeeded','old-task',300001,'plan','test','monitor','schedule',1,5);").await;
        let mut tx = store.write(&ctx, &fence).await.expect("tx");
        tx.routines_lock().await.expect("lock");
        tx.routine_tick_at(&Adapter, 300002)
            .await
            .expect("cross cut");
        let rows = tx.recent_occurrences().await.expect("history");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["task_id"], "old-task");
        let ledger = tx.routine_cutover().await.expect("snapshot");
        assert_eq!(ledger.cursors[0].due, Some(600001));
        assert!(!ledger.unsettled);
        tx.commit().await.expect("saved");
    }
    isolated(scenario).await;
}
