use super::*;
use crate::domains::cli_environment::Services as CliEnvironment;
use core_store::domains::devices::{
    DeviceReadContext, DeviceReceipt, DeviceUnknown, UpgradeProgress,
};
use core_wire::domains::devices::Outstanding;
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicBool, Ordering},
};

const RESULT_WINDOW: Duration = Duration::from_secs(60);
const MASK_RETRIES: usize = 3;
const HEARTBEAT_TRANSIENT_LIMIT: u32 = 3;

#[derive(serde::Deserialize)]
struct FrameHeader<'a> {
    #[serde(rename = "type", borrow)]
    kind: std::borrow::Cow<'a, str>,
}

fn decode_deadline(text: &str, start: Instant, normal: Instant) -> Result<Instant> {
    // Inspect the top-level discriminator only. No prefix assumptions, and
    // duplicate type fields cannot grant extra time to another message.
    let header: FrameHeader<'_> = serde_json::from_str(text).map_err(|_| CoreError::Invalid)?;
    Ok(if header.kind == "result" {
        start + Duration::from_secs(15)
    } else {
        normal
    })
}

struct Heartbeat {
    alive: AtomicBool,
    processing: AtomicBool,
}

impl Heartbeat {
    fn new() -> Self {
        Self {
            alive: AtomicBool::new(true),
            processing: AtomicBool::new(false),
        }
    }
    fn received(&self) {
        self.alive.store(true, Ordering::Relaxed);
    }
    fn tick(&self) -> bool {
        self.alive.swap(false, Ordering::Relaxed) || self.processing.load(Ordering::Relaxed)
    }
    fn begin(&self) -> Processing<'_> {
        self.processing.store(true, Ordering::Relaxed);
        Processing(self)
    }
}

struct HeartbeatCheckBudget {
    consecutive_transient: u32,
    limit: u32,
}

impl HeartbeatCheckBudget {
    fn new(limit: u32) -> Self {
        Self {
            consecutive_transient: 0,
            limit,
        }
    }

    /// Tolerate bounded transient DB/timeout errors during periodic connection
    /// checks while failing immediately on definitive revocation, expiry, or
    /// replacement errors (`Forbidden`, `Unauthorized`, `StaleFence`).
    fn record(&mut self, result: Result<()>) -> Result<Option<u32>> {
        match result {
            Ok(()) => {
                self.consecutive_transient = 0;
                Ok(None)
            }
            Err(CoreError::Busy | CoreError::Timeout) if self.consecutive_transient < self.limit => {
                self.consecutive_transient += 1;
                Ok(Some(self.consecutive_transient))
            }
            Err(error) => Err(error),
        }
    }
}

struct Processing<'a>(&'a Heartbeat);
impl Drop for Processing<'_> {
    fn drop(&mut self) {
        // The single writer could not send a queued ping during this frame.
        self.0.received();
        self.0.processing.store(false, Ordering::Relaxed);
    }
}

pub(super) enum Incoming {
    Text(Value, Option<DecodedReceipt>),
    Binary(Bytes),
}

impl Incoming {
    pub(super) async fn decode(frame: Message, call: &mut Call) -> Result<Self> {
        let start = Instant::now();
        let text = match frame {
            Message::Binary(bytes) => return Ok(Self::Binary(bytes)),
            Message::Text(text) => text,
            _ => return Err(CoreError::Invalid),
        };
        let (body, receipt) = if text.len() > 16 * 1024 {
            // Classification itself is bounded by the original frame budget.
            let normal = call.deadline;
            let (text, deadline) = timeout_at(
                normal,
                tokio::task::spawn_blocking(move || {
                    let deadline = decode_deadline(&text, start, normal)?;
                    Ok::<_, CoreError>((text, deadline))
                }),
            )
            .await
            .map_err(|_| CoreError::Timeout)?
            .map_err(|_| CoreError::Internal)??;
            call.check()?;
            timeout_at(
                deadline,
                tokio::task::spawn_blocking(move || decode_frame(&text)),
            )
            .await
            .map_err(|_| CoreError::Timeout)?
            .map_err(|_| CoreError::Internal)??
        } else {
            decode_frame(&text)?
        };
        if receipt.is_some() {
            call.deadline = start + RESULT_WINDOW;
        }
        call.check()?;
        Ok(Self::Text(body, receipt))
    }
}

const OFFLINE: &str = "设备离线，请确认设备上的 NexBot 已登录并在线";
const INTERRUPTED: &str = "设备连接中断，结果未知。请重连原设备，或在设备页移除它。";
const UNCERTAIN: &str = "设备未返回确认，结果未知，不会自动重试。请重连原设备，或在设备页移除它。";

pub(super) async fn connect(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    Required(stream): Required<StreamContext>,
    uri: Uri,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Reply {
    if uri.query().is_some() {
        return Err(CoreError::NotFound.into());
    }
    let g = app.service::<Gateway>()?;
    let link = device_login(&app, &ctx, &headers).await?;
    let call = stream.operation();
    if link.phone
        && !g
            .ports
            .identity
            .phone_active(
                &ctx,
                link.session.as_deref().ok_or(CoreError::Forbidden)?,
                &call,
            )
            .await?
    {
        return Err(CoreError::Forbidden.into());
    }
    let mut tx = app.store()?.write(&ctx, &fence).await?;
    tx.attach_device(&link).await?;
    let previous = g.connection(&link.device);
    tx.interrupt_previous_calls(&link.device, g.ports.runtime.as_ref())
        .await?;
    tx.commit().await?;
    if let Some(old) = previous
        && old.link.socket != link.socket
    {
        old.stop.cancel();
        g.forget_socket(&old.link, None);
    }
    // Own cancellation here. The shared wrapper drops the callback on
    // cancellation, before DCP can detach CLI/preview and interrupt calls.
    Ok(upgrade
        .max_message_size(36 * 1024 * 1024)
        .on_upgrade(move |mut ws| async move {
            let (send, mut rx) = mpsc::channel(256);
            let (cancel, mut stops) = mpsc::channel(32);
            let (cli_data, mut data) = mpsc::channel(256);
            let c = Arc::new(Connection {
                link,
                send,
                call_order: Default::default(),
                cancel,
                reconcile_stop: Default::default(),
                preview: watch::channel(None).0,
                cli_data,
                cli_eof: CancellationToken::new(),
                shutdown: app.shutdown.clone(),
                cli_done: watch::channel(None).0,
                ping: Default::default(),
                live: Mutex::default(),
                stop: CancellationToken::new(),
                queue: Default::default(),
            });
            let session = Socket {
                app,
                g,
                ctx,
                fence,
                stream,
                c,
                bootstrap: Arc::new(tokio::sync::Semaphore::new(1)),
            };
            if session.install().await.is_ok() {
                let _ = session.run(&mut ws, &mut rx, &mut stops, &mut data).await;
            }
            session.cleanup().await;
            let _ = timeout(Duration::from_secs(1), ws.send(Message::Close(None))).await;
        }))
}
#[derive(Clone)]
struct Socket {
    bootstrap: Arc<tokio::sync::Semaphore>,
    app: AppState,
    g: Arc<Gateway>,
    ctx: WorkspaceContext,
    fence: WriteFence,
    stream: StreamContext,
    c: Arc<Connection>,
}
impl Socket {
    fn changed(&self) {
        wake::changed(&self.app, self.ctx.wid())
    }
    async fn tx(&self) -> Result<PgWrite> {
        self.app.store()?.write(&self.ctx, &self.fence).await
    }
    async fn install(&self) -> Result<()> {
        let store = self.app.store()?;
        let link = &self.c.link;
        for _ in 0..3 {
            let observed = self
                .g
                .links
                .lock()
                .map_err(|_| CoreError::Internal)?
                .get(&link.device)
                .map(|c| c.link.socket);
            store
                .read(&self.ctx)
                .await?
                .check_device_connection(link)
                .await?;
            let previous = {
                let mut map = self.g.links.lock().map_err(|_| CoreError::Internal)?;
                if observed != map.get(&link.device).map(|c| c.link.socket) {
                    continue;
                }
                map.insert(link.device.clone(), self.c.clone())
            };
            if let Some(old) = previous {
                old.stop.cancel();
                self.g.forget_socket(&old.link, None);
                self.g.preview.disconnect(&old.link.device, old.link.socket);
                if let Some(cli) = &self.g.ports.cli {
                    cli.offline(&old.link.device, old.link.socket)
                }
            }
            // A revoke between the first read and registration could not
            // see this socket. Recheck before accepting even the hello.
            store
                .read(&self.ctx)
                .await?
                .check_device_connection(link)
                .await?;
            self.changed();
            return Ok(());
        }
        Err(CoreError::Busy)
    }
    async fn cleanup(&self) {
        let l = &self.c.link;
        self.c.stop.cancel();
        self.g.forget_socket(l, None);
        let current = if let Ok(mut map) = self.g.links.lock() {
            if map
                .get(&l.device)
                .is_some_and(|c| c.link.socket == l.socket)
            {
                map.remove(&l.device);
                true
            } else {
                false
            }
        } else {
            false
        };
        if let Ok(mut live) = self.c.live.lock() {
            for (_, pending) in live.pending.drain() {
                let _ = pending.send(Err(bad(INTERRUPTED)));
            }
        }
        if current {
            if let Some(cli) = &self.g.ports.cli {
                cli.offline(&l.device, l.socket)
            }
            self.g.preview.disconnect(&l.device, l.socket);
            self.changed();
        }
        // device_disconnect compares the socket ID. This also releases
        // an attached socket whose HTTP upgrade failed during install.
        let record = async {
            let mut tx = self.tx().await?;
            if tx.device_disconnect(l).await? {
                tx.interrupt_previous_calls(&l.device, self.g.ports.runtime.as_ref())
                    .await?;
                upgrade::disconnected(&mut tx, &self.g.owner, &l.device).await?;
            }
            tx.commit().await
        };
        if record.await.is_err()
            && let Ok(store) = self.app.store()
        {
            let fallback = core_store::domains::devices::DeviceDisconnected(l);
            if let Err(error) = store
                .register_result(&self.ctx, &self.fence, &fallback)
                .await
            {
                eprintln!(
                    "Device disconnect registration failed ({:?})",
                    error.public().code
                );
            }
        }
        // A replacement can already own the device. Retire only this
        // socket's challenges, including when it was replaced before cleanup.
        if self.c.live.lock().is_ok_and(|live| live.cli)
            && let Ok(env) = self.app.service::<CliEnvironment>()
            && env
                .on_disconnect(&self.app, &self.ctx, &self.fence, &l.device, l.socket)
                .await
                .is_err()
        {
            eprintln!("WARN: CLI login flow cleanup failed");
        }
    }
    async fn check_phone(&self) -> Result<()> {
        let l = &self.c.link;
        if l.phone
            && !self
                .g
                .phone_active(&self.ctx, l, &self.stream.operation())
                .await?
        {
            let mut tx = self.tx().await?;
            tx.guard_connection(l).await?;
            tx.revoke_device(&self.g.owner, &l.device, &Value::Null)
                .await?;
            tx.commit().await?;
            return Err(CoreError::Unauthorized);
        }
        Ok(())
    }
    async fn run(
        &self,
        ws: &mut WebSocket,
        rx: &mut mpsc::Receiver<Outbound>,
        stops: &mut mpsc::Receiver<Message>,
        data: &mut mpsc::Receiver<cli_write::Frame>,
    ) -> Result<()> {
        use futures_util::{SinkExt, StreamExt};
        let (mut sink, mut source) = ws.split();
        let (send, mut queue) = mpsc::channel(256);
        let budget = Arc::new(tokio::sync::Semaphore::new(40 * 1024 * 1024));
        // Keep reading heartbeats and complete DCP pages while a previous
        // receipt commits. The worker owns protocol ordering; inbound bytes
        // and frame count are independently bounded.
        let liveness = Heartbeat::new();
        let pump = async {
            while let Some(Ok(frame)) = source.next().await {
                liveness.received();
                let bytes = match &frame {
                    Message::Close(_) => break,
                    Message::Text(v) => v.len(),
                    Message::Binary(v) => v.len(),
                    Message::Ping(_) | Message::Pong(_) => continue,
                };
                // v1 has no page limit. The pump runs independently of work,
                // so inbound pressure can wait without blocking receipt ACKs.
                let permit = budget
                    .clone()
                    .acquire_many_owned(bytes as u32)
                    .await
                    .map_err(|_| CoreError::Busy)?;
                send.send((frame, permit))
                    .await
                    .map_err(|_| CoreError::Busy)?;
            }
            // Stop CLI admission immediately while still draining the final
            // inbound device receipt before detaching this connection.
            self.c.cli_eof.cancel();
            drop(send);
            std::future::pending::<Result<()>>().await
        };
        let work = async {
            let mut done = self.c.cli_done.subscribe();
            let mut preview = self.c.preview.subscribe();
            let mut round = None;
            let mut bound = false;
            let mut control = VecDeque::new();
            loop {
                // Local control frames always drain before polling another
                // inbound page. They never compete for the CLI sender slots.
                let frame = if let Some(next) = control.pop_front() {
                    Some(next)
                } else {
                    tokio::select! {
                        biased;
                        ()=self.c.stop.cancelled()=>break,
                        Some(frame)=stops.recv(), if bound=>Some(frame),
                        ()=self.c.reconcile_stop.notified(), if bound=>{
                            let mut live=self.c.live.lock().map_err(|_| CoreError::Internal)?;
                            control.append(&mut live.late_stops);
                            None
                        },
                        Some(next)=rx.recv(), if bound=>Some(next.frame),
                        Ok(())=preview.changed(), if bound=>preview.borrow_and_update().clone(),
                        Ok(())=done.changed(), if bound=>{
                            // Release the watch read guard before advance takes
                            // live or calls back into the CLI provider.
                            let completed = *done.borrow_and_update();
                            if let Some(id)=completed {
                                self.advance(&mut control,&mut round,&json!({"type":"cli.synced","syncRoundId":id}))?;
                            }
                            None
                        },
                        ()=self.c.ping.notified(), if bound=>Some(Message::Ping(Bytes::new())),
                        Some(item)=data.recv(), if bound && !self.c.cli_eof.is_cancelled()=>{
                            if !self.g.write_cli(&self.c,item,&mut sink).await { break; }
                            None
                        },
                        next=queue.recv()=>{
                            let Some((frame,_permit))=next else{break};
                            let mut call=self.stream.operation();
                            let outcome = async {
                                let _processing = liveness.begin();
                                let input=Incoming::decode(frame,&mut call).await?;
                                timeout_at(call.deadline,self.receive(input,&mut control,&mut round,&mut bound,&call))
                                    .await.map_err(|_| CoreError::Timeout)?
                            }.await;
                            match outcome {
                                Ok(())=>None,
                                Err(CoreError::Invalid|CoreError::Forbidden|CoreError::Conflict|CoreError::Unauthorized)=>{
                                    let _=timeout(Duration::from_secs(5),sink.send(close(1008,"Invalid DCP message"))).await;
                                    break
                                }
                                _=>break
                            }
                        }
                    }
                };
                if let Some(frame) = frame
                    && (self.c.stop.is_cancelled()
                        || !matches!(
                            timeout(Duration::from_secs(5), sink.send(frame)).await,
                            Ok(Ok(()))
                        ))
                {
                    break;
                }
            }
            Ok(())
        };
        let heartbeat = async {
            let period = Duration::from_secs(15);
            let mut tick = tokio::time::interval_at(Instant::now() + period, period);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut check_budget = HeartbeatCheckBudget::new(HEARTBEAT_TRANSIENT_LIMIT);
            loop {
                tick.tick().await;
                self.g.prune_injections();
                if !liveness.tick() {
                    break;
                }
                let check = async {
                    self.check_phone().await?;
                    self.app
                        .store()?
                        .read(&self.ctx)
                        .await?
                        .check_device_connection(&self.c.link)
                        .await
                }
                .await;
                match check_budget.record(check) {
                    Ok(None) => {}
                    Ok(Some(count)) => {
                        eprintln!(
                            "WARN: device heartbeat check transiently busy ({count}/{HEARTBEAT_TRANSIENT_LIMIT}), keeping connection alive"
                        );
                    }
                    Err(error) => {
                        if matches!(error, CoreError::Busy | CoreError::Timeout) {
                            eprintln!(
                                "WARN: device heartbeat check exhausted transient retry budget ({HEARTBEAT_TRANSIENT_LIMIT}), closing connection"
                            );
                        }
                        return Err(error);
                    }
                }
                self.c.ping.notify_one();
            }
            Ok(())
        };
        tokio::select! {
            biased;
            ()=self.c.stop.cancelled()=>Ok(()),
            ()=self.c.shutdown.cancelled()=>Ok(()),
            ()=self.stream.cancelled()=>Ok(()),
            result=work=>result,
            result=heartbeat=>result,
            result=pump=>result,
        }
    }
    fn advance(
        &self,
        control: &mut VecDeque<Message>,
        round: &mut Option<Round>,
        v: &Value,
    ) -> Result<()> {
        let Some(round) = round else { return Ok(()) };
        for frame in round.observe(v) {
            let synced = frame["type"] == "synced";
            control.push_back(message(frame));
            if synced {
                self.c.live.lock().map_err(|_| CoreError::Internal)?.synced = true;
                if let Some(cli) = &self.g.ports.cli {
                    cli.synced(&self.c.link.device, round.id)
                }
                self.g.online.send_modify(|n| *n = n.wrapping_add(1));
                self.changed();
            }
        }
        Ok(())
    }
    async fn hello(
        &self,
        v: &Value,
        control: &mut VecDeque<Message>,
        round: &mut Option<Round>,
    ) -> Result<()> {
        let link = &self.c.link;
        let hello = Hello::parse(v, link.phone, self.g.ports.cli.is_some())?;
        let mut tx = self.tx().await?;
        tx.device_hello(link, &hello).await?;
        let upgrade_ack = upgrade::connected(
            &mut tx,
            &self.g.owner,
            link,
            &hello.scope["identity"]["nexbot"],
        )
        .await?;
        let calls = tx
            .device_reconcile(link, self.g.ports.runtime.as_ref())
            .await?;
        // Publish the snapshot before committing the transaction. A stop
        // committed earlier is already in calls. A later stop sees this map.
        self.c
            .live
            .lock()
            .map_err(|_| CoreError::Internal)?
            .recovered = calls
            .iter()
            .map(|row| {
                (
                    row.id.clone(),
                    matches!(row.task_status.as_str(), "cancelled" | "cancelling"),
                )
            })
            .collect();
        tx.commit().await?;
        if let Some(receipt) = upgrade_ack {
            upgrade::register_reconnect(&self.app, &self.ctx, &self.fence, &receipt).await?;
        }
        let mut frame = json!({"type":"bound","coreId":self.g.owner.core,"deviceId":link.device,"ownerId":self.g.owner.user});
        if !link.phone
            && let Some(id) = &self.g.owner.nex_user
        {
            frame["nexUserId"] = json!(id)
        }
        if link.phone {
            frame["serverTime"] = json!(now_ms())
        }
        let cli = hello.cli.as_ref();
        {
            let mut state = self.c.live.lock().map_err(|_| CoreError::Internal)?;
            state.cli = cli.is_some();
            #[cfg(feature = "site")]
            {
                state.cli_identity = cli.map(|_| (self.ctx.clone(), self.fence.clone()));
            }
            state.phone_supported =
                link.phone && hello.capabilities.iter().any(|c| c == "device.phone");
            state.preview = hello.preview;
            state.synced = !hello.sync;
            state.info = hello.scope["identity"].get("nexbot").cloned();
        }
        *round = Self::handshake(control, frame, calls, hello.sync, link.phone);
        if !hello.sync {
            self.g.online.send_modify(|n| *n = n.wrapping_add(1));
        }
        self.c
            .live
            .lock()
            .map_err(|_| CoreError::Internal)?
            .cli_round = round.as_ref().map(|r| r.id);
        if let Some(port) = &self.g.ports.cli {
            port.online(&link.device, link.socket, cli, round.as_ref().map(|r| r.id));
            if cli.is_some()
                && let Ok(env) = self.app.service::<CliEnvironment>()
            {
                let session = self.clone();
                tokio::spawn(async move {
                    tokio::select! {
                        _ = session.c.stop.cancelled() => (),
                        _ = session.c.shutdown.cancelled() => (),
                        _ = session.c.cli_eof.cancelled() => (),
                        _ = session.rearm_cli_receipts(&env) => (),
                    }
                });
            }
        }
        self.changed();
        Ok(())
    }
    // The CLI worker installs the socket and consumes its synchronization
    // barrier asynchronously. Never wait for it on the DCP reader itself.
    async fn rearm_cli_receipts(&self, env: &CliEnvironment) {
        let link = &self.c.link;
        let mut delay = Duration::from_millis(100);
        while let Some(current) = env.executor.link(self.ctx.wid(), &link.device) {
            if current.socket != link.socket {
                return;
            }
            if !current.syncing {
                if env
                    .on_ready(&self.app, &self.ctx, &self.fence, &link.device, link.socket)
                    .await
                    .is_err()
                {
                    eprintln!("WARN: CLI receipt lookup resumption failed");
                }
                return;
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(1));
        }
    }
    fn handshake(
        control: &mut VecDeque<Message>,
        mut frame: Value,
        calls: Vec<Outstanding>,
        v2: bool,
        phone: bool,
    ) -> Option<Round> {
        if v2 {
            let mut sync = Round::new(calls);
            frame["syncProtocol"] = json!(2);
            frame["syncRoundId"] = json!(sync.id);
            control.push_back(message(frame));
            control.extend(sync.page().into_iter().map(message));
            return Some(sync);
        }
        control.push_back(message(frame));
        if !phone {
            for call in &calls {
                if matches!(call.task_status.as_str(), "cancelled" | "cancelling") {
                    control.push_back(message(call.cancel()))
                }
            }
        }
        if !calls.is_empty() {
            control.push_back(message(json!({"type":"reconcile","calls":calls.iter().map(|o|o.frame(false,phone)).collect::<Vec<_>>() })))
        }
        None
    }
    async fn receive(
        &self,
        frame: Incoming,
        control: &mut VecDeque<Message>,
        round: &mut Option<Round>,
        bound: &mut bool,
        call: &Call,
    ) -> Result<()> {
        let link = &self.c.link;
        if self.c.stop.is_cancelled() {
            return Err(CoreError::Forbidden);
        }
        let cli = || {
            self.g
                .ports
                .cli
                .as_ref()
                .filter(|_| self.c.live.lock().is_ok_and(|s| s.cli))
                .ok_or(CoreError::Invalid)
        };
        let (mut v, receipt) = match frame {
            Incoming::Text(v, receipt) => (v, receipt),
            Incoming::Binary(bytes) => {
                return cli()?.message(&link.device, link.socket, None, Some(&bytes));
            }
        };
        let kind = v["type"].as_str().ok_or(CoreError::Invalid)?;
        self.check_phone().await?;
        if !*bound && kind != "hello"
            || link.phone && *bound && !matches!(kind, "result" | "unknown")
        {
            return Err(CoreError::Invalid);
        }
        match kind {
            "hello" => {
                self.hello(&v, control, round).await?;
                *bound = true
            }
            "result" => {
                let (id, digest, wire, failed) = receipt.ok_or(CoreError::Invalid)?;
                let proof = ReceiptProof {
                    id: &id,
                    device: &link.device,
                    digest: &digest,
                    wire_hash: &wire,
                    failed,
                };
                let disposition = match register_device_result(
                    &self.app,
                    &self.ctx,
                    &self.fence,
                    link,
                    (&proof, v["result"].take()),
                    self.g.ports.runtime.as_ref(),
                    call,
                )
                .await
                {
                    Ok(status) => status,
                    Err(CoreError::UnknownEffect) => {
                        // Registration exhausted its budget. Leave the device journal
                        // unacknowledged for replay, without interrupting other calls.
                        let store = self.app.store()?;
                        store.validate(&self.ctx, &self.fence).await?;
                        store
                            .read(&self.ctx)
                            .await?
                            .check_device_connection(link)
                            .await?;
                        let pending = self
                            .c
                            .live
                            .lock()
                            .map_err(|_| CoreError::Internal)?
                            .pending
                            .remove(proof.id);
                        if let Some(p) = pending {
                            let _ = p.send(Err(bad(UNCERTAIN)));
                        }
                        return self.advance(control, round, &v);
                    }
                    Err(error) => return Err(error),
                };
                control.push_back(message(json!({"type":"ack","callId":id,"resultHash":wire})));
                if disposition == ReceiptStatus::Duplicate {
                    return self.advance(control, round, &v);
                }
                let mut live = self.c.live.lock().map_err(|_| CoreError::Internal)?;
                live.recovered.remove(proof.id);
                if let Some(p) = live.pending.remove(proof.id) {
                    let _=p.send(Ok(json!({"callId":proof.id,"status":if proof.failed{"failed"}else{"succeeded"}})));
                }
            }
            "unknown" => {
                let id = v["callId"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 100)
                    .ok_or(CoreError::Invalid)?;
                self.g.forget_socket(link, Some(id));
                let record = DeviceUnknown {
                    link,
                    id,
                    runtime: self.g.ports.runtime.as_ref(),
                };
                self.app
                    .store()?
                    .register_result(&self.ctx, &self.fence, &record)
                    .await?;
                let mut live = self.c.live.lock().map_err(|_| CoreError::Internal)?;
                if let Some(p) = live.pending.remove(id) {
                    let _ = p.send(Err(bad(INTERRUPTED)));
                }
            }
            "dcp.sync.done" | "reconcile.page.done" => {}
            s if s.starts_with("cli.") => {
                return cli()?.message(&link.device, link.socket, Some(v), None);
            }
            "computer.frame" | "computer.preview.paused" => self.g.preview.publish(&self.c, &v),
            "nexbot.info" => {
                let mut live = self.c.live.lock().map_err(|_| CoreError::Internal)?;
                if let (Some(existing), Some(changes)) = (
                    live.info.get_or_insert_with(|| json!({})).as_object_mut(),
                    reported(&v["info"]).as_object(),
                ) {
                    existing.extend(changes.clone())
                }
            }
            "nexbot.upgrade.status" => {
                let report = UpgradeProgress {
                    owner: &self.g.owner,
                    link,
                    input: &v,
                    observed_ms: now_ms(),
                };
                self.app
                    .store()?
                    .register_result(&self.ctx, &self.fence, &report)
                    .await?;
            }
            "revoke" if self.g.owner.host.as_ref() != Some(&link.device) => {
                let mut tx = self.tx().await?;

                tx.guard_connection(link).await?;
                tx.revoke_device(
                    &self.g.owner,
                    &link.device,
                    &json!({"selfRevoke":true,"expectedCredentialId":link.credential}),
                )
                .await?;
                tx.mark_interrupted(
                    Some(&link.device),
                    None,
                    true,
                    self.g.ports.runtime.as_ref(),
                )
                .await?;
                tx.commit().await?;
                self.g.forget_socket(link, None);
                self.c.stop.cancel();
            }
            "collector.identity" => {
                let mut tx = self.tx().await?;
                tx.guard_connection(link).await?;
                let mut scope = tx
                    .devices(&self.g.owner, Some(&link.device))
                    .await?
                    .pop()
                    .ok_or(CoreError::Forbidden)?
                    .scope;
                let hello = Hello::parse(&json!({"identity":v,"policyVersion":1}), false, false)?;
                let identity = scope["identity"]
                    .as_object_mut()
                    .ok_or(CoreError::Invalid)?;
                for key in [
                    "tokendanceInstallationId",
                    "collectorOwner",
                    "collectorError",
                ] {
                    identity.remove(key);
                    if let Some(value) = hello.scope["identity"].get(key) {
                        identity.insert(key.into(), value.clone());
                    }
                }
                tx.collector_identity(link, &scope).await?;
                tx.commit().await?;
            }
            "collector.bootstrap" => {
                if let Ok(permit) = self.bootstrap.clone().try_acquire_owned() {
                    let socket = self.clone();
                    let call = call.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        let link = &socket.c.link;
                        let request = Request {
                            app: &socket.app,
                            ctx: &socket.ctx,
                            fence: &socket.fence,
                            call: &call,
                            g: &socket.g,
                        };
                        let response = tokio::select! {
                            biased;
                            ()=socket.c.stop.cancelled()=>return,
                            result=request.auxiliary("device.collector",&link.device,Auxiliary::Bootstrap{link:link.clone()})=>result,
                        };
                        if socket
                            .g
                            .connection(&link.device)
                            .is_some_and(|c| c.link.socket == link.socket)
                        {
                            let _ = socket.c.frame(bootstrap_response(response));
                        }
                    });
                } else {
                    control.push_back(message(bootstrap_response(Err(CoreError::Busy))))
                }
            }
            "telemetry" => {
                if let Some(mut metrics) = telemetry(&v["metrics"], now_ms())
                    && let Some(cpu) = metrics["cpuPercent"].as_f64()
                {
                    let mut live = self.c.live.lock().map_err(|_| CoreError::Internal)?;
                    live.history.push(cpu);
                    if live.history.len() > 12 {
                        live.history.remove(0);
                    }

                    metrics["cpuHistory"] = json!(live.history);
                    live.telemetry = Some(metrics)
                }
            }
            _ => {}
        }
        self.advance(control, round, &v)
    }
}
pub(super) async fn register_device_result(
    app: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    link: &Link,
    (proof, raw): (&ReceiptProof<'_>, Value),
    runtime: &dyn Runtime<PgWrite>,
    call: &Call,
) -> Result<ReceiptStatus> {
    let store = app.store()?;
    let key = app.service::<core_domain::domains::vault::VaultKey>()?;
    let gateway = app.service::<Gateway>()?;
    let files = app.service::<crate::domains::attachments::Files>().ok();
    let injected = gateway.take_injection(ctx.wid(), link, proof);
    let raw = Arc::new(raw);
    let mut previous_masks = None;
    for pass in 0..=MASK_RETRIES {
        call.check()?;
        let (mut masks, read_context) = {
            let mut read = store.read(ctx).await?;
            read.check_device_connection(link).await?;
            let masks = read
                .device_call_masks(&key, proof, injected.as_ref())
                .await?;
            let read_context = if proof.failed {
                DeviceReadContext::NotDeviceRead
            } else {
                read.device_read_media_context(link, proof, Some(fence.epoch()))
                    .await?
            };
            (masks, read_context)
        };
        call.check()?;
        let input = raw.clone();
        let files_for_prep = files.clone();
        let (result, staged_oss_id, retained) = tokio::task::spawn_blocking(move || {
            masks.retain_previous(&mut previous_masks);
            let (mut prepared, masked) = masks.prepare_value(&input)?;
            let staged = match read_context {
                DeviceReadContext::DeviceRead { publish } => {
                    if let Some((media, oss_id)) =
                        read_media::prepare(&masked, publish.as_ref(), files_for_prep.as_deref())
                    {
                        prepared.set_read_media(media);
                        oss_id
                    } else {
                        None
                    }
                }
                DeviceReadContext::NotDeviceRead => None,
            };
            Ok::<_, CoreError>((prepared, staged, previous_masks))
        })
        .await
        .map_err(|_| CoreError::Internal)??;
        call.check()?;
        let receipt = DeviceReceipt {
            link,
            proof,
            result: &result,
            runtime,
        };
        let outcome = store.register_result(ctx, fence, &receipt).await;
        // A vault edit invalidates only the CPU work, never the original call.
        if pass < MASK_RETRIES
            && matches!(
                outcome,
                Err(CoreError::Vault {
                    code: Some("device_masks_changed"),
                    ..
                })
            )
        {
            previous_masks = retained;
            continue;
        }
        if matches!(outcome, Ok(ReceiptStatus::Settled))
            && let (Some(files), Some(id)) = (files.as_ref(), staged_oss_id)
        {
            tokio::spawn(crate::domains::attachments::persist_staged(
                app.clone(),
                ctx.clone(),
                fence.clone(),
                files.clone(),
                id,
            ));
        }
        return outcome;
    }
    Err(CoreError::Conflict)
}

type DecodedReceipt = (String, String, String, bool);
pub(super) fn decode_frame(text: &str) -> Result<(Value, Option<DecodedReceipt>)> {
    let value: Value = serde_json::from_str(text).map_err(|_| CoreError::Invalid)?;
    let receipt = if value["type"] == "result" {
        let receipt: Receipt = serde_json::from_str(text).map_err(|_| CoreError::Invalid)?;
        // Receipt validates required and duplicate fields. Hash the tree
        // already decoded above instead of parsing the large body again.
        let wire = hash(&masked_device_json(&value["result"])?);
        if wire != receipt.result_hash || receipt.call_id.is_empty() || receipt.call_id.len() > 100
        {
            return Err(CoreError::Invalid);
        }
        Some((receipt.call_id, receipt.argument_hash, wire, receipt.failed))
    } else {
        None
    };
    Ok((value, receipt))
}
fn bootstrap_response(response: Result<Value>) -> Value {
    match response {
        Ok(Value::Null)
        | Err(CoreError::Legacy {
            code: Some("domain_unavailable"),
            ..
        }) => {
            json!({"type":"collector.bootstrap.result","ok":false,"error":"not_configured"})
        }
        Err(CoreError::Legacy {
            code: Some("workspace_unlinked"),
            ..
        }) => json!({"type":"collector.bootstrap.result","ok":false,"error":"workspace_unlinked"}),
        Ok(payload) => json!({"type":"collector.bootstrap.result","ok":true,"payload":payload}),
        Err(_) => {
            json!({"type":"collector.bootstrap.result","ok":false,"error":"bootstrap_failed"})
        }
    }
}
pub(super) fn command_frame(op: &mut Operation, at: i64, admission: Result<()>) -> Result<Message> {
    let result = admission.and_then(|()| {
        let cmd = Command {
            kind: "call",
            call_id: &op.id,
            canonical_envelope: &op.envelope,
            argument_hash: &op.digest,
            local_policy_version: op.policy,
            lease_seq: 1,
            lease_ms: 30000,
            lease_expires_at: at + 30000,
            deadline_at: at + 120000,
            args: &op.args,
            secret_material: op.secret.as_ref(),
        };
        serde_json::to_string(&cmd)
            .map(|text| Message::Text(text.into()))
            .map_err(|_| CoreError::Internal)
    });
    op.clear_secret();
    result
}

struct PendingCall<'a> {
    gateway: &'a Gateway,
    connection: &'a Connection,
    id: &'a str,
}
impl Drop for PendingCall<'_> {
    fn drop(&mut self) {
        self.gateway
            .forget_socket(&self.connection.link, Some(self.id));
        if let Ok(mut live) = self.connection.live.lock() {
            live.pending.remove(self.id);
        }
    }
}
fn previous_dispatch(id: &str, state: Option<EffectState>) -> Result<Option<Value>> {
    match state {
        Some(EffectState::Sent) => Ok(Some(json!({"callId":id,"status":"received"}))),
        Some(EffectState::Unknown | EffectState::Sending) => Err(bad(UNCERTAIN)),
        Some(EffectState::Failed | EffectState::Cancelled) => Err(CoreError::Conflict),
        _ => Ok(None),
    }
}
impl Gateway {
    pub(super) async fn phone_active(
        &self,
        ctx: &WorkspaceContext,
        link: &Link,
        call: &Call,
    ) -> Result<bool> {
        let result = match link.session.as_deref() {
            Some(id) => timeout_at(
                call.deadline,
                self.ports.identity.phone_active(ctx, id, call),
            )
            .await
            .unwrap_or(Err(CoreError::Timeout)),
            None => Err(CoreError::Unauthorized),
        };
        if !matches!(result, Ok(true)) {
            self.forget_socket(link, None);
        }
        result
    }

    /// Wait for the committed result, not just for the socket send. D08 owns
    /// the masked result. The return value is an acknowledgement only.
    pub async fn execute(
        app: &AppState,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        id: &str,
        device: &str,
        call: &Call,
    ) -> Result<Value> {
        let g = app.service::<Gateway>()?;
        let r = Request {
            app,
            ctx,
            fence,
            call,
            g: &g,
        };
        if g.connection(device).is_none() {
            // A wake is itself an external effect. Verify the authorized
            // target before waking and reload the call after reconnect.
            call.check()?;
            let mut tx = app.store()?.read(ctx).await?;
            let prepared = g.ports.views.wake_operation(&mut tx, id).await?;
            if prepared.id != id
                || prepared.device != device
                || !prepared.running
                || hash(&prepared.envelope) != prepared.digest
            {
                return Err(CoreError::Forbidden);
            }
            drop(prepared);
            if let Some(result) = previous_dispatch(id, tx.device_effect(device, id).await?)? {
                return Ok(result);
            }
            drop(tx);
            let _ = Self::wake_device(app, ctx, fence, id, device, call).await;
        }
        let c = g.connection(device).ok_or(bad(OFFLINE))?;
        let _queue = timeout_at(call.deadline, c.queue.lock())
            .await
            .map_err(|_| CoreError::Timeout)?;
        if !c.ready() {
            return Err(bad("设备正在同步状态，请稍后重试"));
        }
        if c.link.phone && !g.phone_active(ctx, &c.link, call).await? {
            return Err(bad("手机未授权或登录已失效"));
        }
        let mut tx = r.write().await?;
        let prepared = g.ports.runtime.prepare(&mut tx, id).await?;
        if prepared.device != device
            || prepared.id != id
            || hash(&prepared.envelope) != prepared.digest
        {
            return Err(CoreError::Forbidden);
        }
        if let Some(blocked) = tx
            .screen_conflict(&prepared, g.ports.runtime.as_ref())
            .await?
        {
            return Ok(blocked);
        }
        let digest = prepared.digest.clone();
        drop(prepared);
        if let Some(result) = previous_dispatch(id, tx.device_effect(device, id).await?)? {
            return Ok(result);
        }
        // A full control queue is conclusive evidence that nothing was
        // submitted. Reserve capacity before taking any durable occupancy.
        let order = c
            .call_order
            .clone()
            .try_lock_owned()
            .map_err(|_| CoreError::Busy)?;
        let slot = c.send.try_reserve().map_err(|_| CoreError::Busy)?;
        let key = tx.device_intent("device.call", id, device).await?;
        let attempt = tx.device_claim(&key).await?;
        tx.commit().await?;
        let started = async {
            let mut tx = r.write().await?;
            let op = g.ports.runtime.prepare(&mut tx, id).await?;
            if op.id != id
                || op.device != device
                || op.digest != digest
                || hash(&op.envelope) != digest
            {
                return Err(CoreError::InputMismatch);
            }
            let issued = Instant::now();
            let at = tx.begin_device_call(&c.link, &attempt, &op).await?;
            let injection = if op.secret.is_some() {
                let key = app.service::<core_domain::domains::vault::VaultKey>()?;
                Some(tx.capture_device_injection(&op, &key).await?)
            } else {
                None
            };
            call.check()?;
            if !c.ready() {
                return Err(CoreError::Busy);
            }
            let notices = injection
                .as_ref()
                .map(|_| app.store().map(|s| s.subscribe()))
                .transpose()?;
            tx.commit().await?;
            Ok((at, op, injection, issued, notices))
        }
        .await;
        let (at, mut op, injection, issued, mut notices) = match started {
            Ok(op) => op,
            Err(error) => {
                // Compare the attempt and state: a lost COMMIT reply may
                // already have moved this operation to sending.
                let mut tx = app.store()?.write(ctx, fence).await?;
                tx.release_device_claim(&attempt).await?;
                tx.commit().await?;
                return Err(error);
            }
        };
        let (sender, mut rx) = oneshot::channel();
        c.live
            .lock()
            .map_err(|_| CoreError::Internal)?
            .pending
            .insert(id.into(), sender);
        let pending = PendingCall {
            gateway: &g,
            connection: &c,
            id,
        };
        let admission = app
            .store()?
            .validate(ctx, fence)
            .await
            .and_then(|()| call.check())
            .and_then(|()| {
                (c.ready() && !c.send.is_closed())
                    .then_some(())
                    .ok_or(CoreError::Busy)
            });
        let frame = match command_frame(&mut op, at, admission) {
            Ok(frame) => frame,
            Err(error) => {
                // Neither copy should survive even the rollback bookkeeping.
                drop(injection);
                let mut tx = app.store()?.write(ctx, fence).await?;
                tx.mark_interrupted(Some(device), Some(id), true, g.ports.runtime.as_ref())
                    .await?;
                tx.close_unsent_device_call(&g.owner, device, id, g.ports.runtime.as_ref())
                    .await?;
                tx.commit().await?;
                return Err(error);
            }
        };
        if let Some(injection) = injection {
            g.remember_injection(ctx.wid(), &c.link, &op, injection, issued);
        }
        slot.send(Outbound {
            frame,
            _order: Some(order),
        });
        let deadline = call.deadline.min(issued + Duration::from_secs(125));
        let store = app.store()?;
        loop {
            tokio::select! {
                result=&mut rx=>return result.map_err(|_|bad(INTERRUPTED))?,
                ()=tokio::time::sleep_until(deadline)=>break,
                ()=c.stop.cancelled()=>break,
                ()=call.cancel.cancelled()=>break,
                ()=injections::invalidated(store,ctx,&c.link,id,&mut notices), if notices.is_some()=>{
                    g.forget_socket(&c.link,Some(id));
                    notices=None;
                }
            }
        }
        drop(pending);
        let mut tx = app.store()?.write(ctx, fence).await?;
        tx.mark_interrupted(Some(device), Some(id), true, g.ports.runtime.as_ref())
            .await?;
        tx.commit().await?;
        let mut row = json!({"id":id,"argument_hash":op.digest});
        if c.link.phone {
            row["operation"] = json!(op.operation())
        }
        if !c.stop.is_cancelled() && app.store()?.validate(ctx, fence).await.is_ok() {
            let _ = c.frame(json!({"type":"reconcile","calls":[row]}));
        }
        Err(bad(UNCERTAIN))
    }
}

impl Gateway {
    pub async fn cancel_task(
        app: &AppState,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        task: &str,
    ) -> Result<()> {
        let gateway = app.service::<Gateway>()?;
        let store = app.store()?;
        let mut after = None;
        let mut error = None;
        loop {
            if app.shutdown.is_cancelled() {
                return Err(CoreError::Busy);
            }
            let mut tx = store.write(ctx, fence).await?;
            let page = tx
                .cancel_device_task(task, gateway.ports.runtime.as_ref(), after)
                .await?;
            tx.commit().await?;
            gateway.forget_task(ctx.wid(), task);
            error = error.or(page.error);
            gateway.deliver_stops(app, ctx, fence, page.targets).await?;
            after = page.next;
            if after.is_none() {
                return error.map_or(Ok(()), Err);
            }
        }
    }

    async fn deliver_stops(
        &self,
        app: &AppState,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        targets: Vec<core_store::domains::devices::CancelTarget>,
    ) -> Result<()> {
        let store = app.store()?;
        use futures_util::{StreamExt, stream};
        // One blocked device must not delay healthy devices on the same task.
        let mut deliveries = stream::iter(targets)
            .map(|(device, id, digest, key)| async move {
                let delivery: Result<()> = async {
                    let c = self.connection(&device).ok_or(CoreError::Busy)?;
                    if !c.direct_stop(&id, &digest)? {
                        // The committed intent also survives a crash before hello.
                        let mut tx = store.write(ctx, fence).await?;
                        tx.drop_unsent_cancel(&key).await?;
                        tx.commit().await?;
                        return Ok(());
                    }
                    let mut tx = store.write(ctx, fence).await?;
                    let active = tx.begin_device_cancel(&c.link, &id, &digest).await?;
                    tx.commit().await?;
                    if !active {
                        return Ok(());
                    }
                    let enqueue = async {
                        // The writer drops the order guard on dequeue. Never wait
                        // for it or for channel capacity while holding a transaction.
                        drop(c.call_order.lock().await);
                        if let Some(pending) = c
                            .live
                            .lock()
                            .map_err(|_| CoreError::Internal)?
                            .pending
                            .remove(&id)
                        {
                            let _ = pending.send(Err(bad("用户停止了设备执行，等待设备确认结果")));
                        }
                        c.cancel
                            .send(message(
                                json!({"type":"cancel","callId":id,"argumentHash":digest}),
                            ))
                            .await
                            .map_err(|_| CoreError::Busy)
                    };
                    let queued = tokio::select! {
                        biased;
                        ()=c.stop.cancelled()=>false,
                        result=timeout(Duration::from_secs(1),enqueue)=>matches!(result,Ok(Ok(()))),
                    };
                    if !queued {
                        c.stop.cancel();
                        let mut tx = store.write(ctx, fence).await?;
                        tx.interrupt_device_cancel(&device, &id).await?;
                        tx.commit().await?;
                        return Err(CoreError::Busy);
                    }
                    Ok(())
                }
                .await;
                (key, delivery)
            })
            .buffer_unordered(8);
        while let Some((key, delivery)) = deliveries.next().await {
            match delivery {
                Err(CoreError::StaleFence) => return Err(CoreError::StaleFence),
                Err(_) => {
                    // A result might have raced this cleanup. Only a still
                    // unclaimed cancellation can be retired here.
                    let cleanup: Result<()> = async {
                        let mut tx = store.write(ctx, fence).await?;
                        tx.drop_unsent_cancel(&key).await?;
                        tx.commit().await?;
                        Ok(())
                    }
                    .await;
                    if matches!(cleanup, Err(CoreError::StaleFence)) {
                        return Err(CoreError::StaleFence);
                    }
                    eprintln!("WARN: device cancellation deferred to reconciliation");
                }
                Ok(()) => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn large_frames_keep_their_decode_budget_and_heartbeat_during_work() {
        let start = Instant::now();
        let normal = start + Duration::from_secs(5);
        let pad = "z".repeat(20 * 1024);
        let info = json!({"inner":{"type":"result"}, "data":pad, "type":"nexbot.info"}).to_string();
        let receipt = json!({"data":pad,"type":"result"}).to_string();
        assert_eq!(decode_deadline(&info, start, normal).unwrap(), normal);
        assert_eq!(
            decode_deadline(&receipt, start, normal).unwrap(),
            start + Duration::from_secs(15)
        );
        assert!(decode_deadline(r#"{"type":"result","type":"other"}"#, start, normal).is_err());

        let heartbeat = Heartbeat::new();
        assert!(heartbeat.tick());
        let work = heartbeat.begin();
        tokio::time::advance(Duration::from_secs(15)).await;
        assert!(heartbeat.tick());
        drop(work);
        assert!(heartbeat.tick());
        assert!(!heartbeat.tick());
    }

    #[tokio::test]
    async fn only_validated_receipts_get_the_longer_window() {
        let mut call = Call {
            deadline: Instant::now() + Duration::from_secs(5),
            cancel: CancellationToken::new(),
        };
        let short = call.deadline;
        Incoming::decode(message(json!({"type":"hello"})), &mut call)
            .await
            .unwrap();
        assert_eq!(short, call.deadline);
        let mut frame = json!({"type":"result","callId":"c","argumentHash":hash("{}"),"resultHash":"bad","result":{}});
        assert!(
            Incoming::decode(message(frame.clone()), &mut call)
                .await
                .is_err()
        );
        assert_eq!(short, call.deadline);
        frame["resultHash"] = json!(hash("{}"));
        Incoming::decode(message(frame), &mut call).await.unwrap();
        assert!(call.deadline >= short + Duration::from_secs(55));
    }

    #[test]
    fn handshake_drains_full_cancel_pages_without_cli_channel() {
        for v2 in [false, true] {
            let calls = (0..300)
                .map(|i| Outstanding {
                    id: i.to_string(),
                    argument_hash: hash("{}"),
                    task_status: "cancelled".into(),
                    operation: None,
                })
                .collect();
            let mut control = VecDeque::new();
            let round = Socket::handshake(&mut control, json!({"type":"bound"}), calls, v2, false);
            let count = if v2 { 100 } else { 300 };
            assert_eq!(round.is_some(), v2);
            assert_eq!(control.len(), count + 2);
            let mut next = || {
                serde_json::from_str::<Value>(control.pop_front().unwrap().to_text().unwrap())
                    .unwrap()
            };
            assert_eq!(next()["type"], "bound");
            for i in 0..count {
                let frame = next();
                assert_eq!(frame["type"], "cancel");
                assert_eq!(frame["callId"], i.to_string());
            }
            let frame = next();
            assert_eq!(frame["type"], "reconcile");
            assert_eq!(frame["calls"].as_array().unwrap().len(), count);
            if v2 {
                assert_eq!(frame["hasMore"], true)
            }
        }
        assert_eq!(
            bootstrap_response(Ok(Value::Null))["error"],
            "not_configured"
        );
    }

    #[test]
    fn heartbeat_check_budget_tolerates_bounded_transient_errors_only() {
        let mut budget = HeartbeatCheckBudget::new(HEARTBEAT_TRANSIENT_LIMIT);
        assert_eq!(budget.record(Ok(())), Ok(None));
        assert_eq!(budget.record(Err(CoreError::Busy)), Ok(Some(1)));
        assert_eq!(budget.record(Err(CoreError::Timeout)), Ok(Some(2)));
        assert_eq!(budget.record(Err(CoreError::Busy)), Ok(Some(3)));
        assert_eq!(budget.record(Err(CoreError::Busy)), Err(CoreError::Busy));

        // A healthy check resets the consecutive counter.
        assert_eq!(budget.record(Ok(())), Ok(None));
        assert_eq!(budget.record(Err(CoreError::Timeout)), Ok(Some(1)));

        // Definitive invalidation or revocation errors fail immediately.
        for fatal in [
            CoreError::Forbidden,
            CoreError::Unauthorized,
            CoreError::StaleFence,
            CoreError::Internal,
        ] {
            let mut fresh = HeartbeatCheckBudget::new(HEARTBEAT_TRANSIENT_LIMIT);
            assert_eq!(fresh.record(Err(fatal.clone())), Err(fatal));
        }
    }
}
