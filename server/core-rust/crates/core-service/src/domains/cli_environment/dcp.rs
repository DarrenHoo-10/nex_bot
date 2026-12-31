//! Invoke on D25's supervised event worker, never on D04's socket reader.
//! The gateway pins the response to the inbound socket (including after waits).
use super::dispatch::Key;
use super::*;

use core_domain::{
    access::{Principal, RequestHash},
    domains::cli_environment::calls::{self, Commands, Family, LiveSessions},
};
use core_store::domains::cli_environment::{AccountSnapshot, CommandReceipt};
use std::{
    collections::HashMap,
    sync::{Mutex, Weak},
    time::Duration,
};
use tokio::{
    sync::{Semaphore, watch},
    time::{sleep, timeout},
};

type Waiting = HashMap<(Uuid, String, Uuid, Family), Weak<Semaphore>>;
type FlightKey = (Uuid, String);
#[derive(Clone)]
enum Wake {
    Shared(Result<Value>),
    Replay,
    Retry,
}
enum Delivery {
    Shared,
    Once,
    ReplayOnly,
    Retry,
}
struct Flight {
    digest: RequestHash,
    socket: Uuid,
    generation: Uuid,
    group: calls::GroupScope,
    project: Option<String>,
    result: watch::Sender<Option<Wake>>,
}
struct Leader<'a> {
    active: &'a Mutex<HashMap<FlightKey, Flight>>,
    key: FlightKey,
    wake: Option<Wake>,
}
impl Drop for Leader<'_> {
    fn drop(&mut self) {
        // Retire this flight before waking retries. A cancelled leader simply
        // closes the channel, so no waiter can infer a rollback from a drop.
        if let Ok(mut active) = self.active.lock()
            && let Some(f) = active.remove(&self.key)
            && let Some(wake) = self.wake.take()
        {
            f.result.send_replace(Some(wake));
        }
    }
}
enum Role<'a> {
    First(Leader<'a>),
    Wait(watch::Receiver<Option<Wake>>),
    Mismatch,
    Stale,
}
pub struct Router {
    pub sessions: Arc<dyn LiveSessions>,
    pub providers: HashMap<Family, Arc<dyn Commands>>,
    waiting: Mutex<Waiting>,
    active: Mutex<HashMap<FlightKey, Flight>>,
}
impl Router {
    pub fn new(
        sessions: Arc<dyn LiveSessions>,
        providers: HashMap<Family, Arc<dyn Commands>>,
    ) -> Self {
        Self {
            sessions,
            providers,
            waiting: Mutex::new(HashMap::new()),
            active: Mutex::default(),
        }
    }
    fn join(&self, wid: Uuid, req: &calls::Request<'_>, live: &calls::Live) -> Result<Role<'_>> {
        let (key, digest) = req.receipt();
        let key = (wid, key);
        let mut active = self.active.lock().map_err(|_| CoreError::Internal)?;
        if let Some(f) = active.get(&key) {
            if digest != f.digest {
                return Ok(Role::Mismatch);
            }
            if f.generation != live.generation
                || f.socket != live.socket
                || matches!(req.command.family(), Family::Memory | Family::Kb)
                    && (f.group != live.group || f.project != live.project)
            {
                return Ok(Role::Stale);
            }
            return Ok(Role::Wait(f.result.subscribe()));
        }
        active.insert(
            key.clone(),
            Flight {
                digest,
                socket: live.socket,
                generation: live.generation,
                group: live.group,
                project: live.project.clone(),
                result: watch::channel(None).0,
            },
        );
        Ok(Role::First(Leader {
            active: &self.active,
            key,
            wake: None,
        }))
    }
    #[cfg(test)]
    pub(super) fn has_waiter(&self) -> bool {
        self.active
            .lock()
            .unwrap()
            .values()
            .any(|flight| flight.result.receiver_count() > 0)
    }
    fn queue(&self, w: Uuid, d: &str, socket: Uuid, family: Family) -> Result<Arc<Semaphore>> {
        let mut waiting = self.waiting.lock().map_err(|_| CoreError::Internal)?;
        waiting.retain(|_, s| s.strong_count() > 0);
        let key = (w, d.to_owned(), socket, family);
        if let Some(q) = waiting.get(&key).and_then(Weak::upgrade) {
            return Ok(q);
        }
        let q = Arc::new(Semaphore::new(32));
        waiting.insert(key, Arc::downgrade(&q));
        Ok(q)
    }
}
pub struct Incoming<'a> {
    pub state: &'a AppState,
    pub ctx: &'a WorkspaceContext,
    /// Only account/auth pushes require an existing fence.
    pub fence: Option<&'a WriteFence>,
    pub call: &'a Call,
    pub device: &'a str,
    pub socket: Uuid,
}
impl Incoming<'_> {
    fn ensure_current(&self, svc: &Services) -> Result<sessions::Link> {
        self.call.check()?;
        svc.executor
            .link(self.ctx.wid(), self.device)
            .filter(|l| l.socket == self.socket)
            .ok_or(CoreError::Forbidden)
    }
    async fn ready(&self, svc: &Services, router: &Router, f: Family) -> Result<bool> {
        if !self.ensure_current(svc)?.syncing {
            return Ok(true);
        }
        let Ok(_permit) = router
            .queue(self.ctx.wid(), self.device, self.socket, f)?
            .try_acquire_owned()
        else {
            return Ok(false);
        };
        timeout(Duration::from_secs(15), async {
            while self.ensure_current(svc)?.syncing {
                sleep(Duration::from_millis(100)).await
            }
            Ok(true)
        })
        .await
        .unwrap_or(Ok(false))
    }
    async fn run(&self, svc: &Services, req: calls::Request<'_>) -> Result<Value> {
        let router = self.state.service::<Router>()?;
        let family = req.command.family();
        let name = family.name();
        let Some(handler) = router.providers.get(&family) else {
            return Ok(req.fail(format!("{name}服务未就绪")));
        };
        if !self.ready(svc, &router, family).await? {
            return Ok(req.unavailable());
        }
        let deny = || Ok(req.fail(format!("只能在 NexBot 启动的活跃会话里使用{name}命令")));
        let session_key = req.key.clone();
        let lookup = || router.sessions.lookup(self.ctx, &session_key, self.socket);
        let Some(live) = lookup()
            .await?
            .filter(|live| live.allows(&req.key, self.socket))
        else {
            return deny();
        };
        if !req.allowed() {
            return Ok(req.fail(format!("{name}命令或范围无效")));
        }
        if let Some(message) = req.scope_error(&live) {
            return Ok(req.fail(message));
        }
        if req.command.read_only() {
            return self
                .dispatch_command(
                    svc,
                    &router,
                    handler.as_ref(),
                    &live,
                    req,
                    &mut Delivery::Shared,
                )
                .await;
        }
        loop {
            match router.join(self.ctx.wid(), &req, &live)? {
                Role::Mismatch => return Ok(req.fail("请求编号已用于不同内容")),
                Role::Stale => return Ok(req.fail("会话已结束，没有执行")),
                Role::First(mut leader) => {
                    let mut delivery = if req.command.one_shot() {
                        Delivery::Once
                    } else {
                        Delivery::Shared
                    };
                    let result = self
                        .dispatch_command(svc, &router, handler.as_ref(), &live, req, &mut delivery)
                        .await;
                    leader.wake = Some(match delivery {
                        Delivery::Shared => Wake::Shared(result.clone()),
                        Delivery::Retry => Wake::Retry,
                        Delivery::Once | Delivery::ReplayOnly => Wake::Replay,
                    });
                    return result;
                }
                Role::Wait(mut rx) => {
                    let wake = tokio::select! {
                        _=self.call.cancel.cancelled()=>return Ok(req.fail("命令已取消")),
                        _=tokio::time::sleep_until(self.call.deadline)=>return Ok(req.fail("等待命令结果超时")),
                        reply=rx.wait_for(Option::is_some)=>match reply{
                            Ok(v)=>v.clone().ok_or(CoreError::Internal)?,
                            Err(_)=>return Ok(req.fail("命令已取消，请重试")),
                        }
                    };
                    self.ensure_current(svc)?;
                    if lookup()
                        .await?
                        .is_none_or(|again| !again.still_authorized(&live, &req))
                    {
                        return Ok(req.fail("会话或设备连接已中断，已取消操作"));
                    }
                    self.state
                        .store()?
                        .read(self.ctx)
                        .await?
                        .cli_environment_link(self.device, self.socket)
                        .await?;
                    self.ensure_current(svc)?;
                    match wake {
                        Wake::Shared(result) => {
                            let mut response = result?;
                            response["callId"] = json!(req.id);
                            return Ok(response);
                        }
                        Wake::Replay => {
                            return self
                                .dispatch_command(
                                    svc,
                                    &router,
                                    handler.as_ref(),
                                    &live,
                                    req,
                                    &mut Delivery::ReplayOnly,
                                )
                                .await;
                        }
                        // The new leader re-reads the durable decision before it
                        // may execute. A concurrent commit always wins.
                        Wake::Retry => continue,
                    }
                }
            }
        }
    }
    async fn dispatch_command(
        &self,
        svc: &Services,
        router: &Router,
        handler: &dyn Commands,
        live: &calls::Live,
        mut req: calls::Request<'_>,
        delivery: &mut Delivery,
    ) -> Result<Value> {
        let name = req.command.family().name();
        let session_key = req.key.clone();
        let lookup = || router.sessions.lookup(self.ctx, &session_key, self.socket);
        let store = self.state.store()?;
        let old = {
            let mut tx = store.read(self.ctx).await?;
            tx.cli_environment_link(self.device, self.socket).await?;
            match tx.cli_command_receipt(&req).await {
                Err(CoreError::InputMismatch) => return Ok(req.fail("请求编号已用于不同内容")),
                other => other?,
            }
        };
        self.ensure_current(svc)?;
        let result = match old {
            CommandReceipt::Denied => return Ok(req.fail(calls::ApprovalError::Denied.message())),
            // A scoped, matching receipt is enough to acknowledge a deletion.
            // Reopening the target would fail after a successful delete.
            CommandReceipt::Committed(_) if req.command.deletes_target() => Ok(calls::Reply {
                text: Some("已完成".into()),
                data: None,
                error: None,
                undelivered: None,
            }),
            CommandReceipt::Committed(id) => {
                handler.replay(self.ctx, live, &req, &id, self.call).await
            }
            CommandReceipt::Missing if matches!(delivery, Delivery::ReplayOnly) => {
                return Ok(req.fail("命令已完成，不能重复返回结果"));
            }
            CommandReceipt::Missing => {
                let id = Uuid::new_v4().to_string();
                if req.confirmation_tool().is_some() {
                    let (key, _) = req.receipt();
                    if let Err(err) = req
                        .confirm(
                            self.ctx,
                            live,
                            &key,
                            handler,
                            router.sessions.as_ref(),
                            self.call,
                        )
                        .await
                    {
                        if err == calls::ApprovalError::Denied {
                            // The user already decided. Losing the caller must
                            // not turn an explicit refusal into another prompt.
                            let save = Call {
                                deadline: tokio::time::Instant::now() + Duration::from_secs(5),
                                cancel: Default::default(),
                            };
                            let fence = self.ctx.claim(store, &save).await?;
                            let mut tx = store.write(self.ctx, &fence).await?;
                            tx.cli_deny_command(&req).await?;
                            tx.commit().await?;
                        }
                        if self.call.cancel.is_cancelled() {
                            return Err(CoreError::Busy);
                        }
                        return Ok(req.fail(err.message()));
                    }
                }
                if !req.command.read_only() {
                    let sessions = router.sessions.clone();
                    let executor = svc.executor.clone();
                    let wid = self.ctx.wid();
                    let device = self.device.to_owned();
                    let key = req.key.clone();
                    let socket = self.socket;
                    let generation = live.generation;
                    let call = self.call.clone();
                    let check: calls::WriteCheck = Arc::new(move || {
                        if !executor
                            .link(wid, &device)
                            .is_some_and(|l| l.socket == socket && !l.syncing)
                            || !sessions.is_current(&key, socket, generation)
                            || call.check().is_err()
                        {
                            return Err(calls::SESSION_ENDED);
                        }
                        Ok(())
                    });
                    if check().is_err() {
                        return Ok(req.fail("会话已结束，没有执行"));
                    }
                    req.bind_write_check(check);
                }
                self.ensure_current(svc)?;
                store
                    .read(self.ctx)
                    .await?
                    .cli_environment_link(self.device, self.socket)
                    .await?;
                if lookup()
                    .await?
                    .is_none_or(|again| !again.still_authorized(live, &req))
                    || req.write_check().is_some_and(|check| check().is_err())
                {
                    return Ok(req.fail("会话已结束，没有执行"));
                }
                self.ensure_current(svc)?;
                let result = handler.execute(self.ctx, live, &req, &id, self.call).await;
                if matches!(delivery, Delivery::Once)
                    && matches!(
                        &result,
                        Err(CoreError::Conflict
                            | CoreError::Invalid
                            | CoreError::Forbidden
                            | CoreError::NotFound)
                    )
                {
                    *delivery = Delivery::Retry;
                }
                result
            }
        };
        let mut result = match result {
            Ok(v) => v,
            Err(CoreError::InputMismatch) => return Ok(req.fail("请求编号已用于不同内容")),
            Err(CoreError::Conflict) => return Ok(req.fail("目标版本已变化，请刷新后重试")),
            Err(e) => {
                let msg = e.public().message;
                return Ok(req.fail(if msg.is_empty() {
                    format!("{name}命令处理失败")
                } else {
                    msg
                }));
            }
        };
        if result.undelivered.is_some() {
            *delivery = Delivery::Once;
        }
        let sent = async {
            self.ensure_current(svc)?;
            store
                .read(self.ctx)
                .await?
                .cli_environment_link(self.device, self.socket)
                .await?;
            if lookup()
                .await?
                .is_none_or(|again| !again.still_authorized(live, &req))
            {
                return Ok((false, req.fail(format!("会话已结束，拒绝返回{name}结果"))));
            }
            let Ok(response) = req.response(&result) else {
                return Ok((
                    false,
                    req.fail(format!(
                        "{name}返回数据超出协议限制，请缩小查询范围或分页查看"
                    )),
                ));
            };
            self.ensure_current(svc)?;
            Ok((true, response))
        }
        .await;
        if !matches!(sent, Ok((true, _)))
            && let Some(undo) = result.undelivered.take()
        {
            undo()
        }
        sent.map(|(_, v)| v)
    }
}
/// D25 Extensions::handle must route only the messages below here. D25 owns
/// the final socket check and writes the returned frame exactly once.
pub async fn receive(input: Incoming<'_>, v: &Value) -> Result<Value> {
    let Some(t) = v["type"].as_str() else {
        return Err(CoreError::Invalid);
    };
    if !matches!(t, "cli.accounts" | "cli.auth") && Family::parse(t).is_none() {
        return Err(CoreError::Invalid);
    }
    let Incoming {
        state,
        ctx,
        fence,
        device: dev,
        socket,
        ..
    } = input;
    if !matches!(ctx.principal(),Principal::Device(id) if id==dev)
        && !matches!(ctx.principal(), Principal::Job(_))
    {
        return Err(CoreError::Forbidden);
    }
    let svc = state.service::<Services>()?;
    input.ensure_current(&svc)?;
    match t {
        "cli.accounts" => {
            let snapshot = AccountSnapshot::parse(dev, &v["accounts"])?;
            let mut tx = state
                .store()?
                .write(ctx, fence.ok_or(CoreError::StaleFence)?)
                .await?;
            let rows = tx.cli_replace_accounts(socket, snapshot).await?;
            tx.commit().await?;
            input.ensure_current(&svc)?;
            svc.executor.publish(
                ctx.wid(),
                dev,
                json!({"type":t,"deviceId":dev,"accounts":rows}),
            );
        }
        "cli.auth" => {
            let mut flow = accounts::flow(dev, &v["flow"])?;
            let id = text(&flow["flowId"], 128)?.to_owned();
            let mut tx = state
                .store()?
                .write(ctx, fence.ok_or(CoreError::StaleFence)?)
                .await?;
            tx.cli_environment_link(dev, socket).await?;
            let changed = tx.cli_update_flow(dev, socket, &mut flow).await?;
            tx.commit().await?;
            if changed {
                input.ensure_current(&svc)?;
                svc.flows
                    .set(Key::new(ctx.wid(), dev, socket, &id), &flow)?;
                svc.executor
                    .publish(ctx.wid(), dev, json!({"type":t,"flow":flow}));
            }
        }
        _ => {
            let req = match calls::Request::parse(dev, v) {
                Ok(req) => req,
                Err(_) => {
                    let id = text(&v["callId"], 64)?;
                    return Ok(
                        json!({"type":t.replace(".call",".result"),"callId":id,"ok":false,"error":"命令或参数无效"}),
                    );
                }
            };
            return input.run(&svc, req).await;
        }
    }
    Ok(Value::Null)
}
