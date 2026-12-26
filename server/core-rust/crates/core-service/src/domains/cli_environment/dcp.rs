//! Invoke on D25's supervised event worker, never on D04's socket reader.
//! The gateway pins the response to the inbound socket (including after waits).
use super::dispatch::Key;
use super::*;

use core_domain::{
    access::Principal,
    domains::cli_environment::calls::{self, Commands, Family, LiveSessions},
};
use std::{
    collections::HashMap,
    sync::{Mutex, Weak},
    time::Duration,
};
use tokio::{
    sync::Semaphore,
    time::{sleep, timeout},
};

type Waiting = HashMap<(Uuid, String, Uuid, Family), Weak<Semaphore>>;
pub struct Router {
    pub sessions: Arc<dyn LiveSessions>,
    pub providers: HashMap<Family, Arc<dyn Commands>>,
    waiting: Mutex<Waiting>,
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
        }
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
    pub fence: &'a WriteFence,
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
    async fn run(&self, svc: &Services, mut req: calls::Request<'_>) -> Result<Value> {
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
        let (key, hash) = req.receipt();
        let store = self.state.store()?;
        let mut tx = store.write(self.ctx, self.fence).await?;
        tx.cli_environment_link(self.device, self.socket).await?;
        let id = Uuid::new_v4().to_string();
        let old = match tx.accept_delivery("cli.environment", &key, hash, &id).await {
            Ok(x) => x,
            Err(CoreError::InputMismatch) => return Ok(req.fail("请求编号已用于不同内容")),
            Err(e) => return Err(e),
        };
        tx.commit().await?;
        self.ensure_current(svc)?;
        if lookup()
            .await?
            .is_none_or(|again| !again.still_authorized(&live, &req))
        {
            return deny();
        }
        let result = match old {
            Some(receipt) => {
                handler
                    .replay(self.ctx, &live, &req, &receipt, self.call)
                    .await
            }
            None => {
                if req.confirmation_tool().is_some() {
                    let decision = req
                        .confirm(
                            self.ctx,
                            &live,
                            &id,
                            handler.as_ref(),
                            router.sessions.as_ref(),
                            self.call,
                        )
                        .await;
                    if let Err(err) = decision {
                        return Ok(req.fail(match err {
                            CoreError::Conflict => "目标版本已变化，请刷新后重试",
                            CoreError::Forbidden | CoreError::Timeout => {
                                "用户拒绝或审批超时，未执行操作"
                            }
                            _ => "无法发起确认卡片，请确认当前会话在线",
                        }));
                    }
                    // A human can take minutes to respond. Do not hold a DB
                    // transaction or assume the pre-approval session is live.
                    self.ensure_current(svc)?;
                    store
                        .read(self.ctx)
                        .await?
                        .cli_environment_link(self.device, self.socket)
                        .await?;
                    if lookup()
                        .await?
                        .is_none_or(|again| !again.still_authorized(&live, &req))
                    {
                        return Ok(req.fail("会话或设备连接已中断，已取消操作"));
                    }
                    self.ensure_current(svc)?;
                }
                handler.execute(self.ctx, &live, &req, &id, self.call).await
            }
        };
        let Ok(mut result) = result else {
            return Ok(req.fail(format!("{name}命令处理失败")));
        };
        let sent = async {
            self.ensure_current(svc)?;
            store
                .read(self.ctx)
                .await?
                .cli_environment_link(self.device, self.socket)
                .await?;
            if lookup()
                .await?
                .is_none_or(|again| !again.still_authorized(&live, &req))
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
            let mut tx = state.store()?.write(ctx, fence).await?;
            let rows = tx.cli_replace_accounts(dev, socket, &v["accounts"]).await?;
            tx.commit().await?;
            svc.executor.publish(
                ctx.wid(),
                dev,
                json!({"type":t,"deviceId":dev,"accounts":rows}),
            );
        }
        "cli.auth" => {
            let flow = accounts::flow(dev, &v["flow"])?;
            let id = text(&flow["flowId"], 128)?;
            let mut tx = state.store()?.write(ctx, fence).await?;
            tx.cli_environment_link(dev, socket).await?;
            let changed = tx.cli_update_flow(dev, socket, &flow).await?;
            tx.commit().await?;
            if changed {
                input.ensure_current(&svc)?;
                svc.flows.set(Key::new(ctx.wid(), dev, socket, id), &flow)?;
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
