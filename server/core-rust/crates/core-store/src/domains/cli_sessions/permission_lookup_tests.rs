use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};

const SYNC_HEAD: &str = "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())";

fn assert_indexed_settings_plan(plan: Vec<String>, label: &str) {
    let text = plan.join("\n");
    assert!(
        !text.contains("Seq Scan on cli_agent_ops"),
        "{label} must not seq-scan cli_agent_ops:\n{text}"
    );
    assert!(
        !text.contains("Unique"),
        "{label} must not run workspace-wide DISTINCT ON:\n{text}"
    );
    assert!(
        text.contains("cli_agent_ops_session_permissions"),
        "{label} must use cli_agent_ops_session_permissions:\n{text}"
    );
    assert!(
        text.contains("cli_agent_ops_session_effort"),
        "{label} must use cli_agent_ops_session_effort:\n{text}"
    );
}

#[tokio::test]
async fn permission_and_effort_lookups_preserve_precedence_downgrade_legacy_and_gap_recovery() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let frame = json!({
            "full": true,
            "seq": 1,
            "removes": [],
            "upserts": [
                {
                    "engine": "claude",
                    "nativeId": "legacy-auto",
                    "cwd": "/demo",
                    "configDir": "",
                    "state": "idle",
                    "title": "legacy",
                    "lastActivityAt": 2000,
                    "permissions": "full",
                    "effort": "max"
                },
                {
                    "engine": "claude",
                    "nativeId": "downgraded",
                    "cwd": "/demo",
                    "configDir": "",
                    "state": "idle",
                    "title": "downgraded",
                    "lastActivityAt": 3000,
                    "permissions": "full",
                    "effort": "max"
                },
                {
                    "engine": "pi",
                    "nativeId": "unrecorded",
                    "cwd": "/demo",
                    "configDir": "",
                    "state": "idle",
                    "title": "unrecorded",
                    "lastActivityAt": 1000,
                    "permissions": "full",
                    "effort": "high"
                }
            ]
        });
        tx.cli_directory("d", &frame).await.unwrap();

        // Legacy row with finished_at IS NULL and permissions='auto' normalizes
        // to 'ask'; tie on coalesce(finished_at, created_at) resolves by legacy_seq.
        sqlx::query(
            "INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at,finished_at) VALUES
             (app.current_wid(),'leg-1','d','d:claude:legacy-auto','start','{\"permissions\":\"readonly\",\"effort\":\"low\"}','succeeded','user',100,NULL),
             (app.current_wid(),'leg-2','d','d:claude:legacy-auto','continue','{\"permissions\":\"auto\"}','succeeded','user',100,NULL),
             (app.current_wid(),'leg-bad','d','d:claude:legacy-auto','continue','{\"permissions\":\"full\",\"effort\":\"max\"}','failed','user',500,500),
             (app.current_wid(),'leg-sent','d','d:claude:legacy-auto','continue','{\"permissions\":\"full\",\"effort\":\"max\"}','sent','user',600,NULL),
             (app.current_wid(),'leg-unk','d','d:claude:legacy-auto','continue','{\"permissions\":\"full\",\"effort\":\"max\"}','unknown','user',700,700),
             (app.current_wid(),'leg-send-perm','d','d:claude:legacy-auto','send','{\"permissions\":\"full\",\"effort\":\"max\"}','succeeded','user',800,800)",
        )
        .execute(tx.connection())
        .await
        .unwrap();

        // Downgrade/revocation from full -> readonly must win, while later
        // non-permission/invalid/empty ops must neither overwrite nor erase it.
        sqlx::query(
            "INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at,finished_at) VALUES
             (app.current_wid(),'dg-1','d','d:claude:downgraded','start','{\"permissions\":\"full\",\"effort\":\"low\"}','succeeded','user',100,110),
             (app.current_wid(),'dg-2','d','d:claude:downgraded','send','{\"claudeSettings\":{\"effort\":\"high\"}}','succeeded','user',120,130),
             (app.current_wid(),'dg-3','d','d:claude:downgraded','continue','{\"permissions\":\"readonly\",\"effort\":\"medium\"}','succeeded','user',140,150),
             (app.current_wid(),'dg-4','d','d:claude:downgraded','continue','{}','succeeded','user',160,170),
             (app.current_wid(),'dg-5','d','d:claude:downgraded','continue','{\"permissions\":\"invalid\",\"effort\":\"\"}','succeeded','user',180,190),
             (app.current_wid(),'dg-6','d','d:claude:downgraded','send','{\"claudeSettings\":{\"effort\":\"\"}}','succeeded','user',200,210),
             (app.current_wid(),'dg-7','d','d:claude:downgraded','send','{\"claudeSettings\":null,\"effort\":\"max\"}','succeeded','user',220,230),
             (app.current_wid(),'dg-8','d','d:claude:downgraded','continue','{\"permissions\":\"full\",\"effort\":\"max\"}','failed','user',240,250)",
        )
        .execute(tx.connection())
        .await
        .unwrap();

        // Turn counter for visible upserts verification.
        sqlx::query(
            "INSERT INTO app.cli_turn_end(wid,session_key,turn,ended_at)
             VALUES(app.current_wid(),'d:claude:downgraded',7,250)",
        )
        .execute(tx.connection())
        .await
        .unwrap();

        // Legacy TEXT may be malformed or represent valid JSON that cannot
        // be stored as jsonb. Never revive an older full grant on corruption.
        sqlx::query(
            r#"INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at) VALUES
               (app.current_wid(),'old-full','d','d:claude:broken','start','{"permissions":"full"}','succeeded','user',1),
               (app.current_wid(),'broken','d','d:claude:broken','continue','{"effort":','succeeded','user',2),
               (app.current_wid(),'escaped','d','d:claude:broken','send','{"claudeSettings":{"\u0065ffort":"high"}}','succeeded','user',3),
               (app.current_wid(),'nul','d','d:claude:broken','send','{"claudeSettings":{"effort":"\u0000"}}','succeeded','user',4)"#,
        )
        .execute(tx.connection())
        .await
        .unwrap();
        let recovered = tx.cli_session_settings("d:claude:broken").await.unwrap();
        assert_eq!(recovered.permissions, CliSessionPermission::Unknown);
        assert!(recovered.permissions.inherited().is_err());
        assert_eq!(recovered.effort.as_deref(), Some("high"));

        // Authoritative settings across all lookup entrypoints.
        assert_eq!(
            tx.cli_session_settings("d:claude:legacy-auto")
                .await
                .unwrap(),
            CliSessionSettings {
                permissions: CliSessionPermission::Recorded("ask".into()),
                effort: Some("low".into()),
            }
        );
        assert_eq!(
            tx.cli_session_settings("d:claude:downgraded")
                .await
                .unwrap(),
            CliSessionSettings {
                permissions: CliSessionPermission::Recovered("readonly".into()),
                effort: Some("medium".into()),
            }
        );
        assert_eq!(
            tx.cli_session_settings("d:pi:unrecorded").await.unwrap(),
            CliSessionSettings::default()
        );
        assert_eq!(
            tx.cli_session_settings("malformed-without-colon")
                .await
                .unwrap(),
            CliSessionSettings::default()
        );

        let meta = tx
            .cli_session_meta("d:claude:downgraded")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(meta.engine, "claude");
        assert_eq!(meta.permissions.inherited().unwrap(), Some("readonly"));
        assert_eq!(meta.effort.as_deref(), Some("medium"));
        assert!(tx.cli_session_meta("d:pi:missing").await.unwrap().is_none());

        // Single-session and full list both honor authoritative values and keep
        // unrecorded sessions free of fabricated permissions/effort.
        let one = tx.cli_list(Some("d:claude:downgraded")).await.unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0]["permissions"], "readonly");
        assert_eq!(one[0]["effort"], "medium");
        assert!(tx.cli_list(Some("d:pi:missing")).await.unwrap().is_empty());

        let all = tx.cli_list(None).await.unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0]["key"], "d:claude:downgraded");
        assert_eq!(all[0]["permissions"], "readonly");
        assert_eq!(all[0]["effort"], "medium");
        assert_eq!(all[1]["key"], "d:claude:legacy-auto");
        assert_eq!(all[1]["permissions"], "ask");
        assert_eq!(all[1]["effort"], "low");
        assert_eq!(all[2]["key"], "d:pi:unrecorded");
        assert!(all[2].get("permissions").is_none());
        assert!(all[2].get("effort").is_none());

        // cli_visible_upserts ignores untrusted sync permissions/effort,
        // deduplicates duplicate frame entries, skips unknown keys, and returns
        // empty map on empty upserts.
        let dup_frame = json!({
            "upserts": [
                {"engine": "claude", "nativeId": "downgraded", "permissions": "full", "effort": "max"},
                {"engine": "claude", "nativeId": "downgraded", "permissions": "full", "effort": "max"},
                {"engine": "claude", "nativeId": "legacy-auto", "permissions": "full"},
                {"engine": "pi", "nativeId": "unrecorded", "permissions": "full"},
                {"engine": "pi", "nativeId": "never-accepted", "permissions": "full"}
            ]
        });
        let visible = tx.cli_visible_upserts("d", &dup_frame).await.unwrap();
        assert_eq!(visible.len(), 3);
        assert_eq!(visible["d:claude:downgraded"]["permissions"], "readonly");
        assert_eq!(visible["d:claude:downgraded"]["effort"], "medium");
        assert_eq!(visible["d:claude:downgraded"]["turn"], 7);
        assert_eq!(visible["d:claude:legacy-auto"]["permissions"], "ask");
        assert_eq!(visible["d:claude:legacy-auto"]["effort"], "low");
        assert_eq!(visible["d:claude:legacy-auto"]["turn"], 0);
        assert!(visible["d:pi:unrecorded"].get("permissions").is_none());
        assert!(visible["d:pi:unrecorded"].get("effort").is_none());
        assert!(
            tx.cli_visible_upserts("d", &json!({"upserts": []}))
                .await
                .unwrap()
                .is_empty()
        );

        // Discovery gap: session disappears from cli_agent_sessions, yet
        // cli_session_settings still resolves persisted ops and re-discovery
        // restores authoritative values rather than untrusted frame fields.
        tx.cli_directory(
            "d",
            &json!({"full": true, "seq": 2, "removes": [], "upserts": []}),
        )
        .await
        .unwrap();
        assert!(tx.cli_list(None).await.unwrap().is_empty());
        assert_eq!(
            tx.cli_session_settings("d:claude:downgraded")
                .await
                .unwrap(),
            CliSessionSettings {
                permissions: CliSessionPermission::Recovered("readonly".into()),
                effort: Some("medium".into()),
            }
        );

        let rediscover = json!({
            "full": false,
            "seq": 3,
            "removes": [],
            "upserts": [{
                "engine": "claude",
                "nativeId": "downgraded",
                "cwd": "/demo",
                "configDir": "",
                "state": "idle",
                "title": "back",
                "lastActivityAt": 4000,
                "permissions": "full",
                "effort": "max"
            }]
        });
        tx.cli_directory("d", &rediscover).await.unwrap();
        let after_gap = tx.cli_visible_upserts("d", &rediscover).await.unwrap();
        assert_eq!(after_gap["d:claude:downgraded"]["permissions"], "readonly");
        assert_eq!(after_gap["d:claude:downgraded"]["effort"], "medium");
        tx.commit().await.unwrap();
    }
    isolated(run).await;
}

#[tokio::test]
async fn damaged_launch_only_recovers_the_last_restriction_and_keeps_reads_available() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let cipher = WorkspaceCipher::from_root(&[31; 32], None).unwrap();
        for (engine, previous, damage, expected) in [
            ("codex", "readonly", "{", Some("readonly")),
            ("claude", "plan", r#"{"note":"\u0000"}"#, Some("plan")),
            ("claude", "full", "{", None),
            ("claude", "edits", r#"{"permissions":false}"#, None),
            ("codex", "ask", "[]", None),
            ("codex", "none", "{", None),
        ] {
            let key = format!("d:{engine}:{previous}");
            let frame = json!({"full":false, "removes":[], "upserts":[{
                "engine":engine, "nativeId":previous, "cwd":"/demo", "configDir":"",
                "state":"stopped", "title":"sample", "lastActivityAt":1, "permissions":"full"
            }]});
            tx.cli_directory("d", &frame).await.unwrap();
            if previous != "none" {
                sqlx::query("INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
                    VALUES(app.current_wid(),$1,'d',$1,'start',$2,'succeeded','user',1)")
                    .bind(&key).bind(json!({"permissions":previous}).to_string())
                    .execute(tx.connection()).await.unwrap();
            }
            // Equal timestamps exercise the legacy order. Later omitted
            // options, failed operations and another device cannot erase damage.
            sqlx::query(r#"INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at) VALUES
                (app.current_wid(),$1||'-bad','d',$1,'continue',$2,'succeeded','user',1),
                (app.current_wid(),$1||'-gap','d',$1,'continue','{"effort":"high"}','succeeded','user',2),
                (app.current_wid(),$1||'-failed','d',$1,'start','{"permissions":"full"}','failed','user',3),
                (app.current_wid(),$1||'-other','b',$1,'start','{"permissions":"full"}','succeeded','user',4)"#)
                .bind(&key).bind(damage).execute(tx.connection()).await.unwrap();
            let settings = tx.cli_session_settings(&key).await.unwrap();
            let meta = tx.cli_session_meta(&key).await.unwrap().unwrap();
            assert_eq!(settings.permissions, meta.permissions);
            assert_eq!(settings.effort.as_deref(), Some("high"));
            if let Some(mode) = expected {
                assert_eq!(
                    settings.permissions,
                    CliSessionPermission::Recovered(mode.into())
                );
            } else {
                assert_eq!(settings.permissions, CliSessionPermission::Unknown);
            }
            let listed = tx.cli_list(Some(&key)).await.unwrap();
            let visible = tx.cli_visible_upserts("d", &frame).await.unwrap();
            for row in [&listed[0], &visible[&key]] {
                assert_eq!(row["permissions"].as_str(), expected);
                assert_eq!(row["permissionsUnknown"] == true, expected.is_none());
                assert_eq!(row["effort"], "high");
            }
            assert!(tx.cli_page(&key, None, false, &cipher).await.is_ok());
            sqlx::query(r#"INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
                VALUES(app.current_wid(),$1||'-fresh','d',$1,'continue','{"permissions":"ask"}','succeeded','user',5)"#)
                .bind(&key).execute(tx.connection()).await.unwrap();
            assert_eq!(
                tx.cli_session_settings(&key).await.unwrap().permissions,
                CliSessionPermission::Recorded("ask".into())
            );
        }

        // Exhausting the bounded history is not proof of an external session.
        sqlx::query("INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
            SELECT app.current_wid(),'gap-'||n,'d','d:codex:readonly','continue','{}','succeeded','user',n
            FROM generate_series(10,80) n").execute(tx.connection()).await.unwrap();
        assert_eq!(
            tx.cli_session_settings("d:codex:readonly")
                .await
                .unwrap()
                .permissions,
            CliSessionPermission::Unknown
        );
    }
    isolated(run).await;
}

#[tokio::test]
async fn handoff_rechecks_saved_grants_before_restart_or_queue_dispatch() {
    use core_domain::domains::cli_environment::sessions::{LaunchAction, Link, terminal_plan};
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let c = WorkspaceCipher::from_root(&[32; 32], None).unwrap();
        let socket = Uuid::new_v4();
        postgres_tests::connect(&mut tx, socket).await;
        let link = Link {
            socket,
            syncing: false,
            features: vec!["permissions".into(), "permissionModes".into()],
        };
        for (name, mode) in [("p", "plan"), ("f", "full")] {
            let key = format!("d:claude:{name}");
            tx.cli_directory(
                "d",
                &json!({"full":false,"removes":[],"upserts":[{
                    "engine":"claude","nativeId":name,"cwd":"/demo","configDir":"","state":"idle",
                    "liveIn":"desktop","title":"sample","lastActivityAt":1
                }]}),
            )
            .await
            .unwrap();
            let id = tx.cli_board_id(&key).await.unwrap();
            let saved = json!({"handoffGen":name,"startedKey":key,"targetAccountId":"target",
                               "launchDirty":true,"permissions":"full"});
            tx.cli_save_pending(&id, &saved, &c).await.unwrap();
            sqlx::query("INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at) VALUES
                (app.current_wid(),$1,'d',$1,'start',$2,'succeeded','user',1),
                (app.current_wid(),$1||'-bad','d',$1,'continue','{','succeeded','user',2)")
                .bind(&key).bind(json!({"permissions":mode}).to_string()).execute(tx.connection()).await.unwrap();
            if mode == "plan" {
                let (_, view) = tx.cli_terminal_view(&key, &c).await.unwrap().unwrap();
                let plan = terminal_plan(&key, view.pending.unwrap(), json!({}), &link).unwrap();
                assert_eq!(plan.action, LaunchAction::Restart(key.clone()));
                assert_eq!(plan.launch["permissions"], "plan");
                let op = tx
                    .cli_prepare_terminal(&id, &plan, &c)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(op.op, "continue");
                assert_eq!(op.args["permissions"], "plan");
            } else {
                assert!(tx.cli_terminal_view(&key, &c).await.is_err());
                assert!(
                    tx.cli_launch_options(&id, &json!({"effort":"low"}), &c)
                        .await
                        .is_err()
                );
                let (_, view) = tx
                    .cli_terminal_view_for_launch(&key, &c, Some("ask"))
                    .await
                    .unwrap()
                    .unwrap();
                let plan = terminal_plan(
                    &key,
                    view.pending.unwrap(),
                    json!({"permissions":"ask"}),
                    &link,
                )
                .unwrap();
                assert_eq!(plan.launch["permissions"], "ask");
                tx.cli_submit(&key,&json!({"text":"sample","delivery":"queue","requestId":"q","clientMessageId":"q"}),&c).await.unwrap();
                assert!(
                    tx.cli_claim(&key, socket, None, &c)
                        .await
                        .unwrap()
                        .is_none()
                );
                let queue = tx.cli_queue(&key, &c).await.unwrap();
                assert_eq!(queue["paused"], true);
                assert_eq!(queue["entries"][0]["status"], "pending");
                tx.cli_launch_options(&id, &json!({"permissions":"ask"}), &c)
                    .await
                    .unwrap();
                let board = tx.cli_lock_board(&id).await.unwrap();
                let op = tx
                    .cli_terminal_launch(&id, name, counter(&board["version"]).unwrap(), socket, &c)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(op.args["permissions"], "ask");
                let updated = tx.cli_lock_board(&id).await.unwrap();
                assert!(
                    handoff::pending(&updated, &c)
                        .unwrap()
                        .get("permissionSelected")
                        .is_none()
                );
            }
        }
    }
    isolated(run).await;
}

#[tokio::test]
async fn permission_lookup_enforces_workspace_and_device_isolation() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;

        let other_wid: Uuid = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        let (other_ctx, _) = workspace(other_wid, 1);
        let other_fence = other_ctx.claim(&db.other, &call()).await.unwrap();
        db.seed(&db.other, &other_ctx, &other_fence, SYNC_HEAD)
            .await;

        // Seed another workspace with identical device/session key and full permissions.
        let mut other_tx = db.other.write(&other_ctx, &other_fence).await.unwrap();
        other_tx
            .cli_directory(
                "dev-a",
                &json!({
                    "full": true,
                    "seq": 1,
                    "removes": [],
                    "upserts": [{
                        "engine": "claude",
                        "nativeId": "shared",
                        "cwd": "/other",
                        "configDir": "",
                        "state": "idle",
                        "title": "other",
                        "lastActivityAt": 5000
                    }]
                }),
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at,finished_at)
             VALUES(app.current_wid(),'other-op','dev-a','dev-a:claude:shared','start','{\"permissions\":\"full\",\"effort\":\"max\"}','succeeded','user',900,900)",
        )
        .execute(other_tx.connection())
        .await
        .unwrap();
        other_tx.commit().await.unwrap();

        // Seed current workspace with dev-a (readonly/low) and dev-b, plus a
        // cross-device op row carrying dev-a's session_key under device_id='dev-b'.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.cli_directory(
            "dev-a",
            &json!({
                "full": true,
                "seq": 1,
                "removes": [],
                "upserts": [
                    {
                        "engine": "claude",
                        "nativeId": "shared",
                        "cwd": "/a",
                        "configDir": "",
                        "state": "idle",
                        "title": "a-shared",
                        "lastActivityAt": 2000
                    },
                    {
                        "engine": "claude",
                        "nativeId": "clean",
                        "cwd": "/a",
                        "configDir": "",
                        "state": "idle",
                        "title": "a-clean",
                        "lastActivityAt": 1500
                    }
                ]
            }),
        )
        .await
        .unwrap();
        tx.cli_directory(
            "dev-b",
            &json!({
                "full": true,
                "seq": 1,
                "removes": [],
                "upserts": [{
                    "engine": "claude",
                    "nativeId": "only-b",
                    "cwd": "/b",
                    "configDir": "",
                    "state": "idle",
                    "title": "b",
                    "lastActivityAt": 3000
                }]
            }),
        )
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
             VALUES(app.current_wid(),'dev-a:claude:wrong-owner','dev-b','claude','wrong-owner','','/b','idle',2500,1,1)",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at,finished_at) VALUES
             (app.current_wid(),'a-own','dev-a','dev-a:claude:shared','start','{\"permissions\":\"readonly\",\"effort\":\"low\"}','succeeded','user',100,100),
             (app.current_wid(),'b-spoof-shared','dev-b','dev-a:claude:shared','continue','{\"permissions\":\"full\",\"effort\":\"max\"}','succeeded','user',500,500),
             (app.current_wid(),'b-spoof-clean','dev-b','dev-a:claude:clean','start','{\"permissions\":\"full\",\"effort\":\"max\"}','succeeded','user',500,500),
             (app.current_wid(),'b-own','dev-b','dev-b:claude:only-b','start','{\"permissions\":\"edits\",\"effort\":\"high\"}','succeeded','user',200,200)",
        )
        .execute(tx.connection())
        .await
        .unwrap();

        // Neither the other workspace nor dev-b's mismatched op can bleed into dev-a.
        assert_eq!(
            tx.cli_session_settings("dev-a:claude:shared")
                .await
                .unwrap(),
            CliSessionSettings {
                permissions: CliSessionPermission::Recorded("readonly".into()),
                effort: Some("low".into()),
            }
        );
        assert_eq!(
            tx.cli_session_settings("dev-a:claude:clean").await.unwrap(),
            CliSessionSettings::default()
        );
        let shared_meta = tx
            .cli_session_meta("dev-a:claude:shared")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            shared_meta.permissions.inherited().unwrap(),
            Some("readonly")
        );
        assert!(
            tx.cli_session_meta("dev-a:claude:wrong-owner")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(shared_meta.effort.as_deref(), Some("low"));

        let listed = tx.cli_list(Some("dev-a:claude:clean")).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].get("permissions").is_none());
        assert!(listed[0].get("effort").is_none());

        let visible_a = tx
            .cli_visible_upserts(
                "dev-a",
                &json!({
                    "upserts": [
                        {"engine": "claude", "nativeId": "shared"},
                        {"engine": "claude", "nativeId": "clean"},
                        {"engine": "claude", "nativeId": "only-b"},
                        {"engine": "claude", "nativeId": "wrong-owner"}
                    ]
                }),
            )
            .await
            .unwrap();
        assert_eq!(visible_a.len(), 2);
        assert_eq!(visible_a["dev-a:claude:shared"]["permissions"], "readonly");
        assert_eq!(visible_a["dev-a:claude:shared"]["effort"], "low");
        assert!(visible_a["dev-a:claude:clean"].get("permissions").is_none());
        assert!(!visible_a.contains_key("dev-b:claude:only-b"));
        assert!(!visible_a.contains_key("dev-a:claude:wrong-owner"));
        tx.commit().await.unwrap();
    }
    isolated(run).await;
}

#[tokio::test]
async fn permission_and_effort_queries_use_partial_indexes_without_scanning_unrelated_ops() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;

        let installed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version = 1043 AND success)
             AND to_regclass('app.cli_agent_ops_session_permissions') IS NOT NULL
             AND to_regclass('app.cli_agent_ops_session_effort') IS NOT NULL",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(
            installed,
            "migration 1043 partial indexes must be installed"
        );

        // Seed 200 active sessions across two devices plus 10,000 cli_agent_ops
        // rows dominated by plain sends and deleted-session history.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
             SELECT app.current_wid(),
                    CASE WHEN n <= 100 THEN 'd' ELSE 'other' END || ':claude:s-' || n,
                    CASE WHEN n <= 100 THEN 'd' ELSE 'other' END,
                    'claude', 's-' || n, '', '/demo', 'idle', 10000 + n, 1, 1
             FROM generate_series(1, 200) n",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        tx.commit().await.unwrap();

        for start in (1_i64..=10000).step_by(500) {
            if start % 2000 == 1 {
                store.renew_current().await.unwrap();
            }
            let end = (start + 499).min(10000);
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            sqlx::query(
                "INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at,finished_at)
                 SELECT app.current_wid(),
                        'op-' || n,
                        CASE
                          WHEN n <= 5000 THEN 'd'
                          WHEN n % 2 = 0 THEN 'other'
                          ELSE 'd'
                        END,
                        CASE
                          WHEN n <= 4000 THEN 'd:claude:s-1'
                          WHEN n <= 5000 THEN 'd:claude:s-2'
                          ELSE CASE WHEN n % 2 = 0 THEN 'other' ELSE 'd' END || ':claude:deleted-' || (n % 300)
                        END,
                        CASE
                          WHEN n % 250 = 1 THEN 'continue'
                          WHEN n % 250 = 2 THEN 'start'
                          ELSE 'send'
                        END,
                        CASE
                          WHEN n % 250 = 1 THEN '{\"permissions\":\"ask\"}'
                          WHEN n % 250 = 2 THEN '{\"permissions\":\"full\",\"effort\":\"low\"}'
                          WHEN n % 500 = 3 THEN '{\"claudeSettings\":{\"effort\":\"medium\"}}'
                          ELSE '{\"turn\":1,\"length\":42}'
                        END,
                        CASE WHEN n % 20 = 0 THEN 'failed' ELSE 'succeeded' END,
                        'user',
                        n,
                        n + 1
                 FROM generate_series($1::bigint, $2::bigint) n",
            )
            .bind(start)
            .bind(end)
            .execute(tx.connection())
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }

        // Write latest authoritative settings on the active target sessions.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at,finished_at) VALUES
             (app.current_wid(),'active-1-perm','d','d:claude:s-1','continue','{\"permissions\":\"readonly\"}','succeeded','user',20000,20001),
             (app.current_wid(),'active-1-eff','d','d:claude:s-1','send','{\"claudeSettings\":{\"effort\":\"high\"}}','succeeded','user',20002,20003),
             (app.current_wid(),'active-2-perm','d','d:claude:s-2','start','{\"permissions\":\"auto\",\"effort\":\"low\"}','succeeded','user',20004,20005)",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        tx.commit().await.unwrap();

        for name in ["cli_agent_ops", "cli_agent_sessions", "cli_turn_end"] {
            sqlx::query(&format!("ANALYZE app.{name}"))
                .execute(&db.admin)
                .await
                .unwrap();
        }

        let mut read = store.read(&ctx).await.unwrap();
        let explain =
            |sql: &str| format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) {sql}");

        let settings_plan: Vec<String> =
            sqlx::query_scalar(&explain(settings_lookup::SESSION_SETTINGS_QUERY))
                .bind("d")
                .bind("d:claude:s-1")
                .fetch_all(read.connection())
                .await
                .unwrap();
        assert_indexed_settings_plan(settings_plan, "cli_session_settings");

        let meta_plan: Vec<String> =
            sqlx::query_scalar(&explain(settings_lookup::SESSION_META_QUERY))
                .bind("d:claude:s-1")
                .fetch_all(read.connection())
                .await
                .unwrap();
        assert_indexed_settings_plan(meta_plan, "cli_session_meta");

        let list_one_plan: Vec<String> =
            sqlx::query_scalar(&explain(settings_lookup::LIST_ONE_QUERY))
                .bind("d:claude:s-1")
                .fetch_all(read.connection())
                .await
                .unwrap();
        assert_indexed_settings_plan(list_one_plan, "cli_list(Some)");

        let list_all_plan: Vec<String> =
            sqlx::query_scalar(&explain(settings_lookup::LIST_ALL_QUERY))
                .fetch_all(read.connection())
                .await
                .unwrap();
        assert_indexed_settings_plan(list_all_plan, "cli_list(None)");

        let visible_plan: Vec<String> =
            sqlx::query_scalar(&explain(settings_lookup::VISIBLE_UPSERTS_QUERY))
                .bind("d")
                .bind(["d:claude:s-1".to_owned(), "d:claude:s-2".to_owned()].as_slice())
                .fetch_all(read.connection())
                .await
                .unwrap();
        assert_indexed_settings_plan(visible_plan, "cli_visible_upserts");

        // Verify actual outputs on the large fixture match latest ops.
        assert_eq!(
            read.cli_session_settings("d:claude:s-1").await.unwrap(),
            CliSessionSettings {
                permissions: CliSessionPermission::Recorded("readonly".into()),
                effort: Some("high".into()),
            }
        );
        let visible = read
            .cli_visible_upserts(
                "d",
                &json!({
                    "upserts": [
                        {"engine": "claude", "nativeId": "s-1"},
                        {"engine": "claude", "nativeId": "s-2"}
                    ]
                }),
            )
            .await
            .unwrap();
        assert_eq!(visible["d:claude:s-1"]["permissions"], "readonly");
        assert_eq!(visible["d:claude:s-1"]["effort"], "high");
        assert_eq!(visible["d:claude:s-2"]["permissions"], "ask");
        assert_eq!(visible["d:claude:s-2"]["effort"], "low");
    }
    isolated(run).await;
}

#[tokio::test]
async fn display_cache_refreshes_only_changed_sessions_and_preserves_snapshot_order() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SYNC_HEAD).await;
        db.seed(&store, &ctx, &fence, "INSERT INTO app.cli_agent_sessions
            (wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
            SELECT app.current_wid(),'d:pi:'||n,'d','pi',n::text,'','/demo','idle',n,1,1
            FROM generate_series(1,3) n").await;
        let mut before = store.read(&ctx).await.unwrap();
        let original = before.cli_display_sessions().await.unwrap();
        let first = before.cli_cache_generation().unwrap();
        assert_eq!(original, before.cli_list(None).await.unwrap());
        assert_eq!(original[0]["key"], "d:pi:3");
        let mut abandoned = store.write(&ctx,&fence).await.unwrap();
        sqlx::query("UPDATE app.cli_agent_sessions SET title='discard' WHERE key='d:pi:3'")
            .execute(abandoned.connection()).await.unwrap();
        drop(abandoned);
        let warm = store.read(&ctx).await.unwrap().cli_cache_generation().unwrap();
        assert!(std::sync::Arc::ptr_eq(&first,&warm));
        db.seed(&store,&ctx,&fence,r#"UPDATE app.cli_agent_sessions SET last_activity_at=8 WHERE key='d:pi:1';
            INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
            VALUES(app.current_wid(),'new','d','d:pi:1','start','{"permissions":"readonly","effort":"low"}','succeeded','user',8);
            DELETE FROM app.cli_agent_sessions WHERE key='d:pi:2'"#).await;
        let mut fresh = store.read(&ctx).await.unwrap();
        let current = fresh.cli_display_sessions().await.unwrap();
        assert_eq!(current, fresh.cli_list(None).await.unwrap());
        assert_eq!(current.len(),2);
        assert_eq!(current[0]["key"],"d:pi:1");
        assert_eq!(current[0]["permissions"],"readonly");
        let filled = fresh.cli_cache_generation().unwrap();
        assert!(std::sync::Arc::ptr_eq(&first.data.get().unwrap()[0], &filled.data.get().unwrap()[1]));
        assert_eq!(before.cli_display_sessions().await.unwrap(), original);
        db.seed(&store,&ctx,&fence,r#"INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
            VALUES(app.current_wid(),'later','d','d:pi:1','continue','{"permissions":"plan"}','succeeded','user',9)"#).await;
        let mut after = store.read(&ctx).await.unwrap();
        let changed = after.cli_display_sessions().await.unwrap();
        assert_eq!(changed[0]["permissions"],"plan");
        assert_eq!(changed[0]["effort"],"low");
    }).await;
}
