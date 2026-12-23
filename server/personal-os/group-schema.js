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
