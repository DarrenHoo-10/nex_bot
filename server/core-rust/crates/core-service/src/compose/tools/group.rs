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
    local("group.board.read", Task, Direct, run),
    local("group.board.write", Task, Direct, run),
    local("group.work.search", Task, Direct, run),
    local("group.work.create", Task, Direct, run),
    local("group.work.attach", Task, Direct, run),
    local("group.work.update", Task, Direct, run),
];
fn run<'a>(w: &'a Workspace, tx: &'a mut PgWrite, c: ToolContext<'a>) -> Pending<'a, Value> {
    Box::pin(async move {
        let call = c.record();
        let mut args = c.operation.args.clone();
        if c.operation.action == "group.board.write" {
            // Broker action selects the tool. Map boardAction to the same
            // payload as HTTP without changing the authenticated call record.
            let action = args.shift_remove("boardAction").ok_or(CoreError::Invalid)?;
            args.insert("action".into(), action);
        }
        tx.group_tool(
            &core_store::domains::groups::Services {
                port: &w.bridge(),
                key: &w.vault,
            },
            &call,
            &Value::Object(args),
            &c.session,
        )
        .await
    })
}
