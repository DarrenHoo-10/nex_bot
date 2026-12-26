-- One private CACHE 1 sequence per table. The registry is consulted only by
-- migrations and sealing, never by ordinary row allocations.
CREATE TABLE control.legacy_binding (
  target regclass PRIMARY KEY,
  col name NOT NULL,
  counter regclass NOT NULL UNIQUE,
  allow_replace boolean NOT NULL
);
REVOKE ALL ON control.legacy_binding FROM PUBLIC;
ALTER TABLE control.import_watermark ADD COLUMN seq_column text NOT NULL;
ALTER TABLE control.import_watermark ADD CHECK (next_seq BETWEEN 1 AND 1000000000000);

-- Writers hold a shared session lock only around nextval. A transaction-level
-- lock would survive into unrelated business DML and reintroduce lock cycles.
-- The exclusive side never holds two sequence locks at once. Last_value is
-- read under the same lock as setval. A failed seal can only leave a gap.
CREATE FUNCTION control.legacy_step(s regclass, floor_value bigint DEFAULT NULL)
RETURNS bigint LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
DECLARE value bigint; called boolean;
BEGIN
  IF floor_value IS NULL THEN
    PERFORM pg_advisory_lock_shared(1841712001,s::oid::integer);
    value := nextval(s);
    PERFORM pg_advisory_unlock_shared(1841712001,s::oid::integer);
  ELSE
    PERFORM pg_advisory_lock(1841712001,s::oid::integer);
    EXECUTE format('SELECT last_value,is_called FROM %s',s) INTO STRICT value,called;
    IF value < floor_value AND (NOT called OR value < floor_value-1) THEN
      PERFORM setval(s,floor_value,false);
    END IF;
    PERFORM pg_advisory_unlock(1841712001,s::oid::integer);
  END IF;
  RETURN value;
EXCEPTION WHEN OTHERS OR query_canceled OR assert_failure THEN
  -- Cancellation can arrive between acquisition and the next instruction.
  IF EXISTS (SELECT FROM pg_locks WHERE pid=pg_backend_pid() AND granted
      AND locktype='advisory' AND classid=1841712001 AND objid=s::oid AND objsubid=2
      AND mode=CASE WHEN floor_value IS NULL THEN 'ShareLock' ELSE 'ExclusiveLock' END) THEN
    IF floor_value IS NULL THEN PERFORM pg_advisory_unlock_shared(1841712001,s::oid::integer);
    ELSE PERFORM pg_advisory_unlock(1841712001,s::oid::integer); END IF;
  END IF;
  RAISE;
END $$;

CREATE FUNCTION control.assign_legacy_seq() RETURNS trigger LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE incoming bigint; previous bigint;
BEGIN
  IF NEW.wid IS DISTINCT FROM app.current_wid() THEN
    RAISE EXCEPTION 'wrong workspace' USING ERRCODE='42501';
  END IF;
  -- guard_write has already validated the entire statement. Only explicit
  -- imported values need to distinguish the import login from runtime.
  EXECUTE format('SELECT ($1).%I',TG_ARGV[0]) INTO incoming USING NEW;
  IF TG_OP='UPDATE' THEN
    EXECUTE format('SELECT ($1).%I',TG_ARGV[0]) INTO previous USING OLD;
    IF incoming IS NOT DISTINCT FROM previous THEN RETURN NEW; END IF;
    IF incoming IS NOT NULL OR NOT TG_ARGV[2]::boolean THEN
      RAISE EXCEPTION 'immutable legacy sequence' USING ERRCODE='42501';
    END IF;
  ELSIF incoming IS NOT NULL THEN
    IF app.importing(NEW.wid) THEN
      IF incoming >= 1000000000000 THEN
        RAISE EXCEPTION 'legacy sequence out of range' USING ERRCODE='22003';
      END IF;
      RETURN NEW;
    END IF;
    RAISE EXCEPTION 'explicit legacy sequence' USING ERRCODE='42501';
  END IF;
  RETURN jsonb_populate_record(NEW,jsonb_build_object(TG_ARGV[0],
    control.legacy_step(TG_ARGV[1]::regclass)));
END $$;

-- Shared by attachment, catalog audits and the final seal. Reject partial
-- indexes, an UPDATE trigger on the wrong column, WHEN clauses and disabled
-- guards. tgtype 30 = BEFORE STATEMENT INSERT/DELETE/UPDATE, 23 = BEFORE
-- ROW INSERT/UPDATE. tgargs is a sequence of NUL-terminated strings.
CREATE FUNCTION control.check_legacy_seq(t regclass,col_name text,attached boolean DEFAULT true)
RETURNS regclass LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
DECLARE key_no smallint; wid_no smallint; b control.legacy_binding; args bytea;
BEGIN
  SELECT a.attnum,w.attnum INTO key_no,wid_no
    FROM pg_class c JOIN pg_attribute a ON a.attrelid=c.oid
    JOIN pg_attribute w ON w.attrelid=c.oid AND w.attname='wid'
    WHERE c.oid=t AND c.relkind='r' AND c.relnamespace='app'::regnamespace
      AND c.relrowsecurity AND c.relforcerowsecurity
      AND a.attname::text=col_name AND a.atttypid='bigint'::regtype
      AND a.attnotnull AND NOT a.atthasdef AND a.attidentity='' AND NOT a.attisdropped
      AND w.attnotnull AND w.atttypid='uuid'::regtype;
  IF NOT FOUND OR NOT EXISTS (
    SELECT FROM pg_constraint k WHERE k.conrelid=t AND k.contype IN ('p','u')
      AND k.conkey=ARRAY[wid_no,key_no] AND k.convalidated
  ) OR NOT EXISTS (
    SELECT FROM pg_trigger g WHERE g.tgrelid=t AND g.tgname='guard_write'
      AND g.tgfoid='app.guard_write()'::regprocedure AND g.tgtype=30
      AND g.tgenabled IN ('O','A') AND g.tgqual IS NULL AND g.tgnargs=0
      AND cardinality(g.tgattr)=0
  ) THEN RAISE EXCEPTION 'invalid legacy column or write guard'; END IF;
  IF NOT attached THEN RETURN NULL; END IF;
  SELECT * INTO STRICT b FROM control.legacy_binding WHERE target=t AND col::text=col_name;
  IF NOT EXISTS (
    SELECT FROM pg_sequence s JOIN pg_class c ON c.oid=s.seqrelid
    WHERE s.seqrelid=b.counter AND c.relnamespace='control'::regnamespace
      AND s.seqincrement=1 AND s.seqcache=1 AND NOT s.seqcycle
      AND s.seqtypid='bigint'::regtype AND s.seqmin=1
  ) THEN RAISE EXCEPTION 'invalid legacy sequence'; END IF;
  args := convert_to(b.col::text,'UTF8') || decode('00','hex') ||
          convert_to(b.counter::text,'UTF8') || decode('00','hex') ||
          convert_to(b.allow_replace::text,'UTF8') || decode('00','hex');
  IF NOT EXISTS (
    SELECT FROM pg_trigger g WHERE g.tgrelid=t AND g.tgname='legacy_seq'
      AND g.tgfoid='control.assign_legacy_seq()'::regprocedure AND g.tgtype=23
      AND g.tgenabled IN ('O','A') AND g.tgqual IS NULL AND g.tgnargs=3
      AND cardinality(g.tgattr)=1 AND key_no=ANY(g.tgattr) AND g.tgargs=args
  ) THEN RAISE EXCEPTION 'missing or invalid legacy trigger'; END IF;
  RETURN b.counter;
END $$;

CREATE FUNCTION control.attach_legacy_seq(t regclass,col_name text,replace_ok boolean DEFAULT false)
RETURNS void LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp SET row_security=off AS $$
DECLARE s regclass; seq_name text; high bigint; ceiling bigint := 1000000000000;
BEGIN
  EXECUTE format('LOCK TABLE %s IN ACCESS EXCLUSIVE MODE',t);
  PERFORM control.check_legacy_seq(t,col_name,false);
  IF EXISTS(SELECT FROM control.legacy_binding WHERE target=t) THEN
    s := control.check_legacy_seq(t,col_name);
    -- Once live, legitimate allocations can exceed the import ceiling.
    ceiling := 9007199254740991;
    IF NOT EXISTS(SELECT FROM control.legacy_binding WHERE target=t AND allow_replace=replace_ok)
    THEN RAISE EXCEPTION 'legacy replacement policy changed'; END IF;
  ELSE
    seq_name := 'legacy_' || replace(gen_random_uuid()::text,'-','');
    EXECUTE format('CREATE SEQUENCE control.%I AS bigint CACHE 1 NO CYCLE',seq_name);
    s := format('control.%I',seq_name)::regclass;
    INSERT INTO control.legacy_binding VALUES(t,col_name,s,replace_ok);
    EXECUTE format('CREATE TRIGGER legacy_seq BEFORE INSERT OR UPDATE OF %I ON %s
      FOR EACH ROW EXECUTE FUNCTION control.assign_legacy_seq(%L,%L,%L)',
      col_name,t,col_name,s::text,replace_ok::text);
    PERFORM control.check_legacy_seq(t,col_name);
  END IF;
  EXECUTE format('SELECT max(%I) FROM %s',col_name,t) INTO high;
  IF high >= ceiling THEN RAISE EXCEPTION 'legacy sequence out of range'; END IF;
  PERFORM control.legacy_step(s,greatest(high,0)+1);
END $$;

SELECT control.attach_legacy_seq('app.todo_events','id');

-- A later cut may carry the same snapshot and mapping. Keep the previous
-- sealed evidence immutable and bind retries only to the current cut.
-- The controller may abandon a cut and prepare an empty target for a
-- new cut. Keep the old evidence, but scope its reservation just like
-- check_writer and finish_batch scope the write authority.
DROP INDEX control.one_loading_batch;
CREATE UNIQUE INDEX one_loading_batch ON control.import_batch(wid,cut_id,cut_epoch) WHERE state='loading';
ALTER TABLE control.import_batch DROP CONSTRAINT import_batch_wid_snapshot_mapping_key;
ALTER TABLE control.import_batch ADD UNIQUE(wid,cut_id,cut_epoch,snapshot,mapping);
CREATE OR REPLACE FUNCTION control.start_batch(s bytea,m text) RETURNS uuid LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid(); a control.authority; id uuid;
BEGIN
  IF NOT control.allowed(w,ARRAY['import']) THEN RAISE EXCEPTION 'denied' USING ERRCODE='42501'; END IF;
  SELECT * INTO STRICT a FROM control.authority WHERE wid=w FOR UPDATE;
  IF EXISTS(SELECT FROM control.import_batch WHERE wid=w AND cut_id=a.cut_id
     AND cut_epoch=a.cut_epoch AND snapshot=s AND mapping=m AND state='sealed') THEN
    RAISE EXCEPTION 'batch already sealed' USING ERRCODE='P7002';
  END IF;
  IF a.phase<>'IMPORTING' OR a.first_write_at IS NOT NULL OR
     EXISTS(SELECT FROM control.import_batch WHERE wid=w AND cut_id=a.cut_id
        AND cut_epoch=a.cut_epoch AND state='sealed') THEN RAISE EXCEPTION 'inactive'; END IF;
  INSERT INTO control.import_batch VALUES(w,gen_random_uuid(),s,m,a.cut_id,a.cut_epoch,'loading')
    ON CONFLICT(wid,cut_id,cut_epoch,snapshot,mapping) DO NOTHING;
  SELECT batch_id INTO STRICT id FROM control.import_batch WHERE wid=w AND snapshot=s AND mapping=m
    AND cut_id=a.cut_id AND cut_epoch=a.cut_epoch AND state='loading';
  RETURN id;
END $$;

CREATE OR REPLACE FUNCTION control.finish_batch(id uuid) RETURNS void LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid(); a control.authority; status text; item record;
        counters regclass[]; floors bigint[]; i integer; high bigint;
BEGIN
  IF NOT control.allowed(w,ARRAY['import']) THEN RAISE EXCEPTION 'denied' USING ERRCODE='42501'; END IF;
  SELECT * INTO STRICT a FROM control.authority
    WHERE wid=w AND phase='IMPORTING' AND first_write_at IS NULL FOR SHARE;
  SELECT state INTO STRICT status FROM control.import_batch WHERE wid=w AND batch_id=id
    AND cut_id=a.cut_id AND cut_epoch=a.cut_epoch FOR UPDATE;
  IF status='sealed' THEN RETURN; END IF;
  PERFORM control.bind_batch(id);
  -- Validate the entire plan before the first non-transactional advancement.
  -- The checkpoint key is snapshot:source:[schema.]target. Mapping identifiers
  -- cannot contain quotes or colons. Watermark names use quoted SQL identifiers.
  IF EXISTS (
    WITH loaded AS (
      SELECT DISTINCT replace(split_part(source,':',-1),'"','') AS dest
      FROM control.import_chunk WHERE wid=w AND batch_id=id
    ), required AS (
      SELECT target,col FROM control.legacy_binding
      -- D03 restores the sync head, so it has no entry in legacy_binding.
      UNION ALL SELECT 'app.sync_event'::regclass,'seq'::name
    )
    SELECT FROM loaded l JOIN pg_class c ON c.relnamespace='app'::regnamespace
      AND l.dest IN (c.relname::text,'app.' || c.relname)
    JOIN required b ON b.target=c.oid
    WHERE NOT EXISTS (
      SELECT FROM control.import_watermark m WHERE m.wid=w AND m.batch_id=id
        AND m.source::regclass=b.target AND m.seq_column=b.col::text
    )
  ) THEN RAISE EXCEPTION 'missing legacy watermark'; END IF;
  FOR item IN SELECT source::regclass AS dest,seq_column,next_seq FROM control.import_watermark
      WHERE wid=w AND batch_id=id ORDER BY source
  LOOP
    -- D03 alone restores a transactional cursor instead of a shared sequence.
    IF item.dest='app.sync_event'::regclass AND item.seq_column='seq' THEN
      IF NOT EXISTS(SELECT FROM app.sync_head WHERE wid=w AND cursor_value=item.next_seq-1)
        THEN RAISE EXCEPTION 'invalid sync cursor'; END IF;
    ELSE
      counters := array_append(counters,control.check_legacy_seq(item.dest,item.seq_column));
      floors := array_append(floors,item.next_seq);
    END IF;
    EXECUTE format('SELECT coalesce(max(%I),0) FROM %s WHERE wid=$1',item.seq_column,item.dest)
      INTO high USING w;
    IF item.next_seq < 1 OR high >= item.next_seq THEN
      RAISE EXCEPTION 'invalid legacy watermark';
    END IF;
  END LOOP;
  UPDATE control.import_batch SET state='sealed' WHERE wid=w AND batch_id=id;
  FOR i IN 1..coalesce(cardinality(counters),0) LOOP
    PERFORM control.legacy_step(counters[i],floors[i]);
  END LOOP;
END $$;

REVOKE EXECUTE ON FUNCTION control.legacy_step(regclass,bigint),
  control.assign_legacy_seq(),control.check_legacy_seq(regclass,text,boolean),
  control.attach_legacy_seq(regclass,text,boolean) FROM PUBLIC;
