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
    time::{Instant, sleep, timeout, timeout_at},
};
use tokio_util::sync::CancellationToken;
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
    pub outbound: Notify,
    pub endpoint: String,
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
        db.read(&ctx)
            .await?
            .wecom_app_at_version(&id, &d["version"])
            .await?
    };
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
    } else if (op == "toggle" && d["enabled"] == true)
        || (op == "save" && prev["enabled"] == true)
        || (op == "start" && prev["enabled"] == true && prev["owner_userid"].is_null())
    {
        // Check for another owner and cutover authority before enabling,
        // modifying a live app, or minting a fresh bind code.
        // A live provisional lease keeps its original expiry.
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
const CHANNEL_STOP: Duration = Duration::from_secs(5);
pub const JOBS: &[jobs::Job] = &[
    jobs::Job {
        name: "wecom.delivery",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Every(Duration::from_secs(300)),
        stop: jobs::Stop::Cancel,
        wake_topics: &[core_store::postgres::topics::WECOM],
        run: |run| {
            Box::pin(async move {
                if matches!(run.phase, jobs::Phase::Recover) {
                    let db = run.state.store()?;
                    for approvals in [true, false] {
                        loop {
                            if run.stop.is_cancelled() {
                                return Ok(None);
                            }
                            let mut tx = db.write(&run.context, &run.fence).await?;
                            let more = tx.wecom_collect(approvals).await?;
                            tx.commit().await?;
                            if !more {
                                break;
                            }
                            tokio::task::yield_now().await;
                        }
                    }
                }
                // Receiver startup and its retry timer both read the durable
                // queue, so an in-process wake is only a latency optimization.
                if let Ok(api) = run.state.service::<Wecom>() {
                    api.outbound.notify_waiters();
                }
                Ok(None)
            })
        },
    },
    jobs::Job {
        name: "wecom.channels",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::LongLived(Duration::from_secs(1)),
        stop: jobs::Stop::Drain(CHANNEL_STOP),
        wake_topics: &[],
        run: |run| Box::pin(supervise(run)),
    },
];
async fn prepare_dial<'a>(
    row: &Value,
    reg: impl Fn(&'static str) -> Reply<'a, ()>,
    confirm: impl Future<Output = Result<()>>,
) -> Result<()> {
    if row["verified_at"].is_number() {
        return reg("held").await;
    }
    if row["request_claim"] == true {
        reg("claim").await?;
        confirm.await?;
    }
    match reg("dial").await {
        // Only an absent or expired provisional claim can be reacquired.
        // G checks for a competing owner atomically, then we recheck the
        // remaining lifetime before touching the socket.
        Err(CoreError::NotFound) => {
            reg("claim").await?;
            reg("dial").await
        }
        result => result,
    }
}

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
    async fn run(&self, stop: CancellationToken) -> Result<()> {
        let mut failures = 0;
        let mut auth = 0;
        let revoked = self.run.state.store()?.revoked();
        loop {
            if revoked.is_cancelled() {
                return Err(CoreError::StaleFence);
            }
            let Some(row) = stop.run_until_cancelled(self.row()).await else {
                return if revoked.is_cancelled() {
                    Err(CoreError::StaleFence)
                } else {
                    Ok(())
                };
            };
            let row = row?;
            let reg = |op| {
                self.api
                    .registry
                    .update(self.run.context.wid(), op, &self.r.account, &self.r.id)
            };
            let session = async {
                // G requires >30s remaining at dial. Bound preflight,
                // handshake and verify to 20s from before that check.
                // On timeout the socket drops before the lease can expire.
                let Some(socket) = stop
                    .run_until_cancelled(timeout(Duration::from_secs(20), async {
                        prepare_dial(&row, reg, self.register(ChannelResult::Claimed(&self.r)))
                            .await?;
                        self.row().await?;
                        self.run
                            .state
                            .store()?
                            .validate(&self.run.context, &self.run.fence)
                            .await?;
                        let secret = self.api.key.decrypt(s(&row["bot_secret"]))?;
                        let socket =
                            transport::connect(&self.api.endpoint, &self.r.account, &secret)
                                .await?;
                        reg("verify").await?;
                        Ok::<_, CoreError>(socket)
                    }))
                    .await
                else {
                    return if revoked.is_cancelled() {
                        Err(CoreError::StaleFence)
                    } else {
                        Ok(())
                    };
                };
                let socket = socket.map_err(|_| CoreError::Timeout)??;
                self.register(ChannelResult::Connected(&self.r)).await?;
                failures = 0;
                auth = 0;
                let (out, requests) = mpsc::channel(32);
                let (events, input) = mpsc::channel(512);
                drive_socket(
                    &stop,
                    transport::pump(socket, events, requests),
                    self.process(input, out, s(&row["name"])),
                )
                .await
            }
            .await;
            if revoked.is_cancelled() || session == Err(CoreError::StaleFence) {
                return Err(CoreError::StaleFence);
            }
            if stop.is_cancelled() {
                return Ok(());
            }
            if session == Err(CoreError::Forbidden) {
                self.status("error", Some(UNOWNED)).await?;
                // Ownership/cutover has not been granted to this workspace;
                // never dial or hammer the registry until state changes.
                stop.cancelled().await;
                return Ok(());
            }
            if session == Err(expired()) {
                self.status("error", Some(EXPIRED)).await?;
                // An expired provisional registration can never refresh on this
                // connector_id; wait cleanly until disabled, deleted, or stopped.
                stop.cancelled().await;
                return Ok(());
            }
            if session == Err(CoreError::Conflict) || session == Err(invalid(DUPLICATE)) {
                self.status("error", Some("此机器人已在其他位置连接"))
                    .await?;
                // The other owner may release its registration without a
                // local configuration update. Recheck at a bounded rate.
                stop.run_until_cancelled(sleep(Duration::from_secs(30)))
                    .await;
                continue;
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
                stop.cancelled().await;
                return Ok(());
            }
            stop.run_until_cancelled(sleep(backoff(failures))).await;
            failures += 1;
        }
    }
}
// Drop the pump (and its queued writers) before waiting for receipts. The
// transport's claim flag distinguishes an unstarted write from a lost ACK.
async fn drive_socket(
    stop: &CancellationToken,
    pump: impl Future<Output = Result<()>>,
    process: impl Future<Output = Result<()>>,
) -> Result<()> {
    tokio::pin!(process);
    let result = tokio::select! {
        biased;
        _ = stop.cancelled() => Ok(()),
        result = pump => result,
        result = &mut process => return result,
    };
    let _ = timeout(CHANNEL_STOP, process).await;
    result
}

struct Running {
    receiver: Receiver,
    stop: CancellationToken,
    handle: tokio::task::AbortHandle,
}
type Active = HashMap<String, Running>;
async fn stop_obsolete(
    workers: &mut JoinSet<Result<()>>,
    active: &mut Active,
    desired: &HashMap<String, Receiver>,
) -> Result<()> {
    let mut stopping = std::collections::HashSet::new();
    // Keep entries until joined. Shutdown can interrupt a replacement pass
    // and must still see every worker that is draining.
    for (id, worker) in active.iter() {
        if desired.get(id) != Some(&worker.receiver) && !worker.handle.is_finished() {
            stopping.insert(worker.handle.id());
            worker.stop.cancel();
        }
    }
    // One deadline for the whole set, leaving room for joining and idle status.
    let deadline = Instant::now() + CHANNEL_STOP - Duration::from_millis(500);
    let mut forced = false;
    while !stopping.is_empty() {
        let result = tokio::select! {
            joined = workers.join_next_with_id() => joined.ok_or(CoreError::Internal)?,
            _ = tokio::time::sleep_until(deadline), if !forced => {
                forced = true;
                for worker in active.values() {
                    if stopping.contains(&worker.handle.id()) {
                        worker.handle.abort();
                    }
                }
                continue;
            }
        };
        let id = match result {
            Ok((_, Err(CoreError::StaleFence))) => return Err(CoreError::StaleFence),
            Ok((id, _)) => id,
            Err(e) => e.id(),
        };
        stopping.remove(&id);
    }
    while let Some(joined) = workers.try_join_next() {
        if matches!(joined, Ok(Err(CoreError::StaleFence))) {
            return Err(CoreError::StaleFence);
        }
    }
    active.retain(|_, worker| !worker.handle.is_finished() && !worker.stop.is_cancelled());
    Ok(())
}
async fn supervise(run: jobs::Run) -> Result<Option<Instant>> {
    let mut workers = JoinSet::new();
    let result = manage(run, &mut workers).await;
    workers.shutdown().await;
    result
}
// A stale row or corrupt configuration belongs to just this receiver.
// A lost writer fence, on the other hand, invalidates the entire snapshot.
async fn collect_receivers<F: Future<Output = Result<()>>>(
    page: &[Value],
    desired: &mut HashMap<String, Receiver>,
    recover: bool,
    update: impl Fn(Receiver, bool) -> F,
) -> Result<()> {
    for row in page {
        if row["enabled"] != true {
            continue;
        }
        let Ok(r) = Receiver::from_row(row) else {
            continue;
        };
        let disable = row["bot_status"] != "active";
        if disable || recover {
            if let Err(CoreError::StaleFence) = update(r, disable).await {
                return Err(CoreError::StaleFence);
            }
        } else {
            desired.insert(r.id.clone(), r);
        }
    }
    Ok(())
}

async fn manage(run: jobs::Run, workers: &mut JoinSet<Result<()>>) -> Result<Option<Instant>> {
    let run = Arc::new(run);
    let api = run.state.service::<Wecom>()?;
    let db = run.state.store()?;
    let revoked = db.revoked();
    if revoked.is_cancelled() {
        return Err(CoreError::StaleFence);
    }
    let recover = matches!(run.phase, jobs::Phase::Recover);
    let jitter = jobs::startup_jitter(run.context.wid(), "wecom.channels", Duration::from_secs(5));
    if !jitter.is_zero() {
        tokio::select! {
            biased;
            () = revoked.cancelled() => return Err(CoreError::StaleFence),
            () = run.stop.cancelled() => return Ok(None),
            () = sleep(jitter) => {}
        }
    }
    let mut active = Active::new();
    let slots = Arc::new(Semaphore::new(4));
    let mut prune = Instant::now();
    let mut audit = Instant::now();
    let mut after = String::new();
    loop {
        if revoked.is_cancelled() {
            stop_obsolete(workers, &mut active, &HashMap::new()).await?;
            return Err(CoreError::StaleFence);
        }
        let mut delay = Duration::from_secs(15);
        let pass = async {
            let desired = {
                let _permit =
                    jobs::acquire_db_permit(&run.state, "wecom.channels", &revoked).await?;
                if run.stop.is_cancelled() {
                    return Ok(false);
                }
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
                    let (run, api) = (&run, &api);
                    collect_receivers(&page, &mut desired, recover, |r, disable| async move {
                        let mut tx = db.write(&run.context, &run.fence).await?;
                        if disable {
                            tx.wecom_change(
                                "toggle",
                                &r.id,
                                &json!({"id":r.id,"version":r.version,"enabled":false}),
                                &api.key,
                                api.chat.as_ref(),
                            )
                            .await?;
                        } else {
                            tx.wecom_status(&r, "idle", None).await?;
                        }
                        tx.commit().await?;
                        Ok(())
                    })
                    .await?;
                    if let Some(row) = page.last() {
                        cursor = s(&row["connector_id"]).into();
                    }
                    if page.len() < 64 {
                        break;
                    }
                }
                desired
            };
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
                    let stop = revoked.child_token();
                    let token = stop.clone();
                    Running {
                        receiver: r,
                        stop,
                        handle: workers.spawn(async move { c.run(token).await }),
                    }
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
            // Deletion can race this pass. Filter before LIMIT so a full
            // page of running sockets neither spins nor delays other releases.
            let running: Vec<_> = active.keys().cloned().collect();
            let batch = db
                .read(&run.context)
                .await?
                .wecom_releases(through, &running)
                .await?;
            let replies = futures_util::future::join_all(batch.iter().map(|(id, bot)| {
                let api = &api;
                let wid = run.context.wid();
                async move {
                    let acknowledged = matches!(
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
            if active.is_empty() && batch.len() < 32 {
                let ms = db.read(&run.context).await?.wecom_idle_delay(now()).await?;
                delay =
                    Duration::from_millis(ms).min(audit.saturating_duration_since(Instant::now()));
            }
            Ok::<_, CoreError>(batch.len() == 32)
        };
        // Include the registry audit, the whole release page and its receipt
        // writes in cancellation. Unregistered releases remain due on restart.
        let outcome = tokio::select! {
            biased;
            () = revoked.cancelled() => {
                stop_obsolete(workers, &mut active, &HashMap::new()).await?;
                return Err(CoreError::StaleFence);
            }
            () = run.stop.cancelled() => break,
            res = pass => res,
        };
        match outcome {
            Ok(_) if recover => return Ok(None),
            Ok(true) => continue,
            Err(e) if recover || e == CoreError::StaleFence => {
                stop_obsolete(workers, &mut active, &HashMap::new()).await?;
                return Err(e);
            }
            // A failed snapshot is not an empty desired set. Retain healthy
            // workers and wait before retrying.
            _ => (),
        }
        tokio::select! {
            biased;
            _=revoked.cancelled()=>{
                stop_obsolete(workers, &mut active, &HashMap::new()).await?;
                return Err(CoreError::StaleFence);
            }
            _=run.stop.cancelled()=>break,
            _=api.changed.notified()=>(),
            _=sleep(delay)=>()
        }
    }
    let deadline = Instant::now() + CHANNEL_STOP;
    let idle: Vec<_> = active.values().map(|w| w.receiver.clone()).collect();
    stop_obsolete(workers, &mut active, &HashMap::new()).await?;
    let _ = timeout_at(deadline, async {
        for r in &idle {
            let mut tx = db.write(&run.context, &run.fence).await?;
            if tx.wecom_status(r, "idle", None).await.is_ok() {
                tx.commit().await?;
            }
        }
        Ok::<_, CoreError>(())
    })
    .await;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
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
            active.insert(
                id.into(),
                Running {
                    receiver: r.clone(),
                    stop: CancellationToken::new(),
                    handle,
                },
            );
            if id == "replace" {
                r.version += 1;
            }
            desired.insert(id.into(), r);
        }
        let start = Instant::now();
        stop_obsolete(&mut workers, &mut active, &desired)
            .await
            .unwrap();
        assert!(start.elapsed() < CHANNEL_STOP);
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

    #[tokio::test]
    async fn claim_is_acknowledged_only_after_success_and_expiry_is_recoverable() {
        use std::cell::RefCell;
        let calls = RefCell::new(Vec::new());
        let fail = |op| -> Reply<'_, ()> {
            calls.borrow_mut().push(op);
            Box::pin(async { Err(CoreError::Timeout) })
        };
        let row = json!({"request_claim":true});
        let confirm = || async {
            calls.borrow_mut().push("confirm");
            Ok(())
        };
        assert_eq!(
            prepare_dial(&row, fail, confirm()).await,
            Err(CoreError::Timeout)
        );
        assert_eq!(calls.take(), ["claim"]);
        let ok = |op| -> Reply<'_, ()> {
            calls.borrow_mut().push(op);
            Box::pin(async { Ok(()) })
        };
        prepare_dial(&row, ok, confirm()).await.unwrap();
        assert_eq!(calls.take(), ["claim", "confirm", "dial"]);
        for error in [
            CoreError::NotFound,
            invalid(DUPLICATE),
            CoreError::Busy,
            expired(),
        ] {
            let reg = |op| -> Reply<'_, ()> {
                let first = calls.borrow().is_empty();
                calls.borrow_mut().push(op);
                let result = if first { Err(error.clone()) } else { Ok(()) };
                Box::pin(async move { result })
            };
            let result = prepare_dial(&json!({}), reg, confirm()).await;
            if error == CoreError::NotFound {
                result.unwrap();
                assert_eq!(calls.take(), ["dial", "claim", "dial"]);
            } else {
                assert_eq!(result, Err(error));
                assert_eq!(calls.take(), ["dial"]);
                // Next pass after release can connect without another save.
                prepare_dial(&json!({}), ok, confirm()).await.unwrap();
                assert_eq!(calls.take(), ["dial"]);
            }
        }
        // When dial sees typed NotFound and re-claim rejects as permanently expired,
        // prepare_dial MUST propagate expired() immediately without dialing again.
        let exp_reg = |op| -> Reply<'_, ()> {
            calls.borrow_mut().push(op);
            let res = match op {
                "dial" => Err(CoreError::NotFound),
                "claim" => Err(expired()),
                _ => Ok(()),
            };
            Box::pin(async move { res })
        };
        assert_eq!(
            prepare_dial(&json!({}), exp_reg, confirm()).await,
            Err(expired())
        );
        assert_eq!(calls.take(), ["dial", "claim"]);
    }

    #[tokio::test]
    async fn damaged_and_racing_rows_do_not_stop_the_healthy_receiver() {
        let row = |id, status| {
            json!({"enabled":true, "bot_status":status,"connector_id":id,
            "bot_id":"assistant","wecom_bot_id":id,"receiver_generation":1,"version":1})
        };
        let page = [
            row("race", "disabled"),
            row("", "active"),
            row("healthy", "active"),
        ];
        for error in [
            invalid(STALE),
            invalid(CHANGED),
            CoreError::Conflict,
            CoreError::Invalid,
            CoreError::Busy,
        ] {
            let mut desired = HashMap::new();
            collect_receivers(&page, &mut desired, false, |_, _| async {
                Err(error.clone())
            })
            .await
            .unwrap();
            assert_eq!(desired.len(), 1);
            assert!(desired.contains_key("healthy"));
        }
        let mut desired = HashMap::new();
        assert_eq!(
            collect_receivers(&page, &mut desired, true, |_, _| async {
                Err(CoreError::StaleFence)
            })
            .await,
            Err(CoreError::StaleFence)
        );
    }
}
