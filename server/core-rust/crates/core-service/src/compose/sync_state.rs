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
        Tasks => return Err(missing("D03 state / D08 tasks")),
        Chat => return Err(missing("D03 state / D27 memory")),
        Settings => return Err(missing("D03 state / D17 connectors")),
    })
}

#[cfg(test)]
#[path = "sync_state/tests.rs"]
mod tests;
