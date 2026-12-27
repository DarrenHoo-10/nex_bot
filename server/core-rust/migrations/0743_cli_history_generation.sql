-- Imported rows and sessions start on the same generation. A device epoch
-- can span several snapshots, so it cannot identify an in-progress reset.
ALTER TABLE app.cli_agent_sessions
    ADD COLUMN conversation_generation uuid NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
ALTER TABLE app.cli_agent_conversation
    ADD COLUMN generation uuid NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000',
    DROP CONSTRAINT cli_agent_conversation_pkey,
    ADD PRIMARY KEY (wid, session_key, generation, item_id);
DROP INDEX app.cli_conversation_epoch;
CREATE INDEX cli_conversation_epoch ON app.cli_agent_conversation(wid,session_key,generation,epoch);

CREATE VIEW app.cli_current_conversation WITH (security_invoker=true) AS
    SELECT c.* FROM app.cli_agent_conversation c
    JOIN app.cli_agent_sessions s ON s.wid=c.wid AND s.key=c.session_key
                                  AND s.conversation_generation=c.generation;
