use super::{
    adapters::{Links, not_connected},
    domains::{
        cli_environment::stats,
        devices::{Gateway, Ports},
        identity::DeviceIdentity,
    },
    missing,
};
use core_domain::{
    CoreError, Result,
    access::{Principal, WorkspaceContext},
    domains::{devices::*, sync_push::Pending},
    ports::Call,
};
use core_store::{Store, postgres::PgRead};
use core_wire::domains::devices::WakeInfo;
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

pub(super) fn gateway(
    owner: Owner,
    links: Arc<Links>,
    collector: Option<stats::Client>,
    delivery: Arc<super::cli::Delivery>,
) -> Gateway {
    let blocked = Arc::new(Unavailable);
    let identity = Arc::new(DeviceIdentity {
        auth: links.auth.clone(),
        local_node: false,
        platform: None,
    });
    let nodes = Arc::new(LocalServices {
        owner: owner.clone(),
        identity: identity.clone(),
        collector,
    });
    Gateway::new(
        owner,
        Ports {
            identity,
            finance: Arc::new(core_store::domains::finance::FinanceSessions),
            runtime: Arc::new(core_store::domains::runtime::bridge::DeviceRecovery),
            views: blocked.clone(),
            wake: delivery,
            auxiliary: Arc::new(super::domains::identity::RemoteDirectory {
                auth: links.auth.clone(),
                nodes,
            }),
            updates: blocked,
            cli: None,
        },
    )
}
// Device directory publication has its own D02 transport. Other
// operations must fail before a remote action is reserved.
struct Unavailable;
impl Views<PgRead> for Unavailable {
    fn preview<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Preview> {
        not_connected()
    }
    fn hold<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: &'a str,
        _: Option<&'a str>,
        _: f64,
        _: f64,
    ) -> Pending<'a, Value> {
        not_connected()
    }
}
impl Updates for Unavailable {
    fn offer<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: bool,
        _: &'a Call,
    ) -> Pending<'a, Option<Release>> {
        not_connected()
    }
}
impl WakePort<PgRead> for super::cli::Delivery {
    fn info<'a>(
        &'a self,
        tx: &'a mut PgRead,
        ids: &'a [String],
    ) -> Pending<'a, HashMap<String, WakeInfo>> {
        use core_wire::domains::devices::WakeState;
        Box::pin(async move {
            let mut out = HashMap::new();
            for id in ids {
                if let Some(info) = tx.external_device_wake_info(id).await? {
                    let wake_state = match info.wake_state {
                        "idle" => WakeState::Idle,
                        "waking" => WakeState::Waking,
                        "failed" => WakeState::Failed,
                        _ => return Err(CoreError::Internal),
                    };
                    out.insert(
                        id.clone(),
                        WakeInfo {
                            wakeable: info.wakeable,
                            wake_state,
                            wake_error: info.wake_error,
                        },
                    );
                }
            }
            Ok(out)
        })
    }
    fn request<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        key: &'a str,
        device: &'a str,
        call: &'a Call,
    ) -> Pending<'a, WakeAck> {
        Box::pin(async move {
            use core_domain::domains::external_bots::Response;
            use core_store::WriteTx;
            let app = self.app()?;
            let store = app.store()?;
            let fence = ctx.claim(store, call).await?;
            let external = app.service::<super::domains::external_bots::External>()?;
            let vault = app.service::<core_domain::domains::vault::VaultKey>()?;
            let mut tx = store.write(ctx, &fence).await?;
            let result = tx
                .bound_device_hold(&external.services(&vault), key, device)
                .await?;
            call.check()?;
            tx.commit().await?;
            let reply = match result {
                Response::Json(reply) => reply,
                Response::Pending(ticket) => loop {
                    call.check()?;
                    tokio::select! {
                        _ = app.shutdown.cancelled()=>return Err(CoreError::UnknownEffect),
                        _ = call.cancel.cancelled()=>return Err(CoreError::UnknownEffect),
                        _ = tokio::time::sleep(std::time::Duration::from_millis(125))=>{}
                    }
                    if let Some(v) = store.read(ctx).await?.bound_hold_result(&ticket).await? {
                        break v;
                    }
                },
                Response::File(_) => return Err(CoreError::Internal),
            };
            if reply["unknown"] == true || reply["stale"] == true {
                return Err(CoreError::UnknownEffect);
            }
            Ok(if reply["ok"] == true {
                WakeAck::Accepted
            } else {
                WakeAck::Rejected(reply["detail"].as_str().unwrap_or("唤醒设备失败").into())
            })
        })
    }
}
struct LocalServices {
    owner: Owner,
    identity: Arc<DeviceIdentity>,
    collector: Option<stats::Client>,
}

fn refused(code: &'static str) -> CoreError {
    CoreError::Legacy {
        status: 503,
        code: Some(code),
        message: "采集服务暂时不可用".into(),
    }
}

impl LocalServices {
    async fn label(&self, ctx: &WorkspaceContext, link: &Link, call: &Call) -> Result<String> {
        let auth = &self.identity.auth;
        if ctx.wid() != auth.wid
            || ctx.cut_epoch() != auth.epoch
            || !matches!(ctx.principal(), Principal::Device(id) if id == &link.device)
        {
            return Err(CoreError::Forbidden);
        }
        if link.phone
            && !self
                .identity
                .phone_active(
                    ctx,
                    link.session.as_deref().ok_or(CoreError::Forbidden)?,
                    call,
                )
                .await?
        {
            return Err(CoreError::Forbidden);
        }
        let mut read = auth.store.read(ctx).await?;
        read.check_device_connection(link).await?;
        let row = read
            .devices(&self.owner, Some(&link.device))
            .await?
            .pop()
            .filter(|d| d.status == "bound" && d.connection == Some(link.socket))
            .ok_or(CoreError::Forbidden)?;
        Ok(row.name)
    }

    async fn bootstrap(&self, ctx: &WorkspaceContext, link: &Link, call: &Call) -> Result<Value> {
        let client = self
            .collector
            .as_ref()
            .ok_or_else(|| missing("D04 collector"))?;
        let before_send = |_| refused("collector_preflight_failed");
        let owner = self
            .identity
            .auth
            .collector_owner(call)
            .await
            .map_err(before_send)?
            .ok_or_else(|| refused("workspace_unlinked"))?;
        let label = self.label(ctx, link, call).await.map_err(before_send)?;
        call.check().map_err(before_send)?;
        let payload = client.bootstrap_collector(&owner, &label).await?;
        // A rotation, revocation or owner change during the external request
        // must not deliver the reply to a new device generation or account.
        let current = self.identity.auth.collector_owner(call).await?;
        if current.is_none_or(|b| b.subject != owner.subject) {
            return Err(CoreError::UnknownEffect);
        }
        self.label(ctx, link, call).await?;
        call.check()?;
        Ok(payload)
    }
}
impl AuxiliaryPort for LocalServices {
    fn available_for(&self, op: &Auxiliary) -> Result<()> {
        match op {
            Auxiliary::Bootstrap { .. } if self.collector.is_some() => Ok(()),
            Auxiliary::Bootstrap { .. } => Err(missing("D04 collector")),
            _ => Err(CoreError::Forbidden),
        }
    }

    fn directory_applied<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, bool> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }

    fn perform<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        _: &'a str,
        op: Auxiliary,
        call: &'a Call,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            let Auxiliary::Bootstrap { link } = op else {
                return Err(CoreError::Forbidden);
            };
            self.bootstrap(ctx, &link, call).await
        })
    }
}
