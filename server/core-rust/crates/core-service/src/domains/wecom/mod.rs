//! W owns the long connection. A receiver snapshot is never rebound to a later configuration.
use crate::http::{ApiError, AppState, LegacyJson, Required, Route, Timeout, jobs, legacy};
use axum::{
    extract::State,
    http::Uri,
    response::Response,
    routing::{get, post},
};
use core_domain::{
    CoreError, Result,
    access::{Principal, WorkspaceContext, WriteFence},
    domains::{
        approvals::{Decision, Runtime, Via},
        vault::VaultKey,
        wecom::*,
    },
    legacy_crypto::WorkspaceCipher,
};
use core_store::{
    Store, WriteTx,
    domains::{conversations::Services, wecom::*},
    postgres::PgWrite,
};
use core_wire::public::LegacyResponse;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    sync::{Notify, Semaphore, mpsc, oneshot},
    task::JoinSet,
    time::{Instant, sleep, timeout},
};
use uuid::Uuid;
mod files;
mod receiver;
mod transport;
pub struct Wecom {
    pub registry: Arc<dyn Registry>,
    pub key: WorkspaceCipher,
    pub vault: VaultKey,
    pub chat: Arc<Services>,
    pub files: Arc<crate::domains::attachments::Files>,
    pub approvals: Arc<dyn Runtime<PgWrite>>,
    pub session: String,
    pub changed: Notify,
}
pub const ROUTES: &[Route] = &[
    Route::new("/api/wecom", Timeout::Normal, || get(list)),
    Route::new("/api/wecom/save", Timeout::Normal, || post(change)),
    Route::new("/api/wecom/bind/start", Timeout::Normal, || post(change)),
    Route::new("/api/wecom/toggle", Timeout::Normal, || post(change)),
    Route::new("/api/wecom/delete", Timeout::Normal, || post(change)),
];
fn owner(ctx: &WorkspaceContext) -> Result<()> {
    if matches!(ctx.principal(),Principal::User(id) if id=="local-owner") && ctx.session().is_some()
    {
        Ok(())
    } else {
        Err(CoreError::Forbidden)
    }
}
fn ok(body: Value) -> Response {
    legacy(LegacyResponse { status: 200, body })
}
async fn list(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
) -> std::result::Result<Response, ApiError> {
    owner(&ctx)?;
    let api = state.service::<Wecom>()?;
    Ok(ok(state
        .store()?
        .read(&ctx)
        .await?
        .wecom_state(&api.key)
        .await?))
}
async fn change(
    State(state): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    uri: Uri,
    body: LegacyJson<Value>,
) -> std::result::Result<Response, ApiError> {
    owner(&ctx)?;
    let d = body.value;
    let op = uri.path().rsplit('/').next().unwrap_or("");
    let api = state.service::<Wecom>()?;
    let db = state.store()?;
    let new = op == "save" && d["id"].is_null();
    let id = if new {
        Uuid::new_v4().to_string()
    } else {
        text(&d["id"], 100)?.into()
    };
    let prev = if new {
        Value::Null
    } else {
        db.read(&ctx).await?.wecom_app(&id).await?
    };
    if !new && prev["version"] != d["version"] {
        return Err(invalid(STALE).into());
    }
    let account = text(
        if new {
            &d["wecomBotId"]
        } else {
            &prev["wecom_bot_id"]
        },
        128,
    )?;
    if new && optional(&d["secret"], 512)?.is_empty() {
        return Err(invalid("请输入 Secret").into());
    }
    let claim = new || op == "toggle" && d["enabled"] == true;
    if claim {
        api.registry
            .update(ctx.wid(), "claim", account, &id)
            .await?
    }
    let mut tx = db.write(&ctx, &fence).await?;
    let result = tx
        .wecom_change(op, &id, &d, &api.key, api.chat.as_ref())
        .await;
    let value = match result {
        Ok(v) => v,
        Err(e) => {
            drop(tx);
            if new {
                let _ = api
                    .registry
                    .update(ctx.wid(), "release", account, &id)
                    .await;
            }
            return Err(e.into());
        }
    };
    tx.commit().await?;
    api.changed.notify_one();
    // Deletion enqueues a durable release. Only the supervisor knows
    // when the socket and all of its in-flight work have been dropped.
    Ok(ok(value))
}
pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: "wecom.channels",
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Every(Duration::from_secs(1)),
    stop: jobs::Stop::Drain(Duration::from_secs(5)),
    run: |run| Box::pin(supervise(run)),
}];
struct Channel {
    api: Arc<Wecom>,
    run: Arc<jobs::Run>,
    r: Receiver,
    slots: Arc<Semaphore>,
    downloads: Arc<Semaphore>,
}
impl Channel {
    async fn write(&self) -> Result<PgWrite> {
        self.run
            .state
            .store()?
            .write(&self.run.context, &self.run.fence)
            .await
    }
    async fn row(&self) -> Result<Value> {
        let row = self
            .run
            .state
            .store()?
            .read(&self.run.context)
            .await?
            .wecom_app(&self.r.id)
            .await?;
        if Receiver::from_row(&row)? != self.r
            || row["enabled"] != true
            || row["bot_status"] != "active"
        {
            return Err(invalid(CHANGED));
        }
        Ok(row)
    }
    async fn status(&self, status: &str, error: Option<&str>) -> Result<()> {
        let mut tx = self.write().await?;
        tx.wecom_status(&self.r, status, error).await?;
        tx.commit().await?;
        Ok(())
    }
    async fn run(&self) -> Result<()> {
        let mut failures = 0;
        let mut auth = 0;
        loop {
            let row = self.row().await?;
            let reg = |op| {
                self.api
                    .registry
                    .update(self.run.context.wid(), op, &self.r.account, &self.r.id)
            };
            let session = async {
                if row["verified_at"].is_number() {
                    reg("held").await?;
                } else {
                    reg("claim").await?;
                    reg("dial").await?;
                }
                self.row().await?;
                let secret = self.api.key.decrypt(s(&row["bot_secret"]))?;
                let socket = transport::connect(ENDPOINT, &self.r.account, &secret).await?;
                reg("verify").await?;
                self.status("connected", None).await?;
                failures = 0;
                auth = 0;
                let (out, requests) = mpsc::channel(32);
                let (events, input) = mpsc::channel(512);
                tokio::select! {
                    result=transport::pump(socket,events,requests)=>result,
                    result=self.process(input,out)=>result
                }
            }
            .await;
            if session == Err(CoreError::Conflict) {
                self.status("error", Some("此机器人已在其他位置连接"))
                    .await?;
                return std::future::pending().await;
            }
            if session == Err(CoreError::Unauthorized) {
                auth += 1
            }
            self.status(
                "error",
                Some("企业微信连接失败，请检查 BotID、Secret 和网络"),
            )
            .await?;
            if auth > 5 {
                return std::future::pending().await;
            }
            sleep(backoff(failures)).await;
            failures += 1;
        }
    }
}
async fn supervise(run: jobs::Run) -> Result<Option<Instant>> {
    let run = Arc::new(run);
    let api = run.state.service::<Wecom>()?;
    let db = run.state.store()?;
    let recover = matches!(run.phase, jobs::Phase::Recover);
    let mut workers = JoinSet::new();
    let mut active = HashMap::<String, (Receiver, tokio::task::AbortHandle)>::new();
    let slots = Arc::new(Semaphore::new(4));
    let mut prune = Instant::now();
    loop {
        if Instant::now() >= prune {
            loop {
                let mut tx = db.write(&run.context, &run.fence).await?;
                let more = tx.wecom_maintain(recover).await?;
                tx.commit().await?;
                if !more {
                    break;
                }
            }
            prune = Instant::now() + Duration::from_secs(3600);
        }
        let mut cursor = String::new();
        let mut desired = HashMap::new();
        loop {
            let page = db.read(&run.context).await?.wecom_page(&cursor).await?;
            for row in &page {
                cursor = s(&row["connector_id"]).into();
                let r = Receiver::from_row(row)?;
                // A disabled but verified BotID remains occupied after cutover.
                if recover && row["verified_at"].is_number() {
                    api.registry
                        .update(run.context.wid(), "held", &r.account, &r.id)
                        .await?;
                }
                if row["enabled"] != true {
                    continue;
                }
                if row["bot_status"] != "active" {
                    let mut tx = db.write(&run.context, &run.fence).await?;
                    tx.wecom_change(
                        "toggle",
                        &r.id,
                        &json!({"id":r.id,"version":r.version,"enabled":false}),
                        &api.key,
                        api.chat.as_ref(),
                    )
                    .await?;
                    tx.commit().await?;
                    continue;
                }
                if recover {
                    let mut tx = db.write(&run.context, &run.fence).await?;
                    tx.wecom_status(&r, "idle", None).await?;
                    tx.commit().await?;
                } else {
                    desired.insert(r.id.clone(), r);
                }
            }
            if page.len() < 64 {
                break;
            }
        }
        let mut stopping = std::collections::HashSet::new();
        active.retain(|id, (old, handle)| {
            if handle.is_finished() {
                return false;
            }
            if desired.get(id) == Some(old) {
                return true;
            }
            stopping.insert(handle.id());
            handle.abort();
            false
        });
        // Aborting a task only schedules cancellation. Join it before another
        // account can acquire its BotID or a replacement receiver can dial.
        while !stopping.is_empty() {
            let result = workers
                .join_next_with_id()
                .await
                .ok_or(CoreError::Internal)?;
            let id = match result {
                Ok((id, _)) => id,
                Err(e) => e.id(),
            };
            stopping.remove(&id);
        }
        while workers.try_join_next().is_some() {}
        let through = now();
        loop {
            let batch = db.read(&run.context).await?.wecom_releases(through).await?;
            for (id, bot) in &batch {
                // A delete can commit between reading the desired page and
                // reading releases. Retire that worker on the next iteration.
                let acknowledged = !desired.contains_key(id)
                    && matches!(
                        timeout(
                            Duration::from_secs(5),
                            api.registry.update(run.context.wid(), "release", bot, id)
                        )
                        .await,
                        Ok(Ok(()))
                    );
                let mut tx = db.write(&run.context, &run.fence).await?;
                tx.wecom_release_result(id, bot, acknowledged).await?;
                tx.commit().await?;
            }
            if batch.len() < 32 {
                break;
            }
        }
        if recover {
            return Ok(None);
        }
        for (id, r) in desired {
            active.entry(id).or_insert_with(|| {
                let c = Channel {
                    api: api.clone(),
                    r: r.clone(),
                    run: run.clone(),
                    slots: slots.clone(),
                    downloads: Arc::new(Semaphore::new(2)),
                };
                (r, workers.spawn(async move { c.run().await }))
            });
        }
        tokio::select! {
            _=run.stop.cancelled()=>{
                workers.shutdown().await;
                for (r,_) in active.values(){
                    let mut tx=db.write(&run.context,&run.fence).await?;
                    if tx.wecom_status(r,"idle",None).await.is_ok(){tx.commit().await?;}
                }
                return Ok(None)
            }
            _=api.changed.notified()=>(),
            _=sleep(Duration::from_secs(15))=>()
        }
    }
}
