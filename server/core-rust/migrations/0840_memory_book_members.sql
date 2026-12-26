-- Writers already hold lock_workflow. Serialize any new active membership
-- with whole-book deletion, including writers using D26 directly.
CREATE INDEX memory_book_members ON app.memory_documents(wid,book_id,id) WHERE status='active';
CREATE FUNCTION app.memory_book_member() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.book_id IS NULL OR NEW.status<>'active' OR app.importing(NEW.wid) THEN RETURN NEW; END IF;
 PERFORM 1 FROM app.kb_books k WHERE k.wid=NEW.wid AND k.id=NEW.book_id
   AND k.workspace_id=NEW.workspace_id AND k.owner_user_id=NEW.owner_user_id
   AND k.status='active' AND k.scope=NEW.scope AND k.bot_id IS NOT DISTINCT FROM NEW.bot_id
   FOR KEY SHARE;
 IF NOT FOUND THEN RAISE EXCEPTION 'inactive memory book' USING ERRCODE='23503'; END IF;
 RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION app.memory_book_member FROM PUBLIC;
CREATE TRIGGER memory_join_book BEFORE INSERT OR UPDATE OF book_id,status ON app.memory_documents
 FOR EACH ROW EXECUTE FUNCTION app.memory_book_member();
