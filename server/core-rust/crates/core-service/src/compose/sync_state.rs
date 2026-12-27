//! Project every requested section on the caller's snapshot. No second store read.
use super::*;

pub(super) async fn read(
    tx: &mut PgRead,
    selection: &sync::Selection,
    client: &sync::Client,
    section: sync::Section,
    _cipher: &WorkspaceCipher,
) -> Result<Value> {
    use sync::Section::*;
    if !client.owner
        || !matches!(tx.context().principal(), Principal::User(id) if id == &client.user_id)
    {
        return Err(CoreError::Forbidden);
    }
    Ok(match section {
        Approvals => json!({"approvals":tx.pending_approvals().await?}),
        Work => {
            json!({"routines":tx.routines().await?,"occurrences":tx.recent_occurrences().await?})
        }
        Conversations => json!({"conversations":tx.state_conversations().await?}),
        History => {
            json!({"historySeq":tx.state_history_seq(&selection.bot,&selection.conversation).await?})
        }
        Journal => json!({"journal":tx.state_journal().await?}),
        Roster => return Err(missing("D03 state / D06 D07 D22 roster")),
        Models => return Err(missing("D03 state / D15 model status")),
        Overview => return Err(missing("D03 state / D19 D20 D25 overview")),
        Owner => return Err(missing("D03 state / D02 owner")),
        Tasks => json!({"tasks":tx.state_tasks().await?}),
        Chat => chat(tx, selection).await?,
        Settings => return Err(missing("D03 state / D17 connectors")),
    })
}

#[cfg(test)]
#[path = "sync_state/tests.rs"]
mod tests;

// D27's filtered memory reader is still pending. Never read imported, unfiltered
// memory rows to fill this section.
fn pending_d27_memories() -> Value {
    json!([])
}

async fn chat(tx: &mut PgRead, selection: &sync::Selection) -> Result<Value> {
    let mut out = tx.state_jobs().await?;
    out["memories"] = pending_d27_memories();
    out["delegations"] = json!(tx.state_delegations().await?);
    // Reuse the same bounded task projection and the workspace rule applied
    // to Tasks. Never include plans from an unselected assistant.
    let mut cards = json!({"tasks":tx.state_tasks().await?});
    selection.filter(&mut cards);
    let mut tasks = cards["tasks"].take();
    let tasks = tasks.as_array_mut().ok_or(CoreError::Internal)?;
    if selection.view == sync::View::Workspace && !selection.bot.is_empty() {
        tasks.retain(|v| v["bot_id"] == selection.bot);
    }
    let ids = tasks
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect::<Vec<_>>();
    let calls = tx.state_plan_calls(&ids).await?;
    out["plans"] = json!(core_store::domains::runtime::state::task_plans(
        tasks, calls
    )?);
    Ok(out)
}
