CREATE FUNCTION app.current_wid() RETURNS uuid
  LANGUAGE sql STABLE AS
  $$ SELECT nullif(current_setting('app.wid',true),'')::uuid $$;
DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['inbox','message','input_receipt',
                            'sync_head','sync_event','outbox'] LOOP
    EXECUTE format('ALTER TABLE app.%I ENABLE ROW LEVEL SECURITY',t);
    EXECUTE format('ALTER TABLE app.%I FORCE ROW LEVEL SECURITY',t);
    EXECUTE format('CREATE POLICY tenant ON app.%I USING (wid=app.current_wid())
                    WITH CHECK (wid=app.current_wid())',t);
  END LOOP;
END $$;
