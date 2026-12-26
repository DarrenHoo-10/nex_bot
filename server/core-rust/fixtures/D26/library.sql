-- Synthetic legacy workspace. Cross-domain references are exercised in integration.
CREATE TABLE kb_books(id TEXT PRIMARY KEY, workspace_id TEXT,owner_user_id TEXT,slug TEXT,title TEXT,description TEXT,scope TEXT,bot_id TEXT,cover TEXT,index_document_id TEXT,status TEXT,version INTEGER,created_at INTEGER,updated_at INTEGER,project_key TEXT);
CREATE TABLE kb_links(from_document_id TEXT,to_document_id TEXT,book_id TEXT,link_text TEXT,kind TEXT,PRIMARY KEY(from_document_id,to_document_id,kind));
CREATE TABLE library_settings(id INTEGER PRIMARY KEY,initialized INTEGER,compose_enabled INTEGER,version INTEGER);
CREATE TABLE library_reading(chapter_id TEXT PRIMARY KEY,book_id TEXT,saved INTEGER,seen_revision TEXT,seen_blocks TEXT,position_block TEXT,position_offset REAL,opened_at INTEGER);
CREATE TABLE library_drafts(chapter_id TEXT PRIMARY KEY,fingerprint TEXT,ciphertext TEXT,failures INTEGER,next_at INTEGER);
CREATE TABLE library_inputs(source TEXT,chapter_id TEXT,PRIMARY KEY(source,chapter_id));
CREATE TABLE document_chunks(document_id TEXT,chunk_index INTEGER,heading_path TEXT,start_line INTEGER,end_line INTEGER,content TEXT,content_hash TEXT,updated_at INTEGER,PRIMARY KEY(document_id,chunk_index));
CREATE VIRTUAL TABLE document_chunk_search USING fts5(document_id UNINDEXED,chunk_index UNINDEXED,heading_path,content,tokenize='trigram');
CREATE TABLE document_chunk_vectors(document_id TEXT,chunk_index INTEGER,line_index INTEGER,model TEXT,dims INTEGER,vector BLOB,line_hash TEXT,updated_at INTEGER,PRIMARY KEY(document_id,chunk_index,line_index,model));
CREATE TABLE matter_pages(document_id TEXT PRIMARY KEY,project_key TEXT,aliases_json TEXT,open TEXT,ongoing INTEGER,concluded_at INTEGER,turns_json TEXT,absorbed_json TEXT,auto_version INTEGER,edits_json TEXT,updated_at INTEGER);
CREATE TABLE matter_state(project_key TEXT PRIMARY KEY,covered_until INTEGER,covered_turn TEXT,failures INTEGER,next_at INTEGER,retry_until INTEGER,retry_turn TEXT,last_error TEXT,last_success INTEGER);
CREATE TABLE matter_vectors(document_id TEXT,piece INTEGER,model TEXT,dims INTEGER,vector BLOB,content_hash TEXT,PRIMARY KEY(document_id,piece,model));
CREATE TABLE matter_lookups(id TEXT PRIMARY KEY,at INTEGER,session_key TEXT,project_key TEXT,kind TEXT,query TEXT,results_json TEXT,ms INTEGER);
CREATE TABLE matter_aliases(project_key TEXT PRIMARY KEY,target TEXT);
CREATE TABLE matter_sorting(id INTEGER PRIMARY KEY,since INTEGER,failures INTEGER,next_at INTEGER,done_at INTEGER);
INSERT INTO kb_books VALUES('b','w','local-owner','book','示例','说明','workspace',NULL,'work','i','active',1,1,1,'demo');
INSERT INTO kb_links VALUES('i','p','b','示例','index');
INSERT INTO library_settings VALUES(1,1,1,2);
INSERT INTO library_reading VALUES('c','b',1,'rev','["block"]','block',0.25,1);
INSERT INTO library_drafts VALUES('c','fp',NULL,1,20);
INSERT INTO library_inputs VALUES('document:p','c');
INSERT INTO document_chunks VALUES('p',0,'标题',2,2,'样例文本','sample',1);
INSERT INTO document_chunk_search VALUES('p',0,'标题','样例文本');
INSERT INTO document_chunk_vectors VALUES('p',0,0,'demo',2,x'0000803f00000000','sample',1);
INSERT INTO matter_pages VALUES('p','demo','[]','',0,1234,'[]','[]',1,'{}',1234);
INSERT INTO matter_state VALUES('demo',1234,'turn',0,0,0,'',NULL,1234);
INSERT INTO matter_vectors VALUES('p',0,'demo',2,x'0000803f00000000','sample');
INSERT INTO matter_aliases VALUES('a','demo');
INSERT INTO matter_sorting VALUES(1,1,0,0,NULL);

-- The old schema checked only document_id. Orphans and damaged derived
-- vectors must not prevent the rest of the snapshot from being imported.
INSERT INTO document_chunk_vectors VALUES('p',1,0,'demo',1,x'0000803f','orphan',1);
INSERT INTO document_chunk_vectors VALUES('p',0,1,'demo',1,x'00000000','zero',1);
INSERT INTO document_chunk_vectors VALUES('p',0,2,'demo',1,x'0000c07f','nan',1);
INSERT INTO document_chunk_vectors VALUES('p',0,3,'demo',2,x'0000803f','short',1);
