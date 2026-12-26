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
    if new {
        let mut tx = db.write(&ctx, &fence).await?;
        if tx.wecom_retry_release(account).await? {
            tx.commit().await?;
            api.changed.notify_one();
            return Err(invalid("正在释放旧连接，请稍后重试").into());
        }
    } else if (op == "toggle" && d["enabled"] == true) || (op == "save" && prev["enabled"] == true)
    {
        // Only an explicit configuration change may restart an expired
        // provisional claim. Automatic reconnects never renew it.
        let check = if prev["verified_at"].is_number() {
            "held"
        } else {
            "available"
        };
        api.registry.update(ctx.wid(), check, account, &id).await?;
    }
    let mut committing = false;
    let result: Result<Value> = async {
        if new {
            api.registry
                .update(ctx.wid(), "claim", account, &id)
                .await?;
        }
        let mut tx = db.write(&ctx, &fence).await?;
        let value = tx
            .wecom_change(op, &id, &d, &api.key, api.chat.as_ref())
            .await?;
        committing = true;
        tx.commit().await?;
        Ok(value)
    }
    .await;
    let value = match result {
        Ok(value) => value,
        Err(e) => {
            if new && !committing {
                // The fresh UUID belongs only to this request. A lost commit
                // reply must not release an already verified connection.
                let _ = timeout(
                    Duration::from_secs(5),
                    api.registry.update(ctx.wid(), "cancel", account, &id),
                )
                .await;
            }
            return Err(e.into());
        }
    };
    api.changed.notify_one();
    // Deletion enqueues a durable release. Only the supervisor knows
    // when the socket and all of its in-flight work have been dropped.
    Ok(ok(value))
}
pub const JOBS: &[jobs::Job] = &[
    jobs::Job {
        name: "wecom.collect",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Every(Duration::from_secs(3)),
        stop: jobs::Stop::Cancel,
        run: |run| {
            Box::pin(async move {
                let db = run.state.store()?;
                loop {
                    let mut more = false;
                    for approvals in [true, false] {
                        if db
                            .read(&run.context)
                            .await?
                            .wecom_new_candidates(approvals)
                            .await?
                        {
                            let mut tx = db.write(&run.context, &run.fence).await?;
                            more |= tx.wecom_collect(approvals).await?;
                            tx.commit().await?;
                        }
                    }
                    if !more || run.stop.is_cancelled() {
                        return Ok(None);
                    }
                    tokio::task::yield_now().await;
                }
            })
        },
    },
    jobs::Job {
        name: "wecom.channels",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Every(Duration::from_secs(1)),
        stop: jobs::Stop::Drain(Duration::from_secs(5)),
        run: |run| Box::pin(supervise(run)),
    },
];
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
    async fn register(&self, result: ChannelResult<'_>) -> Result<()> {
        self.run
            .state
            .store()?
            .register_result(&self.run.context, &self.run.fence, &result)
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
                if row["request_claim"] == true {
                    let mut tx = self.write().await?;
                    let claim = tx.wecom_take_claim(&self.r).await?;
                    tx.commit().await?;
                    if claim {
                        reg("claim").await?
                    }
                }
                // G requires >30s remaining at dial. Bound preflight,
                // handshake and verify to 20s from before that check.
                // On timeout the socket drops before the lease can expire.
                let socket = timeout(Duration::from_secs(20), async {
                    if row["verified_at"].is_number() {
                        reg("held").await?
                    } else {
                        reg("dial").await?
                    }
                    self.row().await?;
                    let secret = self.api.key.decrypt(s(&row["bot_secret"]))?;
                    let socket = transport::connect(ENDPOINT, &self.r.account, &secret).await?;
                    reg("verify").await?;
                    Ok::<_, CoreError>(socket)
                })
                .await
                .map_err(|_| CoreError::Timeout)??;
                self.register(ChannelResult::Connected(&self.r)).await?;
                failures = 0;
                auth = 0;
                let (out, requests) = mpsc::channel(32);
                let (events, input) = mpsc::channel(512);
                let process = self.process(input, out, s(&row["name"]));
                tokio::pin!(process);
                tokio::select! {
                    result=transport::pump(socket,events,requests)=>{
                        // Dropping the pump closes queued requests. Allow a
                        // pending receipt to record whether writing started.
                        let _=timeout(Duration::from_secs(5),process).await;
                        result
                    },
                    result=&mut process=>result
                }
            }
            .await;
            if session == Err(CoreError::Conflict) || session == Err(invalid(DUPLICATE)) {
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
type Active = HashMap<String, (Receiver, tokio::task::AbortHandle)>;
async fn stop_obsolete(
    workers: &mut JoinSet<Result<()>>,
    active: &mut Active,
    desired: &HashMap<String, Receiver>,
) -> Result<()> {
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
    Ok(())
}
async fn supervise(run: jobs::Run) -> Result<Option<Instant>> {
    let mut workers = JoinSet::new();
    let result = manage(run, &mut workers).await;
    workers.shutdown().await;
    result
}
async fn manage(run: jobs::Run, workers: &mut JoinSet<Result<()>>) -> Result<Option<Instant>> {
    let run = Arc::new(run);
    let api = run.state.service::<Wecom>()?;
    let db = run.state.store()?;
    let recover = matches!(run.phase, jobs::Phase::Recover);
    let mut active = HashMap::<String, (Receiver, tokio::task::AbortHandle)>::new();
    let slots = Arc::new(Semaphore::new(4));
    let mut prune = Instant::now();
    let mut audit = Instant::now();
    let mut after = String::new();
    loop {
        let pass: Result<bool> = async {
            if Instant::now() >= prune {
                loop {
                    let mut tx = db.write(&run.context, &run.fence).await?;
                    let more = tx.wecom_maintain(recover).await?;
                    tx.commit().await?;
                    if !more {
                        break;
                    }
                }
                prune = Instant::now() + Duration::from_secs(60);
            }
            let mut cursor = String::new();
            let mut desired = HashMap::new();
            loop {
                let page = db.read(&run.context).await?.wecom_page(&cursor).await?;
                for row in &page {
                    cursor = s(&row["connector_id"]).into();
                    let r = Receiver::from_row(row)?;
                    // Verified registrations are seeded by G even when disabled.
                    // Each worker checks its own registration before every dial.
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
            stop_obsolete(workers, &mut active, &desired).await?;
            if recover {
                return Ok(false);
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
            if Instant::now() >= audit {
                let page = timeout(
                    Duration::from_secs(5),
                    api.registry.verified(run.context.wid(), &after),
                )
                .await;
                audit = Instant::now() + Duration::from_secs(900);
                if let Ok(Ok(rows)) = page {
                    for (bot, id) in &rows {
                        let mut tx = db.write(&run.context, &run.fence).await?;
                        tx.wecom_reconcile(bot, id).await?;
                        tx.commit().await?;
                    }
                    if rows.len() == 64
                        && let Some((bot, _)) = rows.last()
                        && bot > &after
                    {
                        after = bot.clone();
                        audit = Instant::now();
                        api.changed.notify_one();
                    } else {
                        after.clear()
                    }
                }
            }
            // Do not delay starting other receivers on an offline release.
            // Bound a whole page by one network timeout, then rescan desired
            // receivers before the next page to honor concurrent deletions.
            let through = now();
            let batch = db.read(&run.context).await?.wecom_releases(through).await?;
            let replies = futures_util::future::join_all(batch.iter().map(|(id, bot)| {
                let api = &api;
                let wid = run.context.wid();
                let stopped = !active.contains_key(id);
                async move {
                    let acknowledged = stopped
                        && matches!(
                            timeout(
                                Duration::from_secs(5),
                                api.registry.update(wid, "release", bot, id)
                            )
                            .await,
                            Ok(Ok(()))
                        );
                    (id, bot, acknowledged)
                }
            }))
            .await;
            for (id, bot, acknowledged) in replies {
                db.register_result(
                    &run.context,
                    &run.fence,
                    &ChannelResult::Release {
                        connector: id,
                        bot,
                        acknowledged,
                        through,
                    },
                )
                .await?;
            }
            Ok(batch.len() == 32)
        }
        .await;
        match pass {
            Ok(_) if recover => return Ok(None),
            Ok(true) if !run.stop.is_cancelled() => continue,
            // A failed read is not an empty desired set. Retain workers
            // and retry with a fresh snapshot on the next supervisor pass.
            Err(CoreError::Busy | CoreError::Timeout) if !recover => (),
            Err(e) => return Err(e),
            _ => (),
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

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn replacement_waits_for_socket_drop_without_stopping_other_bots() {
        let mut workers = JoinSet::new();
        let mut active = Active::new();
        let mut desired = HashMap::new();
        let mut closed = Vec::new();
        for id in ["replace", "keep"] {
            let mut r = Receiver {
                id: id.into(),
                bot: "assistant".into(),
                account: id.into(),
                generation: 1,
                version: 1,
            };
            let (tx, rx) = oneshot::channel::<()>();
            closed.push(rx);
            let handle = workers.spawn(async move {
                let _socket = tx;
                std::future::pending::<Result<()>>().await
            });
            active.insert(id.into(), (r.clone(), handle));
            if id == "replace" {
                r.version += 1;
            }
            desired.insert(id.into(), r);
        }
        stop_obsolete(&mut workers, &mut active, &desired)
            .await
            .unwrap();
        assert!(matches!(
            closed[0].try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        assert!(matches!(
            closed[1].try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(!active.contains_key("replace"));
        assert!(active.contains_key("keep"));
    }
}
