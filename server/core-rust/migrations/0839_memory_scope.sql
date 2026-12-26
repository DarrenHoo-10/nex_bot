-- D06 now uses transition tables for INSERT/DELETE and row pairs for
-- UPDATE. Install the current shared triggers without rewriting 0831.
DROP TRIGGER bot_scope_changed ON app.memory_documents;
DROP TRIGGER bot_scope_changed ON app.assistant_memories;
DROP TRIGGER bot_scope_changed ON app.assistant_topics;
SELECT control.attach_bot_scope();
