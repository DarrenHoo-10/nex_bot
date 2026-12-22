export const matterSchema = `
CREATE TABLE IF NOT EXISTS matter_pages (
  document_id TEXT PRIMARY KEY REFERENCES memory_documents(id) ON DELETE CASCADE,
  project_key TEXT NOT NULL,
  aliases_json TEXT NOT NULL DEFAULT '[]',
  open TEXT NOT NULL DEFAULT '',
  ongoing INTEGER NOT NULL DEFAULT 0 CHECK(ongoing IN (0,1)),
  concluded_at INTEGER NOT NULL,
  turns_json TEXT NOT NULL DEFAULT '[]',
  absorbed_json TEXT NOT NULL DEFAULT '[]',
  auto_version INTEGER NOT NULL,
  edits_json TEXT NOT NULL DEFAULT '{}',
  updated_at INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS matter_ongoing ON matter_pages(project_key,ongoing,concluded_at);
CREATE TABLE IF NOT EXISTS matter_state (
  project_key TEXT PRIMARY KEY,
  covered_until INTEGER NOT NULL DEFAULT 0,
  covered_turn TEXT NOT NULL DEFAULT '',
  failures INTEGER NOT NULL DEFAULT 0,
  next_at INTEGER NOT NULL DEFAULT 0,
  retry_until INTEGER NOT NULL DEFAULT 0,
  retry_turn TEXT NOT NULL DEFAULT '',
  last_error TEXT,
  last_success INTEGER
) STRICT;
CREATE TABLE IF NOT EXISTS matter_vectors (
  document_id TEXT NOT NULL,
  piece INTEGER NOT NULL,
  model TEXT NOT NULL,
  dims INTEGER NOT NULL,
  vector BLOB NOT NULL,
  content_hash TEXT NOT NULL,
  PRIMARY KEY(document_id,piece,model)
) STRICT;
CREATE TRIGGER IF NOT EXISTS matter_clear_vectors AFTER UPDATE OF version,status ON memory_documents
WHEN OLD.version<>NEW.version OR NEW.status<>'active' BEGIN
  DELETE FROM matter_vectors WHERE document_id=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS matter_remove_vectors AFTER DELETE ON memory_documents BEGIN
  DELETE FROM matter_vectors WHERE document_id=OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS matter_clear_legacy_vectors AFTER UPDATE OF version,status ON workspace_memories
WHEN OLD.version<>NEW.version OR NEW.status<>'active' BEGIN
  DELETE FROM matter_vectors WHERE document_id=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS matter_remove_legacy_vectors AFTER DELETE ON workspace_memories BEGIN
  DELETE FROM matter_vectors WHERE document_id=OLD.id;
END;
CREATE TABLE IF NOT EXISTS matter_lookups (
  id TEXT PRIMARY KEY,
  at INTEGER NOT NULL,
  session_key TEXT NOT NULL,
  project_key TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('find','open','source')),
  query TEXT NOT NULL,
  results_json TEXT NOT NULL,
  ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS matter_lookups_at ON matter_lookups(at);
`;
