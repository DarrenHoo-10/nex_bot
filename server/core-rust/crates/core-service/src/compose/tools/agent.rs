use super::*;
pub(super) const ENTRIES: &[Entry] = &[
    local("agent.feishuDelivery", Task, Direct, run),
    local("agent.directory", Task, Direct, run),
    local("agent.delegate", Task, Direct, run),
    local("agent.create", Task, ToolGate::Standard, run),
    local("agent.update", Task, ToolGate::Standard, run),
];
fn run<'a>(w: &'a Workspace, tx: &'a mut PgWrite, c: ToolContext<'a>) -> Pending<'a, Value> {
    Box::pin(async move {
        let op = c.operation;
        let args = json!(op.args);
        match op.action.as_str() {
            "agent.directory" => tx.peer_directory(&c.bot).await,
            "agent.delegate" => w.delegate_peer(tx, &c, &args).await,
            // Retired Stock report subscriptions must never fall through
            // to a generic agent action when replaying old proposals.
            "agent.feishuDelivery" => Err(CoreError::Forbidden),
            _ => w.peer_tool(tx, &c, &args).await,
        }
    })
}
