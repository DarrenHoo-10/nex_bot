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
        tx.lock_workflow().await.unwrap();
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
        tx.lock_workflow().await.unwrap();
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
async fn hub_next_step_respects_visibility_pause_settings_native_and_never_sends_to_device() {
    use core_domain::{
        access::{Grant, GrantVerifier, SignedEnvelope, Verification},
        ports::Authorize,
    };
    use core_wire::{
        internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
        public::RouteId,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct JobExt(Uuid);
    impl GrantVerifier for JobExt {
        async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
            Ok(req.grant(
                RouteTarget {
                    wid: self.0,
                    target: Target::Workspace,
                },
                Principal::Job("cli.next_step.test".into()),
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
    struct FakeNextPort {
        unknown: AtomicBool,
        performs: AtomicUsize,
        receipts: AtomicUsize,
    }
    impl Assistance for FakeNextPort {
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
            let unknown = self.unknown.load(Ordering::SeqCst);
            if kind == "next_step" {
                self.performs.fetch_add(1, Ordering::SeqCst);
            }
            Box::pin(async move {
                if kind != "next_step" {
                    return Err(CoreError::MissingService);
                }
                if unknown {
                    return Err(CoreError::UnknownEffect);
                }
                Ok(json!({
                    "text": "{\"suggestion\":\"继续运行测试\"}",
                    "usage": {"inputTokens": 50, "outputTokens": 8}
                }))
            })
        }
        fn receipt<'a>(
            &'a self,
            _: &'a WorkspaceContext,
            kind: &'a str,
            _: &'a str,
            _: &'a Call,
        ) -> Pending<'a, Value> {
            let ok = kind == "next_step";
            if ok {
                self.receipts.fetch_add(1, Ordering::SeqCst);
            }
            Box::pin(async move {
                if ok {
                    Err(CoreError::UnknownEffect)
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
            nonce: "next-job".into(),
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
        let cipher = Arc::new(WorkspaceCipher::from_root(&[37; 32], None).unwrap());
        let secret = cipher.encrypt("SYNTHETIC_API_KEY").unwrap();
        let digest = cipher
            .encrypt_json(&json!({"startedAt":1000,"prompt":"fix","reply":"done","plan":{"done":[],"doing":""},"events":[]}))
            .unwrap();
        db.seed(
            &store,
            &job,
            &fence,
            &format!(
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                 INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.secrets(wid,id,ciphertext) VALUES(app.current_wid(),'k','{secret}');
                 INSERT INTO app.model_connections(wid,id,workspace_id,owner_user_id,display_name,provider_id,endpoint,credential_ref,default_model,status,created_at,enabled,is_default,sort_order)
                   VALUES(app.current_wid(),'default','personal','local-owner','Default','openai','https://api.example.test','k','gpt-4o','active',1,true,true,1);
                 INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,title,last_activity_at,first_seen_at,updated_at)
                   VALUES(app.current_wid(),'{KEY}','d','codex','n','','/tmp/work','idle','Session',2000,1,2000);
                 INSERT INTO app.cli_session_attention(wid,session_key,workspace_id,owner_user_id,phase,turn_device_ended_at,turn_ended_at,turn_reason)
                   VALUES(app.current_wid(),'{KEY}','personal','local-owner','done',1500,1500,'end');
                 INSERT INTO app.cli_agent_turns(wid,session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at)
                   VALUES(app.current_wid(),'{KEY}','t1',1000,1500,'end','{digest}',1500);"
            ),
        )
        .await;
        let mut tx = store.write(&job, &fence).await.unwrap();
        tx.cli_history(
            KEY,
            &json!({"items":[
                {"id":"u1","kind":"user","turnId":"t1","ts":1100,"text":"Fix tests","seq":1},
                {"id":"m1","kind":"assistant","turnId":"t1","ts":1200,"text":"Fixed the tests","seq":2}
            ],"epoch":1}),
            &cipher,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let hub = Hub::new(store.clone(), job.clone(), cipher.clone(), ext).unwrap();
        let port = Arc::new(FakeNextPort {
            unknown: AtomicBool::new(false),
            performs: AtomicUsize::new(0),
            receipts: AtomicUsize::new(0),
        });
        hub.bind_assistance(port.clone()).unwrap();
        let (device_tx, mut device_rx) = mpsc::channel(8);
        let cap = CliAgentsCapability::parse(&json!({
            "version": 1,
            "engines": ["codex"],
            "terminal": {"name": "herdr-core", "version": "1.0.0", "ready": true}
        }))
        .unwrap();
        hub.0.links.lock().unwrap().insert(
            "d".into(),
            Link {
                socket: Uuid::new_v4(),
                round: None,
                installed: true,
                ready: true,
                cap,
                meta: DeviceMeta::default(),
                tx: device_tx,
                sessions: HashMap::new(),
                generations: HashMap::new(),
                review_generations: HashMap::new(),
                turns: HashMap::new(),
            },
        );
        hub.0.streams.lock().unwrap().watchers.insert(KEY.into(), 1);
        let mut events = hub.0.events.subscribe();

        // Setting defaults to disabled and can be enabled.
        assert_eq!(
            hub.query(&job, "next-step/settings", json!({}), &call())
                .await
                .unwrap(),
            json!({"enabled": false})
        );
        assert_eq!(
            hub.change(
                &job,
                "next-step/settings",
                json!({"enabled": true}),
                &call()
            )
            .await
            .unwrap(),
            json!({"enabled": true})
        );

        let schedule_and_run = |src: &'static str| {
            let store = store.clone();
            let job = job.clone();
            let fence = fence.clone();
            let cipher = cipher.clone();
            let hub = hub.clone();
            async move {
                let mut tx = store.write(&job, &fence).await.unwrap();
                tx.lock_workflow().await.unwrap();
                tx.cli_schedule("next_step", KEY, src, &json!({"endedAt": 1500}), 0, &cipher)
                    .await
                    .unwrap();
                let task = tx
                    .cli_take_task("next_step", Some(src), &cipher)
                    .await
                    .unwrap()
                    .unwrap();
                tx.commit().await.unwrap();
                hub.execute(&job, &fence, &task, &call()).await
            }
        };

        // Hidden session skips without calling model or setting cooldown.
        db.seed(
            &store,
            &job,
            &fence,
            &format!("UPDATE app.cli_agent_sessions SET hidden=1 WHERE wid=app.current_wid() AND key='{KEY}'"),
        )
        .await;
        assert_eq!(schedule_and_run("ns-hidden").await.unwrap(), Value::Null);
        assert_eq!(port.performs.load(Ordering::SeqCst), 0);
        db.seed(
            &store,
            &job,
            &fence,
            &format!("UPDATE app.cli_agent_sessions SET hidden=0 WHERE wid=app.current_wid() AND key='{KEY}'"),
        )
        .await;

        // Global pause skips model call and clears watched suggestion.
        hub.change(&job, "pause", json!({"paused": true}), &call())
            .await
            .unwrap();
        let cleared = events.try_recv().unwrap();
        assert_eq!(cleared["type"], "suggestion");
        assert_eq!(cleared["text"], "");
        assert_eq!(schedule_and_run("ns-paused").await.unwrap(), Value::Null);
        assert_eq!(port.performs.load(Ordering::SeqCst), 0);
        hub.change(&job, "pause", json!({"paused": false}), &call())
            .await
            .unwrap();

        // Eligible watched idle session generates suggestion, records usage, and NEVER sends to device.
        let result = schedule_and_run("ns-ok").await.unwrap();
        assert_eq!(result["suggestion"], "继续运行测试");
        assert_eq!(result["sourceTurnId"], "t1");
        assert_eq!(port.performs.load(Ordering::SeqCst), 1);
        let emitted = events.try_recv().unwrap();
        assert_eq!(emitted["type"], "suggestion");
        assert_eq!(emitted["source"], "core");
        assert_eq!(emitted["text"], "继续运行测试");
        assert_eq!(emitted["sourceTurnId"], "t1");
        assert!(device_rx.try_recv().is_err());

        let usage_row: (String, Option<i64>, Option<i64>) = sqlx::query_as(
            "SELECT status, input_tokens, output_tokens FROM app.cli_next_step_usage WHERE wid=$1 AND id='ns-ok'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(usage_row, ("succeeded".into(), Some(50), Some(8)));

        // Uncertain outcome reconciles via receipt only without duplicating perform.
        db.seed(
            &store,
            &job,
            &fence,
            "UPDATE app.cli_tasks SET updated_at=0 WHERE wid=app.current_wid() AND kind='next_step'",
        )
        .await;
        port.unknown.store(true, Ordering::SeqCst);
        assert_eq!(
            schedule_and_run("ns-unk").await,
            Err(CoreError::UnknownEffect)
        );
        assert_eq!(port.performs.load(Ordering::SeqCst), 2);
        let mut tx = store.write(&job, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        tx.cli_recheck_receipt("next_step", "ns-unk").await.unwrap();
        let pending = tx
            .cli_take_task("next_step", Some("ns-unk"), &cipher)
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        assert!(pending.reconcile);
        assert_eq!(
            hub.execute(&job, &fence, &pending, &call()).await,
            Err(CoreError::UnknownEffect)
        );
        assert_eq!(port.performs.load(Ordering::SeqCst), 2);
        assert_eq!(port.receipts.load(Ordering::SeqCst), 1);
        assert!(device_rx.try_recv().is_err());

        // Disabling setting broadcasts clear to watched sessions.
        hub.change(
            &job,
            "next-step/settings",
            json!({"enabled": false}),
            &call(),
        )
        .await
        .unwrap();
        let disabled_clear = events.try_recv().unwrap();
        assert_eq!(disabled_clear["type"], "suggestion");
        assert_eq!(disabled_clear["text"], "");
    }
    isolated(scenario).await
}
