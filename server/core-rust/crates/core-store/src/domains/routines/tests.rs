use super::*;
use crate::domains::routines::WorkflowBatch;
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
INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'b','local-owner'),(app.current_wid(),'c','local-owner'),(app.current_wid(),'d','local-owner');";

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
    fn evidence<'a>(&'a self, _: &'a mut PgWrite, task: &'a str) -> Pending<'a, Evidence> {
        Box::pin(async move {
            Ok(Evidence {
                has_run: task != "routine:t2",
                delegated: false,
                tools: vec!["device.read".into()],
            })
        })
    }
    fn start<'a>(&'a self, tx: &'a mut PgWrite, w: Work<'a>) -> Pending<'a, Admission> {
        Box::pin(async move {
            let wid = tx.context().wid();
            if w.name == "busy" {
                sqlx::query(
                    "INSERT INTO app.routine_tool_receipts VALUES($1,'rolled-back','x','{}',1)",
                )
                .bind(wid)
                .execute(tx.connection())
                .await
                .map_err(db_error)?;
                return Err(CoreError::Busy);
            }
            if w.name == "fail" {
                return Ok(Admission::Failed);
            }
            if w.name == "broken" {
                sqlx::query("SELECT 1/0")
                    .execute(tx.connection())
                    .await
                    .map_err(db_error)?;
            }
            sqlx::query("INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES($1,$2,$3,'local-owner','open')").bind(wid).bind(w.source).bind(w.bot).execute(tx.connection()).await.map_err(db_error)?;
            sqlx::query("INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at) VALUES($1,$2,$3,'local-owner',$2,'queued',1,100)").bind(wid).bind(w.source).bind(w.bot).execute(tx.connection()).await.map_err(db_error)?;
            Ok(Admission::Started(w.source.into()))
        })
    }
    fn cancel<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'static str) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn report<'a>(&'a self, tx: &'a mut PgWrite, t: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            assert!(t.starts_with("routine:"));
            if matches!(t, "routine:t1" | "routine:t2" | "routine:t3") {
                sqlx::query("INSERT INTO app.routine_tool_receipts VALUES(app.current_wid(),$1,'fixture','{}',1)").bind(t).execute(tx.connection()).await.map_err(db_error)?;
            }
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
                next_daily(time, "America/New_York", after).expect("next"),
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
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.routine_occurrences WHERE wid=$1 AND trigger_source='manual'",
        )
        .bind(db.wid)
        .fetch_one(tx.connection())
        .await
        .expect("manual");
        assert_eq!(count, 1);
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
        assert_eq!(
            tx.routines().await.expect("plans")[0]["next_due_at"],
            600001
        );
        tx.commit().await.expect("saved");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn imported_daily_same_date_and_external_bot_do_not_dispatch() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at) VALUES(app.current_wid(),'d','muse',repeat('a',64),1,1);
        INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,local_time,time_zone,enabled,next_due_at,version,created_at,task_kind)
        VALUES(app.current_wid(),'r','b','p','x','daily','10:00','Africa/Casablanca',1,1792141200000,1,1,'report'),
        (app.current_wid(),'f','c','fixed','x','daily','17:00','+08:00',1,1792141200000,1,1,'report'),
        (app.current_wid(),'e','d','external','x','daily','17:00','+08:00',1,1792141200000,1,1,'report');
        INSERT INTO app.routine_occurrences(wid,id,routine_id,routine_version,scheduled_at,status,created_at,name,prompt,task_kind,trigger_source,attempt,max_attempts)
        VALUES(app.current_wid(),'o','r',1,1792137600000,'succeeded',1,'p','x','report','schedule',1,5),
        (app.current_wid(),'stale','r',1,1792140900000,'pending',1,'p','x','report','schedule',0,5),
        (app.current_wid(),'manual','e',1,1,'pending',1,'p','x','report','manual',0,5);").await;
        let mut tx = store.write(&ctx, &f).await.expect("start");
        tx.routines_lock().await.expect("lock");
        tx.routine_tick_at(&Adapter, 1792141200001)
            .await
            .expect("tick");
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT routine_id,status FROM app.routine_occurrences ORDER BY routine_id,scheduled_at",
        )
        .fetch_all(tx.connection())
        .await
        .expect("states");
        assert_eq!(
            rows,
            vec![
                ("e".into(), "pending".into()),
                ("f".into(), "running".into()),
                ("r".into(), "succeeded".into()),
                ("r".into(), "skipped".into())
            ]
        );
        tx.commit().await.expect("done");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn retry_failures_report_and_broken_dispatch_is_isolated() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind)
          SELECT app.current_wid(),id,id,id,'x','interval',60000,'UTC',0,NULL,1,1,'monitor' FROM app.bots;
        INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
          VALUES(app.current_wid(),'c:t1','b','local-owner','open'),
                (app.current_wid(),'c:t2','c','local-owner','open'),
                (app.current_wid(),'c:t3','c','local-owner','open');
        INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
          VALUES(app.current_wid(),'routine:t1','b','local-owner','c:t1','queued',1,100),
                (app.current_wid(),'routine:t2','c','local-owner','c:t2','running',1,100),
                (app.current_wid(),'routine:t3','c','local-owner','c:t3','queued',1,100);
        INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
          SELECT wid,'run:'||id,id,'personal',owner_user_id,conversation_id,bot_id,'session',1,'host','model',1,'m','active',1 FROM app.tasks;
        INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
          SELECT wid,id,id,'run:'||id,'personal',owner_user_id,conversation_id,bot_id,'session','entry',id,'routine.run','1','memory',bot_id,'{}','{}',repeat('a',64),'executing',1 FROM app.tasks;
        INSERT INTO app.routine_occurrences(wid,id,routine_id,routine_version,scheduled_at,status,task_id,created_at,name,prompt,task_kind,trigger_source,attempt,max_attempts,expires_at,retry_at)
          VALUES(app.current_wid(),'expired','b',1,1,'retrying','routine:t1',1,'retry','x','monitor','schedule',1,5,2,2),
          (app.current_wid(),'t2','c',1,2,'running','routine:t2',1,'retry','x','monitor','schedule',2,5,3,NULL),
          (app.current_wid(),'failed','c',1,3,'retrying','routine:t3',1,'fail','x','monitor','schedule',1,5,999,4),
          (app.current_wid(),'broken','b',1,4,'pending',NULL,1,'broken','x','monitor','schedule',0,5,999,NULL),
          (app.current_wid(),'other','d',1,5,'pending',NULL,1,'works','x','monitor','schedule',0,5,999,NULL);").await;
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        tx.routines_lock().await.expect("lock");
        assert!(
            !tx.routine_can_start(&Adapter, "routine:t2", false)
                .await
                .expect("expired")
        );
        tx.routine_tick_at(&Adapter, 6).await.expect("tick");
        let rows: Vec<String> =
            sqlx::query_scalar("SELECT call_id FROM app.routine_tool_receipts ORDER BY call_id")
                .fetch_all(tx.connection())
                .await
                .expect("notifications");
        assert_eq!(rows, ["routine:t1", "routine:t2", "routine:t3"]);
        let states: Vec<String> = sqlx::query_scalar(
            "SELECT status FROM app.routine_occurrences WHERE id IN ('broken','other') ORDER BY id",
        )
        .fetch_all(tx.connection())
        .await
        .expect("isolated");
        assert_eq!(states, ["failed", "running"]);
        tx.commit().await.expect("done");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn daily_reschedule_only_counts_executed_slots() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        for (status, attempt, expected) in [
            ("pending", 0_i64, 1),
            ("skipped", 0, 1),
            ("succeeded", 1, 0),
            ("cancelled", 1, 0),
        ] {
            let mut tx = store.write(&ctx, &f).await.expect("write");
            tx.lock_workflow().await.expect("workflow");
            let mut data = json!({"id":"plan","botId":"b","name":"check","prompt":"x","scheduleKind":"daily","localTime":"09:00","timeZone":"Asia/Shanghai"});
            tx.configure_routine(&Adapter, &data, "UTC")
                .await
                .expect("plan");
            // Seed the earlier slot relative to the new wall minute so the test
            // does not depend on the current time of day.
            let due = next_daily(
                "09:10",
                "Asia/Shanghai",
                tx.routines_lock().await.expect("clock"),
            )
            .expect("daily");
            sqlx::query("INSERT INTO app.routine_occurrences(wid,id,routine_id,routine_version,scheduled_at,status,created_at,name,prompt,task_kind,trigger_source,attempt,max_attempts)
                VALUES($1,'previous','plan',1,$2,$3,1,'check','x','report','schedule',$4,5)")
                .bind(db.wid).bind(due-600000).bind(status).bind(attempt).execute(tx.connection()).await.expect("previous");
            data["localTime"] = json!("09:10");
            data["version"] = json!(1);
            tx.configure_routine(&Adapter, &data, "UTC")
                .await
                .expect("reschedule");
            tx.routine_tick_at(&Adapter, due + 1).await.expect("tick");
            let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.routine_occurrences WHERE wid=$1 AND status='running' AND scheduled_at=$2")
                .bind(db.wid).bind(due).fetch_one(tx.connection()).await.expect("count");
            assert_eq!(count, expected, "{status}");
        }
    }
    isolated(scenario).await
}
#[tokio::test]
async fn busy_dispatch_rolls_back_only_that_item_and_backs_off_after_commit() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
            VALUES(app.current_wid(),'c:busy','b','local-owner','open');
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
            VALUES(app.current_wid(),'t:busy','b','local-owner','c:busy','queued',1,100);
            INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
            VALUES(app.current_wid(),'run:busy','t:busy','personal','local-owner','c:busy','b','session',1,'host','model',1,'m','active',1);
            INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
            VALUES(app.current_wid(),'rolled-back','t:busy','run:busy','personal','local-owner','c:busy','b','session','entry','rolled-back','routine.run','1','memory','b','{}','{}',repeat('a',64),'executing',1);
            INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind)
            SELECT app.current_wid(),id,id,CASE WHEN id='b' THEN 'busy' ELSE 'ok' END,'x','interval',60000,'UTC',1,10,1,1,'monitor' FROM app.bots WHERE id IN ('b','c');").await;
        for ms in [250, 500, 1000] {
            let mut tx = store.write(&ctx, &f).await.expect("write");
            tx.routines_lock().await.expect("lock");
            tx.routine_tick_at(&Adapter, 11).await.expect("tick");
            assert_eq!(
                tx.commit_workflow_batch(DUE).await,
                Ok(WorkflowBatch::Deferred(std::time::Duration::from_millis(
                    ms
                )))
            );
        }
        let mut tx = store.read(&ctx).await.expect("snapshot");
        let states:Vec<(String,i64)>=sqlx::query_as("SELECT o.status,r.enabled FROM app.routine_occurrences o JOIN app.agent_routines r ON (r.wid,r.id)=(o.wid,o.routine_id) ORDER BY r.id")
            .fetch_all(tx.connection()).await.expect("states");
        assert_eq!(states, vec![("pending".into(), 1), ("running".into(), 1)]);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM app.routine_tool_receipts")
            .fetch_one(tx.connection())
            .await
            .expect("rollback");
        assert_eq!(count, 0);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn twelve_locked_plans_yield_to_foreground_and_resume_past_the_locks() {
    async fn scenario(db: Database) {
        use std::time::{Duration, Instant};
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &f, SEED).await;
        db.seed(&store,&ctx,&f,"INSERT INTO app.bots(wid,id,owner_user_id,status)
              SELECT app.current_wid(),'bot'||n,'local-owner','active' FROM generate_series(1,14)n;
            INSERT INTO app.inbox(wid,bot_id,owner_id) SELECT app.current_wid(),'bot'||n,'local-owner' FROM generate_series(1,14)n;
            INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind)
              SELECT app.current_wid(),'plan'||n,'bot'||n,'ok','x','interval',60000,'UTC',1,n,1,1,'monitor' FROM generate_series(1,14)n ORDER BY n;").await;
        let mut holder = db.admin.begin().await.expect("holder");
        let locks=sqlx::query("SELECT id FROM app.agent_routines WHERE wid=$1 AND next_due_at BETWEEN 2 AND 13 FOR UPDATE")
            .bind(db.wid).fetch_all(&mut *holder).await.expect("lock plans");
        assert_eq!(locks.len(), 12);
        let mut batch = store.write(&ctx, &f).await.expect("background");
        batch.routines_lock().await.expect("workflow");
        let worker = async {
            batch.routine_tick_at(&Adapter, 15).await.expect("tick");
            assert!(batch.batch_full());
            assert!(matches!(
                batch.commit_workflow_batch(DUE).await,
                Ok(WorkflowBatch::Deferred(_))
            ));
        };
        let foreground = async {
            let mut writer = store.write(&ctx, &f).await.expect("foreground");
            let start = Instant::now();
            writer
                .lock_workflow()
                .await
                .expect("foreground must not starve");
            let elapsed = start.elapsed();
            eprintln!(
                "G5_FOREGROUND twelve locked plans: {} ms",
                elapsed.as_millis()
            );
            assert!(elapsed < Duration::from_millis(1200));
            let due:i64=sqlx::query_scalar("UPDATE app.agent_routines SET name='updated' WHERE wid=$1 AND id='plan1' RETURNING next_due_at")
                .bind(db.wid).fetch_one(writer.connection()).await.expect("first sibling committed");
            assert_eq!(due, 60001);
            writer.commit().await.expect("foreground commit");
        };
        tokio::join!(worker, foreground);
        for _ in 0..8 {
            let mut tx = store.write(&ctx, &f).await.expect("resume");
            tx.routines_lock().await.expect("workflow");
            tx.routine_tick_at(&Adapter, 15).await.expect("tick");
            let reached: bool = sqlx::query_scalar(
                "SELECT next_due_at>15 FROM app.agent_routines WHERE wid=$1 AND id='plan14'",
            )
            .bind(db.wid)
            .fetch_one(tx.connection())
            .await
            .expect("tail");
            assert!(matches!(
                tx.commit_workflow_batch(DUE).await,
                Ok(WorkflowBatch::Deferred(_))
            ));
            if reached {
                break;
            }
        }
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.routine_occurrences WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .expect("progress");
        assert_eq!(
            count, 2,
            "the tail must run before the twelve locks are released"
        );
        holder.rollback().await.expect("unlock");
        let mut tx = store.write(&ctx, &f).await.expect("wrap");
        tx.routines_lock().await.expect("lock");
        tx.routine_tick_at(&Adapter, 15).await.expect("retry");
        tx.commit_workflow_batch(DUE).await.expect("commit retry");
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.routine_occurrences WHERE wid=$1 AND attempt=1 AND status='running'")
            .bind(db.wid).fetch_one(&db.admin).await.expect("settled");
        assert_eq!(count, 14);
    }
    isolated(scenario).await;
}
