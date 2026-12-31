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
            tx.routines_now().await?;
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
        tx.routines_now().await.expect("lock");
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
        tx.routines_now().await.expect("lock");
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
        tx.routines_now().await.expect("lock");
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
            let mut data = json!({"id":"plan","botId":"b","name":"check","prompt":"x","scheduleKind":"daily","localTime":"09:00","timeZone":"Asia/Shanghai"});
            tx.configure_routine(&Adapter, &data, "UTC")
                .await
                .expect("plan");
            // Seed the earlier slot relative to the new wall minute so the test
            // does not depend on the current time of day.
            let due = next_daily(
                "09:10",
                "Asia/Shanghai",
                tx.routines_now().await.expect("clock"),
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
            tx.routines_now().await.expect("lock");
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
        batch.routines_now().await.expect("clock");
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
            // Retry the one resource after a bounded row-lock timeout.
            let due = loop {
                writer.begin_item().await.unwrap();
                let result = sqlx::query_scalar::<_,i64>("UPDATE app.agent_routines SET name='updated' WHERE wid=$1 AND id='plan1' RETURNING next_due_at")
                    .bind(db.wid).fetch_one(writer.connection()).await.map_err(crate::postgres::db_error);
                match writer.end_item(result).await.unwrap() {
                    Ok(due) => break due,
                    Err(CoreError::Busy) if start.elapsed() < Duration::from_secs(1) => continue,
                    Err(err) => panic!("unexpected {err:?}"),
                }
            };
            let elapsed = start.elapsed();
            eprintln!(
                "G5_FOREGROUND twelve locked plans: {} ms",
                elapsed.as_millis()
            );
            assert!(elapsed < Duration::from_millis(1200));
            assert_eq!(due, 60001);
            writer.commit().await.expect("foreground commit");
        };
        tokio::join!(worker, foreground);
        for _ in 0..8 {
            let mut tx = store.write(&ctx, &f).await.expect("resume");
            tx.routines_now().await.expect("clock");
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
        tx.routines_now().await.expect("lock");
        tx.routine_tick_at(&Adapter, 15).await.expect("retry");
        tx.commit_workflow_batch(DUE).await.expect("commit retry");
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.routine_occurrences WHERE wid=$1 AND attempt=1 AND status='running'")
            .bind(db.wid).fetch_one(&db.admin).await.expect("settled");
        assert_eq!(count, 14);
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn advance_and_expire_skip_concurrent_pause_delete_and_reschedule() {
    use crate::postgres::PgStore;
    use core_domain::access::WriteFence;
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    };

    struct AllowAll;
    impl Runtime<PgWrite> for AllowAll {
        fn ensure<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn start<'a>(&'a self, tx: &'a mut PgWrite, w: Work<'a>) -> Pending<'a, Admission> {
            Adapter.start(tx, w)
        }
        fn evidence<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str) -> Pending<'a, Evidence> {
            Adapter.evidence(tx, task)
        }
        fn cancel<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            task: &'a str,
            reason: &'static str,
        ) -> Pending<'a, ()> {
            Adapter.cancel(tx, task, reason)
        }
        fn report<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str) -> Pending<'a, ()> {
            Adapter.report(tx, task)
        }
        fn audit<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            a: &'static str,
            id: &'a str,
            d: Value,
        ) -> Pending<'a, ()> {
            Adapter.audit(tx, a, id, d)
        }
    }

    struct RacingRuntime {
        store: PgStore,
        ctx: WorkspaceContext,
        fence: WriteFence,
        advance_fired: AtomicBool,
        expire_fired: AtomicBool,
        rescheduled_due: Mutex<Option<i64>>,
        reported: Mutex<Vec<String>>,
    }

    impl Runtime<PgWrite> for RacingRuntime {
        fn ensure<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn start<'a>(&'a self, tx: &'a mut PgWrite, w: Work<'a>) -> Pending<'a, Admission> {
            Adapter.start(tx, w)
        }
        fn evidence<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str) -> Pending<'a, Evidence> {
            Adapter.evidence(tx, task)
        }
        fn cancel<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            task: &'a str,
            reason: &'static str,
        ) -> Pending<'a, ()> {
            Adapter.cancel(tx, task, reason)
        }
        fn report<'a>(&'a self, _: &'a mut PgWrite, task: &'a str) -> Pending<'a, ()> {
            Box::pin(async move {
                self.reported.lock().unwrap().push(task.to_owned());
                if task == "routine:exp_sync" && !self.expire_fired.swap(true, Ordering::SeqCst) {
                    let mut tx2 = self.store.write(&self.ctx, &self.fence).await?;
                    tx2.change_routine(
                        &AllowAll,
                        "delete",
                        &json!({"id":"r_exp_cancel","version":1}),
                        "UTC",
                    )
                    .await?;
                    tx2.commit().await?;
                }
                Ok(())
            })
        }
        fn audit<'a>(
            &'a self,
            _: &'a mut PgWrite,
            action: &'static str,
            id: &'a str,
            _: Value,
        ) -> Pending<'a, ()> {
            Box::pin(async move {
                if action == "routine.advance_failed"
                    && id == "r_trigger"
                    && !self.advance_fired.swap(true, Ordering::SeqCst)
                {
                    let mut tx2 = self.store.write(&self.ctx, &self.fence).await?;
                    tx2.change_routine(
                        &AllowAll,
                        "toggle",
                        &json!({"id":"r_pause","version":1,"enabled":false}),
                        "UTC",
                    )
                    .await?;
                    tx2.change_routine(
                        &AllowAll,
                        "delete",
                        &json!({"id":"r_delete","version":1}),
                        "UTC",
                    )
                    .await?;
                    tx2.configure_routine(
                        &AllowAll,
                        &json!({
                            "id":"r_resched",
                            "botId":"d",
                            "name":"rescheduled",
                            "prompt":"x",
                            "scheduleKind":"interval",
                            "intervalMinutes":10,
                            "version":1
                        }),
                        "UTC",
                    )
                    .await?;
                    tx2.configure_routine(
                        &AllowAll,
                        &json!({
                            "id":"r_edited_fail",
                            "botId":"c",
                            "name":"fixed",
                            "prompt":"x",
                            "scheduleKind":"daily",
                            "localTime":"09:00",
                            "timeZone":"UTC",
                            "version":1
                        }),
                        "UTC",
                    )
                    .await?;
                    let due: i64 = sqlx::query_scalar(
                        "SELECT next_due_at FROM app.agent_routines WHERE wid=$1 AND id='r_resched'",
                    )
                    .bind(self.ctx.wid())
                    .fetch_one(tx2.connection())
                    .await
                    .map_err(db_error)?;
                    *self.rescheduled_due.lock().unwrap() = Some(due);
                    tx2.commit().await?;
                }
                Ok(())
            })
        }
    }

    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut clock = store.write(&ctx, &fence).await.expect("clock tx");
        let now = clock.routines_now().await.expect("clock");
        drop(clock);
        let due_base = now - 60_000;
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,local_time,time_zone,enabled,next_due_at,version,created_at,task_kind) VALUES
                (app.current_wid(),'r_trigger','b','bad','x','daily',NULL,'09:00','Bad/Zone',1,{d0},1,1,'report'),
                (app.current_wid(),'r_pause','b','pause','x','interval',300000,NULL,'UTC',1,{d1},1,1,'monitor'),
                (app.current_wid(),'r_delete','c','del','x','interval',300000,NULL,'UTC',1,{d2},1,1,'monitor'),
                (app.current_wid(),'r_resched','d','old','x','interval',300000,NULL,'UTC',1,{d3},1,1,'monitor'),
                (app.current_wid(),'r_edited_fail','c','bad2','x','daily',NULL,'09:00','Bad/Zone',1,{d4},1,1,'report');",
                d0 = due_base,
                d1 = due_base + 1,
                d2 = due_base + 2,
                d3 = due_base + 3,
                d4 = due_base + 4,
            ),
        )
        .await;

        let racing = RacingRuntime {
            store: store.clone(),
            ctx: ctx.clone(),
            fence: fence.clone(),
            advance_fired: AtomicBool::new(false),
            expire_fired: AtomicBool::new(false),
            rescheduled_due: Mutex::new(None),
            reported: Mutex::new(Vec::new()),
        };

        let mut tx = store.write(&ctx, &fence).await.expect("tick tx");
        tx.routines_now().await.expect("now");
        tx.routine_tick_at(&racing, now).await.expect("tick");
        tx.commit().await.expect("commit");
        assert!(racing.advance_fired.load(Ordering::SeqCst));

        let rescheduled_due = racing
            .rescheduled_due
            .lock()
            .unwrap()
            .expect("rescheduled due");
        let rows: Vec<(String, i64, i64, Option<i64>, Option<i64>, String)> = sqlx::query_as(
            "SELECT id, enabled, version, deleted_at, next_due_at, time_zone
             FROM app.agent_routines WHERE wid=$1 ORDER BY id",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .expect("plans");
        for (id, enabled, version, deleted_at, next_due_at, tz) in rows {
            match id.as_str() {
                "r_trigger" => assert_eq!((enabled, version), (0, 1)),
                "r_pause" => {
                    assert_eq!((enabled, version), (0, 2));
                    assert!(deleted_at.is_none());
                }
                "r_delete" => {
                    assert_eq!((enabled, version), (0, 2));
                    assert!(deleted_at.is_some());
                }
                "r_resched" => {
                    assert_eq!((enabled, version), (1, 2));
                    assert_eq!(next_due_at, Some(rescheduled_due));
                }
                "r_edited_fail" => {
                    assert_eq!((enabled, version), (1, 2));
                    assert_eq!(tz, "UTC");
                }
                other => panic!("unexpected plan {other}"),
            }
        }
        let occ_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.routine_occurrences WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .expect("no stale occurrences");
        assert_eq!(occ_count, 0);

        // Concurrent cancel during routines.expire must not overwrite 'cancelled' or report.
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind) VALUES
              (app.current_wid(),'r_exp_sync','b','sync','x','interval',300000,'UTC',0,NULL,1,1,'monitor'),
              (app.current_wid(),'r_exp_cancel','c','cancel','x','interval',300000,'UTC',1,9999999999999,1,1,'monitor');
             INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES
              (app.current_wid(),'c:exp_sync','b','local-owner','open'),
              (app.current_wid(),'c:exp_cancel','c','local-owner','open');
             INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at) VALUES
              (app.current_wid(),'routine:exp_sync','b','local-owner','c:exp_sync','failed',1,100),
              (app.current_wid(),'routine:exp_cancel','c','local-owner','c:exp_cancel','failed',1,100);
             INSERT INTO app.routine_occurrences(wid,id,routine_id,routine_version,scheduled_at,status,task_id,created_at,name,prompt,task_kind,trigger_source,attempt,max_attempts,expires_at,retry_at) VALUES
              (app.current_wid(),'occ_exp_sync','r_exp_sync',1,1,'retrying','routine:exp_sync',1,'sync','x','monitor','schedule',1,5,2,2),
              (app.current_wid(),'occ_exp_cancel','r_exp_cancel',1,2,'retrying','routine:exp_cancel',1,'cancel','x','monitor','schedule',1,5,3,3);",
        )
        .await;

        let mut tx = store.write(&ctx, &fence).await.expect("expire tx");
        tx.routines_now().await.expect("now");
        tx.routine_tick_at(&racing, 10).await.expect("expire tick");
        tx.commit().await.expect("expire commit");
        assert!(racing.expire_fired.load(Ordering::SeqCst));

        let states: Vec<(String, String)> = sqlx::query_as(
            "SELECT id, status FROM app.routine_occurrences
             WHERE wid=$1 AND id IN ('occ_exp_sync','occ_exp_cancel') ORDER BY id",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .expect("expire states");
        assert_eq!(
            states,
            vec![
                ("occ_exp_cancel".into(), "cancelled".into()),
                ("occ_exp_sync".into(), "failed".into()),
            ]
        );
        assert_eq!(
            *racing.reported.lock().unwrap(),
            vec!["routine:exp_sync".to_owned()]
        );
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn ready_rechecks_concurrent_cancel_reschedule_and_rolls_back_on_dispatch_conflict() {
    use crate::postgres::PgStore;
    use core_domain::access::WriteFence;
    use std::sync::Mutex;

    struct AllowAll;
    impl Runtime<PgWrite> for AllowAll {
        fn ensure<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn start<'a>(&'a self, tx: &'a mut PgWrite, w: Work<'a>) -> Pending<'a, Admission> {
            Adapter.start(tx, w)
        }
        fn evidence<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str) -> Pending<'a, Evidence> {
            Adapter.evidence(tx, task)
        }
        fn cancel<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            task: &'a str,
            reason: &'static str,
        ) -> Pending<'a, ()> {
            Adapter.cancel(tx, task, reason)
        }
        fn report<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str) -> Pending<'a, ()> {
            Adapter.report(tx, task)
        }
        fn audit<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            a: &'static str,
            id: &'a str,
            d: Value,
        ) -> Pending<'a, ()> {
            Adapter.audit(tx, a, id, d)
        }
    }

    #[derive(Clone, Copy)]
    enum MidStartAction {
        Toggle {
            plan: &'static str,
        },
        Delete {
            plan: &'static str,
        },
        Reschedule {
            plan: &'static str,
            bot: &'static str,
        },
    }

    struct ReadyRace {
        store: PgStore,
        ctx: WorkspaceContext,
        fence: WriteFence,
        trigger_source: &'static str,
        action: MidStartAction,
        started: Mutex<Vec<String>>,
        reported: Mutex<Vec<String>>,
    }

    impl Runtime<PgWrite> for ReadyRace {
        fn ensure<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn start<'a>(&'a self, tx: &'a mut PgWrite, w: Work<'a>) -> Pending<'a, Admission> {
            Box::pin(async move {
                let matched = w.source == self.trigger_source;
                self.started.lock().unwrap().push(w.source.to_owned());
                let admitted = Adapter.start(tx, w).await?;
                if matched {
                    let mut tx2 = self.store.write(&self.ctx, &self.fence).await?;
                    match self.action {
                        MidStartAction::Toggle { plan } => {
                            tx2.change_routine(
                                &AllowAll,
                                "toggle",
                                &json!({"id":plan,"version":1,"enabled":false}),
                                "UTC",
                            )
                            .await?;
                        }
                        MidStartAction::Delete { plan } => {
                            tx2.change_routine(
                                &AllowAll,
                                "delete",
                                &json!({"id":plan,"version":1}),
                                "UTC",
                            )
                            .await?;
                        }
                        MidStartAction::Reschedule { plan, bot } => {
                            tx2.configure_routine(
                                &AllowAll,
                                &json!({
                                    "id":plan,
                                    "botId":bot,
                                    "name":"resched",
                                    "prompt":"x",
                                    "scheduleKind":"interval",
                                    "intervalMinutes":10,
                                    "version":1
                                }),
                                "UTC",
                            )
                            .await?;
                        }
                    }
                    tx2.commit().await?;
                }
                Ok(admitted)
            })
        }
        fn evidence<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str) -> Pending<'a, Evidence> {
            Adapter.evidence(tx, task)
        }
        fn cancel<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            task: &'a str,
            reason: &'static str,
        ) -> Pending<'a, ()> {
            Adapter.cancel(tx, task, reason)
        }
        fn report<'a>(&'a self, _: &'a mut PgWrite, task: &'a str) -> Pending<'a, ()> {
            Box::pin(async move {
                self.reported.lock().unwrap().push(task.to_owned());
                Ok(())
            })
        }
        fn audit<'a>(
            &'a self,
            tx: &'a mut PgWrite,
            a: &'static str,
            id: &'a str,
            d: Value,
        ) -> Pending<'a, ()> {
            Adapter.audit(tx, a, id, d)
        }
    }

    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &fence, SEED).await;

        // 1. Mid-port.start pause, delete, and reschedule must roll back port.start writes
        //    completely and leave the occurrence cancelled (never running or failed).
        for (plan, occ, source, action) in [
            (
                "rp_pause",
                "occ_pause",
                "routine:occ_pause",
                MidStartAction::Toggle { plan: "rp_pause" },
            ),
            (
                "rp_delete",
                "occ_delete",
                "routine:occ_delete",
                MidStartAction::Delete { plan: "rp_delete" },
            ),
            (
                "rp_resched",
                "occ_resched",
                "routine:occ_resched",
                MidStartAction::Reschedule {
                    plan: "rp_resched",
                    bot: "b",
                },
            ),
        ] {
            db.seed(
                &store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind)
                     VALUES(app.current_wid(),'{plan}','b','ok','x','interval',300000,'UTC',1,9999999999999,1,1,'monitor');
                     INSERT INTO app.routine_occurrences(wid,id,routine_id,routine_version,scheduled_at,status,created_at,name,prompt,task_kind,trigger_source,expires_at,attempt,max_attempts)
                     VALUES(app.current_wid(),'{occ}','{plan}',1,10,'pending',1,'ok','x','monitor','schedule',999,0,5);"
                ),
            )
            .await;

            let race = ReadyRace {
                store: store.clone(),
                ctx: ctx.clone(),
                fence: fence.clone(),
                trigger_source: source,
                action,
                started: Mutex::new(Vec::new()),
                reported: Mutex::new(Vec::new()),
            };
            let mut tx = store.write(&ctx, &fence).await.expect("ready tx");
            tx.routines_now().await.expect("now");
            tx.routine_tick_at(&race, 20).await.expect("tick");
            tx.commit().await.expect("commit");

            let (status, task_id, attempt): (String, Option<String>, i64) = sqlx::query_as(
                "SELECT status, task_id, attempt FROM app.routine_occurrences WHERE wid=$1 AND id=$2",
            )
            .bind(db.wid)
            .bind(occ)
            .fetch_one(&db.admin)
            .await
            .expect("occ state");
            assert_eq!(
                (status.as_str(), task_id, attempt),
                ("cancelled", None, 0),
                "{plan}"
            );
            let leaked_tasks: i64 =
                sqlx::query_scalar("SELECT count(*) FROM app.tasks WHERE wid=$1 AND id=$2")
                    .bind(db.wid)
                    .bind(source)
                    .fetch_one(&db.admin)
                    .await
                    .expect("no leaked tasks");
            assert_eq!(leaked_tasks, 0, "{plan}");
            let leaked_convs: i64 =
                sqlx::query_scalar("SELECT count(*) FROM app.conversations WHERE wid=$1 AND id=$2")
                    .bind(db.wid)
                    .bind(source)
                    .fetch_one(&db.admin)
                    .await
                    .expect("no leaked conversations");
            assert_eq!(leaked_convs, 0, "{plan}");
            let attempts: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.routine_occurrence_attempts WHERE wid=$1 AND occurrence_id=$2",
            )
            .bind(db.wid)
            .bind(occ)
            .fetch_one(&db.admin)
            .await
            .expect("no attempts");
            assert_eq!(attempts, 0, "{plan}");
            assert!(race.reported.lock().unwrap().is_empty(), "{plan}");
        }

        // 2. Concurrent pause before an item reaches port.start skips dispatch without invoking port.start.
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind) VALUES
              (app.current_wid(),'rp_first','b','first','x','interval',300000,'UTC',1,9999999999999,1,1,'monitor'),
              (app.current_wid(),'rp_second','c','second','x','interval',300000,'UTC',1,9999999999999,1,1,'monitor');
             INSERT INTO app.routine_occurrences(wid,id,routine_id,routine_version,scheduled_at,status,created_at,name,prompt,task_kind,trigger_source,expires_at,attempt,max_attempts) VALUES
              (app.current_wid(),'occ_first','rp_first',1,10,'pending',1,'first','x','monitor','schedule',999,0,5),
              (app.current_wid(),'occ_second','rp_second',1,11,'pending',1,'second','x','monitor','schedule',999,0,5);",
        )
        .await;
        let race = ReadyRace {
            store: store.clone(),
            ctx: ctx.clone(),
            fence: fence.clone(),
            trigger_source: "routine:occ_first",
            action: MidStartAction::Toggle { plan: "rp_second" },
            started: Mutex::new(Vec::new()),
            reported: Mutex::new(Vec::new()),
        };
        let mut tx = store.write(&ctx, &fence).await.expect("precheck tx");
        tx.routines_now().await.expect("now");
        tx.routine_tick_at(&race, 20).await.expect("tick");
        tx.commit().await.expect("commit");
        assert_eq!(
            *race.started.lock().unwrap(),
            vec!["routine:occ_first".to_owned()]
        );
        let second_status: String = sqlx::query_scalar(
            "SELECT status FROM app.routine_occurrences WHERE wid=$1 AND id='occ_second'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .expect("second cancelled");
        assert_eq!(second_status, "cancelled");

        // 3. Concurrent duplicate ready ticks on the same pending occurrence dispatch once
        //    without marking the running occurrence as failed.
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind)
             VALUES(app.current_wid(),'rp_dup','d','dup','x','interval',300000,'UTC',1,9999999999999,1,1,'monitor');
             INSERT INTO app.routine_occurrences(wid,id,routine_id,routine_version,scheduled_at,status,created_at,name,prompt,task_kind,trigger_source,expires_at,attempt,max_attempts)
             VALUES(app.current_wid(),'occ_dup','rp_dup',1,10,'pending',1,'dup','x','monitor','schedule',999,0,5);",
        )
        .await;
        let run_tick = || async {
            let mut tx = store.write(&ctx, &fence).await?;
            tx.routines_now().await?;
            tx.routine_tick_at(&AllowAll, 20).await?;
            tx.commit().await?;
            Ok::<(), CoreError>(())
        };
        let (left, right) = tokio::join!(run_tick(), run_tick());
        left.expect("left");
        right.expect("right");
        let dup_state: (String, Option<String>, i64) = sqlx::query_as(
            "SELECT status, task_id, attempt FROM app.routine_occurrences WHERE wid=$1 AND id='occ_dup'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .expect("dup state");
        assert_eq!(
            dup_state,
            ("running".into(), Some("routine:occ_dup".into()), 1)
        );
        let dup_attempts: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.routine_occurrence_attempts WHERE wid=$1 AND occurrence_id='occ_dup'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .expect("single attempt");
        assert_eq!(dup_attempts, 1);

        // 4. Failure after UPDATE routine_occurrences (e.g. attempt insert violation) rolls back
        //    port.start's conversation/task completely before marking the occurrence failed.
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
             VALUES(app.current_wid(),'c:prior_attempt','c','local-owner','open');
             INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
             VALUES(app.current_wid(),'prior_attempt','c','local-owner','c:prior_attempt','failed',1,100);
             INSERT INTO app.agent_routines(wid,id,bot_id,name,prompt,schedule_kind,interval_ms,time_zone,enabled,next_due_at,version,created_at,task_kind)
             VALUES(app.current_wid(),'rp_rb','c','rb','x','interval',300000,'UTC',1,9999999999999,1,1,'monitor');
             INSERT INTO app.routine_occurrences(wid,id,routine_id,routine_version,scheduled_at,status,created_at,name,prompt,task_kind,trigger_source,expires_at,attempt,max_attempts)
             VALUES(app.current_wid(),'occ_rb','rp_rb',1,10,'pending',1,'rb','x','monitor','schedule',999,0,5);
             INSERT INTO app.routine_occurrence_attempts(wid,occurrence_id,attempt,task_id,status,error,started_at,finished_at)
             VALUES(app.current_wid(),'occ_rb',1,'prior_attempt','failed',NULL,1,2);",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.expect("rb tx");
        tx.routines_now().await.expect("now");
        tx.routine_tick_at(&AllowAll, 20).await.expect("rb tick");
        tx.commit().await.expect("rb commit");
        let rb_state: (String, Option<String>, i64) = sqlx::query_as(
            "SELECT status, task_id, attempt FROM app.routine_occurrences WHERE wid=$1 AND id='occ_rb'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .expect("rb state");
        assert_eq!(rb_state, ("failed".into(), None, 0));
        let rb_tasks: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.tasks WHERE wid=$1 AND id='routine:occ_rb'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .expect("rb rolled back task");
        assert_eq!(rb_tasks, 0);
        let rb_convs: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.conversations WHERE wid=$1 AND id='routine:occ_rb'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .expect("rb rolled back conv");
        assert_eq!(rb_convs, 0);
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn empty_workspace_uses_the_idle_deadline() {
    isolated(|db| async move {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(tx.tick_routines(&Adapter).await.unwrap(), 300_000);
    })
    .await;
}
