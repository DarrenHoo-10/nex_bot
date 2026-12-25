/**
 * Which documents the owner opened to which group chat (memory-shares.ts). A document that is deleted or
 * forgotten loses its grants, whichever path removed it.
 */
export const memorySharesSchema = `
CREATE TABLE IF NOT EXISTS memory_document_shares (
  document_id TEXT NOT NULL REFERENCES memory_documents(id) ON DELETE CASCADE,
  channel TEXT NOT NULL,
  app_id TEXT NOT NULL,
  chat_id TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY(document_id, channel, app_id, chat_id)
) STRICT;
CREATE INDEX IF NOT EXISTS memory_document_shares_group ON memory_document_shares(channel, app_id, chat_id);
CREATE TRIGGER IF NOT EXISTS memory_document_shares_removed AFTER UPDATE OF status ON memory_documents WHEN NEW.status<>'active'
BEGIN DELETE FROM memory_document_shares WHERE document_id=NEW.id; END;
`;
/** How the group uses the document: its whole text, or as a list of phrases of which the fitting ones are picked (phrase-recall.ts). */
export const memoryShareUsageSchema = "ALTER TABLE memory_document_shares ADD COLUMN usage TEXT NOT NULL DEFAULT 'full' CHECK (usage IN ('full','phrases'));";
