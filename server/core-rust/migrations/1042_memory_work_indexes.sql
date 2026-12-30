-- Bounded candidate pagination and batched memory health inspection indexes.
-- Guard each relation so partial standalone test fixtures stay compatible.
DO $$
BEGIN
  IF pg_catalog.to_regclass('app.assistant_memories') IS NOT NULL THEN
    CREATE INDEX IF NOT EXISTS memory_schedule_facts
      ON app.assistant_memories(wid, bot_id, legacy_seq, id)
      WHERE status = 'active' AND kind IN ('fact', 'experience', 'observation');
    CREATE INDEX IF NOT EXISTS memory_schedule_bot_topics
      ON app.assistant_memories(wid, bot_id, legacy_seq, id)
      WHERE status = 'active' AND kind = 'topic';
    CREATE INDEX IF NOT EXISTS memory_classes_unclassified
      ON app.assistant_memories(wid, bot_id, legacy_seq, id)
      WHERE status = 'active' AND asserted_by IS NULL AND kind IN ('fact', 'experience');
    CREATE INDEX IF NOT EXISTS memory_active_ids
      ON app.assistant_memories(wid, id)
      WHERE status = 'active';
  END IF;

  IF pg_catalog.to_regclass('app.user_topic_access') IS NOT NULL THEN
    CREATE INDEX IF NOT EXISTS user_topic_access_none
      ON app.user_topic_access(wid, principal, topic_id)
      WHERE role = 'none';
  END IF;

  IF pg_catalog.to_regclass('app.cli_team_dispatches') IS NOT NULL THEN
    CREATE INDEX IF NOT EXISTS cli_team_dispatches_start_op
      ON app.cli_team_dispatches(wid, start_op_id)
      WHERE start_op_id IS NOT NULL;
  END IF;

  IF pg_catalog.to_regclass('app.cli_agent_ops') IS NOT NULL THEN
    CREATE INDEX IF NOT EXISTS cli_agent_ops_start_succeeded
      ON app.cli_agent_ops(wid, session_key, id)
      WHERE op = 'start' AND status = 'succeeded';
  END IF;

  IF pg_catalog.to_regclass('app.assistant_usage') IS NOT NULL THEN
    CREATE INDEX IF NOT EXISTS assistant_usage_purpose_created
      ON app.assistant_usage(wid, purpose, created_at DESC);
  END IF;
END $$;
