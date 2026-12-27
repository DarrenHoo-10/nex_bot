-- D27 locks the parent(s) in byte order before its page writes. A bare
-- UPDATE has already taken the tuple lock by the time a row trigger sees
-- OLD and NEW. Never wait for a parent from that position: a conflicting
-- writer must retry from the beginning instead of forming a lock cycle.
CREATE INDEX memory_book_members ON app.memory_documents(wid,book_id,id COLLATE "C") WHERE status='active';
CREATE FUNCTION app.memory_book_member() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF TG_OP<>'INSERT' AND OLD.book_id IS NOT NULL AND OLD.status='active' AND NOT app.importing(OLD.wid) THEN
   PERFORM 1 FROM app.kb_books WHERE wid=OLD.wid AND id=OLD.book_id FOR SHARE NOWAIT;
 END IF;
 IF TG_OP='DELETE' THEN RETURN OLD; END IF;
 IF NEW.book_id IS NULL OR NEW.status<>'active' OR app.importing(NEW.wid) THEN RETURN NEW; END IF;
 -- SHARE also conflicts with NO KEY UPDATE on the book's status.
 PERFORM 1 FROM app.kb_books k WHERE k.wid=NEW.wid AND k.id=NEW.book_id
   AND k.workspace_id=NEW.workspace_id AND k.owner_user_id=NEW.owner_user_id
   AND k.status='active' AND k.scope=NEW.scope AND k.bot_id IS NOT DISTINCT FROM NEW.bot_id
   FOR SHARE NOWAIT;
 IF NOT FOUND THEN RAISE EXCEPTION 'inactive memory book' USING ERRCODE='23503'; END IF;
 RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION app.memory_book_member FROM PUBLIC;
CREATE TRIGGER memory_join_book BEFORE INSERT OR DELETE OR UPDATE OF wid,book_id,status,scope,bot_id,owner_user_id,workspace_id
 ON app.memory_documents FOR EACH ROW EXECUTE FUNCTION app.memory_book_member();

-- Validate against every active member, including hidden pages. A parent
-- update already owns the row; this probe never waits for a child row lock.
CREATE FUNCTION app.memory_book_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF TG_OP='UPDATE' AND (NEW.wid,NEW.id,NEW.status,NEW.scope,NEW.bot_id,NEW.owner_user_id,NEW.workspace_id)
       IS NOT DISTINCT FROM (OLD.wid,OLD.id,OLD.status,OLD.scope,OLD.bot_id,OLD.owner_user_id,OLD.workspace_id)
 THEN RETURN NEW; END IF;
 -- A workspace book's bot is attribution only. D26 increments the version
 -- and timestamp when releasing it. Keep every ownership boundary fixed.
 IF TG_OP='UPDATE' AND OLD.scope='workspace' AND NEW.scope='workspace'
    AND OLD.status='active' AND NEW.status='active'
    AND OLD.bot_id IS NOT NULL AND NEW.bot_id IS NULL
    AND (OLD.wid,OLD.id,OLD.workspace_id,OLD.owner_user_id)
      IS NOT DISTINCT FROM (NEW.wid,NEW.id,NEW.workspace_id,NEW.owner_user_id)
 THEN RETURN NEW; END IF;
 IF EXISTS(SELECT FROM app.memory_documents d WHERE d.wid=OLD.wid AND d.book_id=OLD.id AND d.status='active')
 THEN RAISE EXCEPTION 'book has active memory pages' USING ERRCODE='23503'; END IF;
 IF TG_OP='DELETE' THEN RETURN OLD; END IF;
 RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION app.memory_book_guard FROM PUBLIC;
CREATE TRIGGER memory_keep_active_book BEFORE DELETE OR UPDATE OF wid,id,status,scope,bot_id,owner_user_id,workspace_id
 ON app.kb_books FOR EACH ROW EXECUTE FUNCTION app.memory_book_guard();

-- The child guard and the authorized reader both compare bot_id. Normalize
-- the old attribution after the parent change, in the same transaction.
CREATE FUNCTION app.memory_release_book_pages() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 UPDATE app.memory_documents SET bot_id=NULL
 WHERE wid=NEW.wid AND book_id=NEW.id AND status='active' AND scope='workspace'
   AND workspace_id=NEW.workspace_id AND owner_user_id=NEW.owner_user_id AND bot_id=OLD.bot_id;
 RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION app.memory_release_book_pages() FROM PUBLIC;
CREATE TRIGGER memory_release_book_pages AFTER UPDATE OF bot_id ON app.kb_books
 FOR EACH ROW WHEN (OLD.scope='workspace' AND NEW.scope='workspace'
   AND OLD.status='active' AND NEW.status='active' AND OLD.bot_id IS NOT NULL AND NEW.bot_id IS NULL)
 EXECUTE FUNCTION app.memory_release_book_pages();
