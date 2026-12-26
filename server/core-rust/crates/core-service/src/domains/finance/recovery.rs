use super::*;
use core_store::domains::finance::PendingEffect;

/// D18 serializes ownership reads with transfers for this managed app.
/// Only an authoritative read of the unchanged version proves non-execution.
pub(super) fn not_applied(v: &Value, app: &str, operation: &str) -> bool {
    let owner = s(&v["owner"]);
    if !matches!(owner, "core" | "stock" | "paused") || !owned_by(v, app, owner) {
        return false;
    }
    let Some(version) = number(&v["version"]) else {
        return false;
    };
    operation
        .strip_prefix(&format!("channel:{app}:{version}:"))
        .is_some_and(|target| matches!(target, "core" | "stock" | "paused"))
}
pub(super) async fn reconcile(
    db: &PgStore,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    port: &dyn Managed,
    app: &str,
    p: &PendingEffect,
    current: Option<&Value>,
) -> Result<()> {
    let applied = current.is_some_and(|v| observed(v, app, &p.operation));
    let unchanged = current.is_some_and(|v| not_applied(v, app, &p.operation));
    let resume = (applied || unchanged) && current.is_some_and(|v| owned_by(v, app, "core"));
    let ready = !resume
        || matches!(
            timeout(Duration::from_secs(5), port.resume(app)).await,
            Ok(Ok(()))
        );
    let object = format!("channel:{app}");
    let result = if applied && ready {
        TransferResult::Observed(p)
    } else if unchanged && ready {
        TransferResult::Unchanged {
            object: &object,
            pending: p,
        }
    } else {
        TransferResult::Deferred(p)
    };
    db.register_result(ctx, fence, &result).await?;
    if !ready {
        return Err(CoreError::Busy);
    }
    Ok(())
}
pub(super) async fn check(w: &Work<'_>) -> Result<()> {
    let Some(app) = w.api.stock.managed.as_deref() else {
        return Ok(());
    };
    let pending =
        w.db.read(w.ctx)
            .await?
            .finance_pending(&format!("channel:{app}"))
            .await?;
    if let Some(p) = pending
        && p.unknown
        && p.due
    {
        let port = w.api.managed.as_ref();
        let current = timeout(Duration::from_secs(5), port.ownership(app))
            .await
            .ok()
            .and_then(Result::ok);
        reconcile(w.db, w.ctx, w.fence, port, app, &p, current.as_ref()).await?;
    }
    Ok(())
}
