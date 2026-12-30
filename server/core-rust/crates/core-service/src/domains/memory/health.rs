//! Periodic `memory.health` background inspection job (no Hindsight checks).
use super::*;
use crate::domains::todos;
use core_domain::domains::vault::VaultKey;
use tokio::time::Instant;

pub const HEALTH_INTERVAL: Duration = Duration::from_secs(10 * 60);

async fn check(run: jobs::Run) -> Result<Option<Instant>> {
    if run.stop.is_cancelled() || matches!(run.phase, jobs::Phase::Recover) {
        return Ok(None);
    }
    let store = run.state.store()?;
    let todos = run.state.service::<todos::Services>()?;
    let vault = run.state.service::<VaultKey>()?;
    let mut tx = store.write(&run.context, &run.fence).await?;
    let raised = tx
        .check_memory_health(OWNER, &*todos.0, &vault, now())
        .await?;
    tx.commit().await?;
    if !raised.is_empty() {
        eprintln!("memory.health: raised {} alert(s)", raised.len());
    }
    // Always retry outstanding todos, including rounds with no new alerts.
    // A failed publication cannot roll back the health check or its todos.
    let mut notices = store.write(&run.context, &run.fence).await?;
    notices.publish_memory_stalls().await?;
    notices.commit().await?;
    Ok(None)
}

pub const JOB: jobs::Job = jobs::Job {
    name: "memory.health",
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Every(HEALTH_INTERVAL),
    stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
    wake_topics: &[],
    run: |run| Box::pin(check(run)),
};
