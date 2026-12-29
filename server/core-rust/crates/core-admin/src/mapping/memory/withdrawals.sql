-- Resolve identifiers only. Never copy bodies into the suppression set.
INSERT OR IGNORE INTO temp.d27_hidden
 SELECT 'episode',id FROM main.conversation_episodes
 WHERE bot_id IN (SELECT id FROM temp.d27_hidden WHERE kind='bot')
    OR EXISTS (SELECT 1 FROM json_each(refs_json) r
       WHERE (CASE WHEN r.type='object' THEN json_extract(r.value,'$.id') ELSE r.value END)
         IN (SELECT id FROM temp.d27_hidden WHERE kind='msg'));
INSERT OR IGNORE INTO temp.d27_hidden
 SELECT 'msg','episode:'||id FROM temp.d27_hidden WHERE kind='episode';
INSERT OR IGNORE INTO temp.d27_hidden
 SELECT 'memory',topic_id FROM main.assistant_topics
 WHERE owner='bot' AND role='container' AND bot_id IN (SELECT id FROM temp.d27_hidden WHERE kind='bot');

WITH RECURSIVE
 originals AS (
    SELECT id,refs_json FROM main.assistant_memories
    UNION ALL SELECT id,refs_json FROM main.assistant_memory_versions
 ), links(src,dst) AS (
    SELECT memory_id,topic_id FROM main.assistant_topic_evidence
    UNION ALL SELECT topic_id,parent_id FROM main.assistant_topics WHERE parent_id IS NOT NULL
 ), lost(id) AS (
    SELECT id FROM temp.d27_hidden WHERE kind='memory'
    UNION SELECT o.id FROM originals o,json_each(o.refs_json) r
      WHERE (CASE WHEN r.type='object' THEN json_extract(r.value,'$.id') ELSE r.value END)
        IN (SELECT id FROM temp.d27_hidden WHERE kind='msg')
    UNION SELECT l.dst FROM lost a JOIN links l ON l.src=a.id
 )
INSERT OR IGNORE INTO temp.d27_hidden SELECT 'memory',id FROM lost;

WITH RECURSIVE
 links(src,dst) AS (
    SELECT id,superseded_by FROM main.workspace_memories WHERE superseded_by IS NOT NULL
    UNION ALL SELECT superseded_by,id FROM main.workspace_memories WHERE superseded_by IS NOT NULL
 ), lost(id) AS (
    SELECT id FROM temp.d27_hidden WHERE kind='note'
    UNION SELECT n.id FROM main.workspace_memories n
     WHERE n.source_ref LIKE 'doc:%' AND NOT EXISTS (
        SELECT 1 FROM main.memory_documents d WHERE d.status='active'
         AND (n.source_ref='doc:'||d.id OR substr(n.source_ref,1,length(d.id)+5)='doc:'||d.id||':')
         AND NOT EXISTS (SELECT 1 FROM temp.d27_hidden h WHERE h.kind='doc' AND h.id=d.id))
    UNION SELECT l.dst FROM lost n JOIN links l ON l.src=n.id
 )
INSERT OR IGNORE INTO temp.d27_hidden SELECT 'note',id FROM lost;
