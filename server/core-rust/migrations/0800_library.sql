CREATE TABLE app.kb_books (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  workspace_id text NOT NULL,
  owner_user_id text NOT NULL,
  slug text NOT NULL,
  title text NOT NULL,
  description text NOT NULL,
  scope text NOT NULL,
  bot_id text,
  cover text,
  index_document_id text,
  status text NOT NULL,
  version bigint NOT NULL,
  created_at bigint NOT NULL,
  updated_at bigint NOT NULL,
  project_key text,
  PRIMARY KEY(wid,id),
  CHECK(scope IN ('workspace','bot') AND status IN ('active','deleted') AND version>0)
);

CREATE TABLE app.kb_links (
  wid uuid NOT NULL REFERENCES control.workspace,
  from_document_id text NOT NULL,
  to_document_id text NOT NULL,
  book_id text NOT NULL,
  link_text text NOT NULL,
  kind text NOT NULL,
  PRIMARY KEY(wid,from_document_id,to_document_id,kind),
  CHECK(kind IN ('index','ref','supersedes')), FOREIGN KEY(wid,book_id) REFERENCES app.kb_books
);

CREATE TABLE app.library_settings (
  wid uuid NOT NULL REFERENCES control.workspace,
  id bigint NOT NULL,
  initialized boolean NOT NULL,
  compose_enabled boolean NOT NULL,
  version bigint NOT NULL,
  PRIMARY KEY(wid,id),
  CHECK(id=1)
);

CREATE TABLE app.library_reading (
  wid uuid NOT NULL REFERENCES control.workspace,
  chapter_id text NOT NULL,
  book_id text NOT NULL,
  saved boolean NOT NULL,
  seen_revision text,
  seen_blocks text,
  position_block text,
  position_offset double precision,
  opened_at bigint,
  PRIMARY KEY(wid,chapter_id)
);

CREATE TABLE app.library_drafts (
  wid uuid NOT NULL REFERENCES control.workspace,
  chapter_id text NOT NULL,
  fingerprint text NOT NULL,
  ticket uuid NOT NULL DEFAULT gen_random_uuid(),
  ciphertext text,
  failures bigint NOT NULL,
  next_at bigint NOT NULL,
  PRIMARY KEY(wid,chapter_id)
);

CREATE TABLE app.library_inputs (
  wid uuid NOT NULL REFERENCES control.workspace,
  source text NOT NULL,
  chapter_id text NOT NULL,
  PRIMARY KEY(wid,source,chapter_id),
  FOREIGN KEY(wid,chapter_id) REFERENCES app.library_drafts ON DELETE CASCADE
);

CREATE TABLE app.document_chunks (
  wid uuid NOT NULL REFERENCES control.workspace,
  document_id text NOT NULL,
  chunk_index bigint NOT NULL,
  heading_path text NOT NULL,
  start_line bigint NOT NULL,
  end_line bigint NOT NULL,
  content text NOT NULL,
  content_hash text NOT NULL,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid,document_id,chunk_index)
);

CREATE TABLE app.document_chunk_vectors (
  wid uuid NOT NULL REFERENCES control.workspace,
  document_id text NOT NULL,
  chunk_index bigint NOT NULL,
  line_index bigint NOT NULL,
  model text NOT NULL,
  dims bigint NOT NULL,
  vector bytea NOT NULL,
  line_hash text NOT NULL,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid,document_id,chunk_index,line_index,model),
  CHECK(dims>0 AND octet_length(vector)=4*dims), FOREIGN KEY(wid,document_id,chunk_index) REFERENCES app.document_chunks ON DELETE CASCADE
);

CREATE TABLE app.matter_pages (
  wid uuid NOT NULL REFERENCES control.workspace,
  document_id text NOT NULL,
  project_key text NOT NULL,
  aliases_json text NOT NULL,
  open text NOT NULL,
  ongoing boolean NOT NULL,
  concluded_at bigint NOT NULL,
  turns_json text NOT NULL,
  absorbed_json text NOT NULL,
  auto_version bigint NOT NULL,
  edits_json text NOT NULL,
  updated_at bigint NOT NULL,
  PRIMARY KEY(wid,document_id)
);

CREATE TABLE app.matter_state (
  wid uuid NOT NULL REFERENCES control.workspace,
  project_key text NOT NULL,
  covered_until bigint NOT NULL,
  covered_turn text NOT NULL,
  failures bigint NOT NULL,
  next_at bigint NOT NULL,
  retry_until bigint NOT NULL,
  retry_turn text NOT NULL,
  last_error text,
  last_success bigint,
  PRIMARY KEY(wid,project_key)
);

CREATE TABLE app.matter_vectors (
  wid uuid NOT NULL REFERENCES control.workspace,
  document_id text NOT NULL,
  piece bigint NOT NULL,
  model text NOT NULL,
  dims bigint NOT NULL,
  vector bytea NOT NULL,
  content_hash text NOT NULL,
  PRIMARY KEY(wid,document_id,piece,model),
  CHECK(dims>0 AND octet_length(vector)=4*dims)
);

CREATE TABLE app.matter_lookups (
  wid uuid NOT NULL REFERENCES control.workspace,
  id text NOT NULL,
  at bigint NOT NULL,
  session_key text NOT NULL,
  project_key text NOT NULL,
  kind text NOT NULL,
  query text NOT NULL,
  results_json text NOT NULL,
  ms bigint NOT NULL,
  PRIMARY KEY(wid,id),
  CHECK(kind IN ('find','open','source'))
);

CREATE TABLE app.matter_aliases (
  wid uuid NOT NULL REFERENCES control.workspace,
  project_key text NOT NULL,
  target text NOT NULL,
  PRIMARY KEY(wid,project_key)
);

CREATE TABLE app.matter_sorting (
  wid uuid NOT NULL REFERENCES control.workspace,
  id bigint NOT NULL,
  since bigint NOT NULL,
  failures bigint NOT NULL,
  next_at bigint NOT NULL,
  done_at bigint,
  page_cursor text NOT NULL DEFAULT '',
  PRIMARY KEY(wid,id),
  CHECK(id=1)
);

-- Jobs carry no document text. A new ticket invalidates an outstanding
-- completion even when a sharing change left the document version unchanged.
CREATE TABLE app.library_work (
  wid uuid NOT NULL REFERENCES control.workspace,
  kind text NOT NULL, ref text NOT NULL, ticket uuid NOT NULL DEFAULT gen_random_uuid(),
  due_at bigint NOT NULL DEFAULT 0, failures bigint NOT NULL DEFAULT 0,
  PRIMARY KEY(wid,kind,ref)
);
CREATE INDEX library_work_due ON app.library_work(wid,due_at,kind,ref);
CREATE UNIQUE INDEX kb_books_slug ON app.kb_books(wid,workspace_id,owner_user_id,slug) WHERE status='active';
CREATE INDEX kb_books_live ON app.kb_books(wid,workspace_id,owner_user_id,updated_at DESC) WHERE status='active';
CREATE INDEX kb_books_project ON app.kb_books(wid,project_key,created_at,id);
CREATE INDEX kb_links_to ON app.kb_links(wid,to_document_id);
CREATE INDEX kb_links_book ON app.kb_links(wid,book_id);
CREATE INDEX library_inputs_chapter ON app.library_inputs(wid,chapter_id);
CREATE INDEX library_reading_book ON app.library_reading(wid,book_id);
CREATE INDEX library_drafts_due ON app.library_drafts(wid,next_at) WHERE ciphertext IS NULL;
CREATE INDEX document_chunks_hash ON app.document_chunks(wid,document_id,content_hash);
CREATE INDEX document_vectors_lookup ON app.document_chunk_vectors(wid,model,dims,document_id);
CREATE INDEX matter_ongoing ON app.matter_pages(wid,project_key,ongoing,concluded_at);
CREATE INDEX matter_lookups_at ON app.matter_lookups(wid,at,id);
CREATE INDEX matter_next ON app.matter_state(wid,next_at,last_success);
CREATE INDEX matter_vector_lookup ON app.matter_vectors(wid,model,dims,document_id);

DO $$
DECLARE t regclass;
BEGIN
  FOREACH t IN ARRAY ARRAY[
    'app.kb_books',
    'app.kb_links',
    'app.library_settings',
    'app.library_reading',
    'app.library_drafts',
    'app.library_inputs',
    'app.document_chunks',
    'app.document_chunk_vectors',
    'app.matter_pages',
    'app.matter_state',
    'app.matter_vectors',
    'app.matter_lookups',
    'app.matter_aliases',
    'app.matter_sorting',
    'app.library_work'
  ]::regclass[] LOOP
    PERFORM control.protect(t);
    PERFORM control.guard(t);
    EXECUTE format('CREATE TRIGGER library_state AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
  END LOOP;
END $$;

-- Deferred cross-domain FKs, always include wid:
-- kb_books(workspace_id,owner_user_id) -> memberships(workspace_id,user_id)
-- kb_books(index_document_id) -> memory_documents(id) DEFERRABLE
-- memory_documents(book_id) -> kb_books(id) DEFERRABLE
-- kb_links(from_document_id), kb_links(to_document_id) -> memory_documents(id)
-- document_chunks(document_id), matter_pages(document_id) -> memory_documents(id) ON DELETE CASCADE
-- matter_vectors may also reference workspace_memories and cannot use this FK.

SELECT control.register_bot_table('app.kb_books','清理','D26 清除私有书和索引，共用知识只解除引用');
