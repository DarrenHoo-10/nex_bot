-- G has a dedicated authority scope. Destination workspaces are routing
-- metadata only. They do not confer business table access.
CREATE TABLE control.identity (
  wid uuid REFERENCES control.workspace, issuer text, subject text, target_wid uuid NOT NULL REFERENCES control.workspace,
  verified_at timestamptz NOT NULL, revoked_at timestamptz, version bigint NOT NULL CHECK(version>0),
  PRIMARY KEY(wid,issuer,subject)
);
CREATE TABLE control.revocation (
  wid uuid REFERENCES control.workspace, kind text, digest bytea CHECK(octet_length(digest)=32),
  version bigint NOT NULL CHECK(version>0), revoked_at timestamptz NOT NULL,
  PRIMARY KEY(wid,kind,digest)
);
CREATE TABLE control.route (
  wid uuid REFERENCES control.workspace, kind text, digest bytea CHECK(octet_length(digest)=32),
  target_wid uuid NOT NULL REFERENCES control.workspace, target text NOT NULL CHECK(target IN ('W','N')),
  route_version bigint NOT NULL CHECK(route_version>0), session_version bigint NOT NULL CHECK(session_version>=0),
  expires_at timestamptz NOT NULL, revoked_at timestamptz, PRIMARY KEY(wid,kind,digest)
);
CREATE INDEX route_expiry ON control.route(wid,expires_at) WHERE revoked_at IS NULL;
CREATE TABLE control.shared_receipt (
  wid uuid REFERENCES control.workspace, source text, event_key text, target_wid uuid NOT NULL REFERENCES control.workspace,
  request_hash bytea NOT NULL CHECK(octet_length(request_hash)=32), receipt_id text NOT NULL,
  state text NOT NULL CHECK(state IN ('accepted','sent','unknown','rejected')),
  PRIMARY KEY(wid,source,event_key), UNIQUE(wid,receipt_id)
);
CREATE TABLE control.edge_head (
  wid uuid PRIMARY KEY REFERENCES control.workspace, cursor_value bigint NOT NULL CHECK(cursor_value>0)
);
CREATE TRIGGER immutable_revocation BEFORE UPDATE OR DELETE ON control.revocation
  FOR EACH ROW EXECUTE FUNCTION app.immutable();
CREATE FUNCTION control.guard_shared() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP='UPDATE' AND OLD.state='accepted' AND NEW.state IN ('sent','unknown','rejected')
    AND (to_jsonb(OLD)-'state')=(to_jsonb(NEW)-'state') THEN RETURN NEW; END IF;
  RAISE EXCEPTION 'invalid shared receipt' USING ERRCODE='42501';
END $$;
CREATE TRIGGER guard_shared BEFORE UPDATE OR DELETE ON control.shared_receipt
  FOR EACH ROW EXECUTE FUNCTION control.guard_shared();
CREATE FUNCTION control.import_open(w uuid) RETURNS boolean LANGUAGE sql STABLE
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $body$
  SELECT control.allowed(w,ARRAY['import']) AND EXISTS(SELECT FROM control.authority
    WHERE wid=w AND phase='IMPORTING' AND first_write_at IS NULL)
$body$;
CREATE FUNCTION control.protect_shared(t regclass) RETURNS void LANGUAGE plpgsql AS $body$
BEGIN
  PERFORM control.protect(t,ARRAY['edge','import']);
  EXECUTE format('CREATE POLICY importing_only ON %s AS RESTRICTIVE USING(
     (SELECT control.allowed(app.current_wid(),ARRAY[''edge'']) OR control.import_open(app.current_wid())))',t);
END $body$;
SELECT control.protect_shared('control.edge_head');
SELECT control.guard('control.edge_head');
CREATE FUNCTION control.edge_changed() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE w uuid:=CASE WHEN TG_OP='DELETE' THEN OLD.wid ELSE NEW.wid END;
BEGIN
  IF app.importing(w) THEN RETURN NULL; END IF;
  INSERT INTO control.edge_head VALUES(w,1) ON CONFLICT(wid) DO UPDATE SET cursor_value=edge_head.cursor_value+1;
  RETURN NULL;
END $$;
DO $$
DECLARE t regclass;
BEGIN
  FOREACH t IN ARRAY ARRAY['control.identity','control.revocation','control.route','control.shared_receipt']::regclass[]
  LOOP
    PERFORM control.protect_shared(t);
    PERFORM control.guard(t);
    EXECUTE format('CREATE CONSTRAINT TRIGGER edge_changed AFTER INSERT OR UPDATE OR DELETE ON %s DEFERRABLE INITIALLY DEFERRED
      FOR EACH ROW EXECUTE FUNCTION control.edge_changed()',t);
  END LOOP;
END $$;

-- Only private functions access the batch control plane. Each completed
-- chunk and restored high-water mark commits with its destination rows.
CREATE TABLE control.import_batch (
  wid uuid REFERENCES control.workspace, batch_id uuid,
  snapshot bytea NOT NULL CHECK(octet_length(snapshot)=32), mapping text NOT NULL CHECK(mapping<>''),
  cut_id uuid NOT NULL, cut_epoch bigint NOT NULL, state text NOT NULL CHECK(state IN ('loading','sealed')),
  PRIMARY KEY(wid,batch_id), UNIQUE(wid,snapshot,mapping)
);
CREATE UNIQUE INDEX one_loading_batch ON control.import_batch(wid) WHERE state='loading';
CREATE TABLE control.import_chunk (
  wid uuid, batch_id uuid, source text, chunk bigint CHECK(chunk>=0), rows bigint NOT NULL CHECK(rows>0),
  source_hash bytea NOT NULL CHECK(octet_length(source_hash)=32),
  target_hash bytea NOT NULL CHECK(octet_length(target_hash)=32),
  PRIMARY KEY(wid,batch_id,source,chunk),
  FOREIGN KEY(wid,batch_id) REFERENCES control.import_batch(wid,batch_id)
);
CREATE TABLE control.import_watermark (
  wid uuid, batch_id uuid, source text, max_seq bigint NOT NULL, next_seq bigint NOT NULL CHECK(next_seq>max_seq),
  PRIMARY KEY(wid,batch_id,source),
  FOREIGN KEY(wid,batch_id) REFERENCES control.import_batch(wid,batch_id)
);
SELECT control.protect('control.import_chunk',ARRAY['import']);
SELECT control.protect('control.import_watermark',ARRAY['import']);
SELECT control.guard('control.import_chunk');
SELECT control.guard('control.import_watermark');
CREATE FUNCTION control.batch_key() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.batch_id IS DISTINCT FROM nullif(current_setting('app.batch',true),'')::uuid
    THEN RAISE EXCEPTION 'batch mismatch'; END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER batch_key BEFORE INSERT ON control.import_chunk FOR EACH ROW EXECUTE FUNCTION control.batch_key();
CREATE TRIGGER batch_key BEFORE INSERT ON control.import_watermark FOR EACH ROW EXECUTE FUNCTION control.batch_key();

CREATE FUNCTION control.start_batch(s bytea,m text) RETURNS uuid LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid(); a control.authority; id uuid;
BEGIN
  IF NOT control.allowed(w,ARRAY['import']) THEN RAISE EXCEPTION 'denied' USING ERRCODE='42501'; END IF;
  SELECT * INTO STRICT a FROM control.authority WHERE wid=w FOR UPDATE;
  IF a.phase<>'IMPORTING' OR a.first_write_at IS NOT NULL OR
     EXISTS(SELECT 1 FROM control.import_batch WHERE wid=w AND state='sealed') THEN RAISE EXCEPTION 'inactive'; END IF;
  INSERT INTO control.import_batch VALUES(w,gen_random_uuid(),s,m,a.cut_id,a.cut_epoch,'loading')
    ON CONFLICT(wid,snapshot,mapping) DO NOTHING;
  SELECT batch_id INTO STRICT id FROM control.import_batch WHERE wid=w AND snapshot=s AND mapping=m
    AND cut_id=a.cut_id AND cut_epoch=a.cut_epoch AND state='loading';
  RETURN id;
END $$;
CREATE FUNCTION control.bind_batch(id uuid) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
  PERFORM set_config('app.batch',id::text,true);
  PERFORM control.check_writer(app.current_wid());
END $$;
CREATE FUNCTION control.finish_batch(id uuid) RETURNS void LANGUAGE plpgsql
SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE w uuid:=app.current_wid();
BEGIN
  PERFORM control.bind_batch(id);
  UPDATE control.import_batch SET state='sealed' WHERE wid=w AND batch_id=id AND state='loading';
  IF NOT FOUND THEN RAISE EXCEPTION 'batch closed'; END IF;
END $$;
REVOKE EXECUTE ON ALL FUNCTIONS IN SCHEMA control FROM PUBLIC;
