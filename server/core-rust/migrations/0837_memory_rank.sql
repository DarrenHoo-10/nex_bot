-- Separate dense-key pages and lexical postings. Joining them before
-- ranking would require returning full text for every embedding.
CREATE INDEX memory_vector_page ON app.memory_vectors(wid,kind,model,dims,ref_id);
CREATE INDEX memory_matter_page ON app.matter_vectors(wid,model,dims,document_id,piece);
CREATE INDEX memory_auto_page ON app.assistant_memories(wid,legacy_seq) WHERE status='active' AND kind='topic';
ALTER TABLE app.assistant_memory_migrations ADD COLUMN scan_after bigint NOT NULL DEFAULT 0;

CREATE TRIGGER index_matter AFTER INSERT OR UPDATE OF aliases_json OR DELETE ON app.matter_pages
 FOR EACH ROW EXECUTE FUNCTION app.index_memory('matter','document_id','aliases_json');
CREATE TRIGGER index_summary AFTER INSERT OR UPDATE OF summary,status OR DELETE ON app.memory_documents
 FOR EACH ROW EXECUTE FUNCTION app.index_memory('summary','id','summary');
CREATE TRIGGER index_alias AFTER INSERT OR UPDATE OF aliases_json,anchor OR DELETE ON app.assistant_topics
 FOR EACH ROW EXECUTE FUNCTION app.index_memory('topic-alias','topic_id','aliases_json','anchor');
