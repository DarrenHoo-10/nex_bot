use super::*;
use crate::http::{ApiError, AppState, Required};
use axum::{Json, body::Bytes, extract::State};
use core_domain::domains::{
    devices::{Auxiliary, AuxiliaryPort},
    sync_push,
};
use core_wire::domains::{
    identity::{COLLECTOR_OWNER, CollectorOwner},
    sync_push::Binding,
};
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

// Keep the signed role, destination, body and permitted session together.
// No public header or arbitrary path can select a service identity.
enum Command<'a> {
    Directory(Option<&'a Session>, &'a DirectoryOp),
    PushBind(&'a Binding),
    PushCheck(&'a Binding),
    CollectorOwner,
}

impl WorkspaceAuth {
    async fn command(&self, op: Command<'_>, call: &Call) -> Result<Value> {
        call.check()?;
        let (role, path, session, data) = match op {
            Command::Directory(session, value) => {
                ("directory", DIRECTORY, session, serde_json::to_vec(value))
            }
            Command::PushBind(binding) | Command::PushCheck(binding) => {
                if binding.target != self.wid {
                    return Err(CoreError::Forbidden);
                }
                let path = if matches!(op, Command::PushCheck(_)) {
                    "/internal/push/check"
                } else {
                    "/internal/push/bind"
                };
                ("push", path, None, serde_json::to_vec(binding))
            }
            Command::CollectorOwner => (
                "collector",
                COLLECTOR_OWNER,
                None,
                serde_json::to_vec(&json!({"target":self.wid})),
            ),
        };
        let data = data.map_err(|_| CoreError::Invalid)?;
        let mut env = envelope(
            RouteTarget {
                target: Target::Workspace,
                wid: self.wid,
            },
            self.epoch,
            Uuid::new_v4(),
            session,
            format!("POST {path}"),
            path,
        )?;
        let (salt, digest) = env.nonce.split_once('.').ok_or(CoreError::Busy)?;
        env.nonce = format!("{salt}~{role}~{}.{digest}", hex(&sha(&data)));
        let (raw, sig) = self.outgoing.sign(&env)?.encode();
        let req = Request::post(path)
            .header("host", "localhost")
            .header("content-type", "application/json")
            .header(ENVELOPE, raw)
            .header(SIGNATURE, sig)
            .body(Body::from(data))
            .map_err(|_| CoreError::Busy)?;
        tokio::select! {
            biased;
            _ = call.cancel.cancelled() => Err(CoreError::Busy),
            result = tokio::time::timeout_at(call.deadline, self.send(req)) => result.map_err(|_| CoreError::Busy)?,
        }
    }

    pub async fn collector_owner(&self, call: &Call) -> Result<Option<CollectorOwner>> {
        let mut answer = self.command(Command::CollectorOwner, call).await?;
        let value = answer.get_mut("owner").ok_or(CoreError::Busy)?.take();
        serde_json::from_value(value).map_err(|_| CoreError::Busy)
    }
}

impl sync_push::Directory for WorkspaceAuth {
    fn bind<'a>(&'a self, binding: &'a Binding, call: &'a Call) -> sync_push::Pending<'a, ()> {
        Box::pin(async move {
            let reply = self.command(Command::PushBind(binding), call).await?;
            match reply["current"].as_bool() {
                Some(true) => Ok(()),
                Some(false) => Err(CoreError::Conflict),
                None => Err(CoreError::Busy),
            }
        })
    }

    fn current<'a>(&'a self, binding: &'a Binding, call: &'a Call) -> sync_push::Pending<'a, bool> {
        Box::pin(async move {
            let reply = self.command(Command::PushCheck(binding), call).await?;
            reply["current"].as_bool().ok_or(CoreError::Busy)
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
                .command(
                    Command::Directory(None, &DirectoryOp::Callback(route.clone())),
                    call,
                )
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
                .command(
                    Command::Directory(None, &DirectoryOp::Applied { key: key.into() }),
                    call,
                )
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
                    let r = self
                        .auth
                        .command(Command::Directory(None, &command), call)
                        .await?;
                    if r["ok"] != true {
                        return Err(CoreError::Busy);
                    }
                    return Ok(r);
                }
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
            self.auth
                .command(Command::Directory(Some(session), &op), call)
                .await
        })
    }
}
