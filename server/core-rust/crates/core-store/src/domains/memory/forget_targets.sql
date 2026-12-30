-- Both reads use the same server-created plan. Never expand the client's
-- choice to new matches while the journal is being written.
SELECT 1, id, xmin::text FROM app.bots
 WHERE wid=app.current_wid() AND (id=$1 OR id=ANY($2))
UNION ALL SELECT 2, bot_id, next_seq::text FROM app.inbox
 WHERE wid=app.current_wid() AND bot_id=ANY($2)
UNION ALL SELECT 3, id, xmin::text FROM app.memory_documents
 WHERE wid=app.current_wid() AND id=ANY($3)
UNION ALL SELECT 4, document_id, xmin::text FROM app.memory_content
 WHERE wid=app.current_wid() AND document_id=ANY($3)
UNION ALL SELECT 5, id, xmin::text FROM app.workspace_memories
 WHERE wid=app.current_wid() AND id=ANY($4)
UNION ALL SELECT 6, id, xmin::text FROM app.assistant_memories
 WHERE wid=app.current_wid() AND id=ANY($5)
UNION ALL SELECT 7, topic_id, xmin::text FROM app.assistant_topics
 WHERE wid=app.current_wid() AND topic_id=ANY($5)
UNION ALL SELECT 8, id, xmin::text FROM app.kb_books
 WHERE wid=app.current_wid() AND (id=ANY($6) OR id=ANY($7))
UNION ALL SELECT 9, id, xmin::text FROM app.tasks
 WHERE wid=app.current_wid() AND (id=ANY($8) OR (bot_id=ANY($2) AND ended_at IS NULL))
UNION ALL SELECT 10, id, xmin::text FROM app.message
 WHERE wid=app.current_wid() AND id=ANY($9)
