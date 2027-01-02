use super::*;
use core_domain::{
    access::{Grant, GrantVerifier, SignedEnvelope, Verification},
    domains::{
        cli_environment::calls::{
            Confirmation, Family, GroupScope, LiveSessions, Preview, Request,
        },
        devices::Cli,
    },
    ports::Authorize,
};
use core_store::{
    postgres::{
        PgRead,
        fixture::{Database, call, isolated},
    },
    test_support::workspace,
};
use core_wire::{
    internal::{RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use std::sync::atomic::{AtomicUsize, Ordering};
mod messages;
mod secret_cards;
mod write;

impl Hub {
    pub(crate) fn test_image_router(&self) -> axum::Router {
        use crate::http::{AppState, Config};
        let state = AppState::new(
            Default::default(),
            Config {
                core_id: "image-test".into(),
                now: std::time::SystemTime::now,
            },
            self.0.store.clone(),
            Arc::new(Adapter::default()),
        )
        .with_service(self.clone());
        axum::Router::new()
            .route(
                "/api/cli-agents/images/{id}",
                axum::routing::get(files::image),
            )
            .with_state(state)
    }
}

pub(super) async fn recover_queue(
    h: &Hub,
    stop: tokio_util::sync::CancellationToken,
) -> Result<()> {
    use crate::http::{AppState, Config};
    let state = AppState::new(
        Default::default(),
        Config {
            core_id: "queue-test".into(),
            now: std::time::SystemTime::now,
        },
        h.0.store.clone(),
        Arc::new(Adapter::default()),
    )
    .with_service(h.clone());
    let queue = QUEUE_JOBS.iter().find(|j| j.name == "cli.queue").unwrap();
    let context = h.0.job.clone();
    let fence = context.claim(&h.0.store, &call()).await?;
    (queue.run)(jobs::Run {
        state,
        context,
        fence,
        stop,
        phase: jobs::Phase::Recover,
    })
    .await?;
    Ok(())
}

pub(super) async fn run_requests_job(h: &Hub) -> Result<()> {
    use crate::http::{AppState, Config};
    let state = AppState::new(
        Default::default(),
        Config {
            core_id: "requests-test".into(),
            now: std::time::SystemTime::now,
        },
        h.0.store.clone(),
        Arc::new(Adapter::default()),
    )
    .with_service(h.clone());
    let job = QUEUE_JOBS
        .iter()
        .find(|j| j.name == "cli.requests")
        .unwrap();
    let context = h.0.job.clone();
    let fence = context.claim(&h.0.store, &call()).await?;
    (job.run)(jobs::Run {
        state,
        context,
        fence,
        stop: Default::default(),
        phase: jobs::Phase::Tick,
    })
    .await?;
    Ok(())
}

const KEY: &str = "d:pi:n";

struct Identity(Uuid, Principal);
impl GrantVerifier for Identity {
    async fn verify(&self, r: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(r.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            self.1.clone(),
            Default::default(),
            1,
            None,
        ))
    }
}
pub(super) async fn context(wid: Uuid, principal: Principal) -> WorkspaceContext {
    let route = RouteId("/dcp/v1/connect");
    let env = RouteEnvelope {
        version: 1,
        target: Target::Workspace,
        wid,
        route: format!("GET {}", route.0),
        session_id: None,
        session_version: None,
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: now_ms() + 30000,
        nonce: "D25".into(),
    };
    Identity(wid, principal)
        .check(
            SignedEnvelope {
                raw: &serde_json::to_vec(&env).unwrap(),
                signature: b"test",
            },
            "GET",
            route,
            &call(),
        )
        .await
        .unwrap()
}
#[derive(Default)]
struct Adapter {
    sent: Mutex<Vec<Value>>,
    stage: AtomicUsize,
    cleanup: Arc<AtomicUsize>,
    scope: AtomicUsize,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
impl NexScope<PgRead> for Adapter {
    fn group<'a>(&'a self, _: &'a mut PgRead, key: &'a str) -> Pending<'a, GroupScope> {
        Box::pin(async move {
            assert!(matches!(key, KEY | messages::OTHER));
            match self.scope.load(Ordering::SeqCst) {
                0 => Ok(GroupScope::Personal),
                1 => Ok(GroupScope::External),
                2 => Ok(GroupScope::Deleted),
                _ => Err(CoreError::Forbidden),
            }
        })
    }
    fn project<'a>(
        &'a self,
        _: &'a mut PgRead,
        d: &'a str,
        cwd: &'a str,
        root: Option<&'a str>,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async move {
            assert_eq!(d, "d");
            assert_eq!(cwd, "/code/project/sub");
            Ok(root.map(str::to_owned))
        })
    }
}
impl Extensions for Adapter {
    fn wake<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Invalid) })
    }
    fn handle<'a>(&'a self, d: &'a str, _: Uuid, v: Value) -> Pending<'a, ExtensionReply> {
        Box::pin(async move {
            let r = Request::parse(d, &v)?;
            let name = r.command.family().name();
            match self.stage.load(Ordering::SeqCst) {
                0 => return Ok((r.unavailable(), None)),
                1 => {
                    return Ok((
                        r.fail(format!("只能在 NexBot 启动的活跃会话里使用{name}命令")),
                        None,
                    ));
                }
                3 => {
                    self.entered.notify_one();
                    self.release.notified().await;
                }
                _ => {}
            }
            let n = self.cleanup.clone();
            let f: DeliveryFailure = Box::new(move || {
                n.fetch_add(1, Ordering::SeqCst);
            });
            Ok((json!({"ok":true,"data":{"id":"opaque"}}), Some(f)))
        })
    }
    fn write_result<'a>(&'a self, _: &'a str, _: Uuid, v: Value) -> Pending<'a, ()> {
        Box::pin(async move {
            if self.stage.load(Ordering::SeqCst) == 2 {
                return Err(CoreError::Busy);
            }
            self.sent.lock().unwrap().push(v);
            Ok(())
        })
    }
}
fn sample() -> Value {
    serde_json::from_str(include_str!("../../../../../fixtures/D25/nex-frames.json")).unwrap()
}
fn frame() -> Value {
    json!({"type":"cli.secret.call","callId":"test","command":"delete","args":{"id":"opaque"},"ref":"pi:n"})
}
fn session() -> Value {
    json!({"engine":"pi","nativeId":"n","state":"idle","cwd":"/code/project/sub","liveIn":"background","sendVia":"rpc","configDir":"","title":"synthetic","lastActivityAt":5,"repoRoot":"/code/project"})
}
fn link(socket: Uuid) -> Link {
    let mut l=Link{socket,round:None,installed:true,ready:true,cap:CliAgentsCapability::parse(&json!({"version":1,"terminal":{"name":"herdr-core","version":"1","ready":true},"engines":["pi"]})).unwrap(),meta:DeviceMeta::default(),tx:mpsc::channel(1).0,sessions:HashMap::new(),generations:HashMap::new(), review_generations:HashMap::new(),turns:HashMap::new()};
    l.observe(KEY, &session());
    l.sessions.insert(KEY.into(), session());
    l
}
async fn prepare(db: &Database) -> (Hub, Arc<Adapter>, WorkspaceContext, Uuid) {
    let store = db.store().await;
    let job = context(db.wid, Principal::Job("cli.queue".into())).await;
    let device = context(db.wid, Principal::Device("d".into())).await;
    let f = job.claim(&store, &call()).await.unwrap();
    db.seed(
        &store,
        &job,
        &f,
        "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
    )
    .await;
    let handler = Arc::new(Adapter::default());
    let h = Hub::new(
        store,
        job,
        Arc::new(WorkspaceCipher::from_root(&[18; 32], None).unwrap()),
        handler.clone(),
    )
    .unwrap();
    h.bind_nex_scope(handler.clone()).unwrap();
    let socket = Uuid::new_v4();
    h.links().unwrap().insert("d".into(), link(socket));
    db.seed(&h.0.store,&h.0.job,&f,&format!("INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
        VALUES(app.current_wid(),'d','ws','owner','test','linux','1','bound','[]',1,1,'{socket}')")).await;
    let mut tx = h.write(&h.0.job, &call()).await.unwrap();
    tx.cli_link("d", socket).await.unwrap();
    tx.cli_directory(
        "d",
        &json!({"full":true,"upserts":[session()],"removes":[]}),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert!(h.lookup(&device, KEY, socket).await.unwrap().is_none());
    let mut tx = h.write(&h.0.job, &call()).await.unwrap();
    let req = Operation {
        source: "start:pi",
        device: "d",
        op: "start",
        actor: "user",
        args: &json!({"engine":"pi","cwd":"/code/project/sub"}),
        via: None,
        socket,
        timeout: 30000,
    };
    let Reservation::New(id) = tx.cli_reserve(&req, &h.0.cipher).await.unwrap() else {
        panic!()
    };
    tx.cli_reply(
        "d",
        &json!({"opId":id,"ok":true,"result":{"ref":"pi:n"}}),
        &h.0.cipher,
    )
    .await
    .unwrap();
    let mut next = session();
    next.as_object_mut().unwrap().remove("repoRoot");
    tx.cli_directory("d", &json!({"full":false,"upserts":[next],"removes":[]}))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    (h, handler, device, socket)
}
#[test]
fn legacy_nex_routes_and_session_generations() {
    for row in sample()["routes"].as_array().unwrap() {
        assert_eq!(nex::managed(row), row["expected"])
    }
    let mut l = link(Uuid::new_v4());
    let first = l.generations[KEY];
    l.observe(KEY, &session());
    assert_eq!(first, l.generations[KEY]);
    l.observe(KEY, &json!({"state":"stopped","liveIn":"nexbot"}));
    assert!(!l.generations.contains_key(KEY));
    l.observe(KEY, &session());
    assert_ne!(first, l.generations[KEY]);
}
#[tokio::test]
async fn nex_legacy_frames_and_cleanup_on_final_write_failure_or_connection_loss() {
    async fn run(db: Database) {
        let (h, handler, device, socket) = prepare(&db).await;
        let live = h.lookup(&device, KEY, socket).await.unwrap().unwrap();
        assert_eq!(live.project.as_deref(), Some("/code/project"));
        let wrong = context(db.wid, Principal::Device("other".into())).await;
        assert!(h.lookup(&wrong, KEY, socket).await.is_err());
        assert!(
            h.lookup(&workspace(db.wid, 1).0, KEY, socket)
                .await
                .is_err()
        );
        assert!(
            h.lookup(&device, KEY, Uuid::new_v4())
                .await
                .unwrap()
                .is_none()
        );
        handler.scope.store(1, Ordering::SeqCst);
        assert_eq!(
            h.lookup(&device, KEY, socket).await.unwrap().unwrap().group,
            GroupScope::External
        );
        handler.scope.store(2, Ordering::SeqCst);
        assert_eq!(
            h.lookup(&device, KEY, socket).await.unwrap().unwrap().group,
            GroupScope::Deleted
        );
        handler.scope.store(3, Ordering::SeqCst);
        assert!(h.lookup(&device, KEY, socket).await.is_err());
        handler.scope.store(0, Ordering::SeqCst);
        for stage in 0..2 {
            handler.stage.store(stage, Ordering::SeqCst);
            {
                let mut links = h.links().unwrap();
                let l = links.get_mut("d").unwrap();
                l.ready = stage != 0;
                if stage == 1 {
                    l.sessions.get_mut(KEY).unwrap()["state"] = json!("stopped")
                }
            }
            for (family, cmd) in [
                ("secret", "list"),
                ("todo", "list"),
                ("memory", "recall"),
                ("kb", "delete"),
            ] {
                let mut v = frame();
                v["type"] = json!(format!("cli.{family}.call"));
                v["command"] = json!(cmd);
                assert!(Family::parse(v["type"].as_str().unwrap()).is_some());
                h.forward("d", socket, v).await;
            }
        }
        assert_eq!(json!(*handler.sent.lock().unwrap()), sample()["msgs"]);
        h.links().unwrap().insert("d".into(), link(socket));
        handler.stage.store(4, Ordering::SeqCst);
        h.forward("d", socket, frame()).await;
        assert_eq!(handler.cleanup.load(Ordering::SeqCst), 0);
        handler.stage.store(2, Ordering::SeqCst);
        h.forward("d", socket, frame()).await;
        assert_eq!(handler.cleanup.load(Ordering::SeqCst), 1);
        handler.stage.store(3, Ordering::SeqCst);
        for i in 0..2 {
            let t = h.clone();
            let task = tokio::spawn(async move { t.forward("d", socket, frame()).await });
            handler.entered.notified().await;
            let next = if i == 0 { socket } else { Uuid::new_v4() };
            h.links().unwrap().insert("d".into(), link(next));
            handler.release.notify_one();
            task.await.unwrap();
        }
        assert_eq!(handler.cleanup.load(Ordering::SeqCst), 3);
        let sent = handler.sent.lock().unwrap();
        assert_eq!(sent.len(), 10);
        assert_eq!(sent[9]["error"], "会话已结束，拒绝返回密钥结果");
        assert!(sent[9].get("data").is_none());
    }
    isolated(run).await
}
#[tokio::test]
async fn nex_confirmation_is_bound_to_one_session_and_denial_is_durable() {
    use core_store::domains::cli_environment::CommandReceipt;
    async fn run(db: Database) {
        let (h, _, ctx, socket) = prepare(&db).await;
        let mut events = h.0.events.subscribe();
        for stage in 0..5 {
            let template = frame();
            let mut payload = template.clone();
            payload["requestId"] = json!(format!("command-{stage}"));
            let live = h.lookup(&ctx, KEY, socket).await.unwrap().unwrap();
            let request = Request::parse("d", &payload).unwrap();
            let (receipt, digest) = request.receipt();
            let host = h.clone();
            let who = ctx.clone();
            let mut c = host.call();
            if stage == 3 {
                c.deadline = Instant::now() + Duration::from_millis(900)
            }
            let cancel = c.cancel.child_token();
            c.cancel = cancel.clone();
            let task = tokio::spawn(async move {
                let cmd = Request::parse("d", &template).unwrap().command;
                let preview = Preview {
                    id: "sample".into(),
                    version: 3,
                    snapshot: None,
                    summary: "确认删除".into(),
                    detail: "用于测试的条目".into(),
                };
                let input = Confirmation {
                    tool: "nexbot:secret:confirm",
                    receipt: &receipt,
                    digest,
                    command: cmd,
                    preview: &preview,
                };
                host.confirm(&who, &live, input, &c).await
            });
            let visible = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let v = events.recv().await.unwrap();
                    if v["type"] == "requests" {
                        break v["requests"][0].clone();
                    }
                }
            })
            .await
            .unwrap();
            assert_eq!(visible["kind"], "permission");
            assert_eq!(visible["tool"], "nexbot:secret:confirm");
            let ttl =
                visible["expiresAt"].as_i64().unwrap() - visible["createdAt"].as_i64().unwrap();
            assert!(ttl > 0 && ttl <= if stage == 3 { 900 } else { 30000 });
            assert!(visible.get("binding").is_none());
            let id = visible["id"].as_str().unwrap();
            let waiter = h.get_card(id).unwrap().unwrap();
            let mut tx = h.write(&h.0.job, &call()).await.unwrap();
            assert!(tx.cli_resolve(id, "d", "device").await.unwrap().is_none());
            assert!(
                tx.cli_answer(&json!({"id":id,"decision":"allow"}), &h.0.cipher)
                    .await
                    .is_err()
            );
            tx.commit().await.unwrap();
            match stage {
                0 | 1 => {
                    let tx = h.write(&h.0.job, &call()).await.unwrap();
                    h.commit_choice(tx, &waiter, stage == 1).await.unwrap();
                    let again = h.write(&h.0.job, &call()).await.unwrap();
                    assert_eq!(
                        h.commit_choice(again, &waiter, stage == 1)
                            .await
                            .unwrap_err(),
                        CoreError::Conflict
                    );
                }
                2 => cancel.cancel(),
                3 => {}
                _ => h.offline("d", socket),
            }
            let got = tokio::time::timeout(Duration::from_secs(4), task)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                got,
                match stage {
                    0 => Ok(false),
                    1 => Ok(true),
                    3 => Err(CoreError::Timeout),
                    _ => Err(CoreError::Busy),
                }
            );
            assert!(h.get_card(id).unwrap().is_none());
            let mut read = h.0.store.read(&ctx).await.unwrap();
            assert!(
                read.cli_requests(Some(KEY), &h.0.cipher)
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                read.cli_command_receipt(&request).await.unwrap(),
                if stage == 0 {
                    CommandReceipt::Denied
                } else {
                    CommandReceipt::Missing
                }
            );
        }
    }
    isolated(run).await
}

#[tokio::test]
async fn trusted_team_entry_requires_matching_device_and_both_generations() {
    async fn run(db: Database) {
        let (hub, _, device, socket) = prepare(&db).await;
        let wrong = context(db.wid, Principal::Device("other".into())).await;
        recover_queue(&hub, Default::default()).await.unwrap();
        let own = hub.team_caller(&device, socket, KEY, None).unwrap();
        assert_eq!(
            hub.team_caller(&wrong, socket, KEY, None),
            Err(CoreError::Forbidden)
        );
        let f = hub.0.job.claim(&hub.0.store, &call()).await.unwrap();
        let operation = json!({"op":"start","id":"forged","deviceId":"d","args":{}});
        assert_eq!(
            hub.perform_device(&hub.0.job, &f, socket, &operation).await,
            Err(CoreError::Forbidden)
        );
        assert_eq!(
            hub.perform_device(&device, &f, Uuid::new_v4(), &operation)
                .await,
            Err(CoreError::Busy)
        );
        assert_eq!(
            hub.perform_device(&device, &f, socket, &operation).await,
            Err(CoreError::MissingService)
        );
        hub.links().unwrap().insert("d".into(), link(socket));
        assert_ne!(hub.team_caller(&device, socket, KEY, None).unwrap(), own);
        let native = json!(hub.review_session(KEY).unwrap().1);
        assert!(hub.team_caller(&device, socket, KEY, Some(&native)).is_err());
        {
            let mut links = hub.links().unwrap();
            let l = links.get_mut("d").unwrap();
            let mut s = session();
            s["liveIn"] = json!("desktop");
            l.observe(KEY, &s);
            l.sessions.insert(KEY.into(), s);
        }
        assert!(hub.team_caller(&device, socket, KEY, None).is_err());
        assert!(hub.team_caller(&device, socket, KEY, Some(&native)).is_err());
        let current = json!(hub.review_session(KEY).unwrap().1);
        assert!(hub.team_caller(&device, socket, KEY, Some(&current)).is_ok());
        assert!(hub.team_caller(&wrong, socket, KEY, Some(&current)).is_err());
        assert!(hub.nex_stamp(KEY, socket).is_none());
        hub.links()
            .unwrap()
            .insert("d".into(), link(Uuid::new_v4()));
        assert_eq!(
            hub.team_caller(&device, socket, KEY, None),
            Err(CoreError::Busy)
        );
        assert!(hub.team_caller(&device, socket, KEY, Some(&current)).is_err());
    }
    isolated(run).await;
}

#[tokio::test]
async fn cancelled_confirmation_releases_decision_before_waiting_for_card() {
    async fn run(db: Database) {
        let (h, _, device, socket) = prepare(&db).await;
        let mut events = h.0.events.subscribe();
        let live = h.lookup(&device, KEY, socket).await.unwrap().unwrap();
        let payload = frame();
        let request = Request::parse("d", &payload).unwrap();
        let (receipt, digest) = request.receipt();
        let preview = Preview {
            id: "opaque".into(),
            version: 3,
            snapshot: None,
            summary: "Confirm".into(),
            detail: "fixture".into(),
        };
        let input = Confirmation {
            tool: "nexbot:secret:confirm",
            receipt: &receipt,
            digest,
            command: request.command,
            preview: &preview,
        };
        let c = call();
        let mut prompt = Box::pin(h.confirm(&device, &live, input, &c));
        let event =
            tokio::select! {r=events.recv()=>r.unwrap(),result=&mut prompt=>panic!("{result:?}")};
        let id = event["requests"][0]["id"].as_str().unwrap();
        let waiter = h.get_card(id).unwrap().unwrap();
        let tx = h.write(&h.0.job, &call()).await.unwrap();
        let mut pin = db.admin.begin().await.unwrap();
        sqlx::query("SELECT FROM app.cli_agent_requests WHERE id=$1 FOR UPDATE")
            .bind(id)
            .fetch_one(&mut *pin)
            .await
            .unwrap();
        c.cancel.cancel();
        let answer = async {
            tokio::time::timeout(Duration::from_secs(1),async {
                while !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock')").fetch_one(&db.admin).await.unwrap(){
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }).await.unwrap();
            pin.commit().await.unwrap();
            tokio::time::timeout(
                Duration::from_millis(400),
                h.commit_choice(tx, &waiter, true),
            )
            .await
            .expect("click cannot block on the cancellation holding decision")
        };
        let (closed, clicked) = tokio::join!(prompt, answer);
        assert_eq!(clicked, Err(CoreError::Conflict));
        assert_eq!(closed, Err(CoreError::Busy));
        assert!(h.get_card(id).unwrap().is_none());
        assert!(
            h.0.store
                .read(&device)
                .await
                .unwrap()
                .cli_requests(Some(KEY), &h.0.cipher)
                .await
                .unwrap()
                .is_empty()
        );
    }
    isolated(run).await;
}
