export const externalBotSchema = `
CREATE TABLE IF NOT EXISTS external_bots (
  bot_id TEXT PRIMARY KEY REFERENCES bots(id),
  workspace_id TEXT NOT NULL,
  owner_user_id TEXT NOT NULL,
  platform TEXT NOT NULL CHECK(platform IN ('grok','muse','dot')),
  token_hash TEXT NOT NULL UNIQUE CHECK(length(token_hash) = 64),
  intro TEXT NOT NULL DEFAULT '',
  linked_device_id TEXT REFERENCES devices(id) ON DELETE SET NULL,
  wake_url TEXT,
  wake_secret_enc TEXT,
  pending_secret_enc TEXT,
  wake_signature_header TEXT NOT NULL DEFAULT 'x-hub-signature-256',
  wake_status TEXT NOT NULL DEFAULT 'none' CHECK(wake_status IN ('none','active','failed','disabled')),
  wake_error TEXT,
  wake_failures INTEGER NOT NULL DEFAULT 0 CHECK(wake_failures >= 0),
  last_wake_at INTEGER,
  checkin_every_minutes INTEGER,
  last_seen_at INTEGER,
  signal_key_hash TEXT CHECK(signal_key_hash IS NULL OR length(signal_key_hash) = 64),
  signal_last_seen_at INTEGER,
  inbox_read_seq INTEGER NOT NULL DEFAULT 0 CHECK(inbox_read_seq >= 0),
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS external_bots_device ON external_bots(linked_device_id) WHERE linked_device_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS external_bots_signal_key ON external_bots(signal_key_hash) WHERE signal_key_hash IS NOT NULL;
CREATE INDEX IF NOT EXISTS external_bots_scope ON external_bots(workspace_id, owner_user_id);

CREATE TABLE IF NOT EXISTS external_bot_group_cursors (
  bot_id TEXT NOT NULL REFERENCES external_bots(bot_id) ON DELETE CASCADE,
  group_id TEXT NOT NULL REFERENCES native_groups(id) ON DELETE CASCADE,
  read_seq INTEGER NOT NULL DEFAULT 0 CHECK(read_seq >= 0),
  PRIMARY KEY(bot_id, group_id)
) STRICT;

CREATE TABLE IF NOT EXISTS external_bot_pairing_codes (
  code_hash TEXT PRIMARY KEY CHECK(length(code_hash) = 64),
  workspace_id TEXT NOT NULL,
  owner_user_id TEXT NOT NULL,
  platform TEXT NOT NULL CHECK(platform IN ('grok','muse','dot')),
  display_name TEXT NOT NULL DEFAULT '',
  rebind_bot_id TEXT,
  status TEXT NOT NULL CHECK(status IN ('pending','paired','expired')),
  paired_bot_id TEXT,
  paired_device_id TEXT,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS external_bot_pairing_expiry ON external_bot_pairing_codes(status, expires_at);

CREATE TRIGGER IF NOT EXISTS sync_external_bots_INSERT AFTER INSERT ON external_bots BEGIN
  INSERT INTO sync_events(kind, created_at) VALUES('state', CAST(unixepoch('subsec') * 1000 AS INTEGER));
END;
CREATE TRIGGER IF NOT EXISTS sync_external_bots_UPDATE AFTER UPDATE OF intro, linked_device_id, wake_status, wake_error, last_wake_at, checkin_every_minutes, last_seen_at, signal_last_seen_at ON external_bots BEGIN
  INSERT INTO sync_events(kind, created_at) VALUES('state', CAST(unixepoch('subsec') * 1000 AS INTEGER));
END;
CREATE TRIGGER IF NOT EXISTS sync_external_bots_DELETE AFTER DELETE ON external_bots BEGIN
  INSERT INTO sync_events(kind, created_at) VALUES('state', CAST(unixepoch('subsec') * 1000 AS INTEGER));
END;
`;

export const externalBotSignalMigration = `
ALTER TABLE external_bots ADD COLUMN signal_key_hash TEXT CHECK(signal_key_hash IS NULL OR length(signal_key_hash) = 64);
ALTER TABLE external_bots ADD COLUMN signal_last_seen_at INTEGER;
CREATE UNIQUE INDEX IF NOT EXISTS external_bots_signal_key ON external_bots(signal_key_hash) WHERE signal_key_hash IS NOT NULL;
DROP TRIGGER IF EXISTS sync_external_bots_UPDATE;
CREATE TRIGGER sync_external_bots_UPDATE AFTER UPDATE OF intro, linked_device_id, wake_status, wake_error, last_wake_at, checkin_every_minutes, last_seen_at, signal_last_seen_at ON external_bots BEGIN
  INSERT INTO sync_events(kind, created_at) VALUES('state', CAST(unixepoch('subsec') * 1000 AS INTEGER));
END;
`;

export const externalBotDotPlatformMigration = `
CREATE TABLE external_bots_v122 (
  bot_id TEXT PRIMARY KEY REFERENCES bots(id),
  workspace_id TEXT NOT NULL,
  owner_user_id TEXT NOT NULL,
  platform TEXT NOT NULL CHECK(platform IN ('grok','muse','dot')),
  token_hash TEXT NOT NULL UNIQUE CHECK(length(token_hash) = 64),
  intro TEXT NOT NULL DEFAULT '',
  linked_device_id TEXT REFERENCES devices(id) ON DELETE SET NULL,
  wake_url TEXT,
  wake_secret_enc TEXT,
  pending_secret_enc TEXT,
  wake_signature_header TEXT NOT NULL DEFAULT 'x-hub-signature-256',
  wake_status TEXT NOT NULL DEFAULT 'none' CHECK(wake_status IN ('none','active','failed','disabled')),
  wake_error TEXT,
  wake_failures INTEGER NOT NULL DEFAULT 0 CHECK(wake_failures >= 0),
  last_wake_at INTEGER,
  checkin_every_minutes INTEGER,
  last_seen_at INTEGER,
  signal_key_hash TEXT CHECK(signal_key_hash IS NULL OR length(signal_key_hash) = 64),
  signal_last_seen_at INTEGER,
  inbox_read_seq INTEGER NOT NULL DEFAULT 0 CHECK(inbox_read_seq >= 0),
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
) STRICT;
INSERT INTO external_bots_v122 (
  bot_id, workspace_id, owner_user_id, platform, token_hash, intro, linked_device_id,
  wake_url, wake_secret_enc, pending_secret_enc, wake_signature_header, wake_status,
  wake_error, wake_failures, last_wake_at, checkin_every_minutes, last_seen_at,
  signal_key_hash, signal_last_seen_at, inbox_read_seq, created_at, updated_at
)
SELECT
  bot_id, workspace_id, owner_user_id, platform, token_hash, intro, linked_device_id,
  wake_url, wake_secret_enc, pending_secret_enc, wake_signature_header, wake_status,
  wake_error, wake_failures, last_wake_at, checkin_every_minutes, last_seen_at,
  signal_key_hash, signal_last_seen_at, inbox_read_seq, created_at, updated_at
FROM external_bots;
DROP TABLE external_bots;
ALTER TABLE external_bots_v122 RENAME TO external_bots;
CREATE UNIQUE INDEX external_bots_device ON external_bots(linked_device_id) WHERE linked_device_id IS NOT NULL;
CREATE UNIQUE INDEX external_bots_signal_key ON external_bots(signal_key_hash) WHERE signal_key_hash IS NOT NULL;
CREATE INDEX external_bots_scope ON external_bots(workspace_id, owner_user_id);
CREATE TRIGGER sync_external_bots_INSERT AFTER INSERT ON external_bots BEGIN
  INSERT INTO sync_events(kind, created_at) VALUES('state', CAST(unixepoch('subsec') * 1000 AS INTEGER));
END;
CREATE TRIGGER sync_external_bots_UPDATE AFTER UPDATE OF intro, linked_device_id, wake_status, wake_error, last_wake_at, checkin_every_minutes, last_seen_at, signal_last_seen_at ON external_bots BEGIN
  INSERT INTO sync_events(kind, created_at) VALUES('state', CAST(unixepoch('subsec') * 1000 AS INTEGER));
END;
CREATE TRIGGER sync_external_bots_DELETE AFTER DELETE ON external_bots BEGIN
  INSERT INTO sync_events(kind, created_at) VALUES('state', CAST(unixepoch('subsec') * 1000 AS INTEGER));
END;

CREATE TABLE external_bot_pairing_codes_v122 (
  code_hash TEXT PRIMARY KEY CHECK(length(code_hash) = 64),
  workspace_id TEXT NOT NULL,
  owner_user_id TEXT NOT NULL,
  platform TEXT NOT NULL CHECK(platform IN ('grok','muse','dot')),
  display_name TEXT NOT NULL DEFAULT '',
  rebind_bot_id TEXT,
  status TEXT NOT NULL CHECK(status IN ('pending','paired','expired')),
  paired_bot_id TEXT,
  paired_device_id TEXT,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL
) STRICT;
INSERT INTO external_bot_pairing_codes_v122 (
  code_hash, workspace_id, owner_user_id, platform, display_name, rebind_bot_id,
  status, paired_bot_id, paired_device_id, created_at, expires_at
)
SELECT
  code_hash, workspace_id, owner_user_id, platform, display_name, rebind_bot_id,
  status, paired_bot_id, paired_device_id, created_at, expires_at
FROM external_bot_pairing_codes;
DROP TABLE external_bot_pairing_codes;
ALTER TABLE external_bot_pairing_codes_v122 RENAME TO external_bot_pairing_codes;
CREATE INDEX external_bot_pairing_expiry ON external_bot_pairing_codes(status, expires_at);
`;
