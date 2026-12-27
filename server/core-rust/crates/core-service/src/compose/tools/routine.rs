use super::*;
pub(super) const ENTRIES: &[Entry] = &[
    local("routine.list", Task, Direct, run),
    local("routine.save", Task, Direct, run),
    local("routine.toggle", Task, Direct, run),
    local("routine.delete", Task, Direct, run),
    local("routine.run", Task, Direct, run),
];
fn run<'a>(w: &'a Workspace, tx: &'a mut PgWrite, c: ToolContext<'a>) -> Pending<'a, Value> {
    Box::pin(async move {
        let call = c.record();
        let args = json!(c.operation.args);
        tx.routine_tool(&w.bridge(), &call, &args, &w.zone).await
    })
}
