use super::*;
pub(super) const ENTRIES: &[Entry] = &[
    local("group.create", Task, Direct, run),
    local("group.list", Task, Direct, run),
    local("group.get", Task, Direct, run),
    local("group.history", Task, Direct, run),
    local("group.update", Task, Direct, run),
    local("group.delete", Task, Direct, run),
    local("group.send", Task, Direct, run),
    stateful("group.file", Task, Direct, file),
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

// Download and render only after the tool driver commits its sending state.
// Do not return material from a revoked task, membership or deleted message.
fn file<'a>(
    svc: &'a Services,
    w: &'a Workspace,
    tx: &'a mut PgWrite,
    op: &'a Operation,
) -> Pending<'a, Outbound> {
    use core_domain::domains::{groups::Runtime, runtime::ToolRecheck};
    use core_store::Store;
    Box::pin(async move {
        let args = json!(op.args);
        let snapshot = tx.group_tool_file(&w.bridge(), &op.task, &args).await;
        let expected = Operation {
            call_id: op.call_id.clone(),
            task: op.task.clone(),
            action: op.action.clone(),
            args: op.args.clone(),
            hash: op.hash.clone(),
            target: op.target.clone(),
            version: op.version,
        };
        let fence = tx.fence().clone();
        let w = w.clone();
        let svc = svc.clone();
        let send: Outbound = Box::new(move |call| {
            Box::pin(async move {
                call.check()?;
                let result = async {
                    let sealed = snapshot?;
                    let downloaded = if sealed.remote()?.is_some() {
                        Some(domains::groups::download_object(&svc.files, &sealed).await?)
                    } else {
                        None
                    };
                    call.check()?;
                    if downloaded.is_some() {
                        let mut tx = svc.store.write(&svc.job, &fence).await?;
                        w.recheck(&mut tx, &expected).await?;
                        if tx
                            .group_tool_file(&w.bridge(), &expected.task, &args)
                            .await?
                            != sealed
                        {
                            return Err(CoreError::Forbidden);
                        }
                    }
                    tokio::task::spawn_blocking(move || {
                        let body = sealed.open(&w.vault, downloaded)?;
                        let field = |k: &str| body[k].as_str().ok_or(CoreError::Internal);
                        w.bridge()
                            .read_file(field("name")?, field("mime")?, field("data")?)
                    })
                    .await
                    .map_err(|_| CoreError::Internal)?
                }
                .await;
                call.check()?;
                Ok(match result {
                    Ok(body) => delivered(expected.call_id, body),
                    Err(e) => failed(expected.call_id, e),
                })
            })
        });
        Ok(send)
    })
}
