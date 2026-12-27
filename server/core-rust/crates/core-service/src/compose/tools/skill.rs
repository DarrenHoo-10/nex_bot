use super::*;
pub(super) const ENTRIES: &[Entry] = &[
    local("skill.list", Task, Direct, run),
    local("skill.read", Task, Direct, run),
    local("skill.create", ToolScope::Owner, Direct, run),
    local("skill.update", ToolScope::Owner, Direct, run),
    local("skill.delete", ToolScope::Owner, ToolGate::Standard, run),
];
fn run<'a>(_: &'a Workspace, tx: &'a mut PgWrite, c: ToolContext<'a>) -> Pending<'a, Value> {
    Box::pin(async move {
        let op = c.operation;
        let args = json!(op.args);
        match op.action.as_str() {
            "skill.list" => tx.bot_skills(&c.bot, &args).await,
            "skill.read" => {
                tx.bot_skill(&c.bot, args["skillId"].as_str().ok_or(CoreError::Invalid)?)
                    .await
            }
            _ => tx.change_bot_skill(&c.bot, &op.call_id, &args).await,
        }
    })
}
