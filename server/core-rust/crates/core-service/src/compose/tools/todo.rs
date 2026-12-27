use super::*;
use core_domain::domains::todos::{self, Tool};
pub(super) const ENTRIES: &[Entry] = &[
    local("todo.list", Task, Direct, run),
    local("todo.save", Task, Direct, run),
    local("todo.delete", Task, Direct, run),
];
fn run<'a>(w: &'a Workspace, tx: &'a mut PgWrite, c: ToolContext<'a>) -> Pending<'a, Value> {
    Box::pin(async move {
        let op = c.operation;
        let tool = Tool {
            id: &op.call_id,
            name: &op.action,
            hash: &op.hash,
            bot: Some(&c.bot),
            task: Some(&op.task),
            conversation: Some(&c.conversation),
        };
        let today = todos::today(std::time::SystemTime::now())?;
        tx.todo_tool(&w.bridge(), &tool, &json!(op.args), &today)
            .await
    })
}
