-- Validated business changes only. No source text or assistant replies
-- in queue state. A privacy cut and a replaced flight both discard work.
CREATE TABLE app.library_actions(
  wid uuid NOT NULL REFERENCES control.workspace,
  request_key text NOT NULL CHECK(length(request_key)=64),
  started bigint NOT NULL,
  actions text NOT NULL,
  documents text[] NOT NULL,
  PRIMARY KEY(wid,request_key,started)
);
SELECT control.protect('app.library_actions');
SELECT control.guard('app.library_actions');
CREATE FUNCTION app.library_drop_actions() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP='DELETE' OR OLD.inflight->>'key' IS DISTINCT FROM NEW.inflight->>'key'
     OR OLD.inflight->>'started' IS DISTINCT FROM NEW.inflight->>'started' THEN
    DELETE FROM app.library_actions WHERE wid=OLD.wid AND request_key=OLD.inflight->>'key'
      AND started=(OLD.inflight->>'started')::bigint;
  END IF;
  RETURN NULL;
END $$;
DO $$
DECLARE t regclass;
BEGIN
  FOREACH t IN ARRAY ARRAY['app.matter_state','app.matter_sorting','app.library_sort_wait']::regclass[] LOOP
    EXECUTE format('CREATE TRIGGER library_drop_actions AFTER UPDATE OF inflight OR DELETE ON %s
      FOR EACH ROW WHEN (OLD.inflight->>''prepared''=''true'') EXECUTE FUNCTION app.library_drop_actions()',t);
  END LOOP;
END $$;
CREATE FUNCTION app.library_erase_actions() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  DELETE FROM app.library_actions WHERE wid=NEW.wid;
  RETURN NULL;
END $$;
CREATE TRIGGER library_erase_actions AFTER UPDATE OF privacy_epoch ON app.sync_head
  FOR EACH ROW WHEN (OLD.privacy_epoch IS DISTINCT FROM NEW.privacy_epoch) EXECUTE FUNCTION app.library_erase_actions();
