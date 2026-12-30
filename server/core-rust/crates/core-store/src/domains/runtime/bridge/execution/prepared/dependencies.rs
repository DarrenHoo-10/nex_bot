use super::*;

// A single statement snapshot for the directory inputs (bots/directory.rs),
// effective core settings and volatile peer availability. Include the actual
// projected fields: imported rows and delete/reinsert may reuse a version.
// Hash only metadata the adapters consume, never a credential or a grant body
// in the Rust cache. No triggers or shared revision writes on the hot path.
const INPUTS: &str = r#"
WITH peers AS MATERIALIZED (
    SELECT b.id,b.created_at,b.name,coalesce(nullif(e.intro,''),b.instructions) instructions,
           b.version,p.version policy_version,p.policy_json,x.expertise_json,e.platform
    FROM app.bots b JOIN app.bot_policies p ON (p.wid,p.bot_id)=(b.wid,b.id)
    JOIN app.bot_public_profiles x ON (x.wid,x.bot_id)=(b.wid,b.id)
    LEFT JOIN app.external_bots e ON (e.wid,e.bot_id)=(b.wid,b.id)
    WHERE b.wid=app.current_wid() AND b.status='active' AND b.workspace_id='personal'
      AND b.owner_user_id='local-owner'
      AND NOT EXISTS(SELECT FROM app.agent_roles r WHERE (r.wid,r.bot_id)=(b.wid,b.id)
                     AND r.role='finance_assistant')
), duties AS MATERIALIZED (
    SELECT t.topic_id,t.legacy_seq,m.title
    FROM app.assistant_topics t JOIN app.assistant_memories m ON (m.wid,m.id)=(t.wid,t.topic_id)
    WHERE $2 AND t.wid=app.current_wid() AND t.owner='user' AND t.parent_id IS NULL
      AND t.special IS NULL AND m.status='active'
      AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE (h.kind='memories' AND h.id=m.id)
                     OR (h.kind='bots' AND h.id=m.bot_id))
), core AS MATERIALIZED (
    SELECT scope,version,content FROM app.assistant_core_memory
    WHERE wid=app.current_wid() AND ((scope='bot' AND bot_id=$1) OR (scope='workspace' AND bot_id=''))
)
SELECT sha256(convert_to(json_build_array(
    (SELECT json_agg(p ORDER BY created_at,id) FROM peers p),
    (SELECT json_agg(ROW(g.device_id,g.policy_version,g.status,g.scope_json,d.status)
                     ORDER BY g.device_id,g.local_grant_id)
       FROM app.device_local_grants g JOIN app.devices d ON (g.wid,g.device_id)=(d.wid,d.id)
       WHERE g.wid=app.current_wid() AND d.owner_user_id='local-owner' AND d.workspace_id='personal'),
    (SELECT json_agg(t ORDER BY legacy_seq,topic_id) FROM duties t),
    (SELECT json_agg(ROW(u.topic_id,u.principal,u.role) ORDER BY u.topic_id,u.principal)
       FROM app.user_topic_access u JOIN duties t ON t.topic_id=u.topic_id WHERE u.wid=app.current_wid()),
    (SELECT json_agg(c ORDER BY scope) FROM core c),
    (SELECT json_agg(ROW(a.enabled,a.version)) FROM app.assistant_memory_settings a WHERE a.bot_id=$1),
    (SELECT json_agg(ROW(w.enabled,w.version)) FROM app.workspace_memory_settings w),
    (SELECT json_agg(ROW(p.policy_json,p.version,p.workspace_id,p.owner_user_id)) FROM app.bot_policies p WHERE p.bot_id=$1),
    EXISTS(SELECT FROM app.external_bots WHERE bot_id=$1),
    EXISTS(SELECT FROM app.memory_blocked WHERE kind='bots' AND id=$1),
    EXISTS(SELECT FROM app.memory_blocked WHERE kind='bots' AND id='')
)::text,'UTF8')),
    -- References and resident topics can depend on a recursive ACL graph,
    -- redacted originals, pending reviews and episode membership. Never
    -- reuse their rendered content on the strength of a core version.
    NOT EXISTS(SELECT FROM core WHERE CASE WHEN content IS JSON OBJECT
        THEN jsonb_path_exists(content::jsonb,'$.topics[*].ref ? (@ != "")') ELSE true END)
      AND NOT EXISTS(SELECT FROM app.assistant_topics WHERE $2 AND owner='user' AND resident=1 AND special IS NULL),
    EXISTS(SELECT FROM app.tasks t JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id)
        JOIN app.conversations c ON (c.wid,c.id,c.bot_id)=(t.wid,t.conversation_id,t.bot_id)
        WHERE t.wid=app.current_wid() AND t.id=$3 AND t.bot_id=$1 AND t.conversation_id=$4
          AND t.owner_user_id='local-owner' AND b.owner_user_id='local-owner' AND b.status='active' AND c.status='open'
          AND t.ended_at IS NULL AND ((t.status='queued' AND t.run_generation=$5::bigint-1)
                                 OR (t.status='running' AND t.run_generation=$5))
          AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=t.id)
          AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='tasks' AND target_id=t.id)),
    ARRAY(SELECT jsonb_build_object('id',p.id,'availability',
        CASE WHEN p.platform IS NULL AND EXISTS(SELECT FROM app.tasks t WHERE t.bot_id=p.id AND t.ended_at IS NULL)
             THEN 'busy' ELSE 'ready' END)
        FROM peers p WHERE p.id<>$1 ORDER BY p.created_at,p.id)
"#;

pub(super) struct DependenciesSnapshot {
    pub digest: Vec<u8>,
    pub simple: bool,
    pub live: bool,
    pub status: Vec<Value>,
}

impl DependenciesSnapshot {
    pub async fn read<M: Send>(tx: &mut PgTx<M>, key: &Key, private: bool) -> Result<Self> {
        let (digest, simple, live, status) = get!(
            tx,
            INPUTS,
            &key.bot,
            private,
            &key.task,
            &key.conversation,
            key.generation
        )
        .ok_or(CoreError::Internal)?;
        Ok(Self {
            digest,
            simple,
            live,
            status,
        })
    }
}
