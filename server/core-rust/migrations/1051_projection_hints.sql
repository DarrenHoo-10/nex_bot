-- Transaction-local hints for the sole runtime writer. No shared counter or
-- extra writes. A savepoint rollback also rolls back its keys. Large batches
-- switch to a full refresh instead of repeatedly growing a setting.
CREATE FUNCTION app.projection_hint() RETURNS trigger LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    which text := TG_ARGV[0];
    setting text := 'app.' || which || '_dirty';
    previous text := nullif(current_setting(setting,true),'');
    before_key text;
    after_key text;
    hints jsonb;
BEGIN
    IF previous = '*' THEN RETURN NULL; END IF;
    CASE TG_ARGV[1]
        WHEN 'session' THEN
            IF TG_OP <> 'INSERT' THEN before_key := OLD.key; END IF;
            IF TG_OP <> 'DELETE' THEN after_key := NEW.key; END IF;
        WHEN 'operation' THEN
            IF TG_OP <> 'INSERT' AND OLD.status='succeeded' AND OLD.op IN ('start','continue','send') THEN
                before_key := OLD.session_key;
            END IF;
            IF TG_OP <> 'DELETE' AND NEW.status='succeeded' AND NEW.op IN ('start','continue','send') THEN
                after_key := NEW.session_key;
            END IF;
            IF before_key IS NULL AND after_key IS NULL THEN RETURN NULL; END IF;
        WHEN 'assistant' THEN
            IF TG_OP <> 'INSERT' THEN before_key := OLD.bot_id; END IF;
            IF TG_OP <> 'DELETE' THEN after_key := NEW.bot_id; END IF;
        WHEN 'bot' THEN
            IF TG_OP <> 'INSERT' THEN before_key := OLD.id; END IF;
            IF TG_OP <> 'DELETE' THEN after_key := NEW.id; END IF;
        ELSE
            PERFORM set_config(setting,'*',true);
            RETURN NULL;
    END CASE;
    hints := coalesce(previous::jsonb,'{}'::jsonb);
    IF before_key IS NOT NULL THEN hints := hints || jsonb_build_object(before_key,true); END IF;
    IF after_key IS NOT NULL THEN hints := hints || jsonb_build_object(after_key,true); END IF;
    PERFORM set_config(setting, CASE WHEN octet_length(hints::text)>4096 THEN '*' ELSE hints::text END, true);
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION app.projection_hint() FROM PUBLIC;

CREATE TRIGGER cache_cli_session AFTER INSERT OR UPDATE OR DELETE ON app.cli_agent_sessions
    FOR EACH ROW EXECUTE FUNCTION app.projection_hint('cli','session');
CREATE TRIGGER cache_cli_settings AFTER INSERT OR UPDATE OR DELETE ON app.cli_agent_ops
    FOR EACH ROW EXECUTE FUNCTION app.projection_hint('cli','operation');
CREATE TRIGGER cache_bot AFTER INSERT OR DELETE OR UPDATE OF id,owner_user_id,workspace_id,status ON app.bots
    FOR EACH ROW EXECUTE FUNCTION app.projection_hint('inbox','bot');
CREATE TRIGGER cache_messages AFTER INSERT OR UPDATE OR DELETE ON app.message
    FOR EACH ROW EXECUTE FUNCTION app.projection_hint('inbox','assistant');
CREATE TRIGGER cache_reads AFTER INSERT OR DELETE OR UPDATE OF bot_id,read_seq ON app.inbox
    FOR EACH ROW EXECUTE FUNCTION app.projection_hint('inbox','assistant');
CREATE TRIGGER cache_conversations AFTER INSERT OR DELETE OR UPDATE OF id,bot_id,status ON app.conversations
    FOR EACH ROW EXECUTE FUNCTION app.projection_hint('inbox','assistant');
CREATE TRIGGER cache_approval_settings AFTER INSERT OR UPDATE OR DELETE ON app.agent_approval_settings
    FOR EACH ROW EXECUTE FUNCTION app.projection_hint('inbox','assistant');
CREATE TRIGGER cache_topic_reads AFTER UPDATE OF read_seq ON app.agent_topics
    FOR EACH ROW EXECUTE FUNCTION app.projection_hint('inbox','assistant');
-- Visibility of child conversations can depend on a different assistant.
CREATE TRIGGER cache_topic_scope AFTER INSERT OR DELETE OR UPDATE OF bot_id,conversation_id,audience,source_context ON app.agent_topics
    FOR EACH ROW EXECUTE FUNCTION app.projection_hint('inbox','all');
CREATE TRIGGER cache_children AFTER INSERT OR UPDATE OR DELETE ON app.agent_topic_children
    FOR EACH ROW EXECUTE FUNCTION app.projection_hint('inbox','all');
CREATE TRIGGER cache_erasure AFTER INSERT OR UPDATE OR DELETE ON app.chat_erase_batch
    FOR EACH ROW EXECUTE FUNCTION app.projection_hint('inbox','all');
CREATE TRIGGER cache_forgotten AFTER INSERT OR UPDATE OR DELETE ON app.memory_forgotten_tasks
    FOR EACH ROW EXECUTE FUNCTION app.projection_hint('inbox','all');
-- Routine cancellation changes which notification is the latest eligible one.
CREATE TRIGGER cache_task_cancellation AFTER UPDATE OF status ON app.tasks
    FOR EACH ROW WHEN ((OLD.status='cancelled') IS DISTINCT FROM (NEW.status='cancelled'))
    EXECUTE FUNCTION app.projection_hint('inbox','all');
