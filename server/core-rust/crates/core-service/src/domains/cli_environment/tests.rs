use super::*;
use crate::http;
use core_domain::{
    access::{Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification},
    domains::{
        cli_environment::{
            calls::{self, Commands, Family, Live, LiveSessions, Reply},
            sessions::{Branch, Link, Parent},
        },
        sync_push::now_ms,
    },
    ports::Authorize,
};
use core_store::postgres::fixture::{call, isolated};
use core_wire::{
    internal::{RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use std::{
    collections::HashMap,
    sync::atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

mod repairs;

struct Fake {
    mode: AtomicUsize,
    sent: AtomicUsize,
    audited: AtomicUsize,
    published: std::sync::Mutex<Vec<Value>>,
    wid: Uuid,
    socket: Uuid,
    exec: AtomicUsize,
    replay: AtomicUsize,
    generation: AtomicUsize,
    cards: AtomicUsize,
    previews: AtomicUsize,
    store: core_store::postgres::PgStore,
    waiting: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
impl GrantVerifier for Fake {
    async fn verify(&self, r: Verification<'_>, _: &Call) -> Result<Grant> {
        let (principal, session) = if r.envelope.session_id.is_some() {
            (
                Principal::User("local-owner".into()),
                Some(Session {
                    id: "human".into(),
                    version: 1,
                }),
            )
        } else {
            (Principal::Device("a".into()), None)
        };
        Ok(r.grant(
            RouteTarget {
                wid: self.wid,
                target: Target::Workspace,
            },
            principal,
            Default::default(),
            1,
            session,
        ))
    }
}
impl Fake {
    async fn context(
        &self,
        route: RouteId,
        method: &str,
        device: bool,
        c: &Call,
    ) -> Result<WorkspaceContext> {
        let request = RouteEnvelope {
            version: 1,
            target: Target::Workspace,
            wid: self.wid,
            route: format!("{method} {}", route.0),
            session_id: (!device).then(|| "human".into()),
            session_version: (!device).then_some(1),
            cut_epoch: 1,
            request_id: Uuid::new_v4(),
            deadline: now_ms() + 10000,
            nonce: "D24".into(),
        };
        self.check(
            SignedEnvelope {
                raw: &serde_json::to_vec(&request).unwrap(),
                signature: b"test",
            },
            method,
            route,
            c,
        )
        .await
    }
}
impl http::RequestAuth for Fake {
    fn authorize<'a>(
        &'a self,
        route: RouteId,
        p: &'a axum::http::request::Parts,
        c: &'a Call,
    ) -> Pending<'a, WorkspaceContext> {
        Box::pin(self.context(route, p.method.as_str(), false, c))
    }
}
impl Executor for Fake {
    fn link(&self, w: Uuid, d: &str) -> Option<Link> {
        let mode = self.mode.load(Ordering::SeqCst);
        if mode == 94 {
            self.mode.store(1, Ordering::SeqCst);
        }
        (w == self.wid && d == "a" && mode != 1).then(|| Link {
            socket: if mode == 91 { Uuid::nil() } else { self.socket },
            features: [
                "models",
                "accounts",
                "dirs",
                "skills",
                "gitBranch",
                "harnesses",
                "harnessInstall",
                "accountShell",
                "accountApi",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            syncing: false,
        })
    }
    fn op<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        _: Uuid,
        socket: Uuid,
        op: Operation<'a>,
        _: &'a Call,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            assert_eq!(ctx.wid(), self.wid);
            assert_eq!(socket, self.socket);
            assert_eq!(op.device, "a");
            self.sent.fetch_add(1, Ordering::SeqCst);
            match self.mode.load(Ordering::SeqCst) {
                92 => {
                    return Err(cli(
                        Code::Conflict,
                        "执行失败 alice@example.invalid C:/Dev/work ~/config AKIAEXAMPLEONLY",
                    ));
                }
                93 if op.name == "harness_upgrade" => {
                    return Ok(
                        json!({"ok":false,"upgraded":false,"engine":"pi","error":"alice@example.invalid", "output":"C:/Dev/work"}),
                    );
                }
                _ => {}
            }
            match op.name {
                "dirs" => Ok(json!({"entries":[],"path":"","exists":true})),
                "branches" => Ok(json!({"branches":[],"git":false})),
                "skills" => Ok(json!({"skills":[]})),
                "git" => Ok(json!({"source":"none"})),
                "harness_status" => Ok(json!({"harnesses":[]})),
                "harness_install" | "harness_upgrade" => Err(CoreError::UnknownEffect),
                "account_shell_scan" => Ok(json!({"imports":[]})),
                "account_shell_import" => Err(CoreError::UnknownEffect),
                "account_probe" => {
                    if self.mode.load(Ordering::SeqCst) == 5 {
                        self.mode.store(1, Ordering::SeqCst);
                        return Ok(repairs::accounts());
                    }
                    Err(CoreError::UnknownEffect)
                }
                "account_remove" => Err(cli(Code::Conflict, "目录与已有账号冲突")),
                "account_upsert" => Err(cli(Code::Conflict, "敏感信息 SYNTHETIC-INPUT")),
                "models" => Ok(json!({"models":[{"id":"pi/local"}]})),
                "auth_start" => Ok(
                    json!({"flow":{"flowId":op.args["flowId"],"method":"apikey","accountId":"same","engine":"pi","phase":"code_input","updatedAt":1,"expiresAt":1}}),
                ),
                "auth_submit" => Err(cli(Code::Conflict, "SYNTHETIC-INPUT")),
                "auth_cancel" => Ok(json!({"ok":true})),
                _ => Err(CoreError::Invalid),
            }
        })
    }
    fn receipt<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: Uuid,
        _: Uuid,
        _: &'a Call,
    ) -> Pending<'a, sessions::ReceiptStatus> {
        Box::pin(async move {
            use sessions::ReceiptStatus::*;
            match self.mode.load(Ordering::SeqCst) {
                2 => Ok(NotExecuted),
                3 => Ok(Completed(
                    json!({"harness":{"engine":"pi","installed":true,"canUpgrade":true,"running":0,"version":"1.2"},"capability":{"engines":["pi"]}}),
                )),
                4 => Ok(Completed(repairs::accounts())),
                6 => Err(cli(Code::DeviceOffline, "")),
                7 => Err(cli(Code::Busy, "")),
                8 => Ok(Failed(Code::CliMissing)),
                10 => {
                    self.mode.store(1, Ordering::SeqCst);
                    Ok(NotExecuted)
                }
                _ => Ok(Unavailable),
            }
        })
    }
    fn publish(&self, w: Uuid, d: &str, event: Value) {
        assert_eq!(w, self.wid);
        assert_eq!(d, "a");
        assert!(!event.to_string().contains("SYNTHETIC-INPUT"));
        self.published.lock().unwrap().push(event)
    }
    fn capability(&self, w: Uuid, _: &str, s: Uuid, _: Value) {
        assert_eq!(w, self.wid);
        assert_eq!(s, self.socket)
    }
}
impl Sessions<PgRead, PgWrite> for Fake {
    fn referenced<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, id: &'a str) -> Pending<'a, bool> {
        Box::pin(async move { Ok(id == "bound") })
    }
    fn cwd<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Option<String>> {
        Box::pin(async { Ok(Some("/repo".into())) })
    }
    fn parent<'a>(&'a self, _: &'a mut PgWrite, key: &'a str) -> Pending<'a, Parent> {
        Box::pin(async move {
            Ok(Parent {
                id: key.to_owned(),
                depth: 0,
                device: "a".into(),
            })
        })
    }
    fn branch<'a>(
        &'a self,
        _: &'a mut PgWrite,
        p: Parent,
        _: Branch<'a>,
        _: String,
    ) -> Pending<'a, Value> {
        Box::pin(async move { Ok(json!({"id":"child","parentId":p.id,"version":1})) })
    }
    fn apply<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: sessions::SwitchRequest<'a>,
        _: &'a Call,
    ) -> Pending<'a, sessions::Switched> {
        Box::pin(async { Err(CoreError::NotFound) })
    }
    fn materialize<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        request: sessions::TerminalRequest<'a>,
        _: &'a Call,
    ) -> Pending<'a, Value> {
        Box::pin(async move { Ok(json!({"key":request.key})) })
    }
}
impl stats::Identity for Fake {
    fn owner<'a>(
        &'a self,
        _: &'a core_store::postgres::PgStore,
        _: &'a WorkspaceContext,
        _: &'a Call,
    ) -> Pending<'a, Option<stats::Owner>> {
        Box::pin(async { Ok(None) })
    }
}
impl Audit for Fake {
    fn record<'a>(
        &'a self,
        _: &'a mut PgWrite,
        action: &'static str,
        _: &'static str,
        _: &'a str,
        info: Value,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            assert!(!info.to_string().contains("SYNTHETIC-INPUT"));
            if action == "cli.harness_install" && self.mode.load(Ordering::SeqCst) == 9 {
                self.mode.store(1, Ordering::SeqCst);
            }
            if action == "cli.harness_install_result"
                && self
                    .mode
                    .compare_exchange(11, 0, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            {
                return Err(CoreError::Busy);
            }
            if action == "cli.harness_close_unknown" {
                assert_eq!(info["code"], "closed_unknown");
                assert!(info["opId"].is_string());
                self.audited.fetch_add(1, Ordering::SeqCst);
            }
            if action == "cli.harness_install_result" || action == "cli.git" {
                self.audited.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        })
    }
}
impl LiveSessions for Fake {
    fn is_current(&self, key: &str, socket: Uuid, generation: Uuid) -> bool {
        socket == self.socket
            && key == "a:pi:s"
            && generation == Uuid::from_u128(self.generation.load(Ordering::SeqCst) as u128)
    }

    fn confirm<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a Live,
        card: calls::Confirmation<'a>,
        call: &'a Call,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            assert_eq!(ctx.wid(), self.wid);
            assert_eq!(live.socket, self.socket);
            let index = self.cards.fetch_add(1, Ordering::SeqCst);
            assert!(
                call.deadline <= tokio::time::Instant::now() + std::time::Duration::from_secs(540)
            );
            if card.tool == "nexbot:kb:confirm" {
                assert_eq!(card.preview.snapshot.as_deref(), Some("book-revision"));
                return Ok(true);
            }
            assert!(matches!(
                card.tool,
                "nexbot:memory:confirm" | "nexbot:secret:confirm"
            ));
            match card.preview.id.as_str() {
                "deny-first" | "allow-first" => {
                    let slow = index.is_multiple_of(2);
                    if slow {
                        self.waiting.notify_one();
                        self.release.notified().await;
                    }
                    return Ok(slow == (card.preview.id == "deny-first"));
                }
                "wait" => {
                    self.waiting.notify_one();
                    self.release.notified().await;
                    return Ok(true);
                }
                "timeout" => return Err(CoreError::Timeout),
                "cancel" => return Err(CoreError::Busy),
                "card" => return Err(CoreError::Internal),
                _ => {}
            }
            assert_eq!(card.preview.version, 3);
            assert!(!card.receipt.is_empty());
            if card.preview.id == "stale" {
                self.generation.fetch_add(1, Ordering::SeqCst);
                return Ok(true);
            }
            Ok(card.preview.id == "visible")
        })
    }
    fn lookup<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        key: &'a str,
        socket: Uuid,
    ) -> Pending<'a, Option<Live>> {
        Box::pin(async move {
            Ok(Some(Live {
                group: if key.ends_with(":shared") {
                    calls::GroupScope::External
                } else {
                    calls::GroupScope::Personal
                },
                key: key.into(),
                socket,
                generation: Uuid::from_u128(self.generation.load(Ordering::SeqCst) as u128),
                stopped: key.ends_with(":closed"),
                live_in: "background".into(),
                via: "rpc".into(),
                started_or_continued: true,
                project: Some("project".into()),
            }))
        })
    }
}
fn response(id: &str) -> Reply {
    Reply {
        text: Some(id.into()),
        error: None,
        data: None,
        undelivered: None,
    }
}
impl Commands for Fake {
    fn preview<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a Live,
        req: &'a calls::Request<'_>,
        _: &'a Call,
    ) -> Pending<'a, calls::Preview> {
        Box::pin(async move {
            self.previews.fetch_add(1, Ordering::SeqCst);
            if req.args["id"] == "protected" {
                return Err(CoreError::Legacy {
                    status: 403,
                    message: "此条记忆受保护".into(),
                    code: None,
                });
            }
            Ok(calls::Preview {
                snapshot: (req.command.family() == Family::Kb).then(|| "book-revision".into()),
                id: text(&req.args["id"], 100)?.into(),
                version: 3,
                summary: "note".into(),
                detail: "fixture".into(),
            })
        })
    }
    fn execute<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a Live,
        req: &'a calls::Request<'_>,
        id: &'a str,
        call: &'a Call,
    ) -> Pending<'a, Reply> {
        Box::pin(async move {
            assert_eq!(live.key, "a:pi:s");
            if req.command.read_only() {
                self.exec.fetch_add(1, Ordering::SeqCst);
                return Ok(response("read"));
            }
            if req.confirmation_tool().is_some() {
                assert_eq!(req.approved(), Some((req.args["id"].as_str().unwrap(), 3)));
                if req.command.family() == Family::Kb {
                    assert_eq!(req.approved_snapshot(), Some("book-revision"))
                }
            }
            let fence = ctx.claim(&self.store, call).await?;
            let mut tx = self.store.write(ctx, &fence).await?;
            tx.lock_workflow().await?;
            if let Some(old) = tx.cli_accept_command(req, id).await? {
                return Ok(response(&old));
            }
            if req.args["fail"] == true {
                return Err(CoreError::Conflict);
            }
            if req.args["single"].is_boolean() {
                if self.sent.fetch_add(1, Ordering::SeqCst) == 0 {
                    self.waiting.notify_one();
                    self.release.notified().await;
                    if req.args["single"] == false {
                        return Err(CoreError::Conflict);
                    }
                }
                tx.commit().await?;
                self.exec.fetch_add(1, Ordering::SeqCst);
                let mut reply = response("single-use-test-value");
                if !req.command.one_shot() {
                    reply.undelivered = Some(Box::new(|| {}));
                }
                return Ok(reply);
            }
            if let Some(stage) = req.args["fixture"].as_str() {
                tx.cli_change_alias(text(&req.args["id"], 128)?, Some("a"), None)
                    .await?;
                if stage == "before-commit" {
                    self.waiting.notify_one();
                    self.release.notified().await;
                }
            }
            tx.commit().await?;
            self.exec.fetch_add(1, Ordering::SeqCst);
            Ok(response(if req.command.deletes_target() {
                "已完成"
            } else {
                id
            }))
        })
    }
    fn replay<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a Live,
        req: &'a calls::Request<'_>,
        id: &'a str,
        _: &'a Call,
    ) -> Pending<'a, Reply> {
        Box::pin(async move {
            self.replay.fetch_add(1, Ordering::SeqCst);
            if req.args["single"].is_boolean() {
                return Err(CoreError::Legacy {
                    status: 409,
                    message: "已签发，请重新发起请求".into(),
                    code: None,
                });
            }
            Ok(response(id))
        })
    }
}
async fn request(app: &axum::Router, path: &str, data: Option<Value>) -> (u16, Value) {
    let method = if data.is_some() { "POST" } else { "GET" };
    let req = axum::http::Request::builder()
        .method(method)
        .uri(format!("/api/cli-agents/{path}"))
        .header("Content-Type", "application/json")
        .body(axum::body::Body::from(
            data.map(|v| v.to_string()).unwrap_or_default(),
        ))
        .unwrap();
    let result = app.clone().oneshot(req).await.unwrap();
    let status = result.status().as_u16();
    let b = axum::body::to_bytes(result.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (status, serde_json::from_slice(&b).unwrap())
}

#[tokio::test]
async fn workspace_routes_and_nex_receipts() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let fake = Arc::new(Fake {
            mode: Default::default(),
            sent: Default::default(),
            audited: Default::default(),
            published: Default::default(),
            socket: Uuid::new_v4(),
            wid: db.wid,
            exec: AtomicUsize::default(),
            replay: AtomicUsize::default(),
            generation: AtomicUsize::new(1),
            store: store.clone(),
            cards: Default::default(),
            previews: Default::default(),
            waiting: Default::default(),
            release: Default::default(),
        });
        let mut c = call();
        c.deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1000);
        let ctx = fake
            .context(RouteId("/dcp/v1/connect"), "GET", true, &c)
            .await
            .unwrap();
        assert!(owner(&ctx).is_err());
        let fence = ctx.claim(&store, &c).await.unwrap();
        db.seed(&store,&ctx,&fence,&format!("INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
 INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
 VALUES(app.current_wid(),'a','w','local-owner','laptop','windows','1','bound','{{}}',1,1,'{}')",fake.socket)).await;
        let services = Services {
            executor: fake.clone(),
            sessions: fake.clone(),
            flows: Default::default(),
            stats: None,
            identity: fake.clone(),
            audit: fake.clone(),
        };
        let mut providers = HashMap::<Family, Arc<dyn Commands>>::new();
        for f in [Family::Memory, Family::Kb, Family::Secret, Family::Todo] {
            providers.insert(f, fake.clone());
        }
        let state = AppState::new(
            Default::default(),
            http::Config {
                core_id: "test".into(),
                now: std::time::SystemTime::now,
            },
            store,
            fake.clone(),
        )
        .with_service(services)
        .with_service(dcp::Router::new(fake.clone(), providers));
        assert_eq!(ROUTES.len(), 31);
        let app = http::router(&[ROUTES], state.clone());
        let input = |device| dcp::Incoming {
            state: &state,
            ctx: &ctx,
            fence: Some(&fence),
            call: &c,
            device,
            socket: fake.socket,
        };
        let frame = json!({"type":"cli.accounts","accounts":[{"id":"same","engine":"pi","name":"One","builtIn":true,"isDefault":true,"sharedHome":true,"continuationKey":"x","dirLabel":"","status":"ok","deviceId":"b"}]});
        assert!(dcp::receive(input("b"), &frame).await.is_err());
        dcp::receive(input("a"), &frame).await.unwrap();
        let (status, a) = request(&app, "accounts?deviceId=a", None).await;
        assert_eq!(status, 200);
        assert_eq!(a["accounts"][0]["deviceId"], "a");
        assert_eq!(
            request(&app, "accounts?deviceId=b", None).await.1["accounts"],
            json!([])
        );
        assert_eq!(
            request(&app, "models?deviceId=a&engine=pi", None).await.1["models"][0]["id"],
            "pi/local"
        );
        assert_eq!(
            request(&app, "models?deviceId=b&engine=pi", None).await.0,
            409
        );
        let start = json!({"deviceId":"a","flowId":"f","accountId":"same","method":"apikey"});
        assert_eq!(
            request(&app, "auth/start", Some(start.clone())).await.0,
            200
        );
        let (_, err) = request(
            &app,
            "auth/submit",
            Some(json!({"deviceId":"a","flowId":"f","value":"SYNTHETIC-INPUT"})),
        )
        .await;
        assert!(!err.to_string().contains("SYNTHETIC-INPUT"));
        assert_eq!(
            request(&app, "auth/cancel", Some(start.clone())).await.0,
            200
        );
        assert!(request(&app, "auth/flow?deviceId=a&flowId=f", None).await.1["flow"].is_null());
        assert_eq!(request(&app, "auth/start", Some(start)).await.0, 409);
        let mut v = json!({"type":"cli.memory.call","ref":"pi:s","callId":"c","command":"recall","requestId":"r","args":{"query":"topic"}});
        let first = dcp::receive(
            dcp::Incoming {
                fence: None,
                ..input("a")
            },
            &v,
        )
        .await
        .unwrap();
        v["callId"] = json!("c2");
        let second = dcp::receive(input("a"), &v).await.unwrap();
        assert_eq!(first["text"], second["text"]);
        assert_eq!(second["callId"], "c2");
        v["args"]["query"] = json!("changed");
        assert_eq!(dcp::receive(input("a"), &v).await.unwrap()["ok"], true);
        v["ref"] = json!("pi:closed");
        assert_eq!(dcp::receive(input("a"), &v).await.unwrap()["ok"], false);
        v["ref"] = json!("pi:shared");
        for (family, command) in [("memory", "recall"), ("kb", "search")] {
            v["type"] = json!(format!("cli.{family}.call"));
            v["command"] = json!(command);
            let reply = dcp::receive(input("a"), &v).await.unwrap();
            assert_eq!(reply["ok"], false);
            assert_eq!(
                reply["error"],
                "含外部 Bot 的群协作不能访问私人记忆和知识库"
            );
        }
        v["command"] = json!("material");
        v["ref"] = json!("pi:s");
        let denied = dcp::receive(input("a"), &v).await.unwrap();
        assert_eq!(denied["type"], "cli.kb.result");
        assert_eq!(denied["ok"], false);
        assert_eq!(fake.exec.load(Ordering::SeqCst), 3);
        assert_eq!(fake.replay.load(Ordering::SeqCst), 0);
        for (name, version, ok) in [
            ("visible", 2, false),
            ("denied", 3, false),
            ("stale", 3, false),
            ("visible", 3, true),
        ] {
            let frame = json!({"type":"cli.memory.call","command":"forget","ref":"pi:s",
                "callId":format!("{name}-{version}"),"args":{"id":name,"expectedVersion":version}});
            assert_eq!(dcp::receive(input("a"), &frame).await.unwrap()["ok"], ok);
        }
        assert_eq!(fake.exec.load(Ordering::SeqCst), 4);
        let command = |name: &str, id: &str| json!({"type":"cli.memory.call","command":"forget","ref":"pi:s","callId":id,"requestId":id,"args":{"id":name,"expectedVersion":3}});
        let cards = || fake.cards.load(Ordering::SeqCst);
        let count = cards();
        let reviews = fake.previews.load(Ordering::SeqCst);
        let refused = command("denied", "denied-3");
        let no = dcp::receive(input("a"), &refused).await.unwrap();
        assert_eq!(no["error"], "用户拒绝，未执行操作");
        assert_eq!(cards(), count);
        assert_eq!(fake.previews.load(Ordering::SeqCst), reviews);
        let approved = command("visible", "visible-3");
        assert_eq!(
            dcp::receive(input("a"), &approved).await.unwrap()["ok"],
            true
        );
        assert_eq!(fake.replay.load(Ordering::SeqCst), 0);
        let different = command("other", "visible-3");
        assert_eq!(
            dcp::receive(input("a"), &different).await.unwrap()["error"],
            "请求编号已用于不同内容"
        );
        let mut conflict = command("visible", "visible-2");
        conflict["args"]["expectedVersion"] = json!(2);
        for _ in 0..2 {
            assert_eq!(
                dcp::receive(input("a"), &conflict).await.unwrap()["error"],
                "目标版本已变化，请刷新后重试"
            );
        }
        assert_eq!(cards(), count);
        for (name, msg) in [
            ("protected", "此条记忆受保护"),
            ("timeout", "审批超时，未执行操作"),
            ("cancel", "审批已取消，未执行操作"),
            ("card", "无法发起确认卡片，请确认当前会话在线"),
        ] {
            for _ in 0..2 {
                assert_eq!(
                    dcp::receive(input("a"), &command(name, name))
                        .await
                        .unwrap()["error"],
                    msg
                )
            }
        }
        let mut book = command("book", "book");
        book["type"] = json!("cli.kb.call");
        book["command"] = json!("delete");
        assert_eq!(dcp::receive(input("a"), &book).await.unwrap()["ok"], true);
        let mut failed = command("visible", "rollback");
        failed["args"]["fail"] = json!(true);
        let count = cards();
        for _ in 0..2 {
            assert_eq!(
                dcp::receive(input("a"), &failed).await.unwrap()["error"],
                "目标版本已变化，请刷新后重试"
            );
        }
        assert_eq!(cards(), count + 2);
        let wait = command("wait", "concurrent");
        let mut retry = wait.clone();
        retry["callId"] = json!("also");
        let count = cards();
        let before = fake.exec.load(Ordering::SeqCst);
        let first = dcp::receive(input("a"), &wait);
        let concurrent = async {
            fake.waiting.notified().await;
            let mut second = Box::pin(dcp::receive(input("a"), &retry));
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(25), &mut second)
                    .await
                    .is_err()
            );
            let mismatch = command("other", "concurrent");
            assert_eq!(
                dcp::receive(input("a"), &mismatch).await.unwrap()["error"],
                "请求编号已用于不同内容"
            );
            fake.release.notify_one();
            second.await.unwrap()
        };
        let (first, second) = tokio::join!(first, concurrent);
        assert_eq!(first.unwrap()["text"], second["text"]);
        assert_eq!(second["callId"], "also");
        assert_eq!(cards(), count + 1);
        assert_eq!(fake.exec.load(Ordering::SeqCst), before + 1);

        // Drop the pending task and rebuild the router over the same DB.
        let restart = command("wait", "restart");
        let count = cards();
        tokio::select! {
            _=fake.waiting.notified()=>{},
            _=dcp::receive(input("a"),&restart)=>panic!("approval returned before decision"),
        }
        let fresh = state.clone().with_service(dcp::Router::new(
            fake.clone(),
            HashMap::from([(Family::Memory, fake.clone() as Arc<dyn Commands>)]),
        ));
        fake.release.notify_one();
        let resumed = dcp::receive(
            dcp::Incoming {
                state: &fresh,
                ..input("a")
            },
            &restart,
        )
        .await
        .unwrap();
        assert_eq!(resumed["ok"], true);
        assert_eq!(cards(), count + 2);
        let again = dcp::receive(
            dcp::Incoming {
                state: &fresh,
                ..input("a")
            },
            &refused,
        )
        .await
        .unwrap();
        assert_eq!(again, no);
        assert_eq!(cards(), count + 2);
        let pair = command("visible", "simultaneous");
        let count = cards();
        let (a, b) = tokio::join!(
            dcp::receive(input("a"), &pair),
            dcp::receive(input("a"), &pair)
        );
        assert_eq!(a.unwrap(), b.unwrap());
        assert_eq!(cards(), count + 1);
    }
    isolated(scenario).await
}

#[test]
fn latest_quota_per_identity_no_merge_by_display_name() {
    let now = 1_750_000_000_000i64;
    let owner = stats::Owner {
        subject: "user".into(),
        display: None,
        devices: vec![json!({"id":"d","tokendanceInstallationId":"1","name":"same"})],
    };
    let report = |id, at, used| {
        json!({"installationId":id,"deviceName":"same","agents":[
 {"harnessId":"codex","plan":"plus","observedAt":at,"status":"ready","windows":[{"windowKey":format!("codex-personal-v1:{}:weekly","a".repeat(64)),"usedPercent":used,"windowMinutes":10080}]},
 {"harnessId":"pi-coding-agent","observedAt":at,"status":"ready","windows":[{"usedPercent":used,"windowMinutes":300}]}]})
    };
    let rows = quotas::groups(
        &[report("1", now - 10000, 1), report("2", now, 55)],
        &owner,
        Some("1"),
        now,
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["agents"][0]["harnessId"], "pi");
    assert_eq!(rows[0]["agents"][0]["windows"][0]["usedPercent"], 1);
    assert_eq!(rows[0]["agents"][1]["windows"][0]["usedPercent"], 55);
    assert_eq!(rows[0]["agents"][1]["sources"].as_array().unwrap().len(), 2);
}
