//! PostgreSQL-backed integration tests for mobileNotify root eligibility,
//! unified CLI attention phases, collaboration/pool/park semantics, reply
//! extraction/redaction, push timing, restart freshness, idempotency, and
//! 5,000-session EXPLAIN index usage.
use super::*;
use crate::{
    Store, WriteTx,
    domains::sync_push::Audience,
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};
use core_domain::domains::{
    sync_push::{Client, Registration, now_ms},
    vault::{Masks, VaultKey},
};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const DEVICE: &str = "dev1";
const MAIN: &str = "dev1:pi:main";
const WORKER: &str = "dev1:pi:worker";
const POOLED: &str = "dev1:pi:pooled";
const FORK_DERIVED: &str = "dev1:pi:fork-derived";
const FORK_OP: &str = "dev1:pi:fork-op";
const SIDE: &str = "dev1:pi:side";
const BOT_DISPATCH: &str = "dev1:pi:bot-disp";

async fn seed_base(db: &Database, store: &crate::postgres::PgStore, ctx: &core_domain::access::WorkspaceContext, fence: &core_domain::access::WriteFence, extra: &str) {
    store.enable_apns("cn.example.app");
    let sock = Uuid::new_v4();
    let now = now_ms();
    db.seed(
        store,
        ctx,
        fence,
        &format!(
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
             INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
             INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,created_at)
               VALUES(app.current_wid(),'b1','personal','local-owner','active','助手',1);
             INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
               VALUES(app.current_wid(),'{DEVICE}','personal','local-owner','办公 MacBook','macos','1','bound','[]',1,1,'{sock}');
             INSERT INTO app.cli_links(wid,device_id,socket)
               VALUES(app.current_wid(),'{DEVICE}','{sock}');
             INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,derived,last_activity_at,first_seen_at,updated_at)
               VALUES(app.current_wid(),'{MAIN}','{DEVICE}','pi','main','','/repo','帮我修一下登录页','idle',false,{now},1,{now});
             {extra}"
        ),
    )
    .await;
}

async fn register_ios_device(
    tx: &mut PgWrite,
    cipher: &WorkspaceCipher,
) -> (Uuid, String) {
    let token = "ab".repeat(32);
    let version = Uuid::new_v4();
    let reg = Registration::parse(
        &json!({
            "token": token,
            "platform": "ios",
            "environment": "sandbox",
            "bundleId": "cn.example.app",
            "cliEnabled": true,
            "replyMode": "all",
            "replyBotIds": []
        }),
        "cn.example.app",
    )
    .unwrap();
    let client = Client {
        workspace_id: "ws".into(),
        user_id: "owner".into(),
        owner: true,
        device_id: Some("iphone-1".into()),
    };
    tx.register_push("sess-ios", &client, &reg, cipher, version)
        .await
        .unwrap();
    (version, token)
}

async fn queued_push_events(tx: &mut PgWrite) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT payload_ref::jsonb->>'event' FROM app.outbox
         WHERE wid = app.current_wid() AND kind = 'push'
         ORDER BY due_at ASC, effect_key ASC",
    )
    .fetch_all(tx.connection())
    .await
    .unwrap()
}

fn find_session<'a>(frame: &'a Value, key: &str) -> Option<&'a Value> {
    frame["sessions"]
        .as_array()
        .and_then(|arr| arr.iter().find(|v| v["key"] == key))
}

#[tokio::test]
async fn mobile_roots_exclude_workers_pooled_workers_forks_sides_and_dispatches() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let now = now_ms();
        seed_base(
            &db,
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,derived,last_activity_at,first_seen_at,updated_at) VALUES
                   (app.current_wid(),'{WORKER}','{DEVICE}','pi','worker','','/repo','工人','idle',false,{now},1,{now}),
                   (app.current_wid(),'{POOLED}','{DEVICE}','pi','pooled','','/repo','复用工人','idle',false,{now},1,{now}),
                   (app.current_wid(),'{FORK_DERIVED}','{DEVICE}','pi','fork-derived','','/repo','派生','idle',true,{now},1,{now}),
                   (app.current_wid(),'{FORK_OP}','{DEVICE}','pi','fork-op','','/repo','分叉','idle',false,{now},1,{now}),
                   (app.current_wid(),'{SIDE}','{DEVICE}','pi','side','','/repo','侧聊','idle',false,{now},1,{now}),
                   (app.current_wid(),'{BOT_DISPATCH}','{DEVICE}','pi','bot-disp','','/repo','派活','idle',false,{now},1,{now});
                 INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
                   VALUES(app.current_wid(),'run-1','{MAIN}','{DEVICE}','协作','/repo','{{}}','active',{now},{now});
                 INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at) VALUES
                   (app.current_wid(),'tw-1','run-1','w1','pi','{DEVICE}','{WORKER}','/repo','default','active',{now},{now}),
                   (app.current_wid(),'tw-src','run-1','w2','pi','{DEVICE}','{WORKER}','/repo','default','stopped',{now},{now});
                 INSERT INTO app.cli_team_worker_pool(wid,id,lead_key,source_worker_id,session_key,checkpoint_at,privacy_epoch,state,updated_at,expires_at)
                   VALUES(app.current_wid(),'pool-1','{MAIN}','tw-src','{POOLED}',{now},0,'available',{now},{exp});
                 INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
                   VALUES(app.current_wid(),'op-fork','{DEVICE}','{FORK_OP}','start','{{\"forkFrom\":\"{MAIN}\"}}','succeeded','user',{now});
                 INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,kind,created_at,updated_at)
                   VALUES(app.current_wid(),'wb-side','{SIDE}','{DEVICE}','pi','side',{now},{now});
                 INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at)
                   VALUES(app.current_wid(),'bd-1','b1','{BOT_DISPATCH}','任务','running',{now},{now},{now});",
                exp = now + 600_000,
            ),
        )
        .await;

        let mut tx = store.read(&ctx).await.unwrap();
        let all = vec![
            MAIN.into(),
            WORKER.into(),
            POOLED.into(),
            FORK_DERIVED.into(),
            FORK_OP.into(),
            SIDE.into(),
            BOT_DISPATCH.into(),
        ];
        let roots = tx.cli_mobile_roots(&all).await.unwrap();
        assert!(roots.contains(MAIN), "main session must be a mobile root");
        for excluded in [WORKER, POOLED, FORK_DERIVED, FORK_OP, SIDE, BOT_DISPATCH] {
            assert!(
                !roots.contains(excluded),
                "{excluded} must NOT be a mobile root"
            );
        }
    })
    .await;
}

#[tokio::test]
async fn running_heartbeat_keeps_stable_since_and_skips_attention_rewrite() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        seed_base(&db, &store, &ctx, &fence, "").await;

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let t1 = now_ms();
        // Transition idle -> running writes phase='working', phase_since=t1.
        tx.cli_directory(
            DEVICE,
            &json!({
                "full": false, "seq": 1,
                "upserts": [{"engine":"pi","nativeId":"main","cwd":"/repo","configDir":"","state":"running","title":"测试","lastActivityAt": t1}],
                "removes": []
            }),
        )
        .await
        .unwrap();
        let (phase1, since1, ws1, owner1): (Option<String>, Option<i64>, String, String) =
            sqlx::query_as(
                "SELECT phase, phase_since, workspace_id, owner_user_id
                 FROM app.cli_session_attention
                 WHERE wid=app.current_wid() AND session_key=$1",
            )
            .bind(MAIN)
            .fetch_one(tx.connection())
            .await
            .unwrap();
        assert_eq!(phase1.as_deref(), Some("working"));
        assert_eq!(ws1, "personal");
        assert_eq!(owner1, "local-owner");
        let since1 = since1.expect("phase_since set on idle->running");

        let att1 = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: t1 + 100,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: None,
                cipher: None,
                masks: None,
            })
            .await
            .unwrap();
        let s1 = find_session(&att1.frame, MAIN).expect("working session present");
        assert_eq!(s1["phase"], "working");
        assert_eq!(s1["since"], since1);

        // Repeated running heartbeats with advancing lastActivityAt MUST NOT overwrite
        // phase_since or change attention.since.
        let t2 = t1 + 15_000;
        let xmin_before: String = sqlx::query_scalar(
            "SELECT xmin::text FROM app.cli_session_attention WHERE wid=app.current_wid() AND session_key=$1",
        )
        .bind(MAIN)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        tx.cli_directory(
            DEVICE,
            &json!({
                "full": false, "seq": 2,
                "upserts": [{"engine":"pi","nativeId":"main","cwd":"/repo","configDir":"","state":"running","title":"测试","lastActivityAt": t2}],
                "removes": []
            }),
        )
        .await
        .unwrap();
        let (since2, xmin_after): (Option<i64>, String) = sqlx::query_as(
            "SELECT phase_since, xmin::text FROM app.cli_session_attention WHERE wid=app.current_wid() AND session_key=$1",
        )
        .bind(MAIN)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(since2, Some(since1));
        assert_eq!(
            xmin_before, xmin_after,
            "repeated running heartbeat must not rewrite cli_session_attention"
        );
        let att2 = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: t2 + 100,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: None,
                cipher: None,
                masks: None,
            })
            .await
            .unwrap();
        assert_eq!(find_session(&att2.frame, MAIN).unwrap()["since"], since1);
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn requests_held_released_and_resolved_drive_needs_you_and_card_push() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let cipher = WorkspaceCipher::from_root(&[11; 32], None).unwrap();
        seed_base(&db, &store, &ctx, &fence, "").await;

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        register_ios_device(&mut tx, &cipher).await;
        let now = now_ms();

        // 1. Request appears -> needs_you with since = created_at.
        tx.cli_event(
            MAIN,
            &json!({"type":"cli.request","id":"req-1","kind":"permission","tool":"read","summary":"读取配置"}),
            &cipher,
            "ws",
            "owner",
        )
        .await
        .unwrap();
        let created_at: i64 = sqlx::query_scalar(
            "SELECT created_at FROM app.cli_agent_requests WHERE wid=app.current_wid() AND id='req-1'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        let att = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: now + 50,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: None,
                cipher: Some(&cipher),
                masks: None,
            })
            .await
            .unwrap();
        let s = find_session(&att.frame, MAIN).expect("needs_you present");
        assert_eq!(s["phase"], "needs_you");
        assert_eq!(s["since"], created_at);
        assert_eq!(s["mobilePreview"], "允许读取文件：读取配置");
        assert_eq!(att.needs_you, 1);

        // 2. Held by team_held -> NOT needs_you.
        tx.cli_hold_request(MAIN, "req-1", true).await.unwrap();
        let att_held = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: now + 60,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: None,
                cipher: Some(&cipher),
                masks: None,
            })
            .await
            .unwrap();
        assert!(find_session(&att_held.frame, MAIN).is_none());
        assert_eq!(att_held.needs_you, 0);

        // 3. Released from team_held -> returns to needs_you AND queues card:req-1 push.
        tx.cli_hold_request(MAIN, "req-1", false).await.unwrap();
        assert!(
            queued_push_events(&mut tx)
                .await
                .iter()
                .any(|e| e == "card:req-1"),
            "unholding request must queue card:req-1 APNs push"
        );
        let att_unheld = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: now + 70,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: None,
                cipher: Some(&cipher),
                masks: None,
            })
            .await
            .unwrap();
        assert_eq!(find_session(&att_unheld.frame, MAIN).unwrap()["phase"], "needs_you");

        // 4. Held by approval_reviews -> NOT needs_you.
        sqlx::query(
            "INSERT INTO app.approval_reviews(wid,id,source,request_id,digest,settings_version,created_at,deadline)
             VALUES(app.current_wid(),'ar-1','pi','req-1',decode('00','hex'),1,$1,$2)",
        )
        .bind(now)
        .bind(now + 60_000)
        .execute(tx.connection())
        .await
        .unwrap();
        let att_ar = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: now + 80,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: None,
                cipher: Some(&cipher),
                masks: None,
            })
            .await
            .unwrap();
        assert!(find_session(&att_ar.frame, MAIN).is_none());

        // 5. Resolved -> returns to idle (or working if running).
        sqlx::query("DELETE FROM app.approval_reviews WHERE wid=app.current_wid()")
            .execute(tx.connection())
            .await
            .unwrap();
        tx.cli_resolve("req-1", DEVICE, "terminal").await.unwrap();
        let att_done = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: now + 90,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: None,
                cipher: Some(&cipher),
                masks: None,
            })
            .await
            .unwrap();
        assert!(find_session(&att_done.frame, MAIN).is_none());
        assert_eq!(att_done.needs_you, 0);

        // 6. CLI vault card creation also queues card:{cli_request_id} and appears as needs_you.
        let vault_key = VaultKey::from_root(&[11; 32], None).unwrap();
        let issued = tx
            .vault_issue(
                &format!("cli:{MAIN}"),
                false,
                &json!({
                    "scene": "数据库密码",
                    "cliRequestId": "vault-req-1",
                    "form": {"fields":[{"key":"pw","label":"密码","type":"password","required":true}]}
                }),
            )
            .await
            .unwrap();
        assert_eq!(issued["status"], "pending");
        assert!(
            queued_push_events(&mut tx)
                .await
                .iter()
                .any(|e| e == "card:vault-req-1"),
            "CLI vault card creation must queue card:vault-req-1 APNs push"
        );
        let card = tx.push_cli_card("vault-req-1", now + 100).await.unwrap().expect("vault card resolved");
        assert_eq!(card.session_key, MAIN);
        assert_eq!(card.kind, "secret-fill");
        let _ = vault_key;
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn attention_phases_asked_decide_dispatched_queue_error_grace_seen_and_new_turn() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let cipher = WorkspaceCipher::from_root(&[12; 32], None).unwrap();
        let now = now_ms();
        seed_base(
            &db,
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,derived,last_activity_at,first_seen_at,updated_at) VALUES
                   (app.current_wid(),'dev1:pi:disp','{DEVICE}','pi','disp','','/repo','派活会话','idle',false,{now},1,{now}),
                   (app.current_wid(),'dev1:pi:qfail','{DEVICE}','pi','qfail','','/repo','队列会话','idle',false,{now},1,{now}),
                   (app.current_wid(),'dev1:pi:grace','{DEVICE}','pi','grace','','/repo','宽限会话','idle',false,{now},1,{now});
                 INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at)
                   VALUES(app.current_wid(),'bd-run','b1','dev1:pi:disp','跑单测','running',{now},{now},{now});
                 INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,kind,title,created_at,updated_at)
                   VALUES(app.current_wid(),'wb-qf','dev1:pi:qfail','{DEVICE}','pi','main','队列工作台',{now},{now});
                 INSERT INTO app.cli_agent_outbox(wid,id,workbench_id,session_key,seq,client_message_id,request_id,body,delivery,status,created_at,updated_at)
                   VALUES(app.current_wid(),'ob-1','wb-qf','dev1:pi:qfail',1,'cm-1','rq-1','hi','queue','failed',{now},{now});"
            ),
        )
        .await;

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        register_ios_device(&mut tx, &cipher).await;

        // 1. `asked` has NO 20s grace and immediately queues `{key}:asked:{ended_at}`.
        let ask_item = cipher
            .encrypt_json(&json!({"kind":"assistant","ts":now,"text":"已整理两套方案，你更希望保留旧接口吗？"}))
            .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_items(wid,session_key,item_id,seq,ts,epoch,body)
             VALUES(app.current_wid(),$1,'item-ask',1,$2,1,$3)",
        )
        .bind(MAIN)
        .bind(now)
        .bind(&ask_item)
        .execute(tx.connection())
        .await
        .unwrap();
        let ev_ask = json!({"type":"cli.turn","turn":1,"endedAt":now,"reason":"end"});
        tx.cli_event(MAIN, &ev_ask, &cipher, "ws", "owner").await.unwrap();
        tx.cli_plan_turn(MAIN, &ev_ask, &cipher).await.unwrap();
        assert!(
            queued_push_events(&mut tx)
                .await
                .iter()
                .any(|e| e.starts_with(&format!("{MAIN}:asked:"))),
            "asked turn must push immediately without 20s grace"
        );

        // 2. Normal `done` turn stays `idle + pendingResult` during 20s grace when watched,
        // then becomes `done` after 20s.
        let done_item = cipher
            .encrypt_json(&json!({"kind":"assistant","ts":now,"text":"结论：已完成数据库索引迁移。"}))
            .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_items(wid,session_key,item_id,seq,ts,epoch,body)
             VALUES(app.current_wid(),'dev1:pi:grace','item-done',1,$1,1,$2)",
        )
        .bind(now)
        .bind(&done_item)
        .execute(tx.connection())
        .await
        .unwrap();
        let ev_done = json!({"type":"cli.turn","turn":1,"endedAt":now,"reason":"end"});
        tx.cli_event("dev1:pi:grace", &ev_done, &cipher, "ws", "owner").await.unwrap();
        tx.cli_plan_turn("dev1:pi:grace", &ev_done, &cipher).await.unwrap();

        let watched: HashSet<String> = ["dev1:pi:grace".to_owned()].into_iter().collect();
        let during_grace = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: now + 5_000,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: Some(&watched),
                cipher: Some(&cipher),
                masks: None,
            })
            .await
            .unwrap();
        assert_eq!(find_session(&during_grace.frame, MAIN).unwrap()["phase"], "asked");
        assert_eq!(find_session(&during_grace.frame, "dev1:pi:disp").unwrap()["phase"], "dispatched");
        assert_eq!(find_session(&during_grace.frame, "dev1:pi:qfail").unwrap()["phase"], "error");
        assert_eq!(find_session(&during_grace.frame, "dev1:pi:qfail").unwrap()["error"], "消息发送失败");
        let grace_view = find_session(&during_grace.frame, "dev1:pi:grace").expect("watched grace row");
        assert_eq!(grace_view["phase"], "idle");
        assert_eq!(grace_view["pendingResult"], true);

        let after_grace = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: now + 25_000,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: Some(&watched),
                cipher: Some(&cipher),
                masks: None,
            })
            .await
            .unwrap();
        let done_view = find_session(&after_grace.frame, "dev1:pi:grace").unwrap();
        assert_eq!(done_view["phase"], "done");
        assert_eq!(done_view["mobilePreview"], "结论：已完成数据库索引迁移。");

        // 3. `seen` clears unread `done` result.
        tx.cli_mark("seen", &json!({"key":"dev1:pi:grace"})).await.unwrap();
        let after_seen = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: now + 26_000,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: None,
                cipher: Some(&cipher),
                masks: None,
            })
            .await
            .unwrap();
        assert!(find_session(&after_seen.frame, "dev1:pi:grace").is_none());

        // 4. Bot dispatch `needs_user` surfaces `decide`, AND team review `needs_decision`
        // surfaces `decide` on the lead session.
        sqlx::query("UPDATE app.bot_cli_dispatches SET status='needs_user', question='继续发布吗？', question_id='q-1' WHERE wid=app.current_wid() AND id='bd-run'")
            .execute(tx.connection())
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
               VALUES(app.current_wid(),'run-dec','dev1:pi:main','dev1','审查','/repo','{}','active',$1,$1)",
        )
        .bind(now)
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at) VALUES
               (app.current_wid(),'w-impl','run-dec','impl','pi','dev1','dev1:pi:w-impl','/repo','default','active',$1,$1),
               (app.current_wid(),'w-rev','run-dec','rev','pi','dev1','dev1:pi:w-rev','/repo','default','active',$1,$1)",
        )
        .bind(now)
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_team_reviews(wid,run_id,implementer,reviewer,phase,round,max_rounds,decision_id,decision_kind,decision_reason,updated_at)
               VALUES(app.current_wid(),'run-dec','w-impl','w-rev','needs_decision',2,2,'dec-42','fail',$2,$1)",
        )
        .bind(now)
        .bind(cipher.encrypt("两轮审查未通过").unwrap())
        .execute(tx.connection())
        .await
        .unwrap();
        let att_dec = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: now + 26_000,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: None,
                cipher: Some(&cipher),
                masks: None,
            })
            .await
            .unwrap();
        let disp_dec = find_session(&att_dec.frame, "dev1:pi:disp").unwrap();
        assert_eq!(disp_dec["phase"], "decide");
        assert_eq!(disp_dec["dispatch"]["question"], "继续发布吗？");
        let main_dec = find_session(&att_dec.frame, MAIN).unwrap();
        assert_eq!(main_dec["phase"], "decide");
        assert_eq!(main_dec["mobilePreview"], "两轮审查未通过");

        // 5. Starting a new turn (idle -> running) clears old unseen result on `asked` session.
        sqlx::query("DELETE FROM app.cli_team_reviews WHERE wid=app.current_wid()")
            .execute(tx.connection())
            .await
            .unwrap();
        tx.cli_directory(
            DEVICE,
            &json!({
                "full": false, "seq": 10,
                "upserts": [{"engine":"pi","nativeId":"main","cwd":"/repo","configDir":"","state":"running","title":"主会话","lastActivityAt": now + 30_000}],
                "removes": []
            }),
        )
        .await
        .unwrap();
        tx.cli_directory(
            DEVICE,
            &json!({
                "full": false, "seq": 11,
                "upserts": [{"engine":"pi","nativeId":"main","cwd":"/repo","configDir":"","state":"idle","title":"主会话","lastActivityAt": now + 31_000}],
                "removes": []
            }),
        )
        .await
        .unwrap();
        let after_new_turn = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: now + 32_000,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: None,
                cipher: Some(&cipher),
                masks: None,
            })
            .await
            .unwrap();
        assert!(
            find_session(&after_new_turn.frame, MAIN).is_none(),
            "old unseen result must be marked seen once a new turn starts"
        );
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn team_lifecycle_dispatch_working_parked_worker_summary_and_worker_cards() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let cipher = WorkspaceCipher::from_root(&[13; 32], None).unwrap();
        let now = now_ms();
        seed_base(
            &db,
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,derived,last_activity_at,first_seen_at,updated_at) VALUES
                   (app.current_wid(),'{WORKER}','{DEVICE}','pi','worker','','/repo','工人1','running',false,{now},1,{now}),
                   (app.current_wid(),'dev1:pi:w2','{DEVICE}','pi','w2','','/repo','工人2','idle',false,{now},1,{now});
                 INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
                   VALUES(app.current_wid(),'run-1','{MAIN}','{DEVICE}','协作','/repo','{{}}','active',{now},{now});
                 INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,parked,created_at,updated_at) VALUES
                   (app.current_wid(),'tw-1','run-1','前端工人','pi','{DEVICE}','{WORKER}','/repo','default','active',false,{now},{now}),
                   (app.current_wid(),'tw-2','run-1','后端工人','pi','{DEVICE}','dev1:pi:w2','/repo','default','active',false,{now},{now});
                 INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,title,spec,status,created_at,updated_at) VALUES
                   (app.current_wid(),'t-1','run-1','tw-1','修前端','spec','running',{now},{now}),
                   (app.current_wid(),'t-2','run-1','tw-2','修后端','spec','succeeded',{now},{now});
                 INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,status,created_at,updated_at) VALUES
                   (app.current_wid(),'d-1','t-1','tw-1','running',{now},{now}),
                   (app.current_wid(),'d-2','t-2','tw-2','reported',{now},{now});"
            ),
        )
        .await;

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        register_ios_device(&mut tx, &cipher).await;

        // 1. Lead finishes dispatch turn while worker tw-1 is running -> lead is `working`
        // with `mobileTeam: {total: 2, done: 1}`, and dispatch turn does NOT push!
        let ev_dispatch = json!({"type":"cli.turn","turn":1,"endedAt":now,"reason":"end"});
        tx.cli_event(MAIN, &ev_dispatch, &cipher, "ws", "owner").await.unwrap();
        tx.cli_plan_turn(MAIN, &ev_dispatch, &cipher).await.unwrap();
        let att_working = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: now + 25_000,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: None,
                cipher: Some(&cipher),
                masks: None,
            })
            .await
            .unwrap();
        let lead_view = find_session(&att_working.frame, MAIN).expect("lead working");
        assert_eq!(lead_view["phase"], "working");
        assert_eq!(lead_view["mobileTeam"], json!({"total": 2, "done": 1}));
        let batch_dispatch = tx.cli_mobile_batch(now + 25_000, &cipher).await.unwrap();
        assert!(
            batch_dispatch.is_empty(),
            "lead dispatch turn while workers are working must not push"
        );

        // 2. Worker card (not held) forwards onto lead (`workerCards`, `needs_you` on lead,
        // and `push_cli_card` resolves lead target + worker_name).
        tx.cli_event(
            WORKER,
            &json!({"type":"cli.request","id":"wcard-1","kind":"permission","tool":"bash","summary":"npm test"}),
            &cipher,
            "ws",
            "owner",
        )
        .await
        .unwrap();
        let att_wcard = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: now + 26_000,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: None,
                cipher: Some(&cipher),
                masks: None,
            })
            .await
            .unwrap();
        let lead_card_view = find_session(&att_wcard.frame, MAIN).unwrap();
        assert_eq!(lead_card_view["phase"], "needs_you");
        assert_eq!(lead_card_view["workerCards"][0]["id"], "wcard-1");
        assert_eq!(
            lead_card_view["workerCards"][0]["preview"],
            "工人 前端工人：npm test"
        );
        assert_eq!(lead_card_view["request"]["id"], "wcard-1");
        assert_eq!(lead_card_view["request"]["kind"], "permission");
        assert_eq!(lead_card_view["request"]["quick"], true);
        assert_eq!(lead_card_view["request"]["command"], false);
        let card_target = tx.push_cli_card("wcard-1", now + 26_000).await.unwrap().expect("worker card routes to lead");
        assert_eq!(card_target.session_key, MAIN);
        assert_eq!(card_target.worker_name.as_deref(), Some("前端工人"));
        tx.cli_resolve("wcard-1", DEVICE, "terminal").await.unwrap();

        // 3. Worker's own turn completion does NOT push.
        let ev_w = json!({"type":"cli.turn","turn":1,"endedAt":now + 27_000,"reason":"end"});
        tx.cli_event(WORKER, &ev_w, &cipher, "ws", "owner").await.unwrap();
        tx.cli_plan_turn(WORKER, &ev_w, &cipher).await.unwrap();
        assert!(tx.cli_mobile_batch(now + 50_000, &cipher).await.unwrap().is_empty());

        // 4. Worker tw-1 is PARKED (`parked = true`, `status = 'stopped'`) and released
        // into `cli_team_worker_pool` -> MUST NOT count as still working!
        sqlx::query(
            "UPDATE app.cli_team_workers SET parked = true, status = 'stopped'
             WHERE wid = app.current_wid() AND id = 'tw-1'",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "UPDATE app.cli_agent_sessions SET state = 'idle'
             WHERE wid = app.current_wid() AND key = $1",
        )
        .bind(WORKER)
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_team_worker_pool(wid,id,lead_key,source_worker_id,session_key,checkpoint_at,privacy_epoch,state,updated_at,expires_at)
             VALUES(app.current_wid(),'pool-parked',$2,'tw-1',$1,$3,0,'available',$3,$4)",
        )
        .bind(WORKER)
        .bind(MAIN)
        .bind(now + 28_000)
        .bind(now + 600_000)
        .execute(tx.connection())
        .await
        .unwrap();
        assert!(
            !tx.cli_lead_team_working(MAIN, now + 28_000).await.unwrap(),
            "parked/stopped worker must not count as still working"
        );
        let att_parked = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: now + 28_000,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: None,
                cipher: Some(&cipher),
                masks: None,
            })
            .await
            .unwrap();
        assert_ne!(
            find_session(&att_parked.frame, MAIN).unwrap()["phase"],
            "working",
            "lead must not remain working once the only active worker is parked"
        );

        // 5. Lead receives team:run-1:lead summary turn after workers finish -> pushes ONCE!
        let sum_at = now + 29_000;
        sqlx::query(
            "UPDATE app.cli_team_dispatches SET status = 'reported' WHERE wid = app.current_wid() AND id = 'd-1'",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "UPDATE app.cli_team_runs SET status = 'finished', finished_at = $1, updated_at = $1 WHERE wid = app.current_wid() AND id = 'run-1'",
        )
        .bind(sum_at)
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
             VALUES(app.current_wid(),'op-lead-sum','dev1',$2,'send','{}','succeeded','team:run-1:lead',$1)",
        )
        .bind(sum_at)
        .bind(MAIN)
        .execute(tx.connection())
        .await
        .unwrap();
        let sum_item = cipher
            .encrypt_json(&json!({"kind":"assistant","ts":sum_at + 100,"text":"结论：前后端修复均已合并并通过测试。"}))
            .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_items(wid,session_key,item_id,seq,ts,epoch,body)
             VALUES(app.current_wid(),$1,'item-sum',2,$2,1,$3)",
        )
        .bind(MAIN)
        .bind(sum_at + 100)
        .bind(&sum_item)
        .execute(tx.connection())
        .await
        .unwrap();
        let ev_sum = json!({"type":"cli.turn","turn":2,"endedAt":sum_at + 100,"reason":"end"});
        tx.cli_event(MAIN, &ev_sum, &cipher, "ws", "owner").await.unwrap();
        tx.cli_plan_turn(MAIN, &ev_sum, &cipher).await.unwrap();
        let batch_sum = tx.cli_mobile_batch(now_ms() + 25_000, &cipher).await.unwrap();
        assert_eq!(batch_sum.len(), 1, "lead summary must push once");
        assert_eq!(batch_sum[0]["phase"], "done");
        assert_eq!(
            batch_sum[0]["mobilePreview"],
            "结论：前后端修复均已合并并通过测试。"
        );
        assert!(
            tx.cli_mobile_batch(now_ms() + 30_000, &cipher)
                .await
                .unwrap()
                .is_empty(),
            "second drain must not re-push"
        );
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn turn_attribution_terminal_pushes_and_automated_actors_skip() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let cipher = WorkspaceCipher::from_root(&[14; 32], None).unwrap();
        seed_base(&db, &store, &ctx, &fence, "").await;

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        register_ios_device(&mut tx, &cipher).await;

        // 1. Terminal-initiated turn (NO op in cli_agent_ops) -> turn_by_bot = 0 and pushes!
        let ev_term = json!({"type":"cli.turn","turn":1,"endedAt":100,"reason":"end"});
        tx.cli_event(MAIN, &ev_term, &cipher, "ws", "owner").await.unwrap();
        tx.cli_plan_turn(MAIN, &ev_term, &cipher).await.unwrap();
        let by_bot: i64 = sqlx::query_scalar(
            "SELECT turn_by_bot FROM app.cli_session_attention WHERE wid=app.current_wid() AND session_key=$1",
        )
        .bind(MAIN)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(by_bot, 0, "terminal-initiated turn on main session must be human");
        let batch = tx.cli_mobile_batch(now_ms() + 25_000, &cipher).await.unwrap();
        assert_eq!(batch.len(), 1);

        // 2. Automated actors (including peer `agent:*`, `group:*`, `group`, `bot`,
        //    and `workbench` with `handoffContext`) -> turn_by_bot = 1!
        for (i, (actor, args_json)) in [
            ("bot:b1", "{}"),
            ("bot", "{}"),
            ("supervisor", "{}"),
            ("secret:req-1", "{}"),
            ("system", "{}"),
            ("core", "{}"),
            ("team:run-1:worker", "{}"),
            ("agent:dev1:pi:peer", "{}"),
            ("group:g1", "{}"),
            ("group", "{}"),
            ("workbench", r#"{"handoffContext":"summary"}"#),
        ]
        .into_iter()
        .enumerate()
        {
            let turn = (i as i64) + 2;
            sqlx::query(
                "INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
                 VALUES(app.current_wid(),$1,'dev1',$2,'send',$3,'succeeded',$4,$5)",
            )
            .bind(format!("op-auto-{turn}"))
            .bind(MAIN)
            .bind(args_json)
            .bind(actor)
            .bind(now_ms() + turn)
            .execute(tx.connection())
            .await
            .unwrap();
            let ev = json!({"type":"cli.turn","turn":turn,"endedAt":100 + turn,"reason":"end"});
            tx.cli_event(MAIN, &ev, &cipher, "ws", "owner").await.unwrap();
            tx.cli_plan_turn(MAIN, &ev, &cipher).await.unwrap();
            let flag: i64 = sqlx::query_scalar(
                "SELECT turn_by_bot FROM app.cli_session_attention WHERE wid=app.current_wid() AND session_key=$1",
            )
            .bind(MAIN)
            .fetch_one(tx.connection())
            .await
            .unwrap();
            assert_eq!(flag, 1, "actor {actor} ({args_json}) must be classified as automated");
            assert!(
                tx.cli_mobile_batch(now_ms() + 30_000, &cipher)
                    .await
                    .unwrap()
                    .is_empty(),
                "actor {actor} must not push"
            );
        }

        // 3. Plain `workbench` (user-queued send without handoffContext) -> human (`turn_by_bot = 0`).
        sqlx::query(
            "INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
             VALUES(app.current_wid(),'op-wb-human','dev1',$1,'send','{\"text\":\"hi\"}','succeeded','workbench',$2)",
        )
        .bind(MAIN)
        .bind(now_ms() + 50)
        .execute(tx.connection())
        .await
        .unwrap();
        let ev_wb = json!({"type":"cli.turn","turn":50,"endedAt":200,"reason":"end"});
        tx.cli_event(MAIN, &ev_wb, &cipher, "ws", "owner").await.unwrap();
        let flag_wb: i64 = sqlx::query_scalar(
            "SELECT turn_by_bot FROM app.cli_session_attention WHERE wid=app.current_wid() AND session_key=$1",
        )
        .bind(MAIN)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(flag_wb, 0, "plain workbench without handoffContext must be human");
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn reply_conclusion_redaction_and_persistence_after_pending_deleted() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let cipher = WorkspaceCipher::from_root(&[15; 32], None).unwrap();
        let now = now_ms();
        seed_base(&db, &store, &ctx, &fence, "").await;

        let mut masks = Masks::default();
        let form = core_domain::domains::vault::form(&json!({
            "fields": [{"key": "tok", "label": "令牌", "type": "password", "required": true}]
        }))
        .unwrap();
        let values = core_domain::domains::vault::merge(
            &form,
            &json!({"tok": "vault-secret-998877"}),
            None,
        )
        .unwrap();
        masks.include(&values);

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        // 1. Real conclusion survives after cli_mobile_pending is drained/deleted.
        let reply = "```bash\ncargo test\n```\n已完成\n结论：修复了灵动岛状态与摘要提取。";
        let sealed_item = cipher
            .encrypt_json(&json!({"kind":"assistant","ts":now,"text":reply}))
            .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_items(wid,session_key,item_id,seq,ts,epoch,body)
             VALUES(app.current_wid(),$1,'item-1',1,$2,1,$3)",
        )
        .bind(MAIN)
        .bind(now)
        .bind(&sealed_item)
        .execute(tx.connection())
        .await
        .unwrap();
        let ev = json!({"type":"cli.turn","turn":1,"endedAt":now,"reason":"end"});
        tx.cli_event(MAIN, &ev, &cipher, "ws", "owner").await.unwrap();
        tx.cli_plan_turn(MAIN, &ev, &cipher).await.unwrap();
        let batch = tx
            .cli_mobile_batch_with_masks(now_ms() + 25_000, &cipher, &masks)
            .await
            .unwrap();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0]["mobilePreview"], "结论：修复了灵动岛状态与摘要提取。");

        // cli_mobile_pending is now empty, yet push_cli_attention STILL reads reply from cli_session_attention!
        let pending_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.cli_mobile_pending WHERE wid=app.current_wid()",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(pending_count, 0);
        let ended_at = batch[0]["since"].as_i64().unwrap();
        let push_att = tx
            .push_cli_attention(MAIN, ended_at)
            .await
            .unwrap()
            .expect("push_cli_attention still readable");
        let raw_reply = cipher.decrypt(push_att.reply_enc.as_deref().unwrap()).unwrap();
        assert_eq!(
            core_domain::domains::sync_push::preview::notification_text(&masks, &raw_reply, false, true),
            "结论：修复了灵动岛状态与摘要提取。"
        );

        // 2. Secrets / verification codes / vault values in reply or title NEVER leak!
        sqlx::query("UPDATE app.cli_agent_sessions SET title = '请帮我查验证码：482910' WHERE wid=app.current_wid() AND key=$1")
            .bind(MAIN)
            .execute(tx.connection())
            .await
            .unwrap();
        let secret_item = cipher
            .encrypt_json(&json!({"kind":"assistant","ts":now + 10,"text":"结论：令牌是 vault-secret-998877"}))
            .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_items(wid,session_key,item_id,seq,ts,epoch,body)
             VALUES(app.current_wid(),$1,'item-2',2,$2,1,$3)",
        )
        .bind(MAIN)
        .bind(now + 10)
        .bind(&secret_item)
        .execute(tx.connection())
        .await
        .unwrap();
        let ev2 = json!({"type":"cli.turn","turn":2,"endedAt":now + 10,"reason":"end"});
        tx.cli_event(MAIN, &ev2, &cipher, "ws", "owner").await.unwrap();
        tx.cli_plan_turn(MAIN, &ev2, &cipher).await.unwrap();
        let batch2 = tx
            .cli_mobile_batch_with_masks(now_ms() + 25_000, &cipher, &masks)
            .await
            .unwrap();
        assert_eq!(batch2.len(), 1);
        assert_eq!(batch2[0]["mobileTitle"], "Agent 会话");
        assert!(batch2[0].get("mobilePreview").is_none());

        // 3. Late-arriving cli.turns backfills reply when cli.turn arrived first.
        let ev3 = json!({"type":"cli.turn","turn":3,"endedAt":now + 20,"reason":"end"});
        tx.cli_event(MAIN, &ev3, &cipher, "ws", "owner").await.unwrap();
        let late_turns = json!({
            "type": "cli.turns",
            "deviceNow": now + 25,
            "turns": [{
                "turnId": "t-late",
                "startedAt": now + 15,
                "endedAt": now + 20,
                "outcome": "end",
                "reply": "结论：延迟到达的摘要已补齐。",
                "events": []
            }]
        });
        tx.cli_event(MAIN, &late_turns, &cipher, "ws", "owner").await.unwrap();
        let stored: Option<String> = sqlx::query_scalar(
            "SELECT reply FROM app.cli_session_attention WHERE wid=app.current_wid() AND session_key=$1",
        )
        .bind(MAIN)
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(
            cipher.decrypt(stored.as_deref().unwrap()).unwrap().as_str(),
            "结论：延迟到达的摘要已补齐。"
        );
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn stale_events_suppressed_and_duplicate_push_events_idempotent() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let cipher = WorkspaceCipher::from_root(&[16; 32], None).unwrap();
        let now = now_ms();
        seed_base(&db, &store, &ctx, &fence, "").await;

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        register_ios_device(&mut tx, &cipher).await;

        // 1. Stale (>2 min old) pending turn is discarded on restart/drain without pushing.
        let old = now - 180_000;
        sqlx::query(
            "INSERT INTO app.cli_session_attention(wid,session_key,workspace_id,owner_user_id,phase,phase_since,turn_ended_at,turn_device_ended_at,turn_reason,turn_by_bot,seen_at)
             VALUES(app.current_wid(),$1,'ws','owner','done',$2,$2,$2,'end',0,0)",
        )
        .bind(MAIN)
        .bind(old)
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_mobile_pending(wid,session_key,ended_at,due_at)
             VALUES(app.current_wid(),$1,$2,$3)",
        )
        .bind(MAIN)
        .bind(old)
        .bind(old + 20_000)
        .execute(tx.connection())
        .await
        .unwrap();
        assert!(tx.cli_mobile_batch(now, &cipher).await.unwrap().is_empty());
        assert!(queued_push_events(&mut tx).await.is_empty());

        // Pre-boot done turn is also marked `mobileSilent: true` in compute_cli_attention.
        let att_boot = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: now,
                boot_ms: now - 10_000,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: None,
                cipher: Some(&cipher),
                masks: None,
            })
            .await
            .unwrap();
        assert_eq!(find_session(&att_boot.frame, MAIN).unwrap()["mobileSilent"], true);

        // 2. Duplicate event IDs queued twice produce exactly ONE outbox row.
        let ev_id = format!("{MAIN}:decide:dec-99:{now}");
        tx.queue_apple_if_enabled(&ev_id, Audience::Cli, now).await.unwrap();
        tx.queue_apple_if_enabled(&ev_id, Audience::Cli, now).await.unwrap();
        let events = queued_push_events(&mut tx).await;
        assert_eq!(
            events.iter().filter(|e| *e == &ev_id).count(),
            1,
            "duplicate push event ID must be an idempotent no-op"
        );
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn explain_uses_indexes_with_5000_sessions() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let now = now_ms();
        seed_base(&db, &store, &ctx, &fence, "").await;

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,derived,last_activity_at,first_seen_at,updated_at)
             SELECT app.current_wid(), 'dev1:pi:idle-' || g, 'dev1', 'pi', 'idle-' || g, '', '/repo', '会话 ' || g,
                    CASE WHEN g <= 2 THEN 'running' ELSE 'idle' END,
                    false, $1 - g, 1, $1 - g
             FROM generate_series(1, 5000) AS g",
        )
        .bind(now)
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_session_attention(wid,session_key,workspace_id,owner_user_id,phase,phase_since,turn_ended_at,turn_reason,seen_at)
             SELECT app.current_wid(), 'dev1:pi:idle-' || g, 'ws', 'owner', 'done', $1 - g, $1 - g, 'end',
                    CASE WHEN g = 3 THEN 0 ELSE $1 END
             FROM generate_series(1, 5000) AS g",
        )
        .bind(now)
        .execute(tx.connection())
        .await
        .unwrap();
        tx.commit().await.unwrap();

        // Populate PG statistics so planner chooses our partial indexes.
        sqlx::query("ANALYZE app.cli_agent_sessions")
            .execute(&db.admin)
            .await
            .unwrap();
        sqlx::query("ANALYZE app.cli_session_attention")
            .execute(&db.admin)
            .await
            .unwrap();

        let mut read = store.read(&ctx).await.unwrap();
        let active_plan: Vec<String> = sqlx::query_scalar(
            "EXPLAIN (FORMAT TEXT)
             SELECT key FROM app.cli_agent_sessions
             WHERE wid = app.current_wid() AND hidden = 0 AND state IN ('running', 'waiting')
             UNION
             SELECT session_key FROM app.cli_session_attention
             WHERE wid = app.current_wid() AND turn_ended_at IS NOT NULL AND turn_ended_at > seen_at",
        )
        .fetch_all(read.connection())
        .await
        .unwrap();
        let active_text = active_plan.join("\n");
        eprintln!("EXPLAIN active/unseen candidate union (5000 rows):\n{active_text}");
        assert!(
            active_text.contains("cli_sessions_active") && active_text.contains("cli_attention_unseen"),
            "candidate query must use both partial indexes:\n{active_text}"
        );

        let roots_plan: Vec<String> = sqlx::query_scalar(
            "EXPLAIN (FORMAT TEXT)
             SELECT DISTINCT s.key
             FROM unnest($1::text[]) AS c(key)
             JOIN app.cli_agent_sessions s
               ON s.wid = app.current_wid() AND s.key = c.key
             WHERE s.hidden = 0 AND NOT s.derived
               AND NOT EXISTS (SELECT 1 FROM app.cli_team_workers tw WHERE tw.wid = s.wid AND tw.session_key = s.key)
               AND NOT EXISTS (SELECT 1 FROM app.cli_team_worker_pool tp WHERE tp.wid = s.wid AND tp.session_key = s.key)
               AND NOT EXISTS (SELECT 1 FROM app.cli_agent_workbench w WHERE w.wid = s.wid AND w.session_key = s.key AND (w.kind <> 'main' OR w.parent_id IS NOT NULL OR w.archived = 1 OR w.deleted_at IS NOT NULL))
               AND NOT EXISTS (SELECT 1 FROM app.cli_agent_workbench_segments seg JOIN app.cli_agent_workbench w ON (w.wid, w.id) = (seg.wid, seg.workbench_id) WHERE seg.wid = s.wid AND seg.session_key = s.key AND w.session_key IS DISTINCT FROM s.key)
               AND NOT EXISTS (SELECT 1 FROM app.cli_agent_ops o WHERE o.wid = s.wid AND o.session_key = s.key AND o.op = 'start' AND o.status = 'succeeded' AND (o.created_by LIKE 'team:%' OR o.created_by LIKE 'bot:%' OR (pg_input_is_valid(o.args_json, 'jsonb') AND jsonb_typeof(o.args_json::jsonb) = 'object' AND o.args_json::jsonb->>'forkFrom' IS NOT NULL)))
               AND NOT EXISTS (SELECT 1 FROM app.bot_cli_dispatches bd WHERE bd.wid = s.wid AND bd.session_key = s.key AND bd.status IN ('running', 'needs_user'))",
        )
        .bind(&vec!["dev1:pi:idle-1".to_owned(), "dev1:pi:idle-2".to_owned(), "dev1:pi:idle-3".to_owned()])
        .fetch_all(read.connection())
        .await
        .unwrap();
        let roots_text = roots_plan.join("\n");
        eprintln!("EXPLAIN cli_mobile_roots (5000 rows):\n{roots_text}");
        assert!(
            !roots_text.contains("Seq Scan on cli_agent_sessions"),
            "cli_mobile_roots must use PK/index scan on cli_agent_sessions:\n{roots_text}"
        );

        let att = read
            .compute_cli_attention(&AttentionInput {
                now_ms: now + 30_000,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: None,
                cipher: None,
                masks: None,
            })
            .await
            .unwrap();
        assert_eq!(
            att.frame["sessions"].as_array().unwrap().len(),
            3,
            "only the 2 running + 1 unseen sessions appear out of 5000"
        );
    })
    .await;
}

#[tokio::test]
async fn ended_bot_dispatch_releases_mobile_root_and_never_emits_reviewing() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let cipher = WorkspaceCipher::from_root(&[17; 32], None).unwrap();
        let now = now_ms();
        seed_base(&db, &store, &ctx, &fence, "").await;

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let body_enc = cipher.encrypt_json(&json!({"text":"next queued"})).unwrap();
        for (idx, (status, reason, result_reason, asked_flag)) in [
            ("reviewing", "end", None, true),
            ("reviewing", "error", Some("error"), false),
            ("completed", "end", Some("end"), true),
            ("failed", "error", Some("error"), false),
            ("cancelled", "interrupted", Some("interrupted"), false),
            ("accepted", "end", Some("end"), false),
        ]
        .into_iter()
        .enumerate()
        {
            let key = format!("dev1:pi:disp-{idx}");
            let wb_id = format!("wb-disp-{idx}");
            sqlx::query(
                "INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,derived,last_activity_at,first_seen_at,updated_at)
                 VALUES(app.current_wid(),$1,'dev1','pi',$2,'','/repo','派单会话','idle',false,$3,1,$3)",
            )
            .bind(&key)
            .bind(format!("disp-{idx}"))
            .bind(now)
            .execute(tx.connection())
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,kind,created_at,updated_at)
                 VALUES(app.current_wid(),$1,$2,'dev1','pi','main',$3,$3)",
            )
            .bind(&wb_id)
            .bind(&key)
            .bind(now)
            .execute(tx.connection())
            .await
            .unwrap();
            // Even with a pending outbox item (`draining = true`) and `asked = true`,
            // an ended/legacy-reviewing Bot dispatch must stay settled history.
            sqlx::query(
                "INSERT INTO app.cli_agent_outbox(wid,id,workbench_id,session_key,seq,client_message_id,request_id,body,delivery,status,created_at,updated_at)
                 VALUES(app.current_wid(),$1,$2,$3,1,$1,$1,$4,'queue','pending',$5,$5)",
            )
            .bind(format!("ob-disp-{idx}"))
            .bind(&wb_id)
            .bind(&key)
            .bind(&body_enc)
            .bind(now)
            .execute(tx.connection())
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,result_reason,sent_at,created_at,updated_at)
                 VALUES(app.current_wid(),$1,'b1',$2,'派活任务',$3,$4,$5,$5,$6)",
            )
            .bind(format!("bd-{idx}"))
            .bind(&key)
            .bind(status)
            .bind(result_reason)
            .bind(now - 5_000)
            .bind(now + 100)
            .execute(tx.connection())
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO app.cli_session_attention(wid,session_key,workspace_id,owner_user_id,phase,phase_since,turn_ended_at,turn_device_ended_at,turn_reason,turn_error,turn_by_bot,seen_at,asked)
                 VALUES(app.current_wid(),$1,'ws','owner',$2,$3,$3,$3,$4,$5,1,0,$6)",
            )
            .bind(&key)
            .bind(if reason == "error" { "error" } else { "done" })
            .bind(now)
            .bind(reason)
            .bind((reason == "error").then_some("boom"))
            .bind(asked_flag)
            .execute(tx.connection())
            .await
            .unwrap();

            let roots = tx.cli_mobile_roots(std::slice::from_ref(&key)).await.unwrap();
            assert!(
                roots.contains(&key),
                "closed dispatch status {status} must release session back to mobile roots"
            );
        }

        // Closed/legacy dispatches must not emit `reviewing`, `working`, `asked`, `done`, `error`, or bump counts.
        let att = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: now + 30_000,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: None,
                cipher: Some(&cipher),
                masks: None,
            })
            .await
            .unwrap();
        assert_eq!(att.needs_you, 0);
        assert_eq!(att.unread, 0);
        assert!(
            att.frame["sessions"].as_array().unwrap().is_empty(),
            "ended bot dispatches must not emit reviewing, working, asked, or unread rows: {}",
            att.frame
        );

        // A subsequent human turn after the legacy reviewing dispatch ended (`turn_ended_at > d.updated_at`)
        // surfaces normally as unread `done` without being suppressed by the old dispatch row.
        let released_key = "dev1:pi:disp-0";
        sqlx::query("DELETE FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND session_key=$1")
            .bind(released_key)
            .execute(tx.connection())
            .await
            .unwrap();
        sqlx::query(
            "UPDATE app.cli_session_attention
             SET phase='done', phase_since=$2, turn_ended_at=$2, turn_device_ended_at=$2,
                 turn_reason='end', turn_error=NULL, turn_by_bot=0, asked=false
             WHERE wid=app.current_wid() AND session_key=$1",
        )
        .bind(released_key)
        .bind(now + 1_000)
        .execute(tx.connection())
        .await
        .unwrap();
        let att_human = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: now + 30_000,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: None,
                cipher: Some(&cipher),
                masks: None,
            })
            .await
            .unwrap();
        let human_row = find_session(&att_human.frame, released_key)
            .expect("human turn after ended dispatch must surface");
        assert_eq!(human_row["phase"], "done");
        assert!(human_row.get("dispatch").is_none());
        assert_eq!(att_human.unread, 1);

        // An independent pending request on a released session still surfaces `needs_you`.
        tx.cli_event(
            released_key,
            &json!({"type":"cli.request","id":"req-released","kind":"permission","tool":"Bash","summary":"run","expiresAt":now + 600_000}),
            &cipher,
            "ws",
            "owner",
        )
        .await
        .unwrap();
        let att2 = tx
            .compute_cli_attention(&AttentionInput {
                now_ms: now + 30_000,
                boot_ms: 0,
                online_devices: None,
                live_sessions: &HashMap::new(),
                watched_keys: None,
                cipher: Some(&cipher),
                masks: None,
            })
            .await
            .unwrap();
        let row = find_session(&att2.frame, released_key).expect("released session with request");
        assert_eq!(row["phase"], "needs_you");
        assert!(row.get("dispatch").is_none());
        assert_eq!(att2.needs_you, 1);
        tx.commit().await.unwrap();
    })
    .await;
}
