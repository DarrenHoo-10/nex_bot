use super::*;
use crate::domains::routines::WorkflowBatch;
use crate::postgres::PgStore;
use core_domain::access::WriteFence;
use std::time::Duration;

async fn setup(db: &Database) -> (PgStore, WorkspaceContext, WriteFence) {
    let ctx = context(db.wid).await;
    let store = db.store().await;
    let fence = ctx.claim(&store, &call()).await.expect("claim");
    db.seed(&store, &ctx, &fence, SEED).await;
    db.seed(&store,&ctx,&fence,"INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'main','b','local-owner','open');
      INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at) VALUES(app.current_wid(),'origin','b','local-owner','main','succeeded',1,100,2);").await;
    (store, ctx, fence)
}

#[tokio::test]
async fn forgotten_first_or_later_round_is_omitted_and_failed_draft_cannot_merge() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[9; 32], None).expect("key");
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        let split=tx.split_jobs(&p,"b","origin","s",&json!({"title":"split","parts":[{"title":"first","note":"first"},{"title":"second","note":"second"},{"title":"third","note":"third"}]})).await.expect("split");
        let parts = &split["parts"];
        let first = get(&parts[0], "taskId").expect("first");
        let second = get(&parts[1], "taskId").expect("second");
        let third = get(&parts[2], "taskId").expect("third");
        tx.record_job_report(
            get(&parts[1], "id").expect("id"),
            second,
            &json!({"state":"ready","summary":"private-canary"}),
            false,
            5,
        )
        .await
        .expect("prior report");
        tx.record_job_report(
            get(&parts[2], "id").expect("id"),
            third,
            &json!({"state":"ready","summary":"incorrect-ready"}),
            false,
            5,
        )
        .await
        .expect("draft");
        sqlx::query("UPDATE app.tasks SET status=CASE WHEN id=$2 THEN 'failed' ELSE 'succeeded' END,ended_at=10 WHERE wid=$1 AND id<>'origin'")
            .bind(db.wid).bind(third).execute(tx.connection()).await.expect("finished");
        sqlx::query("INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
          SELECT $1,'t:next','b','local-owner',conversation_id,'succeeded',11,100,12 FROM app.tasks WHERE wid=$1 AND id=$2")
            .bind(db.wid).bind(second).execute(tx.connection()).await.expect("second round");
        sqlx::query("INSERT INTO app.memory_forgotten_tasks VALUES($1,$2),($1,'t:next')")
            .bind(db.wid)
            .bind(first)
            .execute(tx.connection())
            .await
            .expect("forget");
        tx.merge_jobs(&p, 20).await.expect("draft");
        assert_eq!(p.merges.load(Ordering::Relaxed), 0);
        tx.settle_job(&p, &key, third).await.expect("settlement");
        tx.merge_jobs(&p, 21).await.expect("merge");
        assert_eq!(p.merges.load(Ordering::Relaxed), 1);
        let prompt = p.prompt.lock().expect("merge").clone();
        assert_eq!(prompt.matches("已遗忘").count(), 2);
        assert!(
            prompt.contains("没做成")
                && !prompt.contains("private-canary")
                && !prompt.contains("incorrect-ready")
        );
        tx.commit().await.expect("done");
    }
    isolated(scenario).await;
}
#[tokio::test]
async fn task_end_and_user_stop_do_not_invert_row_and_workflow_locks() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[9; 32], None).expect("key");
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        let split=tx.split_jobs(&p,"b","origin","s",&json!({"title":"split","parts":[{"title":"a","note":"one"},{"title":"b","note":"two"}]})).await.expect("split");
        tx.commit().await.expect("setup");
        let part = &split["parts"][0];
        let task = get(part, "taskId").expect("child");
        let mut finish = store.write(&ctx, &f).await.expect("finish");
        finish.lock_workflow().await.expect("D08");
        sqlx::query("UPDATE app.tasks SET status='succeeded',ended_at=7 WHERE wid=$1 AND id=$2")
            .bind(db.wid)
            .bind(task)
            .execute(finish.connection())
            .await
            .expect("terminal");
        let mut stop = store.write(&ctx, &f).await.expect("stop");
        {
            let args = json!({"jobId":part["id"]});
            let mut command = std::pin::pin!(stop.stop_job(&p, &args, "stop"));
            assert!(
                tokio::time::timeout(Duration::from_millis(70), &mut command)
                    .await
                    .is_err()
            );
            finish.settle_job(&p, &key, task).await.expect("settle");
            finish.commit().await.expect("finish");
            command.await.expect("stop resumes");
        }
        stop.commit().await.expect("stop");
        let mut notices = store.subscribe();
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        tx.settle_job(&p, &key, "origin").await.expect("main ended");
        tx.commit().await.expect("signal");
        tokio::time::timeout(Duration::from_secs(1), async {
            while notices.recv().await.expect("notice").topic != RECOVER {}
        })
        .await
        .expect("merge wake");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn external_caller_cannot_manage_owner_job_but_can_stop_external_round() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[9; 32], None).expect("key");
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        tx.lock_workflow().await.expect("lock");
        sqlx::query(
            "INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
            VALUES($1,'request','b','local-owner','open')",
        )
        .bind(db.wid)
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query("INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,authorized_session_id,created_at,deadline_at)
            VALUES($1,'external','b','local-owner','request','running','external-bot',1,100)")
            .bind(db.wid).execute(tx.connection()).await.unwrap();
        for id in ["personal", "external"] {
            sqlx::query("INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES($1,$2,'b','local-owner','open')").bind(db.wid).bind(id).execute(tx.connection()).await.expect("conv");
            sqlx::query("INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,title,brief_json,source_key,created_at) VALUES($1,$2,'b',$2,'title','{}',$2,1)").bind(db.wid).bind(id).execute(tx.connection()).await.expect("job");
            sqlx::query("INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at) VALUES($1,'t:'||$2,'b','local-owner',$2,'running',1,100)").bind(db.wid).bind(id).execute(tx.connection()).await.expect("task");
        }
        sqlx::query("UPDATE app.tasks SET status='queued' WHERE wid=$1 AND id LIKE 't:%'")
            .bind(db.wid)
            .execute(tx.connection())
            .await
            .expect("queued");
        sqlx::query("INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
            VALUES($1,'r:external','t:external','personal','local-owner','external','b','session',1,'host','model',1,'m','active',1)")
            .bind(db.wid)
            .execute(tx.connection())
            .await
            .expect("run");
        sqlx::query("INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
            SELECT $1,k,'t:external','r:external','personal','local-owner','external','b','session','entry',k,k,'1','memory','external','{}','{}',repeat('a',64),'executing',1
            FROM unnest(ARRAY['job.stop','job.message']) k")
            .bind(db.wid)
            .execute(tx.connection())
            .await
            .expect("tool calls");
        for (stage, job) in [("queued", "personal"), ("running", "external")] {
            let page = tx
                .job_page(&p, "b", &json!({"stage":stage}), None)
                .await
                .expect("filtered");
            assert_eq!(page["jobs"].as_array().expect("rows").len(), 1);
            assert_eq!(page["jobs"][0]["id"], job);
            assert_eq!(page["jobs"][0]["stage"], stage);
        }
        for action in ["job.stop", "job.message"] {
            let call = json!({"task_id":"external","bot_id":"b","tool_name":action,"id":action,"argument_hash":"h"});
            assert!(
                tx.job_tool(&p, &key, &call, &json!({"jobId":"personal"}))
                    .await
                    .is_err()
            );
            if action == "job.stop" {
                tx.job_tool(&p, &key, &call, &json!({"jobId":"external"}))
                    .await
                    .expect("own job");
            }
        }
        tx.commit().await.expect("done");
    }
    isolated(scenario).await;
}

fn explain(sql: &str) -> String {
    format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {sql}")
}
fn plan(label: &str, explain: Value) {
    let root = &explain[0];
    let node = &root["Plan"];
    let mut todo = vec![node];
    let mut task_probes = 0;
    let mut visited = 0;
    while let Some(plan) = todo.pop() {
        todo.extend(plan["Plans"].as_array().into_iter().flatten());
        if !matches!(
            plan["Relation Name"].as_str(),
            Some("tasks" | "agent_job_reports")
        ) {
            continue;
        }
        let kind = plan["Node Type"].as_str().expect("scan method");
        let rows = plan["Actual Rows"].as_u64().expect("rows");
        let loops = plan["Actual Loops"].as_u64().expect("loops");
        if label == "page" {
            assert!(
                matches!(kind, "Index Scan" | "Index Only Scan" | "Bitmap Heap Scan"),
                "unbounded {kind} on {}",
                plan["Relation Name"]
            );
            assert!(rows <= 1, "latest row probe must stop at one row");
        }
        if plan["Relation Name"] == "tasks" {
            task_probes += loops;
        }
        visited += loops * (rows + plan["Rows Removed by Filter"].as_u64().unwrap_or(0));
    }
    eprintln!(
        "G5_PLAN {label} ms={} rows={} hit={} read={} task_probes={task_probes} visited={visited}",
        root["Execution Time"],
        node["Actual Rows"],
        node["Shared Hit Blocks"],
        node["Shared Read Blocks"]
    );
    if label == "early" {
        assert_eq!(node["Actual Rows"], 26);
        assert!(
            (1..=130).contains(&task_probes),
            "range must prune before probing"
        );
    }
    if label == "page" {
        assert_eq!(node["Actual Rows"], 26);
        assert!((1..=10_000).contains(&task_probes));
        assert!(visited <= 20_000, "more than one task and report per job");
        assert!(root["Execution Time"].as_f64().expect("duration") < 2000.0);
    }
}
#[tokio::test]
async fn ten_thousand_history_rows_use_bounded_work_and_database_pages() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        // Stay below the normal transaction deadline even with concurrent fixtures.
        for n in (1..=10000).step_by(50) {
            if n % 250 == 1 {
                store.renew(&ctx, &f).await.expect("renew seed writer");
            }
            db.seed(&store,&ctx,&f,&format!("
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) SELECT app.current_wid(),'c'||i,'b','local-owner','open' FROM generate_series({n},{end})i;
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
            SELECT app.current_wid(),'t:'||i,'b','local-owner','c'||i,'succeeded',i,i+100,i+1 FROM generate_series({n},{end})i;
            INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,title,brief_json,source_key,created_at)
            SELECT app.current_wid(),'j'||i,'b','c'||i,'title','{{}}','x'||i,i FROM generate_series({n},{end})i;
            INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id,task_id)
            SELECT app.current_wid(),'m'||i,'b','local-owner',i,'assistant','result','job-report:r'||i,'ok',i+1,'c'||i,'t:'||i FROM generate_series({n},{end})i;
            INSERT INTO app.agent_job_reports(wid,id,job_id,task_id,state,summary,automatic,message_id,created_at)
            SELECT app.current_wid(),'r'||i,'j'||i,'t:'||i,'ready','ok',1,'m'||i,i+1 FROM generate_series({n},{end})i;",end=n+49)).await;
        }
        store.renew(&ctx, &f).await.expect("renew after seed");
        for table in ["tasks", "agent_jobs", "agent_job_reports", "bots"] {
            sqlx::query(&format!("ANALYZE app.{table}"))
                .execute(&db.admin)
                .await
                .expect("stats");
        }
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        tx.lock_workflow().await.expect("lock");
        let page = tx
            .job_page(
                &p,
                "b",
                &json!({"scope":"history","offset":120,"limit":25}),
                None,
            )
            .await
            .expect("page");
        assert_eq!(page["jobs"].as_array().expect("items").len(), 25);
        assert_eq!(page["nextOffset"], 145);
        assert_eq!(p.facts_calls.swap(0, Ordering::Relaxed), 25);
        let snap = tx.job_snapshot(&p).await.expect("snapshot");
        assert_eq!(snap["jobs"].as_array().expect("recent").len(), 50);
        assert_eq!(snap["historyBotIds"], json!(["b"]));
        assert_eq!(p.facts_calls.swap(0, Ordering::Relaxed), 50);
        assert!(tx.sweep_jobs(&p).await.expect("first page"));
        tx.wake_jobs(&p, 100000).await.expect("wake");
        assert_eq!(p.facts_calls.load(Ordering::Relaxed), 0);
        tx.commit().await.expect("commit");
        let mut tx = store.write(&ctx, &f).await.expect("plan");
        tx.lock_workflow().await.expect("lock");
        for (label, until, offset) in [("page", 9007199254740991i64, 120i64), ("early", 130, 0)] {
            plan(
                label,
                sqlx::query_scalar(&explain(&page_query()))
                    .bind(db.wid)
                    .bind("b")
                    .bind(None::<&str>)
                    .bind("history")
                    .bind("")
                    .bind(0i64)
                    .bind(until)
                    .bind(26i64)
                    .bind(offset)
                    .bind(Vec::<String>::new())
                    .fetch_one(tx.connection())
                    .await
                    .expect("page"),
            );
        }
        plan(
            "snapshot",
            sqlx::query_scalar(&explain(&snapshot_query()))
                .bind(db.wid)
                .fetch_one(tx.connection())
                .await
                .expect("snapshot"),
        );
        plan(
            "wake",
            sqlx::query_scalar(&explain(&settlement::wake_query()))
                .bind(db.wid)
                .bind(None::<i64>)
                .fetch_one(tx.connection())
                .await
                .expect("wake"),
        );
        plan(
            "archive-page",
            sqlx::query_scalar(&explain(archive::SWEEP_PAGE))
                .bind(db.wid)
                .bind(1000i64)
                .fetch_one(tx.connection())
                .await
                .expect("archive"),
        );
        let ids = (1..=100).map(|i| format!("j{i}")).collect::<Vec<_>>();
        plan(
            "archive-filter",
            sqlx::query_scalar(&explain(&archive::sweep_query()))
                .bind(db.wid)
                .bind(ids)
                .bind(100000i64)
                .fetch_one(tx.connection())
                .await
                .expect("filter"),
        );
        plan(
            "backfill",
            sqlx::query_scalar(&explain(recovery::BACKFILL))
                .bind(db.wid)
                .bind(None::<i64>)
                .fetch_one(tx.connection())
                .await
                .expect("backfill"),
        );
        plan(
            "recovery",
            sqlx::query_scalar(&explain(recovery::RECOVERY))
                .bind(db.wid)
                .bind(100000i64)
                .bind(None::<i64>)
                .bind(None::<&str>)
                .fetch_one(tx.connection())
                .await
                .expect("recovery"),
        );
        tx.commit().await.expect("done");
    }
    isolated(scenario).await;
}
#[tokio::test]
async fn failed_merge_and_resource_wake_are_isolated() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        let mut tx = store.write(&ctx, &f).await.expect("tx");
        tx.lock_workflow().await.expect("lock");
        for title in ["broken split", "healthy split"] {
            tx.split_jobs(&p,"b","origin",title,&json!({"title":title,"parts":[{"title":"a","note":"one"},{"title":"b","note":"two"}]})).await.expect("split");
        }
        sqlx::query(
            "UPDATE app.tasks SET status='succeeded',ended_at=5 WHERE wid=$1 AND id<>'origin'",
        )
        .bind(db.wid)
        .execute(tx.connection())
        .await
        .expect("end");
        sqlx::query("WITH slot AS (
                UPDATE app.inbox SET next_seq=next_seq+1 WHERE wid=$1 AND bot_id='b'
                RETURNING wid,bot_id,owner_id,next_seq-1 AS seq
            )
            INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms)
            SELECT wid,'m',bot_id,owner_id,seq,'assistant','result','job-report:m','ok',6 FROM slot")
            .bind(db.wid)
            .execute(tx.connection())
            .await
            .expect("report message");
        sqlx::query("INSERT INTO app.agent_job_reports(wid,id,job_id,task_id,state,summary,automatic,message_id,created_at)
            SELECT $1,j.id,j.id,t.id,'ready','ok',0,'m',6 FROM app.agent_jobs j JOIN app.tasks t ON (t.wid,t.conversation_id)=(j.wid,j.conversation_id) WHERE j.wid=$1").bind(db.wid).execute(tx.connection()).await.expect("report");
        tx.merge_jobs(&p, 8).await.expect("merge");
        assert_eq!(p.merges.load(Ordering::Relaxed), 1);
        sqlx::query("UPDATE app.agent_job_reports SET state='blocked',waiting_for='resource:bad' WHERE wid=$1").bind(db.wid).execute(tx.connection()).await.expect("blocked");
        tx.wake_jobs(&p, 9).await.expect("wake");
        let failures: Vec<String> =
            sqlx::query_scalar("SELECT kind FROM app.job_issues WHERE wid=$1 ORDER BY kind")
                .bind(db.wid)
                .fetch_all(tx.connection())
                .await
                .expect("retries");
        assert_eq!(failures, ["merge", "wake"]);
        tx.commit().await.expect("commit");
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn forgotten_old_report_does_not_hide_or_complete_the_current_round() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[9; 32], None).expect("key");
        let mut tx = store.write(&ctx, &f).await.expect("write");
        let split=tx.split_jobs(&p,"b","origin","s",&json!({"title":"split","parts":[{"title":"live-part","note":"one"},{"title":"second","note":"two"}]})).await.expect("split");
        let first = &split["parts"][0];
        let old = get(first, "taskId").expect("task");
        let other = get(&split["parts"][1], "taskId").expect("other");
        tx.record_job_report(
            get(first, "id").expect("id"),
            old,
            &json!({"state":"ready","summary":"private-canary"}),
            false,
            5,
        )
        .await
        .expect("old report");
        sqlx::query(
            "UPDATE app.tasks SET status='succeeded',ended_at=10 WHERE wid=$1 AND id<>'origin'",
        )
        .bind(db.wid)
        .execute(tx.connection())
        .await
        .expect("ended");
        sqlx::query("INSERT INTO app.memory_forgotten_tasks VALUES($1,$2)")
            .bind(db.wid)
            .bind(old)
            .execute(tx.connection())
            .await
            .expect("forget");
        sqlx::query("INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
            SELECT $1,'t:next','b','local-owner',conversation_id,'running',11,100 FROM app.tasks WHERE wid=$1 AND id=$2")
            .bind(db.wid).bind(old).execute(tx.connection()).await.expect("new round");
        tx.settle_job(&p, &key, other).await.expect("sibling");
        let page = tx
            .job_page(&p, "b", &json!({"scope":"all"}), None)
            .await
            .expect("page")
            .to_string();
        assert!(page.contains("live-part") && !page.contains("private-canary"));
        sqlx::query("UPDATE app.tasks SET status='succeeded',ended_at=12,result_summary='real-second-result' WHERE wid=$1 AND id='t:next'")
            .bind(db.wid).execute(tx.connection()).await.expect("ended");
        tx.merge_jobs(&p, 13).await.expect("wait");
        assert_eq!(p.merges.load(Ordering::Relaxed), 0);
        tx.settle_job(&p, &key, "t:next").await.expect("settle");
        tx.merge_jobs(&p, 14).await.expect("merge");
        assert_eq!(p.merges.load(Ordering::Relaxed), 1);
        let prompt = p.prompt.lock().expect("merge").clone();
        assert!(
            prompt.contains("real-second-result")
                && !prompt.contains("已遗忘")
                && !prompt.contains("private-canary")
        );
    }
    isolated(scenario).await
}

#[tokio::test]
async fn pending_recovery_revisits_a_deferred_first_page_after_the_tail() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[4; 32], None).expect("key");
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.job_pending(wid,task_id,due_at)
            SELECT app.current_wid(),'orphan'||i,i FROM generate_series(1,33)i",
        )
        .await;
        let mut holder = db.admin.begin().await.expect("lock");
        sqlx::query("SELECT FROM app.job_pending WHERE wid=$1 AND task_id='orphan1' FOR UPDATE")
            .bind(db.wid)
            .fetch_one(&mut *holder)
            .await
            .expect("held");
        for remaining in [2i64, 1] {
            let mut tx = store.write(&ctx, &f).await.expect("page");
            assert!(tx.recover_jobs(&p, &key).await.expect("recover"));
            assert!(matches!(
                tx.commit_workflow_batch(RECOVER).await,
                Ok(WorkflowBatch::Deferred(_))
            ));
            let total: i64 =
                sqlx::query_scalar("SELECT count(*) FROM app.job_pending WHERE wid=$1")
                    .bind(db.wid)
                    .fetch_one(&db.admin)
                    .await
                    .expect("remaining");
            assert_eq!(total, remaining);
        }
        holder.rollback().await.expect("unlock");
        let mut tx = store.write(&ctx, &f).await.expect("last");
        assert!(!tx.recover_jobs(&p, &key).await.expect("finish"));
        tx.commit_workflow_batch(RECOVER).await.expect("commit");
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM app.job_pending WHERE wid=$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .expect("empty");
        assert_eq!(left, 0);
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn automatic_archive_wraps_before_sleep_and_keeps_unblocked_jobs_of_the_same_bot() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        db.seed(&store,&ctx,&f,"INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
            SELECT app.current_wid(),'conv'||i,'b','local-owner','open' FROM generate_series(1,101)i;
            INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
            SELECT app.current_wid(),'t:'||i,'b','local-owner','conv'||i,'failed',1,50,2 FROM unnest(ARRAY[1,2,101])i;
            INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,title,brief_json,source_key,created_at)
            SELECT app.current_wid(),'j'||i,'b','conv'||i,'test','{}','s'||i,1 FROM generate_series(1,101)i ORDER BY i;
            INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id,task_id)
            SELECT app.current_wid(),'m'||i,'b','local-owner',i,'assistant','result','job-report:r'||i,'test',2,'conv'||i,'t:'||i FROM unnest(ARRAY[1,2,101])i;
            INSERT INTO app.agent_job_reports(wid,id,job_id,task_id,state,summary,automatic,message_id,created_at)
            SELECT app.current_wid(),'r'||i,'j'||i,'t:'||i,'failed','test',1,'m'||i,2 FROM unnest(ARRAY[1,2,101])i;
            INSERT INTO app.job_archive_state VALUES(app.current_wid(),'j1','t:1',1,NULL,3,'manual','restore');").await;
        let mut holder = db.admin.begin().await.expect("holder");
        sqlx::query("SELECT FROM app.job_archive_state WHERE wid=$1 AND job_id='j1' FOR UPDATE")
            .bind(db.wid)
            .fetch_one(&mut *holder)
            .await
            .expect("lock");
        for archived in [1i64, 2] {
            let mut tx = store.write(&ctx, &f).await.expect("write");
            assert!(tx.sweep_jobs(&p).await.expect("sweep"));
            assert!(matches!(
                tx.commit_workflow_batch("jobs.archive").await,
                Ok(WorkflowBatch::Deferred(_))
            ));
            let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.job_archive_state WHERE wid=$1 AND archived_at IS NOT NULL")
                .bind(db.wid).fetch_one(&db.admin).await.expect("progress");
            assert_eq!(count, archived);
        }
        holder.rollback().await.expect("unlock");
        for more in [true, false] {
            let mut tx = store.write(&ctx, &f).await.expect("retry");
            assert_eq!(tx.sweep_jobs(&p).await.expect("wrap"), more);
            tx.commit_workflow_batch("jobs.archive")
                .await
                .expect("commit");
        }
        let archived: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.job_archive_batches WHERE wid=$1 AND source='auto'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .expect("no duplicate");
        assert_eq!(archived, 3);
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn forgotten_running_job_releases_leases_stops_todo_and_recovers_cleanly() {
    async fn scenario(db: Database) {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        p.block_forgotten_context.store(true, Ordering::Relaxed);
        let key = VaultKey::from_root(&[9; 32], None).expect("key");
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.todos(wid,id,workspace_id,owner_user_id,bot_id,title,priority,status,created_at,updated_at)
             VALUES(app.current_wid(),'todo1','personal','local-owner','b','写周报','普通','running',1,1),
                   (app.current_wid(),'todo2','personal','local-owner','b','查账单','普通','running',2,2);",
        )
        .await;
        let mut tx = store.write(&ctx, &f).await.expect("start");
        let j1 = tx
            .start_job(
                &p,
                &json!({"botId":"b","title":"周报","prompt":"p1","todoId":"todo1","sourceKey":"s1","sessionId":"owner"}),
            )
            .await
            .expect("j1");
        let j2 = tx
            .start_job(
                &p,
                &json!({"botId":"b","title":"账单","prompt":"p2","todoId":"todo2","sourceKey":"s2","sessionId":"owner"}),
            )
            .await
            .expect("j2");
        let job1 = get(&j1, "jobId").expect("job1").to_owned();
        let task1 = get(&j1, "taskId").expect("task1").to_owned();
        let job2 = get(&j2, "jobId").expect("job2").to_owned();
        let task2 = get(&j2, "taskId").expect("task2").to_owned();
        sqlx::query(
            "UPDATE app.todos SET task_id=CASE id WHEN 'todo1' THEN $2 ELSE $3 END WHERE wid=$1 AND id IN ('todo1','todo2')",
        )
        .bind(db.wid)
        .bind(&task1)
        .bind(&task2)
        .execute(tx.connection())
        .await
        .expect("todos");
        sqlx::query(
            "UPDATE app.tasks SET status='running',run_generation=1 WHERE wid=$1 AND id IN ($2,$3)",
        )
        .bind(db.wid)
        .bind(&task1)
        .bind(&task2)
        .execute(tx.connection())
        .await
        .expect("running");
        tx.commit().await.expect("commit");

        // Running job 1 is forgotten, then its stop finalizes into cancelled.
        let mut tx = store.write(&ctx, &f).await.expect("forget");
        tx.forget_chat(
            "b",
            std::slice::from_ref(&task1),
            &[],
            &[],
            &crate::domains::conversations::fixture::Local,
        )
        .await
        .expect("forget1");
        sqlx::query("UPDATE app.tasks SET status='cancelled',ended_at=50 WHERE wid=$1 AND id=$2")
            .bind(db.wid)
            .bind(&task1)
            .execute(tx.connection())
            .await
            .expect("cancelled");
        // Job 2 finished with PRIVATE summary just before being forgotten, prior to settlement.
        sqlx::query(
            "UPDATE app.tasks SET status='succeeded',ended_at=51,result_summary='PRIVATE' WHERE wid=$1 AND id=$2",
        )
        .bind(db.wid)
        .bind(&task2)
        .execute(tx.connection())
        .await
        .expect("ended2");
        tx.forget_chat(
            "b",
            std::slice::from_ref(&task2),
            &[],
            &[],
            &crate::domains::conversations::fixture::Local,
        )
        .await
        .expect("forget2");
        tx.commit().await.expect("commit");

        // Trigger job_terminal queued both tasks into job_pending; restart recovery must
        // settle both without hitting NotFound or retrying, release leases, unstick todos,
        // and publish no reports.
        let queued: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.job_pending WHERE wid=$1 AND task_id IN ($2,$3)",
        )
        .bind(db.wid)
        .bind(&task1)
        .bind(&task2)
        .fetch_one(&db.admin)
        .await
        .expect("pending");
        assert_eq!(queued, 2);

        for pass in 0..2 {
            let mut tx = store.write(&ctx, &f).await.expect("recover");
            assert!(
                !tx.recover_jobs(&p, &key).await.expect("recover_jobs"),
                "pass {pass} should not defer"
            );
            tx.commit().await.expect("commit");
        }

        let remaining: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.job_pending WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .expect("empty");
        assert_eq!(remaining, 0);

        let released = p.releases.lock().expect("releases").clone();
        assert!(released.contains(&task1), "lease not released for {task1}");
        assert!(released.contains(&task2), "lease not released for {task2}");

        let stopped: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.agent_jobs WHERE wid=$1 AND id IN ($2,$3) AND stopped_at IS NOT NULL",
        )
        .bind(db.wid)
        .bind(&job1)
        .bind(&job2)
        .fetch_one(&db.admin)
        .await
        .expect("stopped");
        assert_eq!(stopped, 2);

        let todos: Vec<(String, String)> = sqlx::query_as(
            "SELECT id,status FROM app.todos WHERE wid=$1 AND id IN ('todo1','todo2') ORDER BY id",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .expect("todos");
        assert_eq!(
            todos,
            vec![
                ("todo1".into(), "todo".into()),
                ("todo2".into(), "todo".into()),
            ]
        );
        let events: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.todo_events WHERE wid=$1 AND todo_id IN ('todo1','todo2') AND label='执行已停止'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .expect("events");
        assert_eq!(events, 2);

        let reports: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.agent_job_reports WHERE wid=$1 AND task_id IN ($2,$3)",
        )
        .bind(db.wid)
        .bind(&task1)
        .bind(&task2)
        .fetch_one(&db.admin)
        .await
        .expect("reports");
        assert_eq!(reports, 0);

        let published: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.message WHERE wid=$1 AND source_key LIKE 'job-report:%'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .expect("messages");
        assert_eq!(published, 0);
    }
    isolated(scenario).await;
}
