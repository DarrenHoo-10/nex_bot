//! Node owns the public listener. There is no G socket or frozen extraction.
use super::*;
use business::Process;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Sample {
    cut_id: Uuid,
    epoch: u64,
    observed_ms: i64,
    listener_pid: u32,
    node_job_pid: u32,
    node: Process,
    gateway: Process,
    workspace: Process,
    postgres: Process,
    primary_writer: Traffic,
    public_writer: Traffic,
    permit_live: bool,
    node_tasks: u64,
    node_outbox: u64,
    node_unknown: u64,
    other_accounts_healthy: u32,
    quarantined_accounts_denied: u32,
}

pub(super) fn health(ctx: &Context) -> Result<Value> {
    let f = ctx.node_facts.as_ref().ok_or(INPUT)?;
    require(
        f.cut_id == ctx.cut_id
            && f.epoch == ctx.epoch
            && (-5_000..=30_000).contains(&now().saturating_sub(f.observed_ms))
            && Some(f.listener_pid) == ctx.listener_pid
            && f.node_job_pid == f.listener_pid
            && f.node == Process::Healthy
            && f.gateway == Process::Disabled
            && f.workspace == Process::Disabled
            && !f.permit_live
            && f.primary_writer == Traffic::Node
            && f.public_writer == Traffic::Node
            && f.other_accounts_healthy as usize == ctx.accounts.len()
            && f.quarantined_accounts_denied as usize == ctx.quarantined_accounts.len(),
        "node_facts stale or inconsistent with local ownership",
    )?;
    // Pending work is a measured count. The controller decides which
    // steps may continue and accounts for retired workspaces separately.
    Ok(json!({
        "cut_id":f.cut_id,"epoch":f.epoch,"observed_ms":f.observed_ms,"traffic":"node",
        "gateway":f.gateway,"workspace":f.workspace,"postgres":f.postgres,"node":f.node,
        "primary_writer":f.primary_writer,"public_writer":f.public_writer,"permit_live":f.permit_live,
        "node_tasks":f.node_tasks,"node_outbox":f.node_outbox,"node_unknown":f.node_unknown,
        "other_accounts_healthy":f.other_accounts_healthy,
        "quarantined_accounts_denied":f.quarantined_accounts_denied
    }))
}
