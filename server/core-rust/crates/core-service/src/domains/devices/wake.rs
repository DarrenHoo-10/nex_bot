//! D04 owns bound-device checks, concurrent waits and DCP presence.
//! The external bot domain owns the webhook, lease and cooldown policy.
use super::*;
use core_store::{ReadTx, domains::devices::operation_key};
use core_wire::domains::devices::{BoundDevice, DeviceStatus, WakeInfo, WakeResult, WakeState};

const LIMIT: Duration = Duration::from_secs(60);
const KIND: &str = "device.wake";
const TIMEOUT: &str = "设备尚未上线";
const FAILED: &str = "唤醒暂时失败，请稍后重试";
fn unbound() -> CoreError {
    error(404, "找不到对应的已绑定设备")
}
fn reply(id: &str, online: bool, wakeable: bool, detail: &str) -> WakeResult {
    WakeResult {
        device_id: id.into(),
        ok: online,
        online,
        status: DeviceStatus::from_presence(online, wakeable),
        detail: detail.into(),
    }
}

type Completion = Option<Result<WakeResult>>;
pub(super) type Flights = Mutex<HashMap<(Uuid, String), watch::Receiver<Completion>>>;
// The single-flight slot is process-local. Dropping a provider future
// must also drop the map's receiver, even on shutdown or provider panic.
struct Flight<'a> {
    app: &'a AppState,
    gateway: &'a Gateway,
    key: &'a (Uuid, String),
}
impl Drop for Flight<'_> {
    fn drop(&mut self) {
        if let Ok(mut map) = self.gateway.waking.lock() {
            map.remove(self.key);
        }
        changed(self.app, self.key.0);
    }
}
pub(super) fn changed(app: &AppState, wid: Uuid) {
    if let Ok(sync) = app.service::<crate::domains::sync_push::Sync>() {
        sync.streams.notify_change(wid)
    }
}

impl Gateway {
    fn connection_ready(&self, id: &str, socket: Option<Uuid>) -> bool {
        socket.is_some_and(|expected| {
            self.connection(id)
                .is_some_and(|c| c.link.socket == expected && c.ready())
        })
    }

    #[cfg(feature = "site")]
    pub(crate) fn managed_online(&self, id: &str, socket: Option<Uuid>, phone: bool) -> bool {
        self.connection(id).is_some_and(|c| {
            socket == Some(c.link.socket)
                && (!phone || c.live.lock().is_ok_and(|v| v.phone_supported))
        })
    }
    pub(crate) async fn directory(
        &self,
        app: &AppState,
        ctx: &WorkspaceContext,
        id: Option<&str>,
    ) -> Result<Vec<(Device, Option<WakeInfo>)>> {
        let mut read = app.store()?.read(ctx).await?;
        let rows = read.devices(&self.owner, id).await?;
        let ids: Vec<_> = rows
            .iter()
            .filter(|d| d.status == "bound" && d.platform != "android")
            .map(|d| d.id.clone())
            .collect();
        let mut info = if ids.is_empty() {
            HashMap::new()
        } else {
            self.ports.wake.info(&mut read, &ids).await?
        };
        drop(read);
        let flights = self.waking.lock().map_err(|_| CoreError::Internal)?;
        Ok(rows
            .into_iter()
            .map(|d| {
                let mut wake = if d.platform != "android" && d.status == "bound" {
                    info.remove(&d.id)
                } else {
                    None
                };
                if let Some(w) = &mut wake {
                    if flights.contains_key(&(ctx.wid(), d.id.clone())) {
                        w.wake_state = WakeState::Waking
                    }
                    if w.wake_error.as_deref() == Some("") {
                        w.wake_error = None
                    }
                }
                (d, wake)
            })
            .collect())
    }
    /// D08 device.inventory. The legacy directory represents an open socket,
    /// whereas command dispatch and wake completion require a synced socket.
    pub async fn inventory(
        app: &AppState,
        ctx: &WorkspaceContext,
        call: &Call,
    ) -> Result<Vec<Value>> {
        let g = app.service::<Gateway>()?;
        let mut result = Vec::new();
        for (d, wake) in g.directory(app, ctx, None).await? {
            call.check()?;
            if d.status == "revoked" {
                continue;
            }
            let phone = d.platform == "android";
            if phone {
                let Some(session) = &d.session else { continue };
                if !g.ports.identity.phone_active(ctx, session, call).await? {
                    continue;
                }
            }
            let online = d.status == "bound"
                && g.connection(&d.id).is_some_and(|c| {
                    d.connection == Some(c.link.socket)
                        && (!phone || c.live.lock().is_ok_and(|s| s.phone_supported))
                });
            let status =
                DeviceStatus::from_presence(online, wake.as_ref().is_some_and(|w| w.wakeable));
            let scope = &d.scope;
            let identity = &scope["identity"];
            let mut granted = json!({"info":scope["info"]==true,"read":scope["read"]==true,"exec":scope["exec"]==true,"computer":scope["computer"]==true});
            if phone {
                granted["phone"] = json!(online && scope["phone"] == true)
            }
            let mut row = json!({"id":d.id,"name":d.name,"platform":d.platform,
                "role":if g.owner.host.as_ref()==Some(&d.id){"core"}else{"node"},
                "online":online,"status":status,"identity":identity,
                "supported":identity["supported"].as_array().map(Vec::as_slice).unwrap_or_default(),"granted":granted});
            if let Some(w) = wake {
                row["wakeable"] = json!(w.wakeable);
                row["wakeState"] = json!(w.wake_state);
                if let Some(detail) = w.wake_error {
                    row["wakeError"] = json!(detail)
                }
            }
            result.push(row);
        }
        Ok(result)
    }

    /// D22 and D25 can join live CLI capability/engines onto this owner-only
    /// list. Cached engines are for discovery only and never imply online.
    pub async fn bound_devices(app: &AppState, ctx: &WorkspaceContext) -> Result<Vec<BoundDevice>> {
        let g = app.service::<Gateway>()?;
        Ok(g.directory(app, ctx, None)
            .await?
            .into_iter()
            .filter(|(d, _)| d.status == "bound")
            .map(|(d, wake)| {
                let online = g.connection_ready(&d.id, d.connection);
                let wakeable = wake.as_ref().is_some_and(|w| w.wakeable);
                BoundDevice {
                    id: d.id,
                    name: d.name,
                    platform: d.platform,
                    online,
                    wakeable,
                    status: DeviceStatus::from_presence(online, wakeable),
                    wake_state: wake.as_ref().map(|w| w.wake_state),
                    wake_error: wake.and_then(|w| w.wake_error),
                }
            })
            .collect())
    }

    /// D08, D22 and D25 pass a stable tool/dispatch id after their own policy
    /// checks. A user must be the owner. Delegated calls require a signed grant.
    pub async fn wake_device(
        app: &AppState,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        operation: &str,
        device: &str,
        call: &Call,
    ) -> Result<WakeResult> {
        let g = app.service::<Gateway>()?;
        let id = text(Some(device), 100)?;
        let limit = Instant::now() + LIMIT;
        let deadline = call.deadline.min(limit);
        call.check()?;
        match ctx.principal() {
            Principal::User(_) => {
                g.ports.identity.owner(ctx, call).await?;
            }
            Principal::Job(_) | Principal::Device(_) | Principal::ExternalBot(_)
                if ctx.capabilities().contains(KIND) => {}
            _ => return Err(CoreError::Forbidden),
        }
        app.store()?.validate(ctx, fence).await?;
        let (device, wake) = g
            .directory(app, ctx, Some(&id))
            .await?
            .pop()
            .filter(|(d, _)| d.status == "bound")
            .ok_or_else(unbound)?;
        let wakeable = wake.as_ref().is_some_and(|w| w.wakeable);
        if g.connection_ready(&id, device.connection) {
            return Ok(reply(&id, true, wakeable, "设备已在线"));
        }
        if !wakeable {
            return Ok(reply(
                &id,
                false,
                false,
                wake.as_ref()
                    .and_then(|w| w.wake_error.as_deref())
                    .unwrap_or("该设备未配置远程唤醒"),
            ));
        }
        call.check()?;
        let mut receiver = {
            let mut flights = g.waking.lock().map_err(|_| CoreError::Internal)?;
            let key = (ctx.wid(), id.clone());
            if let Some(rx) = flights.get(&key) {
                rx.clone()
            } else {
                let (sender, rx) = watch::channel(None);
                flights.insert(key.clone(), rx.clone());
                let (app, ctx, fence, g, operation) = (
                    app.clone(),
                    ctx.clone(),
                    fence.clone(),
                    g.clone(),
                    operation.to_string(),
                );
                // A short-lived caller must not abort the outbox settlement or
                // cancel the wake for another caller waiting on this device.
                tokio::spawn(async move {
                    let flight = Flight {
                        app: &app,
                        gateway: &g,
                        key: &key,
                    };
                    changed(&app, key.0);
                    let call = Call {
                        deadline: limit,
                        cancel: app.shutdown.child_token(),
                    };
                    let req = Request {
                        app: &app,
                        ctx: &ctx,
                        fence: &fence,
                        call: &call,
                        g: &g,
                    };
                    let outcome = req.issue_wake(&operation, &key.1).await;
                    drop(flight);
                    sender.send_replace(Some(outcome));
                });
                rx
            }
        };
        tokio::select! {
            biased;
            ()=app.shutdown.cancelled()=>Err(CoreError::Busy),
            ()=call.cancel.cancelled()=>Err(CoreError::Busy),
            result=receiver.wait_for(Option::is_some)=>result.map_err(|_|CoreError::Busy)?.clone().ok_or(CoreError::Busy)?,
            ()=tokio::time::sleep_until(deadline)=>Ok(reply(&id,false,true,TIMEOUT))
        }
    }

    /// D25 must additionally have a live NexAgent capability after syncing.
    pub async fn wake_for_cli(
        app: &AppState,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        operation: &str,
        device: &str,
        call: &Call,
    ) -> Result<WakeResult> {
        if app.shutdown.is_cancelled() {
            return Ok(reply(device, false, false, "服务正在关闭"));
        }
        let mut result = Self::wake_device(app, ctx, fence, operation, device, call).await?;
        if !result.online {
            if result.detail == "该设备未配置远程唤醒" {
                result.detail = "该设备不支持远程唤醒".into()
            }
            return Ok(result);
        }
        let g = app.service::<Gateway>()?;
        if g.connection(&result.device_id)
            .is_some_and(|c| c.live.lock().is_ok_and(|l| l.synced && l.cli))
        {
            return Ok(result);
        }
        let (_, wake) = g
            .directory(app, ctx, Some(&result.device_id))
            .await?
            .pop()
            .filter(|(d, _)| d.status == "bound")
            .ok_or_else(unbound)?;
        Ok(reply(
            &result.device_id,
            false,
            wake.is_some_and(|w| w.wakeable),
            "设备已上线，但未开启 NexAgent 能力",
        ))
    }
}
impl Request<'_> {
    async fn require_bound(&self, tx: &mut PgWrite, id: &str) -> Result<Option<Uuid>> {
        tx.lock_workflow().await?;
        let device = tx
            .devices(&self.g.owner, Some(id))
            .await?
            .pop()
            .filter(|d| d.status == "bound" && d.platform != "android")
            .ok_or_else(unbound)?;
        Ok(device.connection)
    }

    async fn issue_wake(&self, operation: &str, id: &str) -> Result<WakeResult> {
        let store = self.app.store()?;
        let mut tx = self.write().await?;
        let connection = self.require_bound(&mut tx, id).await?;
        if self.g.connection_ready(id, connection) {
            return Ok(reply(id, true, true, "设备已在线"));
        }
        let key = operation_key(KIND, operation, id)?;
        match tx.effect_state(&key).await? {
            Some(EffectState::Sent) => return Ok(reply(id, false, true, TIMEOUT)),
            Some(EffectState::Sending | EffectState::Unknown | EffectState::Claimed) => {
                return Ok(reply(id, false, true, FAILED));
            }
            Some(EffectState::Failed | EffectState::Cancelled) => {
                return Ok(reply(id, false, true, "唤醒设备失败"));
            }
            Some(EffectState::Ready) => {}
            None => {
                tx.device_intent(KIND, operation, id).await?;
            }
        }
        if matches!(self.ctx.principal(), Principal::User(_)) {
            tx.retire_device_effects(KIND, id, &key).await?;
        }
        let attempt = tx.device_claim(&key).await?;
        self.call.check()?;
        if self.g.connection_ready(id, connection) {
            return Ok(reply(id, true, true, "设备已在线"));
        }
        tx.sending(&attempt).await?;
        tx.commit().await?;
        self.check_before_send(&attempt).await?;
        let revoked = store.revoked();
        let sent = tokio::select! {
            biased;
            ()=revoked.cancelled()=>return Err(CoreError::StaleFence),
            ()=self.call.cancel.cancelled()=>Err(CoreError::Busy),
            result=timeout_at(self.call.deadline,self.g.ports.wake.request(self.ctx,key.as_str(),id,self.call))=>result.unwrap_or(Err(CoreError::UnknownEffect)),
        };
        let receipt = match &sent {
            Ok(WakeAck::Accepted) => OutboxResult::Sent(&attempt, "accepted"),
            Ok(WakeAck::Rejected(_)) => OutboxResult::Failed(&attempt),
            Err(_) => OutboxResult::Unknown(&attempt),
        };
        store
            .register_result(self.ctx, self.fence, &receipt)
            .await?;
        match sent {
            Err(_) => return Ok(reply(id, false, true, FAILED)),
            Ok(WakeAck::Rejected(reason)) => {
                return Ok(reply(
                    id,
                    false,
                    true,
                    if reason.is_empty() {
                        "唤醒设备失败"
                    } else {
                        &reason
                    },
                ));
            }
            Ok(WakeAck::Accepted) => {}
        }
        tokio::select! {
            biased;
            ()=revoked.cancelled()=>return Err(CoreError::StaleFence),
            ()=self.call.cancel.cancelled()=>return Err(CoreError::Busy),
            _=timeout_at(self.call.deadline,self.g.wait_for_online(id,LIMIT))=>{}
        }
        store.validate(self.ctx, self.fence).await?;
        let mut read = store.read(self.ctx).await?;
        let device = read
            .devices(&self.g.owner, Some(id))
            .await?
            .pop()
            .filter(|d| d.status == "bound")
            .ok_or_else(unbound)?;
        let online = self.g.connection_ready(id, device.connection);
        Ok(reply(
            id,
            online,
            true,
            if online { "已唤醒" } else { TIMEOUT },
        ))
    }
}
