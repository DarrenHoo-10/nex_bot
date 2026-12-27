-- Compression happens during the fenced write. Prefer fast TOAST for new
-- results when the server provides it, without rewriting existing receipts.
DO $$
BEGIN
  IF EXISTS (SELECT FROM pg_settings WHERE name='default_toast_compression' AND 'lz4'=ANY(enumvals)) THEN
    ALTER TABLE app.device_calls ALTER COLUMN result_json SET COMPRESSION lz4;
  END IF;
END $$;
