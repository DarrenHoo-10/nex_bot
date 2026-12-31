use super::*;
use core_store::{
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};

const KEY: &str = "d:codex:n";
#[tokio::test]
async fn isolated_reconnect_duplicate_and_cross_workspace() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        assert!(db.other.read(&ctx).await.is_err());
        let cipher = WorkspaceCipher::from_root(&[7; 32], None).unwrap();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        db.seed(&store,&ctx,&f,&format!("INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
        VALUES(app.current_wid(),'d','ws','owner','test','linux','1','bound','[]',1,1,'{a}')")).await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.cli_link("d", a).await.unwrap();
        let directory = json!({"full":true,"seq":1,"upserts":[{"engine":"codex","nativeId":"n","cwd":"/tmp/example","configDir":"","state":"idle","title":"session","lastActivityAt":1000}],"removes":[]});
        tx.cli_directory("d", &directory).await.unwrap();
        let input =
            json!({"delivery":"queue","requestId":"r","clientMessageId":"c","text":"synthetic"});
        let one = tx.cli_submit(KEY, &input, &cipher).await.unwrap();
        assert_eq!(one, tx.cli_submit(KEY, &input, &cipher).await.unwrap());
        let mut other = input.clone();
        other["text"] = json!("different");
        assert_eq!(
            tx.cli_submit(KEY, &other, &cipher).await,
            Err(CoreError::Conflict)
        );
        tx.commit().await.unwrap();
        let claim = || async {
            let mut tx = store.write(&ctx, &f).await.unwrap();
            let claim = tx
                .cli_claim(KEY, a, Some("terminal"), &cipher)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            claim
        };
        let (first, second) = tokio::join!(claim(), claim());
        assert_ne!(first.is_some(), second.is_some());
        let op = first.or(second).unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            &format!(
                "UPDATE app.devices SET connection='{b}' WHERE wid=app.current_wid() AND id='d'"
            ),
        )
        .await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert_eq!(tx.cli_connected("d", a).await, Err(CoreError::Busy));
        assert_eq!(tx.cli_connected("d", b).await, Err(CoreError::Busy));
        assert_eq!(tx.cli_link("d", a).await, Err(CoreError::Busy));
        tx.cli_link("d", b).await.unwrap();
        assert_eq!(tx.cli_connected("d", a).await, Err(CoreError::Busy));
        tx.cli_recover(true, &cipher).await.unwrap();
        assert!(tx.cli_claim(KEY, b, None, &cipher).await.unwrap().is_none());
        let reply = json!({"opId":op.id,"ok":true,"result":{"started":true,"turn":1,"delivery":"unconfirmed"}});
        assert!(!tx.cli_reply("another", &reply, &cipher).await.unwrap());
        assert!(tx.cli_reply("d", &reply, &cipher).await.unwrap());
        assert_eq!(
            tx.cli_send_receipt(KEY, "r", "c").await.unwrap()["status"],
            "claimed"
        );
        let mut late = reply;
        late["result"]["delivery"] = json!("confirmed");
        assert!(tx.cli_reply("d", &late, &cipher).await.unwrap());
        let saved = tx.cli_send_receipt(KEY, "r", "c").await.unwrap();
        assert_eq!(saved["status"], "confirmed");
        assert!(tx.cli_reply("d", &late, &cipher).await.unwrap());
        assert_eq!(saved, tx.cli_send_receipt(KEY, "r", "c").await.unwrap());
        assert!(tx.cli_claim(KEY, b, None, &cipher).await.unwrap().is_none());
        let mut history = json!({"items":[{"id":"a","kind":"user","ts":1,"text":"first","seq":1},{"id":"b","kind":"assistant","ts":1,"text":"second","seq":1}],"epoch":2});
        assert!(tx.cli_history(KEY, &history, &cipher).await.unwrap());
        history["epoch"] = json!(1);
        assert!(!tx.cli_history(KEY, &history, &cipher).await.unwrap());
        let page = tx.cli_page(KEY, Some("b"), false, &cipher).await.unwrap();
        assert_eq!(page["items"][0]["id"], "a");
        tx.commit().await.unwrap();
    }
    isolated(scenario).await
}

#[test]
fn route_count_and_timeouts() {
    assert_eq!(ROUTES.len(), 51);
    assert_eq!(timeout_ms("send"), 70000);
    assert_eq!(timeout_ms("compact"), 300000);
}

#[tokio::test]
async fn pi_fractional_directory_roundtrips_as_integer_millis() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let mut v = json!({"type":"cli.sessions","full":true,"seq":1,"upserts":[{
            "engine":"pi","nativeId":"sample","configDir":"","cwd":"/sample","state":"stopped",
            "title":"test","createdAt":1700000000000.75,"lastActivityAt":1700000000002.5
        }],"removes":[]});
        pi_time::frame(&mut v);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.cli_directory("device", &v).await.unwrap();
        tx.commit().await.unwrap();
        let rows = store
            .read(&ctx)
            .await
            .unwrap()
            .cli_list(Some("device:pi:sample"))
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        for field in ["createdAt", "lastActivityAt"] {
            assert!(rows[0][field].is_i64());
            assert_eq!(rows[0][field], v["upserts"][0][field]);
        }
    }
    isolated(scenario).await
}

#[tokio::test]
async fn assistance_enables_translation_while_keeping_session_summary_disabled() {
    use core_domain::{
        access::{Grant, GrantVerifier, SignedEnvelope, Verification},
        ports::Authorize,
    };
    use core_wire::{
        internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
        public::RouteId,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct JobFixture(Uuid);
    impl GrantVerifier for JobFixture {
        async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(req.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::Job("cli.test".into()),
                Default::default(),
                1,
                None,
            ))
        }
    }
    impl Extensions for JobFixture {
        fn wake<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a str,
            _: &'a str,
            _: &'a Call,
        ) -> Pending<'a, ()> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
        fn handle<'a>(&'a self, _: &'a str, _: Uuid, _: Value) -> Pending<'a, ExtensionReply> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
        fn write_result<'a>(&'a self, _: &'a str, _: Uuid, _: Value) -> Pending<'a, ()> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
    }
    struct FakeAssistance {
        fail: AtomicBool,
        calls: AtomicUsize,
    }
    impl Assistance for FakeAssistance {
        fn available<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            selection: &'a Value,
            _: &'a Call,
        ) -> Pending<'a, bool> {
            let ok = selection["connectionId"] == "default" && selection["model"] == "gpt-4o";
            Box::pin(async move { Ok(ok) })
        }
        fn perform<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            task: &'a Task,
            _: &'a Call,
        ) -> Pending<'a, Value> {
            let kind = task.kind.clone();
            let fail = self.fail.load(Ordering::SeqCst);
            if kind == "translation" {
                self.calls.fetch_add(1, Ordering::SeqCst);
            }
            Box::pin(async move {
                if kind != "translation" {
                    return Err(CoreError::MissingService);
                }
                if fail {
                    return Err(CoreError::Invalid);
                }
                Ok(json!({"text": "打开 [[NEX_0]] 继续处理"}))
            })
        }
        fn receipt<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            kind: &'a str,
            _: &'a str,
            _: &'a Call,
        ) -> Pending<'a, Value> {
            let ok = kind == "translation";
            Box::pin(async move {
                if ok {
                    Err(CoreError::Invalid)
                } else {
                    Err(CoreError::MissingService)
                }
            })
        }
    }

    async fn scenario(db: Database) {
        let store = db.store().await;
        let fixture = Arc::new(JobFixture(db.wid));
        let raw = serde_json::to_vec(&RouteEnvelope {
            version: ROUTE_VERSION,
            wid: db.wid,
            target: Target::Workspace,
            route: "JOB /cli".into(),
            session_id: None,
            session_version: None,
            cut_epoch: 1,
            request_id: Uuid::new_v4(),
            deadline: i64::MAX,
            nonce: "fixture".into(),
        })
        .unwrap();
        let job = fixture
            .check(
                SignedEnvelope {
                    raw: &raw,
                    signature: b"fixture",
                },
                "JOB",
                RouteId("/cli"),
                &call(),
            )
            .await
            .unwrap();
        let fence = job.claim(&store, &call()).await.unwrap();
        let cipher = Arc::new(WorkspaceCipher::from_root(&[19; 32], None).unwrap());
        let saved_summary = cipher
            .encrypt_json(&json!({"goal":"旧目标","done":["已完成"],"now":"进行中","next":""}))
            .unwrap();
        let digest = cipher
            .encrypt_json(
                &json!({"startedAt":1000,"prompt":"fix bug","reply":"done","plan":{"done":[],"doing":""},"events":[]}),
            )
            .unwrap();
        let secret = cipher.encrypt("SYNTHETIC_API_KEY").unwrap();
        db.seed(
            &store,
            &job,
            &fence,
            &format!(
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                 INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.secrets(wid,id,ciphertext) VALUES(app.current_wid(),'k','{secret}');
                 INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,enabled,is_default,sort_order)
                   VALUES(app.current_wid(),'default','personal','local-owner','Test','openai','https://api.example.test','k','gpt-4o','active',1,true,true,1);
                 INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,title,last_activity_at,first_seen_at,updated_at)
                   VALUES(app.current_wid(),'{KEY}','d','codex','n','','/tmp/work','idle','Session',2000,1,2000);
                 INSERT INTO app.cli_agent_turns(wid,session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at)
                   VALUES(app.current_wid(),'{KEY}','t1',1000,1500,'end','{digest}',1500);
                 INSERT INTO app.cli_summary_settings(wid,id,connection_id,model,version)
                   VALUES(app.current_wid(),1,'default','gpt-4o',1);
                 INSERT INTO app.cli_agent_summaries(wid,session_key,summary_json,covered_until,covered_turn_id,model,generated_at)
                   VALUES(app.current_wid(),'{KEY}','{saved_summary}',1500,'t1','gpt-4o',1600);"
            ),
        )
        .await;
        let mut tx = store.write(&job, &fence).await.unwrap();
        tx.cli_history(
            KEY,
            &json!({"items":[{"id":"m1","kind":"assistant","ts":1200,"text":"Open file.rs to continue","seq":1}],"epoch":1}),
            &cipher,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let hub = Hub::new(store.clone(), job.clone(), cipher, fixture).unwrap();
        let assistance = Arc::new(FakeAssistance {
            fail: AtomicBool::new(false),
            calls: AtomicUsize::new(0),
        });
        hub.bind_assistance(assistance.clone()).unwrap();

        // Even an old client explicitly opting in must not restart next-step suggestions.
        let path = "next-step/settings";
        assert_eq!(
            hub.change(&job, path, json!({"enabled":true}), &call())
                .await
                .unwrap(),
            json!({"enabled":false})
        );
        assert_eq!(
            hub.query(&job, path, json!({}), &call()).await.unwrap(),
            json!({"enabled":false})
        );

        // Session auto-summary stays disabled even with historical rows & bound Assistance.
        assert_eq!(
            hub.query(&job, "summary-settings", json!({}), &call())
                .await
                .unwrap(),
            json!({"selection": null, "available": false, "version": 0})
        );
        assert_eq!(
            hub.query(&job, "session-summary", json!({"key": KEY}), &call())
                .await
                .unwrap(),
            json!({})
        );
        assert!(matches!(
            hub.change(
                &job,
                "summary-settings",
                json!({"version": 0, "selection": {"connectionId": "default", "model": "gpt-4o"}}),
                &call(),
            )
            .await,
            Err(CoreError::Legacy { status: 410, .. })
        ));
        let timeline = hub
            .query(
                &job,
                "timeline",
                json!({"from": "500", "to": "2500"}),
                &call(),
            )
            .await
            .unwrap();
        assert_eq!(timeline["summaryModel"], Value::Null);
        assert_eq!(timeline["sessions"].as_array().unwrap().len(), 1);
        assert!(timeline["sessions"][0].get("summary").is_none());
        assert_eq!(
            timeline["sessions"][0]["turns"].as_array().unwrap().len(),
            1
        );

        // Translation settings reject unavailable model and accept available one.
        assert_eq!(
            hub.change(
                &job,
                "translation-settings",
                json!({"version": 0, "selection": {"connectionId": "missing", "model": "gpt-4o"}}),
                &call(),
            )
            .await,
            Err(CoreError::Invalid)
        );
        let saved = hub
            .change(
                &job,
                "translation-settings",
                json!({"version": 0, "selection": {"connectionId": "default", "model": "gpt-4o"}}),
                &call(),
            )
            .await
            .unwrap();
        assert_eq!(saved["available"], true);
        assert_eq!(saved["version"], 1);

        // Manual translation invokes Assistance once, restores markers, and caches replay.
        let body = json!({"key": KEY, "itemId": "m1", "source": "Open file.rs to continue", "manual": true});
        let first = hub
            .change(&job, "translate", body.clone(), &call())
            .await
            .unwrap();
        assert_eq!(first["translation"], "打开 file.rs 继续处理");
        assert_eq!(assistance.calls.load(Ordering::SeqCst), 1);
        let second = hub.change(&job, "translate", body, &call()).await.unwrap();
        assert_eq!(second["translation"], "打开 file.rs 继续处理");
        assert_eq!(assistance.calls.load(Ordering::SeqCst), 1);

        // Provider failure returns CLI_TRANSLATION_FAILED and allows retry after clearing cache.
        hub.change(
            &job,
            "translation-settings",
            json!({"version": 1, "selection": {"connectionId": "default", "model": "gpt-4o"}}),
            &call(),
        )
        .await
        .unwrap();
        assistance.fail.store(true, Ordering::SeqCst);
        let fail_body = json!({"key": KEY, "itemId": "m1", "source": "Open file.rs to continue", "manual": true});
        assert_eq!(
            hub.change(&job, "translate", fail_body.clone(), &call())
                .await,
            Err(CoreError::CLI_TRANSLATION_FAILED)
        );
        assistance.fail.store(false, Ordering::SeqCst);
        let retried = hub
            .change(&job, "translate", fail_body, &call())
            .await
            .unwrap();
        assert_eq!(retried["translation"], "打开 file.rs 继续处理");
    }
    isolated(scenario).await
}

#[tokio::test]
async fn hub_fork_idempotency_conflict_anchor_and_reconcile_without_duplicate() {
    use core_domain::{
        access::{Grant, GrantVerifier, Session, SignedEnvelope, Verification},
        ports::Authorize,
    };
    use core_wire::{
        internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
        public::RouteId,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct UserFixture(Uuid);
    impl GrantVerifier for UserFixture {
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
                    id: "sess-owner".into(),
                    version: 1,
                }),
            ))
        }
    }
    struct JobExt(Uuid);
    impl GrantVerifier for JobExt {
        async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(req.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::Job("cli.fork.test".into()),
                Default::default(),
                1,
                None,
            ))
        }
    }
    impl Extensions for JobExt {
        fn wake<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a str,
            _: &'a str,
            _: &'a Call,
        ) -> Pending<'a, ()> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
        fn handle<'a>(&'a self, _: &'a str, _: Uuid, _: Value) -> Pending<'a, ExtensionReply> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
        fn write_result<'a>(&'a self, _: &'a str, _: Uuid, _: Value) -> Pending<'a, ()> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
    }
    struct FakeForkPort {
        unknown: AtomicBool,
        performs: AtomicUsize,
        receipts: AtomicUsize,
    }
    impl Assistance for FakeForkPort {
        fn available<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a Value,
            _: &'a Call,
        ) -> Pending<'a, bool> {
            Box::pin(async { Ok(false) })
        }
        fn perform<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            task: &'a Task,
            _: &'a Call,
        ) -> Pending<'a, Value> {
            let kind = task.kind.clone();
            let bot = task.input["botId"].as_str().unwrap_or("").to_owned();
            let unknown = self.unknown.load(Ordering::SeqCst);
            if kind == "fork" {
                self.performs.fetch_add(1, Ordering::SeqCst);
            }
            Box::pin(async move {
                if kind != "fork" {
                    return Err(CoreError::MissingService);
                }
                if unknown {
                    return Err(CoreError::UnknownEffect);
                }
                Ok(json!({"botId": bot, "conversationId": "conv-1"}))
            })
        }
        fn receipt<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            kind: &'a str,
            _: &'a str,
            _: &'a Call,
        ) -> Pending<'a, Value> {
            let ok = kind == "fork";
            if ok {
                self.receipts.fetch_add(1, Ordering::SeqCst);
            }
            Box::pin(async move {
                if ok {
                    Ok(json!({"botId": "bot-1", "conversationId": "conv-1"}))
                } else {
                    Err(CoreError::MissingService)
                }
            })
        }
    }

    async fn scenario(db: Database) {
        let store = db.store().await;
        let ext = Arc::new(JobExt(db.wid));
        let job_raw = serde_json::to_vec(&RouteEnvelope {
            version: ROUTE_VERSION,
            wid: db.wid,
            target: Target::Workspace,
            route: "JOB /cli".into(),
            session_id: None,
            session_version: None,
            cut_epoch: 1,
            request_id: Uuid::new_v4(),
            deadline: i64::MAX,
            nonce: "job".into(),
        })
        .unwrap();
        let job = ext
            .check(
                SignedEnvelope {
                    raw: &job_raw,
                    signature: b"job",
                },
                "JOB",
                RouteId("/cli"),
                &call(),
            )
            .await
            .unwrap();
        let user_raw = serde_json::to_vec(&RouteEnvelope {
            version: ROUTE_VERSION,
            wid: db.wid,
            target: Target::Workspace,
            route: "POST /api/cli-agents/fork".into(),
            session_id: Some("sess-owner".into()),
            session_version: Some(1),
            cut_epoch: 1,
            request_id: Uuid::new_v4(),
            deadline: i64::MAX,
            nonce: "user".into(),
        })
        .unwrap();
        let user = UserFixture(db.wid)
            .check(
                SignedEnvelope {
                    raw: &user_raw,
                    signature: b"user",
                },
                "POST",
                RouteId("/api/cli-agents/fork"),
                &call(),
            )
            .await
            .unwrap();
        let fence = job.claim(&store, &call()).await.unwrap();
        let cipher = Arc::new(WorkspaceCipher::from_root(&[29; 32], None).unwrap());
        db.seed(
            &store,
            &job,
            &fence,
            &format!(
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                 INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,title,last_activity_at,first_seen_at,updated_at)
                   VALUES(app.current_wid(),'{KEY}','d','codex','n','','/tmp/work','idle','Session',2000,1,2000);"
            ),
        )
        .await;
        let mut tx = store.write(&job, &fence).await.unwrap();
        tx.cli_history(
            KEY,
            &json!({"items":[
                {"id":"u1","kind":"user","ts":1100,"text":"Fix login","seq":1},
                {"id":"m1","kind":"assistant","ts":1200,"text":"Done fixing login","seq":2}
            ],"epoch":1}),
            &cipher,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let hub = Hub::new(store.clone(), job.clone(), cipher.clone(), ext).unwrap();
        let port = Arc::new(FakeForkPort {
            unknown: AtomicBool::new(false),
            performs: AtomicUsize::new(0),
            receipts: AtomicUsize::new(0),
        });
        hub.bind_assistance(port.clone()).unwrap();

        // Non-assistant anchor is rejected with 404 before any Assistance call.
        assert_eq!(
            hub.change(
                &user,
                "fork-message",
                json!({"key": KEY, "botId": "bot-1", "itemId": "u1", "requestId": "bad-anchor"}),
                &call(),
            )
            .await,
            Err(CoreError::NotFound)
        );
        assert_eq!(port.performs.load(Ordering::SeqCst), 0);

        // Message fork succeeds once; identical requestId replays without re-executing; mismatch conflicts.
        let req = json!({"key": KEY, "botId": "bot-1", "itemId": "m1", "requestId": "req-1"});
        let first = hub
            .change(&user, "fork-message", req.clone(), &call())
            .await
            .unwrap();
        assert_eq!(first, json!({"botId": "bot-1", "conversationId": "conv-1"}));
        assert_eq!(port.performs.load(Ordering::SeqCst), 1);
        assert_eq!(
            hub.change(&user, "fork-message", req, &call())
                .await
                .unwrap(),
            first
        );
        assert_eq!(port.performs.load(Ordering::SeqCst), 1);
        assert_eq!(
            hub.change(
                &user,
                "fork-message",
                json!({"key": KEY, "botId": "bot-2", "itemId": "m1", "requestId": "req-1"}),
                &call(),
            )
            .await,
            Err(CoreError::Conflict)
        );

        // Uncertain outcome stays pending (Busy on retry) and reconciles via receipt without duplicating perform.
        port.unknown.store(true, Ordering::SeqCst);
        let unk_req = json!({"key": KEY, "botId": "bot-1", "requestId": "req-unk"});
        assert_eq!(
            hub.change(&user, "fork", unk_req.clone(), &call()).await,
            Err(CoreError::UnknownEffect)
        );
        assert_eq!(port.performs.load(Ordering::SeqCst), 2);
        assert!(matches!(
            hub.change(&user, "fork", unk_req.clone(), &call()).await,
            Err(CoreError::Cli {
                code: CliErrorCode::Busy,
                ..
            })
        ));
        assert_eq!(port.performs.load(Ordering::SeqCst), 2);

        let mut tx = store.write(&job, &fence).await.unwrap();
        let pending = tx
            .cli_take_task("fork", Some("user:fork:req-unk"), &cipher)
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        assert!(pending.reconcile);
        let settled = hub.execute(&job, &fence, &pending, &call()).await.unwrap();
        assert_eq!(
            settled,
            json!({"botId": "bot-1", "conversationId": "conv-1"})
        );
        assert_eq!(port.performs.load(Ordering::SeqCst), 2);
        assert_eq!(port.receipts.load(Ordering::SeqCst), 1);
        assert_eq!(
            hub.change(&user, "fork", unk_req, &call()).await.unwrap(),
            settled
        );
        assert_eq!(port.performs.load(Ordering::SeqCst), 2);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn sessions_exclude_group_cli_scope_from_memory_title_and_brief() {
    use core_domain::{
        access::{Grant, GrantVerifier, SignedEnvelope, Verification},
        ports::Authorize,
    };
    use core_wire::{
        internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
        public::RouteId,
    };

    struct JobExt(Uuid);
    impl GrantVerifier for JobExt {
        async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(req.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::Job("cli.matters.test".into()),
                Default::default(),
                1,
                None,
            ))
        }
    }
    impl Extensions for JobExt {
        fn wake<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a str,
            _: &'a str,
            _: &'a Call,
        ) -> Pending<'a, ()> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
        fn handle<'a>(&'a self, _: &'a str, _: Uuid, _: Value) -> Pending<'a, ExtensionReply> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
        fn write_result<'a>(&'a self, _: &'a str, _: Uuid, _: Value) -> Pending<'a, ()> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
    }

    async fn scenario(db: Database) {
        let store = db.store().await;
        let ext = Arc::new(JobExt(db.wid));
        let job_raw = serde_json::to_vec(&RouteEnvelope {
            version: ROUTE_VERSION,
            wid: db.wid,
            target: Target::Workspace,
            route: "JOB /cli".into(),
            session_id: None,
            session_version: None,
            cut_epoch: 1,
            request_id: Uuid::new_v4(),
            deadline: i64::MAX,
            nonce: "matters-job".into(),
        })
        .unwrap();
        let job = ext
            .check(
                SignedEnvelope {
                    raw: &job_raw,
                    signature: b"job",
                },
                "JOB",
                RouteId("/cli"),
                &call(),
            )
            .await
            .unwrap();
        let fence = job.claim(&store, &call()).await.unwrap();
        let cipher = Arc::new(WorkspaceCipher::from_root(&[41; 32], None).unwrap());

        let k_grp_direct = "d:codex:grp-lead";
        let k_grp_worker = "d:codex:grp-worker";
        let k_grp_pending = "d:codex:grp-pending";
        let k_reg_lead = "d:codex:reg-lead";
        let k_reg_worker = "d:codex:reg-worker";
        let k_regular = "d:codex:regular";
        let hash = "b".repeat(64);
        let turns_for = |k: &str| {
            json!([
                {"ref": format!("cli:{k}:t1"), "at": 1900},
                {"ref": format!("cli:{k}:t2"), "at": 1950}
            ])
            .to_string()
        };

        db.seed(
            &store,
            &job,
            &fence,
            &format!(
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                 INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,title,last_activity_at,first_seen_at,updated_at)
                   VALUES
                     (app.current_wid(),'{k_grp_direct}','d','codex','grp-lead','','/tmp/work','idle','NexAgent 新会话 · grp1',2000,1,2000),
                     (app.current_wid(),'{k_grp_worker}','d','codex','grp-worker','','/tmp/work','idle','NexAgent 新会话 · grp2',2000,1,2000),
                     (app.current_wid(),'{k_grp_pending}','d','codex','grp-pending','','/tmp/work','idle','NexAgent 新会话 · grp3',2000,1,2000),
                     (app.current_wid(),'{k_reg_worker}','d','codex','reg-worker','','/tmp/work','idle','NexAgent 新会话 · wrk1',2000,1,2000),
                     (app.current_wid(),'{k_regular}','d','codex','regular','','/tmp/work','idle','NexAgent 新会话 · reg1',2000,1,2000);
                 INSERT INTO app.group_cli_sessions(wid,session_key,group_id)
                   VALUES(app.current_wid(),'{k_grp_direct}','grp-1');
                 INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
                   VALUES
                     (app.current_wid(),'run-grp','{k_grp_direct}','d','group team','/tmp/work','{{}}','active',1000,1000),
                     (app.current_wid(),'run-reg','{k_reg_lead}','d','regular team','/tmp/work','{{}}','active',1000,1000);
                 INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at)
                   VALUES
                     (app.current_wid(),'w-grp-1','run-grp','worker-1','codex','d','{k_grp_worker}','/tmp/work','ask','active',1000,1000),
                     (app.current_wid(),'w-grp-pending','run-grp','worker-2','codex','d',NULL,'/tmp/work','ask','starting',1000,1000),
                     (app.current_wid(),'w-reg-1','run-reg','worker-1','codex','d','{k_reg_worker}','/tmp/work','ask','active',1000,1000);
                 INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,title,spec,status,created_at,updated_at)
                   VALUES
                     (app.current_wid(),'t-grp-pending','run-grp','w-grp-pending','task','spec','running',1000,1000),
                     (app.current_wid(),'t-reg-1','run-reg','w-reg-1','task','spec','running',1000,1000);
                 INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at,finished_at)
                   VALUES
                     (app.current_wid(),'op-grp-pending','d','{k_grp_pending}','start','{{}}','succeeded','team',1000,1100),
                     (app.current_wid(),'op-reg-1','d','{k_reg_worker}','start','{{}}','succeeded','team',1000,1100);
                 INSERT INTO app.cli_team_dispatches(wid,id,task_id,worker_id,start_op_id,status,created_at,updated_at)
                   VALUES
                     (app.current_wid(),'disp-grp-pending','t-grp-pending','w-grp-pending','op-grp-pending','starting',1000,1100),
                     (app.current_wid(),'disp-reg-1','t-reg-1','w-reg-1','op-reg-1','running',1000,1100);
                 INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
                   VALUES(app.current_wid(),'book-ws','personal','local-owner','matters-work','事项','', 'workspace','active',1,1000,1950,'work');
                 INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at,version,book_id,page_slug,summary)
                   VALUES
                     (app.current_wid(),'doc-grp-direct','personal','local-owner','workspace','群聊主会话记忆标题','kb/doc-1','{hash}','{{}}','active',1000,1950,1,'book-ws','grp-direct','群聊主会话结论'),
                     (app.current_wid(),'doc-grp-worker','personal','local-owner','workspace','群聊工人记忆标题','kb/doc-2','{hash}','{{}}','active',1000,1950,1,'book-ws','grp-worker','群聊工人结论'),
                     (app.current_wid(),'doc-grp-pending','personal','local-owner','workspace','群聊启动中工人记忆标题','kb/doc-3','{hash}','{{}}','active',1000,1950,1,'book-ws','grp-pending','群聊启动中工人结论'),
                     (app.current_wid(),'doc-reg-worker','personal','local-owner','workspace','普通协作工人记忆标题','kb/doc-4','{hash}','{{}}','active',1000,1950,1,'book-ws','reg-worker','普通协作工人结论'),
                     (app.current_wid(),'doc-regular','personal','local-owner','workspace','普通会话记忆标题','kb/doc-5','{hash}','{{}}','active',1000,1950,1,'book-ws','regular','普通会话结论');
                 INSERT INTO app.matter_pages(wid,document_id,project_key,aliases_json,open,ongoing,concluded_at,turns_json,absorbed_json,auto_version,edits_json,updated_at)
                   VALUES
                     (app.current_wid(),'doc-grp-direct','work','[]','群聊主会话待办',true,1950,'{t1}','[]',1,'{{}}',1950),
                     (app.current_wid(),'doc-grp-worker','work','[]','群聊工人待办',true,1950,'{t2}','[]',1,'{{}}',1950),
                     (app.current_wid(),'doc-grp-pending','work','[]','群聊启动中工人待办',true,1950,'{t3}','[]',1,'{{}}',1950),
                     (app.current_wid(),'doc-reg-worker','work','[]','普通协作工人待办',true,1950,'{t4}','[]',1,'{{}}',1950),
                     (app.current_wid(),'doc-regular','work','[]','普通会话待办',true,1950,'{t5}','[]',1,'{{}}',1950);",
                t1 = turns_for(k_grp_direct),
                t2 = turns_for(k_grp_worker),
                t3 = turns_for(k_grp_pending),
                t4 = turns_for(k_reg_worker),
                t5 = turns_for(k_regular),
            ),
        )
        .await;

        let hub = Hub::new(store.clone(), job.clone(), cipher.clone(), ext).unwrap();
        let list = hub.sessions(&job, None).await.unwrap();
        let by_key: HashMap<&str, &Value> = list
            .iter()
            .filter_map(|s| s["key"].as_str().map(|k| (k, s)))
            .collect();

        // 1. Direct group_cli_sessions entry: no memory title, brief, or workspace projectName.
        assert_eq!(by_key[k_grp_direct]["title"], "NexAgent 新会话 · grp1");
        assert!(by_key[k_grp_direct].get("titleSource").is_none());
        assert!(by_key[k_grp_direct].get("brief").is_none());
        assert!(by_key[k_grp_direct].get("briefKind").is_none());
        assert!(by_key[k_grp_direct].get("projectName").is_none());

        // 2. Worker of a group-lead team run: no memory title, brief, or workspace projectName.
        assert_eq!(by_key[k_grp_worker]["title"], "NexAgent 新会话 · grp2");
        assert!(by_key[k_grp_worker].get("titleSource").is_none());
        assert!(by_key[k_grp_worker].get("brief").is_none());
        assert!(by_key[k_grp_worker].get("briefKind").is_none());
        assert!(by_key[k_grp_worker].get("projectName").is_none());

        // 3. Group worker started via succeeded cli_agent_ops before worker.session_key writeback: no memory title, brief, or workspace projectName.
        assert_eq!(by_key[k_grp_pending]["title"], "NexAgent 新会话 · grp3");
        assert!(by_key[k_grp_pending].get("titleSource").is_none());
        assert!(by_key[k_grp_pending].get("brief").is_none());
        assert!(by_key[k_grp_pending].get("briefKind").is_none());
        assert!(by_key[k_grp_pending].get("projectName").is_none());

        // 4. Regular team worker (non-group lead): memory title, brief, briefKind, and projectName attached.
        assert_eq!(by_key[k_reg_worker]["title"], "普通协作工人记忆标题");
        assert_eq!(by_key[k_reg_worker]["titleSource"], "memory");
        assert_eq!(by_key[k_reg_worker]["brief"], "还差：普通协作工人待办");
        assert_eq!(by_key[k_reg_worker]["briefKind"], "open");
        assert_eq!(by_key[k_reg_worker]["projectName"], "事项");

        // 5. Regular standalone session: memory title, brief, briefKind, and projectName attached.
        assert_eq!(by_key[k_regular]["title"], "普通会话记忆标题");
        assert_eq!(by_key[k_regular]["titleSource"], "memory");
        assert_eq!(by_key[k_regular]["brief"], "还差：普通会话待办");
        assert_eq!(by_key[k_regular]["briefKind"], "open");
        assert_eq!(by_key[k_regular]["projectName"], "事项");
    }
    isolated(scenario).await
}

#[tokio::test]
async fn enrichment_cache_reuses_catalog_on_delta_refreshes_on_list_and_keeps_group_filter_fresh() {
    use core_domain::{
        access::{Grant, GrantVerifier, SignedEnvelope, Verification},
        ports::Authorize,
    };
    use core_wire::{
        internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
        public::RouteId,
    };

    struct JobExt(Uuid);
    impl GrantVerifier for JobExt {
        async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(req.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::Job("cli.enrichment-cache.test".into()),
                Default::default(),
                1,
                None,
            ))
        }
    }
    impl Extensions for JobExt {
        fn wake<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            _: &'a str,
            _: &'a str,
            _: &'a Call,
        ) -> Pending<'a, ()> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
        fn handle<'a>(&'a self, _: &'a str, _: Uuid, _: Value) -> Pending<'a, ExtensionReply> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
        fn write_result<'a>(&'a self, _: &'a str, _: Uuid, _: Value) -> Pending<'a, ()> {
            Box::pin(async { Err(CoreError::MissingService) })
        }
    }

    async fn scenario(db: Database) {
        let store = db.store().await;
        let ext = Arc::new(JobExt(db.wid));
        let job_raw = serde_json::to_vec(&RouteEnvelope {
            version: ROUTE_VERSION,
            wid: db.wid,
            target: Target::Workspace,
            route: "JOB /cli".into(),
            session_id: None,
            session_version: None,
            cut_epoch: 1,
            request_id: Uuid::new_v4(),
            deadline: i64::MAX,
            nonce: "cache-job".into(),
        })
        .unwrap();
        let job = ext
            .check(
                SignedEnvelope {
                    raw: &job_raw,
                    signature: b"job",
                },
                "JOB",
                RouteId("/cli"),
                &call(),
            )
            .await
            .unwrap();
        let fence = job.claim(&store, &call()).await.unwrap();
        let cipher = Arc::new(WorkspaceCipher::from_root(&[43; 32], None).unwrap());
        let k_regular = "d:codex:cache-regular";
        let hash = "c".repeat(64);
        let turns = json!([
            {"ref": format!("cli:{k_regular}:t1"), "at": 1900},
            {"ref": format!("cli:{k_regular}:t2"), "at": 1950}
        ])
        .to_string();

        db.seed(
            &store,
            &job,
            &fence,
            &format!(
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                 INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,title,last_activity_at,first_seen_at,updated_at)
                   VALUES(app.current_wid(),'{k_regular}','d','codex','cache-regular','','/tmp/work','idle','NexAgent 新会话 · reg1',2000,1,2000);
                 INSERT INTO app.kb_books(wid,id,workspace_id,owner_user_id,slug,title,description,scope,status,version,created_at,updated_at,project_key)
                   VALUES(app.current_wid(),'book-ws','personal','local-owner','matters-work','事项 · 旧项目','','workspace','active',1,1000,1950,'work');
                 INSERT INTO app.memory_documents(wid,id,workspace_id,owner_user_id,scope,title,storage_key,content_hash,source_json,status,created_at,updated_at,version,book_id,page_slug,summary)
                   VALUES(app.current_wid(),'doc-1','personal','local-owner','workspace','旧事项标题','kb/doc-1','{hash}','{{}}','active',1000,1950,1,'book-ws','p1','旧结论');
                 INSERT INTO app.matter_pages(wid,document_id,project_key,aliases_json,open,ongoing,concluded_at,turns_json,absorbed_json,auto_version,edits_json,updated_at)
                   VALUES(app.current_wid(),'doc-1','work','[]','旧待办',true,1950,'{turns}','[]',1,'{{}}',1950);"
            ),
        )
        .await;

        let hub = Hub::new(store.clone(), job.clone(), cipher.clone(), ext).unwrap();

        // 1. Opening full list populates the (wid, owner) catalog cache.
        let initial = hub.sessions(&job, None).await.unwrap();
        assert_eq!(initial[0]["title"], "旧事项标题");
        assert_eq!(initial[0]["brief"], "还差：旧待办");
        assert_eq!(initial[0]["projectName"], "旧项目");

        // Update matter title & book name directly in PG; within TTL, delta enrichment hits cache.
        db.seed(
            &store,
            &job,
            &fence,
            "UPDATE app.memory_documents SET title='新事项标题' WHERE wid=app.current_wid() AND id='doc-1';
             UPDATE app.matter_pages SET open='新待办' WHERE wid=app.current_wid() AND document_id='doc-1';
             UPDATE app.kb_books SET title='事项 · 新项目' WHERE wid=app.current_wid() AND id='book-ws';",
        )
        .await;

        let mut delta = vec![json!({
            "key": k_regular,
            "deviceId": "d",
            "engine": "codex",
            "nativeId": "cache-regular",
            "cwd": "/tmp/work",
            "state": "idle",
            "title": "NexAgent 新会话 · reg1",
            "lastActivityAt": 2000
        })];
        hub.enrich_session_list(&job, &mut delta).await.unwrap();
        assert_eq!(delta[0]["title"], "旧事项标题");
        assert_eq!(delta[0]["brief"], "还差：旧待办");
        assert_eq!(delta[0]["projectName"], "旧项目");

        // 2. Group-chat exclusion still queries PG fresh even while the catalog cache is warm.
        db.seed(
            &store,
            &job,
            &fence,
            &format!(
                "INSERT INTO app.group_cli_sessions(wid,session_key,group_id)
                 VALUES(app.current_wid(),'{k_regular}','grp-live');"
            ),
        )
        .await;
        let mut group_delta = vec![json!({
            "key": k_regular,
            "deviceId": "d",
            "engine": "codex",
            "nativeId": "cache-regular",
            "cwd": "/tmp/work",
            "state": "idle",
            "title": "NexAgent 新会话 · reg1",
            "lastActivityAt": 2000
        })];
        hub.enrich_session_list(&job, &mut group_delta)
            .await
            .unwrap();
        assert_eq!(group_delta[0]["title"], "NexAgent 新会话 · reg1");
        assert!(group_delta[0].get("brief").is_none());
        assert!(group_delta[0].get("projectName").is_none());

        // Remove from group again, then opening full list refreshes the catalog cache.
        db.seed(
            &store,
            &job,
            &fence,
            &format!(
                "DELETE FROM app.group_cli_sessions WHERE wid=app.current_wid() AND session_key='{k_regular}';"
            ),
        )
        .await;
        let refreshed = hub.sessions(&job, None).await.unwrap();
        assert_eq!(refreshed[0]["title"], "新事项标题");
        assert_eq!(refreshed[0]["brief"], "还差：新待办");
        assert_eq!(refreshed[0]["projectName"], "新项目");

        // Subsequent delta enrichment sees the refreshed catalog from cache.
        let mut delta_after = vec![json!({
            "key": k_regular,
            "deviceId": "d",
            "engine": "codex",
            "nativeId": "cache-regular",
            "cwd": "/tmp/work",
            "state": "idle",
            "title": "NexAgent 新会话 · reg1",
            "lastActivityAt": 2000
        })];
        hub.enrich_session_list(&job, &mut delta_after)
            .await
            .unwrap();
        assert_eq!(delta_after[0]["title"], "新事项标题");
        assert_eq!(delta_after[0]["brief"], "还差：新待办");
        assert_eq!(delta_after[0]["projectName"], "新项目");

        // 3. Cache is isolated by (wid, owner): another user key does not hit local-owner's entry.
        assert!(
            hub.cached_enrichment_catalog(db.wid, "local-owner", Instant::now())
                .is_some()
        );
        assert!(
            hub.cached_enrichment_catalog(db.wid, "other-user", Instant::now())
                .is_none()
        );
        assert!(
            hub.cached_enrichment_catalog(Uuid::new_v4(), "local-owner", Instant::now())
                .is_none()
        );
    }
    isolated(scenario).await
}
