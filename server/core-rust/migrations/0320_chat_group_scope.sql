-- A group can be dissolved before a later history lookup. Keep just the
-- conversation key, without a body or bot identity. Capture executions,
-- never a private conversation that merely initiated a handoff.
CREATE TABLE app.chat_group_executions (
    wid uuid NOT NULL REFERENCES control.workspace,
    conversation_id text NOT NULL,
    PRIMARY KEY(wid,conversation_id)
);
SELECT control.protect('app.chat_group_executions'),control.guard('app.chat_group_executions');

CREATE FUNCTION app.chat_track_execution() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO app.chat_group_executions
        SELECT wid,conversation_id FROM app.tasks WHERE wid=NEW.wid AND id=NEW.task_id
        ON CONFLICT DO NOTHING;
    RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.chat_track_execution() FROM PUBLIC;

-- Both parent relations have UNIQUE(wid,conversation_id) (child_conversation_id
-- for delegation). Walk only their originating tasks. UNION also bounds bad
-- cycles in a frozen workspace. Always use the caller's RLS snapshot.
CREATE FUNCTION app.chat_group_execution(conv text) RETURNS boolean
LANGUAGE plpgsql STABLE SECURITY INVOKER AS $$
BEGIN
    RETURN EXISTS (
        WITH RECURSIVE lineage(id) AS (
            SELECT conv
            UNION
            SELECT t.conversation_id FROM lineage l
            CROSS JOIN LATERAL (
                SELECT parent_task_id AS task FROM app.a2a_messages
                 WHERE wid=app.current_wid() AND child_conversation_id=l.id
                UNION ALL
                SELECT origin_task_id FROM app.agent_jobs
                 WHERE wid=app.current_wid() AND conversation_id=l.id
            ) parent
            JOIN app.tasks t ON t.wid=app.current_wid() AND t.id=parent.task
        )
        SELECT FROM lineage l
        WHERE EXISTS(SELECT FROM app.group_conversations g WHERE g.wid=app.current_wid() AND g.conversation_id=l.id)
           OR EXISTS(SELECT FROM app.chat_group_executions x WHERE x.wid=app.current_wid() AND x.conversation_id=l.id)
    );
END $$;
