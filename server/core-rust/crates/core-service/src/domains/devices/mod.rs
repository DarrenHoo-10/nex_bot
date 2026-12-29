mod cli_write;
mod dcp;
mod directory;
pub use directory::confirmed_pairing;
mod injections;
mod preview;
mod read_media;
mod review;
mod upgrade;
mod wake;
use crate::http::{
    self, ApiError, AppState, LegacyJson, LegacyQuery, Required, Route, StreamContext, Timeout,
    jobs, legacy,
};
use axum::{
    body::Bytes,
    extract::{
        State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, Uri},
    response::Response,
    routing::{get, post},
};
use core_domain::{
    CoreError, Result,
    access::{Principal, WorkspaceContext, WriteFence},
    domains::{
        attachments::text,
        devices::*,
        sync_push::{error, now_ms, session},
    },
    legacy_digest::hash,
    ports::Call,
};
use core_store::{
    Store, WriteTx,
    domains::devices::Device,
    events::EffectState,
    postgres::{Outcome, PgRead, PgWrite, registration::OutboxResult},
};
use core_wire::public::RouteId;
use core_wire::{
    domains::devices::{Command, DeviceQuery, Receipt},
    public::LegacyResponse,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::{Instant, timeout, timeout_at},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
type Reply = std::result::Result<Response, ApiError>;
pub const ROUTES: &[Route] = &[
    Route::new("/api/devices/hold-status", Timeout::Normal, || get(hold)),
    Route::new("/api/devices/claim", Timeout::Normal, || post(claim))
        .csrf(http::Csrf::SameSite("Invalid request")),
    Route::new("/api/devices", Timeout::Normal, || post(manage)),
    Route::new("/api/devices/phone", Timeout::Normal, || post(manage)),
    Route::new("/api/devices/binding", Timeout::Normal, || {
        get(binding).post(manage)
    }),
    Route::new("/api/devices/revoke", Timeout::Normal, || post(manage)),
    Route::new("/api/devices/rename", Timeout::Normal, || post(manage)),
    Route::new("/api/devices/delete", Timeout::Normal, || post(manage)),
    Route::new("/api/devices/clean-offline", Timeout::Normal, || {
        post(manage)
    }),
    Route::new("/api/devices/nexbot/status", Timeout::Normal, || {
        post(manage)
    }),
    Route::new("/api/devices/nexbot/upgrade", Timeout::Normal, || {
        post(manage)
    }),
    Route::new("/api/node", Timeout::Normal, || post(manage)),
    Route::new("/api/node/reconcile", Timeout::Normal, || post(manage)),
    Route::new("/dcp/v1/connect", Timeout::Stream, || get(dcp::connect)).write(),
    Route::new("/api/computer/stream", Timeout::Stream, || {
        get(preview::connect)
    }),
];
pub const JOBS: &[jobs::Job] = &[
    directory::JOB,
    review::JOB,
    jobs::Job {
        name: "devices.recover",
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Cancel,
        wake_topics: &["devices.recover"],
        run: |run| {
            Box::pin(async move {
                let g = run.state.service::<Gateway>()?;
                g.prune_injections();
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                let more = tx
                    .sweep_devices(
                        matches!(run.phase, jobs::Phase::Recover),
                        g.ports.runtime.as_ref(),
                    )
                    .await?;
                tx.commit().await?;
                Ok(Some(
                    Instant::now()
                        + if more {
                            Duration::ZERO
                        } else {
                            Duration::from_secs(15)
                        },
                ))
            })
        },
    },
];
pub struct Ports {
    pub identity: Arc<dyn Identity>,
    pub finance: Arc<dyn FinanceSessions<PgWrite>>,
    pub runtime: Arc<dyn Runtime<PgWrite>>,
    pub views: Arc<dyn Views<PgRead, PgWrite>>,
    pub wake: Arc<dyn WakePort<PgRead>>,
    pub auxiliary: Arc<dyn AuxiliaryPort>,
    pub updates: Arc<dyn Updates>,
    pub cli: Option<Arc<dyn Cli>>,
}
pub struct Gateway {
    pub owner: Owner,
    pub ports: Ports,
    links: Mutex<HashMap<String, Arc<Connection>>>,
    online: watch::Sender<u64>,
    waking: wake::Flights,
    preview: preview::Hub,
    directory_cursor: Mutex<String>,
    injections: Mutex<HashMap<InjectionKey, injections::Cached>>,
}
#[derive(Hash, PartialEq, Eq)]
struct InjectionKey(Uuid, String, String);

// Keep the call's place until the single WebSocket writer dequeues it.
// A priority stop may overtake other traffic, never the call it stops.
struct Outbound {
    frame: Message,
    _order: Option<tokio::sync::OwnedMutexGuard<()>>,
}
struct Connection {
    link: Link,
    stop: CancellationToken,
    // Control frames share FIFO ordering with calls, never with CLI data.
    send: mpsc::Sender<Outbound>,
    call_order: Arc<tokio::sync::Mutex<()>>,
    cancel: mpsc::Sender<Message>,
    reconcile_stop: tokio::sync::Notify,
    preview: watch::Sender<Option<Message>>,
    cli_data: mpsc::Sender<cli_write::Frame>,
    cli_eof: CancellationToken,
    shutdown: CancellationToken,
    cli_done: watch::Sender<Option<Uuid>>,
    ping: tokio::sync::Notify,
    live: Mutex<Live>,
    queue: tokio::sync::Mutex<()>,
}
#[derive(Default)]
struct Live {
    #[cfg(feature = "site")]
    cli_identity: Option<(WorkspaceContext, WriteFence)>,
    synced: bool,
    preview: bool,
    cli: bool,
    cli_round: Option<Uuid>,
    phone_supported: bool,
    info: Option<Value>,
    telemetry: Option<Value>,
    history: Vec<f64>,
    pending: HashMap<String, oneshot::Sender<Result<Value>>>,
    // One entry per call in this socket's hello snapshot. true means
    // this reconnect already owns a stop (including later v2 pages).
    recovered: HashMap<String, bool>,
    late_stops: std::collections::VecDeque<Message>,
}
impl Connection {
    fn frame(&self, v: Value) -> Result<()> {
        self.send
            .try_send(Outbound {
                frame: message(v),
                _order: None,
            })
            .map_err(|_| CoreError::Busy)
    }
    fn direct_stop(&self, id: &str, digest: &str) -> Result<bool> {
        let mut live = self.live.lock().map_err(|_| CoreError::Internal)?;
        if let Some(scheduled) = live.recovered.get_mut(id) {
            if !*scheduled {
                *scheduled = true;
                // The cancellation committed after the hello snapshot.
                // Keep it behind bound, with at most one slot per recovered call.
                live.late_stops.push_back(message(
                    json!({"type":"cancel","callId":id,"argumentHash":digest}),
                ));
                self.reconcile_stop.notify_one();
            }
            return Ok(false);
        }
        Ok(live.synced && !self.stop.is_cancelled())
    }
    fn ready(&self) -> bool {
        !self.stop.is_cancelled() && self.live.lock().is_ok_and(|l| l.synced)
    }
}
impl Gateway {
    /// A watch revision is not an online count. Detect lock failure on both levels.
    pub fn ready_count(&self) -> Result<u64> {
        let links = self.links.lock().map_err(|_| CoreError::Busy)?;
        let mut n = 0;
        for link in links.values() {
            let live = link.live.lock().map_err(|_| CoreError::Busy)?;
            if live.synced && !link.stop.is_cancelled() && !link.shutdown.is_cancelled() {
                n += 1;
            }
        }
        Ok(n)
    }
    pub fn new(owner: Owner, ports: Ports) -> Self {
        Self {
            owner,
            ports,
            links: Mutex::default(),
            online: watch::channel(0).0,
            waking: Default::default(),
            preview: Default::default(),
            directory_cursor: Default::default(),
            injections: Default::default(),
        }
    }
    fn connection(&self, id: &str) -> Option<Arc<Connection>> {
        self.links
            .lock()
            .ok()?
            .get(id)
            .filter(|v| !v.stop.is_cancelled())
            .cloned()
    }
    pub fn telemetry(&self, device: &str) -> Option<Value> {
        self.connection(device)?.live.lock().ok()?.telemetry.clone()
    }
    #[cfg(feature = "site")]
    pub(crate) fn live_connection(&self, id: &str, socket: Uuid) -> bool {
        self.connection(id)
            .is_some_and(|c| c.link.socket == socket && c.ready())
    }
    #[cfg(feature = "site")]
    pub(crate) fn external_status(&self, id: &str, socket: Uuid) -> Result<(bool, Value)> {
        let Some(link) = self
            .connection(id)
            .filter(|c| c.link.socket == socket && c.ready())
        else {
            return Ok((false, json!([])));
        };
        let state = link.live.lock().map_err(|_| CoreError::Internal)?;
        let engines = state
            .info
            .as_ref()
            .and_then(|i| i["cliAgents"]["engines"].as_array())
            .cloned()
            .unwrap_or_default();
        Ok((true, Value::Array(engines)))
    }
    pub fn online(&self, id: &str) -> bool {
        self.connection(id).is_some_and(|c| c.ready())
    }
    pub fn close(&self, id: &str) {
        self.close_current(id, None);
    }
    /// Returns true only when this call initiates shutdown of the named
    /// socket. A delayed disconnect must not close its replacement.
    pub fn close_socket(&self, device: &str, socket: Uuid) -> bool {
        self.close_current(device, Some(socket))
    }
    fn close_current(&self, device: &str, expected: Option<Uuid>) -> bool {
        // Serialize the comparison and cancellation with Socket::install.
        let Ok(links) = self.links.lock() else {
            return false;
        };
        let Some(current) = links.get(device) else {
            return false;
        };
        if expected.is_some_and(|socket| socket != current.link.socket)
            || current.stop.is_cancelled()
        {
            return false;
        }
        current.stop.cancel();
        self.forget_socket(&current.link, None);
        true
    }
    pub async fn wait_for_online(&self, id: &str, limit: Duration) -> bool {
        let mut rx = self.online.subscribe();
        let _ = timeout(limit.max(Duration::from_millis(100)), async {
            while !self.online(id) && rx.changed().await.is_ok() {}
        })
        .await;
        self.online(id)
    }
    pub fn cli_synced(&self, id: &str, socket: Uuid, round: Uuid) -> Result<()> {
        let c = self
            .connection(id)
            .filter(|c| c.link.socket == socket)
            .ok_or(CoreError::Forbidden)?;
        let live = c.live.lock().map_err(|_| CoreError::Internal)?;
        if live.cli_round == Some(round) {
            c.cli_done.send_replace(Some(round));
        }
        Ok(())
    }
    pub fn cli_send(&self, id: &str, socket: Uuid, frame: Message) -> Result<()> {
        let c = self.cli_target(id, socket, &frame)?;
        c.cli_data
            .try_send(cli_write::Frame::Untracked(frame))
            .map_err(|_| CoreError::Busy)
    }
}
fn message(v: Value) -> Message {
    Message::Text(v.to_string().into())
}
fn close(code: u16, reason: &'static str) -> Message {
    Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    }))
}
fn ok(value: Value) -> Response {
    legacy(LegacyResponse {
        status: 200,
        body: value,
    })
}
fn bearer(headers: &HeaderMap) -> Result<&str> {
    headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .filter(|s| !s.is_empty())
        .ok_or(CoreError::Unauthorized)
}
async fn device_login(app: &AppState, ctx: &WorkspaceContext, headers: &HeaderMap) -> Result<Link> {
    let Principal::Device(device) = ctx.principal() else {
        return Err(CoreError::Unauthorized);
    };
    let link = app
        .store()?
        .read(ctx)
        .await?
        .device_token(bearer(headers)?)
        .await?;
    if *device != link.device {
        return Err(CoreError::Unauthorized);
    }
    Ok(link)
}
async fn hold(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    headers: HeaderMap,
    LegacyQuery(q): LegacyQuery<DeviceQuery>,
) -> Reply {
    let g = app.service::<Gateway>()?;
    let Principal::Device(device) = ctx.principal() else {
        return Err(CoreError::Unauthorized.into());
    };
    let store = app.store()?;
    let fence = ctx.claim(store, &call).await?;
    let mut tx = store.write(&ctx, &fence).await?;
    tx.lock_workflow().await?;
    let link = tx.device_token(bearer(&headers)?).await?;
    if link.device != *device {
        return Err(CoreError::Unauthorized.into());
    }
    let number = |s: &str| {
        if s.trim().is_empty() {
            0.
        } else {
            s.trim().parse().unwrap_or(f64::NAN)
        }
    };
    let response = g
        .ports
        .views
        .hold(
            &mut tx,
            &link.device,
            q.lease.as_deref(),
            number(&q.started_at),
            number(&q.seq),
        )
        .await?;
    call.check()?;
    tx.commit().await?;
    Ok(ok(response))
}
struct Request<'a> {
    app: &'a AppState,
    ctx: &'a WorkspaceContext,
    fence: &'a WriteFence,
    call: &'a Call,
    g: &'a Gateway,
}
impl Request<'_> {
    async fn write(&self) -> Result<PgWrite> {
        self.call.check()?;
        self.app.store()?.write(self.ctx, self.fence).await
    }
    async fn check_before_send(&self, attempt: &core_store::postgres::Attempt) -> Result<()> {
        let store = self.app.store()?;
        if let Err(e) = store
            .validate(self.ctx, self.fence)
            .await
            .and_then(|()| self.call.check())
        {
            // Still before the first external poll. Never downgrade an
            // already-fenced writer, and never guess after transport entry.
            let mut tx = store.write(self.ctx, self.fence).await?;
            let outcome = if attempt.kind == "device.directory" {
                Outcome::RetryNotExecuted
            } else {
                Outcome::Failed
            };
            tx.finish(attempt, outcome).await?;
            tx.commit().await?;
            return Err(e);
        }
        Ok(())
    }
    async fn auxiliary(&self, kind: &str, target: &str, op: Auxiliary) -> Result<Value> {
        self.g.ports.auxiliary.available_for(&op)?;
        let mut tx = self.write().await?;
        let operation = if kind == "device.collector" {
            Uuid::new_v4()
        } else {
            self.ctx.request_id()
        };
        let key = tx
            .device_intent(kind, &operation.to_string(), target)
            .await?;
        tx.retire_device_effects(kind, target, &key).await?;
        let attempt = tx.device_claim(&key).await?;
        self.call.check()?;
        tx.sending(&attempt).await?;
        tx.commit().await?;
        self.check_before_send(&attempt).await?;
        let result = timeout_at(
            self.call.deadline,
            self.g
                .ports
                .auxiliary
                .perform(self.ctx, key.as_str(), op, self.call),
        )
        .await
        .unwrap_or(Err(CoreError::UnknownEffect));
        let receipt = match &result {
            Ok(_) => OutboxResult::Sent(&attempt, "accepted"),
            // These two decisions are made before contacting the collector service.
            Err(CoreError::Legacy {
                code: Some("workspace_unlinked" | "collector_preflight_failed"),
                ..
            }) if kind == "device.collector" => OutboxResult::Failed(&attempt),
            _ => OutboxResult::Unknown(&attempt),
        };
        self.app
            .store()?
            .register_result(self.ctx, self.fence, &receipt)
            .await?;
        result
    }
    async fn paired(&self, pair: core_wire::domains::devices::Paired) -> Reply {
        let device = &pair.device_id;
        if let Some(credential) = &pair.credential_id
            && let Some(old) = self.g.connection(device)
            && &old.link.credential != credential
        {
            old.stop.cancel()
        }
        self.sync_now(device).await;
        Ok(ok(json!(pair)))
    }
    async fn revoke(&self, id: &str, input: &Value) -> Result<Value> {
        self.revoke_checked(id, input, None).await
    }
    async fn revoke_checked(
        &self,
        id: &str,
        input: &Value,
        offline: Option<(&str, Option<&str>)>,
    ) -> Result<Value> {
        let mut tx = self.write().await?;
        if let Some((caller, previous)) = offline {
            tx.lock_workflow().await?;
            let current = tx.devices(&self.g.owner, Some(id)).await?.pop();
            if self.g.owner.host.as_deref() == Some(id)
                || self.g.connection(id).is_some()
                || current.is_none_or(|d| {
                    d.status != "bound"
                        || d.platform == "android"
                        || d.session.as_deref() == Some(caller)
                        || d.session.as_deref().is_some_and(|s| Some(s) != previous)
                })
                || tx
                    .external_device_wake_info(id)
                    .await?
                    .is_some_and(|w| w.wakeable)
            {
                return Ok(json!({"revoked":false}));
            }
        }
        let reason = tx.revoke_device(&self.g.owner, id, input).await?;
        if reason.is_none() {
            let runtime = self.g.ports.runtime.as_ref();
            tx.require_device_settlement(id, runtime).await?;
            if is_self_revoke(input) {
                tx.mark_interrupted(Some(id), None, true, runtime).await?;
            } else {
                tx.close_removed_device(&self.g.owner, id, runtime).await?;
            }
        }
        tx.commit().await?;
        if let Some(reason) = reason {
            return Ok(json!({"ok":true,"revoked":false,"reason":reason}));
        }
        self.g.forget_injection(self.ctx.wid(), id, None);
        // A socket may have finished installing while the revocation waited.
        // Re-read after commit, without terminating a later, valid re-pair.
        if let Some(current) = self.g.connection(id)
            && !self.devices(Some(id)).await.is_ok_and(|rows| {
                rows.iter()
                    .any(|row| row.status == "bound" && row.connection == Some(current.link.socket))
            })
        {
            current.stop.cancel()
        }
        self.sync_now(id).await;
        Ok(json!({"ok":true,"revoked":true}))
    }
    async fn binding(&self, id: &str, token: Option<&str>, login: &Login) -> Reply {
        let mut tx = self.write().await?;
        let binding = tx
            .device_binding(&self.g.owner, id, token, session(self.ctx)?, login)
            .await?;
        tx.commit().await?;
        Ok(ok(binding))
    }
    async fn devices(&self, id: Option<&str>) -> Result<Vec<Device>> {
        self.app
            .store()?
            .read(self.ctx)
            .await?
            .devices(&self.g.owner, id)
            .await
    }
}
async fn claim(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    Required(call): Required<Call>,
    input: LegacyJson<Value>,
) -> Reply {
    let Principal::Callback(scope) = ctx.principal() else {
        return Err(CoreError::Forbidden.into());
    };
    let expires = scope
        .strip_prefix("device_pair:")
        .and_then(|n| n.parse::<i64>().ok())
        .ok_or(CoreError::Forbidden)?;
    let g = app.service::<Gateway>()?;
    let r = Request {
        app: &app,
        ctx: &ctx,
        fence: &fence,
        call: &call,
        g: &g,
    };
    let mut tx = r.write().await?;
    let pair = tx.claim_linux(&g.owner, &input.value, expires).await?;
    tx.commit().await?;
    r.paired(pair).await
}
async fn binding(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    LegacyQuery(q): LegacyQuery<DeviceQuery>,
) -> Reply {
    let g = app.service::<Gateway>()?;
    let login = g.ports.identity.owner(&ctx, &call).await?;
    let id = text(Some(&q.id), 100)?;
    let store = app.store()?;
    let (snapshot, relink) = store
        .read(&ctx)
        .await?
        .inspect_device_binding(&g.owner, &id, None, session(&ctx)?, &login)
        .await?;
    if !relink {
        return Ok(ok(snapshot));
    }
    // Only the legacy machine rebind is a mutation. Revalidate inside
    // device_binding under the workflow lock before publishing a change.
    let fence = ctx.claim(store, &call).await?;
    Request {
        app: &app,
        ctx: &ctx,
        fence: &fence,
        call: &call,
        g: &g,
    }
    .binding(&id, None, &login)
    .await
}
async fn manage(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(fence): Required<WriteFence>,
    Required(call): Required<Call>,
    Required(route): Required<RouteId>,
    body: LegacyJson<Value>,
) -> Reply {
    let g = app.service::<Gateway>()?;
    let r = Request {
        app: &app,
        ctx: &ctx,
        fence: &fence,
        call: &call,
        g: &g,
    };
    let sid = session(&ctx)?;
    let login = g.ports.identity.owner(&ctx, &call).await?;
    let v = body.value;
    let required = |k: &str| text(v[k].as_str(), 100);
    let optional = |k: &str| -> Result<String> {
        if v[k].is_null() {
            return Ok(String::new());
        }
        core_domain::domains::sync_push::optional(v[k].as_str().ok_or(CoreError::Invalid)?, 100)
    };
    match route.0 {
        "/api/devices" | "/api/devices/phone" => {
            let phone = route.0.ends_with("/phone");
            let name = if phone {
                login
                    .client
                    .clone()
                    .filter(|name| login.phone_grant_allowed && !name.is_empty())
                    .ok_or(error(403, "请在 Android 客户端登录后授权"))?
            } else {
                text(v["name"].as_str(), 80)?
            };
            let machine = if phone {
                None
            } else {
                machine_id(v["machineId"].as_str()).or(login.machine.clone())
            };
            let previous = login
                .sessions
                .iter()
                .filter(|(_, h)| machine.is_some() && *h == machine)
                .map(|(s, _)| s.clone())
                .collect::<Vec<_>>();
            let mut tx = r.write().await?;
            tx.lock_workflow().await?;
            if phone && g.ports.finance.has_session(&mut tx, sid).await? {
                return Err(error(403, "请在 Android 客户端登录后授权").into());
            }
            let pair = tx
                .pair_device(
                    &g.owner,
                    &name,
                    Some(sid),
                    if phone {
                        "android"
                    } else {
                        platform(&v["platform"])
                    },
                    machine.as_deref(),
                    &previous,
                )
                .await?;
            tx.require_device_settlement(&pair.device_id, g.ports.runtime.as_ref())
                .await?;
            if !phone {
                tx.mark_interrupted(Some(&pair.device_id), None, true, g.ports.runtime.as_ref())
                    .await?;
            }
            tx.commit().await?;
            if !phone {
                g.forget_injection(ctx.wid(), &pair.device_id, None);
            }
            r.paired(pair).await
        }
        "/api/devices/binding" => {
            r.binding(&required("id")?, v["deviceToken"].as_str(), &login)
                .await
        }
        "/api/devices/revoke" => Ok(ok(r.revoke(&required("id")?, &v).await?)),
        "/api/devices/rename" => {
            let device = optional("deviceId")?;
            let linked = optional("sessionId")?;
            if device.is_empty() && linked.is_empty() {
                return Err(bad("请指定要重命名的设备").into());
            }
            let raw = v["name"]
                .as_str()
                .unwrap_or_default()
                .replace(char::is_control, " ");
            let mut name = limited(raw.trim(), 80);
            if !device.is_empty() {
                let d = r
                    .devices(Some(&device))
                    .await?
                    .pop()
                    .filter(|d| d.status != "revoked")
                    .ok_or(bad("设备不存在"))?;
                if name.is_empty() {
                    name = limited(
                        d.scope["identity"]["hostname"]
                            .as_str()
                            .unwrap_or_default()
                            .trim(),
                        80,
                    )
                }
                if name.is_empty() {
                    return Err(bad("请输入设备名称").into());
                }
                let mut tx = r.write().await?;
                tx.lock_workflow().await?;
                tx.rename_device(&device, &name).await?;
                tx.commit().await?;
                r.sync_now(&device).await;
            } else {
                let response = r
                    .auxiliary(
                        "device.rename",
                        &linked,
                        Auxiliary::Rename {
                            session: Some(linked.clone()),
                            machine: None,
                            name: name.clone(),
                        },
                    )
                    .await?;
                if let Some(s) = response["name"].as_str() {
                    name = s.into()
                }
            }
            Ok(ok(json!({"ok":true,"name":name})))
        }
        "/api/devices/delete" => {
            let device = optional("deviceId")?;
            let mut linked = optional("sessionId")?;
            if device.is_empty() && linked.is_empty() {
                return Err(bad("请指定要删除的设备").into());
            }
            let row = if device.is_empty() {
                None
            } else {
                r.devices(Some(&device)).await?.pop()
            };
            if linked == sid
                || row
                    .as_ref()
                    .is_some_and(|d| d.session.as_deref() == Some(sid))
            {
                return Err(bad("不能删除当前正在使用的设备").into());
            }
            if let Some(d) = row {
                if linked.is_empty() {
                    linked = d.session.unwrap_or_default()
                }
                r.revoke(&device, &Value::Null).await?;
            }
            if !linked.is_empty() {
                g.close_session(&linked);
                let _ = r
                    .auxiliary(
                        "device.logout",
                        &linked,
                        Auxiliary::Revoke {
                            session: linked.clone(),
                        },
                    )
                    .await;
            }
            Ok(ok(json!({"ok":true})))
        }
        "/api/devices/clean-offline" => {
            let mut removed = 0;
            let list = g
                .ports
                .auxiliary
                .perform(&ctx, "", Auxiliary::Offline, &call)
                .await?;
            let mut closed = std::collections::HashSet::new();
            for item in list["offline"].as_array().ok_or(CoreError::Busy)? {
                call.check()?;
                let session = item["sessionId"].as_str().filter(|s| !s.is_empty());
                if session == Some(sid) {
                    continue;
                }
                if let Some(device) = item["deviceId"].as_str() {
                    match r
                        .revoke_checked(device, &Value::Null, Some((sid, session)))
                        .await
                    {
                        Ok(reply) if reply["revoked"] == true => (),
                        Err(
                            e @ (CoreError::StaleFence
                            | CoreError::Unauthorized
                            | CoreError::MissingService
                            | CoreError::Legacy {
                                code: Some("domain_unavailable"),
                                ..
                            }),
                        ) => return Err(e.into()),
                        _ => continue,
                    }
                } else if session.is_none() {
                    continue;
                }
                if let Some(s) = session
                    && closed.insert(s)
                {
                    g.close_session(s);
                    let _ = r
                        .auxiliary(
                            "device.logout",
                            s,
                            Auxiliary::Revoke {
                                session: s.to_owned(),
                            },
                        )
                        .await;
                }
                removed += 1;
            }
            Ok(ok(json!({"ok":true,"removed":removed})))
        }
        "/api/node" | "/api/node/reconcile" => {
            if !login.local_node {
                return Err(error(403, "此账号没有配置后端设备能力的权限").into());
            }
            let reconcile = route.0.ends_with("/reconcile");
            if reconcile {
                required("callId")?;
            }
            let response = r
                .auxiliary(
                    "device.node",
                    "local",
                    Auxiliary::Node {
                        reconcile,
                        input: v,
                    },
                )
                .await?;
            Ok(ok(if reconcile {
                json!({"ok":true})
            } else {
                response
            }))
        }
        "/api/devices/nexbot/status" | "/api/devices/nexbot/upgrade" => {
            upgrade::manage(
                &r,
                &optional("deviceId")?,
                &v,
                route.0.ends_with("/upgrade"),
            )
            .await
        }
        _ => Err(CoreError::NotFound.into()),
    }
}
#[cfg(test)]
pub(crate) mod tests;

impl Gateway {
    /// D02 owner-only entry for manual investigation. No receipt body is
    /// stored or replayed, and D08 closes the task in the same transaction.
    pub async fn pending_reviews(
        app: &AppState,
        ctx: &WorkspaceContext,
        call: &Call,
    ) -> Result<Vec<ReceiptReview>> {
        session(ctx)?;
        let gateway = app.service::<Gateway>()?;
        gateway.ports.identity.owner(ctx, call).await?;
        app.store()?
            .read(ctx)
            .await?
            .pending_device_reviews(&gateway.owner)
            .await
    }
    pub async fn resolve_review(
        app: &AppState,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        call: &Call,
        review: &ReceiptReview,
        decision: Resolution,
        evidence: &str,
    ) -> Result<()> {
        session(ctx)?;
        let gateway = app.service::<Gateway>()?;
        gateway.ports.identity.owner(ctx, call).await?;
        call.check()?;
        let mut tx = app.store()?.write(ctx, fence).await?;
        tx.resolve_device_review(
            &gateway.owner,
            review,
            decision,
            evidence,
            gateway.ports.runtime.as_ref(),
        )
        .await?;
        tx.commit().await?;
        gateway.forget_injection(ctx.wid(), &review.device, Some(&review.call));
        Ok(())
    }
}
