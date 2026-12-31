use super::*;
use core_store::postgres::{Attempt, PgWrite};

pub(super) enum Preparation {
    Ready(Option<Outbound>),
    Settled,
}

/// Preparation happens before any I/O. A permanent input failure must
/// finish this attempt, including its receipt, rather than expire its claim.
pub(super) async fn prepare_outbound(
    tx: &mut PgWrite,
    attempt: &Attempt,
    op: &Operation,
    ports: &Ports,
) -> Result<Preparation> {
    tx.begin_item().await?;
    let prepared = ports.outbound(tx, op).await;
    match tx.end_item(prepared).await? {
        Ok(send) => Ok(Preparation::Ready(send)),
        Err(CoreError::UnknownEffect) => {
            tx.settle_tool_effect(attempt, op, Dispatch::Unknown, ports)
                .await?;
            Ok(Preparation::Settled)
        }
        Err(e)
            if matches!(e.public().status, 400 | 401 | 403 | 404 | 409 | 413 | 422)
                && e != CoreError::Internal =>
        {
            let failure = ToolResult {
                call_id: op.call_id.clone(),
                outcome: ToolOutcome::Failed,
                result: json!({"error":"工具参数或授权材料无效，未执行操作","code":e.public().code}),
                media: vec![],
            };
            tx.settle_tool_effect(attempt, op, Dispatch::Delivered(failure), ports)
                .await?;
            tx.audit_run("tool.failed","tool_call",&op.call_id,
                json!({"stage":"outbound","reason":"invalid_material","attempt":attempt.attempt_id})).await?;
            Ok(Preparation::Settled)
        }
        Err(e) => Err(e),
    }
}

// One batch belongs to one task. Keep the observed run token even if its
// registration is removed while a database operation is in progress.
#[derive(Clone)]
pub(super) struct ToolGuard {
    stop: CancellationToken,
    revoked: CancellationToken,
    run: Option<CancellationToken>,
}

impl ToolGuard {
    pub(super) fn new(driver: &Driver) -> Self {
        Self {
            stop: driver.stop.clone(),
            revoked: driver.store.revoked(),
            run: None,
        }
    }

    fn check(&self) -> Result<()> {
        if self.stop.is_cancelled()
            || self.revoked.is_cancelled()
            || self
                .run
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(CoreError::StaleFence);
        }
        Ok(())
    }

    // Recheck after the store's deferred writes, immediately before COMMIT.
    // Never cancel COMMIT itself or infer a rollback from a lost reply.
    pub(super) fn guard_commit(&self, tx: &mut PgWrite) -> Result<()> {
        self.check()?;
        let guard = self.clone();
        tx.check_before_commit(Arc::new(move || guard.check()));
        Ok(())
    }
}

pub(super) async fn tools(job: jobs::Run) -> Result<Option<Instant>> {
    let _tools = job.tool_permit().await?;
    let driver = Driver::new(job).await?;
    let permit = driver.db_permit(TOOLS).await?;
    let guard = ToolGuard::new(&driver);
    guard.check()?;
    let mut tx = driver.store.write(&driver.ctx, &driver.fence).await?;
    if tx.recover_effects().await? != 0 {
        tx.notify_on_commit("runtime.result");
    }
    let batches = tx.claim_tool_batches(4).await?;
    guard.guard_commit(&mut tx)?;
    tx.commit().await?;
    drop(permit);
    let mut work = JoinSet::new();
    for batch in batches {
        work.spawn(run_batch(driver.clone(), guard.clone(), batch));
    }
    drain(work, None).await?;
    Ok(Some(Instant::now() + Duration::from_secs(1)))
}

async fn run_batch(lane: Driver, mut guard: ToolGuard, batch: Vec<Attempt>) -> Result<()> {
    // Siblings update the same task version. Sequence only their transactions,
    // never their I/O or receipt registration. Always drain committed attempts.
    let mut sends = JoinSet::new();
    let mut failure = None;
    for attempt in batch {
        if guard.check().is_err() {
            break;
        }
        if let Err(e) = prepare_attempt(&lane, &mut guard, attempt, &mut sends).await
            && e != CoreError::StaleFence
        {
            failure = Some(e);
        }
    }
    drain(sends, failure).await
}

async fn drain(mut work: JoinSet<Result<()>>, mut failure: Option<CoreError>) -> Result<()> {
    while let Some(result) = work.join_next().await {
        match result.unwrap_or(Err(CoreError::Internal)) {
            Ok(()) | Err(CoreError::StaleFence) => (),
            Err(e) => failure = Some(e),
        }
    }
    failure.map_or(Ok(()), Err)
}

pub(super) async fn prepare_attempt(
    lane: &Driver,
    guard: &mut ToolGuard,
    attempt: Attempt,
    sends: &mut JoinSet<Result<()>>,
) -> Result<()> {
    let begin_ports = ActiveToolPorts::new(
        lane.engine.ports.clone(),
        lane.engine.run_masks.clone(),
        lane.ctx.wid(),
        None,
        lane.vault.clone(),
    );
    let _db = lane.db_permit(TOOLS).await?;
    let mut tx = lane.store.write(&lane.ctx, &lane.fence).await?;
    guard.check()?;
    let ready = tx
        .begin_effect_if_active(&attempt, &begin_ports, |run_id| {
            // The previous sibling's run may have ended during the lookup.
            if guard.check().is_err() {
                return false;
            }
            guard.run = lane
                .engine
                .run_masks
                .for_run(lane.ctx.wid(), run_id)
                .map(|m| m.cancelled.clone());
            guard.run.is_some() && guard.check().is_ok()
        })
        .await?;
    guard.guard_commit(&mut tx)?;
    let Some((op, run_id)) = ready else {
        return tx.commit().await.map(|_| ());
    };
    let cancelled = guard.run.clone().ok_or(CoreError::StaleFence)?;
    let tool_ports = ActiveToolPorts::new(
        lane.engine.ports.clone(),
        lane.engine.run_masks.clone(),
        lane.ctx.wid(),
        Some(run_id.clone()),
        lane.vault.clone(),
    );
    let Preparation::Ready(outbound) =
        prepare_outbound(&mut tx, &attempt, &op, &tool_ports).await?
    else {
        return tx.commit().await.map(|_| ());
    };
    tx.commit().await?;
    let lane = lane.clone();
    let revoked = guard.revoked.clone();
    sends.spawn(async move {
        let db = lane.db_permit(TOOLS).await?;
        if !lane
            .store
            .read(&lane.ctx)
            .await?
            .live_tool_dispatch(&attempt, &run_id, &op)
            .await?
        {
            return Err(CoreError::StaleFence);
        }
        drop(db);
        let result = dispatch_committed(&lane, &op, outbound, &revoked, &cancelled).await?;
        let _receipt_db = lane.db_permit(TOOLS).await?;
        let receipt = ToolReceipt {
            attempt: &attempt,
            operation: &op,
            result: &result,
            mask: &tool_ports,
        };
        lane.store
            .register_result(&lane.ctx, &lane.fence, &receipt)
            .await
    });
    Ok(())
}

pub(super) async fn dispatch_committed(
    lane: &Driver,
    op: &Operation,
    outbound: Option<Outbound>,
    revoked: &CancellationToken,
    cancelled: &CancellationToken,
) -> Result<Dispatch> {
    let call = Call {
        cancel: lane.stop.child_token(),
        deadline: Instant::now() + TOOL_TIMEOUT,
    };
    if revoked.is_cancelled() {
        return Err(CoreError::StaleFence);
    }
    // We still own the only send closure. This is positive evidence of
    // non-execution. Record it against the committed attempt, never reopen
    // its approval or call the transport a second time.
    if call.cancel.is_cancelled() || cancelled.is_cancelled() {
        return Ok(Dispatch::NotExecuted);
    }
    let pending = match outbound {
        Some(send) => send(call.clone()),
        None => lane.engine.ports.dispatch(op, &call),
    };
    // Once handed off, only a transport observation can prove non-execution.
    // The transport receives shutdown via call.cancel and may still return a receipt.
    tokio::select! {
        biased;
        () = revoked.cancelled() => {
            call.cancel.cancel();
            Err(CoreError::StaleFence)
        }
        () = cancelled.cancelled() => {
            call.cancel.cancel();
            Ok(Dispatch::Unknown)
        }
        r = timeout(TOOL_TIMEOUT, pending) => Ok(r.ok().and_then(Result::ok).unwrap_or(Dispatch::Unknown)),
    }
}
