use super::*;
pub(super) const ENTRIES: &[Entry] = &[
    local("agent.feishuDelivery", Task, Direct, run),
    local("agent.directory", Task, Direct, run),
    local("agent.delegate", Task, Direct, run),
    local("agent.create", ToolScope::Owner, Direct, run),
    local("agent.update", ToolScope::Owner, Direct, run),
];
fn run<'a>(w: &'a Workspace, tx: &'a mut PgWrite, c: ToolContext<'a>) -> Pending<'a, Value> {
    Box::pin(async move {
        let op = c.operation;
        let args = json!(op.args);
        match op.action.as_str() {
            "agent.directory" => tx.peer_directory(&c.bot).await,
            "agent.delegate" => w.delegate_peer(tx, &c, &args).await,
            "agent.feishuDelivery" => {
                use core_domain::domains::runtime::source::Source;
                let other_group = matches!(c.source, Source::Group | Source::ChannelOther);
                tx.feishu_delivery_tool(&op.task, other_group, &op.call_id, &args)
                    .await
            }
            _ => w.peer_tool(tx, &c, &args).await,
        }
    })
}
