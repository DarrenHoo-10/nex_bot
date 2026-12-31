//! Real PostgreSQL integration tests covering all 8 `cli.*` broker actions,
//! caller ownership boundaries, and `ConfirmedCliSender::cli_send_confirmed`
//! outcomes (`Ok`, `UnknownEffect`, definite pre-send error).
use super::*;
use crate::domains::{cli_sessions::Hub, teams::BotTeams};
use axum::extract::ws::Message;
use core_domain::{
    CoreError, Result,
    access::WorkspaceContext,
    domains::{
        cli_sessions::{CliAgentsCapability, ExtensionReply},
        groups,
        runtime::{Dispatch, Operation},
        sync_push::Pending,
        teams::{BotInputs, InputRef, shots},
    },
    legacy_crypto::WorkspaceCipher,
    legacy_digest::{canonical, hash},
    ports::Call,
};
use core_store::{
    Store, WriteTx,
    domains::runtime::bridge::{ToolBindings, ToolContext, ToolGate, Workspace},
    postgres::{
        PgStore, PgWrite,
        fixture::{Database, call, isolated},
    },
};
use core_wire::runner::v1::ToolOutcome;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};
use uuid::Uuid;

struct DummyExt;
impl crate::domains::cli_sessions::Extensions for DummyExt {
    fn wake<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn handle<'a>(&'a self, _: &'a str, _: Uuid, _: Value) -> Pending<'a, ExtensionReply> {
        Box::pin(async { Err(CoreError::NotFound) })
    }
    fn write_result<'a>(&'a self, _: &'a str, _: Uuid, _: Value) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

struct TestBotInputs(core_store::domains::runtime::bridge::Bridge<Workspace>);
impl BotInputs<PgWrite> for TestBotInputs {
    fn groups(&self) -> &(dyn groups::Runtime<PgWrite> + 'static) {
        &self.0
    }
    fn approval<'a>(&'a self, _: &'a mut PgWrite, _: &'a Value) -> InputRef<'a> {
        Box::pin(async { Ok("approval-msg".into()) })
    }
    fn notice<'a>(&'a self, _: &'a mut PgWrite, _: &'a Value) -> InputRef<'a> {
        Box::pin(async { Ok("notice-msg".into()) })
    }
    fn group_card<'a>(&'a self, _: &'a mut PgWrite, _: &'a Value) -> InputRef<'a> {
        Box::pin(async { Ok("group-card-msg".into()) })
    }
    fn save_shot<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a shots::Image,
    ) -> InputRef<'a> {
        Box::pin(async { Ok("shot-1".into()) })
    }
    fn answer<'a>(&'a self, _: &'a mut PgWrite, _: &'a Value) -> InputRef<'a> {
        Box::pin(async { Ok("answer-1".into()) })
    }
    fn result<'a>(&'a self, _: &'a mut PgWrite, _: &'a Value) -> InputRef<'a> {
        Box::pin(async { Ok("result-1".into()) })
    }
}

#[derive(Default)]
struct Barrier {
    entered: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}
impl Barrier {
    async fn stop(&self) {
        self.entered.notify_one();
        self.resume.notified().await;
    }
    async fn wait(&self) {
        tokio::time::timeout(std::time::Duration::from_secs(5), self.entered.notified())
            .await
            .expect("send barrier");
    }
}

enum SendBehavior {
    DelayedFlush(Arc<Barrier>, Arc<tokio::sync::Notify>),
    BeforeRejection(Arc<Barrier>),
    ConfirmReply(Value),
    Unknown,
    PreSendError(CoreError),
}

struct MockCliSender {
    store: PgStore,
    job: WorkspaceContext,
    cipher: Arc<WorkspaceCipher>,
    hub: Hub,
    sent_frames: Mutex<Vec<(String, Uuid, Value)>>,
    behaviors: Mutex<VecDeque<SendBehavior>>,
}

impl MockCliSender {
    fn new(
        store: PgStore,
        job: WorkspaceContext,
        cipher: Arc<WorkspaceCipher>,
        hub: Hub,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            job,
            cipher,
            hub,
            sent_frames: Mutex::new(Vec::new()),
            behaviors: Mutex::new(VecDeque::new()),
        })
    }
    fn push(&self, b: SendBehavior) {
        self.behaviors.lock().unwrap().push_back(b);
    }
    fn frames(&self) -> Vec<(String, Uuid, Value)> {
        self.sent_frames.lock().unwrap().clone()
    }
}

impl ConfirmedCliSender for MockCliSender {
    fn cli_send_confirmed<'a>(
        &'a self,
        id: &'a str,
        socket: Uuid,
        frame: Message,
    ) -> Pending<'a, ()> {
        let device = id.to_owned();
        Box::pin(async move {
            let text = match frame {
                Message::Text(t) => t.to_string(),
                _ => return Err(CoreError::Invalid),
            };
            let v: Value = serde_json::from_str(&text).map_err(|_| CoreError::Invalid)?;
            self.sent_frames
                .lock()
                .unwrap()
                .push((device.clone(), socket, v.clone()));
            let behavior = self
                .behaviors
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(SendBehavior::PreSendError(CoreError::Busy));
            match behavior {
                SendBehavior::ConfirmReply(mut reply) => {
                    reply["opId"] = v["opId"].clone();
                    let fence = self.job.claim(&self.store, &call()).await?;
                    let mut tx = self.store.write(&self.job, &fence).await?;
                    tx.cli_reply(&device, &reply, &self.cipher).await?;
                    tx.commit().await?;
                    self.hub.notify_receipts();
                    Ok(())
                }
                SendBehavior::DelayedFlush(barrier, flushed) => {
                    barrier.stop().await;
                    flushed.notify_one();
                    Ok(())
                }
                SendBehavior::BeforeRejection(barrier) => {
                    barrier.stop().await;
                    Err(CoreError::Busy)
                }
                SendBehavior::Unknown => Err(CoreError::UnknownEffect),
                SendBehavior::PreSendError(e) => Err(e),
            }
        })
    }
}

mod bridge;
mod recover_images;
mod stock;
use std::sync::atomic::Ordering;
use stock::{Endpoints, StockFixture};

struct Harness {
    stock: Arc<StockFixture>,
    _endpoints: Option<Endpoints>,
    db: Database,
    store: PgStore,
    job: WorkspaceContext,
    cipher: Arc<WorkspaceCipher>,
    workspace: Arc<Workspace>,
    registry: Arc<Registry>,
    cli: Arc<Services>,
    hub: Hub,
    sender: Arc<MockCliSender>,
    socket: Uuid,
}

impl Harness {
    async fn new(db: Database) -> Self {
        let store = db.store().await;
        let wid = db.wid;
        Self::with_store(db, store, wid).await
    }
    async fn with_store(db: Database, store: PgStore, wid: Uuid) -> Self {
        let auth = Arc::new(WorkspaceAuth {
            store: store.clone(),
            wid,
            epoch: 1,
            incoming: Key::new(&[1; 32]).unwrap(),
            outgoing: Key::new(&[2; 32]).unwrap(),
            endpoint: EdgeEndpoint::Loopback(SocketAddr::from(([127, 0, 0, 1], 1))),
        });
        let job = crate::compose::job_context(&auth).await.unwrap();
        let fence = job.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &job,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
             INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
             INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
             INSERT INTO app.user_sessions VALUES(app.current_wid(),'owner-sess','personal','local-owner','native-v1',9999999999999,NULL,1)",
        )
        .await;
        let cipher = Arc::new(WorkspaceCipher::from_root(&[9; 32], None).unwrap());
        let vault =
            Arc::new(core_domain::domains::vault::VaultKey::from_root(&[5; 32], None).unwrap());
        let registry = Arc::new(Registry::new().unwrap());
        let workspace_arc = Arc::new(Workspace {
            bots: Arc::new(
                crate::compose::adapters::Links::new(
                    auth,
                    "http://127.0.0.1:1".into(),
                    cipher.clone(),
                    store.clone(),
                )
                .unwrap(),
            ),
            tools: registry.clone(),
            origin: "http://127.0.0.1:8799".into(),
            devices: Default::default(),
            public_core: "core-pub".into(),
            workspace_core: "core-ws".into(),
            cipher: cipher.clone(),
            vault,
            zone: "Asia/Shanghai".into(),
            allowed_private_model_hosts: vec![],
        });
        let bots = Arc::new(BotTeams(Box::new(TestBotInputs(workspace_arc.bridge()))));
        let hub = Hub::with_teams(
            store.clone(),
            job.clone(),
            cipher.clone(),
            Arc::new(DummyExt),
            bots.clone(),
        )
        .unwrap();
        let sender = MockCliSender::new(store.clone(), job.clone(), cipher.clone(), hub.clone());
        let stock = Arc::new(StockFixture::default());
        let endpoints = if wid != db.wid {
            Some(
                stock
                    .listen(store.clone(), wid, workspace_arc.clone())
                    .await,
            )
        } else {
            None
        };
        let cli = Arc::new(Services {
            finance: endpoints.as_ref().map(|e| Arc::downgrade(&e.finance)),
            store: store.clone(),
            job: job.clone(),
            workspace: workspace_arc.clone(),
            cipher: cipher.clone(),
            hub: hub.clone(),
            bots,
            cli_sender: sender.clone(),
            files: Arc::new(crate::domains::attachments::tests::fixture_files(
                job.clone(),
            )),
        });
        assert!(registry.cli.set(Arc::downgrade(&cli)).is_ok());
        let socket = Uuid::new_v4();
        db.seed(
            &store,
            &job,
            &fence,
            &format!(
                "INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
                 VALUES
                   (app.current_wid(),'dev-1','personal','local-owner','Mac Studio','macos','1','bound','[]',1,1,'{socket}'),
                   (app.current_wid(),'dev-2','personal','local-owner','Offline PC','windows','1','bound','[]',2,1,NULL)"
            ),
        )
        .await;
        let mut tx = store.write(&job, &fence).await.unwrap();
        tx.cli_link("dev-1", socket).await.unwrap();
        tx.commit().await.unwrap();
        Self {
            stock,
            _endpoints: endpoints,
            db,
            store,
            job,
            cipher,
            workspace: workspace_arc,
            cli,
            registry,
            hub,
            sender,
            socket,
        }
    }

    async fn seed(&self, sql: &str) {
        let fence = self.job.claim(&self.store, &call()).await.unwrap();
        self.db.seed(&self.store, &self.job, &fence, sql).await;
    }

    async fn seed_bot(&self, bot: &str, name: &str, main_conv: &str) {
        self.seed(&format!(
            "INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,name,instructions,status,version,created_at)
             VALUES(app.current_wid(),'{bot}','personal','local-owner','{name}','inst','active',1,1);
             INSERT INTO app.bot_policies(wid,bot_id,workspace_id,owner_user_id,policy_json,version,approval_mode)
             VALUES(app.current_wid(),'{bot}','personal','local-owner','{{\"inheritDefaults\":true}}',1,'ask');
             INSERT INTO app.conversations(wid,id,workspace_id,owner_user_id,bot_id,title,status,created_at)
             VALUES(app.current_wid(),'{main_conv}','personal','local-owner','{bot}','Main','open',1);
             INSERT INTO app.assistant_conversations(wid,bot_id,conversation_id)
             VALUES(app.current_wid(),'{bot}','{main_conv}');"
        ))
        .await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn seed_task_and_call(
        &self,
        bot: &str,
        conv: &str,
        task: &str,
        session: &str,
        call_id: &str,
        action: &str,
        args: &Value,
        origin: Option<&str>,
    ) -> Operation {
        let target = args["deviceId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                args["key"]
                    .as_str()
                    .and_then(|k| k.split_once(':').map(|(d, _)| d))
            })
            .unwrap_or(action);
        let run_id = format!("run-{task}");
        let rt_id = format!("rt-{task}");
        let args_str = canonical(args);
        let env = canonical(&json!({
            "version": 1,
            "callId": call_id,
            "botId": bot,
            "taskId": task,
            "capability": action,
            "targetId": target,
            "arguments": args,
        }));
        let digest = hash(&env);
        let link_sql = match origin {
            Some(orig) => format!(
                "INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key)
                 VALUES(app.current_wid(),'{task}','{bot}','{orig}','src:{task}') ON CONFLICT DO NOTHING;"
            ),
            None => String::new(),
        };
        let esc = |s: &str| s.replace('\'', "''");
        self.seed(&format!(
            "INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,version,workspace_id,initiated_by_session_id,authorized_session_id,objective)
             VALUES(app.current_wid(),'{task}','{bot}','local-owner','{conv}','running',1,1,9999999999999,1,'personal','{session}','{session}','demo objective')
             ON CONFLICT(wid,id) DO NOTHING;
             INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
             VALUES(app.current_wid(),'{rt_id}','personal','local-owner','{conv}','{bot}','storage-{task}','1','1','active',1)
             ON CONFLICT(wid,id) DO NOTHING;
             INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
             VALUES(app.current_wid(),'{run_id}','{task}','personal','local-owner','{conv}','{bot}','{rt_id}',1,'worker','conn',1,'model','active',1)
             ON CONFLICT(wid,id) DO NOTHING;
             INSERT INTO app.run_lease(wid,conversation_id,run_id,generation,task_id,runtime_id,owner_epoch,checkpoint_id,through,deadline_ms,created_ms)
             VALUES(app.current_wid(),'{conv}','{run_id}',1,'{task}','{rt_id}',1,'{run_id}',0,9999999999999,1) ON CONFLICT DO NOTHING;
             {link_sql}
             INSERT INTO app.tool_calls(wid,id,task_id,run_id,delivery_run,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,authorization_snapshot_json,created_at)
             VALUES(app.current_wid(),'{call_id}','{task}','{run_id}','{run_id}','personal','local-owner','{conv}','{bot}','{rt_id}','entry-{call_id}','prov-{call_id}','{action}','1','device','{}','{}','{}','{digest}','executing','{{\"policyVersion\":1}}',1);",
            esc(target),
            esc(&args_str),
            esc(&env),
        ))
        .await;
        Operation {
            call_id: call_id.to_owned(),
            task: task.to_owned(),
            action: action.to_owned(),
            args: args.as_object().cloned().unwrap_or_default(),
            hash: digest,
            target: target.to_owned(),
            version: 1,
        }
    }

    async fn seed_sessions(&self, upserts: Value, turns: HashMap<String, i64>) {
        let fence = self.job.claim(&self.store, &call()).await.unwrap();
        let mut tx = self.store.write(&self.job, &fence).await.unwrap();
        tx.cli_directory(
            "dev-1",
            &json!({"full": true, "seq": 1, "upserts": upserts, "removes": []}),
        )
        .await
        .unwrap();
        for (key, turn) in &turns {
            tx.cli_accept_end(key, &json!({"turn":turn,"endedAt":500,"reason":"end"}))
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
        let cap = CliAgentsCapability::parse(&json!({
            "version": 1,
            "engines": ["claude", "codex", "pi"],
            "features": ["permissions", "permissionModes", "gitBranch", "team", "launchOptions"],
            "terminal": {"name": "herdr-core", "version": "1", "ready": true}
        }))
        .unwrap();
        let mut sessions = HashMap::new();
        for s in upserts.as_array().into_iter().flatten() {
            let key = format!(
                "dev-1:{}:{}",
                s["engine"].as_str().unwrap(),
                s["nativeId"].as_str().unwrap()
            );
            let mut v = s.clone();
            v["key"] = json!(key);
            v["deviceId"] = json!("dev-1");
            v["online"] = json!(true);
            sessions.insert(key, v);
        }
        self.hub
            .install_test_link("dev-1", self.socket, true, cap, sessions, turns);
    }

    #[allow(clippy::too_many_arguments)]
    async fn seed_group(
        &self,
        group: &str,
        lead: &str,
        member: &str,
        root: &str,
        msg: &str,
        delivery: &str,
        task: &str,
        bot: &str,
        conv: &str,
    ) {
        self.seed(&format!(
            "INSERT INTO app.native_groups(wid,id,name,lead_bot_id,rules,archived,version,read_seq,updated_at)
             VALUES(app.current_wid(),'{group}','Group {group}','{lead}','{{}}',0,1,0,1) ON CONFLICT DO NOTHING;
             INSERT INTO app.group_members(wid,group_id,bot_id,position,manager)
             VALUES(app.current_wid(),'{group}','{lead}',0,1),(app.current_wid(),'{group}','{member}',1,0) ON CONFLICT DO NOTHING;
             INSERT INTO app.group_roots(wid,id,used,stopped,session_id,fallback_used)
             VALUES(app.current_wid(),'{root}',1,0,'owner-sess',0) ON CONFLICT DO NOTHING;
             INSERT INTO app.group_messages(wid,id,group_id,root_id,sender_id,author,content,mentions,route,created_at,note,return_pending)
             VALUES(app.current_wid(),'{msg}','{group}','{root}',NULL,'owner','go','[]','explicit',1,'',0) ON CONFLICT DO NOTHING;
             INSERT INTO app.conversations(wid,id,workspace_id,owner_user_id,bot_id,title,status,created_at)
             VALUES(app.current_wid(),'{conv}','personal','local-owner','{bot}','GroupConv','open',1) ON CONFLICT DO NOTHING;
             INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,run_generation,created_at,deadline_at,version,workspace_id,initiated_by_session_id,authorized_session_id,objective)
             VALUES(app.current_wid(),'{task}','{bot}','local-owner','{conv}','running',1,1,9999999999999,1,'personal','owner-sess','owner-sess','group task') ON CONFLICT DO NOTHING;
             INSERT INTO app.group_task_origins(wid,task_id,group_id,root_id,execution)
             VALUES(app.current_wid(),'{task}','{group}','{root}',1) ON CONFLICT DO NOTHING;
             INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,task_id,attempt,detail,external_unread)
             VALUES(app.current_wid(),'{delivery}','{group}','{root}','{msg}','{bot}','reply','running','{task}',1,'',0) ON CONFLICT DO NOTHING;"
        ))
        .await;
    }

    async fn run_local(
        &self,
        bot: &str,
        conv: &str,
        session: &str,
        op: &Operation,
    ) -> Result<Value> {
        if op.action == "cli.list" {
            return super::list(self.cli.as_ref(), op, &call()).await;
        }
        let fence = self.job.claim(&self.store, &call()).await?;
        let mut tx = self.store.write(&self.job, &fence).await?;
        let caller = tx.tool_caller(&op.task).await?;
        let res = self
            .registry
            .local(
                &self.workspace,
                &mut tx,
                ToolContext {
                    operation: op,
                    source: caller.source,
                    public: caller.public,
                    channel: caller.channel,
                    bot: bot.to_owned(),
                    conversation: conv.to_owned(),
                    session: session.to_owned(),
                    private: true,
                },
            )
            .await?;
        tx.commit().await?;
        Ok(res.unwrap().result)
    }
}

#[tokio::test]
async fn cli_read_uses_only_the_scoped_page_and_strips_private_context() {
    use core_domain::domains::devices::Cli;
    isolated(|db|async move {
        let h=Harness::new(db).await;
        h.seed_bot("bot-a","Alpha","conv-a").await;
        h.seed_bot("bot-b","Beta","conv-b").await;
        h.seed_group("grp-a","bot-a","bot-b","root-a","msg-a","del-a","group-task","bot-a","group-conv").await;
        let key="dev-1:pi:team";
        h.seed_sessions(json!([
            {"engine":"pi","nativeId":"team","cwd":"/repo","configDir":"","state":"idle","title":"Team","lastActivityAt":500}
        ]),HashMap::new()).await;
        h.hub.offline("dev-1",h.socket);
        let fence=h.job.claim(&h.store,&call()).await.unwrap();
        let mut tx=h.store.write(&h.job,&fence).await.unwrap();
        tx.bind_group_session(key,"grp-a").await.unwrap();
        let history=json!({"epoch":1,"items":[
            {"id":"a","kind":"user","ts":1,"seq":1,"text":"<pasted_content id=\"one\"><nexbot-memory-context>private</nexbot-memory-context>question</pasted_content id=\"one\">"},
            {"id":"b","kind":"thinking","ts":2,"seq":2,"text":"private thought"},
            {"id":"c","kind":"assistant","ts":3,"seq":3,"text":"answer","metadata":"private"},
            {"id":"d","kind":"assistant","ts":4,"seq":4,"text":"after cursor"}
        ]});
        assert!(tx.cli_history(key,&history,&h.cipher).await.unwrap());
        tx.commit().await.unwrap();
        let args=json!({"action":"cli.read","key":key,"before":"d"});
        let owner=h.seed_task_and_call("bot-a","conv-a","private-task","owner-sess","denied","cli.read",&args,Some("owner")).await;
        let group=h.seed_task_and_call("bot-a","group-conv","group-task","owner-sess","allowed","cli.read",&args,None).await;
        assert_eq!(h.registry.rule("cli.read").unwrap().gate,ToolGate::Direct);
        let Dispatch::Delivered(denied)=h.registry.dispatch(&owner,&call()).await.unwrap() else {panic!()};
        assert_eq!(denied.outcome,ToolOutcome::Failed);
        assert!(!denied.result.to_string().contains("question"));
        let Dispatch::Delivered(page)=h.registry.dispatch(&group,&call()).await.unwrap() else {panic!()};
        assert_eq!(page.result,json!({"items":[{"id":"a","kind":"user","text":"question"},
            {"id":"c","kind":"assistant","text":"answer"}],"more":false}));
    }).await
}

async fn issued_stock_task(
    h: &Harness,
) -> (
    Operation,
    PgStore,
    WorkspaceContext,
    core_domain::access::WriteFence,
) {
    let primary = h.job.wid();
    // W does not project a native user session for Stock. An old local
    // grant by itself is insufficient until the authority confirms it.
    let original = h.cipher.encrypt("original-session").unwrap();
    let current = h.cipher.encrypt("current-binding").unwrap();
    h.seed(
        &format!("INSERT INTO app.personal_connectors(wid,id,workspace_id,owner_user_id,kind,name,url,transport,created_at)
         VALUES(app.current_wid(),'conn-f','personal','local-owner','stock-finance','Stock','https://fixture.invalid','http',1);
         INSERT INTO app.stock_finance_bindings(wid,instance_id,grant_id,connector_id,issuer,subject,lease,expires_at)
         VALUES(app.current_wid(),'inst-1','grant-1','conn-f','test','owner','{current}',9999999999999);
         INSERT INTO app.stock_finance_sessions(wid,session_id,instance_id,grant_id,lease,history_active)
         VALUES(app.current_wid(),'fin-sess','inst-1','grant-1','{original}',true);"),
    )
    .await;
    h.seed_bot("bot-fin", "Finance", "conv-fin").await;
    h.seed("INSERT INTO app.agent_roles VALUES(app.current_wid(),'personal','local-owner','finance_assistant','bot-fin')").await;
    let fin_op = h
        .seed_task_and_call(
            "bot-fin",
            "conv-fin",
            "task-fin",
            "fin-sess",
            "call-list-fin",
            "cli.list",
            &json!({"action":"cli.list"}),
            Some("owner"),
        )
        .await;
    let initial = h.registry.dispatch(&fin_op, &call()).await.unwrap();
    assert!(
        matches!(initial,Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed && r.result.get("sessions").is_none())
    );
    let edge = h.db.edge_store().await;
    let authority = core_store::test_support::workspace(h.db.wid, 1).0;
    let fence = authority.claim(&edge, &call()).await.unwrap();
    h.db.seed(&edge,&authority,&fence,"INSERT INTO control.users(wid,id,display_name,status,created_at)
         VALUES(app.current_wid(),'local-owner','owner','active',1);
         INSERT INTO control.workspaces(wid,id,core_id,owner_user_id,name,status,created_at)
         VALUES(app.current_wid(),'personal','co','local-owner','workspace','active',1);
         INSERT INTO control.memberships(wid,workspace_id,user_id,status,created_at)
         VALUES(app.current_wid(),'personal','local-owner','active',1);
         INSERT INTO control.external_identities(wid,id,user_id,protocol,issuer,subject,status,created_at)
         VALUES(app.current_wid(),'ext','local-owner','native-v1','test','owner','active',1);
         INSERT INTO control.identity_provider VALUES(app.current_wid(),1,'nex-user','test','issuer','ext',true,1);").await;
    assert!(
        h.stock
            .authority
            .set((edge.clone(), authority.clone(), primary))
            .is_ok()
    );
    let endpoint = &h._endpoints.as_ref().unwrap().finance;
    let check = || {
        endpoint
            .identity
            .active_delegation(primary, "fin-sess", "test", "owner")
    };
    h.stock.ordinary_ok.store(true, Ordering::SeqCst);
    assert!(check().await.is_err(), "generic ok cannot prove delegation");
    assert!(
        matches!(h.registry.dispatch(&fin_op,&call()).await.unwrap(), Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed)
    );
    h.stock.ordinary_ok.store(false, Ordering::SeqCst);

    let mut tx = edge.write(&authority, &fence).await.unwrap();
    tx.finance_begin("synthetic-code", "fin-sess")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = edge.write(&authority, &fence).await.unwrap();
    tx.finance_issue(
        "fin-sess",
        &hash("synthetic-session"),
        &json!({"issuer":"test","subject":"owner","expiresAt":9999999999999_i64}),
        primary,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert!(
        check().await.is_ok(),
        "D21 must recognize its own issued session"
    );
    (fin_op, edge, authority, fence)
}

// A distinct internal session is routing metadata, never a new login.
// Exercise the actual child operation, with the only signed grant at its root.
async fn internal_finance_job(db: Database) -> (Harness, Operation) {
    let primary: Uuid = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
    let store = db.other.clone();
    let h = Harness::with_store(db, store, primary).await;
    h.seed_sessions(json!([{"engine":"pi","nativeId":"priv","cwd":"/demo","configDir":"","title":"Private","state":"idle","lastActivityAt":500}]),HashMap::new()).await;
    let (root, _, _, _) = issued_stock_task(&h).await;
    assert!(
        matches!(h.registry.dispatch(&root,&call()).await.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Succeeded && r.result["total"]==1)
    );
    h.seed_task_and_call(
        "bot-fin",
        "conv-fin",
        "task-fin",
        "fin-sess",
        "make-job",
        "job.start",
        &json!({"action":"job.start","title":"label"}),
        Some("owner"),
    )
    .await;
    h.seed("INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'bot-fin','local-owner') ON CONFLICT DO NOTHING;
        INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,status) VALUES(app.current_wid(),'fin-job','bot-fin','local-owner','personal','open');
        INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,origin_task_id,title,brief_json,source_key,created_at)
          VALUES(app.current_wid(),'job-fin','bot-fin','fin-job','task-fin','label','{}','job-start:make-job',1)").await;
    let child = h
        .seed_task_and_call(
            "bot-fin",
            "fin-job",
            "task-job",
            "job-session",
            "job-list",
            "cli.list",
            &json!({"action":"cli.list"}),
            Some("job"),
        )
        .await;
    h.seed("UPDATE app.agent_task_links SET source_key='job:job-fin:1' WHERE task_id='task-job'")
        .await;
    let mut read = h.store.read(&h.job).await.unwrap();
    let caller = read.tool_caller(&child.task).await.unwrap();
    assert_eq!(
        caller.role,
        core_domain::domains::runtime::catalog::Origin::Job
    );
    assert_eq!(
        caller.source,
        core_domain::domains::runtime::source::Source::Finance
    );
    let facts = read.bot_finance(&child.task).await.unwrap().unwrap();
    assert!(facts.task == child.task && facts.session == "fin-sess");
    drop(read);
    (h, child)
}

#[tokio::test]
async fn cli_finance_internal_job_uses_the_original_signed_session_for_the_actual_child() {
    isolated(|db|async move{
        let (h,child)=internal_finance_job(db).await;
        let counts=h.stock.verified.each_ref().map(|n|n.load(Ordering::SeqCst));
        assert!(matches!(h.registry.dispatch(&child,&call()).await.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Succeeded && r.result["total"]==1),
            "D21 must verify the linked internal child with its original Stock delegation");
        for (i,n) in h.stock.verified.iter().enumerate(){
            assert_eq!(n.load(Ordering::SeqCst),counts[i]+2);
        }
    }).await;
}

#[tokio::test]
async fn cli_finance_job_rejects_other_credentials_and_multiple_roots() {
    isolated(|db|async move{
        let (h,child)=internal_finance_job(db).await;
        h.seed("INSERT INTO app.stock_finance_sessions(wid,session_id,instance_id,grant_id,lease,history_active)
            SELECT wid,'other-login',instance_id,grant_id,lease,true FROM app.stock_finance_sessions WHERE session_id='fin-sess'").await;
        for session in ["owner-sess","other-login","external-bot"] {
            h.seed(&format!("UPDATE app.tasks SET authorized_session_id='{session}' WHERE id='task-job'")).await;
            assert!(matches!(h.registry.dispatch(&child,&call()).await.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed && r.result.get("sessions").is_none()));
        }
        h.seed("UPDATE app.tasks SET authorized_session_id='job-session' WHERE id='task-job'").await;
        h.seed_bot("another","Other","another-conv").await;
        h.seed_task_and_call("another","another-conv","other-root","owner-sess","other-call","agent.delegate",&json!({"action":"agent.delegate"}),Some("owner")).await;
        h.seed("INSERT INTO app.a2a_messages(wid,id,call_id,parent_task_id,sender_bot_id,receiver_bot_id,child_conversation_id,child_task_id,root_task_id,depth,status,payload,created_at)
            VALUES(app.current_wid(),'conflict','other-call','other-root','another','bot-fin','fin-job','task-job','other-root',1,'running','{}',1)").await;
        assert!(h.store.read(&h.job).await.unwrap().bot_finance(&child.task).await.is_err());
        assert!(matches!(h.registry.dispatch(&child,&call()).await.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed && r.result.get("sessions").is_none()));
        assert!(h.sender.frames().is_empty());
    }).await;
}

#[tokio::test]
async fn cli_list_enforces_private_vs_group_and_finance_ownership() {
    isolated(|db| async move {
        // G and W own independent authorities in the same isolated fixture.
        let primary:Uuid=sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        let workspace=db.other.clone();
        let h = Harness::with_store(db,workspace,primary).await;
        h.seed_bot("bot-a", "Alpha", "conv-a").await;
        h.seed_bot("bot-b", "Beta", "conv-b").await;
        h.seed_sessions(
            json!([
                {"engine":"pi","nativeId":"priv","cwd":"/repo/a","configDir":"","state":"idle","title":"Private","waitingFor":"secret wait","lastActivityAt":500},
                {"engine":"pi","nativeId":"grpa","cwd":"/repo/g","configDir":"","state":"waiting","title":"GroupA","waitingFor":"group secret wait","lastActivityAt":400},
                {"engine":"pi","nativeId":"grpb","cwd":"/repo/g2","configDir":"","state":"idle","title":"GroupB","lastActivityAt":300}
            ]),
            HashMap::new(),
        )
        .await;
        h.seed(
            "INSERT INTO app.group_cli_sessions(wid,session_key,group_id)
             VALUES(app.current_wid(),'dev-1:pi:grpa','grp-a'),(app.current_wid(),'dev-1:pi:grpb','grp-b');
             INSERT INTO app.cli_dispatch_defaults(wid,id,settings_json,updated_at)
             VALUES(app.current_wid(),1,'{\"global\":{\"primary\":{\"deviceId\":\"dev-1\",\"engine\":\"pi\",\"model\":\"\",\"effort\":\"\"},\"fallback\":null},\"bots\":{}}',1);",
        )
        .await;
        let priv_op = h
            .seed_task_and_call(
                "bot-a",
                "conv-a",
                "task-priv",
                "owner-sess",
                "call-list-priv",
                "cli.list",
                &json!({"action":"cli.list"}),
                Some("owner"),
            )
            .await;
        let out = h.run_local("bot-a", "conv-a", "owner-sess", &priv_op).await.unwrap();
        assert_eq!(out["total"], 1);
        assert_eq!(out["sessions"][0]["key"], "dev-1:pi:priv");
        assert_eq!(out["sessions"][0]["waitingFor"], "secret wait");
        assert_eq!(out["defaults"]["primary"]["engine"], "pi");
        assert_eq!(out["devices"][0]["status"], "online");
        assert_eq!(out["devices"][1]["status"], "offline");

        // Group-A lead sees ONLY grp-a and omits waitingFor.
        h.seed_group("grp-a", "bot-a", "bot-b", "root-a", "msg-a", "del-a", "task-grpa", "bot-a", "conv-grpa").await;
        let grp_op = h
            .seed_task_and_call(
                "bot-a",
                "conv-grpa",
                "task-grpa",
                "owner-sess",
                "call-list-grpa",
                "cli.list",
                &json!({"action":"cli.list"}),
                None,
            )
            .await;
        let out = h.run_local("bot-a", "conv-grpa", "owner-sess", &grp_op).await.unwrap();
        assert_eq!(out["total"], 1);
        assert_eq!(out["sessions"][0]["key"], "dev-1:pi:grpa");
        assert!(out["sessions"][0].get("waitingFor").is_none());

        let rule=h.registry.rule("cli.list").unwrap();
        assert!(rule.remote);
        assert_eq!((rule.scope,rule.gate),(ToolScope::Task,ToolGate::Direct));
        assert!(!h.registry.rule("cli.status").unwrap().remote);
        let mut no_finance=h.cli.as_ref().clone();
        no_finance.finance=None;
        let private=super::list(&no_finance,&priv_op,&call()).await.unwrap();
        assert_eq!(private["sessions"][0]["key"],"dev-1:pi:priv");
        assert_eq!(super::list(&no_finance,&grp_op,&call()).await.unwrap(),out);

        // Group-A non-lead member is rejected.
        h.seed_group("grp-a", "bot-a", "bot-b", "root-a", "msg-a", "del-b", "task-grpb", "bot-b", "conv-grpb").await;
        let non_lead = h
            .seed_task_and_call(
                "bot-b",
                "conv-grpb",
                "task-grpb",
                "owner-sess",
                "call-list-nonlead",
                "cli.list",
                &json!({"action":"cli.list"}),
                None,
            )
            .await;
        let err = h
            .run_local("bot-b", "conv-grpb", "owner-sess", &non_lead)
            .await
            .unwrap_err();
        assert_eq!(err.public().status, 403);

        // A group conversation without an execution origin has no private fallback.
        h.seed("INSERT INTO app.group_conversations(wid,group_id,bot_id,conversation_id,through_seq)
            VALUES(app.current_wid(),'grp-a','bot-a','conv-a',0)").await;
        assert_eq!(h.run_local("bot-a","conv-a","owner-sess",&priv_op).await.unwrap_err(),CoreError::Forbidden);

        let (fin_op,edge,authority,fence)=issued_stock_task(&h).await;
        let endpoint=&h._endpoints.as_ref().unwrap().finance;
        // An otherwise active local session without exchange evidence cannot
        // take the place of the delegated session, including on older imports.
        h.db.seed(&edge,&authority,&fence,"INSERT INTO control.user_sessions(wid,id,workspace_id,user_id,token_hash,protocol,revocation_mode,created_at,expires_at)
            VALUES(app.current_wid(),'unproven','personal','local-owner',repeat('9',64),'local','local',1,9999999999999)").await;
        assert!(edge.read(&authority).await.unwrap().finance_active(primary,Some("unproven"),"test","owner").await.is_ok());
        assert!(endpoint.identity.active_delegation(primary,"unproven","test","owner").await.is_err());
        h.seed("INSERT INTO app.stock_finance_sessions(wid,session_id,instance_id,grant_id,lease,history_active)
                SELECT wid,'unproven',instance_id,grant_id,lease,true FROM app.stock_finance_sessions WHERE session_id='fin-sess';
                UPDATE app.tasks SET authorized_session_id='unproven' WHERE id='task-fin'").await;
        assert!(matches!(h.registry.dispatch(&fin_op,&call()).await.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed && r.result.get("sessions").is_none()));
        h.seed("UPDATE app.tasks SET authorized_session_id='fin-sess' WHERE id='task-fin'").await;
        h.seed("DO $$ BEGIN IF EXISTS (SELECT FROM app.user_sessions WHERE id='fin-sess') THEN RAISE EXCEPTION 'unexpected native projection'; END IF; END $$;
            INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,conversation_id,title,status,sent_at,created_at,updated_at)
              VALUES(app.current_wid(),'d-fin','bot-fin','dev-1:pi:priv','conv-fin','private','running',1,1,1);").await;
        assert!(h.store.read(&h.job).await.unwrap().bot_finance(&fin_op.task).await.unwrap().is_some());
        let allowed=h.run_local("bot-fin","conv-fin","fin-sess",&fin_op).await.unwrap();
        assert_eq!(allowed["total"],1);
        for (i,counter) in h.stock.verified.iter().enumerate() {
            assert_eq!(counter.load(Ordering::SeqCst),2,"verify each distinct lease before and after the list");
            h.stock.reject_lease.store(i+1, Ordering::SeqCst);
            assert!(matches!(h.registry.dispatch(&fin_op,&call()).await.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed && r.result.get("sessions").is_none()));
        }
        h.stock.reject_lease.store(0,Ordering::SeqCst);
        let gate=h.stock.pause_recheck();
        let ctx=call();
        let (res,())=tokio::join!(h.registry.dispatch(&fin_op,&ctx),async{
            gate.wait().await;
            h.db.seed(&edge,&authority,&fence,"UPDATE control.user_sessions SET version=version+1 WHERE id='fin-sess'").await;
            gate.resume.notify_one();
        });
        assert!(matches!(res.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed && r.result.get("sessions").is_none()));
        assert_eq!(super::list(&no_finance,&fin_op,&call()).await.unwrap_err(),CoreError::Forbidden);
        no_finance.finance=Some(std::sync::Weak::new());
        assert_eq!(super::list(&no_finance,&fin_op,&call()).await.unwrap_err(),CoreError::Forbidden);
        let status=h.seed_task_and_call("bot-fin","conv-fin","task-fin","fin-sess","call-fin-status","cli.status",&json!({"action":"cli.status"}),Some("owner")).await;
        assert_eq!(h.run_local("bot-fin","conv-fin","fin-sess",&status).await.unwrap()["dispatches"],json!([]));
        // The signed Stock session is inherited from the verified origin task.
        h.seed("INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'bot-fin','local-owner') ON CONFLICT DO NOTHING;
            INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,workspace_id,status) VALUES(app.current_wid(),'fin-job','bot-fin','local-owner','personal','open');
            INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,origin_task_id,title,brief_json,source_key,created_at) VALUES(app.current_wid(),'job-fin','bot-fin','fin-job','task-fin','label','{}','job-key',1)").await;
        let child=h.seed_task_and_call("bot-fin","fin-job","task-job","fin-sess","job-list","cli.list",&json!({"action":"cli.list"}),Some("job")).await;
        assert!(matches!(h.registry.dispatch(&child,&call()).await.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Succeeded));
        h.seed("UPDATE app.tasks SET authorized_session_id='owner-sess' WHERE id='task-job'").await;
        assert!(matches!(h.registry.dispatch(&child,&call()).await.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
        h.seed("UPDATE app.tasks SET authorized_session_id='fin-sess' WHERE id='task-job';
                UPDATE app.personal_connectors SET enabled=0 WHERE id='conn-f'").await;
        assert!(matches!(h.registry.dispatch(&child,&call()).await.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
        h.seed("UPDATE app.personal_connectors SET enabled=1 WHERE id='conn-f'").await;
        // Keep G blocked until the caller returns. The original cancellation
        // must stop either snapshot without returning a previously read list.
        for checks in [0,1] {
            let gate=h.stock.after_checks(checks);
            let ctx=call();
            let (result,())=tokio::join!(super::list(h.cli.as_ref(),&fin_op,&ctx),async{
                gate.wait().await;
                ctx.cancel.cancel();
            });
            gate.resume.notify_one();
            assert!(matches!(result,Err(CoreError::Busy)));
        }

        // A change in audience between the two snapshots invalidates the list
        // even though G, the connector and both leases still match.
        let gate=h.stock.pause_recheck();
        let ctx=call();
        let (changed,())=tokio::join!(h.registry.dispatch(&child,&ctx),async{
            gate.wait().await;
            h.seed("INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
                VALUES(app.current_wid(),'fin-job','bot-fin','public','{}',1)").await;
            gate.resume.notify_one();
        });
        assert!(matches!(changed.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed && r.result.get("sessions").is_none()));
        // A command confirmed on the socket cannot be sent a second time
        // when its post-send check loses the original G generation.
        let interrupt=h.seed_task_and_call("bot-fin","conv-fin","task-fin","fin-sess","fin-interrupt","cli.interrupt",
            &json!({"action":"cli.interrupt","key":"dev-1:pi:priv"}),Some("owner")).await;
        h.sender.push(SendBehavior::ConfirmReply(json!({"ok":true,"result":{"outcome":"interrupted"}})));
        let gate=h.stock.after_checks(1);
        let ctx=call();
        let (before,())=tokio::join!(h.registry.dispatch(&interrupt,&ctx),async{
            gate.wait().await;
            ctx.cancel.cancel();
        });
        gate.resume.notify_one();
        assert!(matches!(before.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
        assert!(h.sender.frames().is_empty());
        h.seed("DO $$ BEGIN IF EXISTS(SELECT FROM app.cli_agent_ops WHERE op='interrupt')
            THEN RAISE EXCEPTION 'reserved after cancellation'; END IF; END $$").await;
        let gate=h.stock.after_checks(2);
        let ctx=call();
        let (res,())=tokio::join!(h.registry.dispatch(&interrupt,&ctx),async{
            gate.wait().await;
            assert_eq!(h.sender.frames().len(),1);
            h.db.seed(&edge,&authority,&fence,"UPDATE control.user_sessions SET version=version+1 WHERE id='fin-sess'").await;
            gate.resume.notify_one();
        });
        assert!(matches!(res.unwrap(),Dispatch::Unknown));
        assert_eq!(h.sender.frames().len(),1);
        let cancelled=h.seed_task_and_call("bot-fin","conv-fin","task-fin","fin-sess","fin-post-cancel","cli.interrupt",
            &json!({"action":"cli.interrupt","key":"dev-1:pi:priv"}),Some("owner")).await;
        h.sender.push(SendBehavior::ConfirmReply(json!({"ok":true,"result":{"outcome":"interrupted"}})));
        let gate=h.stock.after_checks(2);
        let ctx=call();
        let (after,())=tokio::join!(h.registry.dispatch(&cancelled,&ctx),async{
            gate.wait().await;
            assert_eq!(h.sender.frames().len(),2);
            ctx.cancel.cancel();
        });
        gate.resume.notify_one();
        assert!(matches!(after.unwrap(),Dispatch::Unknown));
        assert_eq!(h.sender.frames().len(),2);
        // W may change while G verifies the post-read snapshot. A valid replacement
        // generation cannot complete the old one, even with the same tool call.
        let renew=format!("UPDATE app.stock_finance_bindings SET lease='{}' WHERE instance_id='inst-1'",h.cipher.encrypt("current-binding").unwrap());
        for sql in [
            renew.as_str(),
            "UPDATE app.personal_connectors SET version=version+1 WHERE id='conn-f'",
            "UPDATE app.task_runs SET status='ended',ended_at=2 WHERE id='run-task-fin';
             INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
             VALUES(app.current_wid(),'replacement','task-fin','personal','local-owner','conv-fin','bot-fin','rt-task-fin',2,'worker','conn',1,'model','active',3);
             UPDATE app.tasks SET run_generation=2 WHERE id='task-fin';
             UPDATE app.run_lease SET run_id='replacement',generation=2,checkpoint_id='replacement' WHERE task_id='task-fin';
             UPDATE app.tool_calls SET delivery_run='replacement' WHERE id='call-list-fin'",
        ] {
            let gate=h.stock.pause_recheck();
            let ctx=call();
            let (res,())=tokio::join!(h.registry.dispatch(&fin_op,&ctx),async{
                gate.wait().await;
                h.seed(sql).await;
                gate.resume.notify_one();
            });
            assert!(matches!(res.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed && r.result.get("sessions").is_none()));
            assert_eq!(super::list(h.cli.as_ref(),&fin_op,&call()).await.unwrap()["total"],1);
        }
        let gate=h.stock.pause_recheck();
        let ctx=call();
        let (res,())=tokio::join!(h.registry.dispatch(&fin_op,&ctx),async{
            gate.wait().await;
            h.seed("UPDATE app.cli_agent_sessions SET hidden=1 WHERE key='dev-1:pi:priv'").await;
            gate.resume.notify_one();
        });
        assert!(matches!(res.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Succeeded && r.result["sessions"]==json!([]) && r.result["total"]==0));
        h.seed("UPDATE app.cli_agent_sessions SET hidden=0 WHERE key='dev-1:pi:priv'").await;
        let gate=h.stock.pause_recheck();
        let ctx=call();
        let (res,())=tokio::join!(h.registry.dispatch(&fin_op,&ctx),async{
            gate.wait().await;
            h.db.seed(&edge,&authority,&fence,"UPDATE control.user_sessions SET revoked_at=2 WHERE id='fin-sess' AND protocol='local'").await;
            gate.resume.notify_one();
        });
        assert!(matches!(res.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed && r.result.get("sessions").is_none()));
        assert_eq!(h.run_local("bot-fin","conv-fin","fin-sess",&fin_op).await.unwrap_err(),CoreError::Forbidden);
    })
    .await;
}

#[test]
fn cli_status_reads_current_and_legacy_terminal_results() {
    use core_store::domains::teams::BotStatusItem;

    for (status, lead, expected) in [
        ("completed", "reported", "已完成"),
        ("failed", "failed", "执行失败"),
        ("cancelled", "stopped", "已取消"),
        ("accepted", "reported", "已完成"),
        ("reviewing", "reported", "已完成"),
        ("reviewing", "failed", "执行失败"),
        ("reviewing", "stopped", "已取消"),
    ] {
        let item = BotStatusItem {
            card: json!({
                "id": "d", "status": status,
                "members": [{"name":"lead","sessionKey":"dev:pi:lead","status":lead,"activity":"本轮结果"}]
            }),
            source: String::new(),
        };
        let out = status::format_status(vec![item], &json!({}), false, 1000);
        assert_eq!(out["dispatches"][0]["status"], expected);
        assert_eq!(out["dispatches"][0]["conclusion"], "本轮结果");
    }
}

#[tokio::test]
async fn cli_status_enforces_ownership_cross_check_and_redaction() {
    isolated(|db| async move {
        let h = Harness::new(db).await;
        h.seed_bot("bot-a", "Alpha", "conv-a").await;
        h.seed_bot("bot-b", "Beta", "conv-b").await;
        h.seed_sessions(
            json!([
                {"engine":"pi","nativeId":"s1","cwd":"/repo/1","configDir":"","state":"running","title":"Main","lastActivityAt":500},
                {"engine":"pi","nativeId":"s2","cwd":"/repo/2","configDir":"","state":"running","title":"Topic","lastActivityAt":500},
                {"engine":"pi","nativeId":"sg","cwd":"/repo/g","configDir":"","state":"running","title":"Grp","lastActivityAt":500}
            ]),
            HashMap::new(),
        )
        .await;
        h.seed_group("grp-1", "bot-a", "bot-b", "root-1", "msg-1", "del-1", "task-g", "bot-a", "conv-g").await;
        h.seed(
            "INSERT INTO app.conversations(wid,id,workspace_id,owner_user_id,bot_id,title,status,created_at)
             VALUES(app.current_wid(),'conv-topic','personal','local-owner','bot-a','Topic','open',1);
             INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at)
             VALUES(app.current_wid(),'conv-topic','bot-a','private','{}',1);
             INSERT INTO app.group_cli_sessions(wid,session_key,group_id)
             VALUES(app.current_wid(),'dev-1:pi:sg','grp-1');
             INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,conversation_id,title,status,sent_at,created_at,updated_at)
             VALUES
               (app.current_wid(),'d-main','bot-a','dev-1:pi:s1','conv-a','密钥 sk-abcdefghijklmnopqrst1234','running',100,100,200),
               (app.current_wid(),'d-topic','bot-a','dev-1:pi:s2','conv-topic','话题任务','running',100,100,300),
               (app.current_wid(),'d-other','bot-b','dev-1:pi:other','conv-b','别人的任务','running',100,100,400);
             INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,conversation_id,group_id,group_root_id,group_message_id,title,status,sent_at,created_at,updated_at)
             VALUES(app.current_wid(),'d-grp','bot-a','dev-1:pi:sg','conv-g','grp-1','root-1','msg-1','群任务','running',100,100,500);",
        )
        .await;
        // Main chat sees bot-a private + topic (with source="话题"), hides group & bot-b, redacts secret.
        let main_op = h
            .seed_task_and_call("bot-a", "conv-a", "task-main", "owner-sess", "c-st-main", "cli.status", &json!({"action":"cli.status"}), Some("owner"))
            .await;
        let out = h.run_local("bot-a", "conv-a", "owner-sess", &main_op).await.unwrap();
        let ids: Vec<&str> = out["dispatches"].as_array().unwrap().iter().map(|d| d["dispatchId"].as_str().unwrap()).collect();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&"d-main"));
        assert!(ids.contains(&"d-topic"));
        let main_card = out["dispatches"].as_array().unwrap().iter().find(|d| d["dispatchId"] == "d-main").unwrap();
        assert_eq!(main_card["title"], "已隐藏");
        let topic_card = out["dispatches"].as_array().unwrap().iter().find(|d| d["dispatchId"] == "d-topic").unwrap();
        assert_eq!(topic_card["source"], "话题");

        // Topic chat sees ONLY its own dispatch.
        let topic_op = h
            .seed_task_and_call("bot-a", "conv-topic", "task-topic", "owner-sess", "c-st-topic", "cli.status", &json!({"action":"cli.status"}), Some("owner"))
            .await;
        let out = h.run_local("bot-a", "conv-topic", "owner-sess", &topic_op).await.unwrap();
        assert_eq!(out["dispatches"].as_array().unwrap().len(), 1);
        assert_eq!(out["dispatches"][0]["dispatchId"], "d-topic");
        // Public audience alone is not proof of a channel. An inherited
        // Feishu origin on the same task must suppress the dispatch summary.
        h.seed("UPDATE app.agent_topics SET audience='public' WHERE conversation_id='conv-topic'").await;
        assert_eq!(h.run_local("bot-a","conv-topic","owner-sess",&topic_op).await.unwrap()["dispatches"][0]["dispatchId"],"d-topic");
        h.seed("INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'bot-a','local-owner');
          INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status) VALUES(app.current_wid(),'background','bot-a','local-owner','open');
          INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,origin_task_id,title,brief_json,source_key,created_at) VALUES(app.current_wid(),'job','bot-a','background','task-topic','label','{}','job-key',1);
          INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,conversation_id,title,status,sent_at,created_at,updated_at)
           VALUES(app.current_wid(),'d-job','bot-a','dev-1:pi:job','background','job','running',1,1,1);").await;
        let job=h.seed_task_and_call("bot-a","background","task-job","owner-sess","call-job","cli.status",&json!({"action":"cli.status"}),Some("job")).await;
        assert_eq!(h.run_local("bot-a","background","owner-sess",&job).await.unwrap()["dispatches"][0]["dispatchId"],"d-job");
        h.seed("INSERT INTO app.personal_feishu_messages(wid,app_id,chat_id,message_id,chat_type,sender_open_id,created_at,task_id,state,conversation_id)
               VALUES(app.current_wid(),'a','c','m','p2p','alice',1,'task-topic','routed','conv-topic')").await;
        assert_eq!(h.run_local("bot-a","background","owner-sess",&job).await.unwrap()["dispatches"],json!([]));

        // Mismatched dispatchId + key fails.
        let bad_op = h
            .seed_task_and_call("bot-a", "conv-a", "task-main", "owner-sess", "c-st-bad", "cli.status", &json!({"action":"cli.status","dispatchId":"d-main","key":"dev-1:pi:s2"}), Some("owner"))
            .await;
        assert!(h.run_local("bot-a", "conv-a", "owner-sess", &bad_op).await.is_err());

        // Group lead sees ONLY d-grp.
        let grp_op = h
            .seed_task_and_call("bot-a", "conv-g", "task-g", "owner-sess", "c-st-g", "cli.status", &json!({"action":"cli.status"}), None)
            .await;
        let out = h.run_local("bot-a", "conv-g", "owner-sess", &grp_op).await.unwrap();
        assert_eq!(out["dispatches"].as_array().unwrap().len(), 1);
        assert_eq!(out["dispatches"][0]["dispatchId"], "d-grp");
    })
    .await;
}

#[tokio::test]
async fn cli_start_stale_delivery_run_does_not_reserve_a_fallback() {
    isolated(|db| async move {
        let h=Harness::new(db).await;
        h.seed_bot("bot-a","Alpha","conv-a").await;
        h.seed_sessions(json!([]),HashMap::new()).await;
        h.seed("INSERT INTO app.cli_dispatch_defaults(wid,id,settings_json,updated_at)
            VALUES(app.current_wid(),1,'{\"global\":{\"primary\":{\"deviceId\":\"dev-1\",\"engine\":\"claude\"},\"fallback\":{\"deviceId\":\"dev-1\",\"engine\":\"pi\"}},\"bots\":{}}',1)").await;
        let op=h.seed_task_and_call("bot-a","conv-a","task","owner-sess","fallback","cli.start",&json!({"action":"cli.start","cwd":"/demo"}),Some("owner")).await;
        let gate=Arc::new(Barrier::default());
        h.sender.push(SendBehavior::BeforeRejection(gate.clone()));
        let ctx=call();
        let (result,())=tokio::join!(h.registry.dispatch(&op,&ctx),async{
            gate.wait().await;
            h.seed("UPDATE app.tasks SET run_generation=run_generation+1 WHERE id='task'").await;
            gate.resume.notify_one();
        });
        assert!(matches!(result.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
        assert_eq!(h.sender.frames().len(),1);
        h.seed("DO $$ BEGIN IF EXISTS(SELECT FROM app.cli_op_receipts WHERE source_key='bot:start:fallback:fb') THEN RAISE EXCEPTION 'stale fallback'; END IF; END $$").await;
    }).await
}

#[tokio::test]
async fn cli_start_confirmed_fallback_unknown_and_group_binding() {
    isolated(|db| async move {
        let h = Harness::new(db).await;
        h.seed_bot("bot-a", "Alpha", "conv-a").await;
        h.seed_bot("bot-b", "Beta", "conv-b").await;
        h.seed_sessions(json!([]), HashMap::new()).await;
        h.seed(
            "INSERT INTO app.cli_dispatch_defaults(wid,id,settings_json,updated_at)
             VALUES(app.current_wid(),1,'{\"global\":{\"primary\":{\"deviceId\":\"dev-1\",\"engine\":\"claude\",\"model\":\"\",\"effort\":\"\"},\"fallback\":{\"deviceId\":\"dev-1\",\"engine\":\"pi\",\"model\":\"\",\"effort\":\"\"}},\"bots\":{}}',1);",
        )
        .await;

        // 1. Pre-send failure on primary triggers fallback via cli_send_confirmed.
        h.sender.push(SendBehavior::PreSendError(CoreError::Busy));
        h.sender.push(SendBehavior::ConfirmReply(
            json!({"ok":true,"result":{"ref":"pi:fb1","cwd":"/demo"}}),
        ));
        let op1 = h
            .seed_task_and_call("bot-a", "conv-a", "task-s1", "owner-sess", "call-start-1", "cli.start", &json!({"action":"cli.start","cwd":"/demo"}), Some("owner"))
            .await;
        let Dispatch::Delivered(res) = h.registry.dispatch(&op1, &call()).await.unwrap() else {
            panic!("expected delivered");
        };
        assert_eq!(res.outcome, ToolOutcome::Succeeded, "{}", res.result);
        assert_eq!(res.result["started"], true);
        assert_eq!(res.result["key"], "dev-1:pi:fb1");
        assert_eq!(res.result["usedFallback"], true);
        assert_eq!(h.sender.frames().len(), 2);

        // 2. UnknownEffect on primary returns Dispatch::Unknown and NEVER tries fallback!
        h.sender.push(SendBehavior::Unknown);
        let op2 = h
            .seed_task_and_call("bot-a", "conv-a", "task-s1", "owner-sess", "call-start-2", "cli.start", &json!({"action":"cli.start","cwd":"/demo"}), Some("owner"))
            .await;
        let d2 = h.registry.dispatch(&op2, &call()).await.unwrap();
        assert!(matches!(d2, Dispatch::Unknown));
        assert_eq!(h.sender.frames().len(), 3); // strictly no fallback attempt
        // Even if only the fallback is now online, replay cannot resend.
        h.seed("UPDATE app.cli_dispatch_defaults SET settings_json=replace(settings_json,'\"deviceId\":\"dev-1\",\"engine\":\"claude\"','\"deviceId\":\"offline\",\"engine\":\"claude\"')").await;
        assert!(matches!(h.registry.dispatch(&op2, &call()).await.unwrap(), Dispatch::Unknown));
        assert_eq!(h.sender.frames().len(), 3);

        // 3. Group lead cli.start binds app.group_cli_sessions; team=true is blocked in groups.
        h.seed_group("grp-s", "bot-a", "bot-b", "root-s", "msg-s", "del-s", "task-gs", "bot-a", "conv-gs").await;
        let op_team_grp = h
            .seed_task_and_call("bot-a", "conv-gs", "task-gs", "owner-sess", "call-start-team-grp", "cli.start", &json!({"action":"cli.start","cwd":"/demo","team":true}), None)
            .await;
        let Dispatch::Delivered(res) = h.registry.dispatch(&op_team_grp, &call()).await.unwrap() else {
            panic!("expected delivered error");
        };
        assert_eq!(res.outcome, ToolOutcome::Failed);
        assert_eq!(res.result["error"], "多 Agent 协作派活仅限私聊");

        h.sender.push(SendBehavior::ConfirmReply(
            json!({"ok":true,"result":{"ref":"pi:grpnew","cwd":"/demo"}}),
        ));
        let op_grp = h
            .seed_task_and_call("bot-a", "conv-gs", "task-gs", "owner-sess", "call-start-grp", "cli.start", &json!({"action":"cli.start","deviceId":"dev-1","engine":"pi","cwd":"/demo"}), None)
            .await;
        let Dispatch::Delivered(res) = h.registry.dispatch(&op_grp, &call()).await.unwrap() else {
            panic!("expected delivered");
        };
        assert_eq!(res.outcome, ToolOutcome::Succeeded, "{}", res.result);
        assert_eq!(res.result["key"], "dev-1:pi:grpnew");
        // The directory can lead the receipt across reconnect. Neither a
        // pending candidate nor the eventual group session is private.
        h.sender.push(SendBehavior::Unknown);
        let late = h.seed_task_and_call("bot-a","conv-gs","task-gs","owner-sess","call-late","cli.start",
            &json!({"action":"cli.start","deviceId":"dev-1","engine":"pi","cwd":"/demo"}),None).await;
        assert!(matches!(h.registry.dispatch(&late,&call()).await.unwrap(),Dispatch::Unknown));
        let frames=h.sender.frames();
        let id=frames.last().unwrap().2["opId"].clone();
        let socket=Uuid::new_v4();
        h.seed(&format!("UPDATE app.devices SET connection='{socket}' WHERE id='dev-1'")).await;
        let fence=h.job.claim(&h.store,&call()).await.unwrap();
        let mut tx=h.store.write(&h.job,&fence).await.unwrap();
        tx.cli_link("dev-1",socket).await.unwrap();
        tx.cli_directory("dev-1",&json!({"full":true,"seq":1,"upserts":[
            {"engine":"pi","nativeId":"late","cwd":"/demo","configDir":"","title":"group only","state":"idle","lastActivityAt":1},
            {"engine":"pi","nativeId":"grpnew","cwd":"/demo","configDir":"","title":"private must not see","state":"idle","lastActivityAt":1}
        ],"removes":[]})).await.unwrap();
        tx.commit().await.unwrap();
        // Verify private cli.list cannot see either group session.
        let list_op = h
            .seed_task_and_call("bot-a", "conv-a", "task-s1", "owner-sess", "call-list-after-grp", "cli.list", &json!({"action":"cli.list"}), Some("owner"))
            .await;
        let list_out = h.run_local("bot-a", "conv-a", "owner-sess", &list_op).await.unwrap();
        assert_eq!(list_out["total"], 0);
        let private_interrupt=h.seed_task_and_call("bot-a","conv-a","task-s1","owner-sess","no-interrupt","cli.interrupt",&json!({"action":"cli.interrupt","key":"dev-1:pi:late"}),Some("owner")).await;
        assert!(matches!(h.registry.dispatch(&private_interrupt,&call()).await.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
        let mut tx=h.store.write(&h.job,&fence).await.unwrap();
        let receipt=json!({"opId":id,"ok":true,"result":{"ref":"pi:late"}});
        for _ in 0..2 { assert!(tx.cli_reply("dev-1",&receipt,&h.cipher).await.unwrap()); }
        tx.commit().await.unwrap();
        assert_eq!(h.run_local("bot-a","conv-a","owner-sess",&list_op).await.unwrap()["total"],0);
        let gl=h.seed_task_and_call("bot-a","conv-gs","task-gs","owner-sess","list-late","cli.list",&json!({"action":"cli.list"}),None).await;
        assert_eq!(h.run_local("bot-a","conv-gs","owner-sess",&gl).await.unwrap()["total"],2);
        assert_eq!(h.sender.frames().len(),frames.len());
    })
    .await;
}

#[tokio::test]
async fn reconnect_missing_is_not_proof_but_prewrite_rejection_releases_both_domains() {
    for answer in [false, true] {
        isolated(move |db| async move {
        let h=Harness::new(db).await;
        h.seed_bot("bot-a","Alpha","conv-a").await;
        let key="dev-1:pi:s1";
        h.seed_sessions(json!([{"engine":"pi","nativeId":"s1","cwd":"/demo","configDir":"","title":"Lead","state":"idle","lastActivityAt":500}]),HashMap::new()).await;
        let op=if answer{
            let sum=h.cipher.encrypt_json(&json!({"summary":"demo"})).unwrap();
            h.seed(&format!("INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,conversation_id,title,status,sent_at,created_at,updated_at)
              VALUES(app.current_wid(),'dispatch','bot-a','{key}','conv-a','private','running',1,1,1);
              INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,status,team_held,created_at,expires_at)
              VALUES(app.current_wid(),'req','{key}','permission','Bash','{sum}','pending',true,1,9999999999999);
              INSERT INTO app.bot_cli_approvals VALUES(app.current_wid(),'{key}','req','bot-a','conv-a','dispatch','Bash',false,9999999999999,1,'held')")).await;
            h.seed_task_and_call("bot-a","conv-a","task","owner-sess","approve","cli.approve",&json!({"action":"cli.approve","key":key,"requestId":"req","verdict":"allow"}),Some("owner")).await
        }else{
            h.seed_task_and_call("bot-a","conv-a","task","owner-sess","send","cli.send",&json!({"action":"cli.send","key":key,"title":"test","text":"demo"}),Some("owner")).await
        };
        let barrier=Arc::new(Barrier::default());
        h.sender.push(SendBehavior::BeforeRejection(barrier.clone()));
        let ctx=call();
        let (result,())=tokio::join!(h.registry.dispatch(&op,&ctx),async{
            barrier.wait().await;
            let op_id=h.sender.frames()[0].2["opId"].as_str().unwrap().to_owned();
            let next=Uuid::new_v4();
            h.seed(&format!("UPDATE app.devices SET connection='{next}' WHERE id='dev-1'")).await;
            let fence=h.job.claim(&h.store,&call()).await.unwrap();
            let mut tx=h.store.write(&h.job,&fence).await.unwrap();
            if !answer{
                tx.cli_submit(key,&json!({"requestId":"after","clientMessageId":"after","delivery":"queue","text":"later"}),&h.cipher).await.unwrap();
            }
            tx.cli_link("dev-1",next).await.unwrap();
            tx.cli_missing("dev-1",&[(op_id.clone(),"missing_local_record".into())]).await.unwrap();
            assert!(!tx.cli_rejected_before_write(&op_id,next,&h.cipher).await.unwrap());
            assert_eq!(tx.cli_op_status(&op_id).await.unwrap().as_deref(),Some("unknown"));
            if !answer {assert_eq!(tx.cli_queue(key,&h.cipher).await.unwrap()["paused"],true);}
            tx.commit().await.unwrap();
            barrier.resume.notify_one();
        });
        assert!(matches!(result.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
        if answer{
            h.seed("DO $$ BEGIN IF NOT EXISTS(SELECT FROM app.bot_cli_approvals WHERE state='visible' AND request_id='req')
                OR NOT EXISTS(SELECT FROM app.cli_agent_requests WHERE id='req' AND status='pending' AND decision_json IS NULL)
                THEN RAISE EXCEPTION 'decision still held'; END IF; END $$").await;
        }else{
            h.seed("DO $$ BEGIN IF EXISTS(SELECT FROM app.bot_cli_dispatches WHERE status='running')
                OR NOT EXISTS(SELECT FROM app.cli_agent_outbox WHERE status='withdrawn' AND error_code='not_sent')
                OR NOT EXISTS(SELECT FROM app.cli_agent_queue_state WHERE paused=0 AND pause_reason IS NULL)
                OR NOT EXISTS(SELECT FROM app.cli_agent_outbox WHERE status='pending' AND request_id='after')
                THEN RAISE EXCEPTION 'send not released'; END IF; END $$").await;
        }
        assert_eq!(h.sender.frames().len(),1);
    }).await;
    }
}

#[tokio::test]
async fn cli_send_only_resumes_an_addressed_or_callback_bound_result() {
    isolated(|db| async move {
        let h = Harness::new(db).await;
        h.seed_bot("bot-a", "Alpha", "conv-a").await;
        let cases = [
            ("explicit", "已完成", true),
            ("plain", "已完成", false),
            ("callback", "执行失败", true),
        ];
        let mut sessions = vec![];
        let mut turns = HashMap::new();
        for (id, _, _) in cases {
            sessions.push(json!({
                "engine":"pi","nativeId":id,"cwd":"/repo","configDir":"",
                "state":"idle","title":id,"lastActivityAt":500
            }));
            turns.insert(format!("dev-1:pi:{id}"), 1);
        }
        h.seed_sessions(Value::Array(sessions), turns).await;
        h.seed(
            "INSERT INTO app.bot_cli_dispatches(wid,id,bot_id,session_key,conversation_id,session_id,title,
                status,sent_at,created_at,updated_at,result_turn,result_at,result_reason,delivery_task_id)
             VALUES
             (app.current_wid(),'explicit','bot-a','dev-1:pi:explicit','conv-a','owner-sess','a','completed',1,1,1,1,1,'end',NULL),
             (app.current_wid(),'plain','bot-a','dev-1:pi:plain','conv-a','owner-sess','b','completed',1,1,1,1,1,'end',NULL),
             (app.current_wid(),'callback','bot-a','dev-1:pi:callback','conv-a','owner-sess','c','failed',1,1,1,1,1,'error','task-1');",
        ).await;
        let wrong = h.seed_task_and_call(
            "bot-a", "conv-a", "task-1", "owner-sess", "wrong", "cli.send",
            &json!({"action":"cli.send","key":"dev-1:pi:plain","dispatchId":"explicit","text":"继续"}),
            Some("owner"),
        ).await;
        assert!(matches!(h.registry.dispatch(&wrong, &call()).await.unwrap(),
            Dispatch::Delivered(r) if r.outcome == ToolOutcome::Failed));
        assert!(h.sender.frames().is_empty());

        for (id, label, linked) in cases {
            let key = format!("dev-1:pi:{id}");
            let lookup = if id == "plain" {
                json!({"action":"cli.status","key":key})
            } else {
                json!({"action":"cli.status","dispatchId":id})
            };
            let query = h.seed_task_and_call(
                "bot-a", "conv-a", "task-1", "owner-sess", &format!("status-{id}"), "cli.status",
                &lookup, Some("owner"),
            ).await;
            let out = h.run_local("bot-a", "conv-a", "owner-sess", &query).await.unwrap();
            assert_eq!(out["dispatches"][0]["dispatchId"], id);
            assert_eq!(out["dispatches"][0]["key"], key);
            assert_eq!(out["dispatches"][0]["status"], label);

            let mut args = json!({"action":"cli.send","key":key,"text":"继续"});
            if id == "explicit" {
                args["dispatchId"] = json!(id);
            } else if id == "callback" {
                h.seed(
                    "INSERT INTO app.conversation_inputs(wid,id,workspace_id,owner_user_id,bot_id,conversation_id,
                        task_id,sender_session_id,client_message_id,input_seq,input_kind,content_json,request_hash,status,created_at)
                     VALUES(app.current_wid(),'input','personal','local-owner','bot-a','conv-a','task-1',
                        'owner-sess','cli-dispatch:callback:1:r1',1,'start','{}',repeat('a',64),'accepted',1);",
                ).await;
            }
            let send = h.seed_task_and_call(
                "bot-a", "conv-a", "task-1", "owner-sess", &format!("send-{id}"), "cli.send",
                &args, Some("owner"),
            ).await;
            h.sender.push(SendBehavior::ConfirmReply(
                json!({"ok":true,"result":{"started":true,"turn":2,"delivery":"confirmed"}}),
            ));
            let Dispatch::Delivered(res) = h.registry.dispatch(&send, &call()).await.unwrap() else {
                panic!("expected a confirmed send");
            };
            assert_eq!(res.outcome, ToolOutcome::Succeeded, "{}", res.result);
            assert_eq!(res.result["dispatchId"].as_str(), linked.then_some(id));
            let after = h.run_local("bot-a", "conv-a", "owner-sess", &query).await.unwrap();
            assert_eq!(after["dispatches"][0]["status"], if linked { "进行中" } else { label });
        }
    })
    .await;
}

#[tokio::test]
async fn cli_send_review_approve_and_interrupt_end_to_end() {
    isolated(|db| async move {
        let h = Harness::new(db).await;
        h.seed_bot("bot-a", "Alpha", "conv-a").await;
        h.seed_bot("bot-b", "Beta", "conv-b").await;
        let mut turns = HashMap::new();
        turns.insert("dev-1:pi:s1".into(), 1);
        h.seed_sessions(
            json!([
                {"engine":"pi","nativeId":"s1","cwd":"/repo/1","configDir":"","state":"idle","title":"Work","lastActivityAt":500}
            ]),
            turns,
        )
        .await;

        // If the staged dispatch closes before claim, the durable failure
        // must survive re-entry and the device must not see a frame.
        let args=json!({"action":"cli.send","key":"dev-1:pi:s1","title":"stale","text":"never delivered"});
        let stale=h.seed_task_and_call("bot-a","conv-a","task-1","owner-sess","call-stale","cli.send",&args,Some("owner")).await;
        let fence=h.job.claim(&h.store,&call()).await.unwrap();
        let mut tx=h.store.write(&h.job,&fence).await.unwrap();
        let scope=core_domain::domains::teams::BotScope{bot:"bot-a",session:"dev-1:pi:s1",conversation:"conv-a",request:"call-stale",turn:1,base_turn:Some(1),base_ended_at:None,git_base:None};
        let staged=tx.team_bot_tool(&h.cipher,h.cli.as_ref().bots.0.as_ref(),&scope,&args).await.unwrap();
        assert_eq!(staged["uncertain"],true);
        tx.commit().await.unwrap();
        h.seed("UPDATE app.bot_cli_dispatches SET status='cancelled' WHERE title='stale'").await;
        for _ in 0..2 {
            assert!(matches!(h.registry.dispatch(&stale,&call()).await.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
        }
        assert!(h.sender.frames().is_empty());

        // 1. cli.send opens dispatch + delivers via cli_send_confirmed.
        h.sender.push(SendBehavior::ConfirmReply(
            json!({"ok":true,"result":{"started":true,"turn":2,"delivery":"confirmed"}}),
        ));
        let send_op = h
            .seed_task_and_call(
                "bot-a",
                "conv-a",
                "task-1",
                "owner-sess",
                "call-send-1",
                "cli.send",
                &json!({"action":"cli.send","key":"dev-1:pi:s1","title":"实现功能","text":"请实现 A"}),
                Some("owner"),
            )
            .await;
        let Dispatch::Delivered(res) = h.registry.dispatch(&send_op, &call()).await.unwrap() else {
            panic!("expected delivered");
        };
        assert_eq!(res.outcome, ToolOutcome::Succeeded, "{}", res.result);
        assert_eq!(res.result["sent"], true);
        let dispatch_id = res.result["dispatchId"].as_str().unwrap().to_owned();

        // 2. cli.approve: bot-b cannot approve bot-a's held permission; bot-a can allow via cli_send_confirmed, and escalate without device IO.
        let now = core_domain::domains::sync_push::now_ms();
        let sum_enc = h.cipher.encrypt_json(&json!({"summary":"run cargo test"})).unwrap();
        let opt_enc = h.cipher.encrypt_json(&json!({"always":true})).unwrap();
        h.seed(&format!(
            "INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,options_json,status,team_held,created_at,expires_at)
             VALUES
               (app.current_wid(),'req-allow','dev-1:pi:s1','permission','Bash','{sum_enc}','{opt_enc}','pending',true,{now},{}),
               (app.current_wid(),'req-esc','dev-1:pi:s1','permission','Bash','{sum_enc}','{opt_enc}','pending',true,{now},{});
             INSERT INTO app.bot_cli_approvals(wid,session_key,request_id,bot_id,conversation_id,dispatch_id,tool,allow_always,due_at,updated_at,state)
             VALUES
               (app.current_wid(),'dev-1:pi:s1','req-allow','bot-a','conv-a','{dispatch_id}','Bash',true,{},{now},'held'),
               (app.current_wid(),'dev-1:pi:s1','req-esc','bot-a','conv-a','{dispatch_id}','Bash',true,{},{now},'held');",
            now + 600_000,
            now + 600_000,
            now + 600_000,
            now + 600_000,
        ))
        .await;
        let wrong_bot_approve = h
            .seed_task_and_call(
                "bot-b",
                "conv-b",
                "task-b",
                "owner-sess",
                "call-app-wrong",
                "cli.approve",
                &json!({"action":"cli.approve","key":"dev-1:pi:s1","requestId":"req-allow","verdict":"allow"}),
                Some("owner"),
            )
            .await;
        let Dispatch::Delivered(res) = h.registry.dispatch(&wrong_bot_approve, &call()).await.unwrap() else {
            panic!("expected delivered failure");
        };
        assert_eq!(res.outcome, ToolOutcome::Failed);

        h.sender.push(SendBehavior::ConfirmReply(
            json!({"ok":true,"result":{"outcome":"ok"}}),
        ));
        let ok_approve = h
            .seed_task_and_call(
                "bot-a",
                "conv-a",
                "task-1",
                "owner-sess",
                "call-app-ok",
                "cli.approve",
                &json!({"action":"cli.approve","key":"dev-1:pi:s1","requestId":"req-allow","verdict":"allow","always":true}),
                Some("owner"),
            )
            .await;
        let Dispatch::Delivered(res) = h.registry.dispatch(&ok_approve, &call()).await.unwrap() else {
            panic!("expected delivered");
        };
        assert_eq!(res.outcome, ToolOutcome::Succeeded, "{}", res.result);
        assert_eq!(res.result["approved"], true);
        let seen=h.sender.frames().len();
        let Dispatch::Delivered(replay)=h.registry.dispatch(&ok_approve,&call()).await.unwrap() else { panic!() };
        assert_eq!(replay.result,res.result);
        assert_eq!(replay.result["requestId"],"req-allow");
        assert_eq!(replay.result["verdict"],"allow");
        assert_eq!(h.sender.frames().len(),seen);

        // The D23 lease still exists, but D25 can no longer accept this card.
        h.seed(&format!("INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,status,team_held,created_at,expires_at)
            VALUES(app.current_wid(),'req-expired','dev-1:pi:s1','permission','Bash','{sum_enc}','pending',true,1,2);
            INSERT INTO app.bot_cli_approvals VALUES(app.current_wid(),'dev-1:pi:s1','req-expired','bot-a','conv-a','{dispatch_id}','Bash',false,9999999999999,1,'held')")).await;
        let expired=h.seed_task_and_call("bot-a","conv-a","task-1","owner-sess","call-expired","cli.approve",
            &json!({"action":"cli.approve","key":"dev-1:pi:s1","requestId":"req-expired","verdict":"allow"}),Some("owner")).await;
        for _ in 0..2 {
            assert!(matches!(h.registry.dispatch(&expired,&call()).await.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
        }
        assert_eq!(h.sender.frames().len(),seen);
        h.seed("DO $$ BEGIN IF NOT EXISTS(SELECT FROM app.bot_cli_approvals WHERE request_id='req-expired' AND state='visible')
          THEN RAISE EXCEPTION 'lost handoff'; END IF; END $$").await;

        let esc_approve = h
            .seed_task_and_call(
                "bot-a",
                "conv-a",
                "task-1",
                "owner-sess",
                "call-app-esc",
                "cli.approve",
                &json!({"action":"cli.approve","key":"dev-1:pi:s1","requestId":"req-esc","verdict":"escalate","text":"高危操作"}),
                Some("owner"),
            )
            .await;
        let Dispatch::Delivered(res) = h.registry.dispatch(&esc_approve, &call()).await.unwrap() else {
            panic!("expected delivered");
        };
        assert_eq!(res.outcome, ToolOutcome::Succeeded, "{}", res.result);
        assert_eq!(res.result["escalated"], true);

        let idle=json!([{"engine":"pi","nativeId":"s1","cwd":"/repo/1","configDir":"","state":"idle","title":"Work","lastActivityAt":500}]);
        h.seed_sessions(idle.clone(), HashMap::from([("dev-1:pi:s1".into(),2)])).await;
        // Optional rework can continue an auto-closed dispatch past two rounds.
        h.seed(&format!(
            "UPDATE app.bot_cli_dispatches SET status='completed',result_reason='end',result_at=sent_at,rework_count=2
             WHERE wid=app.current_wid() AND id='{dispatch_id}';
             UPDATE app.cli_agent_requests SET status='resolved' WHERE wid=app.current_wid() AND session_key='dev-1:pi:s1';"
        ))
        .await;
        h.sender.push(SendBehavior::ConfirmReply(
            json!({"ok":true,"result":{"started":true,"turn":3,"delivery":"confirmed"}}),
        ));
        let rework_op = h
            .seed_task_and_call(
                "bot-a",
                "conv-a",
                "task-1",
                "owner-sess",
                "call-rev-rework",
                "cli.review",
                &json!({"action":"cli.review","key":"dev-1:pi:s1","dispatchId":dispatch_id,"verdict":"rework","text":"补测试"}),
                Some("owner"),
            )
            .await;
        let Dispatch::Delivered(res) = h.registry.dispatch(&rework_op, &call()).await.unwrap() else {
            panic!("expected delivered");
        };
        assert_eq!(res.outcome, ToolOutcome::Succeeded, "{}", res.result);
        assert_eq!(res.result["dispatchId"], dispatch_id);
        assert_eq!(res.result["reworks"], 3);
        h.seed_sessions(idle,HashMap::from([("dev-1:pi:s1".into(),3)])).await;

        // An explicit acknowledgement leaves the legacy result unchanged.
        h.seed(&format!(
            "UPDATE app.bot_cli_dispatches SET status='reviewing',result_reason='end',result_at=sent_at
             WHERE wid=app.current_wid() AND id='{dispatch_id}';"
        ))
        .await;
        let accept_op = h
            .seed_task_and_call(
                "bot-a",
                "conv-a",
                "task-1",
                "owner-sess",
                "call-rev-acc",
                "cli.review",
                &json!({"action":"cli.review","key":"dev-1:pi:s1","dispatchId":dispatch_id,"verdict":"accepted"}),
                Some("owner"),
            )
            .await;
        let Dispatch::Delivered(res) = h.registry.dispatch(&accept_op, &call()).await.unwrap() else {
            panic!("expected delivered");
        };
        assert_eq!(res.outcome, ToolOutcome::Succeeded, "{}", res.result);
        assert_eq!(res.result["status"], "completed");

        // 4. cli.send with UnknownEffect marks send_uncertain=true and blocks resend.
        h.sender.push(SendBehavior::Unknown);
        let send_unk = h
            .seed_task_and_call(
                "bot-a",
                "conv-a",
                "task-1",
                "owner-sess",
                "call-send-unk",
                "cli.send",
                &json!({"action":"cli.send","key":"dev-1:pi:s1","title":"不明确派活","text":"请做 B"}),
                Some("owner"),
            )
            .await;
        assert!(matches!(
            h.registry.dispatch(&send_unk, &call()).await.unwrap(),
            Dispatch::Unknown
        ));
        let attempts=h.sender.frames().len();
        assert!(matches!(h.registry.dispatch(&send_unk,&call()).await.unwrap(),Dispatch::Unknown));
        assert_eq!(attempts,h.sender.frames().len());
        let send_after_unk = h
            .seed_task_and_call(
                "bot-a",
                "conv-a",
                "task-1",
                "owner-sess",
                "call-send-after-unk",
                "cli.send",
                &json!({"action":"cli.send","key":"dev-1:pi:s1","text":"再发一次"}),
                Some("owner"),
            )
            .await;
        let Dispatch::Delivered(res) = h.registry.dispatch(&send_after_unk, &call()).await.unwrap()
        else {
            panic!("expected delivered conflict");
        };
        assert_eq!(res.outcome, ToolOutcome::Failed);
        assert!(res.result["error"].as_str().unwrap().contains("派活投递未确认"));

        // 5. Group ownership guards: group lead cannot cli.approve; private bot cannot cli.send/interrupt a group session.
        h.seed_group("grp-x", "bot-a", "bot-b", "root-x", "msg-x", "del-x", "task-gx", "bot-a", "conv-gx").await;
        h.seed(
            "INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,first_seen_at,updated_at)
             VALUES(app.current_wid(),'dev-1:pi:gx','dev-1','pi','gx','','/repo/gx','GX','idle',500,500,500);
             INSERT INTO app.group_cli_sessions(wid,session_key,group_id)
             VALUES(app.current_wid(),'dev-1:pi:gx','grp-x');",
        )
        .await;
        let grp_app = h
            .seed_task_and_call(
                "bot-a",
                "conv-gx",
                "task-gx",
                "owner-sess",
                "call-grp-app",
                "cli.approve",
                &json!({"action":"cli.approve","key":"dev-1:pi:gx","requestId":"req-x","verdict":"allow"}),
                None,
            )
            .await;
        let Dispatch::Delivered(res) = h.registry.dispatch(&grp_app, &call()).await.unwrap() else {
            panic!("expected delivered failure");
        };
        assert_eq!(res.outcome, ToolOutcome::Failed);
        assert_eq!(res.result["error"], "群协作的权限请求只能由主人处理");

        let priv_on_grp = h
            .seed_task_and_call(
                "bot-a",
                "conv-a",
                "task-1",
                "owner-sess",
                "call-priv-on-grp",
                "cli.interrupt",
                &json!({"action":"cli.interrupt","key":"dev-1:pi:gx"}),
                Some("owner"),
            )
            .await;
        let Dispatch::Delivered(res) = h.registry.dispatch(&priv_on_grp, &call()).await.unwrap()
        else {
            panic!("expected delivered failure");
        };
        assert_eq!(res.outcome, ToolOutcome::Failed);
        assert_eq!(res.result["error"], "这是群协作会话，请交给本群负责助手");

        // 6. cli.interrupt: confirmed succeeds; UnknownEffect returns Dispatch::Unknown.
        h.sender.push(SendBehavior::ConfirmReply(
            json!({"ok":true,"result":{"outcome":"interrupted"}}),
        ));
        let int_op = h
            .seed_task_and_call(
                "bot-a",
                "conv-a",
                "task-1",
                "owner-sess",
                "call-int-1",
                "cli.interrupt",
                &json!({"action":"cli.interrupt","key":"dev-1:pi:s1"}),
                Some("owner"),
            )
            .await;
        let Dispatch::Delivered(res) = h.registry.dispatch(&int_op, &call()).await.unwrap() else {
            panic!("expected delivered");
        };
        assert_eq!(res.outcome, ToolOutcome::Succeeded, "{}", res.result);
        assert_eq!(res.result["interrupted"], true);

        h.sender.push(SendBehavior::Unknown);
        let int_unk = h
            .seed_task_and_call(
                "bot-a",
                "conv-a",
                "task-1",
                "owner-sess",
                "call-int-unk",
                "cli.interrupt",
                &json!({"action":"cli.interrupt","key":"dev-1:pi:s1"}),
                Some("owner"),
            )
            .await;
        assert!(matches!(
            h.registry.dispatch(&int_unk, &call()).await.unwrap(),
            Dispatch::Unknown
        ));
    })
    .await;
}

#[derive(Default)]
struct LocalImages {
    edge: Option<(PgStore, WorkspaceContext)>,
    fail_on: usize,
    before_register: Option<Arc<Barrier>>,
    stall_first: bool,
    revocations: Mutex<Vec<String>>,
    offline: std::sync::atomic::AtomicBool,
    gate: Option<Arc<Barrier>>,
    count: std::sync::atomic::AtomicUsize,
    fail: std::sync::atomic::AtomicBool,
}
impl crate::domains::cli_sessions::Resources for LocalImages {
    fn register<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        kind: &'static str,
        digest: String,
        expires: i64,
        c: &'a Call,
    ) -> Pending<'a, ()> {
        let n = self.count.fetch_add(1, Ordering::SeqCst) + 1;
        let fail = self.fail.load(Ordering::SeqCst) || n == self.fail_on;
        Box::pin(async move {
            if n == 1
                && let Some(barrier) = &self.before_register
            {
                barrier.stop().await;
            }
            if let Some((edge, auth)) = &self.edge {
                use core_wire::internal::{RouteTarget, Target};
                let fence = auth.claim(edge, c).await?;
                let mut tx = edge.write(auth, &fence).await?;
                let resource = core_store::domains::identity::Resource {
                    destination: RouteTarget {
                        wid: ctx.wid(),
                        target: Target::Workspace,
                    },
                    version: expires,
                    principal: format!("cli_image:{digest}"),
                };
                assert_eq!(kind, "cli_image");
                assert!(
                    digest.len() == 64
                        && digest
                            .bytes()
                            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
                );
                if let Ok(old) = tx.resource_route(kind, &digest).await {
                    if old.destination != resource.destination
                        || old.principal != resource.principal
                    {
                        return Err(CoreError::Forbidden);
                    }
                    if old.version >= expires {
                        return Ok(());
                    }
                }
                tx.register_resource(kind, &digest, &resource, expires)
                    .await?;
                tx.commit().await?;
            }
            if let Some(gate) = &self.gate {
                gate.stop().await;
            }
            if fail {
                Err(CoreError::UnknownEffect)
            } else {
                Ok(())
            }
        })
    }
    fn revoke_image<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        digest: String,
        c: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            let first = {
                let mut sent = self.revocations.lock().unwrap();
                sent.push(digest.clone());
                sent.len() == 1
            };
            if first && self.stall_first {
                return std::future::pending().await;
            }
            if self.offline.load(Ordering::SeqCst) {
                return Err(CoreError::Busy);
            }
            if let Some((edge, auth)) = &self.edge {
                let fence = auth.claim(edge, c).await?;
                let mut tx = edge.write(auth, &fence).await?;
                let old = tx.resource_route("cli_image", &digest).await?;
                if old.destination.wid != ctx.wid()
                    || old.destination.target != core_wire::internal::Target::Workspace
                    || old.principal != format!("cli_image:{digest}")
                {
                    return Err(CoreError::Forbidden);
                }
                tx.revoke_resource("cli_image", &digest, ctx.wid()).await?;
                tx.commit().await?;
                return Ok(());
            }
            Err(CoreError::MissingService)
        })
    }
    fn origin(&self, device: &str) -> Result<String> {
        assert_eq!(device, "dev-1");
        Ok("https://media.invalid".into())
    }
    fn object(&self, _: &str) -> Result<String> {
        Err(CoreError::Forbidden)
    }
    fn form(&self, _: &str, _: usize, _: i64) -> Result<Option<(String, Value)>> {
        Err(CoreError::Forbidden)
    }
    fn prefix<'a>(
        &'a self,
        _: &'a str,
        _: usize,
        _: usize,
        _: &'a Call,
    ) -> Pending<'a, (Vec<u8>, String)> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn get<'a>(
        &'a self,
        _: &'a str,
        _: usize,
        _: Option<&'a str>,
        _: &'a Call,
    ) -> Pending<'a, (Vec<u8>, String)> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}

#[tokio::test]
async fn team_lead_uses_private_media_once_and_group_cannot_borrow_it() {
    isolated(|db|async move{
        let h=Harness::new(db).await;
        h.seed_bot("bot-a","Alpha","conv-a").await;
        h.seed_bot("bot-b","Beta","conv-b").await;
        let images=Arc::new(LocalImages::default());
        h.hub.bind_files(crate::domains::cli_sessions::Files::new(images.clone(),&[7;32]).unwrap()).unwrap();
        h.seed_sessions(json!([{"engine":"pi","nativeId":"lead","cwd":"/demo","configDir":"","title":"Lead","state":"idle","lastActivityAt":500}]),HashMap::new()).await;
        let start=h.seed_task_and_call("bot-a","conv-a","task-a","owner-sess","lead-start","cli.start",
            &json!({"action":"cli.start","cwd":"/demo","deviceId":"dev-1","engine":"pi","team":true}),Some("owner")).await;
        h.sender.push(SendBehavior::ConfirmReply(json!({"ok":true,"result":{"ref":"pi:lead"}})));
        let Dispatch::Delivered(d)=h.registry.dispatch(&start,&call()).await.unwrap() else {panic!()};
        assert_eq!(d.outcome,ToolOutcome::Succeeded,"{}",d.result);
        assert!(h.sender.frames()[0].2["args"].get("team").is_none());
        let ct=h.cli.as_ref().files.key.encrypt("iVBORw0KGgo=").unwrap();
        h.seed(&format!("INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at)
          VALUES(app.current_wid(),'pic','bot-a','owner-sess','demo.png','image/png',8,1);
          INSERT INTO app.attachment_bytes(wid,id,ciphertext) VALUES(app.current_wid(),'pic','{ct}');
          INSERT INTO app.transcript(wid,id,conversation_id,task_id,role,content,source_key,created_at)
          VALUES(app.current_wid(),'picture','conv-a','task-a','assistant','![demo](/api/attachments/pic)','image:picture',1)")).await;
        h.seed_group("grp","bot-a","bot-b","root","msg","del","task-g","bot-a","conv-g").await;
        h.seed("INSERT INTO app.group_cli_sessions VALUES(app.current_wid(),'dev-1:pi:group','grp')").await;
        let group=h.seed_task_and_call("bot-a","conv-g","task-g","owner-sess","no-files","cli.send",
            &json!({"action":"cli.send","key":"dev-1:pi:group","title":"group","text":"go","attachmentIds":["pic"]}),None).await;
        let Dispatch::Delivered(denied)=h.registry.dispatch(&group,&call()).await.unwrap() else{panic!()};
        assert_eq!(denied.result["error"],"群派活不能引用私聊或待办附件");
        assert_eq!(h.sender.frames().len(),1);
        let send=h.seed_task_and_call("bot-a","conv-a","task-a","owner-sess","lead-send","cli.send",
            &json!({"action":"cli.send","key":"dev-1:pi:lead","text":"go ![demo](/api/attachments/pic)","attachmentIds":["pic"],"title":"work","team":[{"role":"审查","engine":"codex"}]}),Some("owner")).await;
        h.sender.push(SendBehavior::ConfirmReply(json!({"ok":true,"result":{"started":true,"turn":1,"delivery":"confirmed"}})));
        let Dispatch::Delivered(r)=h.registry.dispatch(&send,&call()).await.unwrap() else{panic!()};
        assert_eq!(r.outcome,ToolOutcome::Succeeded,"{}",r.result);
        assert_eq!(r.result["attachedImages"],1);
        let frames=h.sender.frames();
        let wire=frames[1].2["args"]["text"].as_str().unwrap();
        assert!(wire.contains("--review codex") && wire.contains("https://media.invalid/api/cli-agents/images/"));
        assert!(!wire.contains("/api/attachments/"));
        assert_eq!(wire.matches("?ticket=").count(),1);
        bridge::check_wire(&h,wire,true).await;
        assert_eq!(images.count.load(std::sync::atomic::Ordering::SeqCst),1);
    }).await;
}

#[tokio::test]
async fn private_media_binding_failure_and_replay_do_not_resend() {
    use std::sync::atomic::Ordering::SeqCst;
    isolated(|db|async move {
        let h=Harness::new(db).await;
        h.seed_bot("bot-a","Alpha","conv-a").await;
        let key="dev-1:pi:lead";
        h.seed_sessions(json!([{"engine":"pi","nativeId":"lead","cwd":"/demo","configDir":"","title":"Lead","state":"idle","lastActivityAt":500}]),HashMap::new()).await;
        let args=json!({"action":"cli.send","key":key,"text":"inspect","attachmentIds":["pic"],"title":"show"});
        let send=h.seed_task_and_call("bot-a","conv-a","task-a","owner-sess","media","cli.send",&args,Some("owner")).await;
        let ct=h.cli.as_ref().files.key.encrypt("iVBORw0KGgo=").unwrap();
        h.seed(&format!("INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at)
          VALUES(app.current_wid(),'pic','bot-a','owner-sess','demo.png','image/png',8,1);
          INSERT INTO app.attachment_bytes(wid,id,ciphertext) VALUES(app.current_wid(),'pic','{ct}');
          INSERT INTO app.transcript(wid,id,conversation_id,task_id,role,content,source_key,created_at)
          VALUES(app.current_wid(),'pic-msg','conv-a','task-a','assistant','![picture](/api/attachments/pic)','image:pic',1)")).await;
        assert!(matches!(h.registry.dispatch(&send,&call()).await.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
        assert!(h.sender.frames().is_empty());
        let images=Arc::new(LocalImages::default());
        images.fail.store(true,SeqCst);
        h.hub.bind_files(crate::domains::cli_sessions::Files::new(images.clone(),&[8;32]).unwrap()).unwrap();
        for _ in 0..2 {
            let Dispatch::Delivered(r)=h.registry.dispatch(&send,&call()).await.unwrap() else{panic!("registration failed before admission")};
            assert_eq!(r.outcome,ToolOutcome::Failed,"{}",r.result);
        }
        assert_eq!(images.count.load(SeqCst),1);
        assert!(h.sender.frames().is_empty());
        h.seed("DO $$ BEGIN IF EXISTS(SELECT FROM app.outbox WHERE kind='cli.team' AND state IN ('ready','sending','unknown','claimed'))
           OR EXISTS(SELECT FROM app.bot_cli_dispatches WHERE status='running')
           OR NOT EXISTS(SELECT FROM app.cli_agent_outbox WHERE status='withdrawn' AND error_code='not_sent')
           OR NOT EXISTS(SELECT FROM app.attachment_bytes WHERE id='pic')
           THEN RAISE EXCEPTION 'unsettled or lost attachment'; END IF; END $$").await;
        images.fail.store(false,SeqCst);
        let next=h.seed_task_and_call("bot-a","conv-a","task-a","owner-sess","media-next","cli.send",&args,Some("owner")).await;
        h.sender.push(SendBehavior::Unknown);
        for _ in 0..2 {
            assert!(matches!(h.registry.dispatch(&next,&call()).await.unwrap(),Dispatch::Unknown));
        }
        assert_eq!(images.count.load(SeqCst),2);
        let frames=h.sender.frames();
        assert_eq!(frames.len(),1);
        let wire=frames[0].2["args"]["text"].as_str().unwrap();
        assert!(wire.contains("?ticket="));
        bridge::check_wire(&h,wire,true).await;
        let mut read=h.store.read(&h.job).await.unwrap();
        let q=read.cli_queue(key,&h.cipher).await.unwrap();
        drop(read);
        let private=q["entries"][0]["text"].as_str().unwrap();
        assert!(private.contains("](/api/cli-agents/images/") && !private.contains("?ticket="));
        // An arbitrary model path, including a previously signed one, is not proof of ownership.
        for (id,text) in [("raw",private),("signed",wire)] {
            let op=h.seed_task_and_call("bot-a","conv-a","task-a","owner-sess",id,"cli.send",
                &json!({"action":"cli.send","key":key,"text":text}),Some("owner")).await;
            let Dispatch::Delivered(r)=h.registry.dispatch(&op,&call()).await.unwrap() else{panic!()};
            assert_eq!(r.outcome,ToolOutcome::Failed);
            assert!(r.result["error"].as_str().unwrap().contains("会话图片"),"{}",r.result);
        }
        // An admitted write and a missing report cannot be converted into a rejection.
        let op_id=frames[0].2["opId"].as_str().unwrap();
        let next_socket=Uuid::new_v4();
        h.seed(&format!("UPDATE app.devices SET connection='{next_socket}' WHERE id='dev-1'")).await;
        let fence=h.job.claim(&h.store,&call()).await.unwrap();
        let mut tx=h.store.write(&h.job,&fence).await.unwrap();
        tx.cli_link("dev-1",next_socket).await.unwrap();
        tx.cli_missing("dev-1",&[(op_id.to_owned(),"missing_local_record".into())]).await.unwrap();
        tx.cli_unsent(op_id,h.socket,&h.cipher).await.unwrap();
        assert_eq!(tx.cli_op_status(op_id).await.unwrap().as_deref(),Some("unknown"));
        assert!(tx.cli_reply("dev-1",&json!({"opId":op_id,"ok":true,"result":{"started":true,"turn":1,"delivery":"confirmed"}}),&h.cipher).await.unwrap());
        assert!(!tx.cli_rejected_before_write(op_id,h.socket,&h.cipher).await.unwrap());
        assert_eq!(tx.cli_op_status(op_id).await.unwrap().as_deref(),Some("succeeded"));
        tx.commit().await.unwrap();
        // Both rows still physically exist in the D07 erasure window.
        h.seed("INSERT INTO app.transcript(wid,id,conversation_id,task_id,role,content,source_key,created_at)
          VALUES(app.current_wid(),'auto-msg','conv-a','task-a','user','[picture](/api/attachments/pic)','input:auto',2)").await;
        assert_eq!(h.store.read(&h.job).await.unwrap().bot_cli_context_ids("task-a","bot-a").await.unwrap(),["pic"]);
        h.seed("INSERT INTO app.chat_transcript_erase(wid,transcript_id,message_id) VALUES
          (app.current_wid(),'pic-msg','revoked'),(app.current_wid(),'auto-msg','withdrawn')").await;
        let mut read=h.store.read(&h.job).await.unwrap();
        assert!(read.bot_cli_context_ids("task-a","bot-a").await.unwrap().is_empty());
        assert!(read.bot_cli_file("pic","bot-a","task-a").await.unwrap().is_none());
        drop(read);
        let removed=h.seed_task_and_call("bot-a","conv-a","task-a","owner-sess","removed","cli.send",&args,Some("owner")).await;
        let Dispatch::Delivered(r)=h.registry.dispatch(&removed,&call()).await.unwrap() else{panic!()};
        assert_eq!(r.result["error"],"附件不存在或不可访问");
        assert_eq!(h.sender.frames().len(),1);
        assert_eq!(images.count.load(SeqCst),2);
        h.seed("DELETE FROM app.transcript WHERE id='pic-msg'").await;
        assert!(h.store.read(&h.job).await.unwrap().bot_cli_file("pic","bot-a","task-a").await.unwrap().is_none());
    }).await;
}

#[tokio::test]
async fn withdrawing_during_ticket_registration_blocks_the_original_frame() {
    isolated(|db| async move {
        let h=Harness::new(db).await;
        h.seed_bot("bot-a","Alpha","conv-a").await;
        let key="dev-1:pi:lead";
        let gate=Arc::new(Barrier::default());
        let resources=Arc::new(LocalImages{gate:Some(gate.clone()),..Default::default()});
        h.hub.bind_files(crate::domains::cli_sessions::Files::new(resources,&[7;32]).unwrap()).unwrap();
        h.seed_sessions(json!([{"engine":"pi","nativeId":"lead","cwd":"/demo","configDir":"","title":"Lead","state":"idle","lastActivityAt":500}]),HashMap::new()).await;
        let send=h.seed_task_and_call("bot-a","conv-a","task-a","owner-sess","mid","cli.send",
           &json!({"action":"cli.send","key":key,"text":"go","attachmentIds":["pic"],"title":"test"}),Some("owner")).await;
        let ct=h.cli.as_ref().files.key.encrypt("iVBORw0KGgo=").unwrap();
        h.seed(&format!("INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at)
           VALUES(app.current_wid(),'pic','bot-a','owner-sess','demo.png','image/png',8,1);
           INSERT INTO app.attachment_bytes(wid,id,ciphertext) VALUES(app.current_wid(),'pic','{ct}');
           INSERT INTO app.transcript(wid,id,conversation_id,task_id,role,content,source_key,created_at)
           VALUES(app.current_wid(),'picture','conv-a','task-a','assistant','![demo](/api/attachments/pic)','image:picture',1)")).await;
        let ctx=call();
        let (result,())=tokio::join!(h.registry.dispatch(&send,&ctx),async{
            gate.wait().await;
            h.seed("INSERT INTO app.chat_transcript_erase(wid,transcript_id,message_id) VALUES(app.current_wid(),'picture','withdrawn')").await;
            gate.resume.notify_one();
        });
        assert!(matches!(result.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
        assert!(h.sender.frames().is_empty());
        let (owner,_gateway)=bridge::reader(&h).await;
        bridge::rejected(&h,&owner,1).await;
        h.seed("DO $$ BEGIN IF EXISTS(SELECT FROM app.bot_cli_dispatches WHERE status='running')
           OR NOT EXISTS(SELECT FROM app.cli_agent_outbox WHERE status='withdrawn' AND error_code='not_sent')
           THEN RAISE EXCEPTION 'withdrawal did not release both claims'; END IF; END $$").await;
    }).await;
}

#[tokio::test]
async fn cli_group_requires_active_membership_even_without_owner_projection() {
    isolated(|db|async move {
        let h=Harness::new(db).await;
        h.seed_bot("bot-a","Alpha","main").await;
        h.seed_bot("bot-b","Beta","other").await;
        h.seed_group("grp","bot-a","bot-b","root","msg","del","gt","bot-a","group-conv").await;
        h.seed_sessions(json!([{"engine":"pi","nativeId":"team","cwd":"/repo","configDir":"","state":"idle","title":"Team","lastActivityAt":500}]),HashMap::new()).await;
        h.seed("INSERT INTO app.group_cli_sessions(wid,session_key,group_id) VALUES(app.current_wid(),'dev-1:pi:team','grp');
            DELETE FROM app.user_sessions WHERE id='owner-sess'").await;
        let list=h.seed_task_and_call("bot-a","group-conv","gt","owner-sess","list","cli.list",&json!({"action":"cli.list"}),None).await;
        let send=h.seed_task_and_call("bot-a","group-conv","gt","owner-sess","send","cli.send",
            &json!({"action":"cli.send","key":"dev-1:pi:team","title":"test","text":"go"}),None).await;
        assert_eq!(super::list(h.cli.as_ref(),&list,&call()).await.unwrap()["total"],1);
        for change in ["UPDATE app.memberships SET status='revoked'","DELETE FROM app.memberships"] {
            h.seed(change).await;
            for op in [&list,&send] {
                assert!(matches!(h.registry.dispatch(op,&call()).await.unwrap(),Dispatch::Delivered(r)
                    if r.outcome==ToolOutcome::Failed && r.result.get("sessions").is_none()));
            }
            assert!(h.sender.frames().is_empty());
            h.seed("DO $$ BEGIN IF EXISTS(SELECT FROM app.cli_agent_ops) OR EXISTS(SELECT FROM app.bot_cli_dispatches)
                OR EXISTS(SELECT FROM app.cli_agent_outbox) THEN RAISE EXCEPTION 'membership bypass'; END IF; END $$").await;
        }
    }).await
}

async fn cli_owner(wid: Uuid) -> WorkspaceContext {
    use core_domain::access::{
        Grant, GrantVerifier, Principal, Session, SignedEnvelope, Verification,
    };
    use core_domain::ports::Authorize;
    use core_wire::{
        internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
        public::RouteId,
    };
    struct Owner(Uuid);
    impl GrantVerifier for Owner {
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
                    id: "owner-sess".into(),
                    version: 1,
                }),
            ))
        }
    }
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: Some("owner-sess".into()),
        session_version: Some(1),
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "test".into(),
    })
    .unwrap();
    Owner(wid)
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: b"fixture",
            },
            "POST",
            RouteId("/fixture"),
            &call(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn cli_consent_requested_after_preparation_survives_and_can_be_denied_once() {
    isolated(|db|async move {
        let h=Harness::new(db).await;
        h.seed_bot("bot-a","Alpha","main").await;
        h.seed_bot("bot-b","Beta","other").await;
        h.seed_bot("outside","New","outside-conv").await;
        h.seed_group("grp","bot-a","bot-b","root","msg","del","gt","bot-a","group-conv").await;
        h.seed_sessions(json!([{"engine":"pi","nativeId":"team","cwd":"/repo","configDir":"","state":"idle","title":"Team","lastActivityAt":500}]),HashMap::new()).await;
        h.seed("INSERT INTO app.group_cli_sessions(wid,session_key,group_id) VALUES(app.current_wid(),'dev-1:pi:team','grp')").await;
        let args=json!({"action":"cli.send","key":"dev-1:pi:team","title":"assignment","text":"go"});
        let send=h.seed_task_and_call("bot-a","group-conv","gt","owner-sess","send","cli.send",&args,None).await;
        let services=h.cli.as_ref();
        let prior=dispatch::load_call_info(services,&send,&call(),None).await.unwrap();
        h.seed("INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at)
            VALUES(app.current_wid(),'outside','muse',repeat('a',64),1,1);
            INSERT INTO app.group_members(wid,group_id,bot_id,position,manager) VALUES(app.current_wid(),'grp','outside',2,0)").await;
        for _ in 0..2 {
            let result=dispatch::send_or_review(services,&send,&call(),&prior,args.clone()).await.unwrap();
            assert!(matches!(result,Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed && r.result["error"].as_str().is_some_and(|s|s.contains("等主人确认"))));
        }
        h.seed("DO $$ BEGIN IF (SELECT count(*) FROM app.group_dispatch_waits)<>1
             OR EXISTS(SELECT FROM app.bot_cli_dispatches) OR EXISTS(SELECT FROM app.cli_agent_ops)
             OR EXISTS(SELECT FROM app.cli_agent_outbox) THEN RAISE EXCEPTION 'missing wait or premature send'; END IF; END $$").await;
        let owner=cli_owner(h.db.wid).await;
        let fence=owner.claim(&h.store,&call()).await.unwrap();
        let mut tx=h.store.write(&owner,&fence).await.unwrap();
        let port=h.workspace.bridge();
        let groups=core_store::domains::groups::Services{port:&port,key:&h.workspace.vault};
        tx.group_command(&groups,"dispatch-consent",&json!({"groupId":"grp","allow":false})).await.unwrap();
        tx.commit().await.unwrap();
        assert!(matches!(h.registry.dispatch(&send,&call()).await.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Failed));
        assert!(h.sender.frames().is_empty());
        h.seed("DO $$ BEGIN IF EXISTS(SELECT FROM app.group_dispatch_waits)
            OR EXISTS(SELECT FROM app.cli_agent_ops) OR (SELECT dispatch_consent FROM app.native_groups WHERE id='grp') IS DISTINCT FROM 0
            THEN RAISE EXCEPTION 'denial not final'; END IF; END $$").await;
    }).await
}

#[tokio::test]
async fn cli_explicit_prior_private_attachment_is_never_automatic_or_cross_session() {
    isolated(|db|async move{
        let h=Harness::new(db).await;
        h.seed_bot("bot-a","Alpha","conv-a").await;
        h.seed_sessions(json!([{"engine":"pi","nativeId":"s","cwd":"/repo","configDir":"","state":"idle","title":"Work","lastActivityAt":500}]),HashMap::new()).await;
        let key="dev-1:pi:s";
        let args=json!({"action":"cli.send","title":"assign","key":key,"text":"go","attachmentIds":["previous"]});
        let op=h.seed_task_and_call("bot-a","conv-a","now","owner-sess","explicit","cli.send",&args,Some("owner")).await;
        let services=h.cli.as_ref();
        let cipher=services.files.key.encrypt("iVBORw0KGgo=").unwrap();
        h.seed(&format!("INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,workspace_id,created_at,ended_at,deadline_at,authorized_session_id,initiated_by_session_id)
            VALUES(app.current_wid(),'before','bot-a','local-owner','conv-a','succeeded','personal',1,2,3,'owner-sess','owner-sess');
            INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key) VALUES(app.current_wid(),'before','bot-a','owner','before');
            INSERT INTO app.inbox(wid,bot_id,owner_id) VALUES(app.current_wid(),'bot-a','local-owner');
            INSERT INTO app.message(wid,id,bot_id,owner_id,workspace_id,task_id,conversation_id,seq,role,kind,source_key,content,created_ms)
            VALUES(app.current_wid(),'orig','bot-a','local-owner','personal','before','conv-a',1,'user','message','agent-input:bot-a:old','[image](/api/attachments/previous)',1);
            UPDATE app.inbox SET next_seq=2 WHERE bot_id='bot-a';
            INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,message_id,name,mime,size,created_at)
            VALUES(app.current_wid(),'previous','bot-a','owner-sess','orig','test.png','image/png',8,1);
            INSERT INTO app.attachment_bytes(wid,id,ciphertext) VALUES(app.current_wid(),'previous','{cipher}')")).await;
        let images=Arc::new(LocalImages::default());
        h.hub.bind_files(crate::domains::cli_sessions::Files::new(images,&[9;32]).unwrap()).unwrap();
        let info=dispatch::load_call_info(services,&op,&call(),None).await.unwrap();
        let mut auto=args.clone();
        auto.as_object_mut().unwrap().remove("attachmentIds");
        assert!(media::prepare(services,&info,&auto,&call()).await.unwrap().ids.is_empty());
        auto["text"]=json!("[image](/api/attachments/previous)");
        assert_eq!(media::prepare(services,&info,&auto,&call()).await.unwrap().ids,["previous"]);
        assert!(h.store.read(&h.job).await.unwrap().bot_cli_file("previous","bot-a","now").await.unwrap().is_none());
        h.seed("UPDATE app.tasks SET authorized_session_id='different' WHERE id='before'").await;
        assert!(media::prepare(services,&info,&args,&call()).await.is_err());
        h.seed("UPDATE app.tasks SET authorized_session_id='owner-sess' WHERE id='before'").await;
        h.sender.push(SendBehavior::ConfirmReply(json!({"ok":true,"result":{"started":true,"turn":1,"delivery":"confirmed"}})));
        assert!(matches!(h.registry.dispatch(&op,&call()).await.unwrap(),Dispatch::Delivered(r) if r.outcome==ToolOutcome::Succeeded));
        assert!(h.sender.frames()[0].2["args"]["text"].as_str().unwrap().contains("?ticket="));
        h.seed("UPDATE app.message SET deleted_ms=5 WHERE id='orig'").await;
        assert!(media::prepare(services,&info,&args,&call()).await.is_err());
    }).await
}
