-- Validated business changes only. No source text or assistant replies
-- in queue state. A privacy cut and a replaced flight both discard work.
CREATE TABLE app.library_actions(
  wid uuid NOT NULL REFERENCES control.workspace,
  request_key text NOT NULL CHECK(length(request_key)=64),
  started bigint NOT NULL,
  actions text NOT NULL,
  documents text[] NOT NULL,
  turns text[] NOT NULL DEFAULT '{}',
  PRIMARY KEY(wid,request_key,started)
);
SELECT control.protect('app.library_actions');
SELECT control.guard('app.library_actions');
CREATE FUNCTION app.library_drop_actions() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP='DELETE' OR NEW.inflight->>'prepared' IS DISTINCT FROM 'true'
     OR OLD.inflight->>'key' IS DISTINCT FROM NEW.inflight->>'key'
     OR OLD.inflight->>'started' IS DISTINCT FROM NEW.inflight->>'started' THEN
    DELETE FROM app.library_actions WHERE wid=OLD.wid AND request_key=OLD.inflight->>'key'
      AND started=(OLD.inflight->>'started')::bigint
      AND NOT EXISTS (
        SELECT FROM (
          SELECT inflight FROM app.matter_state WHERE wid=OLD.wid AND inflight<>'{}'
          UNION ALL SELECT inflight FROM app.matter_sorting WHERE wid=OLD.wid
          UNION ALL SELECT inflight FROM app.library_sort_wait WHERE wid=OLD.wid
        ) refs
        WHERE refs.inflight->>'prepared'='true'
          AND refs.inflight->>'key'=OLD.inflight->>'key'
          AND refs.inflight->>'started'=OLD.inflight->>'started'
      );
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

-- Cascading session removal deletes the associated turns too. Never wait
-- for another round in the folder before erasing the derived draft.
CREATE FUNCTION app.library_erase_turns() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
  w uuid := app.current_wid();
  gone text[];
  refs text[];
BEGIN
  SELECT array_agg(DISTINCT turn_id),array_agg('cli:'||session_key||':'||turn_id)
    INTO gone,refs FROM removed_turns WHERE wid=w;
  IF gone IS NOT NULL THEN
    -- Older flights have only a bare turn_id. New plans use the same
    -- session-qualified reference as D25 and D27.
    DELETE FROM app.library_actions WHERE wid=w AND (turns && refs OR turns && gone);
    UPDATE app.matter_state SET inflight='{}',next_at=0,last_error=NULL
      WHERE wid=w AND inflight<>'{}' AND
        CASE WHEN inflight ? 'turn_refs' THEN (inflight->'turn_refs') ?| refs
             ELSE (inflight->'turn_ids') ?| gone END;
  END IF;
  RETURN NULL;
END $$;
CREATE TRIGGER library_erase_turns AFTER DELETE ON app.cli_agent_turns
  REFERENCING OLD TABLE AS removed_turns FOR EACH STATEMENT EXECUTE FUNCTION app.library_erase_turns();
