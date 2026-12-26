use super::*;
use core_domain::domains::cli_environment::sessions::ReceiptStatus;

/// Transport failures are never negative evidence. A terminal error must
/// come from the device receipt itself, matched to the original source.
enum Evidence<'a> {
    Answer(&'a Value),
    Negative(Code),
    Absent(Uuid),
    Unsent,
    Unknown,
}

async fn settle(
    state: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    svc: &Services,
    row: &Receipt,
    proof: Evidence<'_>,
) -> Result<bool> {
    let store = state.store()?;
    let mut tx = store.write(ctx, fence).await?;
    let dev = &row.device;
    let wid = ctx.wid();
    let connected = |socket| {
        svc.executor
            .link(wid, dev)
            .is_some_and(|l| l.socket == socket && !l.syncing)
    };
    let answer = if let Evidence::Answer(v) = proof {
        Some(v)
    } else {
        None
    };
    // Lock device before operation/outbox. A stale socket can prevent a
    // projection update but cannot erase a confirmed delivery.
    let snapshot = answer
        .and_then(|v| v.get("accounts"))
        .filter(|v| v.is_array());
    let project =
        snapshot.is_some() && connected(row.socket) && tx.cli_lock_current(dev, row.socket).await?;
    let absent = match proof {
        Evidence::Absent(socket) => connected(socket) && tx.cli_lock_current(dev, socket).await?,
        Evidence::Unsent => true,
        _ => false,
    };
    let code = match proof {
        Evidence::Answer(_) => None,
        Evidence::Negative(code) => Some(code),
        _ => Some(Code::Unknown),
    };
    let changed = if absent {
        tx.cli_not_executed(dev, row.source).await?
    } else {
        tx.cli_settle(dev, row.source, code).await?
    };
    if !changed {
        return Ok(false);
    }
    if row.name == "harness_install" && (absent || code != Some(Code::Unknown)) {
        let mut info = json!({"sessionId":row.actor,"engine":row.engine,"ok":answer.is_some()});
        if absent {
            info["code"] = json!("not_executed")
        } else if let Some(v) = answer {
            info["version"] = v["version"].clone()
        } else {
            info["code"] = json!(code)
        }
        svc.audit
            .record(&mut tx, "cli.harness_install_result", "device", dev, info)
            .await?;
    }
    if project && let Some(accounts) = snapshot {
        tx.cli_replace_accounts(dev, row.socket, accounts).await?;
    }
    tx.commit().await?;
    if project
        && connected(row.socket)
        && let Some(accounts) = snapshot
    {
        svc.executor.publish(
            wid,
            dev,
            json!({"type":"cli.accounts","deviceId":dev,"accounts":accounts}),
        )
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
