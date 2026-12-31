//! End-to-end Hub tests for mobileNotify propagation (HTTP list, WS sub.list,
//! directory list.delta, permission/effort list.delta, single/batch hide),
//! attention broadcast deduplication, and attention.needsYou == overview.needsYou.
use super::*;
use crate::domains::cli_sessions::nex_tests;
use core_domain::{access::Principal, domains::sync_push::now_ms};
use core_store::{
    Store, WriteTx,
    postgres::fixture::{Database, call, isolated},
};
use std::collections::HashMap;
use uuid::Uuid;

async fn setup_hub(db: &Database, seed: &str) -> (Hub, Uuid, WorkspaceContext) {
    let job = nex_tests::context(db.wid, Principal::Job("cli.queue".into())).await;
    let (user, _) = core_store::test_support::workspace(db.wid, 1);
    let h = Hub::new(
        db.store().await,
        job.clone(),
        Arc::new(WorkspaceCipher::from_root(&[19; 32], None).unwrap()),
        Arc::new(Fixture(db.wid, Default::default())),
    )
    .unwrap();
    let socket = Uuid::new_v4();
    let f = job.claim(&h.0.store, &call()).await.unwrap();
    db.seed(
        &h.0.store,
        &job,
        &f,
        &format!(
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
             INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
             INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name)
               VALUES(app.current_wid(),'b1','personal','local-owner','active','bot');
             INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
               VALUES(app.current_wid(),'d','personal','local-owner','开发机','macos','1','bound','[]',1,1,'{socket}');
             {seed}"
        ),
    )
    .await;
    let mut tx = h.write(&job, &call()).await.unwrap();
    tx.cli_link("d", socket).await.unwrap();
    tx.commit().await.unwrap();
    let cap = CliAgentsCapability::parse(&json!({
        "version": 1,
        "engines": ["pi"],
        "terminal": {"name": "herdr-core", "version": "1", "ready": true}
    }))
    .unwrap();
    let link = Link {
        socket,
        round: None,
        installed: true,
        ready: true,
        cap,
        meta: DeviceMeta::default(),
        tx: mpsc::channel(8).0,
        sessions: HashMap::new(),
        generations: HashMap::new(),
        review_generations: HashMap::new(),
        turns: HashMap::new(),
    };
    h.links().unwrap().insert("d".into(), link);
    (h, socket, user)
}

#[tokio::test]
async fn hub_list_sub_list_deltas_and_hide_carry_mobile_notify() {
    isolated(|db| async move {
        let now = now_ms();
        let (h, socket, user) = setup_hub(
            &db,
            &format!(
                "INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
                   VALUES(app.current_wid(),'r1','d:pi:main','d','协作','/repo','{{}}','active',{now},{now});
                 INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at)
                   VALUES(app.current_wid(),'tw1','r1','w1','pi','d','d:pi:worker','/repo','default','active',{now},{now});
                 INSERT INTO app.cli_team_worker_pool(wid,id,lead_key,source_worker_id,session_key,checkpoint_at,privacy_epoch,state,updated_at,expires_at)
                   VALUES(app.current_wid(),'pool1','d:pi:main','tw1','d:pi:pooled',{now},0,'available',{now},{exp});
                 INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,kind,created_at,updated_at)
                   VALUES(app.current_wid(),'wb-side','d:pi:side','d','pi','side',{now},{now});
                 INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,title,status,sent_at,created_at,updated_at)
                   VALUES(app.current_wid(),'bd1','b1','d:pi:bot','任务','running',{now},{now},{now});",
                exp = now + 600_000,
            ),
        )
        .await;

        let mut rx = h.0.events.subscribe();
        let mut frames = IncomingFrames::new(Round::default());
        let mut dir = json!({
            "type": "cli.sessions",
            "full": true,
            "seq": 1,
            "upserts": [
                {"engine":"pi","nativeId":"main","cwd":"/repo","configDir":"","state":"idle","title":"主会话","lastActivityAt":now},
                {"engine":"pi","nativeId":"worker","cwd":"/repo","configDir":"","state":"idle","title":"工人","lastActivityAt":now},
                {"engine":"pi","nativeId":"pooled","cwd":"/repo","configDir":"","state":"idle","title":"复用工人","lastActivityAt":now},
                {"engine":"pi","nativeId":"fork","cwd":"/repo","configDir":"","state":"idle","title":"分叉","forkOf":"d:pi:main","lastActivityAt":now},
                {"engine":"pi","nativeId":"side","cwd":"/repo","configDir":"","state":"idle","title":"侧聊","lastActivityAt":now},
                {"engine":"pi","nativeId":"bot","cwd":"/repo","configDir":"","state":"idle","title":"派活","lastActivityAt":now}
            ],
            "removes": []
        });
        h.receive_frame("d", socket, &mut frames, &mut dir)
            .await
            .unwrap();

        // 1. Directory `list.delta` carries accurate mobileNotify.
        let mut delta = None;
        while let Ok(ev) = rx.try_recv() {
            if ev["type"] == "list.delta" {
                delta = Some(ev);
                break;
            }
        }
        let delta = delta.expect("directory must emit list.delta");
        let check_list = |arr: &[Value], ctx_name: &str| {
            let by_key: HashMap<&str, bool> = arr
                .iter()
                .map(|s| {
                    (
                        s["key"].as_str().unwrap(),
                        s["mobileNotify"].as_bool().expect(ctx_name),
                    )
                })
                .collect();
            assert_eq!(by_key.get("d:pi:main"), Some(&true), "{ctx_name}: main");
            for excluded in [
                "d:pi:worker",
                "d:pi:pooled",
                "d:pi:fork",
                "d:pi:side",
                "d:pi:bot",
            ] {
                assert_eq!(
                    by_key.get(excluded),
                    Some(&false),
                    "{ctx_name}: {excluded}"
                );
            }
        };
        check_list(delta["upserts"].as_array().unwrap(), "directory list.delta");

        // 2 & 3. HTTP `list` and WS `sub.list` both build sessions via `Hub::sessions(&user, None)`
        // which calls `apply_mobile_notify` on the full session list.
        let list_sessions = h.sessions(&user, None).await.unwrap();
        check_list(&list_sessions, "HTTP list / WS sub.list");

        // 4. Permission/effort update emits `list.delta` with mobileNotify.
        let mut meta_frame = json!({
            "type": "cli.sessions",
            "full": false,
            "seq": 2,
            "upserts": [
                {"engine":"pi","nativeId":"main","cwd":"/repo","configDir":"","state":"idle","title":"主会话","permissions":"full","effort":"high","lastActivityAt":now + 10}
            ],
            "removes": []
        });
        h.receive_frame("d", socket, &mut frames, &mut meta_frame)
            .await
            .unwrap();
        let mut perm_delta = None;
        while let Ok(ev) = rx.try_recv() {
            if ev["type"] == "list.delta" {
                perm_delta = Some(ev);
            }
        }
        let perm_delta = perm_delta.expect("permission update emits list.delta");
        assert_eq!(perm_delta["upserts"][0]["key"], "d:pi:main");
        assert_eq!(perm_delta["upserts"][0]["mobileNotify"], true);

        // 5. Single `hide` & batch `hide` emit `list.delta` with updated mobileNotify=false when hidden.
        h.change(
            &h.0.job,
            "hide",
            json!({"key":"d:pi:main","hidden":true}),
            &call(),
        )
        .await
        .unwrap();
        let mut hide_delta = None;
        while let Ok(ev) = rx.try_recv() {
            if ev["type"] == "list.delta" {
                hide_delta = Some(ev);
            }
        }
        let hide_delta = hide_delta.expect("single hide emits list.delta");
        assert_eq!(hide_delta["upserts"][0]["hidden"], true);
        assert_eq!(hide_delta["upserts"][0]["mobileNotify"], false);

        // Unhide via batch `keys` restores mobileNotify=true for main while keeping worker=false.
        h.change(
            &h.0.job,
            "hide",
            json!({"keys":["d:pi:main","d:pi:worker"],"hidden":false}),
            &call(),
        )
        .await
        .unwrap();
        let mut batch_delta = None;
        while let Ok(ev) = rx.try_recv() {
            if ev["type"] == "list.delta" {
                batch_delta = Some(ev);
            }
        }
        let batch_delta = batch_delta.expect("batch hide emits list.delta");
        let map: HashMap<&str, bool> = batch_delta["upserts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| (s["key"].as_str().unwrap(), s["mobileNotify"].as_bool().unwrap()))
            .collect();
        assert_eq!(map.get("d:pi:main"), Some(&true));
        assert_eq!(map.get("d:pi:worker"), Some(&false));
    })
    .await;
}

#[tokio::test]
async fn hub_attention_broadcast_dedupes_running_heartbeats_and_matches_overview_needs_you() {
    isolated(|db| async move {
        let now = now_ms();
        let (h, socket, user) = setup_hub(&db, "").await;
        h.listing_subscribed();
        let mut rx = h.0.events.subscribe();
        let mut frames = IncomingFrames::new(Round::default());

        // 1. Initial idle -> running emits one attention frame with working + stable since.
        let mut dir1 = json!({
            "type": "cli.sessions",
            "full": true,
            "seq": 1,
            "upserts": [{"engine":"pi","nativeId":"main","cwd":"/repo","configDir":"","state":"running","title":"主会话","lastActivityAt":now}],
            "removes": []
        });
        h.receive_frame("d", socket, &mut frames, &mut dir1)
            .await
            .unwrap();
        h.flush_attention_now(&user).await.unwrap();
        let mut att_frames = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if ev["type"] == "attention" {
                att_frames.push(ev);
            }
        }
        assert_eq!(att_frames.len(), 1);
        let since1 = att_frames[0]["sessions"][0]["since"].as_i64().unwrap();
        assert_eq!(att_frames[0]["sessions"][0]["phase"], "working");

        // 2. Repeated running heartbeat with higher lastActivityAt MUST NOT re-broadcast attention.
        let mut dir2 = json!({
            "type": "cli.sessions",
            "full": false,
            "seq": 2,
            "upserts": [{"engine":"pi","nativeId":"main","cwd":"/repo","configDir":"","state":"running","title":"主会话","lastActivityAt":now + 5_000}],
            "removes": []
        });
        h.receive_frame("d", socket, &mut frames, &mut dir2)
            .await
            .unwrap();
        h.flush_attention_now(&user).await.unwrap();
        let mut extra_att = 0;
        while let Ok(ev) = rx.try_recv() {
            if ev["type"] == "attention" {
                extra_att += 1;
            }
        }
        assert_eq!(
            extra_att, 0,
            "unchanged running heartbeat must not re-broadcast attention"
        );
        let mut read = h.0.store.read(&user).await.unwrap();
        let snap = h.attention_snapshot_tx(&mut read, false).await.unwrap();
        drop(read);
        assert_eq!(snap["sessions"][0]["since"], since1);

        // 3. `attention.needsYou` matches `/api/state` `overview_for_state` `needsYou`
        // across request creation and holding.
        let mut tx = h.write(&h.0.job, &call()).await.unwrap();
        tx.cli_event(
            "d:pi:main",
            &json!({"type":"cli.request","id":"r1","kind":"permission","tool":"read","summary":"读文件"}),
            &h.0.cipher,
            "personal",
            "local-owner",
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let mut read = h.0.store.read(&user).await.unwrap();
        let snap_req = h.attention_snapshot_tx(&mut read, false).await.unwrap();
        let overview_req = h.overview_for_state(&mut read).await.unwrap();
        drop(read);
        assert_eq!(snap_req["needsYou"], 1);
        assert_eq!(overview_req["needsYou"], snap_req["needsYou"]);

        // Hold request -> both drop to 0.
        let mut tx = h.write(&h.0.job, &call()).await.unwrap();
        tx.cli_hold_request("d:pi:main", "r1", true).await.unwrap();
        tx.commit().await.unwrap();

        let mut read = h.0.store.read(&user).await.unwrap();
        let snap_held = h.attention_snapshot_tx(&mut read, false).await.unwrap();
        let overview_held = h.overview_for_state(&mut read).await.unwrap();
        drop(read);
        assert_eq!(snap_held["needsYou"], 0);
        assert_eq!(overview_held["needsYou"], snap_held["needsYou"]);
    })
    .await;
}
