-- Temporary bridge for isolated tests on the pre-import-kernel branch. Replace this
-- migration with the shared attachments when named sequence columns are available.
CREATE FUNCTION control.g5_number() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE
  value bigint;
  floor_value bigint;
BEGIN
  IF NEW.wid IS DISTINCT FROM app.current_wid() THEN
    RAISE EXCEPTION 'scope' USING ERRCODE='42501';
  END IF;
  PERFORM control.check_writer(NEW.wid);
  CASE TG_ARGV[0]
    WHEN 'id' THEN value := NEW.id;
    WHEN 'seq' THEN value := NEW.seq;
    WHEN 'position' THEN value := NEW.position;
    ELSE value := NEW.legacy_seq;
  END CASE;
  IF value IS NOT NULL THEN
    IF NOT app.importing(NEW.wid) THEN
      RAISE EXCEPTION 'explicit sequence' USING ERRCODE='42501';
    END IF;
  ELSE
    -- The import audit fixes one offset per workspace before any runtime write.
    -- No setval race between a workspace import and another workspace's writers.
    -- Refuse a filtered watermark instead of silently starting below old receipts.
    IF row_security_active('control.import_watermark'::regclass) THEN
      RAISE EXCEPTION 'import watermark inaccessible' USING ERRCODE='42501';
    END IF;
    SELECT next_seq - 1 INTO floor_value FROM control.import_watermark
      WHERE wid=NEW.wid AND source='app."'||TG_TABLE_NAME||'"' ORDER BY next_seq DESC LIMIT 1;
    value := coalesce(floor_value,0) + nextval(TG_ARGV[1]::regclass);
    IF value > 9007199254740991 THEN
      RAISE EXCEPTION 'sequence exhausted' USING ERRCODE='22003';
    END IF;
  END IF;
  CASE TG_ARGV[0]
    WHEN 'id' THEN NEW.id := value;
    WHEN 'seq' THEN NEW.seq := value; NEW.legacy_seq := value;
    WHEN 'position' THEN NEW.position := value;
    ELSE NEW.legacy_seq := value;
  END CASE;
  RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION control.g5_number() FROM PUBLIC;

DO $$
DECLARE
  t text;
  field text;
  counter text;
BEGIN
  FOREACH t IN ARRAY ARRAY['vault_events','auto_approval_log','todo_events',
    'agent_routines','routine_occurrences','agent_jobs','agent_job_reports','job_splits',
    'job_archive_batches','group_members','group_messages','group_deliveries','group_handoffs',
    'group_files','group_dispatch_waits']
  LOOP
    field := CASE WHEN t IN ('auto_approval_log','todo_events') THEN 'id'
                  WHEN t='group_members' THEN 'position'
                  WHEN t='group_messages' THEN 'seq' ELSE 'legacy_seq' END;
    counter := format('control.%I','g5_'||t);
    EXECUTE format('CREATE SEQUENCE %s MAXVALUE 9007199254740991', counter);
    EXECUTE format('CREATE TRIGGER g5_number BEFORE INSERT ON app.%I
      FOR EACH ROW EXECUTE FUNCTION control.g5_number(%L,%L)', t, field, counter);
  END LOOP;
END $$;
