use super::*;
use core_domain::domains::cli_environment::sessions::ReceiptStatus;

use core_store::{
    domains::cli_environment::{DeviceResult, Evidence},
    postgres::registration::Registration,
};

async fn settle(
    state: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    svc: &Services,
    row: &Receipt,
    proof: Evidence<'_>,
) -> Result<bool> {
    let store = state.store()?;
    let dev = &row.device;
    let wid = ctx.wid();
    let current = || {
        svc.executor
            .link(wid, dev)
            .filter(|l| !l.syncing)
            .map(|l| l.socket)
    };
    let socket = current();
    // Loss of contact is not an external outcome. Only advance the existing
    // receipt lookup's backoff; never submit an external action here.
    if matches!(proof, Evidence::Unknown) || matches!(proof,Evidence::Absent(s) if socket!=Some(s))
    {
        let mut tx = store.write(ctx, fence).await?;
        tx.lock_workflow().await?;
        tx.cli_settle(dev, row.source, Some(Code::Unknown)).await?;
        tx.commit().await?;
        return Ok(false);
    }
    let record = DeviceResult {
        row,
        proof,
        current: socket,
        audit: svc.audit.as_ref(),
        id: Uuid::new_v4(),
    };
    let result = if matches!(proof, Evidence::Unsent) {
        let mut tx = store.write(ctx, fence).await?;
        let r = record.record(&mut tx).await?;
        tx.commit().await?;
        r
    } else {
        store.register_result(ctx, fence, &record).await?
    };
    if result.id != record.id {
        return Ok(false);
    }
    if let Evidence::Answer(value) = proof
        && current() == Some(row.socket)
    {
        if result.projected {
            svc.executor.publish(
                wid,
                dev,
                json!({"type":"cli.accounts","deviceId":dev,"accounts":value["accounts"]}),
            );
        }
        if let Some(until) = result.flow_until {
            let mut flow = value["flow"].clone();
            flow["expiresAt"] = json!(until);
            let id = text(&flow["flowId"], 128)?;
            let key = Key::new(wid, dev, row.socket, id);
            let f = Flow {
                device: dev,
                socket: row.socket,
                actor: &row.actor,
                id,
            };
            if store.read(ctx).await?.cli_visible_flow(&f).await? {
                svc.flows.set(key, &flow)?;
                svc.executor
                    .publish(wid, dev, json!({"type":"cli.auth","flow":flow}));
            }
        }
    }
    Ok(true)
}

pub(super) async fn abort(r: &Request<'_>, row: &Receipt) -> Result<()> {
    settle(
        r.state,
        r.ctx,
        r.write_fence()?,
        &r.svc,
        row,
        Evidence::Unsent,
    )
    .await
    .map(|_| ())
}
pub(super) async fn finish(r: &Request<'_>, row: &Receipt, result: &Result<Value>) -> Result<()> {
    let proof = match result {
        Ok(v) => Evidence::Answer(v),
        Err(err) => match code(err) {
            Code::Unknown | Code::Busy | Code::DeviceOffline => Evidence::Unknown,
            other => Evidence::Negative(other),
        },
    };
    settle(r.state, r.ctx, r.write_fence()?, &r.svc, row, proof)
        .await
        .map(|_| ())
}
pub(in super::super) async fn reconcile(
    run: &jobs::Run,
    svc: &Services,
    row: Receipt,
) -> Result<()> {
    let call = Call {
        deadline: Instant::now() + Duration::from_secs(5),
        cancel: run.stop.clone(),
    };
    let wid = run.context.wid();
    let live = svc.executor.link(wid, &row.device).filter(|l| !l.syncing);
    let response = if let Some(link) = &live {
        tokio::select! {
            _=call.cancel.cancelled()=>return Err(CoreError::Busy),
            result=timeout_at(call.deadline,svc.executor.receipt(&run.context,&row.device,link.socket,row.source,&call))=>result.ok().and_then(Result::ok).unwrap_or(ReceiptStatus::Unavailable)
        }
    } else {
        ReceiptStatus::Unavailable
    };
    let mut cap = None;
    let data;
    let proof = match response {
        ReceiptStatus::Completed(raw) => {
            match replies::result(&row.device, &row.name, row.engine.as_deref(), &raw) {
                Ok(v) => {
                    if row.name == "harness_install" {
                        cap = raw.get("capability").cloned()
                    }
                    data = v;
                    Evidence::Answer(&data)
                }
                Err(CoreError::Cli {
                    code: Code::CliMissing,
                    ..
                }) => Evidence::Negative(Code::CliMissing),
                _ => Evidence::Unknown,
            }
        }
        ReceiptStatus::Failed(Code::Unknown | Code::Busy | Code::DeviceOffline)
        | ReceiptStatus::Unavailable => Evidence::Unknown,
        ReceiptStatus::Failed(code) => Evidence::Negative(code),
        ReceiptStatus::NotExecuted => {
            live.map_or(Evidence::Unknown, |l| Evidence::Absent(l.socket))
        }
    };
    let changed = settle(&run.state, &run.context, &run.fence, svc, &row, proof).await?;
    if changed
        && let Some(c) = cap
        && svc
            .executor
            .link(wid, &row.device)
            .is_some_and(|l| l.socket == row.socket && !l.syncing)
    {
        svc.executor.capability(wid, &row.device, row.socket, c)
    }
    Ok(())
}
