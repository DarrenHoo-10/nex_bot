//! Real D24 dispatcher, acceptance, denial and D26 storage. The external
//! session and document owners are synthetic and never contact a device.
use super::*;
use crate::domains::cli_environment::{self as environment, dcp, stats};
use core_domain::domains::cli_environment::{
    Operation, Pending,
    calls::{Confirmation, GroupScope, Live, LiveSessions},
    sessions::{self, Branch, Executor, Link, Parent, Sessions},
};
use core_store::postgres::{PgStore, fixture::Database};
use std::sync::{Mutex, atomic::AtomicUsize};

enum Decision {
    Allow,
    Deny,
    EditPage,
    AddPage,
    Reconnect,
    Timeout,
}
struct Device {
    wid: Uuid,
    socket: Uuid,
    generation: AtomicUsize,
    memory: Memory,
    store: PgStore,
    cards: AtomicUsize,
    decision: Mutex<Option<Decision>>,
}
impl Device {
    fn decide(&self, action: Decision) {
        assert!(self.decision.lock().unwrap().replace(action).is_none());
    }
    fn app(self: &Arc<Self>, store: PgStore) -> AppState {
        let state =
            command_tests::app(self.wid, store, &self.memory).with_service(environment::Services {
                executor: self.clone(),
                sessions: self.clone(),
                flows: Default::default(),
                stats: None,
                identity: self.clone(),
                audit: self.clone(),
            });
        let mut router = dcp::Router::new(self.clone(), HashMap::new());
        register_commands(&state, &mut router).unwrap();
        assert_eq!(
            register_commands(&state, &mut router),
            Err(CoreError::Conflict)
        );
        state.with_service(router)
    }

    async fn send(&self, state: &AppState, ctx: &WorkspaceContext, frame: &Value) -> Value {
        let reply = dcp::receive(
            dcp::Incoming {
                state,
                ctx,
                fence: None,
                call: &call(),
                device: "device",
                socket: self.socket,
            },
            frame,
        )
        .await
        .unwrap();
        assert_eq!(reply["type"], "cli.kb.result");
        assert_eq!(reply["callId"], frame["callId"]);
        reply
    }
}

impl LiveSessions for Device {
    fn is_current(&self, key: &str, socket: Uuid, generation: Uuid) -> bool {
        key == "device:pi:s"
            && socket == self.socket
            && generation == Uuid::from_u128(self.generation.load(Ordering::SeqCst) as u128)
    }

    fn lookup<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        key: &'a str,
        socket: Uuid,
    ) -> Pending<'a, Option<Live>> {
        Box::pin(async move {
            assert_eq!((ctx.wid(), socket), (self.wid, self.socket));
            Ok(Some(Live {
                group: if key.ends_with(":external") {
                    GroupScope::External
                } else {
                    GroupScope::Personal
                },
                key: key.into(),
                socket,
                generation: Uuid::from_u128(self.generation.load(Ordering::SeqCst) as u128),
                stopped: false,
                live_in: "background".into(),
                via: "rpc".into(),
                started_or_continued: true,
                project: None,
            }))
        })
    }
    fn confirm<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        live: &'a Live,
        card: Confirmation<'a>,
        c: &'a Call,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            assert_eq!(live.key, "device:pi:s");
            assert_eq!(card.tool, "nexbot:kb:confirm");
            assert_eq!(card.command, calls::Command::Kb(calls::Kb::Delete));
            assert!(!card.receipt.is_empty());
            assert!(card.preview.summary.starts_with("删除知识库"));
            assert!(!card.preview.detail.contains("合成正文"));
            self.cards.fetch_add(1, Ordering::SeqCst);
            let decision = self
                .decision
                .lock()
                .unwrap()
                .take()
                .expect("unexpected approval");
            match decision {
                Decision::Deny => {
                    // D25 persists refusal with the human decision. D24's
                    // subsequent denial handling must also be idempotent.
                    let fence = ctx.claim(&self.store, c).await?;
                    let mut tx = self.store.write(ctx, &fence).await?;
                    tx.cli_record_denial(card.receipt, card.digest).await?;
                    tx.commit().await?;
                    return Ok(false);
                }
                Decision::Timeout => return Err(CoreError::Timeout),
                Decision::Reconnect => {
                    self.generation.fetch_add(1, Ordering::SeqCst);
                }
                Decision::EditPage => {
                    assert!(card.preview.snapshot.is_none());
                    let mut docs = self.memory.0.lock().unwrap();
                    let (_, page) = docs
                        .iter_mut()
                        .find(|(_, p)| p.id == card.preview.id)
                        .unwrap();
                    assert_eq!(page.version, card.preview.version);
                    page.version += 1;
                }
                Decision::AddPage => {
                    assert!(
                        card.preview
                            .snapshot
                            .as_ref()
                            .unwrap()
                            .contains("pageIdsHash")
                    );
                    self.memory.0.lock().unwrap().push((
                        card.preview.id.clone(),
                        Page {
                            id: "added".into(),
                            slug: "added".into(),
                            title: "新增页".into(),
                            content: "合成正文".into(),
                            version: 1,
                            ..Default::default()
                        },
                    ));
                }
                Decision::Allow => {}
            }
            Ok(true)
        })
    }
}

// A KB command needs only the current link. Fail if the dispatcher
// accidentally issues any other device operation or unrelated side effect.
impl Executor for Device {
    fn link(&self, wid: Uuid, device: &str) -> Option<Link> {
        (wid == self.wid && device == "device").then_some(Link {
            socket: self.socket,
            features: vec![],
            syncing: false,
        })
    }
    fn op<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: Uuid,
        _: Uuid,
        _: Operation<'a>,
        _: &'a Call,
    ) -> Pending<'a, Value> {
        unreachable!()
    }
    fn receipt<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: Uuid,
        _: Uuid,
        _: &'a Call,
    ) -> Pending<'a, sessions::ReceiptStatus> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn publish(&self, _: Uuid, _: &str, _: Value) {
        unreachable!()
    }
    fn capability(&self, _: Uuid, _: &str, _: Uuid, _: Value) {
        unreachable!()
    }
}
impl Sessions<PgRead, PgWrite> for Device {
    fn referenced<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, bool> {
        unreachable!()
    }
    fn cwd<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Option<String>> {
        unreachable!()
    }
    fn parent<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, Parent> {
        unreachable!()
    }
    fn branch<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: Parent,
        _: Branch<'a>,
        _: String,
    ) -> Pending<'a, Value> {
        unreachable!()
    }
    fn apply<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: sessions::SwitchRequest<'a>,
        _: &'a Call,
    ) -> Pending<'a, sessions::Switched> {
        unreachable!()
    }
    fn materialize<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: sessions::TerminalRequest<'a>,
        _: &'a Call,
    ) -> Pending<'a, Value> {
        unreachable!()
    }
}
impl stats::Identity for Device {
    fn owner<'a>(
        &'a self,
        _: &'a PgStore,
        _: &'a WorkspaceContext,
        _: &'a Call,
    ) -> Pending<'a, Option<stats::Owner>> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
}
impl environment::Audit for Device {
    fn record<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'static str,
        _: &'static str,
        _: &'a str,
        _: Value,
    ) -> Pending<'a, ()> {
        unreachable!()
    }
}

async fn setup(db: &Database) -> (Arc<Device>, AppState, WorkspaceContext) {
    let store = db.store().await;
    let ctx = trusted(db.wid, "CLI", "/kb").await;
    let socket = Uuid::new_v4();
    let fence = ctx.claim(&store, &call()).await.unwrap();
    db.seed(&store,&ctx,&fence,&format!(
        "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
        INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
        VALUES(app.current_wid(),'device','w','local-owner','laptop','windows','1','bound','{{}}',1,1,'{socket}')"
    )).await;
    let device = Arc::new(Device {
        wid: db.wid,
        socket,
        store: store.clone(),
        memory: Memory::default(),
        generation: AtomicUsize::new(1),
        cards: Default::default(),
        decision: Default::default(),
    });
    let state = device.app(store);
    (device, state, ctx)
}

async fn counts(db: &Database) -> (i64, i64, i64, i64) {
    sqlx::query_as(
        "SELECT
        (SELECT count(*) FROM app.inbound_receipt WHERE wid=$1 AND source='cli.environment'),
        (SELECT count(*) FROM app.library_command_receipts WHERE wid=$1),
        (SELECT count(*) FROM app.cli_command_denials WHERE wid=$1),
        (SELECT count(*) FROM app.kb_books WHERE wid=$1 AND status='active')",
    )
    .bind(db.wid)
    .fetch_one(&db.admin)
    .await
    .unwrap()
}

fn frame(command: &str, request: &str, args: Value) -> Value {
    json!({"type":"cli.kb.call","callId":request,"requestId":request,"ref":"pi:s","command":command,"args":args})
}
fn book() -> Value {
    frame(
        "create-book",
        "book",
        json!({"title":"示例","slug":"demo","body":"合成正文"}),
    )
}

#[tokio::test]
async fn dcp_atomic_acceptance_rollback_concurrent_retry_and_replay() {
    isolated(|db| async move {
        let (device, state, ctx) = setup(&db).await;
        let request = book();
        device.memory.3.store(true, Ordering::SeqCst);
        let failure = device.send(&state, &ctx, &request).await;
        assert_eq!(failure["ok"], false);
        assert_eq!(counts(&db).await, (0, 0, 0, 0));
        let mut retry = request.clone();
        retry["callId"] = json!("retry");
        // Independent routers share the active Core lease, but not D24's
        // in-process deduplication. PostgreSQL must resolve the race.
        let second = device.app(device.store.clone());
        let (a, b) = tokio::join!(
            device.send(&state, &ctx, &request),
            device.send(&second, &ctx, &retry)
        );
        assert_eq!(a["ok"], true, "{a}");
        assert_eq!(b["ok"], true, "{b}");
        assert_eq!(a["data"], b["data"]);
        assert_eq!(counts(&db).await, (1, 1, 0, 1));
        assert_eq!(device.memory.0.lock().unwrap().len(), 1);
        let shadow = device.app(db.shadow_store().await);
        let replay = device.send(&shadow, &ctx, &request).await;
        assert_eq!(replay, a);
        retry["args"]["title"] = json!("不同");
        assert_eq!(
            device.send(&shadow, &ctx, &retry).await["error"],
            "请求编号已用于不同内容"
        );
        device.memory.0.lock().unwrap()[0].1.access_level = "revoked".into();
        let revoked = device.send(&shadow, &ctx, &request).await;
        assert_eq!(revoked["ok"], false);
        assert!(revoked.get("data").is_none());
        assert_eq!(counts(&db).await, (1, 1, 0, 1));
    })
    .await;
}

#[tokio::test]
async fn dcp_reads_use_shadow_and_reject_untrusted_scope() {
    isolated(|db| async move {
        let (device, state, ctx) = setup(&db).await;
        assert_eq!(device.send(&state, &ctx, &book()).await["ok"], true);
        let shadow = device.app(db.shadow_store().await);
        assert!(ctx.claim(shadow.store().unwrap(), &call()).await.is_err());
        for command in ["list", "toc", "links", "search", "read"] {
            let req = frame(command, command, json!({"book":"demo","query":"合成"}));
            let result = device.send(&shadow, &ctx, &req).await;
            assert_eq!(result["ok"], true, "{result}");
            assert!(result["data"].is_object());
        }
        let mut shared = frame("read", "shared", json!({"book":"demo"}));
        shared["ref"] = json!("pi:external");
        let denied = device.send(&shadow, &ctx, &shared).await;
        assert_eq!(denied["ok"], false);
        assert!(denied.get("data").is_none());
        let spoof = frame("delete", "spoof", json!({"book":"demo","approved":true}));
        assert_eq!(device.send(&state, &ctx, &spoof).await["ok"], false);
        assert_eq!(device.cards.load(Ordering::SeqCst), 0);
        assert_eq!(counts(&db).await, (1, 1, 0, 1));
    })
    .await;
}

#[tokio::test]
async fn dcp_card_refusal_timeout_generation_and_page_recheck() {
    isolated(|db| async move {
        let (device, state, ctx) = setup(&db).await;
        assert_eq!(device.send(&state, &ctx, &book()).await["ok"], true);
        let create = frame(
            "create",
            "page",
            json!({"book":"demo","slug":"extra","title":"副页","body":"合成正文"}),
        );
        assert_eq!(device.send(&state, &ctx, &create).await["ok"], true);
        let update = frame(
            "update",
            "edit",
            json!({"book":"demo","page":"extra",
            "body":"合成正文修改","expectedVersion":1}),
        );
        let edited = device.send(&state, &ctx, &update).await;
        assert_eq!(edited["data"]["page"]["version"], 2, "{edited}");
        assert_eq!(device.send(&state, &ctx, &update).await, edited);
        let args = json!({"book":"demo","page":"extra"});
        let deny = frame("delete", "denied", args.clone());
        device.decide(Decision::Deny);
        for _ in 0..2 {
            let reply = device.send(&state, &ctx, &deny).await;
            assert_eq!(reply["ok"], false);
            assert_eq!(reply["error"], calls::ApprovalError::Denied.message());
        }
        assert_eq!(device.cards.load(Ordering::SeqCst), 1);
        let del = frame("delete", "remove", args);
        for decision in [Decision::Timeout, Decision::Reconnect, Decision::EditPage] {
            device.decide(decision);
            let reply = device.send(&state, &ctx, &del).await;
            assert_eq!(reply["ok"], false, "{reply}");
            assert_eq!(counts(&db).await, (3, 3, 1, 1));
            assert_eq!(device.memory.0.lock().unwrap().len(), 2);
        }
        device.decide(Decision::Allow);
        let reply = device.send(&state, &ctx, &del).await;
        assert_eq!(reply["data"]["deleted"], true, "{reply}");
        assert_eq!(device.memory.0.lock().unwrap().len(), 1);
        // D24 acknowledges a committed deletion without reopening the
        // target, issuing another approval or disclosing the old payload.
        let replay = device.send(&state, &ctx, &del).await;
        assert_eq!(replay["ok"], true, "{replay}");
        assert_eq!(replay["text"], "已完成");
        assert!(replay.get("data").is_none());
        assert_eq!(device.memory.0.lock().unwrap().len(), 1);
        assert_eq!(device.cards.load(Ordering::SeqCst), 5);
        assert_eq!(counts(&db).await, (4, 4, 1, 1));
    })
    .await;
}

#[tokio::test]
async fn dcp_book_snapshot_and_trusted_job() {
    isolated(|db| async move {
        let (device, state, ctx) = setup(&db).await;
        let job = trusted(db.wid, "JOB", "/recovery").await;
        let result = device.send(&state, &job, &book()).await;
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(device.send(&state, &ctx, &book()).await, result);
        let del = frame("delete", "whole", json!({"book":"demo"}));
        device.decide(Decision::AddPage);
        let stale = device.send(&state, &job, &del).await;
        assert_eq!(stale["ok"], false);
        assert!(string(&stale["error"]).contains("页面清单"), "{stale}");
        assert_eq!(counts(&db).await, (1, 1, 0, 1));
        device.decide(Decision::Allow);
        let removed = device.send(&state, &job, &del).await;
        assert_eq!(removed["data"]["deleted"], true, "{removed}");
        assert_eq!(removed["data"]["count"], 2);
        assert_eq!(counts(&db).await, (2, 2, 0, 0));
        assert_eq!(device.cards.load(Ordering::SeqCst), 2);
    })
    .await;
}

#[tokio::test]
async fn replay_delete_after_lost_response() {
    isolated(|db| async move {
        let (device, state, ctx) = setup(&db).await;
        assert_eq!(device.send(&state, &ctx, &book()).await["ok"], true);
        let del = frame("delete", "deleted-once", json!({"book":"demo"}));
        device.decide(Decision::Allow);
        let first = device.send(&state, &ctx, &del).await;
        assert_eq!(first["data"]["deleted"], true);
        let mut repeat = del.clone();
        repeat["callId"] = json!("second-call");
        let again = device
            .send(&device.app(device.store.clone()), &ctx, &repeat)
            .await;
        assert_eq!(again["ok"], true);
        assert_eq!(again["text"], "已完成");
        assert!(again.get("data").is_none());
        assert_eq!(device.cards.load(Ordering::SeqCst), 1);
        assert_eq!(counts(&db).await, (2, 2, 0, 0));
    })
    .await;
}

#[tokio::test]
async fn generation_changed_during_approved_write_queue() {
    isolated(|db|async move{
        let (device,state,ctx)=setup(&db).await;
        assert_eq!(device.send(&state,&ctx,&book()).await["ok"],true);
        let del=frame("delete","blocked-approved",json!({"book":"demo"}));
        device.decide(Decision::Allow);
        let fence=ctx.claim(&device.store,&call()).await.unwrap();
        let mut blocker=device.store.write(&ctx,&fence).await.unwrap();
        blocker.lock_workflow().await.unwrap();
        let change=async {
            let mut seen=false;
            for _ in 0..120{
                let waiting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM pg_locks WHERE database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND locktype='advisory' AND NOT granted)").fetch_one(&db.admin).await.unwrap();
                if waiting && device.cards.load(Ordering::SeqCst)==1 {seen=true;break}
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            assert!(seen,"did not observe a queued approved request");
            device.generation.fetch_add(1,Ordering::SeqCst);
            blocker.commit().await.unwrap();
        };
        let (answer,_)=tokio::join!(device.send(&state,&ctx,&del),change);
        assert_eq!(answer["ok"],false);
        let state=counts(&db).await;
        assert_eq!(state,(1,1,0,1));
    }).await;
}
