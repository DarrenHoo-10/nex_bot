//! PostgreSQL integration tests covering all 10 required A2A Phase 1 test groups
//! from t4b-core-design.md.
use super::*;
use core_wire::public::CliErrorCode;

const HEAD: &str =
    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());";

fn base_facts() -> Snapshot {
    Snapshot {
        device: "dev".into(),
        key: "dev:pi:lead".into(),
        cwd: "/repo".into(),
        current_link: true,
        active: true,
        synced: true,
        managed: true,
        devices: vec![json!({
            "id": "dev",
            "name": "Mac",
            "platform": "darwin",
            "online": true,
            "syncing": false,
            "sessionsSynced": true,
            "engines": ["agy", "codex", "claude", "pi"]
        })],
        ..Default::default()
    }
}

fn lead_call(id: &str, command: &str, args: V) -> TeamCall {
    TeamCall {
        kind: "cli.team.call".into(),
        call_id: id.into(),
        request_id: Some(id.into()),
        r#ref: Some("pi:lead".into()),
        native: false,
        command: command.into(),
        args,
    }
}

fn worker_call(worker_ref: &str, id: &str, command: &str, args: V) -> TeamCall {
    TeamCall {
        kind: "cli.team.call".into(),
        call_id: id.into(),
        request_id: Some(id.into()),
        r#ref: Some(worker_ref.into()),
        native: false,
        command: command.into(),
        args,
    }
}

fn worker_facts(base: &Snapshot, worker_ref: &str) -> Snapshot {
    Snapshot {
        key: format!("dev:{worker_ref}"),
        ..base.clone()
    }
}

async fn seed_session_row(tx: &mut PgWrite, key: &str, engine: &str, native: &str, state: &str) {
    sqlx::query(
        "INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,hidden,first_seen_at,updated_at)
         VALUES(app.current_wid(),$1,'dev',$2,$3,'/cfg','/repo','worker',$4,1,0,1,1)
         ON CONFLICT(wid,key) DO UPDATE SET state=$4",
    )
    .bind(key)
    .bind(engine)
    .bind(native)
    .bind(state)
    .execute(tx.connection())
    .await
    .unwrap();
}

async fn claim_and_settle_all(
    tx: &mut PgWrite,
    cipher: &WorkspaceCipher,
    mut handler: impl FnMut(&V) -> V,
) -> Vec<V> {
    let mut ops = Vec::new();
    for _ in 0..32 {
        match tx.team_claim(cipher, false, false).await.unwrap() {
            Some(job) => {
                let op = job.operation.clone();
                let reply = handler(&op);
                tx.team_settle(cipher, job, &reply).await.unwrap();
                ops.push(op);
            }
            None => {
                let ready: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM app.outbox o JOIN app.cli_team_effects e USING(wid,effect_key)
                     WHERE o.wid=app.current_wid() AND o.kind='cli.team' AND o.state='ready' AND e.due_ms<=floor(extract(epoch FROM clock_timestamp())*1000)::bigint",
                )
                .fetch_one(tx.connection())
                .await
                .unwrap();
                if ready == 0 {
                    break;
                }
            }
        }
    }
    ops
}

async fn make_run_due(tx: &mut PgWrite, run: &str) {
    sqlx::query("UPDATE app.cli_team_runs SET next_check=0 WHERE wid=app.current_wid() AND id=$1")
        .bind(run)
        .execute(tx.connection())
        .await
        .unwrap();
}

async fn seed_bot_dispatch(tx: &mut PgWrite, run: &str) -> String {
    let now = tx.team_time().await.unwrap();
    sqlx::query(
        "INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active') ON CONFLICT DO NOTHING",
    )
    .execute(tx.connection())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'bot-1','local-owner','active') ON CONFLICT DO NOTHING",
    )
    .execute(tx.connection())
    .await
    .unwrap();
    let did = "disp-1".to_owned();
    sqlx::query(
        "INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,conversation_id,session_key,title,status,sent_at,rework_count,team_runs_json,created_at,updated_at)
         VALUES(app.current_wid(),$1,'bot-1','conv-1','dev:pi:lead','协作任务','running',$2,0,$3,$2,$2)",
    )
    .bind(&did)
    .bind(now)
    .bind(json!([{"id": run, "round": 0}]).to_string())
    .execute(tx.connection())
    .await
    .unwrap();
    did
}

// ============================================================================
// Case 1: Quota exhausted -> card has stop reason & reset time (Asia/Shanghai),
// no nudge, review gate needs_decision, lead receives notice starting with reason,
// plus network retry fails preserving network reason (never overwritten by no_report).
// ============================================================================
#[tokio::test]
async fn case_01_quota_stop_card_no_nudge_needs_decision_lead_notice_and_network_retry() {
    async fn scenario(db: Database) {
        let dev_ctx = context(db.wid).await;
        let owner_ctx = test_context(db.wid, Principal::User("local-owner".into())).await;
        let store = db.store().await;
        let fence = dev_ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &dev_ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[11; 32]).unwrap();
        let mut facts = base_facts();

        let mut tx = store.write(&dev_ctx, &fence).await.unwrap();
        let start_call = lead_call(
            "c1-start",
            "start",
            json!({
                "agent": "agy",
                "title": "实现接口",
                "body": "完成 A2A 后端",
                "runTitle": "A2A 协作",
                "review": "codex",
                "reviewRounds": 3
            }),
        );
        let started = tx.team_call(&start_call, &facts, &cipher).await.unwrap();
        let run = s(&started["data"], "runId").to_owned();
        let _did = seed_bot_dispatch(&mut tx, &run).await;
        let worker_key = "dev:agy:w1";
        let ops = claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": worker_key, "cwd": "/repo", "baseRef": "abc1234"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        assert!(ops.iter().any(|o| o["op"] == "start"));
        // Clear baseline action so worker is actively implementing.
        sqlx::query(
            "UPDATE app.cli_team_reviews SET action=NULL WHERE wid=app.current_wid() AND run_id=$1",
        )
        .bind(&run)
        .execute(tx.connection())
        .await
        .unwrap();
        seed_session_row(&mut tx, worker_key, "agy", "w1", "idle").await;
        let now = tx.team_time().await.unwrap();
        // Record durable turn end in D25 first, as socket reader does before team_turn.
        let turn_ev = json!({
            "turn": 1,
            "endedAt": now,
            "reason": "error",
            "error": "RESOURCE_EXHAUSTED: Individual quota reached. Resets in 3h55m19s."
        });
        assert!(tx.cli_accept_end(worker_key, &turn_ev).await.unwrap());
        tx.team_turn(&cipher, worker_key, &turn_ev).await.unwrap();

        // 1) Gate must be needs_decision (NOT failed/cancelled), reviewer still intact.
        let w = tx.team_worker(&run, "agy-1").await.unwrap();
        assert_eq!(w["status"], "failed");
        assert_eq!(w["stop_json"]["kind"], "quota");
        let stop_text = s(&w["stop_json"], "text").to_owned();
        assert!(stop_text.starts_with("额度用完，约 "));
        assert!(stop_text.ends_with(" 恢复"));
        let resets_at = w["stop_json"]["resetsAt"].as_i64().unwrap();
        let expected_clock = core_domain::domains::teams::stop::format_reset_clock(resets_at).unwrap();
        assert_eq!(stop_text, format!("额度用完，约 {expected_clock} 恢复"));

        let gate = tx.team_gate(s(&w, "id")).await.unwrap();
        assert_eq!(gate["phase"], "needs_decision");
        assert_eq!(gate["pending_phase"], "implementing");

        // 2) No nudge scheduled or sent even after advancing time and sweeping.
        let nudge_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.cli_team_mail WHERE wid=app.current_wid() AND run_id=$1 AND payload_json::jsonb->>'cardKind'='nudge'",
        )
        .bind(&run)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(nudge_count, 0);

        // 3) Lead receives escalation mail whose VERY FIRST sentence states the stop reason.
        let lead_body_enc: String = sqlx::query_scalar(
            "SELECT body FROM app.cli_team_mail WHERE wid=app.current_wid() AND run_id=$1 AND recipient='lead' AND type='escalation' ORDER BY seq DESC LIMIT 1",
        )
        .bind(&run)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        let lead_body = cipher.decrypt(&lead_body_enc).unwrap().to_string();
        assert!(
            lead_body.starts_with(&format!("agy-1 停下：{stop_text}。未提交的改动还在。")),
            "lead notice must start with stop reason, got: {lead_body}"
        );
        tx.commit().await.unwrap();

        // 4) Card (relay.rs), panel (team_view), and nex status show the EXACT same text.
        facts.sessions.insert(
            worker_key.into(),
            json!({"online": true, "synced": true, "state": "idle", "turn": 1}),
        );
        let mut read = store.read(&owner_ctx).await.unwrap();
        let cards = read
            .team_panel(&cipher, &facts, "/api/bots/collaborations", &json!({}))
            .await
            .unwrap();
        let card_member = cards["collaborations"][0]["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == "agy-1")
            .unwrap();
        assert_eq!(card_member["stop"]["kind"], "quota");
        assert_eq!(card_member["stop"]["text"], stop_text);
        assert_eq!(card_member["stop"]["resetsAt"], resets_at);

        let panel = read
            .team_panel(&cipher, &facts, "/api/cli-agents/teams", &json!({}))
            .await
            .unwrap();
        let panel_worker = panel["runs"][0]["workers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == "agy-1")
            .unwrap();
        assert_eq!(panel_worker["stop"]["text"], stop_text);
        drop(read);

        let mut dev_read = store.read(&dev_ctx).await.unwrap();
        let status = dev_read
            .team_read(
                &lead_call("c1-status", "status", json!({})),
                &facts,
                &cipher,
                fence.owner_boot(),
            )
            .await
            .unwrap();
        assert!(
            s(&status, "text").contains(&stop_text),
            "nex status must include stop reason: {}",
            s(&status, "text")
        );
        drop(dev_read);

        // 5) Network transient error: nudges/retries once, and on final silence retains `network` (not `no_report`).
        let mut tx = store.write(&dev_ctx, &fence).await.unwrap();
        let net_start = lead_call(
            "c1-net-start",
            "start",
            json!({"agent": "pi", "title": "辅助任务", "body": "网络重试测试"}),
        );
        tx.team_call(&net_start, &facts, &cipher).await.unwrap();
        let net_key = "dev:pi:net1";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": net_key, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        seed_session_row(&mut tx, net_key, "pi", "net1", "idle").await;
        let t1 = tx.team_time().await.unwrap();
        let net_ev = json!({"turn": 1, "endedAt": t1, "reason": "error", "error": "ECONNRESET connection reset by peer"});
        assert!(tx.cli_accept_end(net_key, &net_ev).await.unwrap());
        tx.team_turn(&cipher, net_key, &net_ev).await.unwrap();
        let net_w = tx.team_worker(&run, "pi-1").await.unwrap();
        assert_eq!(net_w["status"], "active");
        assert_eq!(net_w["stop_json"]["kind"], "network");

        // Trigger first nudge.
        sqlx::query("UPDATE app.cli_team_dispatches SET nudge_due=0 WHERE wid=app.current_wid() AND worker_id=$1")
            .bind(s(&net_w, "id"))
            .execute(tx.connection())
            .await
            .unwrap();
        facts.sessions.insert(
            net_key.into(),
            json!({"online": true, "synced": true, "state": "idle", "turn": 1}),
        );
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        // Second turn ends silently with no error after nudge -> must retain `network`, NOT `no_report`!
        let t2 = t1 + 20_000;
        let end_ev = json!({"turn": 2, "endedAt": t2, "reason": "end"});
        assert!(tx.cli_accept_end(net_key, &end_ev).await.unwrap());
        tx.team_turn(&cipher, net_key, &end_ev).await.unwrap();
        sqlx::query("UPDATE app.cli_team_dispatches SET nudge_due=0 WHERE wid=app.current_wid() AND worker_id=$1")
            .bind(s(&net_w, "id"))
            .execute(tx.connection())
            .await
            .unwrap();
        facts.sessions.get_mut(net_key).unwrap()["turn"] = 2.into();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        let net_final = tx.team_worker(&run, "pi-1").await.unwrap();
        assert_eq!(net_final["status"], "failed");
        assert_eq!(net_final["stop_json"]["kind"], "network");
        assert_eq!(net_final["stop_json"]["text"], "网络连接中断");
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// Case 2: Mid-turn quota error followed by normal end (`reason: "end"`) -> still quota.
// ============================================================================
#[tokio::test]
async fn case_02_mid_turn_quota_error_then_normal_end_still_quota() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[12; 32]).unwrap();
        let facts = base_facts();

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let started = tx
            .team_call(
                &lead_call(
                    "c2-s1",
                    "start",
                    json!({"agent": "agy", "title": "任务A", "body": "写代码", "review": "codex"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&started["data"], "runId").to_owned();
        let key_a = "dev:agy:mid1";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": key_a, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        seed_session_row(&mut tx, key_a, "agy", "mid1", "idle").await;

        // Variant A: device reports reason=="end" carrying mid-turn quota error.
        let now = tx.team_time().await.unwrap();
        let ev_a = json!({
            "turn": 1,
            "endedAt": now,
            "reason": "end",
            "error": "RESOURCE_EXHAUSTED: Individual quota reached. Resets in 1h30m0s."
        });
        assert!(tx.cli_accept_end(key_a, &ev_a).await.unwrap());
        tx.team_turn(&cipher, key_a, &ev_a).await.unwrap();
        let wa = tx.team_worker(&run, "agy-1").await.unwrap();
        assert_eq!(wa["status"], "failed");
        assert_eq!(wa["stop_json"]["kind"], "quota");
        assert!(wa["stop_json"]["resetsAt"].is_i64());
        assert_eq!(tx.team_gate(s(&wa, "id")).await.unwrap()["phase"], "needs_decision");

        // Variant B: attention row captured turn_error while event has reason=="end" without error field.
        tx.team_call(
            &lead_call(
                "c2-s2",
                "start",
                json!({"agent": "agy", "title": "任务B", "body": "写测试"}),
            ),
            &facts,
            &cipher,
        )
        .await
        .unwrap();
        let key_b = "dev:agy:mid2";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": key_b, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        seed_session_row(&mut tx, key_b, "agy", "mid2", "idle").await;
        let end_b = now + 5_000;
        sqlx::query(
            "INSERT INTO app.cli_session_attention(wid,session_key,workspace_id,owner_user_id,phase,phase_since,turn_ended_at,turn_device_ended_at,turn_reason,turn_error)
             VALUES(app.current_wid(),$1,'personal','local-owner','error',$2,$2,$2,'end','Individual quota reached. Resets in 45m0s.')",
        )
        .bind(key_b)
        .bind(end_b)
        .execute(tx.connection())
        .await
        .unwrap();
        let before_b = tx.team_time().await.unwrap();
        let ev_b = json!({"turn": 1, "endedAt": end_b, "reason": "end"});
        assert!(tx.cli_accept_end(key_b, &ev_b).await.unwrap());
        tx.team_turn(&cipher, key_b, &ev_b).await.unwrap();
        let after_b = tx.team_time().await.unwrap();
        let wb = tx.team_worker(&run, "agy-2").await.unwrap();
        assert_eq!(wb["status"], "failed");
        assert_eq!(wb["stop_json"]["kind"], "quota");
        let resets_b = wb["stop_json"]["resetsAt"].as_i64().unwrap();
        assert!(
            resets_b >= before_b + 45 * 60_000 && resets_b <= after_b + 45 * 60_000,
            "resetsAt {resets_b} not within [{}, {}]",
            before_b + 45 * 60_000,
            after_b + 45 * 60_000
        );
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// Case 3: Old session running -> stop first, NEVER launch before stop confirmation;
// after confirmation launches exactly once. Offline device -> never launches,
// fails after 5 min and allows retry. Core restart resumes cleanly.
// ============================================================================
#[tokio::test]
async fn case_03_stop_before_launch_offline_timeout_retry_and_core_restart() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[13; 32]).unwrap();
        let mut facts = base_facts();

        // --- Part A: Running old session must confirm stopped before launch, then launch once ---
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let started = tx
            .team_call(
                &lead_call(
                    "c3-start",
                    "start",
                    json!({"agent": "agy", "title": "主实现", "body": "实现核心逻辑"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&started["data"], "runId").to_owned();
        let old_key = "dev:agy:run1";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": old_key, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        facts.sessions.insert(
            old_key.into(),
            json!({"online": true, "synced": true, "state": "running", "turn": 1}),
        );

        let handed = tx
            .team_call(
                &lead_call(
                    "c3-ho-1",
                    "handoff",
                    json!({"worker": "agy-1", "to": "codex", "note": "接手继续"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(handed["ok"], true);
        assert_eq!(handed["data"]["worker"], "codex-1");

        // Sweep while still running -> must NOT launch codex-1!
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        let new_w = tx.team_worker(&run, "codex-1").await.unwrap();
        assert!(tx.team_task(s(&new_w, "id")).await.unwrap().is_null());

        // Even if snapshot says stopped WITHOUT stop receipt -> still must NOT launch!
        facts.sessions.get_mut(old_key).unwrap()["state"] = "stopped".into();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        assert!(tx.team_task(s(&new_w, "id")).await.unwrap().is_null());

        // Now settle the staged stop effect (must have force=true!).
        let stop_job = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        assert_eq!(stop_job.operation["op"], "stop");
        assert_eq!(stop_job.operation["force"], true);
        assert_eq!(stop_job.operation["handoffId"], "c3-ho-1");
        tx.team_settle(&cipher, stop_job, &json!({"ok": true, "stopped": true}))
            .await
            .unwrap();

        // If snapshot says still running (or unsynced / session missing), STILL must NOT launch,
        // and returning to running re-stages a new handoff-stop (after >= 2s interval) that must be settled before launch.
        let past_stop = tx.team_time().await.unwrap() - 2_500;
        sqlx::query(
            "UPDATE app.cli_team_handoffs SET last_stop_at=$1 WHERE wid=app.current_wid() AND request_id='c3-ho-1'",
        )
        .bind(past_stop)
        .execute(tx.connection())
        .await
        .unwrap();
        facts.sessions.get_mut(old_key).unwrap()["state"] = "running".into();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        assert!(tx.team_task(s(&new_w, "id")).await.unwrap().is_null());
        let restop = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        assert_eq!(restop.operation["id"], "handoff-stop:c3-ho-1:1");
        tx.team_settle(&cipher, restop, &json!({"ok": true, "stopped": true}))
            .await
            .unwrap();

        facts.sessions.get_mut(old_key).unwrap()["state"] = "stopped".into();
        facts.synced = false;
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        assert!(tx.team_task(s(&new_w, "id")).await.unwrap().is_null());
        facts.synced = true;

        // --- Part C: Simulate Core restart right after stop confirmation ---
        tx.commit().await.unwrap();
        assert!(store.release().await.unwrap());
        let store_restarted = db.fresh_store().await;
        let fence2 = ctx.claim(&store_restarted, &call()).await.unwrap();
        let mut tx = store_restarted.write(&ctx, &fence2).await.unwrap();
        tx.recover_effects().await.unwrap();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        // Sweep a second time before start settles: must STILL launch only ONCE!
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();

        let launches: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.cli_team_dispatches WHERE wid=app.current_wid() AND worker_id=$1",
        )
        .bind(s(&new_w, "id"))
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(launches, 1, "must launch replacement exactly once");

        let ops = claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": "dev:codex:new1", "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        assert_eq!(ops.iter().filter(|o| o["op"] == "start").count(), 1);
        let ho_status: String = sqlx::query_scalar(
            "SELECT status FROM app.cli_team_handoffs WHERE wid=app.current_wid() AND request_id='c3-ho-1'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(ho_status, "done");

        // --- Part B: Device offline -> never launches -> 5 min timeout fails & allows retry ---
        let mut offline_facts = base_facts();
        offline_facts.devices[0]["online"] = false.into();
        let ho_off = tx
            .team_call(
                &lead_call(
                    "c3-ho-offline",
                    "handoff",
                    json!({"worker": "codex-1", "to": "claude"}),
                ),
                &offline_facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(ho_off["ok"], true);
        let claude_w = tx.team_worker(&run, "claude-1").await.unwrap();
        // Sweep while offline (< 5 min): does not launch, stays stopping.
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &offline_facts).await.unwrap();
        assert!(tx.team_task(s(&claude_w, "id")).await.unwrap().is_null());

        // Simulate 5 minutes elapsed while still offline -> fails cleanly and allows retry.
        let past = tx.team_time().await.unwrap() - 301_000;
        sqlx::query(
            "UPDATE app.cli_team_handoffs SET created_at=$1 WHERE wid=app.current_wid() AND request_id='c3-ho-offline'",
        )
        .bind(past)
        .execute(tx.connection())
        .await
        .unwrap();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &offline_facts).await.unwrap();

        let (st, fail_msg): (String, Option<String>) = sqlx::query_as(
            "SELECT status, failure FROM app.cli_team_handoffs WHERE wid=app.current_wid() AND request_id='c3-ho-offline'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(st, "failed");
        assert!(fail_msg.unwrap_or_default().contains("离线"));
        assert_eq!(tx.team_worker(&run, "claude-1").await.unwrap()["status"], "stopped");
        let rolled_old = tx.team_worker(&run, "codex-1").await.unwrap();
        assert!(rolled_old["review_replaced_by"].is_null());
        assert_eq!(rolled_old["status"], "failed");
        assert!(rolled_old["stop_json"]["text"].as_str().unwrap_or_default().contains("离线"));
        let run_row = sqlx::query_scalar::<_, V>(
            "SELECT to_jsonb(r) FROM app.cli_team_runs r WHERE wid=app.current_wid() AND id=$1",
        )
        .bind(&run)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        let failed_view = tx.team_view(&run_row, &cipher, &offline_facts, false).await.unwrap();
        let old_view = failed_view["workers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["name"] == "codex-1")
            .unwrap();
        assert_eq!(old_view["canHandoff"], true);
        assert!(old_view["stop"]["text"].as_str().unwrap_or_default().contains("离线"));
        assert!(old_view["handedTo"].is_null());

        // Now device returns online -> retry with new request_id succeeds!
        let mut online_facts = base_facts();
        online_facts.sessions.insert(
            "dev:codex:new1".into(),
            json!({"online": true, "synced": true, "state": "idle", "turn": 1}),
        );
        let retry_res = tx
            .team_call(
                &lead_call(
                    "c3-ho-retry",
                    "handoff",
                    json!({"worker": "codex-1", "to": "claude"}),
                ),
                &online_facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(retry_res["ok"], true);
        assert_eq!(retry_res["data"]["worker"], "claude-2");
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// Case 4: Two review gates in same run -> handoff one leaves the other untouched.
// ============================================================================
#[tokio::test]
async fn case_04_two_review_gates_handoff_one_leaves_other_untouched() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[14; 32]).unwrap();
        let mut facts = base_facts();

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let r1 = tx
            .team_call(
                &lead_call(
                    "c4-a",
                    "start",
                    json!({"agent": "agy", "title": "模块A", "body": "实现A", "review": "pi"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&r1["data"], "runId").to_owned();
        tx.team_call(
            &lead_call(
                "c4-b",
                "start",
                json!({"agent": "agy", "title": "模块B", "body": "实现B", "review": "pi"}),
            ),
            &facts,
            &cipher,
        )
        .await
        .unwrap();
        let mut seq = 0;
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                seq += 1;
                json!({"ok": true, "sessionKey": format!("dev:agy:s{seq}"), "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;

        let imp_a = tx.team_worker(&run, "agy-1").await.unwrap();
        let imp_b = tx.team_worker(&run, "agy-2").await.unwrap();
        let gate_b_before = tx.team_gate(s(&imp_b, "id")).await.unwrap();
        facts.sessions.insert(
            s(&imp_a, "session_key").into(),
            json!({"online": true, "synced": true, "state": "idle", "turn": 1}),
        );

        let handed = tx
            .team_call(
                &lead_call("c4-ho", "handoff", json!({"worker": "agy-1", "to": "codex"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(handed["ok"], true);
        let new_a = tx.team_worker(&run, "codex-1").await.unwrap();
        let gate_a_after = tx.team_gate(s(&new_a, "id")).await.unwrap();
        let gate_b_after = tx.team_gate(s(&imp_b, "id")).await.unwrap();

        assert_eq!(gate_a_after["implementer"], new_a["id"]);
        assert_eq!(
            gate_b_after, gate_b_before,
            "second review gate must remain completely untouched"
        );
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// Case 5: Implementer handoff -> new worker nex report accepted -> review
// continues original round -> passes -> --after downstream launches.
// ============================================================================
#[tokio::test]
async fn case_05_implementer_handoff_report_review_pass_releases_after() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[15; 32]).unwrap();
        let mut facts = base_facts();

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let r1 = tx
            .team_call(
                &lead_call(
                    "c5-imp",
                    "start",
                    json!({
                        "agent": "agy",
                        "title": "核心实现",
                        "body": "原实现任务全文",
                        "review": "pi",
                        "reviewRounds": 3
                    }),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&r1["data"], "runId").to_owned();
        // Queue downstream task depending on agy-1.
        tx.team_call(
            &lead_call(
                "c5-down",
                "start",
                json!({
                    "agent": "claude",
                    "title": "下游集成",
                    "body": "等核心通过后运行",
                    "after": ["agy-1"],
                    "in": "agy-1"
                }),
            ),
            &facts,
            &cipher,
        )
        .await
        .unwrap();
        let old_key = "dev:agy:imp1";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": old_key, "cwd": "/repo", "baseRef": "base001"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        // Simulate Round 1 review failed -> gate is in fixing round 1, then agy-1 hits quota.
        let old_imp = tx.team_worker(&run, "agy-1").await.unwrap();
        let rev = tx.team_worker(&run, "pi-1").await.unwrap();
        sqlx::query(
            "UPDATE app.cli_team_reviews SET phase='fixing',action=NULL,round=1 WHERE wid=app.current_wid() AND implementer=$1",
        )
        .bind(s(&old_imp, "id"))
        .execute(tx.connection())
        .await
        .unwrap();
        // Insert reviewer's fail result so unresolved findings carry over.
        let rev_task_id = id();
        let rev_res = cipher
            .encrypt_json(&json!({
                "outcome": "succeeded",
                "verdict": "fail",
                "brief": "发现 1 个 P1 问题",
                "findings": [{"file": "src/api.rs", "line": 42, "severity": "p1", "issue": "缺少鉴权校验"}]
            }))
            .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,role,title,spec,launch_json,status,result,rounds,created_at,updated_at)
             VALUES(app.current_wid(),$1,$2,$3,'审查','审查','enc','{}','succeeded',$4,1,1,1)",
        )
        .bind(&rev_task_id)
        .bind(&run)
        .bind(s(&rev, "id"))
        .bind(&rev_res)
        .execute(tx.connection())
        .await
        .unwrap();

        seed_session_row(&mut tx, old_key, "agy", "imp1", "idle").await;
        let now = tx.team_time().await.unwrap();
        let q_ev = json!({"turn": 1, "endedAt": now, "reason": "error", "error": "Individual quota reached. Resets in 2h0m0s."});
        assert!(tx.cli_accept_end(old_key, &q_ev).await.unwrap());
        tx.team_turn(&cipher, old_key, &q_ev).await.unwrap();
        assert_eq!(
            tx.team_gate(s(&old_imp, "id")).await.unwrap()["phase"],
            "needs_decision"
        );

        // Handoff implementer agy-1 -> codex-1.
        facts.sessions.insert(
            old_key.into(),
            json!({"online": true, "synced": true, "state": "idle", "turn": 1}),
        );
        let handed = tx
            .team_call(
                &lead_call(
                    "c5-ho",
                    "handoff",
                    json!({"worker": "agy-1", "to": "codex", "note": "修完 P1 直接汇报"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(handed["data"]["worker"], "codex-1");

        // Settle stop effect, confirm stopped, sweep -> team_advance launches codex-1 ONCE.
        claim_and_settle_all(&mut tx, &cipher, |_| json!({"ok": true, "stopped": true})).await;
        facts.sessions.get_mut(old_key).unwrap()["state"] = "stopped".into();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();

        let new_imp_key = "dev:codex:imp2";
        let ops = claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": new_imp_key, "cwd": "/repo", "baseRef": "newer999"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        assert_eq!(ops.iter().filter(|o| o["op"] == "start").count(), 1);

        let new_imp = tx.team_worker(&run, "codex-1").await.unwrap();
        assert_eq!(new_imp["base_ref"], "base001", "base_ref must be preserved from old worker");
        let gate = tx.team_gate(s(&new_imp, "id")).await.unwrap();
        assert_eq!(gate["phase"], "fixing");
        assert_eq!(gate["round"], 1);
        assert_eq!(gate["max_rounds"], 3);
        assert!(gate["action"].is_null());

        // New implementer runs `nex task` and then `nex report`.
        facts.sessions.insert(
            new_imp_key.into(),
            json!({"online": true, "synced": true, "state": "running", "cwd": "/repo"}),
        );
        let task_res = tx
            .team_call(
                &worker_call("codex:imp2", "c5-task", "task", json!({})),
                &worker_facts(&facts, "codex:imp2"),
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(task_res["ok"], true);
        let assign_id = s(&task_res["data"], "assignmentId").to_owned();
        assert!(!assign_id.is_empty());
        assert!(s(&task_res, "text").contains("src/api.rs:42"));

        let rep = tx
            .team_call(
                &worker_call(
                    "codex:imp2",
                    "c5-rep",
                    "report",
                    json!({"outcome": "succeeded", "assignmentId": assign_id, "brief": "已补全鉴权校验", "body": "已修复 src/api.rs:42"}),
                ),
                &worker_facts(&facts, "codex:imp2"),
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(rep["ok"], true, "replacement implementer report must be accepted: {rep}");

        // Gate moves to reviewing Round 2.
        let gate = tx.team_gate(s(&new_imp, "id")).await.unwrap();
        assert_eq!(gate["phase"], "reviewing");
        assert_eq!(gate["round"], 2);
        assert_eq!(gate["action"], "review");

        // Provide git probe for codex-1 -> team_advance launches reviewer pi-1 for Round 2.
        facts.sessions.get_mut(new_imp_key).unwrap()["state"] = "idle".into();
        let token = json!({
            "key": new_imp_key, "cwd": "/repo", "base": "base001", "runId": &run,
            "reviewer": gate["reviewer"], "phase": gate["phase"], "action": gate["action"],
            "round": gate["round"], "inputs": gate["implementer_inputs"],
            "decision": gate["decision_id"], "updated": gate["updated_at"]
        });
        facts.probes.insert(
            s(&new_imp, "id").into(),
            json!({"token": token, "version": {"cwd": "/repo", "base": "base001", "head": "h2", "fingerprint": "fp2"}, "strong": true}),
        );
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();

        let rev_key = "dev:pi:rev1";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": rev_key, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        facts.sessions.insert(
            rev_key.into(),
            json!({"online": true, "synced": true, "state": "running", "cwd": "/repo"}),
        );
        let rev_task = tx
            .team_call(
                &worker_call("pi:rev1", "c5-rev-task", "task", json!({})),
                &worker_facts(&facts, "pi:rev1"),
                &cipher,
            )
            .await
            .unwrap();
        let rev_assign = s(&rev_task["data"], "assignmentId").to_owned();
        let rev_pass = tx
            .team_call(
                &worker_call(
                    "pi:rev1",
                    "c5-rev-pass",
                    "report",
                    json!({"outcome": "succeeded", "verdict": "pass", "assignmentId": rev_assign, "brief": "第 2 轮通过", "body": "审查通过"}),
                ),
                &worker_facts(&facts, "pi:rev1"),
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(rev_pass["ok"], true, "reviewer pass failed: {rev_pass}");
        assert_eq!(tx.team_gate(s(&new_imp, "id")).await.unwrap()["phase"], "accepted");

        // Next sweep must automatically launch the `--after` downstream worker (claude-1)!
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        let down = tx.team_worker(&run, "claude-1").await.unwrap();
        let down_task = tx.team_task(s(&down, "id")).await.unwrap();
        assert_eq!(parse(&down_task, "after_json"), json!(["codex-1"]));
        assert_eq!(parse(&down_task, "launch_json")["inTarget"], "codex-1");
        assert_eq!(down_task["status"], "running", "downstream --after task must launch after acceptance");
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// Case 6: Reviewer handoff -> re-reviews current version (phase=reviewing) -> passes.
// ============================================================================
#[tokio::test]
async fn case_06_reviewer_handoff_rereviews_current_version_and_passes() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[16; 32]).unwrap();
        let mut facts = base_facts();

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let r1 = tx
            .team_call(
                &lead_call(
                    "c6-start",
                    "start",
                    json!({"agent": "agy", "title": "实现支付", "body": "实现支付接口", "review": "pi", "reviewRounds": 3}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&r1["data"], "runId").to_owned();
        let imp_key = "dev:agy:imp1";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": imp_key, "cwd": "/repo", "baseRef": "b001"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        let imp = tx.team_worker(&run, "agy-1").await.unwrap();
        // Implementer completes Round 1 -> moves gate to reviewing round 1.
        sqlx::query("UPDATE app.cli_team_reviews SET action=NULL WHERE wid=app.current_wid() AND implementer=$1")
            .bind(s(&imp, "id"))
            .execute(tx.connection())
            .await
            .unwrap();
        let imp_task = tx.team_task(s(&imp, "id")).await.unwrap();
        tx.team_call(
            &worker_call(
                "agy:imp1",
                "c6-imp-rep",
                "report",
                json!({"outcome": "succeeded", "assignmentId": imp_task["assignment_id"], "brief": "完成", "body": "实现完成"}),
            ),
            &worker_facts(&facts, "agy:imp1"),
            &cipher,
        )
        .await
        .unwrap();

        // Launch initial reviewer pi-1.
        facts.sessions.insert(
            imp_key.into(),
            json!({"online": true, "synced": true, "state": "idle", "cwd": "/repo"}),
        );
        let gate = tx.team_gate(s(&imp, "id")).await.unwrap();
        assert_eq!(gate["phase"], "reviewing");
        assert_eq!(gate["round"], 1);
        let token = json!({
            "key": imp_key, "cwd": "/repo", "base": "b001", "runId": &run,
            "reviewer": gate["reviewer"], "phase": gate["phase"], "action": gate["action"],
            "round": gate["round"], "inputs": gate["implementer_inputs"],
            "decision": gate["decision_id"], "updated": gate["updated_at"]
        });
        facts.probes.insert(
            s(&imp, "id").into(),
            json!({"token": token, "version": {"cwd": "/repo", "base": "b001", "head": "h1", "fingerprint": "fp1"}, "strong": true}),
        );
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        let old_rev_key = "dev:pi:rev1";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": old_rev_key, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;

        // Reviewer pi-1 hits quota -> gate moves to needs_decision (round still 1).
        seed_session_row(&mut tx, old_rev_key, "pi", "rev1", "idle").await;
        let now = tx.team_time().await.unwrap();
        let ev = json!({"turn": 1, "endedAt": now, "reason": "error", "error": "quota exceeded, resets in 1h"});
        assert!(tx.cli_accept_end(old_rev_key, &ev).await.unwrap());
        tx.team_turn(&cipher, old_rev_key, &ev).await.unwrap();
        assert_eq!(tx.team_gate(s(&imp, "id")).await.unwrap()["phase"], "needs_decision");

        // Handoff reviewer pi-1 -> codex-1.
        facts.sessions.insert(
            old_rev_key.into(),
            json!({"online": true, "synced": true, "state": "idle", "turn": 1}),
        );
        let handed = tx
            .team_call(
                &lead_call("c6-ho-rev", "handoff", json!({"worker": "pi-1", "to": "codex"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(handed["data"]["worker"], "codex-1");

        // Confirm old reviewer stopped -> sweep puts gate into phase=reviewing, action=review (round still 1).
        claim_and_settle_all(&mut tx, &cipher, |_| json!({"ok": true, "stopped": true})).await;
        facts.sessions.get_mut(old_rev_key).unwrap()["state"] = "stopped".into();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();

        let gate_ready = tx.team_gate(s(&imp, "id")).await.unwrap();
        assert_eq!(gate_ready["phase"], "reviewing");
        assert_eq!(gate_ready["round"], 1, "reviewer handoff must keep current round");
        assert_eq!(gate_ready["action"], "review");

        // Refresh git probe for implementer -> sweep launches replacement reviewer codex-1 ONCE.
        let token2 = json!({
            "key": imp_key, "cwd": "/repo", "base": "b001", "runId": &run,
            "reviewer": gate_ready["reviewer"], "phase": gate_ready["phase"], "action": gate_ready["action"],
            "round": gate_ready["round"], "inputs": gate_ready["implementer_inputs"],
            "decision": gate_ready["decision_id"], "updated": gate_ready["updated_at"]
        });
        facts.probes.insert(
            s(&imp, "id").into(),
            json!({"token": token2, "version": {"cwd": "/repo", "base": "b001", "head": "h1", "fingerprint": "fp1"}, "strong": true}),
        );
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();

        let new_rev_key = "dev:codex:rev2";
        let ops = claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": new_rev_key, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        assert_eq!(ops.iter().filter(|o| o["op"] == "start").count(), 1);

        // Replacement reviewer keeps role "审查" and passes current version!
        let new_rev = tx.team_worker(&run, "codex-1").await.unwrap();
        assert_eq!(new_rev["role"], "审查");
        facts.sessions.insert(
            new_rev_key.into(),
            json!({"online": true, "synced": true, "state": "running", "cwd": "/repo"}),
        );
        let t = tx
            .team_call(
                &worker_call("codex:rev2", "c6-task", "task", json!({})),
                &worker_facts(&facts, "codex:rev2"),
                &cipher,
            )
            .await
            .unwrap();
        let pass = tx
            .team_call(
                &worker_call(
                    "codex:rev2",
                    "c6-pass",
                    "report",
                    json!({"outcome": "succeeded", "verdict": "pass", "assignmentId": t["data"]["assignmentId"], "brief": "通过", "body": "审核通过"}),
                ),
                &worker_facts(&facts, "codex:rev2"),
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(pass["ok"], true, "replacement reviewer pass failed: {pass}");
        assert_eq!(tx.team_gate(s(&imp, "id")).await.unwrap()["phase"], "accepted");
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// Case 7: Collaboration at maxWorkers (full) AND paused -> handoff succeeds.
// ============================================================================
#[tokio::test]
async fn case_07_handoff_succeeds_at_max_workers_and_when_paused() {
    async fn scenario(db: Database) {
        let dev_ctx = context(db.wid).await;
        let owner_ctx = test_context(db.wid, Principal::User("local-owner".into())).await;
        let store = db.store().await;
        let fence = dev_ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &dev_ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[17; 32]).unwrap();
        let mut facts = base_facts();

        // Set maxWorkers = 2, fill both seats (1 implementer + 1 reviewer).
        let mut tx = store.write(&dev_ctx, &fence).await.unwrap();
        sqlx::query(
            "INSERT INTO app.cli_team_settings(wid,id,settings_json,updated_at) VALUES(app.current_wid(),1,$1,1)",
        )
        .bind(json!({"maxWorkers": 2, "enabledEngines": ["agy", "codex", "claude", "pi"]}).to_string())
        .execute(tx.connection())
        .await
        .unwrap();
        let r1 = tx
            .team_call(
                &lead_call(
                    "c7-start",
                    "start",
                    json!({"agent": "agy", "title": "满员任务", "body": "任务内容", "review": "pi"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&r1["data"], "runId").to_owned();
        let old_key = "dev:agy:full1";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": old_key, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        // Verify run is genuinely full (adding a 3rd worker fails with limit error).
        let full_err = tx
            .team_call(
                &lead_call("c7-extra", "start", json!({"agent": "claude", "title": "额外", "body": "超限"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(full_err["ok"], false);
        tx.commit().await.unwrap();

        // Pause the run via owner control.
        let mut tx = store.write(&owner_ctx, &fence).await.unwrap();
        tx.team_control(&cipher, &facts, &run, "", "pause", &json!({}))
            .await
            .unwrap();
        // Now handoff while BOTH at maxWorkers (2/2) AND paused!
        facts.sessions.insert(
            old_key.into(),
            json!({"online": true, "synced": true, "state": "idle", "turn": 1}),
        );
        let res = tx
            .team_control(
                &cipher,
                &facts,
                &run,
                "agy-1",
                "handoff",
                &json!({"requestId": "c7-ho", "engine": "codex"}),
            )
            .await
            .unwrap();
        assert_eq!(res["worker"], "codex-1");
        // Stop settles even while paused.
        claim_and_settle_all(&mut tx, &cipher, |_| json!({"ok": true, "stopped": true})).await;
        facts.sessions.get_mut(old_key).unwrap()["state"] = "stopped".into();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        // Resume run -> replacement launches cleanly once.
        tx.team_control(&cipher, &facts, &run, "", "resume", &json!({}))
            .await
            .unwrap();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        let ops = claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": "dev:codex:c7", "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        assert_eq!(ops.iter().filter(|o| o["op"] == "start").count(), 1);
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// Case 8: Same requestId replay returns identical worker; two distinct requests
// only one succeeds; old worker late report/ask/note rejected (stale_assignment).
// ============================================================================
#[tokio::test]
async fn case_08_idempotency_single_winner_and_stale_worker_rejected() {
    async fn scenario(db: Database) {
        let dev_ctx = context(db.wid).await;
        let owner_ctx = test_context(db.wid, Principal::User("local-owner".into())).await;
        let store = db.store().await;
        let fence = dev_ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &dev_ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[18; 32]).unwrap();
        let mut facts = base_facts();

        let mut tx = store.write(&dev_ctx, &fence).await.unwrap();
        let r1 = tx
            .team_call(
                &lead_call("c8-start", "start", json!({"agent": "agy", "title": "幂等测试", "body": "任务"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&r1["data"], "runId").to_owned();
        let old_key = "dev:agy:old8";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": old_key, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        tx.commit().await.unwrap();

        facts.sessions.insert(
            old_key.into(),
            json!({"online": true, "synced": true, "state": "idle", "turn": 1}),
        );
        let mut tx = store.write(&owner_ctx, &fence).await.unwrap();
        let first = tx
            .team_control(
                &cipher,
                &facts,
                &run,
                "agy-1",
                "handoff",
                &json!({"requestId": "same-req", "engine": "codex"}),
            )
            .await
            .unwrap();
        assert_eq!(first["worker"], "codex-1");

        // Replay with identical requestId -> returns exact same worker!
        let replay = tx
            .team_control(
                &cipher,
                &facts,
                &run,
                "agy-1",
                "handoff",
                &json!({"requestId": "same-req", "engine": "codex"}),
            )
            .await
            .unwrap();
        assert_eq!(replay["worker"], "codex-1");

        // Second distinct requestId -> fails with 409 Conflict!
        let err = tx
            .team_control(
                &cipher,
                &facts,
                &run,
                "agy-1",
                "handoff",
                &json!({"requestId": "other-req", "engine": "claude"}),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::Cli { code: CliErrorCode::Conflict, .. }));
        tx.commit().await.unwrap();

        // Late report / ask / note / escalate from old worker -> ALL rejected with stale_assignment!
        let mut tx = store.write(&dev_ctx, &fence).await.unwrap();
        let old_f = worker_facts(&facts, "agy:old8");
        for (cid, cmd, args) in [
            ("c8-late-rep", "report", json!({"outcome": "succeeded", "brief": "迟到", "body": "迟到汇报"})),
            ("c8-late-ask", "ask", json!({"text": "迟到提问"})),
            ("c8-late-note", "note", json!({"text": "迟到备注"})),
            ("c8-late-esc", "escalate", json!({"text": "迟到升级"})),
        ] {
            let res = tx
                .team_call(&worker_call("agy:old8", cid, cmd, args), &old_f, &cipher)
                .await
                .unwrap();
            assert_eq!(res["ok"], false, "{cmd} must be rejected");
            assert_eq!(res["data"]["code"], "stale_assignment", "{cmd} must return stale_assignment: {res}");
        }
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// Case 9: Real CLI args (to/account/requestId on TeamCall), GET brief matches
// actual sent brief identically (with path+status git list), suggestions filter
// quota/enabled/installed with old engine last, 2nd handoff does not nest,
// 409/400 error codes, nex guide includes nex handoff.
// ============================================================================
#[tokio::test]
async fn case_09_cli_args_get_matches_sent_suggestions_and_no_second_handoff_nesting() {
    async fn scenario(db: Database) {
        let dev_ctx = context(db.wid).await;
        let owner_ctx = test_context(db.wid, Principal::User("local-owner".into())).await;
        let store = db.store().await;
        let fence = dev_ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &dev_ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[19; 32]).unwrap();
        let now_future = 4_000_000_000_000_i64;
        let mut facts = base_facts();
        facts.devices[0]["accountApi"] = true.into();
        facts.devices[0]["engines"] = json!(["agy", "codex", "claude"]);
        facts.devices[0]["accounts"] = json!([
            {"id": "acct-codex-ok", "engine": "codex", "name": "工作账号", "isDefault": true, "team": true, "status": "ok", "weekly": [{"usedPercent": 20, "resetsAt": now_future}]},
            {"id": "acct-claude-full", "engine": "claude", "name": "满额账号", "isDefault": true, "team": true, "status": "ok", "weekly": [{"usedPercent": 100, "resetsAt": now_future}]},
            {"id": "acct-agy-ok", "engine": "agy", "name": "备用AGY", "isDefault": false, "team": true, "status": "ok", "weekly": [{"usedPercent": 10, "resetsAt": now_future}]}
        ]);

        let mut tx = store.write(&dev_ctx, &fence).await.unwrap();
        // Enable agy, codex, claude (pi disabled + uninstalled).
        sqlx::query("INSERT INTO app.cli_team_settings(wid,id,settings_json,updated_at) VALUES(app.current_wid(),1,$1,1)")
            .bind(json!({"enabledEngines": ["agy", "codex", "claude"], "maxWorkers": 5}).to_string())
            .execute(tx.connection())
            .await
            .unwrap();
        let r1 = tx
            .team_call(
                &lead_call(
                    "c9-start",
                    "start",
                    json!({
                        "agent": "agy",
                        "account": "备用AGY",
                        "title": "重构鉴权",
                        "body": "原始唯一任务正文：重构 JWT 校验",
                        "permissions": "readonly"
                    }),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&r1["data"], "runId").to_owned();
        let key1 = "dev:agy:c9w1";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": key1, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        facts.sessions.insert(
            key1.into(),
            json!({"online": true, "synced": true, "state": "idle", "turn": 1}),
        );
        // Lead sends follow-up supplement & worker posts progress note.
        tx.team_call(
            &lead_call("c9-send", "send", json!({"worker": "agy-1", "text": "主控补充：兼容旧 token"})),
            &facts,
            &cipher,
        )
        .await
        .unwrap();
        tx.team_call(
            &worker_call("agy:c9w1", "c9-note", "note", json!({"text": "已完成解析器，差单测"})),
            &worker_facts(&facts, "agy:c9w1"),
            &cipher,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        // Attach git probe with path + status (same format returned by DeviceGit + git.rs).
        let w1 = store.read(&owner_ctx).await.unwrap().team_worker(&run, "agy-1").await.unwrap();
        let w1_id = s(&w1, "id").to_owned();
        facts.probes.insert(
            format!("handoff:{w1_id}"),
            json!({
                "source": "worktree",
                "fileCount": 2,
                "files": ["src/jwt.rs", "tests/jwt.rs"],
                "fileStatuses": [
                    {"status": "M", "path": "src/jwt.rs"},
                    {"status": "??", "path": "tests/jwt.rs"}
                ]
            }),
        );

        // GET preview: verify suggestions & brief structure.
        let preview = store
            .read(&owner_ctx)
            .await
            .unwrap()
            .team_handoff_brief(&cipher, &facts, &run, "agy-1")
            .await
            .unwrap();
        assert_eq!(preview["files"], 2);
        let brief = s(&preview, "brief").to_owned();
        let pos_orig = brief.find("原始唯一任务正文：重构 JWT 校验").unwrap();
        let pos_lead = brief.find("主控补充：兼容旧 token").unwrap();
        let pos_prog = brief.find("已完成解析器，差单测").unwrap();
        let pos_git = brief.find("- M src/jwt.rs\n- ?? tests/jwt.rs").unwrap();
        let pos_end = brief.find("同一目录接着做，先运行 nex task。").unwrap();
        assert!(pos_orig < pos_lead && pos_lead < pos_prog && pos_prog < pos_git && pos_git < pos_end);

        let suggestions = preview["suggestions"].as_array().unwrap();
        // claude is quota-exhausted (100%) so excluded; pi is disabled/uninstalled; agy (old engine) is LAST!
        assert_eq!(suggestions.len(), 2, "suggestions: {suggestions:?}");
        assert_eq!(suggestions[0]["engine"], "codex");
        assert_eq!(suggestions[0]["accountId"], "acct-codex-ok");
        assert_eq!(suggestions[0]["accountName"], "工作账号");
        assert_eq!(suggestions[1]["engine"], "agy");
        assert_eq!(suggestions[1]["accountId"], "acct-agy-ok");
        assert_eq!(suggestions[1]["accountName"], "备用AGY");

        // HTTP 400 checks: quota-exhausted engine, disabled engine, permission escalation.
        let mut tx = store.write(&owner_ctx, &fence).await.unwrap();
        let err_quota = tx
            .team_control(&cipher, &facts, &run, "agy-1", "handoff", &json!({"requestId": "bad-q", "engine": "claude"}))
            .await
            .unwrap_err();
        assert!(matches!(err_quota, CoreError::Cli { code: CliErrorCode::Invalid, .. }));
        let err_dis = tx
            .team_control(&cipher, &facts, &run, "agy-1", "handoff", &json!({"requestId": "bad-d", "engine": "pi"}))
            .await
            .unwrap_err();
        assert!(matches!(err_dis, CoreError::Cli { code: CliErrorCode::Invalid, .. }));
        let err_perm = tx
            .team_control(&cipher, &facts, &run, "agy-1", "handoff", &json!({"requestId": "bad-p", "engine": "codex", "permissions": "full"}))
            .await
            .unwrap_err();
        assert!(matches!(err_perm, CoreError::Cli { code: CliErrorCode::Invalid, .. }));
        tx.commit().await.unwrap();

        // Real CLI call shape: { worker, to, account } with request_id on TeamCall (NOT inside args!).
        let mut tx = store.write(&dev_ctx, &fence).await.unwrap();
        // Failure via CLI must return Ok(fail(readable)), NOT Err(CoreError)!
        let cli_bad = tx
            .team_call(
                &lead_call("c9-cli-bad", "handoff", json!({"worker": "agy-1", "to": "claude"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(cli_bad["ok"], false);
        assert!(s(&cli_bad, "error").contains("额度"));

        let cli_ok = tx
            .team_call(
                &lead_call(
                    "c9-cli-ok",
                    "handoff",
                    json!({"worker": "agy-1", "to": "codex", "account": "工作账号"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(cli_ok["ok"], true, "real CLI handoff failed: {cli_ok}");
        assert_eq!(cli_ok["data"]["worker"], "codex-1");

        // Confirm stop & launch -> verify sent brief == GET preview brief byte-for-byte!
        claim_and_settle_all(&mut tx, &cipher, |_| json!({"ok": true, "stopped": true})).await;
        facts.sessions.get_mut(key1).unwrap()["state"] = "stopped".into();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();

        let w2 = tx.team_worker(&run, "codex-1").await.unwrap();
        assert_eq!(w2["permissions"], "readonly", "permission must not escalate");
        let w2_task = tx.team_task(s(&w2, "id")).await.unwrap();
        let sent_brief = cipher.decrypt(s(&w2_task, "spec")).unwrap().to_string();
        assert_eq!(sent_brief, brief, "GET brief and actually sent brief must match byte-for-byte");

        let key2 = "dev:codex:c9w2";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": key2, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        facts.sessions.insert(
            key2.into(),
            json!({"online": true, "synced": true, "state": "idle", "turn": 1}),
        );

        // 2nd handoff: codex-1 -> agy-2. Must NOT nest previous handoff template!
        let ho2 = tx
            .team_call(
                &lead_call(
                    "c9-ho-2",
                    "handoff",
                    json!({"worker": "codex-1", "to": "agy", "account": "备用AGY", "note": "二次交接补充"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(ho2["data"]["worker"], "agy-2");
        claim_and_settle_all(&mut tx, &cipher, |_| json!({"ok": true, "stopped": true})).await;
        facts.sessions.get_mut(key2).unwrap()["state"] = "stopped".into();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();

        let w3 = tx.team_worker(&run, "agy-2").await.unwrap();
        let w3_task = tx.team_task(s(&w3, "id")).await.unwrap();
        let brief2 = cipher.decrypt(s(&w3_task, "spec")).unwrap().to_string();
        assert_eq!(
            brief2.matches("## 原任务全文").count(),
            1,
            "2nd handoff must not nest template: {brief2}"
        );
        assert!(brief2.contains("原始唯一任务正文：重构 JWT 校验"));
        assert!(brief2.contains("二次交接补充"));

        // Also check nex guide mentions nex handoff.
        tx.commit().await.unwrap();
        let guide = store
            .read(&dev_ctx)
            .await
            .unwrap()
            .team_read(
                &lead_call("c9-guide", "guide", json!({})),
                &facts,
                &cipher,
                fence.owner_boot(),
            )
            .await
            .unwrap();
        assert!(s(&guide, "text").contains("nex handoff"));
    }
    isolated(scenario).await;
}

// ============================================================================
// Case 10: Collaboration card (relay.rs) handedTo / takenFrom directions correct.
// ============================================================================
#[tokio::test]
async fn case_10_collaboration_card_handed_to_and_taken_from_directions() {
    async fn scenario(db: Database) {
        let dev_ctx = context(db.wid).await;
        let owner_ctx = test_context(db.wid, Principal::User("local-owner".into())).await;
        let store = db.store().await;
        let fence = dev_ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &dev_ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[20; 32]).unwrap();
        let mut facts = base_facts();

        let mut tx = store.write(&dev_ctx, &fence).await.unwrap();
        let r1 = tx
            .team_call(
                &lead_call("c10-start", "start", json!({"agent": "agy", "title": "写接口", "body": "写接口"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&r1["data"], "runId").to_owned();
        let _did = seed_bot_dispatch(&mut tx, &run).await;
        let key1 = "dev:agy:c10w1";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": key1, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        facts.sessions.insert(
            key1.into(),
            json!({"online": true, "synced": true, "state": "idle", "turn": 1}),
        );

        let handed = tx
            .team_call(
                &lead_call("c10-ho", "handoff", json!({"worker": "agy-1", "to": "codex"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(handed["data"]["worker"], "codex-1");
        tx.commit().await.unwrap();

        // Check card while codex-1 is still in `starting` ("接手中"): both must be visible with right directions!
        let cards_pending = store
            .read(&owner_ctx)
            .await
            .unwrap()
            .team_panel(&cipher, &facts, "/api/bots/collaborations", &json!({}))
            .await
            .unwrap();
        let members = cards_pending["collaborations"][0]["members"]
            .as_array()
            .unwrap();
        let old_m = members.iter().find(|m| m["name"] == "agy-1").unwrap();
        let new_m = members.iter().find(|m| m["name"] == "codex-1").unwrap();
        assert_eq!(old_m["handedTo"], "codex-1");
        assert!(old_m["takenFrom"].is_null());
        assert_eq!(new_m["takenFrom"], "agy-1");
        assert!(new_m["handedTo"].is_null());
        assert_eq!(new_m["status"], "starting");
        assert_eq!(new_m["activity"], "等 AGY 停下后开始");

        // Confirm stop and sweep into `launching` (before start settles) -> activity becomes "正在启动".
        let mut tx = store.write(&dev_ctx, &fence).await.unwrap();
        claim_and_settle_all(&mut tx, &cipher, |_| json!({"ok": true, "stopped": true})).await;
        facts.sessions.get_mut(key1).unwrap()["state"] = "stopped".into();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        tx.commit().await.unwrap();

        let cards_launching = store
            .read(&owner_ctx)
            .await
            .unwrap()
            .team_panel(&cipher, &facts, "/api/bots/collaborations", &json!({}))
            .await
            .unwrap();
        let launching_m = cards_launching["collaborations"][0]["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == "codex-1")
            .unwrap();
        assert_eq!(launching_m["status"], "starting");
        assert_eq!(launching_m["activity"], "正在启动");

        // Settle start for codex-1 -> directions stay accurate after launch!
        let mut tx = store.write(&dev_ctx, &fence).await.unwrap();
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": "dev:codex:c10w2", "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        tx.commit().await.unwrap();

        facts.sessions.insert(
            "dev:codex:c10w2".into(),
            json!({"online": true, "synced": true, "state": "running", "turn": 0}),
        );
        let cards_live = store
            .read(&owner_ctx)
            .await
            .unwrap()
            .team_panel(&cipher, &facts, "/api/bots/collaborations", &json!({}))
            .await
            .unwrap();
        let members2 = cards_live["collaborations"][0]["members"]
            .as_array()
            .unwrap();
        let old_m2 = members2.iter().find(|m| m["name"] == "agy-1").unwrap();
        let new_m2 = members2.iter().find(|m| m["name"] == "codex-1").unwrap();
        assert_eq!(old_m2["handedTo"], "codex-1");
        assert!(old_m2["takenFrom"].is_null());
        assert_eq!(new_m2["takenFrom"], "agy-1");
        assert!(new_m2["handedTo"].is_null());
        assert_eq!(new_m2["status"], "running");
    }
    isolated(scenario).await;
}

// ============================================================================
// Case 11: Handoff while waiting on `--after` dependency (including `--in <dep>`):
// - Waiting worker has no session so no stop confirmation needed; brief still built
// - Does NOT start while dependency is unfinished, and does NOT falsely time out (>5 min)
// - After dependency succeeds, launches ONCE in dependency's actual worktree dir and report is accepted
// - When dependency fails, never launches and fails/blocks like a normal waiting task
// ============================================================================
#[tokio::test]
async fn case_11_waiting_dependency_handoff_in_target_and_timeout_guard() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[21; 32]).unwrap();
        let mut facts = base_facts();

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        // 1) Start upstream worker agy-1 in a worktree (its cwd will move to /repo-wt/agy-1 on start).
        let r1 = tx
            .team_call(
                &lead_call(
                    "c11-dep-start",
                    "start",
                    json!({
                        "agent": "agy",
                        "title": "前置实现",
                        "body": "完成基础模块",
                        "in": "worktree"
                    }),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&r1["data"], "runId").to_owned();

        // 2) Queue downstream worker claude-1 waiting on agy-1 AND targeting agy-1's directory (--in agy-1).
        let r2 = tx
            .team_call(
                &lead_call(
                    "c11-wait-start",
                    "start",
                    json!({
                        "agent": "claude",
                        "title": "下游集成",
                        "body": "在前置目录里接着做集成测试",
                        "after": ["agy-1"],
                        "in": "agy-1"
                    }),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(r2["ok"], true);
        assert_eq!(r2["data"]["status"], "waiting");

        // Settle agy-1 start so its actual cwd becomes /repo-wt/agy-1 (while still running!).
        let dep_key = "dev:agy:c11dep";
        let start_ops = claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": dep_key, "cwd": "/repo-wt/agy-1"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        assert_eq!(start_ops.iter().filter(|o| o["op"] == "start").count(), 1);
        facts.sessions.insert(
            dep_key.into(),
            json!({"online": true, "synced": true, "state": "running", "cwd": "/repo-wt/agy-1"}),
        );

        // 3) Handoff waiting worker claude-1 -> codex-1 while agy-1 is still running.
        let handed = tx
            .team_call(
                &lead_call(
                    "c11-ho",
                    "handoff",
                    json!({"worker": "claude-1", "to": "codex", "note": "等前置完成后在它目录接着做"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(handed["ok"], true);
        assert_eq!(handed["data"]["worker"], "codex-1");

        // Waiting worker had no session, so NO stop effect is staged.
        let stop_effects: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.cli_team_effects WHERE wid=app.current_wid() AND run_id=$1 AND operation='stop'",
        )
        .bind(&run)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(stop_effects, 0, "waiting worker has no session to stop");

        // 4) Sweep while dependency agy-1 is unfinished -> task must stay `waiting`, NEVER start!
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();

        let new_w = tx.team_worker(&run, "codex-1").await.unwrap();
        assert_eq!(new_w["status"], "starting");
        let new_task = tx.team_task(s(&new_w, "id")).await.unwrap();
        assert_eq!(new_task["status"], "waiting");
        assert_eq!(parse(&new_task, "after_json"), json!(["agy-1"]));
        assert_eq!(parse(&new_task, "launch_json")["inTarget"], "agy-1");
        let brief = cipher.decrypt(s(&new_task, "spec")).unwrap().to_string();
        assert!(brief.contains("在前置目录里接着做集成测试"));
        assert!(brief.contains("等前置完成后在它目录接着做"));
        assert!(brief.contains("同一目录接着做，先运行 nex task。"));

        let launches_before: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.cli_team_dispatches WHERE wid=app.current_wid() AND worker_id=$1",
        )
        .bind(s(&new_w, "id"))
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(launches_before, 0, "must not launch before dependency finishes");

        // 5) Backdate handoff created_at by > 5 minutes and sweep -> MUST NOT time out / fail!
        let old_created = tx.team_time().await.unwrap() - 600_000;
        sqlx::query(
            "UPDATE app.cli_team_handoffs SET created_at=$1 WHERE wid=app.current_wid() AND request_id='c11-ho'",
        )
        .bind(old_created)
        .execute(tx.connection())
        .await
        .unwrap();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();

        let ho_status: String = sqlx::query_scalar(
            "SELECT status FROM app.cli_team_handoffs WHERE wid=app.current_wid() AND request_id='c11-ho'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(ho_status, "launching", "waiting handoff must not hit 5-min stop timeout");
        assert_eq!(tx.team_worker(&run, "codex-1").await.unwrap()["status"], "starting");
        assert_eq!(tx.team_task(s(&new_w, "id")).await.unwrap()["status"], "waiting");

        // 6) Upstream agy-1 succeeds -> sweep twice -> codex-1 launches EXACTLY ONCE in /repo-wt/agy-1!
        let dep_w = tx.team_worker(&run, "agy-1").await.unwrap();
        let dep_task = tx.team_task(s(&dep_w, "id")).await.unwrap();
        let dep_rep = tx
            .team_call(
                &worker_call(
                    "agy:c11dep",
                    "c11-dep-rep",
                    "report",
                    json!({
                        "outcome": "succeeded",
                        "assignmentId": dep_task["assignment_id"],
                        "brief": "基础模块完成",
                        "body": "基础模块已完成"
                    }),
                ),
                &worker_facts(&facts, "agy:c11dep"),
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(dep_rep["ok"], true);

        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();

        let launches_after: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.cli_team_dispatches WHERE wid=app.current_wid() AND worker_id=$1",
        )
        .bind(s(&new_w, "id"))
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(launches_after, 1, "must launch replacement exactly once after dependency succeeds");

        let new_key = "dev:codex:c11new";
        let mut started_cwd = String::new();
        let ops = claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                started_cwd = s(&op["args"], "cwd").to_owned();
                json!({"ok": true, "sessionKey": new_key, "cwd": &started_cwd})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        assert_eq!(ops.iter().filter(|o| o["op"] == "start").count(), 1);
        assert_eq!(
            started_cwd, "/repo-wt/agy-1",
            "inTarget pointing to dependency worker must launch in dependency's actual cwd"
        );
        let ho_done: String = sqlx::query_scalar(
            "SELECT status FROM app.cli_team_handoffs WHERE wid=app.current_wid() AND request_id='c11-ho'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(ho_done, "done");
        assert_eq!(tx.team_worker(&run, "codex-1").await.unwrap()["cwd"], "/repo-wt/agy-1");

        // 7) Replacement worker runs `nex task` and `nex report` -> accepted!
        facts.sessions.insert(
            new_key.into(),
            json!({"online": true, "synced": true, "state": "running", "cwd": "/repo-wt/agy-1"}),
        );
        let task_res = tx
            .team_call(
                &worker_call("codex:c11new", "c11-task", "task", json!({})),
                &worker_facts(&facts, "codex:c11new"),
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(task_res["ok"], true);
        assert_eq!(task_res["data"]["cwd"], "/repo-wt/agy-1");
        assert!(s(&task_res, "text").contains("等前置完成后在它目录接着做"));

        let rep = tx
            .team_call(
                &worker_call(
                    "codex:c11new",
                    "c11-rep",
                    "report",
                    json!({
                        "outcome": "succeeded",
                        "brief": "集成测试通过",
                        "body": "在 /repo-wt/agy-1 完成集成测试"
                    }),
                ),
                &worker_facts(&facts, "codex:c11new"),
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(rep["ok"], true, "replacement report must be accepted: {rep}");
        assert_eq!(tx.team_task(s(&new_w, "id")).await.unwrap()["status"], "succeeded");
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn case_11_waiting_dependency_handoff_dependency_failed_matches_normal_waiting() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[22; 32]).unwrap();
        let mut facts = base_facts();

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let r1 = tx
            .team_call(
                &lead_call(
                    "c11f-dep",
                    "start",
                    json!({"agent": "agy", "title": "前置任务", "body": "做前置工作"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&r1["data"], "runId").to_owned();

        // Queue both an ungated waiting worker and a review-gated waiting worker depending on agy-1.
        tx.team_call(
            &lead_call(
                "c11f-wait-1",
                "start",
                json!({
                    "agent": "claude",
                    "title": "普通下游",
                    "body": "依赖 agy-1 的普通任务",
                    "after": ["agy-1"],
                    "in": "agy-1"
                }),
            ),
            &facts,
            &cipher,
        )
        .await
        .unwrap();
        tx.team_call(
            &lead_call(
                "c11f-wait-2",
                "start",
                json!({
                    "agent": "claude",
                    "title": "带审查下游",
                    "body": "依赖 agy-1 的审查任务",
                    "after": ["agy-1"],
                    "review": "pi"
                }),
            ),
            &facts,
            &cipher,
        )
        .await
        .unwrap();

        let dep_key = "dev:agy:c11fdep";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": dep_key, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        facts.sessions.insert(
            dep_key.into(),
            json!({"online": true, "synced": true, "state": "running", "cwd": "/repo"}),
        );

        // Handoff both waiting workers while agy-1 is still running.
        let ho1 = tx
            .team_call(
                &lead_call("c11f-ho-1", "handoff", json!({"worker": "claude-1", "to": "codex"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(ho1["data"]["worker"], "codex-1");
        let ho2 = tx
            .team_call(
                &lead_call("c11f-ho-2", "handoff", json!({"worker": "claude-2", "to": "codex"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(ho2["data"]["worker"], "codex-2");

        // Sweep while agy-1 is running -> both stay waiting, gate stays waiting, neither starts.
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        let w1 = tx.team_worker(&run, "codex-1").await.unwrap();
        let w2 = tx.team_worker(&run, "codex-2").await.unwrap();
        assert_eq!(tx.team_task(s(&w1, "id")).await.unwrap()["status"], "waiting");
        assert_eq!(tx.team_task(s(&w2, "id")).await.unwrap()["status"], "waiting");
        assert_eq!(tx.team_gate(s(&w2, "id")).await.unwrap()["phase"], "waiting");

        // Upstream agy-1 fails!
        let dep_w = tx.team_worker(&run, "agy-1").await.unwrap();
        let dep_task = tx.team_task(s(&dep_w, "id")).await.unwrap();
        let dep_fail = tx
            .team_call(
                &worker_call(
                    "agy:c11fdep",
                    "c11f-dep-fail",
                    "report",
                    json!({
                        "outcome": "failed",
                        "assignmentId": dep_task["assignment_id"],
                        "brief": "前置任务失败",
                        "body": "无法完成前置任务"
                    }),
                ),
                &worker_facts(&facts, "agy:c11fdep"),
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(dep_fail["ok"], true);

        // Sweep -> both waiting replacements become blocked/failed without ever launching,
        // gated review ends as failed, and lead receives dependency-failure notice.
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();

        for name in ["codex-1", "codex-2"] {
            let w = tx.team_worker(&run, name).await.unwrap();
            assert_eq!(w["status"], "failed", "{name} must become failed");
            let t = tx.team_task(s(&w, "id")).await.unwrap();
            assert_eq!(t["status"], "blocked", "{name} task must become blocked");
            let dispatches: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.cli_team_dispatches WHERE wid=app.current_wid() AND worker_id=$1",
            )
            .bind(s(&w, "id"))
            .fetch_one(tx.connection())
            .await
            .unwrap();
            assert_eq!(dispatches, 0, "{name} must never have launched");
        }
        assert_eq!(tx.team_gate(s(&w2, "id")).await.unwrap()["phase"], "failed");
        assert_eq!(tx.team_worker(&run, "pi-1").await.unwrap()["status"], "failed");

        let notices: Vec<String> = sqlx::query_scalar(
            "SELECT body FROM app.cli_team_mail WHERE wid=app.current_wid() AND run_id=$1 AND recipient='lead' AND type='notice'",
        )
        .bind(&run)
        .fetch_all(tx.connection())
        .await
        .unwrap();
        assert!(
            notices
                .iter()
                .any(|enc| cipher.decrypt(enc).unwrap().contains("依赖的工人 agy-1 未能成功完成")),
            "lead must receive standard dependency-failure notice"
        );
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// T11-1 / T13-4 / T19: Upgrade 1066 -> 1070 backfills existing role grants,
//                      passes verify.sql, and creates (wid, old_worker_id) index.
// ============================================================================
#[tokio::test]
async fn migration_1066_to_1070_grants_existing_roles_and_passes_verify() {
    use crate::postgres::fixture::before_team_handoff;
    use sqlx::Executor;
    use std::path::Path;

    before_team_handoff(|db| async move {
        let shared_name = format!("shared_ho_{}", Uuid::new_v4().simple());
        let shared_pool = db.shared_role_pool(&[db.wid], &shared_name, 2).await;

        // Provision site-level nex_controller / nex_return_reader as grants.sql does at 1066.
        for (role, extra) in [
            ("nex_controller", "BYPASSRLS"),
            ("nex_return_reader", "BYPASSRLS"),
        ] {
            let existed: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM pg_catalog.pg_roles WHERE rolname=$1)",
            )
            .bind(role)
            .fetch_one(&db.admin)
            .await
            .unwrap();
            if !existed {
                db.admin
                    .execute(format!("CREATE ROLE {role} NOLOGIN NOSUPERUSER {extra}").as_str())
                    .await
                    .unwrap();
            }
        }
        db.admin
            .execute(
                "GRANT USAGE ON SCHEMA app, control TO nex_controller, nex_return_reader;
                 GRANT SELECT ON ALL TABLES IN SCHEMA app, control TO nex_controller, nex_return_reader;
                 DO $$ DECLARE t regclass; BEGIN
                   FOR t IN SELECT c.oid FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
                     WHERE c.relkind IN ('r','p') AND n.nspname IN ('app','control')
                   LOOP
                     EXECUTE format('GRANT MAINTAIN ON TABLE %s TO nex_controller', t);
                   END LOOP;
                 END $$;",
            )
            .await
            .unwrap();

        // Apply 1070_cli_team_handoff.sql on the already-provisioned 1066 DB.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
        crate::postgres::migrate(&db.admin, crate::postgres::Migration::Apply(&path))
            .await
            .unwrap();

        // 1) runtime (single + shared): SELECT, INSERT, UPDATE, DELETE; no TRUNCATE/TRIGGER.
        for pool in [&db.runtime, &shared_pool] {
            let (s, i, u, d, bad): (bool, bool, bool, bool, bool) = sqlx::query_as(
                "SELECT has_table_privilege(session_user,'app.cli_team_handoffs','SELECT'),
                        has_table_privilege(session_user,'app.cli_team_handoffs','INSERT'),
                        has_table_privilege(session_user,'app.cli_team_handoffs','UPDATE'),
                        has_table_privilege(session_user,'app.cli_team_handoffs','DELETE'),
                        has_table_privilege(session_user,'app.cli_team_handoffs','TRUNCATE,TRIGGER')",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!((s, i, u, d, bad), (true, true, true, true, false));
        }

        // 2) shadow & import: SELECT only, no INSERT/UPDATE/DELETE.
        for pool in [&db.shadow, &db.import] {
            let (sel, write): (bool, bool) = sqlx::query_as(
                "SELECT has_table_privilege(session_user,'app.cli_team_handoffs','SELECT'),
                        has_table_privilege(session_user,'app.cli_team_handoffs','INSERT,UPDATE,DELETE,TRUNCATE,TRIGGER')",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!((sel, write), (true, false));
        }

        // 3) nex_controller (SELECT + MAINTAIN only) & nex_return_reader (SELECT only),
        //    matching site/setup/verify.sql lines 70-84 across all app & control tables.
        let verify_ok: bool = sqlx::query_scalar(
            "SELECT has_table_privilege('nex_controller','app.cli_team_handoffs','SELECT')
                AND has_table_privilege('nex_controller','app.cli_team_handoffs','MAINTAIN')
                AND has_table_privilege('nex_return_reader','app.cli_team_handoffs','SELECT')
                AND NOT EXISTS(SELECT FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
                  WHERE c.relkind IN ('r','p') AND n.nspname IN ('app','control') AND (
                    NOT has_table_privilege('nex_controller',c.oid,'SELECT')
                    OR NOT has_table_privilege('nex_controller',c.oid,'MAINTAIN')
                    OR NOT has_table_privilege('nex_return_reader',c.oid,'SELECT')
                    OR has_table_privilege('nex_return_reader',c.oid,'INSERT,UPDATE,DELETE,TRUNCATE,TRIGGER')
                    OR has_any_column_privilege('nex_return_reader',c.oid,'INSERT,UPDATE')
                    OR (c.oid NOT IN ('control.authority'::regclass,'control.lease'::regclass) AND (
                        has_table_privilege('nex_controller',c.oid,'INSERT,UPDATE,DELETE,TRUNCATE,TRIGGER')
                        OR has_any_column_privilege('nex_controller',c.oid,'INSERT,UPDATE')))))",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(verify_ok, "verify.sql table privilege checks must pass after 1066->1070 upgrade");

        // 4) Index on app.cli_team_handoffs(wid, old_worker_id) exists for supervision exclusion.
        let has_old_idx: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT FROM pg_indexes
                WHERE schemaname='app' AND tablename='cli_team_handoffs'
                  AND indexname='cli_team_handoffs_old'
                  AND indexdef LIKE '%(wid, old_worker_id)%'
            )",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(
            has_old_idx,
            "migration 1070 must create cli_team_handoffs_old index on (wid, old_worker_id)"
        );

        // 5) Runtime store can actually query app.cli_team_handoffs without 42501.
        let store = db.store().await;
        let ctx = context(db.wid).await;
        let _fence = ctx.claim(&store, &call()).await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        let cnt: i64 = sqlx::query_scalar("SELECT count(*) FROM app.cli_team_handoffs")
            .fetch_one(read.connection())
            .await
            .unwrap();
        assert_eq!(cnt, 0);
        drop(read);
    })
    .await;
}

// ============================================================================
// T11-4 / T12-2: Handoff waits for in-flight send/steer/continue created after
//                stop and for unpaused pending outbox entries before launching.
// ============================================================================
#[tokio::test]
async fn handoff_waits_for_inflight_send_and_unpaused_pending_outbox() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[14; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut facts = base_facts();

        let started = tx
            .team_call(
                &lead_call(
                    "t11-4-start",
                    "start",
                    json!({"agent": "agy", "title": "实现接口", "body": "原任务"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&started["data"], "runId").to_owned();
        let old_key = "dev:agy:t11-4";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": old_key, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        seed_session_row(&mut tx, old_key, "agy", "t11-4", "running").await;
        sqlx::query(
            "INSERT INTO app.cli_agent_workbench(wid,id,session_key,created_at,updated_at)
             VALUES(app.current_wid(),'wb-t11-4',$1,1,1) ON CONFLICT DO NOTHING",
        )
        .bind(old_key)
        .execute(tx.connection())
        .await
        .unwrap();

        facts.sessions.insert(
            old_key.into(),
            json!({"online": true, "synced": true, "state": "stopped", "turn": 1}),
        );

        let handed = tx
            .team_call(
                &lead_call(
                    "t11-4-ho",
                    "handoff",
                    json!({"worker": "agy-1", "to": "codex"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(handed["ok"], true);
        let new_w = tx.team_worker(&run, "codex-1").await.unwrap();

        // Settle stop receipt with ok=true.
        let stop_job = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        tx.team_settle(&cipher, stop_job, &json!({"ok": true, "stopped": true}))
            .await
            .unwrap();
        let confirmed_at: i64 = sqlx::query_scalar(
            "SELECT stop_confirmed_at FROM app.cli_team_handoffs WHERE wid=app.current_wid() AND request_id='t11-4-ho'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();

        // 1) In-flight send op created after stop must block launching replacement!
        sqlx::query(
            "INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
             VALUES(app.current_wid(),'op-t11-4','dev',$1,'send','{}','sent','core',$2)",
        )
        .bind(old_key)
        .bind(confirmed_at + 10)
        .execute(tx.connection())
        .await
        .unwrap();

        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        assert!(
            tx.team_task(s(&new_w, "id")).await.unwrap().is_null(),
            "in-flight send op must block launching new worker"
        );

        // 2) Finish send op, insert an unpaused pending outbox row -> must block launching replacement!
        sqlx::query("UPDATE app.cli_agent_ops SET status='succeeded',finished_at=$1 WHERE id='op-t11-4'")
            .bind(confirmed_at + 50)
            .execute(tx.connection())
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_outbox(wid,id,workbench_id,session_key,seq,client_message_id,request_id,body,delivery,status,version,created_at,updated_at)
             VALUES(app.current_wid(),'ob-t11-4','wb-t11-4',$1,1,'cm-1','rq-1','{}','send','pending',1,$2,$2)",
        )
        .bind(old_key)
        .bind(confirmed_at)
        .execute(tx.connection())
        .await
        .unwrap();

        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        assert!(
            tx.team_task(s(&new_w, "id")).await.unwrap().is_null(),
            "unpaused pending outbox entry must block launching new worker"
        );

        // Withdraw outbox -> now all conditions satisfied -> launches replacement once!
        sqlx::query("UPDATE app.cli_agent_outbox SET status='withdrawn' WHERE id='ob-t11-4'")
            .execute(tx.connection())
            .await
            .unwrap();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        assert!(
            !tx.team_task(s(&new_w, "id")).await.unwrap().is_null(),
            "clear ops + clear outbox must launch new worker"
        );
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// T11-5: Handoff failure rollback blocks revive while old session is running,
//        preserves canHandoff=true, and allows a second handoff to succeed.
// ============================================================================
#[tokio::test]
async fn handoff_failure_rollback_blocks_revive_and_allows_retry() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[15; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let link_gen = Uuid::new_v4();
        let mut facts = base_facts();
        facts.generation = Some(link_gen);
        facts.devices[0]["generation"] = json!(link_gen);

        let started = tx
            .team_call(
                &lead_call(
                    "t11-5-start",
                    "start",
                    json!({"agent": "agy", "title": "修复问题", "body": "原任务"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&started["data"], "runId").to_owned();
        let old_key = "dev:agy:t11-5";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": old_key, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        seed_session_row(&mut tx, old_key, "agy", "t11-5", "running").await;

        // Initiate handoff while device goes offline -> timeout after 5 minutes rolls back.
        let mut offline = facts.clone();
        offline.devices[0]["online"] = false.into();
        let ho1 = tx
            .team_call(
                &lead_call(
                    "t11-5-ho1",
                    "handoff",
                    json!({"worker": "agy-1", "to": "codex"}),
                ),
                &offline,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(ho1["ok"], true);
        let past = tx.team_time().await.unwrap() - 305_000;
        sqlx::query(
            "UPDATE app.cli_team_handoffs SET created_at=$1 WHERE wid=app.current_wid() AND request_id='t11-5-ho1'",
        )
        .bind(past)
        .execute(tx.connection())
        .await
        .unwrap();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &offline).await.unwrap();

        // Backdate old worker's updated_at > 5s so team_revive_page considers it immediately.
        let old_w = tx.team_worker(&run, "agy-1").await.unwrap();
        assert_eq!(old_w["status"], "failed");
        sqlx::query(
            "UPDATE app.cli_team_workers SET updated_at=$1 WHERE wid=app.current_wid() AND id=$2",
        )
        .bind(tx.team_time().await.unwrap() - 10_000)
        .bind(s(&old_w, "id"))
        .execute(tx.connection())
        .await
        .unwrap();

        // Device comes back online with old session STILL running!
        facts.sessions.insert(
            old_key.into(),
            json!({"online": true, "synced": true, "state": "running", "turn": 1, "generation": link_gen}),
        );
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();

        // Also simulate self-revive call from the old session.
        let self_facts = Snapshot {
            key: old_key.into(),
            ..facts.clone()
        };
        let self_call = worker_call("agy:t11-5", "t11-5-note", "note", json!({"text": "still alive"}));
        tx.team_revive_self(&self_call, &self_facts).await.unwrap();

        // Old worker must stay failed (NOT revived to active zombie), with canHandoff=true!
        let old_after = tx.team_worker(&run, "agy-1").await.unwrap();
        assert_eq!(old_after["status"], "failed", "rollback worker must not be revived");
        let run_row = sqlx::query_scalar::<_, V>(
            "SELECT to_jsonb(r) FROM app.cli_team_runs r WHERE wid=app.current_wid() AND id=$1",
        )
        .bind(&run)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        let view = tx.team_view(&run_row, &cipher, &facts, false).await.unwrap();
        let old_view = view["workers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["name"] == "agy-1")
            .unwrap();
        assert_eq!(old_view["status"], "failed");
        assert_eq!(old_view["canHandoff"], true);

        // Retry handoff a second time -> succeeds end to end!
        let ho2 = tx
            .team_call(
                &lead_call(
                    "t11-5-ho2",
                    "handoff",
                    json!({"worker": "agy-1", "to": "claude"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(ho2["ok"], true);
        let new_name = s(&ho2["data"], "worker").to_owned();
        let stop_ops = claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "stop" {
                json!({"ok": true, "stopped": true})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        assert!(
            stop_ops
                .iter()
                .any(|op| op["op"] == "stop" && op["handoffId"] == "t11-5-ho2"),
            "second handoff must stage and settle its own stop effect"
        );
        facts.sessions.insert(
            old_key.into(),
            json!({"online": true, "synced": true, "state": "stopped", "turn": 1, "generation": link_gen}),
        );
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": "dev:claude:t11-5-new", "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        assert_eq!(tx.team_worker(&run, &new_name).await.unwrap()["status"], "active");
        let st: String = sqlx::query_scalar(
            "SELECT status FROM app.cli_team_handoffs WHERE wid=app.current_wid() AND request_id='t11-5-ho2'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(st, "done");
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// T11-6: Review gate in needs_decision waits > 10 minutes without stalling,
//        nudging, or terminating the gate.
// ============================================================================
#[tokio::test]
async fn handoff_needs_decision_gate_survives_over_ten_minutes() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[16; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut facts = base_facts();

        let started = tx
            .team_call(
                &lead_call(
                    "t11-6-start",
                    "start",
                    json!({"agent": "agy", "title": "带审查功能", "body": "原任务", "review": "claude"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&started["data"], "runId").to_owned();
        let imp_key = "dev:agy:t11-6";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": imp_key, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        seed_session_row(&mut tx, imp_key, "agy", "t11-6", "idle").await;
        // Clear baseline action and have worker consume `nex task` (just like a real worker).
        let imp = tx.team_worker(&run, "agy-1").await.unwrap();
        let imp_id = s(&imp, "id").to_owned();
        sqlx::query("UPDATE app.cli_team_reviews SET action=NULL WHERE wid=app.current_wid() AND implementer=$1")
            .bind(&imp_id)
            .execute(tx.connection())
            .await
            .unwrap();
        let task_res = tx
            .team_call(
                &worker_call("agy:t11-6", "t11-6-task", "task", json!({})),
                &worker_facts(&facts, "agy:t11-6"),
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(task_res["ok"], true, "{task_res}");

        // Implementer hits quota error -> gate enters needs_decision (pending_phase='implementing').
        let turn_now = tx.team_time().await.unwrap();
        let turn_ev = json!({
            "reason": "error",
            "turn": 1,
            "endedAt": turn_now,
            "error": "RESOURCE_EXHAUSTED: Individual quota reached. Resets in 2h."
        });
        assert!(tx.cli_accept_end(imp_key, &turn_ev).await.unwrap());
        tx.team_turn(&cipher, imp_key, &turn_ev).await.unwrap();
        let gate_before = tx.team_gate(&imp_id).await.unwrap();
        assert_eq!(gate_before["phase"], "needs_decision");
        assert_eq!(gate_before["pending_phase"], "implementing");

        facts.sessions.insert(
            imp_key.into(),
            json!({"online": true, "synced": true, "state": "idle", "turn": 1}),
        );
        let t0 = tx.team_time().await.unwrap();
        tx.team_advance(&cipher, &facts, &gate_before, t0)
            .await
            .unwrap();
        let gate_mid = tx.team_gate(&imp_id).await.unwrap();
        assert!(
            gate_mid["stalled_at"].is_null(),
            "needs_decision must not accumulate stalled_at"
        );

        // Advance again 11 minutes later -> gate must STILL be needs_decision, no nudge, no end!
        tx.team_advance(&cipher, &facts, &gate_mid, t0 + 660_000)
            .await
            .unwrap();
        let gate_after = tx.team_gate(&imp_id).await.unwrap();
        assert_eq!(
            gate_after["phase"], "needs_decision",
            "needs_decision gate must still be open after >10 minutes"
        );
        assert!(gate_after["stalled_at"].is_null());
        let nudges: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.cli_team_mail WHERE wid=app.current_wid() AND run_id=$1 AND recipient=$2 AND type='notice'",
        )
        .bind(&run)
        .bind(format!("worker:{imp_id}"))
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(nudges, 0, "needs_decision must not nudge worker");
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// T12-1: Idle snapshot with no new frame after stop receipt proceeds;
//        running snapshot after stop receipt blocks launch and re-stops.
// ============================================================================
#[tokio::test]
async fn handoff_proceeds_on_idle_without_new_frame_and_restops_if_running_returns() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[17; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut facts = base_facts();

        // Part A: Last frame before stop is idle; no new frame arrives after stop receipt -> still proceeds!
        let started = tx
            .team_call(
                &lead_call(
                    "t12-1-start-a",
                    "start",
                    json!({"agent": "agy", "title": "任务A", "body": "原任务A"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&started["data"], "runId").to_owned();
        let key_a = "dev:agy:t12-1-a";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": key_a, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        seed_session_row(&mut tx, key_a, "agy", "t12-1-a", "idle").await;
        // Idle frame with no new frame after stop_session reply.
        facts.sessions.insert(
            key_a.into(),
            json!({"online": true, "synced": true, "state": "idle", "turn": 1}),
        );
        let ho_a = tx
            .team_call(
                &lead_call("t12-1-ho-a", "handoff", json!({"worker": "agy-1", "to": "codex"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(ho_a["ok"], true);
        let new_a = tx.team_worker(&run, "codex-1").await.unwrap();
        let stop_a = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        tx.team_settle(&cipher, stop_a, &json!({"ok": true, "stopped": true}))
            .await
            .unwrap();

        // Sweep with the exact same idle snapshot (no new frame) -> must proceed and launch!
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        assert!(
            !tx.team_task(s(&new_a, "id")).await.unwrap().is_null(),
            "idle snapshot without a new frame after stop receipt must proceed"
        );
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": "dev:codex:t12-1-a2", "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;

        // Part B: Stop receipt arrives, then a new frame reports state=running -> must NOT launch and must re-stop!
        let started_b = tx
            .team_call(
                &lead_call(
                    "t12-1-start-b",
                    "start",
                    json!({"agent": "claude", "title": "任务B", "body": "原任务B"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert!(
            started_b["ok"] == true || started_b["uncertain"] == true,
            "{started_b}"
        );
        let key_b = "dev:claude:t12-1-b";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": key_b, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        seed_session_row(&mut tx, key_b, "claude", "t12-1-b", "idle").await;
        facts.sessions.insert(
            key_b.into(),
            json!({"online": true, "synced": true, "state": "idle", "turn": 1}),
        );
        let ho_b = tx
            .team_call(
                &lead_call("t12-1-ho-b", "handoff", json!({"worker": "claude-1", "to": "pi"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(ho_b["ok"], true);
        let new_b = tx.team_worker(&run, "pi-1").await.unwrap();
        let stop_b = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        assert_eq!(stop_b.operation["id"], "handoff-stop:t12-1-ho-b:0");
        tx.team_settle(&cipher, stop_b, &json!({"ok": true, "stopped": true}))
            .await
            .unwrap();

        // Snapshot now reports running after stop receipt -> must NOT launch and must stage a new handoff-stop (after >= 2s interval)!
        let past_stop_b = tx.team_time().await.unwrap() - 2_500;
        sqlx::query(
            "UPDATE app.cli_team_handoffs SET last_stop_at=$1 WHERE wid=app.current_wid() AND request_id='t12-1-ho-b'",
        )
        .bind(past_stop_b)
        .execute(tx.connection())
        .await
        .unwrap();
        facts.sessions.get_mut(key_b).unwrap()["state"] = "running".into();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        assert!(
            tx.team_task(s(&new_b, "id")).await.unwrap().is_null(),
            "running snapshot after stop receipt must block launch"
        );
        let restop = tx
            .team_claim(&cipher, false, false)
            .await
            .unwrap()
            .expect("running snapshot after stop receipt must trigger a new handoff-stop");
        assert_eq!(restop.operation["id"], "handoff-stop:t12-1-ho-b:1");
        assert_eq!(restop.operation["force"], true);
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// T12-2: Historical unknown op + paused queued user message do not block handoff
//        (and paused queue stays intact); post-stop in-flight send blocks until done.
// ============================================================================
#[tokio::test]
async fn handoff_ignores_unknown_op_and_paused_queue_but_waits_for_post_stop_send() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[18; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut facts = base_facts();

        let started = tx
            .team_call(
                &lead_call(
                    "t12-2-start",
                    "start",
                    json!({"agent": "agy", "title": "任务", "body": "原任务"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&started["data"], "runId").to_owned();
        let old_key = "dev:agy:t12-2";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": old_key, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        seed_session_row(&mut tx, old_key, "agy", "t12-2", "idle").await;
        sqlx::query(
            "INSERT INTO app.cli_agent_workbench(wid,id,session_key,created_at,updated_at)
             VALUES(app.current_wid(),'wb-t12-2',$1,1,1) ON CONFLICT DO NOTHING",
        )
        .bind(old_key)
        .execute(tx.connection())
        .await
        .unwrap();
        // Historical unknown op from an earlier disconnect + paused queue with a user pending message.
        let before = tx.team_time().await.unwrap() - 10_000;
        sqlx::query(
            "INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
             VALUES(app.current_wid(),'op-old-unk','dev',$1,'send','{}','unknown','user',$2)",
        )
        .bind(old_key)
        .bind(before)
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_queue_state(wid,workbench_id,session_key,paused,pause_reason,updated_at)
             VALUES(app.current_wid(),'wb-t12-2',$1,1,'stopped',$2)
             ON CONFLICT(wid,workbench_id) DO UPDATE SET paused=1,pause_reason='stopped',updated_at=$2",
        )
        .bind(old_key)
        .bind(before)
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_outbox(wid,id,workbench_id,session_key,seq,client_message_id,request_id,body,delivery,status,version,created_at,updated_at)
             VALUES(app.current_wid(),'ob-user-paused','wb-t12-2',$1,1,'cm-u1','rq-u1','{}','queue','pending',1,$2,$2)",
        )
        .bind(old_key)
        .bind(before)
        .execute(tx.connection())
        .await
        .unwrap();
        facts.sessions.insert(
            old_key.into(),
            json!({"online": true, "synced": true, "state": "idle", "turn": 1}),
        );

        let handed = tx
            .team_call(
                &lead_call("t12-2-ho", "handoff", json!({"worker": "agy-1", "to": "codex"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(handed["ok"], true);
        let new_w = tx.team_worker(&run, "codex-1").await.unwrap();

        let stop_job = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        let stop_issued_at = tx.team_time().await.unwrap();
        // Record the stop_session op and binding as D25 does.
        let stop_action = action::request(&stop_job.operation);
        sqlx::query(
            "INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at,finished_at)
             VALUES(app.current_wid(),'op-ho-stop','dev',$1,'stop_session','{\"force\":true}','succeeded','team',$2,$2)",
        )
        .bind(old_key)
        .bind(stop_issued_at)
        .execute(tx.connection())
        .await
        .unwrap();
        tx.cli_bind_team_effect(&stop_action, Some("op-ho-stop"), None, false)
            .await
            .unwrap();
        tx.team_settle(&cipher, stop_job, &json!({"ok": true, "stopped": true}))
            .await
            .unwrap();

        // Insert a NEW in-flight send created AFTER stop_session was issued -> must block launch!
        sqlx::query(
            "INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
             VALUES(app.current_wid(),'op-post-send','dev',$1,'send','{}','sent','user',$2)",
        )
        .bind(old_key)
        .bind(stop_issued_at + 10)
        .execute(tx.connection())
        .await
        .unwrap();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        assert!(
            tx.team_task(s(&new_w, "id")).await.unwrap().is_null(),
            "in-flight send created after stop_session must block handoff launch"
        );

        // Once the post-stop send finishes, historical unknown op + paused queued message must NOT block handoff!
        sqlx::query(
            "UPDATE app.cli_agent_ops SET status='succeeded',finished_at=$1 WHERE id='op-post-send'",
        )
        .bind(stop_issued_at + 20)
        .execute(tx.connection())
        .await
        .unwrap();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        assert!(
            !tx.team_task(s(&new_w, "id")).await.unwrap().is_null(),
            "historical unknown op and paused queue must not block handoff"
        );

        // The paused user message must remain preserved and paused (neither deleted nor sent).
        let (ob_status, q_paused): (String, i64) = sqlx::query_as(
            "SELECT o.status, q.paused FROM app.cli_agent_outbox o
             JOIN app.cli_agent_queue_state q USING(wid,workbench_id)
             WHERE o.wid=app.current_wid() AND o.id='ob-user-paused'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!((ob_status.as_str(), q_paused), ("pending", 1));
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// T13-1: Handoff unknown stop blocks while lookup_attempts=0, reissues force
//        stop after lookup_attempts>=1, and ignores late failure receipts.
// ============================================================================
#[tokio::test]
async fn t13_1_handoff_unknown_stop_after_lookup_reissues_force_and_ignores_late_failure() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[21; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut facts = base_facts();

        let started = tx
            .team_call(
                &lead_call(
                    "t13-1-start",
                    "start",
                    json!({"agent": "agy", "title": "任务", "body": "原任务"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&started["data"], "runId").to_owned();
        let old_key = "dev:agy:t13-1";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": old_key, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        seed_session_row(&mut tx, old_key, "agy", "t13-1", "running").await;
        facts.sessions.insert(
            old_key.into(),
            json!({"online": true, "synced": true, "state": "running", "turn": 1}),
        );

        let handed = tx
            .team_call(
                &lead_call("t13-1-ho", "handoff", json!({"worker": "agy-1", "to": "codex"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(handed["ok"], true);
        let new_w = tx.team_worker(&run, "codex-1").await.unwrap();

        // Attempt 0 becomes unknown (e.g. device disconnected mid-stop), lookup_attempts=0.
        let stop0 = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        assert_eq!(stop0.operation["id"], "handoff-stop:t13-1-ho:0");
        tx.team_settle(&cipher, stop0, &json!({"ok": false, "uncertain": true}))
            .await
            .unwrap();

        // Even after >= 2s, while lookup_attempts=0 it is still inflight -> must NOT stage attempt 1.
        let past = tx.team_time().await.unwrap() - 5_000;
        sqlx::query(
            "UPDATE app.cli_team_handoffs SET last_stop_at=$1,created_at=$1 WHERE wid=app.current_wid() AND request_id='t13-1-ho'",
        )
        .bind(past)
        .execute(tx.connection())
        .await
        .unwrap();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        assert!(
            tx.team_claim(&cipher, false, false).await.unwrap().is_none(),
            "unknown stop with lookup_attempts=0 must still be treated as inflight"
        );

        // Lookup runs once (lookup_attempts=1) and still returns uncertain.
        let lookup1 = tx.team_claim(&cipher, true, false).await.unwrap().unwrap();
        tx.team_settle(&cipher, lookup1, &json!({"ok": false, "uncertain": true}))
            .await
            .unwrap();

        // Also claim an in-flight lookup for attempt 0 that will arrive late after attempt 1 succeeds.
        sqlx::query("UPDATE app.cli_team_effects SET due_ms=0 WHERE wid=app.current_wid() AND operation='stop'")
            .execute(tx.connection())
            .await
            .unwrap();
        let late_lookup = tx.team_claim(&cipher, true, false).await.unwrap().unwrap();
        assert_eq!(late_lookup.operation["id"], "handoff-stop:t13-1-ho:0");

        // Now sweep (with >=2s elapsed and lookup_attempts>=1) MUST stage a new force stop (attempt 1)!
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        let stop1 = tx
            .team_claim(&cipher, false, false)
            .await
            .unwrap()
            .expect("unknown stop after lookup must allow handoff to issue a new force stop");
        assert_eq!(stop1.operation["id"], "handoff-stop:t13-1-ho:1");
        assert_eq!(stop1.operation["force"], true);

        // Attempt 1 succeeds -> stop_confirmed_at set, failure NULL.
        tx.team_settle(&cipher, stop1, &json!({"ok": true, "stopped": true}))
            .await
            .unwrap();

        // Late failed receipt from attempt 0 arrives -> must NOT overwrite failure or stop_confirmed_at!
        tx.team_settle(
            &cipher,
            late_lookup,
            &json!({"ok": false, "status": "failed", "sourceKey": "handoff-stop:t13-1-ho:0", "key": old_key, "error": "旧回执失败"}),
        )
        .await
        .unwrap();
        let (confirmed_at, failure): (Option<i64>, Option<String>) = sqlx::query_as(
            "SELECT stop_confirmed_at, failure FROM app.cli_team_handoffs WHERE wid=app.current_wid() AND request_id='t13-1-ho'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert!(confirmed_at.is_some(), "late receipt must not clear stop_confirmed_at");
        assert!(failure.is_none(), "late receipt must not write failure: {failure:?}");

        // Snapshot shows stopped -> handoff proceeds and launches codex-1!
        facts.sessions.get_mut(old_key).unwrap()["state"] = "stopped".into();
        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        assert!(
            !tx.team_task(s(&new_w, "id")).await.unwrap().is_null(),
            "handoff must advance and launch replacement worker"
        );
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// T13-2: Stop reply with ok:true and stopped:false is treated as failure and
//        never sets stop_confirmed_at.
// ============================================================================
#[tokio::test]
async fn t13_2_handoff_stop_ok_true_stopped_false_treated_as_failed() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[22; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut facts = base_facts();

        let started = tx
            .team_call(
                &lead_call(
                    "t13-2-start",
                    "start",
                    json!({"agent": "agy", "title": "任务", "body": "原任务"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&started["data"], "runId").to_owned();
        let old_key = "dev:agy:t13-2";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": old_key, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        seed_session_row(&mut tx, old_key, "agy", "t13-2", "running").await;
        facts.sessions.insert(
            old_key.into(),
            json!({"online": true, "synced": true, "state": "stopped", "turn": 1}),
        );

        let handed = tx
            .team_call(
                &lead_call("t13-2-ho", "handoff", json!({"worker": "agy-1", "to": "codex"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(handed["ok"], true);
        let new_w = tx.team_worker(&run, "codex-1").await.unwrap();

        let stop_job = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        let effect_key = EffectKey::new(TOPIC, s(&stop_job.operation, "id"), "stop", 0).unwrap();
        tx.team_settle(&cipher, stop_job, &json!({"ok": true, "stopped": false}))
            .await
            .unwrap();

        let confirmed_at: Option<i64> = sqlx::query_scalar(
            "SELECT stop_confirmed_at FROM app.cli_team_handoffs WHERE wid=app.current_wid() AND request_id='t13-2-ho'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert!(
            confirmed_at.is_none(),
            "ok:true with stopped:false must not write stop_confirmed_at"
        );
        let outbox_state: String = sqlx::query_scalar(
            "SELECT state FROM app.outbox WHERE wid=app.current_wid() AND effect_key=$1",
        )
        .bind(effect_key.as_str())
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(
            outbox_state, "failed",
            "ok:true with stopped:false must settle outbox as failed"
        );

        make_run_due(&mut tx, &run).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        assert!(
            tx.team_task(s(&new_w, "id")).await.unwrap().is_null(),
            "handoff must not launch when stop returned stopped:false"
        );
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// T13-3: Handoff re-stop has max 5 retries and >= 2s interval; exhausting the
//        cap rolls back as unconfirmed-stop failure so user can handoff again.
// ============================================================================
#[tokio::test]
async fn t13_3_handoff_restop_respects_two_second_interval_and_five_retry_cap() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[23; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut facts = base_facts();

        let started = tx
            .team_call(
                &lead_call(
                    "t13-3-start",
                    "start",
                    json!({"agent": "agy", "title": "任务", "body": "原任务"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&started["data"], "runId").to_owned();
        let old_key = "dev:agy:t13-3";
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "sessionKey": old_key, "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "sent"})
            }
        })
        .await;
        seed_session_row(&mut tx, old_key, "agy", "t13-3", "running").await;
        facts.sessions.insert(
            old_key.into(),
            json!({"online": true, "synced": true, "state": "running", "turn": 1}),
        );

        let handed = tx
            .team_call(
                &lead_call("t13-3-ho", "handoff", json!({"worker": "agy-1", "to": "codex"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(handed["ok"], true);

        // Initial stop attempt 0 fails immediately.
        let stop0 = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        assert_eq!(stop0.operation["id"], "handoff-stop:t13-3-ho:0");
        tx.team_settle(&cipher, stop0, &json!({"ok": false, "status": "failed", "error": "still running"}))
            .await
            .unwrap();

        // Consecutive sweeps within < 2 seconds must NOT stage attempt 1.
        for _ in 0..4 {
            make_run_due(&mut tx, &run).await;
            tx.team_sweep(&cipher, &facts).await.unwrap();
        }
        assert!(
            tx.team_claim(&cipher, false, false).await.unwrap().is_none(),
            "consecutive sweeps within 2s interval must not stage a re-stop"
        );
        let attempts_early: i32 = sqlx::query_scalar(
            "SELECT stop_attempts FROM app.cli_team_handoffs WHERE wid=app.current_wid() AND request_id='t13-3-ho'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(attempts_early, 0);

        // Advance >= 2s for each retry 1..=5; each fails -> consecutive sweeps never exceed cap.
        for expected in 1..=5_i32 {
            let past = tx.team_time().await.unwrap() - 2_500;
            sqlx::query(
                "UPDATE app.cli_team_handoffs SET last_stop_at=$1 WHERE wid=app.current_wid() AND request_id='t13-3-ho'",
            )
            .bind(past)
            .execute(tx.connection())
            .await
            .unwrap();
            // Even multiple rapid sweeps stage only one attempt.
            for _ in 0..3 {
                make_run_due(&mut tx, &run).await;
                tx.team_sweep(&cipher, &facts).await.unwrap();
            }
            let job = tx
                .team_claim(&cipher, false, false)
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("retry {expected} must be staged after 2s interval"));
            assert_eq!(job.operation["id"], format!("handoff-stop:t13-3-ho:{expected}"));
            assert!(
                tx.team_claim(&cipher, false, false).await.unwrap().is_none(),
                "must not stage duplicate stop for attempt {expected}"
            );
            tx.team_settle(&cipher, job, &json!({"ok": false, "status": "failed", "error": "still running"}))
                .await
                .unwrap();
        }

        // After retry 5 fails, consecutive sweeps must NOT stage attempt 6; handoff rolls back as failed.
        let past = tx.team_time().await.unwrap() - 2_500;
        sqlx::query(
            "UPDATE app.cli_team_handoffs SET last_stop_at=$1 WHERE wid=app.current_wid() AND request_id='t13-3-ho'",
        )
        .bind(past)
        .execute(tx.connection())
        .await
        .unwrap();
        for _ in 0..4 {
            make_run_due(&mut tx, &run).await;
            tx.team_sweep(&cipher, &facts).await.unwrap();
        }
        let stop_effects_left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.cli_team_effects WHERE wid=app.current_wid() AND run_id=$1 AND operation='stop'",
        )
        .bind(&run)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(
            stop_effects_left, 0,
            "must never stage a 6th re-stop after exhausting 5 retries"
        );
        let total_handoff_stops: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.outbox WHERE wid=app.current_wid() AND kind='cli.team' AND starts_with(payload_ref,'handoff-stop:t13-3-ho:')",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(
            total_handoff_stops, 6,
            "must have initial stop (0) plus at most 5 retries (1..=5)"
        );
        let (ho_status, final_attempts): (String, i32) = sqlx::query_as(
            "SELECT status, stop_attempts FROM app.cli_team_handoffs WHERE wid=app.current_wid() AND request_id='t13-3-ho'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(ho_status, "failed", "exhausting 5 retries must fail and roll back handoff");
        assert_eq!(final_attempts, 5);

        // Old worker is rolled back to failed with canHandoff=true, so user can handoff again.
        let old_w = tx.team_worker(&run, "agy-1").await.unwrap();
        assert_eq!(old_w["status"], "failed");
        assert!(old_w["review_replaced_by"].is_null());
        let run_row = sqlx::query_scalar::<_, V>(
            "SELECT to_jsonb(r) FROM app.cli_team_runs r WHERE wid=app.current_wid() AND id=$1",
        )
        .bind(&run)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        let view = tx.team_view(&run_row, &cipher, &facts, false).await.unwrap();
        let old_view = view["workers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["name"] == "agy-1")
            .unwrap();
        assert_eq!(old_view["canHandoff"], true);

        let ho2 = tx
            .team_call(
                &lead_call("t13-3-ho2", "handoff", json!({"worker": "agy-1", "to": "claude"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(ho2["ok"], true, "user must be able to handoff again after retry cap rollback");
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// T19-1: Replaced worker never enters candidate pool, cannot be selected by
//        --reuse auto / --reuse <poolId>, and replacement worker never reuses
//        the replaced worker's session (always launches fresh).
// ============================================================================
#[tokio::test]
async fn t19_1_replaced_worker_excluded_from_pool_and_replacement_never_reuses_old_session() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[29; 32]).unwrap();
        let mut facts = base_facts();
        facts.devices[0]["teamResumeV1"] = json!(true);

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let now = tx.team_time().await.unwrap();
        seed_session_row(&mut tx, "dev:pi:lead", "pi", "lead", "running").await;
        seed_session_row(&mut tx, "dev:codex:old-s", "codex", "old-s", "idle").await;

        // Run 1: codex-1 reports success so it enters the candidate pool.
        let r1 = tx
            .team_call(
                &lead_call(
                    "t19-1-s1",
                    "start",
                    json!({
                        "agent": "codex",
                        "role": "实现",
                        "area": "teams/handoff",
                        "title": "实现换人逻辑",
                        "body": "原任务内容",
                        "runTitle": "第一场"
                    }),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run1 = s(&r1["data"], "runId").to_owned();
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "ref": "codex:old-s", "sessionKey": "dev:codex:old-s", "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "delivered"})
            }
        })
        .await;
        // Mark the task mail read as the worker would when running `nex task`, so no unread
        // pending/delivered mail blocks pool delivery eligibility, and keep worker session idle.
        sqlx::query("UPDATE app.cli_team_mail SET status='read',read_at=$1 WHERE wid=app.current_wid() AND run_id=$2")
            .bind(now)
            .bind(&run1)
            .execute(tx.connection())
            .await
            .unwrap();
        let rep1 = tx
            .team_call(
                &worker_call(
                    "codex:old-s",
                    "t19-1-rep1",
                    "report",
                    json!({"outcome": "succeeded", "brief": "第一阶段交付", "body": "已完成第一阶段"}),
                ),
                &worker_facts(&facts, "codex:old-s"),
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(rep1["ok"], true);
        // Settle the worker->lead report mail so no pending mail or effect blocks pool entry.
        let _ = claim_and_settle_all(&mut tx, &cipher, |_| json!({"ok": true, "status": "delivered"})).await;
        sqlx::query("UPDATE app.cli_team_mail SET status='read',read_at=$1 WHERE wid=app.current_wid() AND run_id=$2")
            .bind(tx.team_time().await.unwrap())
            .bind(&run1)
            .execute(tx.connection())
            .await
            .unwrap();
        let done1 = tx
            .team_call(
                &lead_call("t19-1-done1", "done", json!({"text": "第一场收尾"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(done1["ok"], true);
        let pool_list1 = tx
            .team_call(
                &lead_call("t19-1-pool1", "pool", json!({"action": "list"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let pool_id = s(&pool_list1["data"]["pool"][0], "poolWorkerId").to_owned();
        assert!(
            pool_id.starts_with('W'),
            "finished verified worker must be registered in pool: {pool_list1}"
        );
        // Settle any finish-time stop effects (none for pooled worker).
        let _ = claim_and_settle_all(&mut tx, &cipher, |_| json!({"ok": true, "stopped": true})).await;

        // Run 2: resume that pooled codex worker via --reuse <pool_id>, then hand it off to another codex worker.
        facts.sessions.insert(
            "dev:codex:old-s".into(),
            json!({"state": "idle", "online": true, "synced": true, "workerSpace": true}),
        );
        let r2 = tx
            .team_call(
                &lead_call(
                    "t19-1-s2",
                    "start",
                    json!({
                        "agent": "codex",
                        "role": "实现",
                        "area": "teams/handoff",
                        "reuse": pool_id,
                        "title": "继续实现换人逻辑",
                        "body": "第二场任务说明",
                        "runTitle": "第二场"
                    }),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run2 = s(&r2["data"], "runId").to_owned();
        let mut resumed_binding = String::new();
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                let bid = s(&op["args"]["team"]["resume"], "bindingId").to_owned();
                resumed_binding = bid.clone();
                json!({"ok": true, "ref": "codex:old-s", "sessionKey": "dev:codex:old-s", "cwd": "/repo", "teamBindingId": bid})
            } else {
                json!({"ok": true, "status": "delivered"})
            }
        })
        .await;
        assert!(!resumed_binding.is_empty(), "run2 must resume pooled worker");
        facts.sessions.insert(
            "dev:codex:old-s".into(),
            json!({"state": "running", "online": true, "synced": true, "teamBindingId": resumed_binding}),
        );

        // Handoff codex-1 -> codex-2 (same engine/role/cwd): must disable pool entry AND launch fresh (no resume).
        let handed = tx
            .team_call(
                &lead_call("t19-1-ho", "handoff", json!({"worker": "codex-1", "to": "codex"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(handed["ok"], true);
        assert_eq!(handed["data"]["worker"], "codex-2");

        // Pool entry for the replaced worker's session must immediately be disabled & removed.
        let pool_row: (String, bool) = sqlx::query_as(
            "SELECT state, removed FROM app.cli_team_worker_pool WHERE wid=app.current_wid() AND id=$1",
        )
        .bind(&pool_id)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(
            pool_row,
            ("disabled".into(), true),
            "replaced worker's pool row must be disabled and removed"
        );

        // Confirm stop of old session -> sweep -> replacement codex-2 starts.
        let stop_job = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        assert_eq!(stop_job.operation["op"], "stop");
        assert_eq!(stop_job.operation["force"], true);
        tx.team_settle(&cipher, stop_job, &json!({"ok": true, "stopped": true}))
            .await
            .unwrap();
        facts.sessions.insert(
            "dev:codex:old-s".into(),
            json!({"state": "stopped", "online": true, "synced": true}),
        );
        make_run_due(&mut tx, &run2).await;
        tx.team_sweep(&cipher, &facts).await.unwrap();

        let launch_job = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        assert_eq!(launch_job.operation["op"], "start");
        assert_eq!(launch_job.operation["workerName"], "codex-2");
        assert!(
            launch_job.operation["args"]["team"].get("resume").is_none(),
            "handoff replacement must NEVER reuse/resume the replaced worker's session: {}",
            launch_job.operation
        );
        tx.team_settle(
            &cipher,
            launch_job,
            &json!({"ok": true, "ref": "codex:new-s", "sessionKey": "dev:codex:new-s", "cwd": "/repo"}),
        )
        .await
        .unwrap();
        let _ = claim_and_settle_all(&mut tx, &cipher, |_| json!({"ok": true, "status": "delivered"})).await;

        // Replacement reports & run2 finishes -> replaced worker's old session still MUST NOT appear in pool
        // and cannot be selected by --reuse <pool_id>.
        seed_session_row(&mut tx, "dev:codex:new-s", "codex", "new-s", "idle").await;
        let rep2 = tx
            .team_call(
                &worker_call(
                    "codex:new-s",
                    "t19-1-rep2",
                    "report",
                    json!({"outcome": "succeeded", "brief": "接手完成", "body": "已完成全部任务"}),
                ),
                &worker_facts(&facts, "codex:new-s"),
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(rep2["ok"], true);
        let done2 = tx
            .team_call(
                &lead_call("t19-1-done2", "done", json!({"text": "第二场完成"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(done2["ok"], true);

        // Neither pool list nor explicit --reuse <old pool_id> can select the replaced worker.
        let pool_after = tx
            .team_call(
                &lead_call("t19-1-pool2", "pool", json!({"action": "list"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let ids: Vec<&str> = pool_after["data"]["pool"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p["poolWorkerId"].as_str())
            .collect();
        assert!(
            !ids.contains(&pool_id.as_str()),
            "replaced worker {pool_id} must not appear in pool list: {pool_after}"
        );
        let reuse_old = tx
            .team_call(
                &lead_call(
                    "t19-1-s3",
                    "start",
                    json!({
                        "agent": "codex",
                        "role": "实现",
                        "area": "teams/handoff",
                        "reuse": pool_id,
                        "title": "第三次任务",
                        "body": "尝试复用被换下的工人",
                        "runTitle": "第三场"
                    }),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(
            reuse_old["ok"], false,
            "explicit --reuse of replaced worker must be rejected: {reuse_old}"
        );

        // Even a non-pooled worker from run1 that gets replaced cannot enter pool via history or finish.
        let _ = (run1, now);
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// T19-2: Confirmed-stop gate applies equally to resumed workers from the pool:
//        replacement worker MUST NOT start before old resumed session stop is
//        confirmed (and team_authorize_stop authorizes the handoff stop on a
//        resumed pooled session).
// ============================================================================
#[tokio::test]
async fn t19_2_resumed_worker_handoff_waits_for_confirmed_stop_before_launch() {
    async fn scenario(db: Database) {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[30; 32]).unwrap();
        let mut facts = base_facts();
        facts.devices[0]["teamResumeV1"] = json!(true);

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let dev_socket = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
             VALUES(app.current_wid(),'dev','personal','local-owner','Mac','macos','1','bound','[]',1,1,$1)",
        )
        .bind(dev_socket)
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_links(wid,device_id,socket) VALUES(app.current_wid(),'dev',$1)",
        )
        .bind(dev_socket)
        .execute(tx.connection())
        .await
        .unwrap();
        seed_session_row(&mut tx, "dev:pi:lead", "pi", "lead", "running").await;
        seed_session_row(&mut tx, "dev:codex:pooled-1", "codex", "pooled-1", "idle").await;

        // Seed a finished run1 + available pool entry, then resume it in run2.
        sqlx::query(
            "INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at,finished_at)
             VALUES(app.current_wid(),'r-old','dev:pi:lead','dev','old','/repo','{}','finished',10,40,40),
                   (app.current_wid(),'r-new','dev:pi:lead','dev','new','/repo','{}','active',50,50,NULL)",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,role,title,permissions,status,created_at,updated_at,pool_worker_id,source_worker_id,reuse_mode,binding_id)
             VALUES(app.current_wid(),'w-old','r-old','codex-1','codex','dev','dev:codex:pooled-1','/repo','实现','old','full','active',10,40,'W0000000099',NULL,'fresh',NULL),
                   (app.current_wid(),'w-cur','r-new','codex-1','codex','dev','dev:codex:pooled-1','/repo','实现','new','full','active',50,50,'W0000000099','w-old','resume','bind-99')",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,role,title,spec,launch_json,after_json,status,rounds,created_at,updated_at)
             VALUES(app.current_wid(),'t-new','r-new','w-cur','实现','new',$1,'{\"inTarget\":\"here\"}','[]','running',1,50,50)",
        )
        .bind(cipher.encrypt("接手前的原任务").unwrap())
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,start_op_id,status,created_at,updated_at)
             VALUES(app.current_wid(),'d-new','t-new','w-cur','op-s','running',50,50)",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_team_worker_pool(wid,id,lead_key,source_worker_id,session_key,checkpoint_at,privacy_epoch,state,reserved_worker_id,updated_at,expires_at)
             VALUES(app.current_wid(),'W0000000099','dev:pi:lead','w-old','dev:codex:pooled-1',1,0,'bound','w-cur',50,9007199254740991)",
        )
        .execute(tx.connection())
        .await
        .unwrap();

        facts.sessions.insert(
            "dev:codex:pooled-1".into(),
            json!({"state": "running", "online": true, "synced": true, "managed": true, "teamBindingId": "bind-99"}),
        );

        // Initiate handoff on the resumed worker.
        let handed = tx
            .team_call(
                &lead_call("t19-2-ho", "handoff", json!({"worker": "codex-1", "to": "claude"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(handed["ok"], true);
        assert_eq!(handed["data"]["worker"], "claude-1");

        // Sweep BEFORE stop is confirmed: must NOT launch claude-1.
        make_run_due(&mut tx, "r-new").await;
        tx.team_sweep(&cipher, &facts).await.unwrap();
        let new_w = tx.team_worker("r-new", "claude-1").await.unwrap();
        assert!(
            tx.team_task(s(&new_w, "id")).await.unwrap().is_null(),
            "replacement must not be scheduled before resumed old session stop is confirmed"
        );

        // Claim stop effect and verify team_authorize admits stopping this pooled/resumed session.
        let stop_job = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        assert_eq!(stop_job.operation["op"], "stop");
        assert_eq!(stop_job.operation["sessionKey"], "dev:codex:pooled-1");
        let live = json!({
            "devices": [{"id": "dev", "online": true, "syncing": false, "generation": dev_socket.to_string()}],
            "sessions": {
                "dev:codex:pooled-1": {
                    "key": "dev:codex:pooled-1",
                    "deviceId": "dev",
                    "engine": "codex",
                    "nativeId": "pooled-1",
                    "generation": dev_socket.to_string(),
                    "synced": true,
                    "online": true,
                    "managed": true,
                    "sessionGeneration": Uuid::new_v4().to_string(),
                    "state": "running",
                    "accountId": null,
                    "turn": 0
                }
            }
        });
        let action = action::request(&stop_job.operation);
        // Authorize via trusted job context.
        let job_ctx = test_context(db.wid, Principal::Job("teams".into())).await;
        tx.commit().await.unwrap();
        let job_fence = job_ctx.claim(&store, &call()).await.unwrap();
        let mut jtx = store.write(&job_ctx, &job_fence).await.unwrap();
        jtx.team_authorize(&stop_job.operation, &action, &live)
            .await
            .expect("team_authorize must allow handoff stop of resumed pooled worker");

        // Even after stop receipt arrives, while live snapshot still shows running -> still do NOT launch!
        jtx.team_settle(&cipher, stop_job, &json!({"ok": true, "stopped": true}))
            .await
            .unwrap();
        make_run_due(&mut jtx, "r-new").await;
        jtx.team_sweep(&cipher, &facts).await.unwrap();
        assert!(
            jtx.team_task(s(&new_w, "id")).await.unwrap().is_null(),
            "must not launch replacement while snapshot still reports resumed session running"
        );

        // Next stop retry settles + snapshot now confirms stopped -> replacement launches exactly once.
        let retry_past = jtx.team_time().await.unwrap() - 2_500;
        sqlx::query("UPDATE app.cli_team_handoffs SET last_stop_at=$1 WHERE wid=app.current_wid() AND request_id='t19-2-ho'")
            .bind(retry_past)
            .execute(jtx.connection())
            .await
            .unwrap();
        make_run_due(&mut jtx, "r-new").await;
        jtx.team_sweep(&cipher, &facts).await.unwrap();
        let stop_retry = jtx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        assert_eq!(stop_retry.operation["op"], "stop");
        jtx.team_settle(&cipher, stop_retry, &json!({"ok": true, "stopped": true}))
            .await
            .unwrap();

        facts.sessions.insert(
            "dev:codex:pooled-1".into(),
            json!({"state": "stopped", "online": true, "synced": true}),
        );
        make_run_due(&mut jtx, "r-new").await;
        jtx.team_sweep(&cipher, &facts).await.unwrap();

        let launch = jtx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        assert_eq!(launch.operation["op"], "start");
        assert_eq!(launch.operation["workerName"], "claude-1");
        assert!(jtx.team_claim(&cipher, false, false).await.unwrap().is_none());
        jtx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

// ============================================================================
// T19-3: Bot dispatch auto-completion (04519bebf) MUST NOT treat a task with an
//        in-flight worker handoff as completed, and `nex done` rejects finishing
//        while a handoff is in flight.
// ============================================================================
#[tokio::test]
async fn t19_3_bot_dispatch_auto_completion_does_not_close_during_handoff() {
    use core_domain::domains::{
        groups::{Admission, Bot, Delivery, PendingAnswer, Reader, Runtime},
        todos::Pending,
    };
    struct StubInputs;
    impl Reader<PgWrite> for StubInputs {
        fn bot<'a>(&'a self, _: &'a mut PgWrite, b: &'a str) -> Pending<'a, Bot> {
            Box::pin(async move { Ok(Bot { name: b.to_owned(), external: false, ready: true }) })
        }
        fn joined<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, i64> {
            Box::pin(async { Ok(0) })
        }
    }
    impl Runtime<PgWrite> for StubInputs {
        fn pending_answers<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, Vec<PendingAnswer>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn membership<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str, _: Option<i64>) -> Pending<'a, ()> {
            unreachable!()
        }
        fn ancestors<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, Vec<String>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn start<'a>(&'a self, _: &'a mut PgWrite, _: Delivery<'a>) -> Pending<'a, Admission> {
            unreachable!()
        }
        fn task<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'static str) -> Pending<'a, ()> {
            unreachable!()
        }
        fn dispatch<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'static str, _: V) -> Pending<'a, bool> {
            Box::pin(async { Ok(true) })
        }
        fn erase<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: bool) -> Pending<'a, Vec<String>> {
            Box::pin(async { Ok(vec![]) })
        }
        fn cleanup<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
            unreachable!()
        }
        fn audit<'a>(&'a self, _: &'a mut PgWrite, _: &'static str, _: &'a str, _: V) -> Pending<'a, ()> {
            unreachable!()
        }
        fn public_prose(&self, _: &str) -> String { unreachable!() }
        fn mime(&self, _: &[u8]) -> Result<String> { unreachable!() }
        fn read_file(&self, _: &str, _: &str, _: &str) -> Result<V> { unreachable!() }
    }
    impl BotInputs<PgWrite> for StubInputs {
        fn groups(&self) -> &(dyn Runtime<PgWrite> + 'static) { self }
        fn approval<'a>(&'a self, _: &'a mut PgWrite, _: &'a V) -> InputRef<'a> { Box::pin(async { Ok("a".into()) }) }
        fn notice<'a>(&'a self, _: &'a mut PgWrite, _: &'a V) -> InputRef<'a> { Box::pin(async { Ok("n".into()) }) }
        fn group_card<'a>(&'a self, _: &'a mut PgWrite, _: &'a V) -> InputRef<'a> { Box::pin(async { Ok("g".into()) }) }
        fn save_shot<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a shots::Image) -> InputRef<'a> { Box::pin(async { Ok("s".into()) }) }
        fn answer<'a>(&'a self, _: &'a mut PgWrite, _: &'a V) -> InputRef<'a> { Box::pin(async { Ok("ans".into()) }) }
        fn result<'a>(&'a self, _: &'a mut PgWrite, _: &'a V) -> InputRef<'a> { Box::pin(async { Ok("res".into()) }) }
    }
    static INPUTS: StubInputs = StubInputs;

    async fn scenario(db: Database) {
        let dev_ctx = context(db.wid).await;
        let job_ctx = test_context(db.wid, Principal::Job("teams".into())).await;
        let store = db.store().await;
        let fence = dev_ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &dev_ctx, &fence, HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[31; 32]).unwrap();
        let mut facts = base_facts();

        let mut tx = store.write(&dev_ctx, &fence).await.unwrap();
        seed_session_row(&mut tx, "dev:pi:lead", "pi", "lead", "idle").await;
        seed_session_row(&mut tx, "dev:agy:w1", "agy", "w1", "running").await;

        let started = tx
            .team_call(
                &lead_call(
                    "t19-3-start",
                    "start",
                    json!({"agent": "agy", "title": "实现", "body": "做完功能", "runTitle": "派单换人"}),
                ),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        let run = s(&started["data"], "runId").to_owned();
        claim_and_settle_all(&mut tx, &cipher, |op| {
            if op["op"] == "start" {
                json!({"ok": true, "ref": "agy:w1", "sessionKey": "dev:agy:w1", "cwd": "/repo"})
            } else {
                json!({"ok": true, "status": "delivered"})
            }
        })
        .await;
        let disp_id = seed_bot_dispatch(&mut tx, &run).await;
        let sent_at: i64 = sqlx::query_scalar(
            "SELECT sent_at FROM app.bot_cli_dispatches WHERE wid=app.current_wid() AND id=$1",
        )
        .bind(&disp_id)
        .fetch_one(tx.connection())
        .await
        .unwrap();

        // Start handoff agy-1 -> codex-1 (handoff status='stopping', new worker has no task yet).
        facts.sessions.insert(
            "dev:agy:w1".into(),
            json!({"state": "running", "online": true, "synced": true}),
        );
        let handed = tx
            .team_call(
                &lead_call("t19-3-ho", "handoff", json!({"worker": "agy-1", "to": "codex"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(handed["ok"], true);

        // 1) `nex done` must reject closing the run while handoff is in flight.
        let done_attempt = tx
            .team_call(
                &lead_call("t19-3-done-early", "done", json!({"text": "误收尾"})),
                &facts,
                &cipher,
            )
            .await
            .unwrap();
        assert_eq!(
            done_attempt["ok"], false,
            "nex done must refuse to finish a run with an in-flight handoff: {done_attempt}"
        );

        // Lead finishes its turn -> team_turn queues pending_result on bot_cli_dispatches.
        let now = tx.team_time().await.unwrap();
        sqlx::query(
            "INSERT INTO app.cli_turn_end(wid,session_key,turn,ended_at)
             VALUES(app.current_wid(),'dev:pi:lead',1,$1)",
        )
        .bind(now)
        .execute(tx.connection())
        .await
        .unwrap();
        tx.team_turn(
            &cipher,
            "dev:pi:lead",
            &json!({"turn": 1, "endedAt": now, "reason": "end"}),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        // 2) Under Job context: neither team_due_result nor team_bot_result may auto-close
        //    the dispatch while the linked run has an active handoff (even if run was paused or
        //    somehow marked finished while a handoff row is still requested/stopping/launching).
        let job_fence = job_ctx.claim(&store, &call()).await.unwrap();
        let mut jtx = store.write(&job_ctx, &job_fence).await.unwrap();
        assert!(
            jtx.team_due_result().await.unwrap().is_none(),
            "team_due_result must not pick a dispatch whose run is active with an in-flight handoff"
        );
        assert!(
            !jtx.team_bot_result(
                &INPUTS,
                "dev:pi:lead",
                1,
                sent_at,
                &json!({"reason": "end", "text": "lead ended"}),
                None,
            )
            .await
            .unwrap(),
            "team_bot_result must not auto-complete dispatch while handoff is in flight"
        );

        // Even defensively if run status is not active/paused while a handoff row is still open,
        // the explicit cli_team_handoffs guard still blocks auto-completion.
        sqlx::query("UPDATE app.cli_team_runs SET status='finished',finished_at=$2 WHERE wid=app.current_wid() AND id=$1")
            .bind(&run)
            .bind(now)
            .execute(jtx.connection())
            .await
            .unwrap();
        assert!(
            jtx.team_due_result().await.unwrap().is_none(),
            "team_due_result must still block when an open cli_team_handoffs row exists"
        );
        assert!(
            !jtx.team_bot_result(
                &INPUTS,
                "dev:pi:lead",
                1,
                sent_at,
                &json!({"reason": "end", "text": "lead ended"}),
                None,
            )
            .await
            .unwrap(),
            "team_bot_result must still block when an open cli_team_handoffs row exists"
        );

        // Once handoff settles to done AND run finishes, auto-completion works normally.
        sqlx::query("UPDATE app.cli_team_handoffs SET status='done',updated_at=$1 WHERE wid=app.current_wid() AND request_id='t19-3-ho'")
            .bind(now)
            .execute(jtx.connection())
            .await
            .unwrap();
        let due = jtx.team_due_result().await.unwrap();
        assert!(due.is_some(), "dispatch becomes eligible once run and handoff are finished");
        assert!(
            jtx.team_bot_result(
                &INPUTS,
                "dev:pi:lead",
                1,
                sent_at,
                &json!({"reason": "end", "text": "全部完成"}),
                None,
            )
            .await
            .unwrap()
        );
        let final_status: String = sqlx::query_scalar(
            "SELECT status FROM app.bot_cli_dispatches WHERE wid=app.current_wid() AND id=$1",
        )
        .bind(&disp_id)
        .fetch_one(jtx.connection())
        .await
        .unwrap();
        assert_eq!(final_status, "completed");
        jtx.commit().await.unwrap();
    }
    isolated(scenario).await;
}
