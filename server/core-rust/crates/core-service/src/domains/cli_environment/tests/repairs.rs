use super::*;
use crate::http::jobs;
use core_store::{
    domains::cli_environment::StatsBinding, postgres::fixture::Database, test_support::workspace,
};
use stats::Identity;

pub(super) fn accounts() -> Value {
    json!({"accounts":[{"id":"same","engine":"pi","name":"recovered","builtIn":true,"isDefault":true,"sharedHome":true,"continuationKey":"x","dirLabel":"","status":"ok"}]})
}
struct Fixture {
    fake: Arc<Fake>,
    svc: Arc<Services>,
    app: axum::Router,
    run: jobs::Run,
}
async fn setup(db: &Database) -> Fixture {
    let store = db.store().await;
    let fake = Arc::new(Fake {
        socket: Uuid::new_v4(),
        wid: db.wid,
        exec: Default::default(),
        replay: Default::default(),
        generation: AtomicUsize::new(1),
        store: store.clone(),
        cards: Default::default(),
        previews: Default::default(),
        waiting: Default::default(),
        release: Default::default(),
        mode: Default::default(),
        sent: Default::default(),
        audited: Default::default(),
        published: Default::default(),
    });
    let ctx = fake
        .context(RouteId("/api/cli-agents/accounts"), "GET", false, &call())
        .await
        .unwrap();
    let fence = ctx.claim(&store, &call()).await.unwrap();
    db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
        INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
        VALUES(app.current_wid(),'a','w','local-owner','laptop','windows','1','bound','{{}}',1,1,'{}')",fake.socket)).await;
    let state = AppState::new(
        Default::default(),
        http::Config {
            core_id: "test".into(),
            now: std::time::SystemTime::now,
        },
        store,
        fake.clone(),
    )
    .with_service(Services {
        executor: fake.clone(),
        sessions: fake.clone(),
        flows: Default::default(),
        stats: None,
        identity: fake.clone(),
        audit: fake.clone(),
    });
    let svc = state.service::<Services>().unwrap();
    let app = http::router(&[ROUTES], state.clone());
    Fixture {
        fake,
        svc,
        app,
        run: jobs::Run {
            context: ctx,
            state,
            fence,
            stop: Default::default(),
            phase: jobs::Phase::Tick,
        },
    }
}
impl Fixture {
    async fn unresolved(&self) -> Vec<core_store::domains::cli_environment::Receipt> {
        self.fake
            .store
            .read(&self.run.context)
            .await
            .unwrap()
            .cli_unresolved(i64::MAX - 1)
            .await
            .unwrap()
    }
    async fn lookup(&self, mode: usize) {
        self.fake.mode.store(mode, Ordering::SeqCst);
        let mut rows = self.unresolved().await;
        assert_eq!(rows.len(), 1);
        dispatch::reconcile(&self.run, &self.svc, rows.pop().unwrap())
            .await
            .unwrap();
    }
    async fn install(&self) -> Value {
        request(
            &self.app,
            "harnesses/install",
            Some(json!({"deviceId":"a","engine":"pi"})),
        )
        .await
        .1
    }
}

#[tokio::test]
async fn receipt_distinguishes_unreachable_absent_and_delivered() {
    isolated(|db| async move {
        let f = setup(&db).await;
        assert_eq!(f.install().await["code"], "unknown");
        // A negative response from an already detached socket is insufficient.
        for mode in [1, 6, 7, 10, 0, 0, 0, 0] {
            f.lookup(mode).await;
            f.fake.mode.store(0, Ordering::SeqCst);
            assert_eq!(f.install().await["code"], "busy");
            assert_eq!(f.fake.sent.load(Ordering::SeqCst), 1);
        }
        assert!(f.unresolved().await.is_empty());
        f.svc
            .on_ready(
                &f.run.state,
                &f.run.context,
                &f.run.fence,
                "a",
                f.fake.socket,
            )
            .await
            .unwrap();
        f.lookup(2).await;
        assert!(f.unresolved().await.is_empty());
        assert_eq!(f.fake.sent.load(Ordering::SeqCst), 1);
        assert_eq!(f.fake.audited.load(Ordering::SeqCst), 1);
        assert_eq!(f.install().await["code"], "unknown");
        f.lookup(3).await;
        assert!(f.unresolved().await.is_empty());
        assert_eq!(f.fake.audited.load(Ordering::SeqCst), 2);
        assert_eq!(f.install().await["code"], "unknown");
        f.lookup(8).await;
        assert!(f.unresolved().await.is_empty());
        assert_eq!(f.fake.audited.load(Ordering::SeqCst), 3);
    })
    .await
}

#[tokio::test]
async fn projection_recovery_and_socket_replacement_do_not_lose_settlement() {
    isolated(|db| async move {
        let f = setup(&db).await;
        let query = || {
            request(
                &f.app,
                "accounts/probe",
                Some(json!({"deviceId":"a","accountId":null})),
            )
        };
        assert_eq!(query().await.1["code"], "unknown");
        f.lookup(4).await;
        assert_eq!(
            request(&f.app, "accounts?deviceId=a", None).await.1["accounts"][0]["name"],
            "recovered"
        );
        assert_eq!(f.fake.published.lock().unwrap().len(), 1);
        let (_, imported) = request(
            &f.app,
            "accounts/shell-import",
            Some(json!({"deviceId":"a","ids":["same"]})),
        )
        .await;
        assert_eq!(imported["code"], "unknown");
        f.lookup(4).await;
        assert_eq!(f.fake.published.lock().unwrap().len(), 2);
        f.fake.mode.store(5, Ordering::SeqCst);
        assert_eq!(query().await.0, 200);
        assert!(f.unresolved().await.is_empty());
        assert_eq!(f.fake.published.lock().unwrap().len(), 2);
        f.fake.mode.store(0, Ordering::SeqCst);
        db.seed(
            &f.fake.store,
            &f.run.context,
            &f.run.fence,
            "UPDATE app.devices SET connection=NULL WHERE wid=app.current_wid() AND id='a'",
        )
        .await;
        let (status, v) = query().await;
        assert_eq!((status, v["code"].as_str()), (409, Some("device_offline")));
    })
    .await
}

#[tokio::test]
async fn slow_device_cancel_reconnect_and_disconnect() {
    isolated(|db| async move {
        let f = setup(&db).await;
        let start = |id: &str| {
            request(
                &f.app,
                "auth/start",
                Some(json!({"deviceId":"a","flowId":id,"accountId":"same","method":"apikey"})),
            )
        };
        let cancel = |id: &str| {
            request(
                &f.app,
                "auth/cancel",
                Some(json!({"deviceId":"a","flowId":id})),
            )
        };
        let now = now_ms();
        let (status, out) = start("slow").await;
        assert_eq!(status, 200);
        assert!(out["flow"]["expiresAt"].as_i64().unwrap() >= now + 300000);
        f.fake.mode.store(1, Ordering::SeqCst);
        for _ in 0..2 {
            assert_eq!(cancel("slow").await, (200, json!({"ok":true})))
        }
        f.fake.mode.store(0, Ordering::SeqCst);
        assert_eq!(
            request(&f.app, "auth/flow?deviceId=a&flowId=slow", None)
                .await
                .1["flow"],
            Value::Null
        );
        assert_eq!(start("disconnect").await.0, 200);
        f.svc
            .on_disconnect(
                &f.run.state,
                &f.run.context,
                &f.run.fence,
                "a",
                f.fake.socket,
            )
            .await
            .unwrap();
        let failed = f.fake.published.lock().unwrap().last().unwrap().clone();
        assert_eq!(failed["flow"]["phase"], "failed");
        assert_eq!(failed["flow"]["errorCode"], "failed");
        assert!(failed["flow"].get("url").is_none());
        assert_eq!(cancel("disconnect").await.0, 200);
        assert_eq!(start("terminal").await.0,200);
        let mut tx=f.fake.store.write(&f.run.context,&f.run.fence).await.unwrap();
        let mut terminal=json!({"flowId":"terminal","accountId":"same","method":"apikey","engine":"pi","phase":"succeeded","updatedAt":2});
        assert!(tx.cli_update_flow("a",f.fake.socket,&mut terminal).await.unwrap());
        tx.commit().await.unwrap();
        let before=f.fake.sent.load(Ordering::SeqCst);
        assert_eq!(cancel("terminal").await.0,200);
        assert_eq!(f.fake.sent.load(Ordering::SeqCst),before);
        let old = Uuid::new_v4();
        let mut tx = f
            .fake
            .store
            .write(&f.run.context, &f.run.fence)
            .await
            .unwrap();
        tx.cli_reserve_flow(
            &core_store::domains::cli_environment::Flow {
                device: "a",
                socket: old,
                id: "prior",
                actor: "human",
            },
            "auth_start",
            &json!({"accountId":"same","method":"apikey"}),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let before = f.fake.sent.load(Ordering::SeqCst);
        assert_eq!(cancel("prior").await.0, 200);
        assert_eq!(cancel("prior").await.0, 200);
        assert_eq!(f.fake.sent.load(Ordering::SeqCst), before + 1);
        let before=f.fake.published.lock().unwrap().len();
        let sql=format!("INSERT INTO app.cli_environment_flows
          (wid,device_id,flow_id,actor,socket,expires_at,account_id,method,engine)
          SELECT app.current_wid(),'a',i::text,'human','{}',{},i::text,'apikey','pi' FROM generate_series(1,70) i",old,now_ms()+300000);
        db.seed(&f.fake.store,&f.run.context,&f.run.fence,&sql).await;
        for _ in 0..2 {
            f.svc.on_disconnect(&f.run.state,&f.run.context,&f.run.fence,"a",old).await.unwrap();
            assert_eq!(f.fake.published.lock().unwrap().len(),before+70);
        }
    })
    .await
}

#[tokio::test]
async fn device_reads_skip_journal_and_journal_locks() {
    isolated(|db|async move{
        let f=setup(&db).await;
        let mut blocker=db.admin.begin().await.unwrap();
        sqlx::query("LOCK TABLE app.cli_environment_ops IN SHARE MODE").execute(&mut *blocker).await.unwrap();
        for path in ["models?deviceId=a&engine=pi","skills?deviceId=a&engine=pi","branches?deviceId=a&cwd=/tmp","dirs?deviceId=a","sessions/git?key=a:pi:s"] {
            let (status,v)=request(&f.app,path,None).await;
            assert_eq!(status,200,"{path} {v}");
        }
        assert_eq!(request(&f.app,"harnesses/status",Some(json!({"deviceId":"a"}))).await.0,200);
        assert_eq!(request(&f.app,"accounts/shell-scan",Some(json!({"deviceId":"a"}))).await.0,200);
        drop(blocker);
        assert_eq!(f.fake.audited.load(Ordering::SeqCst),1);
        db.seed(&f.fake.store,&f.run.context,&f.run.fence,"DO $$ BEGIN IF EXISTS(SELECT FROM app.cli_environment_ops WHERE wid=app.current_wid()) OR EXISTS(SELECT FROM app.outbox WHERE wid=app.current_wid()) THEN RAISE EXCEPTION 'read wrote journal'; END IF; END $$;").await;
    }).await
}

struct Directory {
    socket: Uuid,
    mode: AtomicUsize,
}
impl stats::Directory for Directory {
    fn binding<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        _: &'a Call,
    ) -> Pending<'a, Option<StatsBinding>> {
        Box::pin(async move {
            let mode = self.mode.load(Ordering::SeqCst);
            if mode == 0 {
                return Ok(None);
            }
            Ok(Some(StatsBinding {
                wid: if mode == 2 { Uuid::new_v4() } else { ctx.wid() },
                workspace: "w".into(),
                user: if mode == 3 { "other" } else { "local-owner" }.into(),
                subject: "subject".into(),
                display: Some("Owner".into()),
            }))
        })
    }
    fn online(&self, _: Uuid, device: &str, socket: Uuid) -> bool {
        device == "a" && self.socket == socket && self.mode.load(Ordering::SeqCst) == 1
    }
}

#[tokio::test]
async fn workspace_stats_require_matching_identity_and_live_connection() {
    isolated(|db| async move {
        let f = setup(&db).await;
        let directory = Arc::new(Directory {
            socket: f.fake.socket,
            mode: AtomicUsize::new(0),
        });
        let identity = stats::GatewayIdentity {
            directory: directory.clone(),
        };
        let c = call();
        let read = || identity.owner(&f.fake.store, &f.run.context, &c);
        assert!(read().await.unwrap().is_none());
        directory.mode.store(1, Ordering::SeqCst);
        let owner = read().await.unwrap().unwrap();
        assert_eq!(owner.devices[0]["online"], true);
        assert_eq!(owner.subject, "subject");
        assert_eq!(owner.display.as_deref(), Some("Owner"));
        for mode in [2, 3] {
            directory.mode.store(mode, Ordering::SeqCst);
            assert!(matches!(read().await, Err(CoreError::Forbidden)));
        }
        directory.mode.store(4, Ordering::SeqCst);
        assert_eq!(read().await.unwrap().unwrap().devices[0]["online"], false);
        directory.mode.store(0, Ordering::SeqCst);
        assert!(read().await.unwrap().is_none());
    })
    .await
}

#[tokio::test]
async fn stats_follows_verified_owner_and_revocation() {
    isolated(|db|async move{
        let edge=db.edge_store().await;
        let (ctx,_)=workspace(db.wid,1);
        let ctx=&ctx;
        let fence=ctx.claim(&edge,&call()).await.unwrap();
        let read=||async {edge.read(ctx).await?.cli_stats_binding().await};
        assert!(read().await.unwrap().is_none());
        db.seed(&edge,ctx,&fence,&format!("
          INSERT INTO control.users VALUES('{0}','local-owner','Owner','active',1,1,NULL,NULL);
          INSERT INTO control.workspaces VALUES('{0}','w','core',1,'local-owner','test','active',1,1);
          INSERT INTO control.external_identities VALUES('{0}','ext','local-owner','native-v1','https://example.test','subject','active',1,NULL);
          INSERT INTO control.identity_provider VALUES('{0}',1,'nex-user','https://example.test','Test','ext',TRUE,1);",db.wid)).await;
        let owner=read().await.unwrap().unwrap();
        assert_eq!(owner.subject,"subject");
        assert_eq!(owner.display.as_deref(),Some("Owner"));
        assert_eq!(owner.wid,db.wid);
        assert_eq!(owner.workspace,"w");
        db.seed(&edge,ctx,&fence,"UPDATE control.identity_provider SET connected=false,version=2 WHERE wid=app.current_wid()").await;
        assert!(read().await.unwrap().is_none());
        db.seed(&edge,ctx,&fence,"
          INSERT INTO control.external_identities VALUES(app.current_wid(),'next','local-owner','native-v1','https://example.test','replacement','active',2,NULL);
          UPDATE control.identity_provider SET connected=true,external_identity_id='next',version=3 WHERE wid=app.current_wid();
          UPDATE control.users SET display_name='Renamed',version=2 WHERE wid=app.current_wid() AND id='local-owner'").await;
        let owner=read().await.unwrap().unwrap();
        assert_eq!(owner.subject,"replacement");
        assert_eq!(owner.display.as_deref(),Some("Renamed"));
        db.seed(&edge,ctx,&fence,"INSERT INTO control.deleted_subjects VALUES(app.current_wid(),'https://example.test','replacement',3)").await;
        assert!(read().await.unwrap().is_none());
    }).await
}

#[tokio::test]
async fn disconnection_before_send_cancels_the_install_reservation() {
    isolated(|db| async move {
        let f = setup(&db).await;
        f.fake.mode.store(9, Ordering::SeqCst);
        assert_eq!(f.install().await["code"], "device_offline");
        assert_eq!(f.fake.sent.load(Ordering::SeqCst), 0);
        assert!(f.unresolved().await.is_empty());
        f.fake.mode.store(0, Ordering::SeqCst);
        assert_eq!(f.install().await["code"], "unknown");
        assert_eq!(f.fake.sent.load(Ordering::SeqCst), 1);
    })
    .await
}

#[tokio::test]
async fn account_diagnostics_keep_safe_copy_and_strip_credentials() {
    isolated(|db| async move {
        let f = setup(&db).await;
        let (_, v) = request(
            &f.app,
            "accounts/remove",
            Some(json!({"deviceId":"a","id":"same"})),
        )
        .await;
        assert_eq!(v["error"], "目录与已有账号冲突");
        let (status, v) = request(
            &f.app,
            "accounts/upsert",
            Some(json!({"deviceId":"a","name":"test","engine":"codex",
            "api":{"baseUrl":"https://example.test","key":"SYNTHETIC-INPUT"}})),
        )
        .await;
        assert_eq!(status, 409);
        assert!(!v.to_string().contains("SYNTHETIC-INPUT"));
    })
    .await
}

#[tokio::test]
async fn duplicate_cards_across_restart_commit_only_the_first_decision() {
    isolated(|db| async move {
        let f = setup(&db).await;
        let fake = &f.fake;
        let c = call();
        let ctx = fake.context(RouteId("/dcp/v1/connect"), "GET", true, &c).await.unwrap();
        let router = || f.run.state.clone().with_service(dcp::Router::new(fake.clone(),
            HashMap::from([(Family::Memory, fake.clone() as Arc<dyn Commands>)])));
        let old = router();
        let fresh = router();
        let input = |state| dcp::Incoming { state, ctx: &ctx, fence: None, call: &c, device:"a", socket: fake.socket };
        for name in ["deny-first", "allow-first"] {
            let frame = json!({"type":"cli.memory.call","command":"forget","ref":"pi:s","callId":name,"requestId":name,"args":{"id":name,"expectedVersion":3}});
            let stale = dcp::receive(input(&old), &frame);
            let current = async {
                fake.waiting.notified().await;
                let reply = dcp::receive(input(&fresh), &frame).await.unwrap();
                fake.release.notify_one();
                reply
            };
            let (late, early) = tokio::join!(stale, current);
            assert_eq!(early["ok"], name == "allow-first");
            if name == "allow-first" {
                assert!(matches!(late, Err(CoreError::Conflict)));
            } else {
                assert_eq!(late.unwrap()["ok"], false);
            }
            assert_eq!(dcp::receive(input(&fresh), &frame).await.unwrap(), early);
            let (key, _) = calls::Request::parse("a",&frame).unwrap().receipt();
            db.seed(&fake.store,&ctx,&f.run.fence,&format!("DO $$ BEGIN IF (SELECT count(*) FROM app.cli_command_denials WHERE event_key='{key}') + (SELECT count(*) FROM app.inbound_receipt WHERE event_key='{key}') <> 1 THEN RAISE EXCEPTION 'ambiguous decision'; END IF; END $$")).await;
        }
        assert_eq!(fake.exec.load(Ordering::SeqCst), 1);
        assert_eq!(fake.cards.load(Ordering::SeqCst), 4);
    }).await
}

#[tokio::test]
async fn device_registration_retries_database_only_and_replays_exact_receipt() {
    use core_store::domains::cli_environment::{DeviceResult, Evidence};
    isolated(|db| async move {
        let f = setup(&db).await;
        assert_eq!(f.install().await["code"], "unknown");
        let row = f.unresolved().await.pop().unwrap();
        let answer = json!({"version":"v1"});
        let mut receipt = DeviceResult {
            row: &row,
            proof: Evidence::Answer(&answer),
            current: Some(row.socket),
            audit: f.fake.as_ref(),
            id: Uuid::new_v4(),
        };
        f.fake.mode.store(11, Ordering::SeqCst);
        let store = &f.fake.store;
        let ctx = &f.run.context;
        let fence = &f.run.fence;
        let saved = store.register_result(ctx, fence, &receipt).await.unwrap();
        assert_eq!(f.fake.mode.load(Ordering::SeqCst), 0);
        assert_eq!(
            store.register_result(ctx, fence, &receipt).await.unwrap(),
            saved
        );
        receipt.id = Uuid::new_v4();
        assert_eq!(
            store.register_result(ctx, fence, &receipt).await.unwrap(),
            saved
        );
        receipt.proof = Evidence::Negative(Code::CliMissing);
        assert_eq!(
            store.register_result(ctx, fence, &receipt).await,
            Err(CoreError::Conflict)
        );
        assert_eq!(f.fake.audited.load(Ordering::SeqCst), 1);
        assert_eq!(f.fake.sent.load(Ordering::SeqCst), 1);
        assert!(f.unresolved().await.is_empty());
    })
    .await
}

#[tokio::test]
async fn lost_commit_reply_replays_deletes_without_reopening_the_resource() {
    async fn run(db: Database) {
        let f = setup(&db).await;
        let fake = &f.fake;
        let router = || {
            f.run.state.clone().with_service(dcp::Router::new(
                fake.clone(),
                [Family::Memory, Family::Kb, Family::Secret, Family::Todo]
                    .into_iter()
                    .map(|family| (family, fake.clone() as Arc<dyn Commands>))
                    .collect(),
            ))
        };
        let first = router();
        let retry = router();
        let c = call();
        let ctx = fake
            .context(RouteId("/dcp/v1/connect"), "GET", true, &c)
            .await
            .unwrap();
        let input = |state| dcp::Incoming {
            state,
            ctx: &ctx,
            fence: None,
            call: &c,
            device: "a",
            socket: fake.socket,
        };
        for (family, command) in [
            ("kb", "delete"),
            ("memory", "delete"),
            ("memory", "forget"),
            ("secret", "delete"),
            ("memory", "update"),
        ] {
            let mut frame = json!({"type":format!("cli.{family}.call"),"command":command,"ref":"pi:s","callId":"lost","requestId":format!("{family}-{command}"),"args":{"id":"visible","expectedVersion":3}});
            let done = dcp::receive(input(&first), &frame).await.unwrap();
            assert_eq!(done["ok"], true);
            let cards = fake.cards.load(Ordering::SeqCst);
            frame["callId"] = json!("retry");
            let again = dcp::receive(input(&retry), &frame).await.unwrap();
            if command == "update" {
                assert_eq!(again["text"], done["text"]);
                assert_eq!(again["ok"], true);
            } else {
                assert_eq!(
                    again,
                    json!({"type":format!("cli.{family}.result"),"callId":"retry","ok":true,"text":"已完成"})
                );
            }
            assert_eq!(fake.cards.load(Ordering::SeqCst), cards);
            frame["args"]["id"] = json!("other");
            assert_eq!(
                dcp::receive(input(&retry), &frame).await.unwrap()["error"],
                "请求编号已用于不同内容"
            );
        }
        assert_eq!(fake.exec.load(Ordering::SeqCst), 5);
        assert_eq!(fake.replay.load(Ordering::SeqCst), 1);
    }
    isolated(run).await
}

#[tokio::test]
async fn approved_nex_write_checks_live_session_after_waiting_and_before_commit() {
    use core_store::domains::cli_environment::CommandReceipt;
    use tokio::time::{Duration, Instant, sleep, sleep_until, timeout};
    async fn run(db: Database) {
        let f = setup(&db).await;
        let fake = &f.fake;
        let store = &fake.store;
        let ctx = fake
            .context(RouteId("/dcp/v1/connect"), "GET", true, &call())
            .await
            .unwrap();
        let state = f.run.state.clone().with_service(dcp::Router::new(
            fake.clone(),
            HashMap::from([(Family::Kb, fake.clone() as Arc<dyn Commands>)]),
        ));
        let mut tx = store.write(&ctx, &f.run.fence).await.unwrap();
        let alias = tx
            .cli_save_alias("a", "/repo", "/repo/work", "sample")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        for stage in [
            "generation",
            "socket",
            "cancel",
            "timeout",
            "before-commit",
            "normal",
        ] {
            let mut c = call();
            let mut blocker = db.admin.begin().await.unwrap();
            sqlx::query("LOCK TABLE app.inbound_receipt IN SHARE MODE")
                .execute(&mut *blocker)
                .await
                .unwrap();
            if stage == "timeout" {
                c.deadline = Instant::now() + Duration::from_millis(120);
            }
            let frame = json!({"type":"cli.kb.call","command":"delete","ref":"pi:s","callId":stage,
                "args":{"id":alias["id"],"expectedVersion":3,"fixture":stage}});
            let input = dcp::Incoming {
                state: &state,
                ctx: &ctx,
                fence: None,
                call: &c,
                device: "a",
                socket: fake.socket,
            };
            let cards = fake.cards.load(Ordering::SeqCst);
            let during = async {
                // Wait until PostgreSQL actually reports a waiter in this isolated database.
                timeout(Duration::from_secs(1),async {
                    loop {
                        if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM pg_locks
                            WHERE locktype='relation' AND relation='app.inbound_receipt'::regclass AND NOT granted AND database=(SELECT oid FROM pg_database WHERE datname=current_database()))")
                            .fetch_one(&db.admin).await.unwrap(){break}
                        sleep(Duration::from_millis(5)).await;
                    }
                }).await.expect("the approved writer must queue for its receipt");
                assert_eq!(fake.cards.load(Ordering::SeqCst), cards + 1);
                match stage {
                    "generation" => {
                        fake.generation.fetch_add(1, Ordering::SeqCst);
                    }
                    "socket" => fake.mode.store(91, Ordering::SeqCst),
                    "cancel" => c.cancel.cancel(),
                    "timeout" => sleep_until(c.deadline).await,
                    _ => {}
                }
                blocker.commit().await.unwrap();
                if stage == "before-commit" {
                    timeout(Duration::from_secs(2), fake.waiting.notified())
                        .await
                        .unwrap();
                    fake.generation.fetch_add(1, Ordering::SeqCst);
                    fake.release.notify_one();
                }
            };
            let (reply, ()) = tokio::join!(dcp::receive(input, &frame), during);
            fake.mode.store(0, Ordering::SeqCst);
            let reply = reply.unwrap();
            let mut read = store.read(&ctx).await.unwrap();
            let row = read.cli_alias("a", "/repo/work").await.unwrap();
            let receipt = read
                .cli_command_receipt(&calls::Request::parse("a", &frame).unwrap())
                .await
                .unwrap();
            if stage == "normal" {
                assert_eq!(reply["ok"], true);
                assert!(row.is_none());
                assert!(matches!(receipt, CommandReceipt::Committed(_)));
            } else {
                assert_eq!(reply["error"], "会话已结束，没有执行", "{stage}");
                assert_eq!(row.as_ref(), Some(&alias), "{stage}");
                assert_eq!(receipt, CommandReceipt::Missing, "{stage}");
            }
        }
        assert_eq!(fake.exec.load(Ordering::SeqCst), 1);
    }
    isolated(run).await
}

#[tokio::test]
async fn concurrent_one_shot_calls_use_replay_or_elect_one_retry_after_rollback() {
    async fn run(db: Database) {
        let f = setup(&db).await;
        let fake = &f.fake;
        let state = f.run.state.clone().with_service(dcp::Router::new(
            fake.clone(),
            [Family::Todo, Family::Secret]
                .into_iter()
                .map(|family| (family, fake.clone() as Arc<dyn Commands>))
                .collect(),
        ));
        let router = state.service::<dcp::Router>().unwrap();
        let ctx = fake
            .context(RouteId("/dcp/v1/connect"), "GET", true, &call())
            .await
            .unwrap();
        for (family, command, commit) in [
            ("secret", "material", true),
            ("todo", "linux.command", true),
            ("secret", "request", true),
            ("secret", "material", false),
            ("todo", "linux.command", false),
        ] {
            fake.sent.store(0, Ordering::SeqCst);
            let c = call();
            let input = || dcp::Incoming {
                state: &state,
                ctx: &ctx,
                fence: None,
                call: &c,
                device: "a",
                socket: fake.socket,
            };
            let frame = json!({"type":format!("cli.{family}.call"),"command":command,"ref":"pi:s","requestId":format!("{command}-{commit}"),"callId":"first","args":{"single":commit}});
            let mut retry = frame.clone();
            retry["callId"] = json!("second");
            let control = async {
                fake.waiting.notified().await;
                let mut waiter = Box::pin(dcp::receive(input(), &retry));
                tokio::select! {
                    _=async{while !router.has_waiter(){tokio::task::yield_now().await;}}=>{},
                    _=&mut waiter=>panic!("duplicate answered before commit"),
                }
                fake.release.notify_one();
                waiter.await.unwrap()
            };
            let (a, b) = tokio::time::timeout(std::time::Duration::from_secs(4), async {
                tokio::join!(dcp::receive(input(), &frame), control)
            })
            .await
            .unwrap();
            let a = a.unwrap();
            assert_eq!(a["ok"], commit);
            assert_eq!(b["callId"], "second");
            assert_eq!(b["ok"], !commit);
            let (winner, loser) = if commit { (a, b) } else { (b, a) };
            assert_eq!(winner["text"], "single-use-test-value");
            assert!(!loser.to_string().contains("single-use-test-value"));
            if commit {
                assert_eq!(loser["error"], "已签发，请重新发起请求");
            }
            assert_eq!(fake.sent.load(Ordering::SeqCst), if commit { 1 } else { 2 });
        }
        assert_eq!(fake.exec.load(Ordering::SeqCst), 5);
        assert_eq!(fake.replay.load(Ordering::SeqCst), 3);
    }
    isolated(run).await
}

#[tokio::test]
async fn harness_unknown_stops_after_eight_checks_and_closes_only_the_confirmed_operation() {
    use core_store::domains::cli_environment::{DeviceResult, Evidence};
    async fn run(db: Database) {
        let f = setup(&db).await;
        let fake = &f.fake;
        let store = &fake.store;
        let ctx = &f.run.context;
        let fence = &f.run.fence;
        let status = || request(&f.app, "harnesses/status", Some(json!({"deviceId":"a"})));
        let close = |id: Uuid, engine: &str, confirm: bool| {
            request(
                &f.app,
                "harnesses/close",
                Some(json!({"deviceId":"a","engine":engine,"opId":id,"confirm":confirm})),
            )
        };
        assert_eq!(f.install().await["code"], "unknown");
        let old = f.unresolved().await.pop().unwrap();
        for checks in 0..=8 {
            let (http, body) = status().await;
            assert_eq!(http, 200);
            let rec = &body["pendingOperations"][0];
            assert_eq!(rec["opId"], old.source.to_string());
            assert_eq!(rec["checks"], checks);
            assert_eq!(rec["stopped"], checks == 8);
            assert_eq!(rec["operation"], "harness_install");
            assert_eq!(rec["engine"], "pi");
            assert!(rec.get("actor").is_none());
            assert!(rec.get("socket").is_none());
            if checks < 8 {
                f.lookup(0).await;
            }
        }
        assert!(f.unresolved().await.is_empty());
        assert_eq!(f.install().await["code"], "busy");
        assert_ne!(close(old.source, "pi", false).await.0, 200);
        assert_ne!(close(old.source, "codex", true).await.0, 200);
        assert_ne!(close(Uuid::new_v4(), "pi", true).await.0, 200);
        assert_eq!(fake.audited.load(Ordering::SeqCst), 0);
        fake.mode.store(1, Ordering::SeqCst);
        assert_eq!(
            status().await.1["pendingOperations"][0]["opId"],
            old.source.to_string()
        );
        let sent = fake.sent.load(Ordering::SeqCst);
        for _ in 0..2 {
            let (http, body) = close(old.source, "pi", true).await;
            assert_eq!((http, &body["state"]), (200, &json!("closed_unknown")));
        }
        assert_eq!(fake.sent.load(Ordering::SeqCst), sent);
        assert_eq!(fake.audited.load(Ordering::SeqCst), 1);
        fake.mode.store(0, Ordering::SeqCst);
        assert!(status().await.1.get("pendingOperations").is_none());
        let upgrade = || {
            request(
                &f.app,
                "harnesses/upgrade",
                Some(json!({"deviceId":"a","engine":"pi"})),
            )
        };
        assert_eq!(upgrade().await.1["code"], "unknown");
        let new = f.unresolved().await.pop().unwrap();
        assert_ne!(old.source, new.source);
        assert_eq!(new.name, "harness_upgrade");
        let answer = json!({"engine":"pi","version":"v1"});
        let mut late = DeviceResult {
            row: &old,
            current: Some(fake.socket),
            proof: Evidence::Answer(&answer),
            audit: fake.as_ref(),
            id: Uuid::new_v4(),
        };
        let saved = store.register_result(ctx, fence, &late).await.unwrap();
        assert!(saved.evidence_only && !saved.projected);
        late.id = Uuid::new_v4();
        assert_eq!(
            store.register_result(ctx, fence, &late).await.unwrap(),
            saved
        );
        late.proof = Evidence::Negative(Code::CliMissing);
        assert_eq!(
            store.register_result(ctx, fence, &late).await,
            Err(CoreError::Conflict)
        );
        assert_eq!(fake.audited.load(Ordering::SeqCst), 1);
        assert_eq!(close(old.source, "pi", true).await.0, 200);
        assert_eq!(f.install().await["code"], "busy");
        assert_eq!(f.unresolved().await[0].source, new.source);
        assert_eq!(close(new.source, "pi", true).await.0, 200);
        assert_eq!(fake.audited.load(Ordering::SeqCst), 2);
        assert_eq!(f.install().await["code"], "unknown");
        db.seed(store,ctx,fence,&format!("DO $$ BEGIN IF NOT EXISTS(
            SELECT FROM app.cli_environment_ops WHERE wid=app.current_wid() AND op_id='{}' AND state='failed'
            AND error_code='closed_unknown' AND result_hash IS NOT NULL AND result_id='{}'
        ) THEN RAISE EXCEPTION 'late evidence changed verdict'; END IF; END $$",old.source,saved.id)).await;
    }
    isolated(run).await
}

#[tokio::test]
async fn device_errors_and_successful_upgrade_transport_never_return_raw_output() {
    async fn run(db: Database) {
        let f = setup(&db).await;
        f.fake.mode.store(92, Ordering::SeqCst);
        for (path, body) in [
            ("harnesses/install", json!({"engine":"pi"})),
            ("harnesses/upgrade", json!({"engine":"pi"})),
            ("accounts/probe", json!({})),
            ("accounts/shell-import", json!({"ids":["same"]})),
            ("accounts/shell-scan", json!({})),
            ("accounts/remove", json!({"id":"same"})),
            ("accounts/upsert", json!({"engine":"codex","name":"sample"})),
        ] {
            let mut data = body;
            data["deviceId"] = json!("a");
            let (status, response) = request(&f.app, path, Some(data)).await;
            assert_eq!(status, 409, "{path} {response}");
            assert_eq!(response["error"], Code::Conflict.details().2, "{path}");
        }
        f.fake.mode.store(93, Ordering::SeqCst);
        let (http, body) = request(
            &f.app,
            "harnesses/upgrade",
            Some(json!({"deviceId":"a","engine":"pi"})),
        )
        .await;
        assert_eq!(http, 200);
        assert_eq!(body["error"], "升级失败，请重试");
        assert!(body.get("output").is_none());
    }
    isolated(run).await
}

#[tokio::test]
async fn offline_git_skips_audit_and_stale_accounts_are_not_published() {
    async fn run(db: Database) {
        let f = setup(&db).await;
        let fake = &f.fake;
        fake.mode.store(1, Ordering::SeqCst);
        let (http, response) = request(&f.app, "sessions/git?key=a:pi:s", None).await;
        assert_eq!(http, 200);
        assert_eq!(response["error"], Code::DeviceOffline.details().2);
        assert_eq!(fake.audited.load(Ordering::SeqCst), 0);
        assert_eq!(fake.sent.load(Ordering::SeqCst), 0);
        let c = call();
        let ctx = fake
            .context(RouteId("/dcp/v1/connect"), "GET", true, &c)
            .await
            .unwrap();
        fake.mode.store(94, Ordering::SeqCst);
        let input = dcp::Incoming {
            state: &f.run.state,
            ctx: &ctx,
            fence: Some(&f.run.fence),
            call: &c,
            device: "a",
            socket: fake.socket,
        };
        let frame = json!({"type":"cli.accounts","accounts":accounts()["accounts"]});
        assert_eq!(dcp::receive(input, &frame).await, Err(CoreError::Forbidden));
        assert!(fake.published.lock().unwrap().is_empty());
        assert_eq!(
            fake.store
                .read(&ctx)
                .await
                .unwrap()
                .cli_accounts("a")
                .await
                .unwrap()
                .len(),
            1
        );
        db.seed(&fake.store,&ctx,&f.run.fence,&format!("INSERT INTO app.cli_environment_flows(wid,device_id,flow_id,actor,account_id,method,socket,expires_at)
            VALUES(app.current_wid(),'a','without-engine','human','same','apikey','{}',{})",fake.socket,now_ms()+60000)).await;
        f.svc
            .on_disconnect(&f.run.state, &ctx, &f.run.fence, "a", fake.socket)
            .await
            .unwrap();
        let events = fake.published.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert!(events[0]["flow"].get("engine").is_none());
    }
    isolated(run).await
}
