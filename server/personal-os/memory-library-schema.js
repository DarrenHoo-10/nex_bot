// A workspace database has one owner. Reading state contains only opaque anchors, never excerpts.
const inputs = [
    ["assistant_memories", "memory", "id", "content,title,refs_json,status,sensitivity,asserted_by,bot_id"],
    ["assistant_topics", "memory", "topic_id", "owner,sensitivity,maintainer,role"],
    ["assistant_topic_evidence", "memory", "topic_id", "topic_id,memory_id", true],
    ["user_topic_access", "memory", "topic_id", "role,principal,topic_id", true],
    ["memory_documents", "document", "id", "status,scope,bot_id,title,source_json"],
    ["memory_content", "document", "document_id", "content"],
    ["agent_messages", "message", "id", "deleted_at,content,role,conversation_id,bot_id"],
    ["conversation_episodes", "episode", "id", "title,summary,open_items,detail_json,brief,conversation_id,bot_id"],
    ["conversations", "conversation", "id", "status"],
    ["bots", "bot", "id", "status"],
];
// Deletion review can be deferred while memory is off. Its source must stop supporting a draft in the same transaction.
const invalidate = inputs.flatMap(([table, kind, key, fields, onInsert]) => ["DELETE", `UPDATE OF ${fields}`, ...(onInsert ? ["INSERT"] : [])].map(op => {
    const ref = `'${kind}:' || ${op === "INSERT" ? "NEW" : "OLD"}.${key}`;
    // Appending a new decision does not revoke older ones. Changed chapters still require a matching fingerprint.
    const changed = table === "memory_content"
        ? "substr(NEW.content,1,length(OLD.content)) IS NOT OLD.content"
        : fields.split(",").map(field => `OLD.${field} IS NOT NEW.${field}`).join(" OR ");
    return `CREATE TRIGGER library_${table}_${op.split(" ")[0]} AFTER ${op} ON ${table}
      WHEN EXISTS (SELECT 1 FROM library_inputs WHERE source=${ref}) ${op.startsWith("UPDATE") ? `AND (${changed})` : ""} BEGIN
      DELETE FROM library_drafts WHERE chapter_id IN (SELECT chapter_id FROM library_inputs WHERE source=${ref});
    END;`;
})).join("\n");
export const memoryLibrarySchema = `
CREATE TABLE library_settings(
 id INTEGER PRIMARY KEY CHECK(id=1), initialized INTEGER NOT NULL DEFAULT 0,
 compose_enabled INTEGER NOT NULL DEFAULT 0, version INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO library_settings(id) VALUES(1);
CREATE TABLE library_reading(
 chapter_id TEXT PRIMARY KEY, book_id TEXT NOT NULL, saved INTEGER NOT NULL DEFAULT 0,
 seen_revision TEXT, seen_blocks TEXT, position_block TEXT, position_offset REAL, opened_at INTEGER
) STRICT;
CREATE TABLE library_drafts(
 chapter_id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, ciphertext TEXT,
 failures INTEGER NOT NULL, next_at INTEGER NOT NULL
) STRICT;
CREATE TABLE library_inputs(
 source TEXT NOT NULL, chapter_id TEXT NOT NULL REFERENCES library_drafts(chapter_id) ON DELETE CASCADE,
 PRIMARY KEY(source,chapter_id)
) STRICT;
CREATE INDEX library_inputs_chapter ON library_inputs(chapter_id);
${invalidate}
`;
