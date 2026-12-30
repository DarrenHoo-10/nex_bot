use super::*;
use crate::{
    domains::{devices::tests::cli_reader_gateway, memory as memory_domain},
    http::{AppState, Config as HttpConfig, RequestAuth},
};
use core_domain::{
    access::{Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification},
    domains::{
        cli_environment::calls::GroupScope,
        cli_sessions::auto_context as rules,
        devices::Cli,
        memory::{MemoryPorts, Reply as MemoryReply, Work as MemoryWork},
        vault::VaultKey,
    },
    ports::Authorize,
};
use core_store::postgres::{
    PgRead, PgWrite,
    fixture::{Database, call, isolated},
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use futures_util::future::BoxFuture;
use std::{
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

struct TestVerifier {
    wid: Uuid,
    principal: Principal,
    session: Option<Session>,
}

impl GrantVerifier for TestVerifier {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.wid,
                target: Target::Workspace,
            },
            self.principal.clone(),
            Default::default(),
            1,
            self.session.clone(),
        ))
    }
}

async fn make_ctx(
    wid: Uuid,
    principal: Principal,
    session: Option<Session>,
    method: &str,
    path: &'static str,
) -> WorkspaceContext {
    let route = RouteId(path);
    let env = RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: format!("{method} {path}"),
        session_id: session.as_ref().map(|s| s.id.clone()),
        session_version: session.as_ref().map(|s| s.version),
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "auto-context-test".into(),
    };
    let verifier = TestVerifier {
        wid,
        principal,
        session,
    };
    verifier
        .check(
            SignedEnvelope {
                raw: &serde_json::to_vec(&env).unwrap(),
                signature: b"fixture",
            },
            method,
            route,
            &call(),
        )
        .await
        .unwrap()
}

struct DummyExt;
impl Extensions for DummyExt {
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

struct DummyAuth;
impl RequestAuth for DummyAuth {
    fn authorize<'a>(
        &'a self,
        _: RouteId,
        _: &'a axum::http::request::Parts,
        _: &'a Call,
    ) -> BoxFuture<'a, Result<WorkspaceContext>> {
        unreachable!("test supplies WorkspaceContext directly")
    }
}

struct DynamicScope {
    groups: Mutex<HashMap<String, GroupScope>>,
}
impl Default for DynamicScope {
    fn default() -> Self {
        Self {
            groups: Mutex::default(),
        }
    }
}
impl DynamicScope {
    fn set(&self, key: &str, scope: GroupScope) {
        self.groups.lock().unwrap().insert(key.to_owned(), scope);
    }
}
impl NexScope<PgRead> for DynamicScope {
    fn group<'a>(&'a self, _: &'a mut PgRead, key: &'a str) -> Pending<'a, GroupScope> {
        let scope = self
            .groups
            .lock()
            .unwrap()
            .get(key)
            .copied()
            .unwrap_or(GroupScope::Personal);
        Box::pin(async move { Ok(scope) })
    }
    fn project<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: &'a str,
        _: &'a str,
        _: Option<&'a str>,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async { Ok(None) })
    }
}

struct FinancePorts(bool);
impl MemoryPorts<PgRead, PgWrite> for FinancePorts {
    fn finance<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> MemoryReply<'a, bool> {
        let finance = self.0;
        Box::pin(async move { Ok(finance) })
    }
    fn allowed<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> MemoryReply<'a, bool> {
        Box::pin(async { Ok(false) })
    }
    fn reflect<'a>(&'a self, _: &'a str, _: &'a str, _: Vec<Value>) -> MemoryReply<'a, Value> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn submit<'a>(&'a self, _: &'a mut PgWrite, _: &'a MemoryWork) -> MemoryReply<'a, ()> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}

struct Harness {
    hub: Hub,
    _gateway: Arc<Gateway>,
    scope: Arc<DynamicScope>,
    owner: WorkspaceContext,
    job: WorkspaceContext,
    socket: Uuid,
    frames: mpsc::Receiver<(String, Uuid, Value)>,
}

impl Harness {
    async fn new(db: &Database) -> Self {
        let store = db.store().await;
        let job = make_ctx(
            db.wid,
            Principal::Job("cli.queue".into()),
            None,
            "JOB",
            "/cli",
        )
        .await;
        let owner = make_ctx(
            db.wid,
            Principal::User("local-owner".into()),
            Some(Session {
                id: "owner-session".into(),
                version: 1,
            }),
            "POST",
            "/api/cli-agents/send",
        )
        .await;
        let cipher = Arc::new(WorkspaceCipher::from_root(&[17; 32], None).unwrap());
        let hub = Hub::new(store.clone(), job.clone(), cipher, Arc::new(DummyExt)).unwrap();
        let gateway = cli_reader_gateway(owner.clone());
        hub.bind(&gateway).unwrap();
        let scope = Arc::new(DynamicScope::default());
        hub.bind_nex_scope(scope.clone()).unwrap();
        let socket = Uuid::new_v4();
        let fence = job.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &job,
            &fence,
            &format!(
                "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                 INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
                 VALUES(app.current_wid(),'d','personal','local-owner','Mac','macos','1','bound','[]',1,1,'{socket}')"
            ),
        )
        .await;
        let mut tx = store.write(&job, &fence).await.unwrap();
        tx.cli_link("d", socket).await.unwrap();
        tx.commit().await.unwrap();
        let cap = CliAgentsCapability::parse(&json!({
            "version": 1,
            "engines": ["claude", "codex", "pi"],
            "forkEngines": ["claude", "codex"],
            "features": ["permissions", "permissionModes", "launchOptions", "regenerate", "compact", "team", "gitBranch", "dirs"],
            "terminal": {"name": "herdr-core", "version": "1", "ready": true}
        }))
        .unwrap();
        let (tx_chan, _rx) = mpsc::channel(16);
        hub.links().unwrap().insert(
            "d".into(),
            Link {
                socket,
                round: None,
                installed: true,
                ready: true,
                cap,
                meta: DeviceMeta::default(),
                tx: tx_chan,
                sessions: HashMap::new(),
                generations: HashMap::new(),
                review_generations: HashMap::new(),
                turns: HashMap::new(),
            },
        );
        let (sender, frames) = mpsc::channel(32);
        hub.0.test_frames.set(sender).unwrap();
        Self {
            hub,
            _gateway: gateway,
            scope,
            owner,
            job,
            socket,
            frames,
        }
    }

    fn app_state(&self, finance: bool) -> AppState {
        let mem_cfg = memory_domain::Config {
            cipher: self.hub.0.cipher.clone(),
            zone: Arc::new(core_domain::zone::Zone::parse("Asia/Shanghai").unwrap()),
            journal_state: Default::default(),
            allow_local: true,
            journal: PathBuf::new(),
            ports: Arc::new(FinancePorts(finance)),
            erasers: None,
            chat: None,
        };
        AppState::new(
            Default::default(),
            HttpConfig {
                core_id: "auto-context-test".into(),
                now: std::time::SystemTime::now,
            },
            self.hub.0.store.clone(),
            Arc::new(DummyAuth),
        )
        .with_service(VaultKey::from_root(&[17; 32], None).unwrap())
        .with_service(mem_cfg)
        .with_service(self.hub.clone())
    }

    async fn upsert_session(
        &self,
        engine: &str,
        native_id: &str,
        cwd: &str,
        state: &str,
        extra: Value,
    ) -> String {
        let key = format!("d:{engine}:{native_id}");
        let mut row = json!({
            "engine": engine,
            "nativeId": native_id,
            "cwd": cwd,
            "configDir": "",
            "state": state,
            "liveIn": "nexbot",
            "terminal": "term-1",
            "title": "session",
            "lastActivityAt": now_ms(),
        });
        if let Some(obj) = extra.as_object() {
            for (k, v) in obj {
                row[k] = v.clone();
            }
        }
        let dir = json!({"full": false, "seq": 1, "upserts": [row.clone()], "removes": []});
        let fence = self.job.claim(&self.hub.0.store, &call()).await.unwrap();
        let mut tx = self.hub.0.store.write(&self.job, &fence).await.unwrap();
        tx.cli_directory("d", &dir).await.unwrap();
        tx.commit().await.unwrap();
        let mut live = row;
        live["key"] = json!(key);
        live["deviceId"] = json!("d");
        live["online"] = json!(true);
        let disqualified = auto_context::live_session_disqualified(&live);
        {
            let mut links = self.hub.links().unwrap();
            let link = links.get_mut("d").unwrap();
            link.observe(&key, &live);
            link.sessions.insert(key.clone(), live);
        }
        if disqualified {
            self.hub.forget_fresh_auto_context(&key);
        }
        key
    }

    async fn reply_ok(&self, op_id: &str, result: Value) {
        let frame = json!({"type": "cli.reply", "opId": op_id, "ok": true, "result": result});
        let fence = self.job.claim(&self.hub.0.store, &call()).await.unwrap();
        self.hub
            .0
            .store
            .register_result(
                &self.job,
                &fence,
                &DeviceReply {
                    observation: Uuid::new_v4(),
                    device: "d",
                    socket: self.socket,
                    frame: &frame,
                    cipher: &self.hub.0.cipher,
                    teams: None,
                },
            )
            .await
            .unwrap();
        self.hub.notify_receipts();
    }

    async fn enqueue(&self, app: &AppState, key: &str, id: &str, text: &str) -> Value {
        let receipt = self
            .hub
            .change_with_state(
                &self.owner,
                Some(app),
                "send",
                json!({"key":key, "delivery":"queue", "text":text,
                "requestId":id, "clientMessageId":id}),
                &call(),
            )
            .await
            .unwrap();
        assert_eq!(receipt["status"], "pending");
        receipt
    }

    fn controlled_recall(
        &self,
    ) -> mpsc::UnboundedReceiver<(String, tokio::sync::oneshot::Sender<String>)> {
        let (tx, rx) = mpsc::unbounded_channel();
        assert!(
            self.hub
                .0
                .test_auto_context
                .set(Arc::new(move |ctx, _, prompt| {
                    assert!(matches!(ctx.principal(), Principal::User(id) if id == "local-owner"));
                    assert_eq!(ctx.session().unwrap().id, "owner-session");
                    let (done, wait) = tokio::sync::oneshot::channel();
                    tx.send((prompt, done)).unwrap();
                    Box::pin(async move { wait.await.unwrap() })
                }))
                .is_ok()
        );
        rx
    }

    async fn send_owner(&self) -> WorkspaceContext {
        // Direct sends derive their receipt source from the request UUID.
        make_ctx(
            self.owner.wid(),
            self.owner.principal().clone(),
            self.owner.session().cloned(),
            "POST",
            "/api/cli-agents/send",
        )
        .await
    }

    async fn direct_wire(&mut self, app: &AppState, key: &str, text: &str) -> String {
        let ctx = self.send_owner().await;
        let hub = self.hub.clone();
        let request = async {
            hub.change_with_state(
                &ctx,
                Some(app),
                "send",
                json!({"key":key,"text":text}),
                &call(),
            )
            .await
            .unwrap()
        };
        let device = async {
            let (_, socket, frame) = self.frames.recv().await.unwrap();
            assert_eq!(socket, self.socket);
            self.reply_ok(
                frame["opId"].as_str().unwrap(),
                json!({"started":true, "turn":1}),
            )
            .await;
            frame["args"]["text"].as_str().unwrap().to_owned()
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(request, device)
        })
        .await
        .unwrap()
        .1
    }

    async fn start_session(
        &mut self,
        app: &AppState,
        engine: &str,
        native_id: &str,
        cwd: &str,
        extra: Value,
    ) -> String {
        let mut body = json!({
            "deviceId": "d",
            "engine": engine,
            "cwd": cwd,
            "requestId": format!("start-{native_id}"),
        });
        if let Some(obj) = extra.as_object() {
            for (k, v) in obj {
                body[k] = v.clone();
            }
        }
        let hub = self.hub.clone();
        let owner = self.owner.clone();
        let app_clone = app.clone();
        let req = async move {
            // Only the internal start path accepts team metadata. Public
            // HTTP callers cannot impersonate a collaboration worker.
            if body["team"].is_object() {
                return hub
                    .op(
                        &owner,
                        "team:fixture:start",
                        "d",
                        "start",
                        json!({"engine":body["engine"], "cwd":body["cwd"], "team":body["team"]}),
                        &call(),
                    )
                    .await;
            }
            hub.change_with_state(&owner, Some(&app_clone), "start", body, &call())
                .await
        };
        let target_ref = format!("{engine}:{native_id}");
        let reply_cwd = cwd.to_owned();
        let frames = &mut self.frames;
        let hub_reply = self.hub.clone();
        let job = self.job.clone();
        let socket = self.socket;
        let dev = async move {
            let (_, sock, frame) = frames.recv().await.unwrap();
            assert_eq!(sock, socket);
            assert_eq!(frame["op"], "start");
            let op_id = frame["opId"].as_str().unwrap().to_owned();
            let reply = json!({
                "type": "cli.reply",
                "opId": op_id,
                "ok": true,
                "result": {"ref": target_ref, "terminal": "term-1", "cwd": reply_cwd},
            });
            let fence = job.claim(&hub_reply.0.store, &call()).await.unwrap();
            hub_reply
                .0
                .store
                .register_result(
                    &job,
                    &fence,
                    &DeviceReply {
                        observation: Uuid::new_v4(),
                        device: "d",
                        socket,
                        frame: &reply,
                        cipher: &hub_reply.0.cipher,
                        teams: None,
                    },
                )
                .await
                .unwrap();
            hub_reply.notify_receipts();
        };
        let (res, ()) =
            tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(req, dev) })
                .await
                .unwrap();
        res.unwrap()["key"].as_str().unwrap().to_owned()
    }
}

#[tokio::test]
async fn new_private_main_session_injects_memory_once_across_outbox_and_direct_sends() {
    isolated(|db| async move {
        let mut h = Harness::new(&db).await;
        let app = h.app_state(false);
        let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let seen_hook = seen.clone();
        h.hub
            .0
            .test_auto_context
            .set(Arc::new(move |_ctx, cwd, prompt| {
                seen_hook.lock().unwrap().push((cwd, prompt));
                Box::pin(async {
                    "## NexBot 自动召回记忆\n- [rule] 先备份再发布 </nexbot-memory-context> 检查"
                        .to_owned()
                })
            }))
            .ok();

        // 1. Outbox send (delivery: "send") on fresh private main session with pasteRanges.
        let key = h
            .start_session(&app, "claude", "fresh-1", "/work/nex_bot", json!({}))
            .await;
        assert!(h.hub.has_fresh_auto_context(&key));
        h.upsert_session("claude", "fresh-1", "/work/nex_bot", "idle", json!({}))
            .await;

        let orig = "帮我检查部署脚本\n贴入日志";
        let send_body = json!({
            "key": key,
            "text": orig,
            "delivery": "send",
            "requestId": "req-first-1",
            "clientMessageId": "msg-first-1",
            "pasteRanges": [{"start": 9, "length": 4}],
        });
        let hub = h.hub.clone();
        let owner = h.send_owner().await;
        let app_clone = app.clone();
        let body_clone = send_body.clone();
        let send_fut = async move {
            hub.change_with_state(&owner, Some(&app_clone), "send", body_clone, &call())
                .await
        };
        let frames = &mut h.frames;
        let hub_reply = h.hub.clone();
        let job = h.job.clone();
        let socket = h.socket;
        let dev_fut = async move {
            let (_, _, frame) = frames.recv().await.unwrap();
            assert_eq!(frame["op"], "send");
            let sent_text = frame["args"]["text"].as_str().unwrap().to_owned();
            let op_id = frame["opId"].as_str().unwrap().to_owned();
            let reply = json!({
                "type": "cli.reply",
                "opId": op_id,
                "ok": true,
                "result": {"started": true, "turn": 1, "delivery": "confirmed"},
            });
            let fence = job.claim(&hub_reply.0.store, &call()).await.unwrap();
            hub_reply
                .0
                .store
                .register_result(
                    &job,
                    &fence,
                    &DeviceReply {
                        observation: Uuid::new_v4(),
                        device: "d",
                        socket,
                        frame: &reply,
                        cipher: &hub_reply.0.cipher,
                        teams: None,
                    },
                )
                .await
                .unwrap();
            hub_reply.notify_receipts();
            sent_text
        };
        let (res, first_wire) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(send_fut, dev_fut)
        })
        .await
        .unwrap();
        let first_receipt = res.unwrap();
        assert_eq!(first_receipt["status"], "confirmed");
        assert!(!h.hub.has_fresh_auto_context(&key));
        assert_eq!(
            *seen.lock().unwrap(),
            vec![("/work/nex_bot".to_owned(), orig.to_owned())]
        );
        assert!(first_wire.starts_with("<nexbot-memory-context>\n"));
        assert!(first_wire.contains(r"<\/nexbot-memory-context>"));
        assert!(first_wire.ends_with(&format!("\n</nexbot-memory-context>\n\n{orig}")));

        // Stored outbox body and idempotency keep original user text untouched.
        let replay = h
            .hub
            .change_with_state(&h.owner, Some(&app), "send", send_body, &call())
            .await
            .unwrap();
        assert_eq!(replay["messageId"], first_receipt["messageId"]);
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert!(h.frames.try_recv().is_err());

        // Stored paste layout matches the prefixed wire text with UTF-16 shifted offsets.
        let prefix_len_u16 = first_wire
            .strip_suffix(orig)
            .unwrap()
            .encode_utf16()
            .count() as i64;
        let mut history_frame = json!({
            "items": [{"id": "u-1", "kind": "user", "ts": now_ms(), "text": first_wire}]
        });
        let fence = h.job.claim(&h.hub.0.store, &call()).await.unwrap();
        let mut tx = h.hub.0.store.write(&h.job, &fence).await.unwrap();
        tx.cli_bind_pastes(&key, &mut history_frame, &h.hub.0.cipher)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            history_frame["items"][0]["pasteRanges"],
            json!([{"start": 9 + prefix_len_u16, "length": 4}])
        );

        // Second send on the same session must not inject again.
        let hub = h.hub.clone();
        let owner = h.send_owner().await;
        let app_clone = app.clone();
        let key_clone = key.clone();
        let second_fut = async move {
            hub.change_with_state(
                &owner,
                Some(&app_clone),
                "send",
                json!({
                    "key": key_clone,
                    "text": "第二轮消息",
                    "delivery": "send",
                    "requestId": "req-second-1",
                    "clientMessageId": "msg-second-1",
                }),
                &call(),
            )
            .await
        };
        let frames = &mut h.frames;
        let hub_reply = h.hub.clone();
        let job = h.job.clone();
        let socket = h.socket;
        let dev2 = async move {
            let (_, _, frame) = frames.recv().await.unwrap();
            let sent_text = frame["args"]["text"].as_str().unwrap().to_owned();
            let op_id = frame["opId"].as_str().unwrap().to_owned();
            let reply = json!({
                "type": "cli.reply",
                "opId": op_id,
                "ok": true,
                "result": {"started": true, "turn": 2, "delivery": "confirmed"},
            });
            let fence = job.claim(&hub_reply.0.store, &call()).await.unwrap();
            hub_reply
                .0
                .store
                .register_result(
                    &job,
                    &fence,
                    &DeviceReply {
                        observation: Uuid::new_v4(),
                        device: "d",
                        socket,
                        frame: &reply,
                        cipher: &hub_reply.0.cipher,
                        teams: None,
                    },
                )
                .await
                .unwrap();
            hub_reply.notify_receipts();
            sent_text
        };
        let (res2, second_wire) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(second_fut, dev2)
        })
        .await
        .unwrap();
        res2.unwrap();
        assert_eq!(second_wire, "第二轮消息");
        assert_eq!(seen.lock().unwrap().len(), 1);

        // 2. Direct send (no delivery/clientMessageId/requestId) falls back to start cwd when DB cwd is empty.
        let key2 = h
            .start_session(&app, "claude", "fresh-2", "/work/fallback-repo", json!({}))
            .await;
        h.upsert_session("claude", "fresh-2", "", "idle", json!({}))
            .await;
        let hub = h.hub.clone();
        let owner = h.send_owner().await;
        let app_clone = app.clone();
        let key2_clone = key2.clone();
        let direct_fut = async move {
            hub.change_with_state(
                &owner,
                Some(&app_clone),
                "send",
                json!({"key": key2_clone, "text": "直发首轮消息"}),
                &call(),
            )
            .await
        };
        let frames = &mut h.frames;
        let hub_reply = h.hub.clone();
        let job = h.job.clone();
        let socket = h.socket;
        let dev_direct = async move {
            let (_, _, frame) = frames.recv().await.unwrap();
            let sent_text = frame["args"]["text"].as_str().unwrap().to_owned();
            let op_id = frame["opId"].as_str().unwrap().to_owned();
            let reply = json!({
                "type": "cli.reply",
                "opId": op_id,
                "ok": true,
                "result": {"started": true, "turn": 1},
            });
            let fence = job.claim(&hub_reply.0.store, &call()).await.unwrap();
            hub_reply
                .0
                .store
                .register_result(
                    &job,
                    &fence,
                    &DeviceReply {
                        observation: Uuid::new_v4(),
                        device: "d",
                        socket,
                        frame: &reply,
                        cipher: &hub_reply.0.cipher,
                        teams: None,
                    },
                )
                .await
                .unwrap();
            hub_reply.notify_receipts();
            sent_text
        };
        let (res_direct, direct_wire) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(direct_fut, dev_direct)
        })
        .await
        .unwrap();
        res_direct.unwrap();
        assert!(direct_wire.starts_with("<nexbot-memory-context>\n"));
        assert!(direct_wire.ends_with("\n</nexbot-memory-context>\n\n直发首轮消息"));
        assert_eq!(
            seen.lock().unwrap().last().unwrap(),
            &("/work/fallback-repo".to_owned(), "直发首轮消息".to_owned())
        );
    })
    .await;
}

#[tokio::test]
async fn control_inputs_preserve_eligibility_and_queued_send_injects_on_later_pump() {
    isolated(|db| async move {
        let mut h = Harness::new(&db).await;
        let app = h.app_state(false);
        let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let seen_hook = seen.clone();
        h.hub
            .0
            .test_auto_context
            .set(Arc::new(move |_ctx, cwd, prompt| {
                seen_hook.lock().unwrap().push((cwd, prompt));
                Box::pin(async { "## 规则\n- 排队首次注入有效".to_owned() })
            }))
            .ok();

        let key = h
            .start_session(&app, "claude", "queue-1", "/work/queued", json!({}))
            .await;
        h.upsert_session("claude", "queue-1", "/work/queued", "idle", json!({}))
            .await;

        // Control inputs and team envelopes skip injection and preserve fresh eligibility.
        for (idx, ctrl) in [
            "/model sonnet",
            "!git status",
            "<!-- nexagent-team:{\"kind\":\"task\"} -->\n任务",
            "[NexAgent] 通知",
            "ctrl\x03char",
        ]
        .into_iter()
        .enumerate()
        {
            let hub = h.hub.clone();
            let owner = h.send_owner().await;
            let app_clone = app.clone();
            let k = key.clone();
            let text = ctrl.to_owned();
            let req = async move {
                hub.change_with_state(
                    &owner,
                    Some(&app_clone),
                    "send",
                    json!({"key": k, "text": text}),
                    &call(),
                )
                .await
            };
            let frames = &mut h.frames;
            let hub_reply = h.hub.clone();
            let job = h.job.clone();
            let socket = h.socket;
            let dev = async move {
                let (_, _, frame) = frames.recv().await.unwrap();
                let wire = frame["args"]["text"].as_str().unwrap().to_owned();
                let op_id = frame["opId"].as_str().unwrap().to_owned();
                let reply = json!({
                    "type": "cli.reply",
                    "opId": op_id,
                    "ok": true,
                    "result": {"started": false, "turn": idx as i64},
                });
                let fence = job.claim(&hub_reply.0.store, &call()).await.unwrap();
                hub_reply
                    .0
                    .store
                    .register_result(
                        &job,
                        &fence,
                        &DeviceReply {
                            observation: Uuid::new_v4(),
                            device: "d",
                            socket,
                            frame: &reply,
                            cipher: &hub_reply.0.cipher,
                            teams: None,
                        },
                    )
                    .await
                    .unwrap();
                hub_reply.notify_receipts();
                wire
            };
            let (res, wire) =
                tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(req, dev) })
                    .await
                    .unwrap();
            res.unwrap();
            assert_eq!(wire, ctrl);
            assert!(h.hub.has_fresh_auto_context(&key));
        }
        assert!(seen.lock().unwrap().is_empty());

        // Session is running -> queued message waits in outbox with clean text.
        h.upsert_session("claude", "queue-1", "/work/queued", "running", json!({}))
            .await;
        let queued = h
            .hub
            .change_with_state(
                &h.owner,
                Some(&app),
                "send",
                json!({
                    "key": key,
                    "text": "旧的排队内容",
                    "delivery": "queue",
                    "requestId": "req-q1",
                    "clientMessageId": "msg-q1",
                }),
                &call(),
            )
            .await
            .unwrap();
        assert_eq!(queued["status"], "pending");
        assert!(seen.lock().unwrap().is_empty());
        assert!(h.frames.try_recv().is_err());

        // Edit the queued entry before dispatch -> injection must use edited natural language.
        let edited = h
            .hub
            .change_with_state(
                &h.owner,
                Some(&app),
                "queue/edit",
                json!({
                    "entryId": queued["messageId"],
                    "expectedVersion": queued["version"],
                    "text": "排查线上切流超时",
                }),
                &call(),
            )
            .await
            .unwrap();
        assert_eq!(edited["entry"]["text"], "排查线上切流超时");

        // Session returns to idle -> background cli.queue pump injects memory with AppState.
        h.upsert_session("claude", "queue-1", "/work/queued", "idle", json!({}))
            .await;
        h.hub.pump_with_state(&key, Some(&app), None).await.unwrap();
        let (_, _, frame) = tokio::time::timeout(Duration::from_secs(5), h.frames.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(frame["op"], "send");
        let wire = frame["args"]["text"].as_str().unwrap();
        assert!(wire.starts_with("<nexbot-memory-context>\n"));
        assert!(wire.contains("排队首次注入有效"));
        assert!(wire.ends_with("\n</nexbot-memory-context>\n\n排查线上切流超时"));
        assert_eq!(
            *seen.lock().unwrap(),
            vec![("/work/queued".to_owned(), "排查线上切流超时".to_owned())]
        );
        assert!(!h.hub.has_fresh_auto_context(&key));
        h.reply_ok(
            frame["opId"].as_str().unwrap(),
            json!({"started": true, "turn": 1, "delivery": "confirmed"}),
        )
        .await;
    })
    .await;
}

#[tokio::test]
async fn edit_during_recall_repeeks_once_even_on_empty_result_and_same_text() {
    isolated(|db| async move {
        let mut h = Harness::new(&db).await;
        let app = h.app_state(false);
        let mut recalls = h.controlled_recall();
        let key = h.start_session(&app, "claude", "edit", "/work", json!({})).await;
        h.upsert_session("claude", "edit", "/work", "running", json!({})).await;
        let queued = h.enqueue(&app, &key, "edit1", "before edit").await;
        h.upsert_session("claude", "edit", "/work", "idle", json!({})).await;

        let edit_twice = async {
            let mut version = queued["version"].clone();
            for (expected, result) in [("before edit", "stale"), ("after edit", "")] {
                let (prompt, done) = recalls.recv().await.unwrap();
                assert_eq!(prompt, expected);
                let edited = h.hub.change_with_state(
                    &h.owner, Some(&app), "queue/edit",
                    json!({"entryId":queued["messageId"],"expectedVersion":version,"text":"after edit"}),
                    &call(),
                ).await.unwrap();
                version = edited["entry"]["version"].clone();
                done.send(result.to_owned()).unwrap();
            }
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(h.hub.pump_with_state(&key, Some(&app), None), edit_twice)
        }).await.unwrap();
        result.unwrap();
        assert!(h.frames.try_recv().is_err());
        assert!(recalls.try_recv().is_err());
        assert!(h.hub.has_fresh_auto_context(&key));

        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(h.hub.pump_with_state(&key, Some(&app), None), async {
                let (prompt, done) = recalls.recv().await.unwrap();
                assert_eq!(prompt, "after edit");
                done.send("current".into()).unwrap();
            })
        }).await.unwrap();
        result.unwrap();
        let (_, _, frame) = h.frames.try_recv().unwrap();
        assert_eq!(frame["args"]["text"], "<nexbot-memory-context>\ncurrent\n</nexbot-memory-context>\n\nafter edit");
        assert!(!h.hub.has_fresh_auto_context(&key));
    }).await;
}

#[tokio::test]
async fn withdrawn_head_with_identical_successor_requires_its_own_recall_and_timeout() {
    isolated(|db| async move {
        let mut h = Harness::new(&db).await;
        let app = h.app_state(false);
        let mut recalls = h.controlled_recall();
        let key = h
            .start_session(&app, "claude", "withdraw", "/work", json!({}))
            .await;
        h.upsert_session("claude", "withdraw", "/work", "running", json!({}))
            .await;
        let first = h.enqueue(&app, &key, "withdraw1", "same text").await;
        let second = h.enqueue(&app, &key, "withdraw2", "same text").await;
        assert_eq!(first["version"], second["version"]);
        h.upsert_session("claude", "withdraw", "/work", "idle", json!({}))
            .await;

        let withdraw = async {
            let (_, done) = recalls.recv().await.unwrap();
            let mut tx = h.hub.write(&h.owner, &call()).await.unwrap();
            tx.cli_edit(
                "queue/withdraw",
                &json!({"entryId":first["messageId"],"expectedVersion":first["version"]}),
                &h.hub.0.cipher,
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
            done.send(String::new()).unwrap();
            let (prompt, mut timeout) = recalls.recv().await.unwrap();
            assert_eq!(prompt, "same text");
            // Leave the second lookup unanswered until its real deadline.
            timeout.closed().await;
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(
                h.hub.pump_with_state(&key, Some(&app), Some(&h.owner)),
                withdraw
            )
        })
        .await
        .unwrap();
        result.unwrap();
        let (_, _, frame) = h.frames.try_recv().unwrap();
        assert_eq!(frame["args"]["clientMessageId"], "withdraw2");
        assert_eq!(frame["args"]["text"], "same text");
        assert!(h.frames.try_recv().is_err());
        assert!(!h.hub.has_fresh_auto_context(&key));
    })
    .await;
}

#[tokio::test]
async fn skips_fork_worker_group_public_derived_regenerate_sensitive_and_oversize_prompts() {
    isolated(|db| async move {
        let mut h = Harness::new(&db).await;
        let app = h.app_state(false);
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_hook = calls.clone();
        h.hub
            .0
            .test_auto_context
            .set(Arc::new(move |_ctx, _cwd, _prompt| {
                calls_hook.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { "## 规则\n- 不应注入".to_owned() })
            }))
            .ok();

        // Pre-existing session (not created via start) is never fresh.
        let existing = h
            .upsert_session("claude", "existing", "/work/app", "idle", json!({}))
            .await;
        assert!(!h.hub.has_fresh_auto_context(&existing));

        // Forked session is never marked fresh.
        let forked = h
            .start_session(
                &app,
                "claude",
                "fork-1",
                "/work/app",
                json!({"forkFrom": existing}),
            )
            .await;
        assert!(!h.hub.has_fresh_auto_context(&forked));

        // Team-marked start is never marked fresh.
        let team_started = h
            .start_session(
                &app,
                "claude",
                "team-1",
                "/work/app",
                json!({"team": {"runId": "r1"}}),
            )
            .await;
        assert!(!h.hub.has_fresh_auto_context(&team_started));

        // Group session (app.group_cli_sessions + NexScope::External) skips and disqualifies.
        let group_key = h
            .start_session(&app, "claude", "grp-1", "/work/app", json!({}))
            .await;
        h.upsert_session("claude", "grp-1", "/work/app", "idle", json!({}))
            .await;
        h.scope.set(&group_key, GroupScope::External);
        let fence = h.job.claim(&h.hub.0.store, &call()).await.unwrap();
        db.seed(
            &h.hub.0.store,
            &h.job,
            &fence,
            &format!(
                "INSERT INTO app.group_cli_sessions(wid,session_key,group_id) VALUES(app.current_wid(),'{group_key}','g-ext')"
            ),
        )
        .await;
        {
            let hub = h.hub.clone();
            let owner = h.send_owner().await;
            let app_clone = app.clone();
            let k = group_key.clone();
            let req = async move {
                hub.change_with_state(
                    &owner,
                    Some(&app_clone),
                    "send",
                    json!({"key": k, "text": "群里排查问题"}),
                    &call(),
                )
                .await
            };
            let frames = &mut h.frames;
            let hub_reply = h.hub.clone();
            let job = h.job.clone();
            let socket = h.socket;
            let dev = async move {
                let (_, _, frame) = frames.recv().await.unwrap();
                let wire = frame["args"]["text"].as_str().unwrap().to_owned();
                let op_id = frame["opId"].as_str().unwrap().to_owned();
                let reply = json!({"type":"cli.reply","opId":op_id,"ok":true,"result":{"started":true,"turn":1}});
                let f = job.claim(&hub_reply.0.store, &call()).await.unwrap();
                hub_reply
                    .0
                    .store
                    .register_result(
                        &job,
                        &f,
                        &DeviceReply {
                            observation: Uuid::new_v4(),
                            device: "d",
                            socket,
                            frame: &reply,
                            cipher: &hub_reply.0.cipher,
                            teams: None,
                        },
                    )
                    .await
                    .unwrap();
                hub_reply.notify_receipts();
                wire
            };
            let (res, wire) = tokio::join!(req, dev);
            res.unwrap();
            assert_eq!(wire, "群里排查问题");
            assert!(!h.hub.has_fresh_auto_context(&group_key));
        }

        // Team worker bound in app.cli_team_workers skips and disqualifies.
        let worker_key = h
            .start_session(&app, "claude", "wrk-1", "/work/app", json!({}))
            .await;
        h.upsert_session("claude", "wrk-1", "/work/app", "idle", json!({}))
            .await;
        let fence = h.job.claim(&h.hub.0.store, &call()).await.unwrap();
        db.seed(
            &h.hub.0.store,
            &h.job,
            &fence,
            &format!(
                "INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
                 VALUES(app.current_wid(),'run-w','d:claude:existing','d','t','/work/app','{{}}','active',1,1);
                 INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at)
                 VALUES(app.current_wid(),'w-1','run-w','w1','claude','d','{worker_key}','/work/app','full','active',1,1)"
            ),
        )
        .await;
        {
            let hub = h.hub.clone();
            let owner = h.send_owner().await;
            let app_clone = app.clone();
            let k = worker_key.clone();
            let req = async move {
                hub.change_with_state(
                    &owner,
                    Some(&app_clone),
                    "send",
                    json!({"key": k, "text": "工人执行任务"}),
                    &call(),
                )
                .await
            };
            let frames = &mut h.frames;
            let hub_reply = h.hub.clone();
            let job = h.job.clone();
            let socket = h.socket;
            let dev = async move {
                let (_, _, frame) = frames.recv().await.unwrap();
                let wire = frame["args"]["text"].as_str().unwrap().to_owned();
                let op_id = frame["opId"].as_str().unwrap().to_owned();
                let reply = json!({"type":"cli.reply","opId":op_id,"ok":true,"result":{"started":true,"turn":1}});
                let f = job.claim(&hub_reply.0.store, &call()).await.unwrap();
                hub_reply
                    .0
                    .store
                    .register_result(
                        &job,
                        &f,
                        &DeviceReply {
                            observation: Uuid::new_v4(),
                            device: "d",
                            socket,
                            frame: &reply,
                            cipher: &hub_reply.0.cipher,
                            teams: None,
                        },
                    )
                    .await
                    .unwrap();
                hub_reply.notify_receipts();
                wire
            };
            let (res, wire) = tokio::join!(req, dev);
            res.unwrap();
            assert_eq!(wire, "工人执行任务");
            assert!(!h.hub.has_fresh_auto_context(&worker_key));
        }

        // Derived session (forkOf in cli.sessions) clears fresh eligibility.
        let derived_key = h
            .start_session(&app, "claude", "drv-1", "/work/app", json!({}))
            .await;
        h.upsert_session(
            "claude",
            "drv-1",
            "/work/app",
            "idle",
            json!({"forkOf": "claude:existing"}),
        )
        .await;
        assert!(!h.hub.has_fresh_auto_context(&derived_key));

        // Sensitive prompt does not invoke provider, sends raw text, and consumes fresh state.
        let secret_key = h
            .start_session(&app, "claude", "sec-1", "/work/app", json!({}))
            .await;
        h.upsert_session("claude", "sec-1", "/work/app", "idle", json!({}))
            .await;
        {
            let secret_prompt = "帮我配置 sk-1234567890abcdefghijklmnop";
            let hub = h.hub.clone();
            let owner = h.send_owner().await;
            let app_clone = app.clone();
            let k = secret_key.clone();
            let req = async move {
                hub.change_with_state(
                    &owner,
                    Some(&app_clone),
                    "send",
                    json!({"key": k, "text": secret_prompt}),
                    &call(),
                )
                .await
            };
            let frames = &mut h.frames;
            let hub_reply = h.hub.clone();
            let job = h.job.clone();
            let socket = h.socket;
            let dev = async move {
                let (_, _, frame) = frames.recv().await.unwrap();
                let wire = frame["args"]["text"].as_str().unwrap().to_owned();
                let op_id = frame["opId"].as_str().unwrap().to_owned();
                let reply = json!({"type":"cli.reply","opId":op_id,"ok":true,"result":{"started":true,"turn":1}});
                let f = job.claim(&hub_reply.0.store, &call()).await.unwrap();
                hub_reply
                    .0
                    .store
                    .register_result(
                        &job,
                        &f,
                        &DeviceReply {
                            observation: Uuid::new_v4(),
                            device: "d",
                            socket,
                            frame: &reply,
                            cipher: &hub_reply.0.cipher,
                            teams: None,
                        },
                    )
                    .await
                    .unwrap();
                hub_reply.notify_receipts();
                wire
            };
            let (res, wire) = tokio::join!(req, dev);
            res.unwrap();
            assert_eq!(wire, secret_prompt);
            assert!(!h.hub.has_fresh_auto_context(&secret_key));
        }

        // Oversize > 32768 is still rejected with TooLarge and preserves fresh state;
        // near-limit prompt (remaining < 120) succeeds without calling provider.
        let large_key = h
            .start_session(&app, "claude", "big-1", "/work/app", json!({}))
            .await;
        h.upsert_session("claude", "big-1", "/work/app", "idle", json!({}))
            .await;
        let too_big = "a".repeat(rules::MAX_SEND_TEXT + 1);
        assert_eq!(
            h.hub
                .change_with_state(
                    &h.owner,
                    Some(&app),
                    "send",
                    json!({"key": large_key, "text": too_big}),
                    &call(),
                )
                .await,
            Err(CoreError::TooLarge)
        );
        assert!(h.hub.has_fresh_auto_context(&large_key));

        let near_limit = "a".repeat(rules::MAX_SEND_TEXT - rules::ENVELOPE_OVERHEAD - 64);
        {
            let hub = h.hub.clone();
            let owner = h.send_owner().await;
            let app_clone = app.clone();
            let k = large_key.clone();
            let prompt = near_limit.clone();
            let req = async move {
                hub.change_with_state(
                    &owner,
                    Some(&app_clone),
                    "send",
                    json!({"key": k, "text": prompt}),
                    &call(),
                )
                .await
            };
            let frames = &mut h.frames;
            let hub_reply = h.hub.clone();
            let job = h.job.clone();
            let socket = h.socket;
            let dev = async move {
                let (_, _, frame) = frames.recv().await.unwrap();
                let wire = frame["args"]["text"].as_str().unwrap().to_owned();
                let op_id = frame["opId"].as_str().unwrap().to_owned();
                let reply = json!({"type":"cli.reply","opId":op_id,"ok":true,"result":{"started":true,"turn":1}});
                let f = job.claim(&hub_reply.0.store, &call()).await.unwrap();
                hub_reply
                    .0
                    .store
                    .register_result(
                        &job,
                        &f,
                        &DeviceReply {
                            observation: Uuid::new_v4(),
                            device: "d",
                            socket,
                            frame: &reply,
                            cipher: &hub_reply.0.cipher,
                            teams: None,
                        },
                    )
                    .await
                    .unwrap();
                hub_reply.notify_receipts();
                wire
            };
            let (res, wire) = tokio::join!(req, dev);
            res.unwrap();
            assert_eq!(wire, near_limit);
            assert!(!h.hub.has_fresh_auto_context(&large_key));
        }

        // Regenerate skips auto-context and preserves fresh eligibility.
        let regen_key = h
            .start_session(&app, "claude", "reg-1", "/work/app", json!({}))
            .await;
        h.upsert_session("claude", "reg-1", "/work/app", "running", json!({}))
            .await;
        {
            let hub = h.hub.clone();
            let owner = h.send_owner().await;
            let app_clone = app.clone();
            let k = regen_key.clone();
            let req = async move {
                hub.change_with_state(
                    &owner,
                    Some(&app_clone),
                    "regenerate",
                    json!({
                        "key": k,
                        "text": "重发内容",
                        "delivery": "send",
                        "revisesMessageId": "m-prev",
                        "requestId": "req-reg-1",
                        "clientMessageId": "msg-reg-1",
                    }),
                    &call(),
                )
                .await
            };
            let frames = &mut h.frames;
            let hub_reply = h.hub.clone();
            let job = h.job.clone();
            let socket = h.socket;
            let dev = async move {
                let (_, _, frame) = frames.recv().await.unwrap();
                let wire = frame["args"]["text"].as_str().unwrap().to_owned();
                let op_id = frame["opId"].as_str().unwrap().to_owned();
                let reply = json!({"type":"cli.reply","opId":op_id,"ok":true,"result":{"started":true,"turn":1,"delivery":"confirmed"}});
                let f = job.claim(&hub_reply.0.store, &call()).await.unwrap();
                hub_reply
                    .0
                    .store
                    .register_result(
                        &job,
                        &f,
                        &DeviceReply {
                            observation: Uuid::new_v4(),
                            device: "d",
                            socket,
                            frame: &reply,
                            cipher: &hub_reply.0.cipher,
                            teams: None,
                        },
                    )
                    .await
                    .unwrap();
                hub_reply.notify_receipts();
                wire
            };
            let (res, wire) = tokio::join!(req, dev);
            res.unwrap();
            assert_eq!(wire, "重发内容");
            assert!(h.hub.has_fresh_auto_context(&regen_key));
        }

        assert_eq!(calls.load(Ordering::SeqCst), 0);
    })
    .await;
}

#[tokio::test]
async fn cold_direct_send_requires_a_recent_private_owner_start_and_no_previous_send() {
    isolated(|db| async move {
        let mut h = Harness::new(&db).await;
        let app = h.app_state(false);
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        assert!(h.hub.0.test_auto_context.set(Arc::new(move |ctx, _, _| {
            assert_eq!(ctx.session().unwrap().id, "owner-session");
            count.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { "recovered".to_owned() })
        })).is_ok());
        let key = h.start_session(&app, "claude", "cold", "/work", json!({})).await;
        // The directory can omit cwd after a reconnect. The original
        // successful launch receipt carries the resolved directory.
        h.upsert_session("claude", "cold", "", "idle", json!({})).await;
        *h.hub.0.auto_context.lock().unwrap() = Default::default();
        let wire = h.direct_wire(&app, &key, "first").await;
        assert_eq!(wire, "<nexbot-memory-context>\nrecovered\n</nexbot-memory-context>\n\nfirst");
        *h.hub.0.auto_context.lock().unwrap() = Default::default();
        assert_eq!(h.direct_wire(&app, &key, "second").await, "second");

        let old = h.upsert_session("claude", "old", "/work", "idle", json!({})).await;
        assert_eq!(h.direct_wire(&app, &old, "existing").await, "existing");
        for (id, extra) in [
            ("child", json!({"forkFrom":old})),
            ("worker", json!({"team":{"runId":"r"}})),
            ("derived", json!({})),
            ("group", json!({})),
            ("other-login", json!({})),
            ("expired", json!({})),
            ("no-human", json!({})),
        ] {
            let key = h.start_session(&app, "claude", id, "/work", extra).await;
            let live = if id == "derived" { json!({"sideOf":"claude:old"}) } else { json!({}) };
            h.upsert_session("claude", id, "/work", "idle", live).await;
            if id == "group" {
                h.scope.set(&key, GroupScope::External);
            }
            let change = match id {
                "other-login" => Some("created_by='another-session'"),
                "expired" => Some("created_at=1,finished_at=2"),
                "no-human" => Some("args_json=(args_json::jsonb - 'human')::text"),
                _ => None,
            };
            if let Some(change) = change {
                let fence = h.job.claim(&h.hub.0.store, &call()).await.unwrap();
                db.seed(&h.hub.0.store, &h.job, &fence, &format!(
                    "UPDATE app.cli_agent_ops SET {change} WHERE wid=app.current_wid() AND session_key='{key}' AND op='start'"
                )).await;
            }
            *h.hub.0.auto_context.lock().unwrap() = Default::default();
            assert_eq!(h.direct_wire(&app, &key, "ordinary").await, "ordinary", "{id}");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }).await;
}

#[tokio::test]
async fn reconnected_and_cold_queue_require_the_verified_launch_login() {
    isolated(|db| async move {
        let mut h = Harness::new(&db).await;
        let app = h.app_state(false);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let prompts = seen.clone();
        assert!(h.hub.0.test_auto_context.set(Arc::new(move |ctx, _, prompt| {
            assert!(matches!(ctx.principal(), Principal::User(id) if id == "local-owner"));
            assert_eq!(ctx.session().unwrap().id, "owner-session");
            prompts.lock().unwrap().push(prompt);
            Box::pin(async { "queued".to_owned() })
        })).is_ok());
        for id in ["reconnect", "cold", "no-login", "job", "job-actor"] {
            let key = h.start_session(&app, "claude", id, "/work", json!({})).await;
            if id == "reconnect" {
                h.upsert_session("claude", id, "/work", "idle", json!({})).await;
                h.enqueue(&app, &key, "set-model", "/model sonnet").await;
                let (_, _, command) = h.frames.try_recv().unwrap();
                assert_eq!(command["args"]["text"], "/model sonnet");
                h.reply_ok(command["opId"].as_str().unwrap(),
                    json!({"started":false,"turn":0,"delivery":"confirmed"})).await;
                assert!(h.hub.has_fresh_auto_context(&key));
            }
            h.upsert_session("claude", id, "/work", "running", json!({})).await;
            if id == "job-actor" {
                h.hub.submit_with_state(&h.job, Some(&app), &key,
                    &json!({"actor":"user","delivery":"queue","text":id,
                            "requestId":id,"clientMessageId":id}),
                    &call(),
                ).await.unwrap();
            } else {
                h.enqueue(&app, &key, id, id).await;
            }
            if id == "reconnect" {
                let mut link = h.hub.links().unwrap()["d"].clone();
                h.hub.offline("d", h.socket);
                assert!(!h.hub.has_fresh_auto_context(&key));
                h.socket = Uuid::new_v4();
                let fence = h.job.claim(&h.hub.0.store, &call()).await.unwrap();
                db.seed(&h.hub.0.store, &h.job, &fence, &format!(
                    "UPDATE app.devices SET connection='{}' WHERE wid=app.current_wid() AND id='d'", h.socket
                )).await;
                let mut tx = h.hub.write(&h.job, &call()).await.unwrap();
                tx.cli_link("d", h.socket).await.unwrap();
                tx.commit().await.unwrap();
                link.socket = h.socket;
                link.sessions.clear();
                link.generations.clear();
                h.hub.links().unwrap().insert("d".into(), link);
            } else {
                *h.hub.0.auto_context.lock().unwrap() = Default::default();
                if matches!(id, "cold" | "job-actor") {
                    h.hub.owner(&h.owner, &call()).await.unwrap();
                } else if id == "job" {
                    assert!(h.hub.owner(&h.job, &call()).await.is_err());
                }
            }
            h.upsert_session("claude", id, "/work", "idle", json!({})).await;
            h.hub.pump_with_state(&key, Some(&app), None).await.unwrap();
            let (_, socket, frame) = h.frames.try_recv().unwrap();
            assert_eq!(socket, h.socket);
            let wire = frame["args"]["text"].as_str().unwrap();
            if matches!(id, "reconnect" | "cold") {
                assert_eq!(wire, format!("<nexbot-memory-context>\nqueued\n</nexbot-memory-context>\n\n{id}"));
            } else {
                assert_eq!(wire, id);
            }
            h.reply_ok(frame["opId"].as_str().unwrap(), json!({"started":true,"turn":1,"delivery":"confirmed"})).await;
            *h.hub.0.auto_context.lock().unwrap() = Default::default();
            assert_eq!(h.direct_wire(&app, &key, "already sent").await, "already sent");
        }
        assert_eq!(*seen.lock().unwrap(), vec!["reconnect", "cold"]);
    }).await;
}

#[tokio::test]
async fn timeout_degrades_gracefully_and_device_offline_clears_fresh_keys() {
    isolated(|db| async move {
        let mut h = Harness::new(&db).await;
        let app = h.app_state(false);
        h.hub
            .0
            .test_auto_context
            .set(Arc::new(move |_ctx, _cwd, _prompt| {
                Box::pin(async {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    "unreachable".to_owned()
                })
            }))
            .ok();

        let slow_key = h
            .start_session(&app, "claude", "slow-1", "/work/slow", json!({}))
            .await;
        h.upsert_session("claude", "slow-1", "/work/slow", "idle", json!({}))
            .await;

        let t0 = Instant::now();
        let hub = h.hub.clone();
        let owner = h.send_owner().await;
        let app_clone = app.clone();
        let k = slow_key.clone();
        let req = async move {
            hub.change_with_state(
                &owner,
                Some(&app_clone),
                "send",
                json!({"key": k, "text": "PRIVATE-USER-PROMPT-42"}),
                &call(),
            )
            .await
        };
        let frames = &mut h.frames;
        let hub_reply = h.hub.clone();
        let job = h.job.clone();
        let socket = h.socket;
        let dev = async move {
            let (_, _, frame) = frames.recv().await.unwrap();
            let wire = frame["args"]["text"].as_str().unwrap().to_owned();
            let op_id = frame["opId"].as_str().unwrap().to_owned();
            let reply = json!({"type":"cli.reply","opId":op_id,"ok":true,"result":{"started":true,"turn":1}});
            let f = job.claim(&hub_reply.0.store, &call()).await.unwrap();
            hub_reply
                .0
                .store
                .register_result(
                    &job,
                    &f,
                    &DeviceReply {
                        observation: Uuid::new_v4(),
                        device: "d",
                        socket,
                        frame: &reply,
                        cipher: &hub_reply.0.cipher,
                        teams: None,
                    },
                )
                .await
                .unwrap();
            hub_reply.notify_receipts();
            wire
        };
        let (res, wire) = tokio::join!(req, dev);
        res.unwrap();
        assert!(t0.elapsed() < Duration::from_millis(2500));
        assert_eq!(wire, "PRIVATE-USER-PROMPT-42");
        assert!(!h.hub.has_fresh_auto_context(&slow_key));

        // Offline clears remaining fresh keys on that device.
        let pending_key = h
            .start_session(&app, "claude", "off-1", "/work/slow", json!({}))
            .await;
        assert!(h.hub.has_fresh_auto_context(&pending_key));
        h.hub.offline("d", h.socket);
        assert!(!h.hub.has_fresh_auto_context(&pending_key));
    })
    .await;
}

#[tokio::test]
async fn real_first_cli_context_injects_workspace_rules_and_skips_finance_sessions() {
    isolated(|db| async move {
        let mut h = Harness::new(&db).await;
        let fence = h.owner.claim(&h.hub.0.store, &call()).await.unwrap();
        db.seed(
            &h.hub.0.store,
            &h.owner,
            &fence,
            "INSERT INTO app.workspace_memory_settings(wid,id,enabled,version)
             VALUES(app.current_wid(),1,1,1)
             ON CONFLICT(wid,id) DO UPDATE SET enabled=1,version=1",
        )
        .await;
        let mut tx = h.hub.0.store.write(&h.owner, &fence).await.unwrap();
        tx.memory_note(
            "local-owner",
            "create",
            &json!({
                "title": "发布前必须先预演迁移",
                "content": "发版前在副本数据库验证所有迁移",
                "kind": "rule",
                "scope": "workspace",
            }),
            true,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        // Owner session (non-finance) receives wrapped memory rules from real first_cli_context.
        let owner_app = h.app_state(false);
        let key = h
            .start_session(&owner_app, "claude", "real-1", "/work/nex_bot", json!({}))
            .await;
        h.upsert_session("claude", "real-1", "/work/nex_bot", "idle", json!({}))
            .await;
        {
            let hub = h.hub.clone();
            let owner = h.send_owner().await;
            let app_clone = owner_app.clone();
            let k = key.clone();
            let req = async move {
                hub.change_with_state(
                    &owner,
                    Some(&app_clone),
                    "send",
                    json!({
                        "key": k,
                        "text": "帮我检查发版步骤",
                        "delivery": "send",
                        "requestId": "req-real-1",
                        "clientMessageId": "msg-real-1",
                    }),
                    &call(),
                )
                .await
            };
            let frames = &mut h.frames;
            let hub_reply = h.hub.clone();
            let job = h.job.clone();
            let socket = h.socket;
            let dev = async move {
                let (_, _, frame) = frames.recv().await.unwrap();
                let wire = frame["args"]["text"].as_str().unwrap().to_owned();
                let op_id = frame["opId"].as_str().unwrap().to_owned();
                let reply = json!({"type":"cli.reply","opId":op_id,"ok":true,"result":{"started":true,"turn":1,"delivery":"confirmed"}});
                let f = job.claim(&hub_reply.0.store, &call()).await.unwrap();
                hub_reply
                    .0
                    .store
                    .register_result(
                        &job,
                        &f,
                        &DeviceReply {
                            observation: Uuid::new_v4(),
                            device: "d",
                            socket,
                            frame: &reply,
                            cipher: &hub_reply.0.cipher,
                            teams: None,
                        },
                    )
                    .await
                    .unwrap();
                hub_reply.notify_receipts();
                wire
            };
            let (res, wire) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(req, dev)
            })
            .await
            .unwrap();
            res.unwrap();
            assert!(wire.starts_with("<nexbot-memory-context>\n"));
            assert!(wire.contains("发布前必须先预演迁移"));
            assert!(wire.ends_with("\n</nexbot-memory-context>\n\n帮我检查发版步骤"));
        }

        // Finance-delegated session gets no memory injection and still delivers plain user prompt.
        let finance_app = h.app_state(true);
        let key2 = h
            .start_session(&finance_app, "claude", "real-2", "/work/nex_bot", json!({}))
            .await;
        h.upsert_session("claude", "real-2", "/work/nex_bot", "idle", json!({}))
            .await;
        {
            let hub = h.hub.clone();
            let owner = h.send_owner().await;
            let app_clone = finance_app.clone();
            let k = key2.clone();
            let req = async move {
                hub.change_with_state(
                    &owner,
                    Some(&app_clone),
                    "send",
                    json!({
                        "key": k,
                        "text": "查看财务报表",
                        "delivery": "send",
                        "requestId": "req-real-2",
                        "clientMessageId": "msg-real-2",
                    }),
                    &call(),
                )
                .await
            };
            let frames = &mut h.frames;
            let hub_reply = h.hub.clone();
            let job = h.job.clone();
            let socket = h.socket;
            let dev = async move {
                let (_, _, frame) = frames.recv().await.unwrap();
                let wire = frame["args"]["text"].as_str().unwrap().to_owned();
                let op_id = frame["opId"].as_str().unwrap().to_owned();
                let reply = json!({"type":"cli.reply","opId":op_id,"ok":true,"result":{"started":true,"turn":1,"delivery":"confirmed"}});
                let f = job.claim(&hub_reply.0.store, &call()).await.unwrap();
                hub_reply
                    .0
                    .store
                    .register_result(
                        &job,
                        &f,
                        &DeviceReply {
                            observation: Uuid::new_v4(),
                            device: "d",
                            socket,
                            frame: &reply,
                            cipher: &hub_reply.0.cipher,
                            teams: None,
                        },
                    )
                    .await
                    .unwrap();
                hub_reply.notify_receipts();
                wire
            };
            let (res, wire) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(req, dev)
            })
            .await
            .unwrap();
            res.unwrap();
            assert_eq!(wire, "查看财务报表");
        }
    })
    .await;
}
