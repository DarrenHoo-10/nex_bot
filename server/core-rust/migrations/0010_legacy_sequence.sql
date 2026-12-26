-- Sequence objects are private. Runtime roles can consume a value only via
-- the trigger on a guarded table, and cannot setval or read another wid's head.
CREATE TABLE control.legacy_sequence (
  wid uuid REFERENCES control.workspace,
  target regclass,
  counter regclass NOT NULL UNIQUE,
  PRIMARY KEY (wid,target)
);
REVOKE ALL ON control.legacy_sequence FROM PUBLIC;

-- Also used by the migration owner for an empty, newly created workspace.
-- CREATE SEQUENCE is transactional. Never reset an existing sequence on retry.
CREATE FUNCTION control.init_legacy_seq(w uuid,t regclass,first_no bigint DEFAULT 1)
RETURNS void LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
DECLARE counter_name text := 'legacy_' || replace(gen_random_uuid()::text,'-','');
BEGIN
  IF first_no IS NULL OR first_no < 1 OR NOT EXISTS (
    SELECT FROM pg_class WHERE oid=t AND relnamespace='app'::regnamespace AND relkind='r'
  ) THEN RAISE EXCEPTION 'invalid legacy sequence'; END IF;
  EXECUTE format('CREATE SEQUENCE control.%I AS bigint START WITH %s CACHE 1 NO CYCLE',
                 counter_name, first_no);
  INSERT INTO control.legacy_sequence(wid,target,counter)
    VALUES(w,t,format('control.%I',counter_name)::regclass);
END $$;

CREATE FUNCTION control.assign_legacy_seq() RETURNS trigger LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE seq_id regclass;
BEGIN
  IF NEW.wid IS DISTINCT FROM app.current_wid() THEN
    RAISE EXCEPTION 'wrong workspace' USING ERRCODE='42501';
  END IF;
  -- control.guard checks the import batch at statement entry. Explicit
  -- imported values include zero and negative rowids.
  IF app.importing(NEW.wid) THEN RETURN NEW; END IF;
  PERFORM control.check_writer(NEW.wid);
  IF TG_OP='UPDATE' AND NEW.legacy_seq IS NOT DISTINCT FROM OLD.legacy_seq THEN
    RETURN NEW;
  END IF;
  IF NEW.legacy_seq IS NOT NULL THEN
    RAISE EXCEPTION 'explicit legacy sequence' USING ERRCODE='42501';
  END IF;
  SELECT counter INTO STRICT seq_id FROM control.legacy_sequence
    WHERE wid=NEW.wid AND target=TG_RELID;
  NEW.legacy_seq := nextval(seq_id);
  RETURN NEW;
END $$;

-- Sealing happens after all per-table audits, including filtered-out tails
-- and deleted AUTOINCREMENT values. Match the importer's app."name" spelling
-- using catalog identifiers, never evaluate an import-supplied SQL expression.
CREATE FUNCTION control.seed_legacy_sequences() RETURNS trigger LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE item record;
BEGIN
  FOR item IN
    SELECT c.oid AS target, m.next_seq
    FROM control.import_watermark m
    JOIN pg_class c ON c.relnamespace='app'::regnamespace
      AND m.source='app."' || c.relname || '"'
    WHERE m.wid=NEW.wid AND m.batch_id=NEW.batch_id
      AND EXISTS(SELECT FROM pg_trigger g WHERE g.tgrelid=c.oid
        AND g.tgfoid='control.assign_legacy_seq()'::regprocedure)
  LOOP
    PERFORM control.init_legacy_seq(NEW.wid,item.target,item.next_seq);
  END LOOP;
  RETURN NULL;
END $$;
CREATE TRIGGER seed_legacy_sequences AFTER UPDATE OF state ON control.import_batch
  FOR EACH ROW WHEN (OLD.state='loading' AND NEW.state='sealed')
  EXECUTE FUNCTION control.seed_legacy_sequences();

REVOKE EXECUTE ON FUNCTION control.init_legacy_seq(uuid,regclass,bigint),
  control.assign_legacy_seq(), control.seed_legacy_sequences() FROM PUBLIC;
