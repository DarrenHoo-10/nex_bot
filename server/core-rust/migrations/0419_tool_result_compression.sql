-- D04 stores the masked body in the tool ledger when D08 owns the call.
-- As in 0417, prefer fast TOAST compression for new values where available.
DO $$
BEGIN
  IF EXISTS (SELECT FROM pg_settings WHERE name='default_toast_compression' AND 'lz4'=ANY(enumvals)) THEN
    ALTER TABLE app.tool_calls ALTER COLUMN result_json SET COMPRESSION lz4;
  END IF;
END $$;
