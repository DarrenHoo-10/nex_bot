-- 0351 runs before the memory tables exist. Remove any legacy row hooks
-- before D06 checks for bot_scope_changed to decide whether to install.
DROP TRIGGER IF EXISTS bot_scope_changed ON app.memory_documents;
DROP TRIGGER IF EXISTS bot_scope_changed ON app.assistant_memories;
DROP TRIGGER IF EXISTS bot_scope_changed ON app.assistant_topics;
SELECT control.attach_bot_scope();
