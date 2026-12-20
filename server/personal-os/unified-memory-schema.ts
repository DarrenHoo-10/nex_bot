// Migration 96: Unified coding/workspace memory pool (`workspace_memories`) and
// LLM Wiki multi-page knowledge base tables (`kb_books`, `kb_links`, incremental
// `memory_documents` columns), plus expanding `memory_vectors.kind` to embed
// `workspace_memory` rows alongside existing memory/episode/document pools.
import type { DatabaseSync } from "node:sqlite";

export const unifiedMemorySchemaSql = `
CREATE TABLE IF NOT EXISTS workspace_memories (
  id TEXT PRIMARY KEY,
  workspace_id TEXT NOT NULL,
  owner_user_id TEXT NOT NULL,
  scope TEXT NOT NULL CHECK (scope IN ('workspace', 'project', 'bot')),
  project_key TEXT,
  bot_id TEXT,
  kind TEXT NOT NULL CHECK (kind IN ('fact', 'decision', 'rule', 'lesson', 'observation')),
  title TEXT NOT NULL DEFAULT '',
  content TEXT NOT NULL,
  tags_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(tags_json) AND json_type(tags_json) = 'array'),
  source_kind TEXT NOT NULL DEFAULT 'cli',
  source_ref TEXT NOT NULL DEFAULT '',
  sensitivity TEXT NOT NULL DEFAULT 'normal' CHECK (sensitivity IN ('normal', 'restricted')),
  status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'superseded', 'deleted')),
  superseded_by TEXT REFERENCES workspace_memories(id),
  version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
  content_hash TEXT NOT NULL CHECK (length(content_hash) = 64),
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  FOREIGN KEY (workspace_id, owner_user_id) REFERENCES memberships(workspace_id, user_id),
  CHECK ((scope != 'project') OR (project_key IS NOT NULL AND length(trim(project_key)) > 0))
) STRICT;

CREATE INDEX IF NOT EXISTS workspace_memories_scope ON workspace_memories(workspace_id, owner_user_id, status, scope, project_key, updated_at DESC);
CREATE INDEX IF NOT EXISTS workspace_memories_hash ON workspace_memories(workspace_id, owner_user_id, scope, project_key, content_hash) WHERE status = 'active';

CREATE VIRTUAL TABLE IF NOT EXISTS workspace_memory_search USING fts5(
  memory_id UNINDEXED,
  project_key UNINDEXED,
  title,
  content,
  tags,
  tokenize='trigram'
);

CREATE TABLE IF NOT EXISTS workspace_memory_versions (
  memory_id TEXT NOT NULL REFERENCES workspace_memories(id),
  version INTEGER NOT NULL CHECK (version > 0),
  title TEXT NOT NULL,
  content TEXT NOT NULL,
  tags_json TEXT NOT NULL CHECK (json_valid(tags_json)),
  content_hash TEXT NOT NULL CHECK (length(content_hash) = 64),
  actor TEXT NOT NULL DEFAULT 'owner',
  created_at INTEGER NOT NULL,
  PRIMARY KEY (memory_id, version)
) STRICT;

CREATE TABLE IF NOT EXISTS kb_books (
  id TEXT PRIMARY KEY,
  workspace_id TEXT NOT NULL,
  owner_user_id TEXT NOT NULL,
  slug TEXT NOT NULL,
  title TEXT NOT NULL,
  description TEXT NOT NULL DEFAULT '',
  scope TEXT NOT NULL DEFAULT 'workspace' CHECK (scope IN ('workspace', 'bot')),
  bot_id TEXT,
  cover TEXT,
  index_document_id TEXT REFERENCES memory_documents(id),
  status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'deleted')),
  version INTEGER NOT NULL DEFAULT 1 CHECK (version > 0),
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  FOREIGN KEY (workspace_id, owner_user_id) REFERENCES memberships(workspace_id, user_id)
) STRICT;

CREATE UNIQUE INDEX IF NOT EXISTS kb_books_active_slug ON kb_books(workspace_id, owner_user_id, slug) WHERE status = 'active';
CREATE INDEX IF NOT EXISTS kb_books_active ON kb_books(workspace_id, owner_user_id, status, updated_at DESC);

CREATE TABLE IF NOT EXISTS kb_links (
  from_document_id TEXT NOT NULL REFERENCES memory_documents(id),
  to_document_id TEXT NOT NULL REFERENCES memory_documents(id),
  book_id TEXT NOT NULL REFERENCES kb_books(id),
  link_text TEXT NOT NULL DEFAULT '',
  kind TEXT NOT NULL DEFAULT 'ref' CHECK (kind IN ('index', 'ref', 'supersedes')),
  PRIMARY KEY (from_document_id, to_document_id, kind)
) STRICT;

CREATE INDEX IF NOT EXISTS kb_links_to ON kb_links(to_document_id);
CREATE INDEX IF NOT EXISTS kb_links_book ON kb_links(book_id);

CREATE TRIGGER IF NOT EXISTS sync_workspace_memories_INSERT AFTER INSERT ON workspace_memories BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;
CREATE TRIGGER IF NOT EXISTS sync_workspace_memories_UPDATE AFTER UPDATE ON workspace_memories BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;
CREATE TRIGGER IF NOT EXISTS sync_workspace_memories_DELETE AFTER DELETE ON workspace_memories BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;
CREATE TRIGGER IF NOT EXISTS sync_kb_books_INSERT AFTER INSERT ON kb_books BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;
CREATE TRIGGER IF NOT EXISTS sync_kb_books_UPDATE AFTER UPDATE ON kb_books BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;
CREATE TRIGGER IF NOT EXISTS sync_kb_books_DELETE AFTER DELETE ON kb_books BEGIN INSERT INTO sync_events(kind,created_at) VALUES('state',CAST(unixepoch('subsec')*1000 AS INTEGER)); END;
`;

const MEMORY_DOC_COLUMNS: ReadonlyArray<readonly [string, string]> = [
  ["book_id", "ALTER TABLE memory_documents ADD COLUMN book_id TEXT REFERENCES kb_books(id);"],
  ["page_slug", "ALTER TABLE memory_documents ADD COLUMN page_slug TEXT;"],
  ["page_order", "ALTER TABLE memory_documents ADD COLUMN page_order INTEGER NOT NULL DEFAULT 0;"],
  ["summary", "ALTER TABLE memory_documents ADD COLUMN summary TEXT NOT NULL DEFAULT '';"],
];

export const memoryVectorsV96Sql = `
CREATE TABLE memory_vectors_v96 (
  kind TEXT NOT NULL CHECK (kind IN ('memory', 'episode', 'document', 'workspace_memory')),
  ref_id TEXT NOT NULL,
  model TEXT NOT NULL,
  dims INTEGER NOT NULL,
  vector BLOB NOT NULL,
  content_hash TEXT NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (kind, ref_id)
) STRICT;
INSERT INTO memory_vectors_v96 SELECT kind, ref_id, model, dims, vector, content_hash, updated_at FROM memory_vectors;
DROP TABLE memory_vectors;
ALTER TABLE memory_vectors_v96 RENAME TO memory_vectors;
`;

export function applyUnifiedMemorySchema(db: DatabaseSync): void {
  db.exec(unifiedMemorySchemaSql);
  const existingCols = new Set(
    (db.prepare("PRAGMA table_info(memory_documents)").all() as Array<{ name: string }>).map((c) => c.name),
  );
  for (const [col, ddl] of MEMORY_DOC_COLUMNS) {
    if (!existingCols.has(col)) db.exec(ddl);
  }
  db.exec("CREATE INDEX IF NOT EXISTS memory_documents_book ON memory_documents(book_id, status, page_order);");
  const vecSql = String(
    (db.prepare("SELECT sql FROM sqlite_master WHERE type='table' AND name='memory_vectors'").get() as { sql?: string } | undefined)?.sql ?? "",
  );
  if (vecSql && !vecSql.includes("'workspace_memory'")) {
    const before = Number((db.prepare("SELECT COUNT(*) n FROM memory_vectors").get() as { n: number }).n);
    db.exec(memoryVectorsV96Sql);
    const after = Number((db.prepare("SELECT COUNT(*) n FROM memory_vectors").get() as { n: number }).n);
    if (after !== before) throw new Error("memory_vectors 迁移校验失败");
  }
}
