//! Reusable target-session authorization, DCP dispatch, and receipt adaptation
//! shared by A1 (`device.inventory`, `device.info`, `device.wake`) and
//! follow-up B1/B2/B3 device tools (`device.list`, `device.read`,
//! `device.exec`, `device.computer`).
//!
//! All network and WebSocket I/O happens strictly after `tx.commit()`.
//! DCP execution reuses `domains::devices::Gateway` and D04/D08 receipt
//! settlement without inventing a parallel device protocol.
use super::super::*;
use core_domain::{
    CoreError, Result,
    access::{WorkspaceContext, WriteFence},
    domains::{
        conversations::{Pending, text},
        devices::{Owner, bad, limited},
        runtime::{Dispatch, Operation, Outbound},
        sync_push::error,
    },
    ports::Call,
};
use core_store::{
    ReadTx, Store,
    domains::{
        devices::operation_key,
        runtime::bridge::{DeviceCallAuth, Workspace},
    },
    events::EffectState,
    postgres::{PgTx, PgWrite},
};
use core_wire::runner::v1::{ToolOutcome, ToolResult};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) use core_store::domains::runtime::bridge::DeviceCallAuth as CallAuth;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TargetRequirement<'a> {
    BoundOnly,
    DcpAction(&'a str),
}

#[allow(dead_code)] // Exposed for follow-up B1/B2/B3 device tool handlers.
#[derive(Clone, Debug)]
pub(crate) struct ResolvedTarget {
    pub device_id: String,
    pub platform: String,
    pub status: String,
    pub connection: Option<Uuid>,
    pub local_policy_version: Option<i64>,
    pub scope: Value,
}

#[allow(dead_code)] // Exposed for follow-up B1/B2/B3 connection-generation checks.
pub(crate) fn verify_live_connection(
    gateway: &domains::devices::Gateway,
    target: &ResolvedTarget,
) -> bool {
    target.status == "bound"
        && target
            .connection
            .is_some_and(|socket| gateway.live_connection(&target.device_id, socket))
}

pub(crate) fn clone_operation(op: &Operation) -> Operation {
    Operation {
        call_id: op.call_id.clone(),
        task: op.task.clone(),
        action: op.action.clone(),
        args: op.args.clone(),
        hash: op.hash.clone(),
        target: op.target.clone(),
        version: op.version,
    }
}

pub(crate) fn target_device_id(op: &Operation) -> Result<String> {
    if op.args.get("action").and_then(Value::as_str) != Some(op.action.as_str()) {
        return Err(CoreError::Forbidden);
    }
    let raw = op
        .args
        .get("deviceId")
        .and_then(Value::as_str)
        .ok_or(CoreError::Invalid)?;
    let device_id = text(raw, 100)?;
    if device_id != op.target {
        return Err(CoreError::Forbidden);
    }
    Ok(device_id.to_owned())
}

pub(crate) async fn verify_call_session<M: Send>(
    workspace: &Workspace,
    tx: &mut PgTx<M>,
    op: &Operation,
    epoch: u64,
) -> Result<DeviceCallAuth> {
    if op.args.get("action").and_then(Value::as_str) != Some(op.action.as_str()) {
        return Err(CoreError::Forbidden);
    }
    workspace.device_call_auth(tx, op, epoch).await
}

pub(crate) async fn resolve_target_device<M: Send>(
    tx: &mut PgTx<M>,
    owner: &Owner,
    device_id: &str,
    requirement: TargetRequirement<'_>,
) -> Result<ResolvedTarget> {
    let device = tx
        .devices(owner, Some(device_id))
        .await?
        .pop()
        .filter(|d| d.status == "bound")
        .ok_or_else(|| match requirement {
            TargetRequirement::BoundOnly => error(404, "找不到对应的已绑定设备"),
            TargetRequirement::DcpAction(_) => bad("设备未连接或未提供本地授权"),
        })?;
    let (local_policy_version, scope) = match requirement {
        TargetRequirement::BoundOnly => (None, device.scope),
        TargetRequirement::DcpAction(_) => {
            let (version, scope) = tx
                .device_local_grant(owner, device_id)
                .await?
                .ok_or_else(|| bad("设备未连接或未提供本地授权"))?;
            (Some(version), scope)
        }
    };
    let target = ResolvedTarget {
        device_id: device.id,
        platform: device.platform,
        status: device.status,
        connection: device.connection,
        local_policy_version,
        scope,
    };
    if let TargetRequirement::DcpAction(action) = requirement {
        check_target_capability(action, &target)?;
    }
    Ok(target)
}

pub(crate) fn check_target_capability(action: &str, target: &ResolvedTarget) -> Result<()> {
    let phone = target.platform == "android" || target.scope["phone"] == true;
    if phone && !matches!(action, "device.info" | "device.phone") {
        return Err(bad("手机不支持电脑操作"));
    }
    match action {
        "device.info" if target.scope["info"] != true => {
            Err(bad("此设备 Node 版本尚不支持系统信息，请更新客户端"))
        }
        "device.phone" if target.platform != "android" || target.scope["phone"] != true => {
            Err(bad("请在 Android 客户端的设置 → 设备中授权手机控制"))
        }
        "device.list" | "device.read" if target.scope["read"] != true => Err(CoreError::Forbidden),
        "device.exec" if target.scope["exec"] != true => Err(CoreError::Forbidden),
        "device.computer" if target.scope["computer"] != true => Err(bad(
            "目标设备未提供可用的 computer use 执行器，请检查客户端运行状态",
        )),
        "device.info" | "device.list" | "device.read" | "device.exec" | "device.computer"
        | "device.phone" => Ok(()),
        _ => Err(CoreError::Forbidden),
    }
}

/// Resolves the client the user's latest accepted input of `task_id` came from
/// and its paired bound device (aligned with Node `runtime.ts:currentClient`).
pub(crate) async fn current_client<M: Send>(
    tx: &mut PgTx<M>,
    owner: &Owner,
    task_id: &str,
    devices: &[Value],
) -> Result<Value> {
    let Some((session_id, raw_name)) = tx.task_client_session(owner, task_id).await? else {
        return Ok(Value::Null);
    };
    let bound = tx.session_bound_device(owner, &session_id).await?;
    let device_id = bound.filter(|id| {
        devices
            .iter()
            .any(|item| item["id"].as_str() == Some(id.as_str()))
    });
    let name = limited(&raw_name.replace(char::is_control, " "), 80);
    Ok(json!({"name": name, "deviceId": device_id}))
}

/// Errors that indicate a DCP call may already have been transmitted or
/// reconciled by D04/D08. Never downgrade these to a local pre-send failure.
pub(crate) fn is_uncertain_dcp_error(err: &CoreError) -> bool {
    match err {
        CoreError::UnknownEffect | CoreError::StaleFence => true,
        CoreError::Legacy { message, .. } => matches!(
            message.as_ref(),
            "设备连接中断，结果未知。请重连原设备，或在设备页移除它。"
                | "设备未返回确认，结果未知，不会自动重试。请重连原设备，或在设备页移除它。"
                | "设备执行结果未知，不会自动重试。请重连原设备，或在设备页移除它。"
                | "用户停止了设备执行，等待设备确认结果"
        ),
        _ => false,
    }
}

fn is_business_preflight_error(err: &CoreError) -> bool {
    matches!(
        err,
        CoreError::Legacy {
            status: 400 | 404,
            ..
        }
    )
}

enum DcpPlan {
    Execute {
        ctx: WorkspaceContext,
        epoch: u64,
        auth: DeviceCallAuth,
        op: Operation,
    },
    Fail(CoreError),
}

/// Reusable `Outbound` preparer for DCP device tools (`device.info`, and
/// follow-up B1/B2/B3 tools). Performs all DB authorization and argument checks
/// inside the locked write transaction, then runs DCP dispatch and wake outside
/// any transaction after commit.
pub(crate) fn prepare_dcp<'a, F>(
    services: &'a DeviceServices,
    workspace: &'a Workspace,
    tx: &'a mut PgWrite,
    op: &'a Operation,
    validate: F,
) -> Pending<'a, Outbound>
where
    F: FnOnce(&Operation) -> Result<()> + Send + 'a,
{
    Box::pin(async move {
        let ctx = tx.context().clone();
        services.check_context(&ctx)?;
        let epoch = tx.fence().epoch();
        let auth = verify_call_session(workspace, tx, op, epoch).await?;
        let app = services.app()?;
        let owner = app.service::<domains::devices::Gateway>()?.owner.clone();
        let plan = match async {
            let device_id = target_device_id(op)?;
            validate(op)?;
            resolve_target_device(
                tx,
                &owner,
                &device_id,
                TargetRequirement::DcpAction(&op.action),
            )
            .await?;
            Ok::<_, CoreError>(DcpPlan::Execute {
                ctx,
                epoch,
                auth,
                op: clone_operation(op),
            })
        }
        .await
        {
            Ok(plan) => plan,
            Err(err) if is_business_preflight_error(&err) => DcpPlan::Fail(err),
            Err(err) => return Err(err),
        };
        let services = services.clone();
        let workspace = workspace.clone();
        let call_id = op.call_id.clone();
        let send: Outbound = Box::new(move |call| {
            Box::pin(async move {
                let DcpPlan::Execute {
                    ctx,
                    epoch,
                    auth,
                    op,
                } = plan
                else {
                    let DcpPlan::Fail(err) = plan else {
                        unreachable!()
                    };
                    return Ok(failed(call_id, err));
                };
                if call.cancel.is_cancelled() || services.shutdown.is_cancelled() {
                    return Ok(Dispatch::NotExecuted);
                }
                let app = match services.app() {
                    Ok(app) => app,
                    Err(_) => return Ok(Dispatch::NotExecuted),
                };
                {
                    let mut read = match services.store.read(&ctx).await {
                        Ok(read) => read,
                        Err(_) => return Ok(Dispatch::NotExecuted),
                    };
                    match verify_call_session(&workspace, &mut read, &op, epoch).await {
                        Ok(current) if current == auth => {}
                        _ => return Ok(Dispatch::NotExecuted),
                    }
                }
                let fence = match ctx.claim(&services.store, &call).await {
                    Ok(fence) if fence.epoch() == epoch => fence,
                    _ => return Ok(Dispatch::NotExecuted),
                };
                dispatch_dcp_call(&app, &ctx, &fence, &op, &call).await
            })
        });
        Ok(send)
    })
}

/// Dispatches an authorized DCP device call through `Gateway::execute` and
/// translates its acknowledgement or error into a D08 `Dispatch`.
///
/// D04's `register_device_result` settles the masked body directly into
/// `app.tool_calls` with `device_receipt = true`. Returning `Dispatch::Unknown`
/// after a device ACK lets `ToolReceipt::record` recognize `from_device &&
/// device_settled` as a no-op without ever overwriting the real device output.
pub(crate) async fn dispatch_dcp_call(
    app: &http::AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    op: &Operation,
    call: &Call,
) -> Result<Dispatch> {
    match domains::devices::Gateway::execute(app, ctx, fence, &op.call_id, &op.target, call).await {
        Ok(value) => {
            if value.get("error").is_some() {
                Ok(Dispatch::Delivered(ToolResult {
                    call_id: op.call_id.clone(),
                    outcome: ToolOutcome::Failed,
                    result: value,
                    media: vec![],
                }))
            } else {
                Ok(Dispatch::Unknown)
            }
        }
        Err(err) => classify_dcp_error(app, ctx, &op.target, &op.call_id, err, call).await,
    }
}

async fn classify_dcp_error(
    app: &http::AppState,
    ctx: &WorkspaceContext,
    device_id: &str,
    call_id: &str,
    err: CoreError,
    call: &Call,
) -> Result<Dispatch> {
    if is_uncertain_dcp_error(&err) {
        return Ok(Dispatch::Unknown);
    }
    let state = match app.store() {
        Ok(store) => match store.read(ctx).await {
            Ok(mut read) => read.device_effect(device_id, call_id).await,
            Err(e) => Err(e),
        },
        Err(e) => Err(e),
    };
    match state {
        Ok(None | Some(EffectState::Ready | EffectState::Claimed)) => {
            if call.cancel.is_cancelled() || app.shutdown.is_cancelled() {
                Ok(Dispatch::NotExecuted)
            } else {
                Ok(failed(call_id.to_owned(), err))
            }
        }
        // Any effect that reached sending/sent/unknown/reviewed (or an
        // unreadable state) must stay Unknown rather than fabricate a local failure.
        _ => Ok(Dispatch::Unknown),
    }
}

/// Dispatches an authorized `device.wake` call through `Gateway::wake_device`
/// and maps the wake receipt to Node-aligned tool results.
pub(crate) async fn dispatch_wake_call(
    app: &http::AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    call_id: &str,
    device_id: &str,
    call: &Call,
) -> Result<Dispatch> {
    match domains::devices::Gateway::wake_device(app, ctx, fence, call_id, device_id, call).await {
        Ok(woke) if woke.ok => Ok(delivered(
            call_id.to_owned(),
            json!({
                "deviceId": woke.device_id,
                "ok": true,
                "online": woke.online,
                "status": woke.status,
                "detail": woke.detail,
            }),
        )),
        Ok(woke) => {
            let detail = if woke.detail.trim().is_empty() {
                "唤醒设备失败"
            } else {
                woke.detail.as_str()
            };
            Ok(Dispatch::Delivered(ToolResult {
                call_id: call_id.to_owned(),
                outcome: ToolOutcome::Failed,
                result: json!({"error": detail}),
                media: vec![],
            }))
        }
        Err(err) => {
            if matches!(
                err,
                CoreError::Invalid
                    | CoreError::Forbidden
                    | CoreError::Unauthorized
                    | CoreError::Legacy {
                        status: 400 | 404,
                        ..
                    }
            ) {
                return Ok(failed(call_id.to_owned(), err));
            }
            let pre_send = match (
                app.store(),
                operation_key("device.wake", call_id, device_id),
            ) {
                (Ok(store), Ok(key)) => match store.read(ctx).await {
                    Ok(mut read) => matches!(
                        read.effect_state(&key).await,
                        Ok(None | Some(EffectState::Ready | EffectState::Claimed))
                    ),
                    Err(_) => false,
                },
                _ => false,
            };
            if pre_send && (call.cancel.is_cancelled() || app.shutdown.is_cancelled()) {
                Ok(Dispatch::NotExecuted)
            } else {
                Ok(Dispatch::Unknown)
            }
        }
    }
}
