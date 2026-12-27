//! Delegated work and later job rounds inherit their initiating task's source.
//! Resolve all parents in one snapshot. Missing tasks, missing evidence and
//! cycles must never grant owner-only job controls.
use super::*;

pub(super) async fn external_origin<M: Send>(
    tx: &mut PgTx<M>,
    conversation: &str,
    task: Option<&str>,
) -> Result<bool> {
    let Some(task) = task else { return Ok(true) };
    let records: Vec<(String, Vec<String>, bool)> = rows!(tx, "
        WITH RECURSIVE chain(id) AS (
            SELECT $1::text
            UNION
            SELECT p.id FROM chain q
            JOIN app.tasks t ON t.wid=app.current_wid() AND t.id=q.id
            LEFT JOIN app.a2a_messages a ON (a.wid,a.child_task_id)=(t.wid,t.id)
            LEFT JOIN app.agent_jobs j ON (j.wid,j.conversation_id)=(t.wid,t.conversation_id)
            CROSS JOIN LATERAL unnest(ARRAY[a.parent_task_id,a.root_task_id,j.origin_task_id]) p(id)
            WHERE p.id IS NOT NULL
        )
        SELECT q.id,array_remove(ARRAY[a.parent_task_id,a.root_task_id,j.origin_task_id],NULL),
            t.id IS NULL OR (q.id=$1 AND t.conversation_id IS DISTINCT FROM $2)
            OR t.authorized_session_id IS NOT DISTINCT FROM 'external-bot'
            OR EXISTS(SELECT FROM app.conversation_inputs i WHERE (i.wid,i.task_id)=(t.wid,t.id)
                AND i.client_message_id LIKE 'ext-bot:%')
            OR EXISTS(SELECT FROM app.message m WHERE (m.wid,m.task_id)=(t.wid,t.id)
                AND m.role='user' AND m.sender_bot_id IS NOT NULL)
            OR (a.child_task_id IS NULL AND j.origin_task_id IS NULL
                AND NOT EXISTS(SELECT FROM app.agent_task_links l WHERE (l.wid,l.task_id,l.bot_id)=(t.wid,t.id,t.bot_id)
                    AND (l.origin IN ('owner','routine') OR (l.origin='job' AND j.id IS NOT NULL)))
                AND NOT EXISTS(SELECT FROM app.conversation_inputs i WHERE (i.wid,i.task_id,i.conversation_id)=(t.wid,t.id,t.conversation_id)
                    AND i.input_kind='start' AND i.status='accepted' AND i.client_message_id<>''))
        FROM chain q
        LEFT JOIN app.tasks t ON t.wid=app.current_wid() AND t.id=q.id
        LEFT JOIN app.a2a_messages a ON (a.wid,a.child_task_id)=(t.wid,t.id)
        LEFT JOIN app.agent_jobs j ON (j.wid,j.conversation_id)=(t.wid,t.conversation_id)", task, conversation);
    if records.is_empty() || records.iter().any(|(_, _, external)| *external) {
        return Ok(true);
    }
    // UNION bounds the SQL walk even with cycles. Prove local ancestry
    // bottom-up so a cycle without external markers also fails closed.
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut remaining = HashMap::new();
    let mut ready = Vec::new();
    for (id, parents, _) in &records {
        if parents.is_empty() {
            ready.push(id.as_str())
        }
        remaining.insert(id.as_str(), parents.len());
        for parent in parents {
            children.entry(parent).or_default().push(id);
        }
    }
    while let Some(id) = ready.pop() {
        if id == task {
            return Ok(false);
        }
        for child in children.remove(id).unwrap_or_default() {
            let count = remaining.get_mut(child).ok_or(CoreError::Internal)?;
            *count -= 1;
            if *count == 0 {
                ready.push(child);
            }
        }
    }
    Ok(true)
}
