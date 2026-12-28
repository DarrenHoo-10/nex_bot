-- Outbox recovery is shared across jobs and workspace activation. A caller
-- other than runtime.tool can expire a sending claim first. Keep its tool
-- ledger in the very same transaction, preserving the attempt for evidence.
CREATE FUNCTION app.runtime_unknown_tool() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  -- Recovery already holds the outbox row. Never wait behind a concurrent
  -- settlement that has taken the tool row in the normal opposite order.
  PERFORM 1 FROM app.tool_calls c
    WHERE c.wid=NEW.wid AND c.id=NEW.payload_ref AND c.effect_key=NEW.effect_key
      AND c.status='executing' FOR UPDATE NOWAIT;
  IF FOUND THEN
    UPDATE app.tool_calls SET status='unknown',version=version+1
      WHERE wid=NEW.wid AND id=NEW.payload_ref AND effect_key=NEW.effect_key AND status='executing';
  END IF;
  RETURN NULL;
END $$;

CREATE TRIGGER runtime_unknown_tool AFTER UPDATE OF state ON app.outbox FOR EACH ROW
  WHEN (NEW.kind='runtime.tool' AND OLD.state='sending' AND NEW.state='unknown')
  EXECUTE FUNCTION app.runtime_unknown_tool();
