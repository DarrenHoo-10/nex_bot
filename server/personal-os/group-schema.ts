export const groupSchema = `
CREATE TABLE group_defaults(id INTEGER PRIMARY KEY CHECK(id=1), rules TEXT NOT NULL, version INTEGER NOT NULL DEFAULT 1) STRICT;
INSERT INTO group_defaults(id,rules) VALUES(1,'{}');
CREATE TABLE native_groups (
 id TEXT PRIMARY KEY, name TEXT NOT NULL, rules TEXT NOT NULL, version INTEGER NOT NULL DEFAULT 1,
 archived INTEGER NOT NULL DEFAULT 0, read_seq INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL
) STRICT;
CREATE TABLE group_members (
 group_id TEXT NOT NULL REFERENCES native_groups(id) ON DELETE CASCADE,
 bot_id TEXT NOT NULL REFERENCES bots(id), position INTEGER NOT NULL, manager INTEGER NOT NULL DEFAULT 0,
 PRIMARY KEY(group_id,bot_id)
) STRICT;
CREATE INDEX group_members_bot ON group_members(bot_id,group_id);
CREATE TABLE group_roots (id TEXT PRIMARY KEY, used INTEGER NOT NULL DEFAULT 0 CHECK(used BETWEEN 0 AND 8),
 stopped INTEGER NOT NULL DEFAULT 0, session_id TEXT NOT NULL) STRICT;
CREATE TABLE group_messages (
 seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE, group_id TEXT NOT NULL REFERENCES native_groups(id) ON DELETE CASCADE,
 root_id TEXT NOT NULL REFERENCES group_roots(id), sender_id TEXT, author TEXT NOT NULL, content TEXT NOT NULL,
 mentions TEXT NOT NULL, quote_id TEXT, route TEXT NOT NULL, note TEXT NOT NULL DEFAULT '',
 snapshot TEXT, rule_version INTEGER, defaults_version INTEGER, source_task TEXT, created_at INTEGER NOT NULL
) STRICT;
CREATE INDEX group_history ON group_messages(group_id,seq);
CREATE INDEX group_root_messages ON group_messages(root_id);
CREATE INDEX group_messages_task ON group_messages(source_task) WHERE source_task IS NOT NULL;
CREATE TABLE group_deliveries (
 id TEXT PRIMARY KEY, group_id TEXT NOT NULL REFERENCES native_groups(id) ON DELETE CASCADE,
 root_id TEXT NOT NULL REFERENCES group_roots(id), message_id TEXT NOT NULL REFERENCES group_messages(id) ON DELETE CASCADE,
 bot_id TEXT NOT NULL, stage TEXT NOT NULL, status TEXT NOT NULL, detail TEXT NOT NULL DEFAULT '', task_id TEXT UNIQUE,
 UNIQUE(message_id,bot_id,stage)
) STRICT;
CREATE INDEX group_delivery_pending ON group_deliveries(status,root_id);
CREATE TABLE group_handoffs(root_id TEXT NOT NULL REFERENCES group_roots(id), sender TEXT NOT NULL, recipient TEXT NOT NULL,
 PRIMARY KEY(root_id,sender,recipient)) STRICT;
CREATE TABLE group_task_origins(task_id TEXT PRIMARY KEY, root_id TEXT NOT NULL REFERENCES group_roots(id), group_id TEXT NOT NULL, execution INTEGER NOT NULL DEFAULT 0) STRICT;
CREATE INDEX group_execution_scope ON group_task_origins(group_id,execution);
CREATE TABLE group_projection_cleanup(runtime_id TEXT PRIMARY KEY) STRICT;
CREATE TABLE group_receipts(actor TEXT NOT NULL, operation_id TEXT NOT NULL, digest TEXT NOT NULL, result TEXT NOT NULL,
 PRIMARY KEY(actor,operation_id)) STRICT;
CREATE TABLE group_files(id TEXT PRIMARY KEY, group_id TEXT NOT NULL REFERENCES native_groups(id) ON DELETE CASCADE,
 message_id TEXT REFERENCES group_messages(id) ON DELETE CASCADE, session_id TEXT NOT NULL, name TEXT NOT NULL,
 size INTEGER NOT NULL, mime TEXT NOT NULL, ciphertext TEXT NOT NULL, created_at INTEGER NOT NULL) STRICT;
CREATE INDEX group_file_message ON group_files(message_id);
`;

// v128. Preserve the historical group schema and its checksum. Existing external members
// keep their cursors and may still see history from before this migration.
const firstMember = `(SELECT m.bot_id FROM group_members m
  JOIN bots b ON b.id=m.bot_id AND b.status='active'
  LEFT JOIN external_bots e ON e.bot_id=m.bot_id
  WHERE m.group_id=native_groups.id ORDER BY e.bot_id IS NOT NULL,m.position,m.bot_id LIMIT 1)`;

export const groupLeadSchema = `
ALTER TABLE native_groups ADD COLUMN lead_bot_id TEXT REFERENCES bots(id);
UPDATE native_groups SET lead_bot_id=${firstMember};
ALTER TABLE group_deliveries ADD COLUMN external_unread INTEGER NOT NULL DEFAULT 0;
UPDATE group_deliveries SET external_unread=1
  WHERE status='running' AND task_id LIKE 'ext:%' AND EXISTS (
    SELECT 1 FROM group_messages m LEFT JOIN external_bot_group_cursors c
      ON c.group_id=m.group_id AND c.bot_id=group_deliveries.bot_id
    WHERE m.id=group_deliveries.message_id AND m.seq>COALESCE(c.read_seq,0)
  );
ALTER TABLE group_messages ADD COLUMN return_pending INTEGER NOT NULL DEFAULT 0;
CREATE INDEX group_pending_returns ON group_messages(seq) WHERE return_pending=1;
UPDATE group_messages SET route=CASE
    WHEN EXISTS(SELECT 1 FROM group_roots r WHERE r.id=root_id AND r.stopped=1)
      OR EXISTS(SELECT 1 FROM native_groups g WHERE g.id=group_id AND g.archived=1) THEN 'stopped'
    ELSE 'manual' END,
    snapshot=NULL,note='旧消息未自动投递，可重新点名'
  WHERE route='pending';

CREATE TABLE group_roots_v128 (
  id TEXT PRIMARY KEY, used INTEGER NOT NULL DEFAULT 0 CHECK(used BETWEEN 0 AND 20),
  stopped INTEGER NOT NULL DEFAULT 0, session_id TEXT NOT NULL, fallback_used INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO group_roots_v128(id,used,stopped,session_id) SELECT id,used,stopped,session_id FROM group_roots;
DROP TABLE group_roots;
ALTER TABLE group_roots_v128 RENAME TO group_roots;
ALTER TABLE group_handoffs RENAME TO group_handoffs_v68;
CREATE TABLE group_handoffs (
  root_id TEXT NOT NULL REFERENCES group_roots(id), sender TEXT NOT NULL, recipient TEXT NOT NULL
) STRICT;
INSERT INTO group_handoffs SELECT root_id,sender,recipient FROM group_handoffs_v68;
DROP TABLE group_handoffs_v68;
CREATE INDEX group_handoff_direction ON group_handoffs(root_id,sender,recipient);

CREATE TRIGGER group_bot_inactive AFTER UPDATE OF status ON bots
WHEN OLD.status='active' AND NEW.status!='active' BEGIN
  UPDATE native_groups SET lead_bot_id=${firstMember},version=version+1 WHERE lead_bot_id=NEW.id;
  UPDATE group_deliveries SET status='stopped' WHERE bot_id=NEW.id AND status IN ('waiting','queued','running');
END;

ALTER TABLE external_bot_group_cursors ADD COLUMN joined_seq INTEGER NOT NULL DEFAULT 0 CHECK(joined_seq>=0);
DELETE FROM external_bot_group_cursors WHERE NOT EXISTS (
  SELECT 1 FROM group_members m WHERE m.bot_id=external_bot_group_cursors.bot_id
    AND m.group_id=external_bot_group_cursors.group_id
);
CREATE TRIGGER group_external_join AFTER INSERT ON group_members
WHEN EXISTS(SELECT 1 FROM external_bots WHERE bot_id=NEW.bot_id) BEGIN
  INSERT INTO external_bot_group_cursors(bot_id,group_id,read_seq,joined_seq)
    SELECT NEW.bot_id,NEW.group_id,COALESCE(MAX(seq),0),COALESCE(MAX(seq),0)
    FROM group_messages WHERE group_id=NEW.group_id;
END;
CREATE TRIGGER group_external_leave AFTER DELETE ON group_members BEGIN
  DELETE FROM external_bot_group_cursors WHERE bot_id=OLD.bot_id AND group_id=OLD.group_id;
END;

CREATE TABLE external_bot_delegations (
  call_id TEXT PRIMARY KEY, bot_id TEXT NOT NULL, sender_id TEXT NOT NULL,
  conversation_id TEXT NOT NULL, session_id TEXT NOT NULL,
  message_id TEXT NOT NULL UNIQUE, message_seq INTEGER NOT NULL,
  reply_id TEXT UNIQUE, created_at INTEGER NOT NULL, closed_at INTEGER,
  UNIQUE(bot_id,message_seq)
) STRICT;
CREATE INDEX external_delegations_open ON external_bot_delegations(bot_id,message_seq) WHERE closed_at IS NULL;
`;

// v131. The session and dispatch labels deliberately survive group deletion. A late
// device event must never turn a former group session into a private or external one.
export const groupDispatchSchema = `
CREATE TABLE group_conversations (
  group_id TEXT NOT NULL REFERENCES native_groups(id) ON DELETE CASCADE,
  bot_id TEXT NOT NULL REFERENCES bots(id), conversation_id TEXT NOT NULL UNIQUE REFERENCES conversations(id),
  through_seq INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(group_id,bot_id)
) STRICT;
ALTER TABLE group_deliveries ADD COLUMN attempt INTEGER NOT NULL DEFAULT 0;
ALTER TABLE group_deliveries ADD COLUMN dispatch_id TEXT;
ALTER TABLE group_deliveries ADD COLUMN dispatch_sent_at INTEGER;
CREATE INDEX group_serial ON group_deliveries(group_id,bot_id,status);
CREATE INDEX group_dispatch_delivery ON group_deliveries(dispatch_id) WHERE dispatch_id IS NOT NULL;
ALTER TABLE native_groups ADD COLUMN dispatch_consent INTEGER CHECK(dispatch_consent IN (0,1));
CREATE TABLE group_dispatch_waits (
  group_id TEXT NOT NULL REFERENCES native_groups(id) ON DELETE CASCADE,
  bot_id TEXT NOT NULL, root_id TEXT NOT NULL, message_id TEXT NOT NULL REFERENCES group_messages(id) ON DELETE CASCADE,
  PRIMARY KEY(group_id,root_id)
) STRICT;
CREATE TRIGGER group_wait_sync AFTER INSERT ON group_dispatch_waits BEGIN
  INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER));
END;
CREATE TRIGGER group_reset_consent AFTER INSERT ON group_members
WHEN EXISTS(SELECT 1 FROM external_bots WHERE bot_id=NEW.bot_id) BEGIN
  UPDATE native_groups SET dispatch_consent=NULL WHERE id=NEW.group_id AND dispatch_consent=1;
END;
CREATE TABLE group_cli_sessions (session_key TEXT PRIMARY KEY, group_id TEXT NOT NULL) STRICT;
CREATE INDEX group_cli_group ON group_cli_sessions(group_id);
-- The device can acknowledge a start after a timeout or Core restart.
ALTER TABLE cli_agent_ops ADD COLUMN group_id TEXT;
CREATE TRIGGER group_cli_started AFTER UPDATE OF session_key ON cli_agent_ops
WHEN NEW.group_id IS NOT NULL AND NEW.status='succeeded' AND NEW.session_key IS NOT NULL BEGIN
  INSERT OR IGNORE INTO group_cli_sessions(session_key,group_id) VALUES(NEW.session_key,NEW.group_id);
END;
-- A worker start may already have succeeded on the device while the scheduler
-- is still recovering its session key from the operation receipt.
CREATE INDEX group_worker_start ON cli_team_dispatches(start_op_id) WHERE start_op_id IS NOT NULL;
CREATE VIEW group_cli_scope AS
  SELECT session_key,group_id FROM group_cli_sessions
  UNION ALL
  SELECT w.session_key,g.group_id FROM cli_team_workers w JOIN cli_team_runs r ON r.id=w.run_id
    JOIN group_cli_sessions g ON g.session_key=r.lead_key WHERE w.session_key IS NOT NULL
  UNION ALL
  SELECT op.session_key,g.group_id FROM cli_agent_ops op JOIN cli_team_dispatches d ON d.start_op_id=op.id
    JOIN cli_team_workers w ON w.id=d.worker_id JOIN cli_team_runs r ON r.id=w.run_id
    JOIN group_cli_sessions g ON g.session_key=r.lead_key WHERE op.status='succeeded' AND op.session_key IS NOT NULL;
ALTER TABLE bot_cli_dispatches ADD COLUMN group_id TEXT;
ALTER TABLE bot_cli_dispatches ADD COLUMN group_root_id TEXT;
ALTER TABLE bot_cli_dispatches ADD COLUMN group_message_id TEXT;
CREATE INDEX group_dispatch_history ON bot_cli_dispatches(group_id,updated_at) WHERE group_id IS NOT NULL;
`;
