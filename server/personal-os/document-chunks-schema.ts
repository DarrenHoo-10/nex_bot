// Migration 137: Generic document chunking, FTS5 chunk search, and per-line chunk vectors
// for long-document passage retrieval without whole-document truncation.
export const documentChunksSchema = `
CREATE TABLE IF NOT EXISTS document_chunks (
  document_id TEXT NOT NULL REFERENCES memory_documents(id) ON DELETE CASCADE,
  chunk_index INTEGER NOT NULL,
  heading_path TEXT NOT NULL DEFAULT '',
  start_line INTEGER NOT NULL,
  end_line INTEGER NOT NULL,
  content TEXT NOT NULL,
  content_hash TEXT NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY(document_id, chunk_index)
) STRICT;
CREATE INDEX IF NOT EXISTS document_chunks_doc_hash ON document_chunks(document_id, content_hash);

CREATE VIRTUAL TABLE IF NOT EXISTS document_chunk_search USING fts5(
  document_id UNINDEXED,
  chunk_index UNINDEXED,
  heading_path,
  content,
  tokenize='trigram'
);

CREATE TABLE IF NOT EXISTS document_chunk_vectors (
  document_id TEXT NOT NULL REFERENCES memory_documents(id) ON DELETE CASCADE,
  chunk_index INTEGER NOT NULL,
  line_index INTEGER NOT NULL,
  model TEXT NOT NULL,
  dims INTEGER NOT NULL,
  vector BLOB NOT NULL,
  line_hash TEXT NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY(document_id, chunk_index, line_index, model)
) STRICT;
CREATE INDEX IF NOT EXISTS document_chunk_vectors_lookup ON document_chunk_vectors(model, dims, document_id);
CREATE INDEX IF NOT EXISTS document_chunk_vectors_hash ON document_chunk_vectors(document_id, model, dims, line_hash);

CREATE TRIGGER IF NOT EXISTS document_chunks_deactivate AFTER UPDATE OF status ON memory_documents
WHEN NEW.status <> 'active' BEGIN
  DELETE FROM document_chunk_vectors WHERE document_id = NEW.id;
  DELETE FROM document_chunk_search WHERE document_id = NEW.id;
  DELETE FROM document_chunks WHERE document_id = NEW.id;
END;

CREATE TRIGGER IF NOT EXISTS document_chunks_delete AFTER DELETE ON memory_documents BEGIN
  DELETE FROM document_chunk_vectors WHERE document_id = OLD.id;
  DELETE FROM document_chunk_search WHERE document_id = OLD.id;
  DELETE FROM document_chunks WHERE document_id = OLD.id;
END;
`;
