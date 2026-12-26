use crate::http::{AppState, jobs};
use core_domain::{
    Result,
    access::{WorkspaceContext, WriteFence},
    domains::teams::{Sessions, Snapshot, TOPIC},
    legacy_crypto::WorkspaceCipher,
};
use core_store::{Store, WriteTx};
use core_wire::domains::teams::TeamCall;
use serde_json::{Value, json};
use std::time::Duration;

mod routes;
pub use routes::{BotTeams, ROUTES};
pub struct Teams(pub Box<dyn Sessions>);

/// Called by D25 outside the socket reader. D25 must discard the reply if
/// the link generation changed while this future was pending.
pub async fn team_frame(
    state: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    call: &TeamCall,
    facts: &Snapshot,
) -> Value {
    match handle(state,ctx,fence,call,facts).await{
 Ok(v)=>call.reply(&v),
 Err(_)=>call.reply(&json!({"ok":false,"status":"unknown","uncertain":true,"error":format!("持久幂等收据不可用（requestId: {}），已拒绝执行写入；请稍后运行 `nex status` 核对。",call.request().unwrap_or_default())}))
 }
}
async fn handle(
    state: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    call: &TeamCall,
    facts: &Snapshot,
) -> Result<Value> {
    let cipher = state.service::<WorkspaceCipher>()?;
    let mut tx = state.store()?.write(ctx, fence).await?;
    let mut result = tx.team_call(call, facts, &cipher).await?;
    tx.commit().await?;
    if result["uncertain"] == true
        && matches!(call.command.as_str(), "start" | "wake" | "approve" | "send")
    {
        let _ = drain(state, ctx, fence, false).await;
        let mut tx = state.store()?.read(ctx).await?;
        if let Some(final_result) = tx.team_result(call, facts).await? {
            result = final_result;
        }
    }
    Ok(result)
}
async fn drain(
    state: &AppState,
    ctx: &WorkspaceContext,
    fence: &WriteFence,
    lookup: bool,
) -> Result<bool> {
    let sessions = state.service::<Teams>()?;
    let cipher = state.service::<WorkspaceCipher>()?;
    let store = state.store()?;
    let mut tx = store.write(ctx, fence).await?;
    let facts = sessions.0.snapshot(ctx)?;
    let next = tx
        .team_claim(&cipher, lookup, facts.automation_paused || !facts.synced)
        .await?;
    tx.commit().await?;
    let Some(job) = next else { return Ok(false) };
    store.validate(ctx, fence).await?;
    let future = if job.lookup() {
        sessions.0.reconcile(ctx, &job.operation)
    } else {
        sessions.0.perform(ctx, fence, &job.operation)
    };
    let result = tokio::time::timeout(Duration::from_secs(90), future)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_else(|| json!({"ok":false,"uncertain":true}));
    let mut tx = store.write(ctx, fence).await?;
    tx.team_settle(&cipher, job, &result).await?;
    tx.commit().await?;
    Ok(true)
}
pub const JOBS: &[jobs::Job] = &[jobs::Job {
    name: TOPIC,
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Due,
    stop: jobs::Stop::Cancel,
    run: |run| {
        Box::pin(async move {
            let sessions = run.state.service::<Teams>()?;
            let facts = sessions.0.snapshot(&run.context)?;
            let cipher = run.state.service::<WorkspaceCipher>()?;
            let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
            tx.lock_workflow().await?;
            tx.recover_effects().await?;
            let more = tx.team_sweep(&cipher, &facts).await?;
            tx.commit().await?;
            let lookup = drain(&run.state, &run.context, &run.fence, true).await?;
            let sent = drain(&run.state, &run.context, &run.fence, false).await?;
            Ok(Some(
                tokio::time::Instant::now()
                    + if sent || lookup || more {
                        Duration::from_millis(1)
                    } else {
                        Duration::from_secs(5)
                    },
            ))
        })
    },
}];
