use super::*;
use crate::events::EffectState;

fn start(id: &str) -> TeamCall {
    TeamCall {
        kind: "cli.team.call".into(),
        call_id: id.into(),
        request_id: Some(id.into()),
        r#ref: Some("pi:lead".into()),
        native: false,
        command: "start".into(),
        args: json!({"agent":"pi","title":"worker","body":"synthetic","runTitle":"demo"}),
    }
}
fn facts() -> Snapshot {
    Snapshot {
        device: "dev".into(),
        key: "dev:pi:lead".into(),
        cwd: "/src".into(),
        current_link: true,
        active: true,
        synced: true,
        managed: true,
        devices: vec![json!({"id":"dev","online":true,"engines":["pi"]})],
        ..Default::default()
    }
}
const HEAD: &str =
    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());";

async fn seed_sweep(tx: &mut PgWrite, runs: i32) {
    let now = tx.team_time().await.unwrap();
    sqlx::query(
        "INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at,next_check)
         SELECT app.current_wid(),'r'||i,'dev:pi:'||i,'dev','fixture','/src','{}','active',$1,$1,i
         FROM generate_series(1,$2::integer) i",
    )
    .bind(now)
    .bind(runs)
    .execute(tx.connection())
    .await
    .unwrap();
}

#[tokio::test]
async fn sweep_retires_legacy_reviews_without_cancelling_results_or_replaying_callbacks() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, &format!("{HEAD}
            INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
            INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');
            INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at,
                result_reason,result_at,delivered_at,delivery_attempts)
            SELECT app.current_wid(),reason,'b','dev:pi:'||reason,'old','reviewing',1,1,2,reason,2,3,1
            FROM unnest(ARRAY['end','error','interrupted']) AS reasons(reason);
            INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at,rework_count)
            VALUES(app.current_wid(),'new','b','dev:pi:end','new','running',4,4,4,3);")).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        // Device sync is not a prerequisite for retiring results that already arrived.
        for _ in 0..2 {
            tx.team_sweep(&cipher, &Snapshot::default()).await.unwrap();
        }
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT id,status FROM app.bot_cli_dispatches WHERE wid=app.current_wid()
             AND (id='new' OR (updated_at=2 AND result_at=2 AND delivered_at=3 AND delivery_attempts=1))
             ORDER BY id",
        )
        .fetch_all(tx.connection())
        .await
        .unwrap();
        assert_eq!(
            rows,
            [
                ("end".to_owned(), "completed".to_owned()),
                ("error".to_owned(), "failed".to_owned()),
                ("interrupted".to_owned(), "cancelled".to_owned()),
                ("new".to_owned(), "running".to_owned()),
            ]
        );
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn sweep_bounds_busy_runs_commits_progress_and_revisits_the_tail() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        seed_sweep(&mut tx, 14).await;
        sqlx::query(
            "INSERT INTO app.cli_team_mail(wid,id,run_id,seq,sender,recipient,type,subject,body,status,hold_reason,created_at)
             SELECT app.current_wid(),'m'||i,'r'||i,1,'nex','lead','notice','fixture',$1,
                 CASE WHEN i BETWEEN 2 AND 13 THEN 'held' ELSE 'pending' END,
                 CASE WHEN i BETWEEN 2 AND 13 THEN 'busy' END,1 FROM generate_series(1,14) i",
        )
        .bind(cipher.encrypt("notice").unwrap())
        .execute(tx.connection()).await.unwrap();
        sqlx::query("INSERT INTO app.cli_team_call_receipts(wid,caller_key,command,request_id,status,created_at,updated_at)
            VALUES(app.current_wid(),'old','send','locked','in_progress',1,1)")
            .execute(tx.connection()).await.unwrap();
        tx.commit().await.unwrap();

        let mut blocker = db.admin.begin().await.unwrap();
        sqlx::query("SELECT request_id FROM app.cli_team_call_receipts FOR UPDATE")
            .fetch_one(&mut *blocker)
            .await
            .unwrap();
        // Restoring each held message writes its notification via team_dirty.
        // A second attempt to report the timeout there would lose the batch.
        let locked = sqlx::query("SELECT run_id FROM app.cli_team_notifications WHERE run_id NOT IN ('r1','r14') FOR UPDATE")
            .fetch_all(&mut *blocker).await.unwrap();
        assert_eq!(locked.len(), 12);

        let mut deferred = 0_i64;
        for pass in 0..14 {
            store.renew(&ctx, &fence).await.unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let more = tx.team_sweep(&cipher, &facts()).await.unwrap();
            let committed = tx.commit().await.unwrap();
            let (count, tail): (i64, bool) = sqlx::query_as(
                "SELECT count(*) FILTER (WHERE id NOT IN ('r1','r14') AND next_check>14),
                        bool_or(id='r14' AND next_check>14) FROM app.cli_team_runs",
            )
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(count - deferred <= 3, "busy run budget exceeded");
            if pass == 0 {
                assert_eq!(committed.effects.len(), 1);
                assert!(count > 0);
            }
            deferred = count;
            if tail {
                assert_eq!(committed.effects.len(), 1);
                break;
            }
            assert!(more, "a due tail must get an immediate follow-up");
        }
        assert_eq!(deferred, 12);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM app.outbox")
                .fetch_one(&db.admin)
                .await
                .unwrap(),
            2
        );
        blocker.rollback().await.unwrap();

        // Advance only the deferred runs' clocks. Their messages and the
        // skipped receipt must still be available after the locks go away.
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.cli_team_runs SET next_check=0 WHERE id NOT IN ('r1','r14')",
        )
        .await;
        for _ in 0..3 {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.team_sweep(&cipher, &facts()).await.unwrap();
            assert_eq!(tx.commit().await.unwrap().effects.len(), 4);
        }
        let state: (i64, i64, String) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM app.outbox),
                    (SELECT count(*) FROM app.cli_team_runs WHERE limit_hit IS NOT NULL),
                    (SELECT status FROM app.cli_team_call_receipts WHERE request_id='locked')",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(state, (14, 0, "unknown".into()));
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn sweep_rolls_back_only_the_damaged_runs_and_keeps_later_work() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        seed_sweep(&mut tx, 5).await;
        // Each run stages one lookup before r2 and r3 hit bad ciphertext.
        sqlx::query("INSERT INTO app.cli_team_mail(wid,id,run_id,seq,sender,recipient,type,subject,body,status,created_at)
            SELECT wid,'mail-'||id,id,1,'nex','lead','notice','fixture','','queued',1 FROM app.cli_team_runs
            UNION ALL SELECT wid,'bad-'||id,id,2,'nex','lead','notice','fixture','broken','pending',1
            FROM app.cli_team_runs WHERE id IN ('r2','r3')")
            .execute(tx.connection()).await.unwrap();
        tx.commit().await.unwrap();
        let mut blocker = db.admin.begin().await.unwrap();
        sqlx::query("SELECT run_id FROM app.cli_team_notifications WHERE run_id='r3' FOR UPDATE")
            .fetch_one(&mut *blocker)
            .await
            .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let now = tx.team_time().await.unwrap();
        assert!(tx.team_sweep(&cipher, &facts()).await.unwrap());
        let first = tx.commit().await.unwrap();
        assert_eq!(first.effects.len(), 2);
        blocker.rollback().await.unwrap();
        let state: Vec<(String, bool, bool)> = sqlx::query_as(
            "SELECT id,limit_hit IS NOT NULL,next_check>=$1 FROM app.cli_team_runs
             WHERE id IN ('r2','r3') ORDER BY id",
        )
        .bind(now + 30000)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            state,
            [("r2".into(), true, true), ("r3".into(), false, true)]
        );

        // Retry the same damaged run ahead of the last healthy one.
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.cli_team_runs SET next_check=0 WHERE id='r2'",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.team_sweep(&cipher, &facts()).await.unwrap();
        assert_eq!(tx.commit().await.unwrap().effects.len(), 1);
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT run_id FROM app.cli_team_effects JOIN app.outbox USING(wid,effect_key) ORDER BY run_id",
        ).fetch_all(&db.admin).await.unwrap();
        assert_eq!(rows, ["r1", "r4", "r5"]);
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn sweep_leaves_a_short_page_due_when_the_write_budget_is_spent() {
    isolated(|db| async move {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        seed_sweep(&mut tx, 1).await;
        sqlx::query("SELECT pg_sleep(0.85)")
            .execute(tx.connection())
            .await
            .unwrap();
        assert!(tx.batch_full());
        assert!(tx.team_sweep(&cipher, &facts()).await.unwrap());
        tx.commit().await.unwrap();
        let due = || {
            sqlx::query_scalar::<_, i64>("SELECT next_check FROM app.cli_team_runs")
                .fetch_one(&db.admin)
        };
        assert_eq!(due().await.unwrap(), 1);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(!tx.team_sweep(&cipher, &facts()).await.unwrap());
        tx.commit().await.unwrap();
        assert!(due().await.unwrap() > 1);
    })
    .await;
}

#[tokio::test]
async fn offline_mail_keeps_the_same_key_until_read_or_delivered() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let facts = facts();
        let first = tx
            .team_call(&start("first"), &facts, &cipher)
            .await
            .unwrap();
        let run = s(&first["data"], "runId");
        let launch = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        tx.team_settle(
            &cipher,
            launch,
            &json!({"ok":true,"sessionKey":"dev:pi:worker"}),
        )
        .await
        .unwrap();
        let mut request = V::Null;
        for i in 0..7 {
            let mail = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
            assert_eq!(mail.operation["type"], "task");
            if i == 0 {
                request = mail.operation["id"].clone();
            }
            assert_eq!(mail.operation["id"], request);
            tx.team_settle(
                &cipher,
                mail,
                &json!({"ok":false,"notExecuted":true,"retryable":true,"code":if i==0 {"paused"} else {"busy"}}),
            )
            .await
            .unwrap();
            assert!(
                tx.team_claim(&cipher, false, false)
                    .await
                    .unwrap()
                    .is_none()
            );
            tx.team_device_ready("dev").await.unwrap();
        }
        let mut worker = facts.clone();
        worker.key = "dev:pi:worker".into();
        let mut task = start("read");
        task.command = "task".into();
        task.r#ref = Some("pi:worker".into());
        task.args = json!({});
        assert_eq!(
            tx.team_call(&task, &worker, &cipher).await.unwrap()["ok"],
            true
        );
        assert!(
            tx.team_claim(&cipher, false, false)
                .await
                .unwrap()
                .is_none()
        );
        tx.team_notice(&cipher, run, "report", 1).await.unwrap();
        let report = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        tx.team_settle(&cipher,report,&json!({"ok":false,"notExecuted":true,"retryable":true,"code":"device_offline","waitOnline":true})).await.unwrap();
        let mut inbox = start("check");
        inbox.command = "inbox".into();
        inbox.args = json!({});
        assert_eq!(
            tx.team_call(&inbox, &facts, &cipher).await.unwrap()["data"]["messages"][0]["body"],
            "report"
        );
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn imported_mail_requires_definite_pre_dispatch_evidence() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let first = tx
            .team_call(&start("first"), &facts(), &cipher)
            .await
            .unwrap();
        let run = s(&first["data"], "runId");
        for (id, reason, proof) in [
            ("busy", "busy", false),
            ("lost", "denied", true),
            ("denied", "denied", false),
            ("steer", "busy", true),
            ("unknown", "uncertain", false),
        ] {
            sqlx::query("INSERT INTO app.cli_team_mail(wid,id,run_id,seq,sender,recipient,type,subject,body,payload_json,status,hold_reason,delivery_request_id,created_at)
                SELECT app.current_wid(),$1,$2,count(*)+1,'nex','lead','notice','title',$3,$4,'held',$5,$6,1 FROM app.cli_team_mail WHERE run_id=$2")
                .bind(id).bind(run).bind(cipher.encrypt("notice").unwrap())
                .bind(json!({"notExecuted":proof,"errorCode":"device_offline"}).to_string()).bind(reason)
                .bind(if id=="steer" {"team-steer:x"} else {"team-mail:x"}).execute(tx.connection()).await.unwrap();
        }
        tx.team_restore_mail(run, None).await.unwrap();
        let pending:Vec<String>=sqlx::query_scalar("SELECT id FROM app.cli_team_mail WHERE status='pending' AND delivery_request_id IS NULL ORDER BY id")
            .fetch_all(tx.connection()).await.unwrap();
        assert_eq!(pending, ["busy", "lost"]);
    }
    isolated(scenario).await
}
#[tokio::test]
async fn review_replacement_waits_for_sync_and_rebinds_dependencies_before_cancellation() {
    async fn check(db: Database, action: &'static str) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut facts = facts();
        let mut opening = start("review");
        opening.args["review"] = "pi".into();
        let first = tx.team_call(&opening, &facts, &cipher).await.unwrap();
        let run = s(&first["data"], "runId");
        let owner = tx.team_worker(run, "pi-1").await.unwrap();
        let worker = s(&owner, "id");
        let old = tx.team_worker(run, "pi-2").await.unwrap();
        let mut waiting = start("waiting");
        waiting.args["after"] = json!(["pi-2"]);
        waiting.args["in"] = "pi-2".into();
        let wait = tx.team_call(&waiting, &facts, &cipher).await.unwrap();
        assert_eq!(wait["data"]["status"], "waiting");
        sqlx::query("UPDATE app.cli_team_workers SET status='active',session_key='dev:pi:'||name WHERE name IN ('pi-1','pi-2')")
            .execute(tx.connection()).await.unwrap();
        sqlx::query("UPDATE app.cli_team_reviews SET phase='reviewing',action=$1")
            .bind(action)
            .execute(tx.connection())
            .await
            .unwrap();
        let gate = tx.team_gate(worker).await.unwrap();
        facts.devices[0]["syncing"] = true.into();
        tx.team_advance(&cipher, &facts, &gate, 200).await.unwrap();
        assert_eq!(tx.team_gate(worker).await.unwrap()["reviewer"], old["id"]);
        facts.devices[0]["syncing"] = false.into();
        tx.team_advance(&cipher, &facts, &gate, 201).await.unwrap();
        let fresh = tx.team_gate(worker).await.unwrap();
        assert_ne!(fresh["reviewer"], old["id"]);
        assert_eq!(fresh["action"], action);
        let new = tx.team_member(s(&fresh, "reviewer")).await.unwrap();
        let dependent = tx.team_worker(run, "pi-3").await.unwrap();
        let task = tx.team_task(s(&dependent, "id")).await.unwrap();
        assert_eq!(parse(&task, "after_json"), json!([new["name"]]));
        assert_eq!(parse(&task, "launch_json")["inTarget"], new["name"]);
        assert_eq!(
            tx.team_stop(&cipher, run, "pi-2", "用户停止", true, 202)
                .await
                .unwrap()["ok"],
            false
        );
        tx.team_stop(&cipher, run, s(&new, "name"), "用户停止", true, 203)
            .await
            .unwrap();
        assert_eq!(tx.team_gate(worker).await.unwrap()["phase"], "cancelled");
        assert_eq!(tx.team_member(worker).await.unwrap()["status"], "stopped");
        assert_eq!(
            tx.team_member(s(&new, "id")).await.unwrap()["status"],
            "stopped"
        );
    }
    for action in ["review", "recheck"] {
        isolated(move |db| check(db, action)).await;
    }
}

#[tokio::test]
async fn baseline_refreshes_pending_card_and_weak_accept_requires_a_second_check() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut opening = start("baseline");
        opening.args["review"] = "pi".into();
        let mut facts = facts();
        let first = tx.team_call(&opening, &facts, &cipher).await.unwrap();
        let run = s(&first["data"], "runId");
        let launch = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        let session = "dev:pi:worker";
        tx.team_settle(&cipher, launch, &json!({"ok":true,"sessionKey":session}))
            .await
            .unwrap();
        facts.sessions.insert(
            session.into(),
            json!({"online":true,"state":"idle","cwd":"/tree"}),
        );
        let author = tx.team_worker(run, "pi-1").await.unwrap();
        let worker = s(&author, "id");
        let gate = tx.team_gate(worker).await.unwrap();
        let version = json!({"cwd":"/tree","head":"h","fingerprint":"weak"});
        let token = json!({"key":session,"cwd":author["cwd"],"base":author["base_ref"],"runId":run,
            "phase":gate["phase"],"action":gate["action"],"reviewer":gate["reviewer"],"round":gate["round"],
            "inputs":gate["implementer_inputs"],"updated":gate["updated_at"]});
        facts.probes.insert(
            worker.into(),
            json!({"token":token,"version":version,"strong":false}),
        );
        let now = tx.team_time().await.unwrap();
        tx.team_advance(&cipher, &facts, &gate, now).await.unwrap();
        let mail = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        assert_eq!(mail.operation["payload"]["cwd"], "/tree");
        assert_eq!(mail.operation["card"]["baseRef"], "h");
        tx.team_settle(&cipher, mail, &json!({"ok":true}))
            .await
            .unwrap();
        sqlx::query("UPDATE app.cli_team_reviews SET phase='needs_decision',decision_id='token',decision_kind='error',
            implementer_inputs=1,version_json=$1,decision_reason=$2")
            .bind(version.to_string()).bind(cipher.encrypt("decision").unwrap()).execute(tx.connection()).await.unwrap();
        let gate = tx.team_gate(worker).await.unwrap();
        let mid = tx.team_decision_notice(&cipher, &gate, now).await.unwrap();
        let token = &mut facts.probes.get_mut(worker).unwrap()["token"];
        *token = json!({"key":session,"cwd":"/tree","base":"h","runId":run,"phase":gate["phase"],
            "reviewer":gate["reviewer"],"round":gate["round"],"inputs":1,"updated":gate["updated_at"],"decision":"token"});
        let mut decide = start("accept-first");
        decide.command = "decide".into();
        decide.args = json!({"worker":"pi-1","decision":"accept","assignmentId":"token"});
        assert_eq!(
            tx.team_call(&decide, &facts, &cipher).await.unwrap()["ok"],
            false
        );
        decide.request_id = Some("accept-second".into());
        decide.call_id = "accept-second".into();
        assert_eq!(
            tx.team_call(&decide, &facts, &cipher).await.unwrap()["ok"],
            true
        );
        let payload: V =
            sqlx::query_scalar("SELECT payload_json::jsonb FROM app.cli_team_mail WHERE id=$1")
                .bind(mid)
                .fetch_one(tx.connection())
                .await
                .unwrap();
        assert!(payload["decidedAt"].is_number());
    }
    isolated(scenario).await
}

#[tokio::test]
async fn retry_preserves_shared_directory_and_never_falls_back_to_names() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut facts = facts();
        facts.devices[0]["accountApi"] = true.into();
        facts.devices[0]["accounts"] =
            json!([{"id":"paid","name":"work","engine":"pi","team":true}]);
        let first = tx.team_call(&start("root"), &facts, &cipher).await.unwrap();
        let run = s(&first["data"], "runId");
        let launch = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        tx.team_settle(
            &cipher,
            launch,
            &json!({"ok":true,"sessionKey":"dev:pi:one","cwd":"/shared"}),
        )
        .await
        .unwrap();
        let mut second = start("second");
        second.args["in"] = "pi-1".into();
        second.args["account"] = "paid".into();
        let original = tx.team_call(&second, &facts, &cipher).await.unwrap();
        assert_eq!(original["data"]["worker"], "pi-2");
        let launch = tx
            .team_claim_call(&cipher, &second, false)
            .await
            .unwrap()
            .unwrap();
        tx.team_settle(&cipher, launch, &json!({"ok":false,"notExecuted":true}))
            .await
            .unwrap();
        let r = tx.team_run(&facts.key).await.unwrap();
        let input = json!({"requestId":"retry"});
        let now = tx.team_time().await.unwrap();
        let mut stale = facts.clone();
        stale.devices[0]["id"] = "different".into();
        stale.devices[0]["name"] = "dev".into();
        assert!(
            tx.team_retry(&cipher, &stale, &r, "pi-2", &input, now)
                .await
                .is_err()
        );
        stale = facts.clone();
        stale.devices[0]["accounts"][0]["id"] = "different".into();
        stale.devices[0]["accounts"][0]["name"] = "paid".into();
        assert!(
            tx.team_retry(&cipher, &stale, &r, "pi-2", &input, now)
                .await
                .is_err()
        );
        tx.team_retry(&cipher, &facts, &r, "pi-2", &input, now)
            .await
            .unwrap();
        let w = tx.team_worker(run, "pi-3").await.unwrap();
        let args = parse(&tx.team_task(s(&w, "id")).await.unwrap(), "launch_json");
        assert_eq!(args["inTarget"], "pi-1");
        assert_eq!(args["cwd"], "/shared");
        assert_eq!(args["accountId"], "paid");
    }
    isolated(scenario).await
}

#[tokio::test]
async fn repeated_confirmation_is_idempotent_and_sweep_keeps_live_work_and_unknown_receipts() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let facts = facts();
        let first = tx.team_call(&start("root"), &facts, &cipher).await.unwrap();
        let run = s(&first["data"], "runId");
        let launch = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        let reply = json!({"ok":true,"sessionKey":"dev:pi:one"});
        tx.commit().await.unwrap();
        let record = launch.registration(&cipher, &reply);
        store.register_result(&ctx, &fence, &record).await.unwrap();
        let cursor = store.read(&ctx).await.unwrap().cursor().await.unwrap();
        // A lost commit acknowledgement must replay the same result without
        // a second event, even if the JSON keys have been reordered.
        let reordered = json!({"sessionKey":"dev:pi:one","ok":true});
        store
            .register_result(&ctx, &fence, &launch.registration(&cipher, &reordered))
            .await
            .unwrap();
        let different = json!({"ok":true,"sessionKey":"dev:pi:other"});
        assert_eq!(
            store
                .register_result(&ctx, &fence, &launch.registration(&cipher, &different))
                .await,
            Err(CoreError::Conflict)
        );
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(tx.cursor().await.unwrap(), cursor);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM app.cli_team_mail WHERE type='task'"
            )
            .fetch_one(tx.connection())
            .await
            .unwrap(),
            1
        );
        sqlx::query("UPDATE app.cli_team_runs SET updated_at=1,next_check=0 WHERE id=$1")
            .bind(run)
            .execute(tx.connection())
            .await
            .unwrap();
        sqlx::query("INSERT INTO app.cli_team_call_receipts(wid,caller_key,command,request_id,status,created_at,updated_at)
            VALUES(app.current_wid(),'old','send','a','done',1,1),(app.current_wid(),'old','send','b','unknown',1,1)")
            .execute(tx.connection()).await.unwrap();
        tx.team_sweep(&cipher, &facts).await.unwrap();
        assert_eq!(tx.team_run(&facts.key).await.unwrap()["status"], "active");
        assert!(tx.team_cache("old", "send", "a").await.unwrap().is_null());
        assert_eq!(
            tx.team_cache("old", "send", "b").await.unwrap()["status"],
            "unknown"
        );
    }
    isolated(scenario).await
}

#[tokio::test]
async fn busy_registration_never_claims_again_and_exhaustion_leaves_sending() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let first = tx
            .team_call(&start("busy"), &facts(), &cipher)
            .await
            .unwrap();
        let run = s(&first["data"], "runId");
        let launch = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let reply = json!({"ok":true,"sessionKey":"dev:pi:one"});
        let record = launch.registration(&cipher, &reply);
        // Contend on a business row after finish() has run. Each failed
        // registration must roll back that tentative outbox transition too.
        let mut blocker = db.admin.begin().await.unwrap();
        sqlx::query("SELECT id FROM app.cli_team_workers WHERE wid=$1 AND run_id=$2 FOR UPDATE")
            .bind(db.wid)
            .bind(run)
            .fetch_one(&mut *blocker)
            .await
            .unwrap();
        assert_eq!(
            store.register_result(&ctx, &fence, &record).await,
            Err(CoreError::UnknownEffect)
        );
        blocker.rollback().await.unwrap();
        let counts: (String, i32, i64) = sqlx::query_as(
            "SELECT state,attempts,(SELECT count(*) FROM app.cli_team_mail)
            FROM app.outbox WHERE kind=$1",
        )
        .bind(TOPIC)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(counts, ("sending".into(), 1, 0));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM app.cli_team_result_receipts")
                .fetch_one(&db.admin)
                .await
                .unwrap(),
            0
        );
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(
            tx.team_claim(&cipher, false, false)
                .await
                .unwrap()
                .is_none()
        );
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn deferred_and_unknown_replays_do_not_replace_another_attempt_or_block_late_evidence() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.team_call(&start("deferred"), &facts(), &cipher)
            .await
            .unwrap();
        let launch = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        tx.team_settle(
            &cipher,
            launch,
            &json!({"ok":true,"sessionKey":"dev:pi:one"}),
        )
        .await
        .unwrap();
        let first = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let offline =
            json!({"ok":false,"notExecuted":true,"retryable":true,"code":"device_offline"});
        let deferred = first.registration(&cipher, &offline);
        for _ in 0..2 {
            store
                .register_result(&ctx, &fence, &deferred)
                .await
                .unwrap();
        }
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.team_device_ready("dev").await.unwrap();
        let second = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            store.register_result(&ctx, &fence, &deferred).await,
            Err(CoreError::StaleFence)
        );
        let unknown = json!({"ok":false,"uncertain":true});
        let record = second.registration(&cipher, &unknown);
        store.register_result(&ctx, &fence, &record).await.unwrap();
        let cursor = store.read(&ctx).await.unwrap().cursor().await.unwrap();
        store.register_result(&ctx, &fence, &record).await.unwrap();
        assert_eq!(
            store.read(&ctx).await.unwrap().cursor().await.unwrap(),
            cursor
        );
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let lookup = tx.team_claim(&cipher, true, false).await.unwrap().unwrap();
        assert!(lookup.lookup());
        tx.commit().await.unwrap();
        let op = &lookup.operation;
        let late = json!({"ok":true,"key":op["sessionKey"],"requestId":op["id"],
            "actor":format!("team:{}:worker",s(op,"runId")),"status":"delivered"});
        let record = lookup.registration(&cipher, &late);
        for _ in 0..2 {
            store.register_result(&ctx, &fence, &record).await.unwrap();
        }
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT status FROM app.cli_team_mail WHERE id=$1")
                .bind(s(op, "mailId"))
                .fetch_one(&db.admin)
                .await
                .unwrap(),
            "delivered"
        );
    }
    isolated(scenario).await
}

#[tokio::test]
async fn pending_review_report_replaces_the_old_decision_or_releases_the_pair_on_failure() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        for outcome in ["succeeded", "failed"] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let mut opening = start("pair");
            opening.args["review"] = "pi".into();
            let mut facts = facts();
            let first = tx.team_call(&opening, &facts, &cipher).await.unwrap();
            let run = s(&first["data"], "runId");
            let launch = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
            let assignment = launch.operation["assignmentId"].clone();
            tx.team_settle(
                &cipher,
                launch,
                &json!({"ok":true,"sessionKey":"dev:pi:one"}),
            )
            .await
            .unwrap();
            let owner = tx.team_worker(run, "pi-1").await.unwrap();
            let worker = s(&owner, "id");
            sqlx::query("UPDATE app.cli_team_reviews SET action=NULL,phase='needs_decision',pending_phase='implementing',
                decision_id='old',decision_kind='error',decision_version_json='{}',decision_reason=$1")
                .bind(cipher.encrypt("review pending").unwrap()).execute(tx.connection()).await.unwrap();
            let gate = tx.team_gate(worker).await.unwrap();
            let old = tx.team_decision_notice(&cipher, &gate, 1).await.unwrap();
            facts.key = "dev:pi:one".into();
            let mut report = start("report");
            report.command = "report".into();
            report.r#ref = Some("pi:one".into());
            report.args = json!({"outcome":outcome,"assignmentId":assignment,"body":"done"});
            let reply = tx.team_call(&report, &facts, &cipher).await.unwrap();
            assert_eq!(reply["ok"], true, "{reply}");
            assert_eq!(
                sqlx::query_scalar::<_, String>("SELECT status FROM app.cli_team_mail WHERE id=$1")
                    .bind(old)
                    .fetch_one(tx.connection())
                    .await
                    .unwrap(),
                "read"
            );
            let next = tx.team_gate(worker).await.unwrap();
            if outcome == "failed" {
                assert_eq!(next["phase"], "failed");
                assert_eq!(
                    tx.team_member(s(&gate, "reviewer")).await.unwrap()["status"],
                    "failed"
                );
            } else {
                assert_eq!(next["phase"], "needs_decision");
                assert_ne!(next["decision_id"], "old");
                assert_ne!(next["decision_id"], assignment);
                assert!(next["decision_version_json"].is_null());
                assert!(next["pending_phase"].is_null());
            }
            // Roll back to the same fixture before the other outcome.
            drop(tx);
        }
    }
    isolated(scenario).await
}

#[tokio::test]
async fn review_timeout_releases_both_worker_slots() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut opening = start("timeout");
        opening.args["review"] = "pi".into();
        let facts = facts();
        let first = tx.team_call(&opening, &facts, &cipher).await.unwrap();
        let run = s(&first["data"], "runId");
        let owner = tx.team_worker(run, "pi-1").await.unwrap();
        let mut gate = tx.team_gate(s(&owner, "id")).await.unwrap();
        gate["stalled_at"] = 1.into();
        tx.team_advance(&cipher, &facts, &gate, 600001)
            .await
            .unwrap();
        for member in ["implementer", "reviewer"] {
            assert_eq!(
                tx.team_member(s(&gate, member)).await.unwrap()["status"],
                "failed"
            );
        }
        assert_eq!(
            tx.team_gate(s(&owner, "id")).await.unwrap()["phase"],
            "failed"
        );
    }
    isolated(scenario).await
}

#[tokio::test]
async fn stopping_before_the_first_imported_lookup_keeps_late_start_evidence() {
    async fn scenario(db: Database) {
        let ctx = test_context(db.wid, Principal::Job("teams".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store,&ctx,&fence,&format!("{HEAD}
            INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
              VALUES(app.current_wid(),'r','dev:pi:lead','dev','demo','/src','{{}}','active',1,1);
            INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,cwd,permissions,status,created_at,updated_at)
              VALUES(app.current_wid(),'w','r','pi-1','pi','dev','/src','default','starting',1,1);
            INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,title,spec,status,created_at,updated_at)
              VALUES(app.current_wid(),'t','r','w','demo','synthetic','running',1,1);
            INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,start_op_id,status,created_at,updated_at)
              VALUES(app.current_wid(),'d','t','w','imported','starting',1,1);")).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.team_sweep(&cipher, &facts()).await.unwrap();
        let now = tx.team_time().await.unwrap();
        tx.team_stop(&cipher, "r", "pi-1", "用户停止", true, now)
            .await
            .unwrap();
        let pending: (String,bool,i64) = sqlx::query_as(
            "SELECT state,lookup_only,due_ms FROM app.cli_team_effects JOIN app.outbox USING(wid,effect_key) WHERE operation='start'")
            .fetch_one(tx.connection()).await.unwrap();
        assert_eq!(pending, ("ready".into(), true, i64::MAX));
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(tx.team_receipt_ready("start", "imported").await.unwrap());
        let work = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        assert!(work.lookup());
        assert_eq!(work.operation["id"], "imported");
        tx.team_settle(
            &cipher,
            work,
            &json!({"ok":true,"sourceKey":"imported","deviceId":"dev","sessionKey":"dev:pi:late"}),
        )
        .await
        .unwrap();
        assert_eq!(
            tx.team_worker("r", "pi-1").await.unwrap()["status"],
            "stopped"
        );
        let stop = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        assert_eq!(stop.operation["op"], "stop");
        assert_eq!(stop.operation["sessionKey"], "dev:pi:late");
        assert!(!tx.team_receipt_ready("start", "imported").await.unwrap());
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}
#[tokio::test]
async fn stop_unknown_closes_receipt_releases_worker_and_contains_late_start() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let job = test_context(db.wid, Principal::Job("teams".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let facts = facts();
        let frame = start("unknown");
        let first = tx.team_call(&frame, &facts, &cipher).await.unwrap();
        let run = s(&first["data"], "runId");
        let sending = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        let source = s(&sending.operation, "id").to_owned();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.team_settle(&cipher, sending, &json!({"ok":false,"uncertain":true}))
            .await
            .unwrap();
        let lookup = tx.team_claim(&cipher, true, false).await.unwrap().unwrap();
        let bad =
            json!({"ok":true,"deviceId":"dev","sourceKey":"unrelated","sessionKey":"dev:pi:other"});
        tx.team_settle(&cipher, lookup, &bad).await.unwrap();
        assert_eq!(
            tx.team_worker(run, "pi-1").await.unwrap()["status"],
            "starting"
        );
        let mut stop = start("stop");
        stop.command = "stop".into();
        stop.args = json!({"worker":"pi-1"});
        assert_eq!(
            tx.team_call(&stop, &facts, &cipher).await.unwrap()["ok"],
            true
        );
        assert_eq!(
            tx.team_call(&frame, &facts, &cipher).await.unwrap()["status"],
            "closed"
        );
        let w = tx.team_worker(run, "pi-1").await.unwrap();
        let task = tx.team_task(s(&w, "id")).await.unwrap();
        assert_eq!(task["status"], "cancelled");
        let audit:i64=sqlx::query_scalar("SELECT count(*) FROM app.cli_team_closures WHERE kind='effect' AND prior_state='unknown' AND actor='device:dev'").fetch_one(tx.connection()).await.unwrap();
        assert_eq!(audit, 1);
        assert!(tx.team_claim(&cipher, true, false).await.unwrap().is_none());
        assert_eq!(
            tx.team_call(&start("new"), &facts, &cipher).await.unwrap()["data"]["worker"],
            "pi-2"
        );
        tx.commit().await.unwrap();
        let mut tx = store.write(&job, &fence).await.unwrap();
        assert!(tx.team_receipt_ready("start", &source).await.unwrap());
        let late = tx.team_claim(&cipher, true, false).await.unwrap().unwrap();
        tx.team_settle(
            &cipher,
            late,
            &json!({"ok":true,"sourceKey":source,"deviceId":"dev","sessionKey":"dev:pi:late"}),
        )
        .await
        .unwrap();
        assert_eq!(
            tx.team_worker(run, "pi-1").await.unwrap()["status"],
            "stopped"
        );
        assert_eq!(
            tx.team_worker(run, "pi-2").await.unwrap()["status"],
            "starting"
        );
        let counts:(i64,i64)=sqlx::query_as("SELECT count(*) FILTER(WHERE operation='stop'),count(*) FILTER(WHERE operation='start') FROM app.cli_team_effects").fetch_one(tx.connection()).await.unwrap();
        assert_eq!(counts, (1, 1));
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}
#[tokio::test]
async fn failed_preflight_and_claimed_cancellation_leave_no_seats() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut opening = start("preflight");
        opening.args["review"] = "pi".into();
        let facts = facts();
        let first = tx.team_call(&opening, &facts, &cipher).await.unwrap();
        let run = s(&first["data"], "runId");
        let sending = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        tx.team_settle(
            &cipher,
            sending,
            &json!({"ok":false,"notExecuted":true,"retryable":true,"error":"设备离线"}),
        )
        .await
        .unwrap();
        let occupied: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.cli_team_workers WHERE status IN ('starting','active')",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(occupied, 0);
        let mut other = start("second");
        other.args["title"] = "different".into();
        let next = tx.team_call(&other, &facts, &cipher).await.unwrap();
        assert!(next["data"]["worker"].is_string());
        let claims = tx.claim_due(TOPIC, 10).await.unwrap();
        assert!(!claims.is_empty());
        let now = tx.team_time().await.unwrap();
        tx.team_cancel(&cipher, run, now).await.unwrap();
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        for c in claims {
            assert_eq!(
                read.effect_state(&c.key).await.unwrap(),
                Some(EffectState::Cancelled)
            )
        }
        assert_eq!(
            read.team_result(&other, &facts).await.unwrap().unwrap()["status"],
            "closed"
        );
    }
    isolated(scenario).await
}
#[tokio::test]
async fn receipt_and_mutation_rollback_together_and_offline_absence_cannot_settle() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[3; 32]).unwrap();
        let frame = start("transaction");
        let facts = facts();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.team_call(&frame, &facts, &cipher).await.unwrap();
        drop(tx);
        let mut read = store.read(&ctx).await.unwrap();
        assert!(read.team_result(&frame, &facts).await.unwrap().is_none());
        assert!(read.team_run(&facts.key).await.unwrap().is_null());
        drop(read);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let first = tx.team_call(&frame, &facts, &cipher).await.unwrap();
        let run = s(&first["data"], "runId");
        let command = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        let source = command.operation["id"].clone();
        tx.team_settle(&cipher, command, &json!({"uncertain":true,"ok":false}))
            .await
            .unwrap();
        let lookup = tx.team_claim(&cipher, true, false).await.unwrap().unwrap();
        let mut missing = json!({"sourceKey":source,"deviceId":"dev","ok":false,"notExecuted":true,"online":false});
        tx.team_settle(&cipher, lookup, &missing).await.unwrap();
        assert_eq!(
            tx.team_worker(run, "pi-1").await.unwrap()["status"],
            "starting"
        );
        sqlx::query("UPDATE app.cli_team_effects SET due_ms=0")
            .execute(tx.connection())
            .await
            .unwrap();
        let lookup = tx.team_claim(&cipher, true, false).await.unwrap().unwrap();
        missing["online"] = true.into();
        tx.team_settle(&cipher, lookup, &missing).await.unwrap();
        assert_eq!(
            tx.team_worker(run, "pi-1").await.unwrap()["status"],
            "failed"
        );
        assert_eq!(
            tx.team_call(&frame, &facts, &cipher).await.unwrap()["notExecuted"],
            true
        );
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}
#[tokio::test]
async fn damaged_unsent_envelope_cancels_only_its_assignment() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let facts = facts();
        let broken = start("broken");
        let first = tx.team_call(&broken, &facts, &cipher).await.unwrap();
        let run = s(&first["data"], "runId");
        sqlx::query("UPDATE app.cli_team_effects SET payload='damaged' WHERE operation='start'")
            .execute(tx.connection())
            .await
            .unwrap();
        let mut other = start("other");
        other.args["title"] = "other".into();
        let next = tx.team_call(&other, &facts, &cipher).await.unwrap();
        let mut second = None;
        for _ in 0..2 {
            if let Some(job) = tx.team_claim(&cipher, false, false).await.unwrap() {
                second = Some(job.operation)
            }
        }
        assert_eq!(second.unwrap()["workerName"], next["data"]["worker"]);
        assert_eq!(
            tx.team_worker(run, "pi-1").await.unwrap()["status"],
            "failed"
        );
        assert_eq!(tx.team_run(&facts.key).await.unwrap()["status"], "active");
        assert_eq!(
            tx.team_call(&broken, &facts, &cipher).await.unwrap()["notExecuted"],
            true
        );
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.outbox WHERE state='cancelled' AND kind='cli.team'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(count, 1);
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}
#[tokio::test]
async fn inline_reply_cannot_claim_another_request() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let facts = facts();
        let first = start("one");
        let mut second = start("two");
        second.args["title"] = "second".into();
        tx.team_call(&first, &facts, &cipher).await.unwrap();
        tx.team_call(&second, &facts, &cipher).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut forged = first.clone();
        forged.r#ref = Some("pi:other".into());
        assert!(
            tx.team_claim_call(&cipher, &forged, false)
                .await
                .unwrap()
                .is_none()
        );
        let selected = tx
            .team_claim_call(&cipher, &second, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(selected.operation["workerName"], "pi-2");
        assert!(
            tx.team_claim_call(&cipher, &second, false)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            tx.team_claim_call(&cipher, &first, false)
                .await
                .unwrap()
                .unwrap()
                .operation["workerName"],
            "pi-1"
        );
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[path = "concurrency_tests.rs"]
mod concurrency_tests;

#[tokio::test]
async fn terminal_lead_has_one_outstanding_pointer_per_unread_batch() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, session_tests::SEED).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[4; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut live = facts();
        live.sessions.insert(
            live.key.clone(),
            json!({"sendVia":"terminal","online":true,"engine":"pi"}),
        );
        let report = |body: &str| json!({"sender":"worker:w","recipient":"lead","type":"report","subject":"task","body":body});
        let sent = json!({"ok":true,"status":"sent"});
        let first = tx
            .team_mail(&cipher, "r", report("first"), 1)
            .await
            .unwrap();
        let job = tx
            .team_claim_background(&cipher, false, false, &live)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.operation["mailId"], first);
        tx.team_settle(&cipher, &job, &sent).await.unwrap();
        let second = tx
            .team_mail(&cipher, "r", report("second"), 2)
            .await
            .unwrap();
        assert!(
            tx.team_claim_background(&cipher, false, false, &live)
                .await
                .unwrap()
                .is_none()
        );

        let mut inbox = start("read-all");
        inbox.command = "inbox".into();
        inbox.args = json!({});
        let read = tx.team_call(&inbox, &live, &cipher).await.unwrap();
        assert_eq!(read["data"]["messages"][0]["id"], first);
        assert_eq!(read["data"]["messages"][1]["id"], second);

        // A still-unread direct card must not suppress a terminal wakeup,
        // and a wakeup must not suppress a later direct card.
        for (seq, via) in [(3, "rpc"), (4, "terminal"), (5, "rpc")] {
            live.sessions.get_mut(&live.key).unwrap()["sendVia"] = via.into();
            let id = tx.team_mail(&cipher, "r", report(via), seq).await.unwrap();
            let next = tx
                .team_claim_background(&cipher, false, false, &live)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(next.operation["mailId"], id);
            tx.team_settle(&cipher, &next, &sent).await.unwrap();
        }
    }
    isolated(scenario).await;
}
