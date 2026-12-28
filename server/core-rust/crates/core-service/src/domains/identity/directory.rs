use super::*;
use crate::http::{ApiError, AppState, Required};
use axum::{Json, body::Bytes, extract::State};
use core_domain::domains::devices::{Auxiliary, AuxiliaryPort, Release, UpdateLookup, Updates};
use serde_json::{Value, json};
use std::sync::Arc;
pub struct ChangeReceiver(pub Arc<dyn IdentityChanges>);
pub(super) async fn changes(
    State(app): State<AppState>,
    Required(ctx): Required<WorkspaceContext>,
    Required(call): Required<Call>,
    data: Bytes,
) -> std::result::Result<Json<Value>, ApiError> {
    if ctx.principal() != &Principal::Callback(format!("identity.changes:{}", hex(&sha(&data)))) {
        return Err(CoreError::Busy.into());
    }
    let change: Change = serde_json::from_slice(&data).map_err(|_| CoreError::Busy)?;
    match app
        .service::<ChangeReceiver>()?
        .0
        .deliver(&change, &call)
        .await
    {
        Ok(()) => Ok(Json(json!({"ack":change.id}))),
        Err(error) => match Rejection::from_error(&error) {
            Some(reason) => Ok(Json(json!({"rejected":change.id,"reason":reason}))),
            None => Err(error.into()),
        },
    }
}

impl WorkspaceAuth {
    async fn command(
        &self,
        session: Option<&Session>,
        op: &DirectoryOp,
        call: &Call,
    ) -> Result<Value> {
        self.signed_json(services::Endpoint::Directory(session), op, call)
            .await
    }
}
impl Updates for WorkspaceAuth {
    fn offer<'a>(
        &'a self,
        platform: &'a str,
        version: &'a str,
        lookup: UpdateLookup,
        call: &'a Call,
    ) -> Pending<'a, Option<Release>> {
        Box::pin(async move {
            let request = DirectoryOp::DeviceRelease {
                platform: platform.into(),
                version: version.into(),
                lookup,
            };
            let reply = self.command(None, &request, call).await?;
            serde_json::from_value(reply.get("release").ok_or(CoreError::Busy)?.clone())
                .map_err(|_| CoreError::Busy)
        })
    }
}
impl CallbackSink for WorkspaceAuth {
    fn publish<'a>(
        &'a self,
        target: Uuid,
        epoch: u64,
        route: &'a CallbackRoute,
        call: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            if target != self.wid || epoch != self.epoch {
                return Err(CoreError::Forbidden);
            }
            let response = self
                .command(None, &DirectoryOp::Callback(route.clone()), call)
                .await?;
            if response["rejected"] == route.digest
                && response["version"] == route.version
                && response["kind"] == route.kind
            {
                let reason: Rejection = serde_json::from_value(response["reason"].clone())
                    .map_err(|_| CoreError::Busy)?;
                return Err(reason.error());
            }
            if response["ok"] != true {
                return Err(CoreError::Busy);
            }
            Ok(())
        })
    }
}

pub struct RemoteDirectory {
    pub auth: Arc<WorkspaceAuth>,
    pub nodes: Arc<dyn AuxiliaryPort>,
}
impl RemoteDirectory {
    fn scope(&self, ctx: &WorkspaceContext) -> Result<()> {
        if ctx.wid() != self.auth.wid || ctx.cut_epoch() != self.auth.epoch {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }
}
impl AuxiliaryPort for RemoteDirectory {
    fn available_for(&self, op: &Auxiliary) -> Result<()> {
        match op {
            Auxiliary::Bootstrap { .. } | Auxiliary::Node { .. } => self.nodes.available_for(op),
            _ => self.available(),
        }
    }
    fn directory_applied<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        key: &'a str,
        call: &'a Call,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            self.scope(ctx)?;
            let r = self
                .auth
                .command(None, &DirectoryOp::Applied { key: key.into() }, call)
                .await?;
            r["applied"].as_bool().ok_or(CoreError::Busy)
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
            let op = match op {
                Auxiliary::PairDirectory {
                    registration,
                    probe,
                } => {
                    let command = DirectoryOp::DevicePair {
                        key: key.into(),
                        registration,
                        probe,
                    };
                    let reply = self.auth.command(None, &command, call).await?;
                    return if reply["ok"] == true {
                        Ok(reply)
                    } else {
                        Err(CoreError::Busy)
                    };
                }
                Auxiliary::Directory {
                    device,
                    version,
                    digest,
                    ..
                } => {
                    let command = DirectoryOp::Device {
                        device,
                        version,
                        digest,
                        key: key.into(),
                    };
                    let r = self.auth.command(None, &command, call).await?;
                    if r["ok"] != true {
                        return Err(CoreError::Busy);
                    }
                    return Ok(r);
                }
                Auxiliary::Offline => DirectoryOp::Offline,
                Auxiliary::Rename {
                    session,
                    machine,
                    name,
                } => DirectoryOp::Rename {
                    session,
                    machine,
                    name,
                },
                Auxiliary::Revoke { session } => DirectoryOp::Revoke { session },
                _ => return self.nodes.perform(ctx, key, op, call).await,
            };
            let session = ctx.session().ok_or(CoreError::Forbidden)?;
            self.auth.command(Some(session), &op, call).await
        })
    }
}
