//! Delegated work and later job rounds inherit their initiating task's source.
//! Resolve all parents in one snapshot. Missing tasks, missing evidence and
//! cycles must never grant owner-only job controls.
use super::*;

// Unknown cannot establish either owner privileges for a caller or
// permission for an external caller to control a target. A job without an
// initiating task is local only when the owner started it from a todo.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    Local,
    External,
    Unknown,
}

pub(super) async fn external_origin<M: Send>(
    tx: &mut PgTx<M>,
    conversation: &str,
    task: Option<&str>,
) -> Result<Origin> {
    let Some(task) = task else {
        return Ok(Origin::Unknown);
    };
    Ok(lineage(tx, Some(conversation), task, true).await?.0)
}

// Channel reply routing follows jobs but stops at a delegation boundary.
// Authorization follows both parent and root edges, without a depth cap.
pub(crate) async fn channel_tasks<M: Send>(
    tx: &mut PgTx<M>,
    task: &str,
    delegated: bool,
) -> Result<Vec<String>> {
    Ok(lineage(tx, None, task, delegated).await?.1)
}

pub(crate) async fn lineage<M: Send>(
    tx: &mut PgTx<M>,
    conversation: Option<&str>,
    task: &str,
    delegated: bool,
) -> Result<(Origin, Vec<String>)> {
    let records: Vec<(String, Vec<String>, Option<bool>)> = rows!(tx, "
        WITH RECURSIVE chain(id) AS (
            SELECT $1::text
            UNION
            SELECT p.id FROM chain q
            JOIN app.tasks t ON t.wid=app.current_wid() AND t.id=q.id
            LEFT JOIN app.a2a_messages a ON (a.wid,a.child_task_id)=(t.wid,t.id)
            LEFT JOIN app.agent_jobs j ON (j.wid,j.conversation_id)=(t.wid,t.conversation_id)
            CROSS JOIN LATERAL unnest(ARRAY[a.parent_task_id,a.root_task_id,j.origin_task_id]) p(id)
            WHERE p.id IS NOT NULL AND ($3 OR a.child_task_id IS NULL)
        )
        SELECT q.id,array_remove(ARRAY[a.parent_task_id,a.root_task_id,j.origin_task_id],NULL),
            CASE WHEN t.id IS NULL OR (q.id=$1 AND $2::text IS NOT NULL AND t.conversation_id IS DISTINCT FROM $2)
                OR EXISTS(SELECT FROM app.agent_topic_children ch WHERE (ch.wid,ch.conversation_id)=(t.wid,t.conversation_id)
                    AND NOT EXISTS(SELECT FROM app.agent_topics root JOIN app.conversations c
                        ON (c.wid,c.id)=(root.wid,root.conversation_id) AND c.status<>'deleted'
                        WHERE (root.wid,root.conversation_id)=(ch.wid,ch.root_conversation_id)))
                OR (j.id IS NOT NULL AND j.origin_task_id IS NULL AND j.todo_id IS NULL) THEN NULL
            WHEN t.authorized_session_id IS NOT DISTINCT FROM 'external-bot'
            OR EXISTS(SELECT FROM app.conversation_inputs i WHERE (i.wid,i.task_id)=(t.wid,t.id)
                AND i.client_message_id LIKE 'ext-bot:%')
            OR EXISTS(SELECT FROM app.message m WHERE (m.wid,m.task_id)=(t.wid,t.id)
                AND m.role='user' AND m.sender_bot_id IS NOT NULL) THEN true
            WHEN a.child_task_id IS NOT NULL OR j.origin_task_id IS NOT NULL OR j.todo_id IS NOT NULL
                OR EXISTS(SELECT FROM app.group_task_origins g
                    WHERE (g.wid,g.task_id)=(t.wid,t.id) AND g.execution=1)
                OR EXISTS(SELECT FROM app.agent_task_links l WHERE (l.wid,l.task_id,l.bot_id)=(t.wid,t.id,t.bot_id)
                    AND l.origin IN ('owner','routine'))
                OR EXISTS(SELECT FROM app.conversation_inputs i WHERE (i.wid,i.task_id,i.conversation_id)=(t.wid,t.id,t.conversation_id)
                    AND i.input_kind='start' AND i.client_message_id<>''
                    AND (i.status='accepted' OR (i.status='discarded' AND i.discarded_reason='privacy')))
                THEN false END
        FROM chain q
        LEFT JOIN app.tasks t ON t.wid=app.current_wid() AND t.id=q.id
        LEFT JOIN app.a2a_messages a ON (a.wid,a.child_task_id)=(t.wid,t.id)
        LEFT JOIN app.agent_jobs j ON (j.wid,j.conversation_id)=(t.wid,t.conversation_id)", task, conversation, delegated);
    // SQL UNION bounds cycles but does not specify row order. A nearer
    // accepted input must win over an older message from a shared ancestor.
    let parents: HashMap<_, _> = records
        .iter()
        .map(|(id, parents, _)| (id.as_str(), parents))
        .collect();
    let mut seen = std::collections::HashSet::new();
    let mut pending = std::collections::VecDeque::from([task]);
    let mut ids = vec![];
    while let Some(id) = pending.pop_front() {
        if seen.insert(id)
            && let Some(next) = parents.get(id)
        {
            ids.push(id.to_owned());
            pending.extend(next.iter().map(String::as_str));
        }
    }
    let mut origin = Origin::Local;
    // UNION bounds the SQL walk even with cycles. Validate ancestry
    // bottom-up so even a cycle with an external marker fails closed.
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut remaining = HashMap::new();
    let mut ready = Vec::new();
    for (id, parents, external) in &records {
        match external {
            None => return Ok((Origin::Unknown, ids)),
            Some(true) => origin = Origin::External,
            Some(false) => {}
        }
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
            return Ok((origin, ids));
        }
        for child in children.remove(id).unwrap_or_default() {
            let count = remaining.get_mut(child).ok_or(CoreError::Internal)?;
            *count -= 1;
            if *count == 0 {
                ready.push(child);
            }
        }
    }
    Ok((Origin::Unknown, ids))
}
