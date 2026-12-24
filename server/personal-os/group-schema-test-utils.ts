/** Takes a current database back to before migration 132, except for the columns of `bot_cli_dispatches`. */
export const undoGroupDispatch = `
  DROP VIEW group_cli_scope;
  DROP TRIGGER group_cli_started;
  DROP TRIGGER group_reset_consent;
  DROP INDEX group_worker_start;
  DROP INDEX group_serial;
  DROP INDEX group_dispatch_delivery;
  DROP TABLE group_cli_sessions;
  DROP TABLE group_dispatch_waits;
  DROP TABLE group_conversations;
  ALTER TABLE cli_agent_ops DROP COLUMN group_id;
  ALTER TABLE native_groups DROP COLUMN dispatch_consent;
  ALTER TABLE group_deliveries DROP COLUMN attempt;
  ALTER TABLE group_deliveries DROP COLUMN dispatch_id;
  ALTER TABLE group_deliveries DROP COLUMN dispatch_sent_at;
  DELETE FROM schema_migrations WHERE version=132;`;
