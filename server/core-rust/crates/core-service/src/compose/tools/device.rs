use super::*;
use core_store::{ReadTx, Store};

mod computer;
mod exec;
mod files;
mod pair;
mod phone;
pub(crate) mod session;
#[cfg(test)]
mod tests;

pub(super) const ENTRIES: &[Entry] = &[
    device("device.inventory", Task, Direct, prepare_inventory),
    device("device.wake", Task, Direct, prepare_wake),
    stateful("device.linux_command", Task, Direct, pair::prepare),
    device("device.phone", ToolScope::Private, Direct, phone::prepare),
    device("device.info", Task, Direct, prepare_info),
    device("device.list", Task, Direct, files::prepare_list),
    device("device.read", Task, Direct, files::prepare_read),
    device("device.exec", Task, ToolGate::Standard, exec::prepare),
    device(
        "device.computer",
        Task,
        ToolGate::Standard,
        computer::prepare,
    ),
];

fn prepare_inventory<'a>(
    services: &'a DeviceServices,
    workspace: &'a Workspace,
    tx: &'a mut PgWrite,
    op: &'a Operation,
) -> Pending<'a, Outbound> {
    Box::pin(async move {
        if op.action != "device.inventory" {
            return Err(CoreError::Forbidden);
        }
        let ctx = tx.context().clone();
        services.check_context(&ctx)?;
        let epoch = tx.fence().epoch();
        let auth = session::verify_call_session(workspace, tx, op, epoch).await?;
        let op = session::clone_operation(op);
        let services = services.clone();
        let workspace = workspace.clone();
        let send: Outbound = Box::new(move |call| {
            Box::pin(async move {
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
                    match session::verify_call_session(&workspace, &mut read, &op, epoch).await {
                        Ok(current) if current == auth => {}
                        _ => return Ok(Dispatch::NotExecuted),
                    }
                }
                let devices = match domains::devices::Gateway::inventory(&app, &ctx, &call).await {
                    Ok(devices) => devices,
                    Err(CoreError::Busy | CoreError::Timeout | CoreError::StaleFence) => {
                        return Ok(Dispatch::NotExecuted);
                    }
                    Err(err) => return Ok(failed(op.call_id, err)),
                };
                let owner = match app.service::<domains::devices::Gateway>() {
                    Ok(gateway) => gateway.owner.clone(),
                    Err(_) => return Ok(Dispatch::NotExecuted),
                };
                let current_client = {
                    let mut read = match services.store.read(&ctx).await {
                        Ok(read) => read,
                        Err(_) => return Ok(Dispatch::NotExecuted),
                    };
                    match session::verify_call_session(&workspace, &mut read, &op, epoch).await {
                        Ok(current) if current == auth => {}
                        _ => return Ok(Dispatch::NotExecuted),
                    }
                    match session::current_client(&mut read, &owner, &op.task, &devices).await {
                        Ok(client) => client,
                        Err(err) => return Ok(failed(op.call_id, err)),
                    }
                };
                Ok(delivered(
                    op.call_id,
                    json!({
                        "devices": devices,
                        "currentClient": current_client,
                    }),
                ))
            })
        });
        Ok(send)
    })
}

enum WakePlan {
    Wake {
        ctx: WorkspaceContext,
        epoch: u64,
        auth: session::CallAuth,
        device_id: String,
        op: Operation,
    },
    Fail(CoreError),
}

fn prepare_wake<'a>(
    services: &'a DeviceServices,
    workspace: &'a Workspace,
    tx: &'a mut PgWrite,
    op: &'a Operation,
) -> Pending<'a, Outbound> {
    Box::pin(async move {
        if op.action != "device.wake" {
            return Err(CoreError::Forbidden);
        }
        let ctx = tx.context().clone();
        services.check_context(&ctx)?;
        let epoch = tx.fence().epoch();
        let auth = session::verify_call_session(workspace, tx, op, epoch).await?;
        let app = services.app()?;
        let owner = app.service::<domains::devices::Gateway>()?.owner.clone();
        let plan = match async {
            let device_id = session::target_device_id(op)?;
            session::resolve_target_device(
                tx,
                &owner,
                &device_id,
                session::TargetRequirement::BoundOnly,
            )
            .await?;
            Ok::<_, CoreError>(WakePlan::Wake {
                ctx,
                epoch,
                auth,
                device_id,
                op: session::clone_operation(op),
            })
        }
        .await
        {
            Ok(plan) => plan,
            Err(
                err @ CoreError::Legacy {
                    status: 400 | 404, ..
                },
            ) => WakePlan::Fail(err),
            Err(err) => return Err(err),
        };
        let services = services.clone();
        let workspace = workspace.clone();
        let call_id = op.call_id.clone();
        let send: Outbound = Box::new(move |call| {
            Box::pin(async move {
                let WakePlan::Wake {
                    ctx,
                    epoch,
                    auth,
                    device_id,
                    op,
                } = plan
                else {
                    let WakePlan::Fail(err) = plan else {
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
                    match session::verify_call_session(&workspace, &mut read, &op, epoch).await {
                        Ok(current) if current == auth => {}
                        _ => return Ok(Dispatch::NotExecuted),
                    }
                }
                let fence = match ctx.claim(&services.store, &call).await {
                    Ok(fence) if fence.epoch() == epoch => fence,
                    _ => return Ok(Dispatch::NotExecuted),
                };
                session::dispatch_wake_call(&app, &ctx, &fence, &op.call_id, &device_id, &call)
                    .await
            })
        });
        Ok(send)
    })
}

fn prepare_info<'a>(
    services: &'a DeviceServices,
    workspace: &'a Workspace,
    tx: &'a mut PgWrite,
    op: &'a Operation,
) -> Pending<'a, Outbound> {
    if op.action != "device.info" {
        return Box::pin(async { Err(CoreError::Forbidden) });
    }
    session::prepare_dcp(services, workspace, tx, op, |_| Ok(()))
}
