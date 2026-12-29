-- The tool ledger is the sole owner of device result bodies.
-- Prefer fast TOAST compression for new values where available.
DO $$
BEGIN
  IF EXISTS (SELECT FROM pg_settings WHERE name='default_toast_compression' AND 'lz4'=ANY(enumvals)) THEN
    ALTER TABLE app.tool_calls ALTER COLUMN result_json SET COMPRESSION lz4;
  END IF;
END $$;
