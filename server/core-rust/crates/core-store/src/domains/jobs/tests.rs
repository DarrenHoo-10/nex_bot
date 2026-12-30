use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{Database, call, isolated},
};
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

use core_domain::domains::todos::Pending;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[derive(Default)]
struct Adapter {
    prompt: std::sync::Mutex<String>,
    releases: std::sync::Mutex<Vec<String>>,
    block_forgotten_context: AtomicBool,
    facts_calls: AtomicUsize,
    pause_on_fact: usize,
    paused: tokio::sync::Notify,
    resume: tokio::sync::Notify,
    decline_merge: bool,
    launches: AtomicUsize,
    merges: AtomicUsize,
}
impl Reader<PgWrite> for Adapter {
    fn context<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str) -> Pending<'a, ToolContext> {
        Box::pin(async move {
            if self.block_forgotten_context.load(Ordering::Relaxed) {
                let forgotten: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE wid=$1 AND task_id=$2)",
                )
                .bind(tx.context().wid())
                .bind(task)
                .fetch_one(tx.connection())
                .await
                .map_err(db_error)?;
                if forgotten {
                    return Err(CoreError::NotFound);
                }
            }
            tx.job_tool_context(task).await
        })
    }
    fn worker_tasks<'a>(&'a self, _: &'a mut PgWrite) -> Pending<'a, Vec<String>> {
        Box::pin(async { Ok(vec!["t:external".into()]) })
    }
    fn facts<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        task: Option<&'a str>,
        waiting: Option<&'a str>,
    ) -> Pending<'a, Facts> {
        let call = self.facts_calls.fetch_add(1, Ordering::Relaxed) + 1;
        Box::pin(async move {
            if call == self.pause_on_fact {
                self.paused.notify_one();
                self.resume.notified().await;
            }
            Ok(Facts {
                from_external_bot: task == Some("t:external"),
                worker: task == Some("t:external"),
                waits_for_device: waiting.is_some(),
                ..Default::default()
            })
        })
    }
    fn transcript<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, Transcript> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn visual<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
    ) -> Pending<'a, Option<(String, Value)>> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}
impl Runtime<PgWrite> for Adapter {
    fn start<'a>(&'a self, tx: &'a mut PgWrite, work: Start<'a>) -> Pending<'a, (String, String)> {
        Box::pin(async move {
            let wid = tx.context().wid();
            let task = format!("t:{}", work.id);
            sqlx::query("INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES($1,$2,$3,'local-owner','open')")
       .bind(wid).bind(work.id).bind(work.bot).execute(tx.connection()).await.map_err(db_error)?;
            sqlx::query("INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at) VALUES($1,$2,$3,'local-owner',$4,'queued',1,100)")
       .bind(wid).bind(&task).bind(work.bot).bind(work.id).execute(tx.connection()).await.map_err(db_error)?;
            self.launches.fetch_add(1, Ordering::Relaxed);
            Ok((work.id.into(), task))
        })
    }
    fn prior_input<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a Input<'a>,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async { Ok(None) })
    }
    fn accept<'a>(&'a self, tx: &'a mut PgWrite, input: Input<'a>) -> Pending<'a, String> {
        Box::pin(async move {
            sqlx::query_scalar(
                "INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
                 SELECT wid,'t:'||$3,bot_id,owner_user_id,id,'queued',10,100 FROM app.conversations
                 WHERE wid=$1 AND id=$2 RETURNING id",
            )
            .bind(tx.context().wid())
            .bind(input.conversation)
            .bind(input.client)
            .fetch_one(tx.connection())
            .await
            .map_err(db_error)
        })
    }
    fn cancel<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str, _: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            sqlx::query("UPDATE app.tasks SET status='cancelled',ended_at=50 WHERE wid=$1 AND id=$2 AND ended_at IS NULL")
    .bind(tx.context().wid()).bind(task).execute(tx.connection()).await.map_err(db_error)?;
            Ok(())
        })
    }
    fn publish<'a>(&'a self, tx: &'a mut PgWrite, msg: Message<'a>) -> Pending<'a, String> {
        Box::pin(async move {
            // split_card uses the source as this fixture's stable message id.
            sqlx::query_scalar(
                "WITH slot AS (
                    UPDATE app.inbox SET next_seq=next_seq+1 WHERE wid=$1 AND bot_id=$2
                    RETURNING wid,bot_id,owner_id,next_seq-1 AS seq
                )
                INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,source_key,content,task_id,created_ms)
                SELECT wid,$3,'personal',bot_id,owner_id,seq,$4,$5,$3,$6,$7,1 FROM slot
                RETURNING id",
            )
            .bind(tx.context().wid())
            .bind(msg.bot)
            .bind(msg.source)
            .bind(msg.role)
            .bind(msg.kind)
            .bind(msg.content)
            .bind(msg.task)
            .fetch_one(tx.connection())
            .await
            .map_err(db_error)
        })
    }
    fn split_card<'a>(
        &'a self,
        _: &'a mut PgWrite,
        id: &'a str,
        _: &'a str,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async move { Ok(Some(format!("job-split:{id}"))) })
    }
    fn merge<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        source: &'a str,
        prompt: &'a str,
        _: Option<&'a str>,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            assert!(source.starts_with("job-split-merge:"));
            if self.decline_merge {
                return Ok(false);
            }
            if prompt.contains("broken split") {
                return Err(CoreError::Conflict);
            }
            *self.prompt.lock().expect("merge") = prompt.into();
            self.merges.fetch_add(1, Ordering::Relaxed);
            Ok(true)
        })
    }
    fn recruit<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a Value,
        _: &'a str,
        _: &'a Value,
        _: &'a str,
    ) -> Pending<'a, (String, String)> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn active_name<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, Option<String>> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn sources<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a [String],
        _: Option<&'a str>,
        _: &'a str,
    ) -> Pending<'a, Sources> {
        Box::pin(async {
            Ok(Sources {
                messages: vec![Source {
                    id: "m".into(),
                    seq: 1,
                    time: "time".into(),
                    content: "source".into(),
                    trigger: true,
                    forwarded: false,
                }],
                hint: "".into(),
            })
        })
    }
    fn release_leases<'a>(&'a self, _: &'a mut PgWrite, task: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            assert!(task.starts_with("t:"));
            self.releases.lock().expect("releases").push(task.into());
            Ok(())
        })
    }
    fn free_resource<'a>(
        &'a self,
        _: &'a mut PgWrite,
        resource: &'a str,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async move {
            if resource == "resource:bad" {
                Err(CoreError::Forbidden)
            } else {
                Ok(None)
            }
        })
    }
    fn auto_detail<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: Option<&'a str>,
    ) -> Pending<'a, String> {
        Box::pin(async { Ok("detail".into()) })
    }
}
#[tokio::test]
async fn split_once_settle_partial_failure_recover_archive_restore() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &fence, SEED).await;
        assert!(db.other.write(&ctx, &fence).await.is_err());
        db.seed(&store,&ctx,&fence,"INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'main','b','local-owner','open');
 INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at) VALUES(app.current_wid(),'origin','b','local-owner','main','succeeded',1,10,2)").await;
        let key = VaultKey::from_root(&[6; 32], None).expect("key");
        let p = Adapter::default();
        let denied = crate::test_support::workspace(db.wid, 1).0;
        assert!(
            store
                .write(&denied, &fence)
                .await
                .expect("tx")
                .job_snapshot(&p)
                .await
                .is_err()
        );
        let args = json!({"title":"split","parts":[{"title":"a","note":"first"},{"title":"b","note":"second"}]});
        let split = async || {
            let mut tx = store.write(&ctx, &fence).await?;
            let value = tx.split_jobs(&p, "b", "origin", "client", &args).await?;
            tx.commit().await?;
            Ok::<_, CoreError>(value)
        };
        let (a, b) = tokio::join!(split(), split());
        let view = a.expect("created");
        assert_eq!(view, b.expect("replay"));
        assert_eq!(p.launches.load(Ordering::Relaxed), 2);
        let mut tx = store.write(&ctx, &fence).await.expect("write");
        let first = get(&view["parts"][0], "taskId").expect("task");
        let second = get(&view["parts"][1], "taskId").expect("task");
        sqlx::query("UPDATE app.tasks SET status='succeeded',ended_at=10,result_summary='done' WHERE wid=$1 AND id=$2")
    .bind(db.wid).bind(first).execute(tx.connection()).await.expect("done");
        tx.recover_jobs(&p, &key).await.expect("partial");
        assert_eq!(p.merges.load(Ordering::Relaxed), 0);
        sqlx::query("UPDATE app.tasks SET status='failed',ended_at=11,result_summary='timeout' WHERE wid=$1 AND id=$2").bind(db.wid).bind(second).execute(tx.connection()).await.expect("failure");
        tx.commit().await.expect("interrupted before settlement");
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1").bind(db.wid).execute(&db.admin).await.expect("expire");
        let store = db.fresh_store().await;
        let fence = ctx.claim(&store, &call()).await.expect("takeover");
        let mut tx = store.write(&ctx, &fence).await.expect("resume");
        for _ in 0..2 {
            tx.recover_jobs(&p, &key).await.expect("recovery");
        }
        assert_eq!(p.merges.load(Ordering::Relaxed), 1);
        assert!(p.prompt.lock().expect("merged").contains("做好了"));
        assert_eq!(p.launches.load(Ordering::Relaxed), 2);
        let job = &view["parts"][1];
        let request = json!({"botId":"b","clientId":"archive","targets":[{"id":job["id"],"taskId":second,"version":0}]});
        let archived = tx
            .change_archive(&p, "archive", &request, "manual", None)
            .await
            .expect("archive");
        assert_eq!(archived["changed"][0]["version"], 1);
        assert_eq!(
            tx.change_archive(&p, "archive", &request, "manual", None)
                .await
                .expect("duplicate"),
            archived
        );
        assert!(
            tx.change_archive(&p, "restore", &request, "manual", None)
                .await
                .is_err()
        );
        let restored = tx
            .change_archive(
                &p,
                "restore",
                &json!({"botId":"b","clientId":"undo","batchId":archived["batchId"]}),
                "manual",
                None,
            )
            .await
            .expect("undo");
        assert_eq!(restored["changed"][0]["version"], 2);
        let new = tx
            .split_jobs(&p, "b", "origin", "second", &args)
            .await
            .expect("new split");
        tx.stop_split(&p, get(&new, "id").expect("id"))
            .await
            .expect("stop");
        tx.recover_jobs(&p, &key).await.expect("restart after stop");
        assert_eq!(p.merges.load(Ordering::Relaxed), 1);
        tx.commit().await.expect("commit");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn stopping_a_stale_round_does_not_cancel_a_new_admission() {
    isolated(|db| async move {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store,&ctx,&fence,SEED).await;
        db.seed(&store,&ctx,&fence,
            "INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
               VALUES(app.current_wid(),'conv','b','local-owner','open');
             INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,title,brief_json,source_key,created_at)
               VALUES(app.current_wid(),'job','b','conv','job','{}','source',1)").await;
        let adapter = Adapter::default();
        let mut stale = store.write(&ctx,&fence).await.unwrap();
        let before = stale.job(&adapter,"job").await.unwrap();
        db.seed(&store,&ctx,&fence,
            "UPDATE app.agent_jobs SET admission_revision=admission_revision+1 WHERE id='job'").await;
        assert_eq!(stale.mark_job_stopped(&before.raw,2).await,Err(CoreError::Busy));
        drop(stale);
        let mut winner = store.write(&ctx,&fence).await.unwrap();
        let fresh = winner.job(&adapter,"job").await.unwrap();
        assert!(fresh.raw["stopped_at"].is_null());
        assert!(winner.mark_job_stopped(&fresh.raw,3).await.unwrap());
        assert!(!winner.mark_job_stopped(&fresh.raw,4).await.unwrap());
        winner.commit().await.unwrap();
    }).await;
}

#[tokio::test]
async fn idle_recovery_does_not_wait_for_unrelated_bot_edits() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.expect("claim");
        db.seed(&store, &ctx, &fence, SEED).await;
        let mut owner = store.write(&ctx, &fence).await.expect("owner");
        sqlx::query("SELECT 1 FROM app.bots WHERE id='d' FOR UPDATE")
            .fetch_one(owner.connection())
            .await
            .unwrap();
        let mut other = store.write(&ctx, &fence).await.expect("recovery");
        let p = Adapter::default();
        let key = VaultKey::from_root(&[6; 32], None).expect("key");
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            other.recover_jobs(&p, &key),
        )
        .await
        .expect("independent recovery")
        .expect("recovery");
        owner.commit().await.expect("release bot");
        other
            .daily_panel(&json!("shown"), "2026-01-01")
            .await
            .expect("todo");
        other.commit().await.expect("commit");
    }
    isolated(scenario).await;
}

#[path = "review_tests.rs"]
mod review_tests;

#[path = "forget_tests.rs"]
mod forget_tests;

#[path = "concurrency_tests.rs"]
mod concurrency_tests;
