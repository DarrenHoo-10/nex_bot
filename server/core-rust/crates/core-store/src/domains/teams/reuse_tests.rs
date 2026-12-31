use super::*;

const THREAD: &str = "dev:codex:thread";
const SEED:&str="
INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
    VALUES(app.current_wid(),'dev:codex:lead','dev','codex','lead','','/src','running',50,1,50),
          (app.current_wid(),'dev:codex:thread','dev','codex','thread','','/src','stopped',35,1,40);
INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at,finished_at)
    VALUES(app.current_wid(),'old','dev:codex:lead','dev','old','/src','{}','finished',1,40,40);
INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,role,title,permissions,status,area,created_at,updated_at,pool_worker_id)
    VALUES(app.current_wid(),'source','old','codex-1','codex','dev','dev:codex:thread','/src','实现','群消息投递','full','active','groups/api',10,40,'W0123AB');
INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,title,spec,launch_json,status,created_at,updated_at)
    VALUES(app.current_wid(),'t','old','source','群消息投递','spec','{}','succeeded',10,40);
INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,start_op_id,status,created_at,updated_at,settled_at)
    VALUES(app.current_wid(),'a','t','source','start-1','reported',10,40,40);
INSERT INTO app.cli_team_worker_pool(wid,id,lead_key,source_worker_id,session_key,checkpoint_at,privacy_epoch,state,updated_at,expires_at)
    VALUES(app.current_wid(),'W0123AB','dev:codex:lead','source','dev:codex:thread',35,0,'available',40,9007199254740991);
";
fn facts(name: &str) -> Snapshot {
    Snapshot {
        device: "dev".into(),
        key: format!("dev:codex:{name}"),
        cwd: "/src".into(),
        current_link: true,
        active: true,
        synced: true,
        managed: true,
        devices: vec![
            json!({"id":"dev","team":true,"teamResumeV1":true,"online":true,"engines":["codex"]}),
        ],
        ..Default::default()
    }
}
fn command(id: &str, who: &str, command: &str, args: V) -> TeamCall {
    TeamCall {
        kind: "cli.team.call".into(),
        call_id: id.into(),
        request_id: Some(id.into()),
        r#ref: Some(format!("codex:{who}")),
        native: false,
        command: command.into(),
        args,
    }
}
fn start(id: &str, mode: &str) -> TeamCall {
    command(
        id,
        "lead",
        "start",
        json!({"agent":"codex","title":"群消息投递","body":"new owner request",
        "area":"groups/api","role":"实现","reuse":mode,"runTitle":"second"}),
    )
}

async fn recent(tx: &mut PgWrite, cipher: &WorkspaceCipher) {
    let now = tx.team_time().await.unwrap();
    sqlx::query("UPDATE app.cli_team_tasks SET result=$1,updated_at=$2 WHERE wid=app.current_wid() AND id='t'")
        .bind(
            cipher
                .encrypt_json(&json!({"outcome":"succeeded","summary":"消息投递协议已更新"}))
                .unwrap(),
        )
        .bind(now-1000)
        .execute(tx.connection())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE app.cli_team_dispatches SET settled_at=$1 WHERE wid=app.current_wid() AND id='a'",
    )
    .bind(now - 1000)
    .execute(tx.connection())
    .await
    .unwrap();
}

#[test]
fn reuse_selection_is_explicit_and_receipts_are_bound() {
    assert!(reuse::near_capacity(
        &json!({"context":{"used":9000,"window":10000}})
    ));
    assert!(!reuse::near_capacity(&json!({"context":{"used":9000}})));
    assert!(!reuse::near_capacity(
        &json!({"context":{"used":2,"window":0}})
    ));
    assert!(reuse::selection_args(&json!({"reuse":"invalid"})).is_err());
    assert!(reuse::selection_args(&json!({"area":"../project"})).is_err());
    assert_eq!(
        reuse::policy(&json!({"workerReuse":"explicit"}), "auto"),
        Some("never")
    );
    assert_eq!(reuse::policy(&json!({"workerReuse":"off"}), "W03"), None);
    let op = json!({"deviceId":"dev","args":{"engine":"codex","team":{"runId":"current",
        "resume":{"ref":"codex:thread","sourceRunId":"prior","checkpointAt":35,"bindingId":"current-binding"}}}});
    let mut receipt =
        json!({"ref":"codex:thread","sessionKey":THREAD,"teamBindingId":"current-binding"});
    assert!(reuse::valid_start_result(&op, &receipt));
    for (key, value) in [
        ("ref", "codex:new"),
        ("sessionKey", "other:codex:thread"),
        ("teamBindingId", "prior-binding"),
    ] {
        let mut stale = receipt.clone();
        stale[key] = json!(value);
        assert!(!reuse::valid_start_result(&op, &stale));
    }
    receipt.as_object_mut().unwrap().remove("teamBindingId");
    assert!(!reuse::valid_start_result(&op, &receipt));
}

#[tokio::test]
async fn only_the_last_reported_assignment_can_confirm_a_closed_run() {
    isolated(|db|async move {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,SEED).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[7;32]).unwrap();
        let mut tx = store.write(&ctx,&fence).await.unwrap();
        recent(&mut tx,&cipher).await;
        let now = tx.team_time().await.unwrap();
        sqlx::query("UPDATE app.cli_team_worker_pool SET state='bound', reserved_worker_id=source_worker_id,
                     pending_assignment_id='a',pending_fingerprint='fixture',updated_at=$1")
            .bind(now-300).execute(tx.connection()).await.unwrap();
        let end = json!({"reason":"end","endedAt":now,"turn":1});
        assert!(!tx.cli_accept_end(THREAD,&end).await.unwrap());
        for (field,value) in [("teamBindingId",json!("stale")),("reason",json!("error")),("endedAt",json!(now-2000))] {
            let mut stale=end.clone();
            stale[field]=value;
            assert!(!tx.cli_confirm_pool_end(THREAD,&stale).await.unwrap());
        }
        assert!(tx.cli_confirm_pool_end(THREAD,&end).await.unwrap());
        assert!(!tx.cli_confirm_pool_end(THREAD,&end).await.unwrap());
        sqlx::query("UPDATE app.cli_team_worker_pool SET pending_assignment_id='other'")
            .execute(tx.connection()).await.unwrap();
        assert!(!tx.cli_confirm_pool_end(THREAD,&json!({"reason":"end","endedAt":now+1,"turn":2})).await.unwrap());
        let at:i64 = sqlx::query_scalar("SELECT ended_at FROM app.cli_turn_end WHERE session_key=$1")
            .bind(THREAD).fetch_one(tx.connection()).await.unwrap();
        assert_eq!(at, now);
    }).await;
}

#[tokio::test]
async fn explicit_resume_reuses_only_the_thread_with_a_new_assignment() {
    isolated(|db| async move {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32]).unwrap();
        let lead = facts("lead");
        let frame = start("resume", "W0123AB");
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        recent(&mut tx, &cipher).await;
        let mut lookup = frame.clone();
        lookup.args["_receiptOnly"] = json!(true);
        assert_eq!(
            tx.team_call(&lookup, &lead, &cipher).await.unwrap()["uncertain"],
            true
        );
        assert!(
            tx.team_cache(&lead.key, "start", "resume")
                .await
                .unwrap()
                .is_null()
        );
        let mut unsupported = lead.clone();
        unsupported.devices[0]["teamResumeV1"] = json!(false);
        let denied = tx
            .team_call(&start("legacy", "W0123AB"), &unsupported, &cipher)
            .await
            .unwrap();
        assert_eq!(denied["ok"], false);
        let mut busy = lead.clone();
        busy.sessions
            .insert(THREAD.into(), json!({"state":"running"}));
        assert_eq!(
            tx.team_call(&start("busy", "W0123AB"), &busy, &cipher)
                .await
                .unwrap()["ok"],
            false
        );
        assert!(tx.team_run(&lead.key).await.unwrap().is_null());
        let result = tx.team_call(&frame, &lead, &cipher).await.unwrap();
        assert_eq!(result["uncertain"], true);
        assert_ne!(result["data"]["runId"], "old");
        assert_eq!(
            tx.team_call(&start("dup", "W0123AB"), &lead, &cipher)
                .await
                .unwrap()["ok"],
            false
        );
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let job = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        let proof = job.operation["args"]["team"]["resume"].clone();
        assert_eq!(proof["sourceRunId"], "old");
        assert_eq!(proof["ref"], "codex:thread");
        assert!(job.operation["args"].get("forkFrom").is_none());
        assert_ne!(job.operation["workerId"], "source");
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.team_settle(
            &cipher,
            job,
            &json!({"ok":true,"ref":"codex:thread","sessionKey":THREAD,"cwd":"/src",
                "teamBindingId":proof["bindingId"]}),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let replay = tx.team_call(&frame, &lead, &cipher).await.unwrap();
        assert_eq!(tx.team_call(&lookup, &lead, &cipher).await.unwrap(), replay);
        assert_eq!(replay["data"]["reuseMode"], "resume");
        assert_eq!(replay["data"]["poolWorkerId"], "W0123AB");
        assert!(!tx.team_approval_matches(THREAD, &json!({})).await.unwrap());
        assert!(
            !tx.team_approval_matches(THREAD, &json!({"teamBindingId":"old-binding"}))
                .await
                .unwrap()
        );
        assert!(
            tx.team_approval_matches(THREAD, &json!({"teamBindingId":proof["bindingId"]}))
                .await
                .unwrap()
        );
        let view = facts("thread");
        let stale = command("stale", "thread", "task", json!({}));
        assert_eq!(
            tx.team_call(&stale, &view, &cipher).await.unwrap()["ok"],
            false
        );
        let current = command(
            "current",
            "thread",
            "task",
            json!({"_teamBinding":proof["bindingId"]}),
        );
        let res = tx.team_call(&current, &view, &cipher).await.unwrap();
        assert!(s(&res["data"], "spec").contains("new owner request"));
        let prior = tx.team_member("source").await.unwrap();
        assert!(tx.team_history_detached(&prior).await.unwrap());
    })
    .await;
}

#[tokio::test]
async fn handoff_reads_only_a_live_accepted_summary_and_never_changes_the_old_seat() {
    isolated(|db| async move {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32]).unwrap();
        let mut lead = facts("lead");
        lead.devices[0]["teamResumeV1"] = json!(false);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        recent(&mut tx, &cipher).await;
        let spec = json!({"deviceId":"dev","engine":"codex","cwd":"/src","inTarget":"here",
            "role":"实现","area":"groups/api","reuse":"W0123AB"});
        let now = tx.team_time().await.unwrap();
        assert!(
            tx.team_candidate("dev:codex:other", "群消息投递", &spec, now)
                .await
                .unwrap()
                .is_none()
        );
        for (field, value) in [
            ("role", "审查"),
            ("deviceId", "other"),
            ("cwd", "/other"),
            ("reuse", "never"),
        ] {
            let mut changed = spec.clone();
            changed[field] = json!(value);
            assert!(
                tx.team_candidate(&lead.key, "群消息投递", &changed, now)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        let request = start("handoff", "auto");
        tx.team_call(&request, &lead, &cipher).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let job = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        assert!(job.operation["args"]["team"].get("resume").is_none());
        assert!(!job.operation.to_string().contains("消息投递协议已更新"));
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.team_settle(
            &cipher,
            job,
            &json!({"ok":true,"sessionKey":"dev:codex:new","cwd":"/src"}),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let replay = tx.team_call(&request, &lead, &cipher).await.unwrap();
        assert_eq!(replay["data"]["reuseMode"], "handoff");
        let task = command("new-task", "new", "task", json!({}));
        let result = tx.team_call(&task, &facts("new"), &cipher).await.unwrap();
        assert!(s(&result["data"], "spec").contains("消息投递协议已更新"));
        assert_eq!(
            tx.team_member("source").await.unwrap()["session_key"],
            THREAD
        );
        let remove = command(
            "remove",
            "lead",
            "pool",
            json!({"action":"remove","worker":"W0123AB"}),
        );
        assert_eq!(
            tx.team_call(&remove, &lead, &cipher).await.unwrap()["ok"],
            true
        );
        let after = tx.team_call(&task, &facts("new"), &cipher).await.unwrap();
        assert_eq!(after["data"]["spec"], "new owner request");
    })
    .await;
}

#[tokio::test]
async fn auto_rejection_never_redelivers_an_unknown_start() {
    isolated(|db| async move {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        recent(&mut tx, &cipher).await;
        let initial = tx
            .team_call(&start("auto", "auto"), &facts("lead"), &cipher)
            .await
            .unwrap();
        assert_eq!(initial["uncertain"], true);
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let job = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        let original = job.operation.clone();
        assert_eq!(original["args"]["team"]["resume"]["ref"], "codex:thread");
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.team_settle(&cipher, job, &json!({"ok":false,"uncertain":true}))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        // The lead may have a queued status notice. Only the original
        // dispatch must be blocked while its receipt remains unknown.
        let call = start("auto", "auto");
        let ready_starts = "SELECT count(*) FROM app.cli_team_effects e JOIN app.outbox o USING(wid,effect_key)
            WHERE e.wid=app.current_wid() AND e.operation IN ('start','wake-start') AND o.state='ready'";
        assert_eq!(sqlx::query_scalar::<_,i64>(ready_starts).fetch_one(tx.connection()).await.unwrap(),0);
        assert!(
            tx.team_claim_call(&cipher, &call, false)
                .await
                .unwrap()
                .is_none()
        );
        let lookup = tx.team_claim(&cipher, true, false).await.unwrap().unwrap();
        assert_eq!(lookup.operation["id"], original["id"]);
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.team_settle(
            &cipher,
            lookup,
            &json!({"ok":false,"sourceKey":original["id"],"deviceId":"dev","online":true,"notExecuted":true}),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let retry = tx.team_claim_call(&cipher, &call, false).await.unwrap().unwrap();
        assert_eq!(retry.operation["op"], "start");
        assert_eq!(sqlx::query_scalar::<_,i64>(ready_starts).fetch_one(tx.connection()).await.unwrap(),0);
        assert_ne!(retry.operation["id"], original["id"]);
        assert_eq!(retry.operation["assignmentId"], original["assignmentId"]);
        assert!(retry.operation["args"]["team"].get("resume").is_none());
        assert!(
            tx.team_claim_call(&cipher, &call, false)
                .await
                .unwrap()
                .is_none()
        );
    })
    .await;
}
