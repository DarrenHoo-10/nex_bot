-- The initial snapshot includes inactive facts as well. It must be cut
-- before extraction starts, without scanning the bot's entire history.
CREATE INDEX memory_migration_snapshot ON app.assistant_memories(wid,bot_id,legacy_seq)
 WHERE kind IN ('fact','experience','observation');
CREATE INDEX memory_migration_understandings ON app.assistant_memories(wid,bot_id)
 WHERE status='active' AND kind='understanding';

-- Drive the two ordered runs (facts, then topic targets) independently
-- of the user's edit order.
CREATE INDEX memory_schedule_page ON app.assistant_memories(wid,bot_id,(kind='topic'),legacy_seq)
 WHERE status='active';
