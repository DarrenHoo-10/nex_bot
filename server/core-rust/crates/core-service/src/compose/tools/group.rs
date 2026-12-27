use super::*;
pub(super) const ENTRIES: &[Entry] = &[
    local("group.create", Task, Direct, run),
    local("group.list", Task, Direct, run),
    local("group.get", Task, Direct, run),
    local("group.history", Task, Direct, run),
    local("group.update", Task, Direct, run),
    local("group.delete", Task, Direct, run),
    local("group.send", Task, Direct, run),
    local("group.file", Task, Direct, run),
];
fn run<'a>(w: &'a Workspace, tx: &'a mut PgWrite, c: ToolContext<'a>) -> Pending<'a, Value> {
    Box::pin(async move {
        let call = c.record();
        let args = json!(c.operation.args);
        tx.group_tool(
            &core_store::domains::groups::Services {
                port: &w.bridge(),
                key: &w.vault,
            },
            &call,
            &args,
            &c.session,
        )
        .await
    })
}
