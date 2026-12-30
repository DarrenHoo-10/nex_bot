//! Reuse a task-local rendered block only after the input, ledger and
//! live reference versions still agree. The dispatcher already verified
//! the owner, caller, scope, vault epoch and policy/settings digest.
//! Build only the referenced branches; reuse the normal visibility predicates.
use super::*;

fn live_versions(ids: &[Vec<&str>; 4]) -> String {
    let mut parts = Vec::new();
    if !ids[0].is_empty() {
        // Use the restricted graph, but keep normal suppression semantics
        // (exact = false) as in the first, evidence-producing read.
        let graph = automatic::graph(&keys("$4"), Access::Bot, "false", true);
        parts.push(format!(
            "SELECT 'personal:'||m.id AS ref,m.version,m.title FROM
            (WITH RECURSIVE {SOURCES}, {graph} SELECT wid,id FROM winners) w
            JOIN app.assistant_memories m ON (m.wid,m.id)=(w.wid,w.id)"
        ));
    }
    if !ids[1].is_empty() {
        parts.push(format!(
            "SELECT 'episode:'||id AS ref,version,title FROM ({}) e WHERE id=ANY($5)",
            select(Pool::Episode, false)
        ));
    }
    if !ids[2].is_empty() {
        let notes = select(Pool::Note, false);
        parts.push(format!(
            "SELECT 'note:'||id AS ref,version,title FROM ({notes}
                 AND n.sensitivity='normal' AND n.id=ANY($6)) n"
        ));
    }
    if !ids[3].is_empty() {
        let mut docs = select(Pool::Document, false);
        restrict_document(&mut docs, true, true);
        parts.push(format!(
            "SELECT 'memory:'||id AS ref,version,title FROM ({docs} AND d.id=ANY($7)) d"
        ));
    }
    parts.join(" UNION ALL ")
}

impl PgWrite {
    pub(crate) async fn recall_current(
        &mut self,
        bot: &str,
        task: &str,
        seq: i64,
        input: &str,
        refs: &[String],
        versions: &Value,
    ) -> Result<bool> {
        if refs.is_empty()
            || refs.len() > 5
            || !matches!(self.context().principal(), Principal::Job(_))
        {
            return Ok(false);
        }
        let ids = ["personal:", "episode:", "note:", "memory:"].map(|prefix| {
            refs.iter()
                .filter_map(|s| s.strip_prefix(prefix))
                .collect::<Vec<_>>()
        });
        if ids.iter().map(Vec::len).sum::<usize>() != refs.len() {
            return Ok(false);
        }
        let live = live_versions(&ids);
        // Direct owner inputs have no delegated/job ancestry. Any reparenting
        // or ambiguous audience forces the full, cycle-checked path.
        let sql=format!("WITH params AS (SELECT $1::text,$2::boolean,$3::text,
                 $4::text[],$5::text[],$6::text[],$7::text[],$8::text,$9::text,$10::boolean,$11::boolean),
            live AS ({live})
            SELECT EXISTS(
              SELECT FROM app.task_recall r
              JOIN app.chat_visible m ON (m.task_id,m.bot_id,m.seq)=(r.task_id,r.bot_id,r.input_seq)
              JOIN app.tasks t ON (t.wid,t.id,t.bot_id)=(r.wid,r.task_id,r.bot_id)
              JOIN app.agent_task_links a ON (a.wid,a.task_id,a.bot_id)=(t.wid,t.id,t.bot_id)
              LEFT JOIN app.agent_topic_children ch ON (ch.wid,ch.conversation_id)=(t.wid,t.conversation_id)
              WHERE r.wid=app.current_wid() AND r.bot_id=$3 AND r.task_id=$8 AND r.input_seq=$12
                AND r.status='recalled' AND r.refs_json::jsonb=$13::jsonb
                AND m.owner_user_id=$1 AND m.role='user' AND a.origin='owner'
                AND encode(sha256(convert_to(m.content,'UTF8')),'hex')=$14
                AND NOT EXISTS(SELECT FROM app.memory_blocked b WHERE (b.kind='messages' AND b.id=m.id) OR (b.kind='tasks' AND b.id=t.id))
                AND NOT EXISTS(SELECT FROM app.memory_pending_targets p WHERE p.wid=t.wid
                    AND ((p.kind='messages' AND p.target_id=m.id) OR (p.kind='tasks' AND p.target_id=t.id)))
                AND NOT EXISTS(SELECT FROM app.agent_jobs j WHERE j.wid=t.wid AND j.conversation_id=t.conversation_id)
                AND NOT EXISTS(SELECT FROM app.a2a_messages x WHERE x.wid=t.wid AND x.child_task_id=t.id)
                AND NOT EXISTS(SELECT FROM app.routine_occurrences o WHERE o.wid=t.wid AND o.task_id=t.id)
                AND NOT EXISTS(SELECT FROM app.routine_occurrence_attempts o WHERE o.wid=t.wid AND o.task_id=t.id)
                AND NOT EXISTS(SELECT FROM app.group_task_origins g WHERE g.wid=t.wid AND g.task_id=t.id AND g.execution=1)
                AND NOT EXISTS(SELECT FROM app.agent_topics p WHERE p.wid=t.wid
                   AND p.conversation_id IN (t.conversation_id,ch.root_conversation_id) AND p.audience='public')
            ) AND coalesce((SELECT jsonb_object_agg(ref,jsonb_build_array(version,encode(sha256(convert_to(title,'UTF8')),'hex')))
                       FROM live)=$15::jsonb,false)");
        Ok(val!(
            self,
            &sql,
            "local-owner",
            false,
            bot,
            &ids[0],
            &ids[1],
            &ids[2],
            &ids[3],
            task,
            Option::<&str>::None,
            false,
            false,
            seq,
            json!(refs),
            input,
            versions
        ))
    }
}
