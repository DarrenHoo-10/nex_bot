use super::*;
pub(super) const ENTRIES: &[Entry] = &[
    local("job.start", Task, Direct, run),
    local("job.split", Task, Direct, run),
    local("job.keep", Task, Direct, run),
    local("job.list", Task, Direct, run),
    local("job.archive", Task, Direct, run),
    local("job.restore", Task, Direct, run),
    local("job.message", Task, Direct, run),
    local("job.stop", Task, Direct, run),
    local("job.report", Task, Direct, run),
    local("job.progress", Task, Direct, run),
];
fn run<'a>(w: &'a Workspace, tx: &'a mut PgWrite, c: ToolContext<'a>) -> Pending<'a, Value> {
    Box::pin(async move {
        let call = c.record();
        let args = json!(c.operation.args);
        tx.job_tool(&w.bridge(), &w.vault, &call, &args).await
    })
}
