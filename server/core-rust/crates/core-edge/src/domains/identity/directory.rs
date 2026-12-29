use super::*;
use core_domain::{
    access::Principal,
    domains::devices::{Auxiliary, AuxiliaryPort},
};

impl CallbackSink for Gateway {
    fn publish<'a>(
        &'a self,
        target: Uuid,
        epoch: u64,
        r: &'a CallbackRoute,
        call: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            if (!self.network.unified && target != self.network.primary)
                || epoch != self.network.epoch
            {
                return Err(CoreError::Forbidden);
            }
            let mut tx = self.write(call).await?;
            if self.network.unified {
                unified::admit(
                    tx.account_route_by_wid(target)
                        .await?
                        .ok_or(CoreError::Forbidden)?
                        .state,
                )?;
            }
            tx.apply_indexed_callback(target, r, &self.bindings.index_key)
                .await?;
            tx.commit().await.map(|_| ())
        })
    }
}

/// G side of the authenticated W directory port. Node and bootstrap are
/// device operations, delegated to their owner without holding a transaction.
pub struct DeviceDirectory {
    pub gateway: Arc<Gateway>,
}
impl DeviceDirectory {
    fn scope(&self, ctx: &WorkspaceContext) -> Result<()> {
        if (!self.gateway.network.unified && ctx.wid() != self.gateway.network.primary)
            || ctx.cut_epoch() != self.gateway.network.epoch
        {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }
}
impl AuxiliaryPort for DeviceDirectory {
    fn directory_applied<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        key: &'a str,
        call: &'a Call,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            self.scope(ctx)?;
            call.check()?;
            let _gate = self
                .gateway
                .exchange_lock(&format!("directory:{key}"))
                .await
                .try_lock_owned()
                .map_err(|_| CoreError::Busy)?;
            self.gateway
                .read()
                .await?
                .directory_applied(ctx.wid(), key)
                .await
        })
    }
    fn perform<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        key: &'a str,
        op: Auxiliary,
        call: &'a Call,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            self.scope(ctx)?;
            let g = &self.gateway;
            if matches!(&op, Auxiliary::Node { .. } | Auxiliary::Bootstrap { .. }) {
                return Err(CoreError::Forbidden);
            }
            if let Auxiliary::Directory {
                device,
                version,
                digest,
                ..
            } = op
            {
                let _gate = g
                    .exchange_lock(&format!("directory:{key}"))
                    .await
                    .try_lock_owned()
                    .map_err(|_| CoreError::Busy)?;
                let mut tx = g.write(call).await?;
                tx.apply_device(ctx.wid(), key, &device, version, digest.as_deref())
                    .await?;
                tx.commit().await?;
                return Ok(json!({"ok":true}));
            }
            if !matches!(ctx.principal(),Principal::User(id) if id=="local-owner") {
                return Err(CoreError::Forbidden);
            }
            let mut tx = g.write(call).await?;
            let owner = ctx.session().ok_or(CoreError::Forbidden)?;
            let account = g.network.unified.then_some(ctx.wid());
            let active = if let Some(wid) = account {
                let live = tx
                    .lookup_account_session_by_id(wid, owner)
                    .await?
                    .ok_or(CoreError::Unauthorized)?;
                unified::admit(live.state)?;
                live.active
            } else {
                tx.lock_owner().await?;
                tx.primary(None, Some(owner))
                    .await?
                    .ok_or(CoreError::Unauthorized)?
            };
            g.bindings.protection.check(&active.digest)?;
            match op {
                Auxiliary::Offline => {
                    let clients = match account {
                        Some(wid) => tx.account_clients(wid).await?,
                        None => tx.identity_clients().await?,
                    };
                    // Managed cards include instance matching, unbound clients
                    // and their 90-second presence window. Release the owner
                    // lock before calling the signed workspace bridge.
                    drop(tx);
                    let cards = g
                        .account_devices(ctx.wid())?
                        .list(&clients, &owner.id, call)
                        .await?;
                    let offline = cards
                        .as_array()
                        .ok_or(CoreError::Busy)?
                        .iter()
                        .filter(|c| {
                            c["online"] == false
                                && c["isCurrent"] == false
                                && c["isHost"] != true
                                && c["wakeable"] != true
                        })
                        .map(|c| json!({"deviceId":c["deviceId"],"sessionId":c["sessionId"]}))
                        .collect::<Vec<_>>();
                    Ok(json!({"offline":offline}))
                }
                Auxiliary::Rename {
                    session,
                    machine,
                    name,
                } => {
                    if let Some(wid) = account {
                        let id = session.as_deref().ok_or(CoreError::Invalid)?;
                        tx.rename_account_client(wid, id, machine.as_deref(), &name)
                            .await?;
                    } else {
                        tx.rename_device_session(session.as_deref(), machine.as_deref(), &name)
                            .await?;
                    }
                    tx.commit().await?;
                    Ok(json!({"name":name}))
                }
                Auxiliary::Revoke { session } => {
                    if let Some(wid) = account {
                        tx.revoke_account_session(wid, &session, true, &g.vault)
                            .await?;
                    } else {
                        tx.revoke_session(&session, true, None, &g.vault).await?;
                    }
                    g.protected_commit(tx).await?;
                    Ok(json!({"ok":true}))
                }
                _ => Err(CoreError::Forbidden),
            }
        })
    }
}

pub(super) async fn command(
    State(app): State<http::AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    data: axum::body::Bytes,
) -> ResultResponse {
    if !ctx.capabilities().contains(&hex(&sha(&data))) {
        return Err(CoreError::Busy.into());
    }
    let op: DirectoryOp = serde_json::from_slice(&data).map_err(|_| CoreError::Busy)?;
    let gateway = app.service::<Arc<Gateway>>()?.as_ref().clone();
    let port = DeviceDirectory { gateway };
    let result = match op {
        DirectoryOp::DeviceRelease {
            platform,
            version,
            lookup,
        } => {
            port.scope(&ctx)?;
            call.check()?;
            let source = app.service::<Arc<crate::domains::public_assets::Downloads>>()?;
            // Never pass mirror configuration, object keys or signed URLs to W.
            let release = source.device_release(&platform, &version, lookup).await;
            json!({"release":release})
        }
        DirectoryOp::Offline => port.perform(&ctx, "", Auxiliary::Offline, &call).await?,
        DirectoryOp::Callback(route) if matches!(route.kind.as_str(), "cli_image" | "site") => {
            port.scope(&ctx)?;
            if !matches!(ctx.principal(),Principal::Job(name) if name=="identity.directory") {
                return Err(CoreError::Forbidden.into());
            }
            call.check()?;
            let mut tx = port.gateway.write(&call).await?;
            let confirmed = tx.apply_cli_resource(ctx.wid(), &route).await?;
            tx.commit().await?;
            json!({"ok":confirmed})
        }
        DirectoryOp::Callback(route) => {
            match port
                .gateway
                .publish(ctx.wid(), ctx.cut_epoch(), &route, &call)
                .await
            {
                Ok(()) => json!({"ok":true}),
                Err(error) => match Rejection::from_error(&error) {
                    Some(reason) => json!({"rejected":route.digest,"kind":route.kind,
                        "version":route.version,"reason":reason}),
                    None => return Err(error.into()),
                },
            }
        }
        DirectoryOp::DevicePair {
            key,
            registration,
            probe,
        } => {
            port.scope(&ctx)?;
            let wid = ctx.wid();
            if !matches!(ctx.principal(),Principal::Job(name) if name=="identity.directory")
                || registration.attempt.is_nil()
                || registration.digest.len() != 64
                || !registration
                    .digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(CoreError::Invalid.into());
            }
            let g = &port.gateway;
            let index = g
                .bindings
                .index_key
                .routing_digest("device_pair", &registration.digest);
            let proof = registration.receipt(wid, &key, true);
            let _gate = g
                .exchange_lock(&format!("directory:{key}"))
                .await
                .try_lock_owned()
                .map_err(|_| CoreError::Busy)?;
            call.check()?;
            g.bindings.protection.check(&wid.to_string())?;
            g.bindings.protection.check(&index)?;
            if !probe {
                let mut tx = g.write(&call).await?;
                tx.apply_device_pair(wid, &key, &index, &registration)
                    .await?;
                tx.commit().await?;
            }
            // A transport success alone cannot authorize disclosure. Read
            // the committed receipt, then recheck the current, unrevoked route.
            let applied = g.read().await?.pair_receipt(wid, &key, &proof).await?;
            if applied {
                let route = g.lookup_resource("device_pair", &index).await?;
                if route.destination.wid != wid
                    || route.destination.target != core_wire::internal::Target::Workspace
                    || route.version != registration.expires
                    || route.principal != format!("device_pair:{}", registration.expires)
                {
                    return Err(CoreError::Conflict.into());
                }
                g.bindings.protection.check(&index)?;
            }
            call.check()?;
            json!({"ok":true,"applied":applied,"receipt":registration.receipt(wid,&key,applied)})
        }
        DirectoryOp::Device {
            key,
            device,
            version,
            digest,
        } => {
            port.perform(
                &ctx,
                &key,
                Auxiliary::Directory {
                    device,
                    version,
                    digest,
                    name: String::new(),
                    machine: None,
                    session: None,
                },
                &call,
            )
            .await?
        }
        DirectoryOp::Applied { key } => {
            json!({"applied":port.directory_applied(&ctx,&key,&call).await?})
        }
        DirectoryOp::Revoke { session } => {
            port.perform(&ctx, "", Auxiliary::Revoke { session }, &call)
                .await?
        }
        DirectoryOp::Rename {
            session,
            machine,
            name,
        } => {
            port.perform(
                &ctx,
                "",
                Auxiliary::Rename {
                    session,
                    machine,
                    name,
                },
                &call,
            )
            .await?
        }
    };
    Ok(reply(200, result))
}

pub struct ChangeSender {
    destination: core_wire::internal::RouteTarget,
    epoch: u64,
    backend: Backend,
    control: Arc<dyn IdentityChanges>,
}
impl Network {
    pub fn changes(&self, control: Arc<dyn IdentityChanges>) -> ChangeSender {
        ChangeSender {
            destination: self.main(),
            epoch: self.epoch,
            backend: self.workspace.clone(),
            control,
        }
    }
}
impl IdentityChanges for ChangeSender {
    fn deliver<'a>(&'a self, change: &'a Change, call: &'a Call) -> Pending<'a, ()> {
        Box::pin(async move {
            call.check()?;
            if !matches!(
                change.kind.as_str(),
                "login" | "rotated" | "revoked" | "profile"
            ) {
                return self.control.deliver(change, call).await;
            }
            let data = serde_json::to_vec(change).map_err(|_| CoreError::Busy)?;
            let mut env = envelope(
                self.destination,
                self.epoch,
                Uuid::new_v4(),
                None,
                format!("POST {CHANGES}"),
                CHANGES,
            )?;
            let (salt, path) = env.nonce.split_once('.').ok_or(CoreError::Busy)?;
            env.nonce = format!("{salt}~changes~{}.{path}", hex(&sha(&data)));
            let (raw, sig) = self.backend.key.sign(&env)?.encode();
            let req = Request::post(CHANGES)
                .header("host", "localhost")
                .header("content-type", "application/json")
                .header(core_wire::domains::identity::ENVELOPE, raw)
                .header(core_wire::domains::identity::SIGNATURE, sig)
                .body(axum::body::Body::from(data))
                .map_err(|_| CoreError::Busy)?;
            let send = async {
                let response = self.backend.send(req).await?;
                if response.status().as_u16() != 200 {
                    return Err(CoreError::Busy);
                }
                let bytes = axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .map_err(|_| CoreError::Busy)?;
                let v: Value = serde_json::from_slice(&bytes).map_err(|_| CoreError::Busy)?;
                if v["rejected"] == change.id {
                    let reason: Rejection =
                        serde_json::from_value(v["reason"].clone()).map_err(|_| CoreError::Busy)?;
                    return Err(reason.error());
                }
                if v["ack"] != change.id {
                    return Err(CoreError::Busy);
                }
                Ok(())
            };
            tokio::select! {_=call.cancel.cancelled()=>Err(CoreError::Busy),r=tokio::time::timeout_at(call.deadline,send)=>r.map_err(|_|CoreError::Busy)?}
        })
    }
}
