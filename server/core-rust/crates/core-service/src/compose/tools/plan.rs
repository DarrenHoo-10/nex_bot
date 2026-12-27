use super::*;
use core_domain::domains::conversations::invalid;
pub(super) const ENTRIES: &[Entry] = &[
    local("plan.propose", Private, ToolGate::Always, run),
    local("plan.update", Private, Direct, run),
];
fn run<'a>(_: &'a Workspace, tx: &'a mut PgWrite, c: ToolContext<'a>) -> Pending<'a, Value> {
    Box::pin(async move {
        let op = c.operation;
        if op.action == "plan.propose" {
            return Ok(
                json!({"approved":true,"next":"按顺序执行。每完成一步调用 plan.update：原样传回步骤，把完成的标 done=true，note 写要点；全部完成时附 summary。"}),
            );
        }
        let approved = tx
            .approved_plan(&op.task)
            .await?
            .ok_or_else(|| invalid("这项任务还没有已批准的计划"))?;
        let args = json!(op.args);
        let steps = args["steps"].as_array().ok_or(CoreError::Invalid)?;
        let expected = approved["steps"].as_array().ok_or(CoreError::Invalid)?;
        let title = |v: &Value| {
            v["text"]
                .as_str()
                .and_then(|s| s.trim().lines().next())
                .map(|s| s.trim().to_owned())
        };
        if expected.len() != steps.len()
            || expected
                .iter()
                .zip(steps)
                .any(|(a, b)| title(a) != title(b))
        {
            return Err(invalid("步骤与已批准的计划不一致"));
        }
        Ok(
            json!({"ok":true,"done":steps.iter().filter(|v|v["done"]==true).count(),"total":steps.len()}),
        )
    })
}
