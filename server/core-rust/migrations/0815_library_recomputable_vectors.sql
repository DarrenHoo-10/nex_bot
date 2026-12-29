-- An embedding is a repeatable computation. Keep the revision and step,
-- never a durable in-flight reservation. Readers treat the former maximum
-- due time as immediately due, including pre-upgrade closed tickets.
CREATE OR REPLACE FUNCTION app.library_reset_embedding() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  NEW.step := 0;
  RETURN NEW;
END $$;
ALTER TABLE app.library_work DROP COLUMN embedding;
-- Immutable historical owner decisions stay in library_closed.
