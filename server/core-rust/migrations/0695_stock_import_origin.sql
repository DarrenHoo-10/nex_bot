-- Old local Stock logins were issued together with a financial session.
-- These immutable origins are separate from the new exchange ledger.
CREATE TABLE control.stock_import_origin (
  wid uuid, session_id text CHECK(session_id<>'' AND session_id<>'desktop-owner'),
  batch_id uuid NOT NULL, cut_id uuid NOT NULL, cut_epoch bigint NOT NULL,
  primary_wid uuid NOT NULL REFERENCES control.workspace CHECK(primary_wid<>wid),
  rule text NOT NULL CHECK(rule='stock-origin-v1'),
  session_version bigint NOT NULL CHECK(session_version>0), session_expires bigint NOT NULL,
  issuer text NOT NULL, subject text NOT NULL,
  binding_hash bytea NOT NULL CHECK(octet_length(binding_hash)=32),
  eligible boolean NOT NULL, retired boolean NOT NULL DEFAULT false, detached boolean NOT NULL DEFAULT false,
  token_pin bytea NOT NULL CHECK(octet_length(token_pin)=32), session_created bigint NOT NULL,
  external_id text NOT NULL, provider_version bigint NOT NULL,
  PRIMARY KEY(wid,session_id), FOREIGN KEY(wid,batch_id) REFERENCES control.import_batch,
  CHECK(NOT detached OR retired)
);
CREATE TABLE app.stock_import_origin (
  wid uuid, session_id text CHECK(session_id<>'' AND session_id<>'desktop-owner'),
  batch_id uuid NOT NULL, cut_id uuid NOT NULL, cut_epoch bigint NOT NULL,
  primary_wid uuid NOT NULL REFERENCES control.workspace CHECK(primary_wid=wid),
  rule text NOT NULL CHECK(rule='stock-origin-v1'),
  session_version bigint NOT NULL CHECK(session_version>0), session_expires bigint NOT NULL,
  issuer text NOT NULL, subject text NOT NULL,
  binding_hash bytea NOT NULL CHECK(octet_length(binding_hash)=32),
  eligible boolean NOT NULL, retired boolean NOT NULL DEFAULT false, detached boolean NOT NULL DEFAULT false,
  instance_id text NOT NULL, grant_id text NOT NULL, connector_id text NOT NULL, connector_version bigint NOT NULL,
  PRIMARY KEY(wid,session_id), FOREIGN KEY(wid,batch_id) REFERENCES control.import_batch,
  CHECK(NOT detached OR retired)
);
CREATE INDEX stock_origin_instance ON app.stock_import_origin(wid,instance_id) WHERE NOT retired;
CREATE INDEX stock_origin_connector ON app.stock_import_origin(wid,connector_id) WHERE NOT retired;
SELECT control.protect_shared('control.stock_import_origin'),control.guard('control.stock_import_origin');
SELECT control.protect('app.stock_import_origin',ARRAY['runtime','import']),control.guard('app.stock_import_origin');

-- Match finish_batch's lock order. A competing check_writer holds SHARE on
-- its actual loading batch through commit. No result is minted by this call.
CREATE FUNCTION app.lock_import_proofs(w uuid,b uuid,c uuid,e bigint,m text) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
  IF NOT control.allowed(w,ARRAY['import']) OR w IS DISTINCT FROM app.current_wid()
     OR b IS DISTINCT FROM nullif(current_setting('app.batch',true),'')::uuid THEN
    RAISE EXCEPTION 'invalid import scope' USING ERRCODE='42501';
  END IF;
  PERFORM control.check_writer(w);
  PERFORM FROM control.import_batch WHERE wid=w AND batch_id=b AND cut_id=c
    AND cut_epoch=e AND state='loading' AND mapping=m FOR UPDATE;
  IF NOT FOUND THEN RAISE EXCEPTION 'unbound batch' USING ERRCODE='42501'; END IF;
END $$;

CREATE FUNCTION app.stock_origin_live(w uuid,b uuid,c uuid,e bigint) RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
 SELECT w=app.current_wid() AND control.allowed(w,ARRAY['edge','runtime']) AND EXISTS(
   SELECT FROM control.import_batch i JOIN control.authority a USING(wid,cut_id,cut_epoch)
   WHERE i.wid=w AND i.batch_id=b AND i.cut_id=c AND i.cut_epoch=e AND i.state='sealed'
     AND a.phase='RUST_ACTIVE')
$$;

CREATE FUNCTION control.stock_origin_guard() RETURNS trigger LANGUAGE plpgsql
 SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
BEGIN
 IF TG_OP='INSERT' THEN
   PERFORM control.check_writer(NEW.wid);
   IF NOT NEW.retired AND NOT NEW.detached AND control.allowed(NEW.wid,ARRAY['import'])
      AND NEW.batch_id=nullif(current_setting('app.batch',true),'')::uuid
      AND EXISTS(SELECT FROM control.import_batch i JOIN control.workspace w USING(wid)
        WHERE i.wid=NEW.wid AND i.batch_id=NEW.batch_id AND i.cut_id=NEW.cut_id
        AND i.cut_epoch=NEW.cut_epoch AND i.state='loading'
        AND (w.legacy_key='edge')=(TG_TABLE_SCHEMA='control'))
      AND EXISTS(SELECT FROM control.principal p JOIN pg_roles r ON r.oid=p.role_oid AND r.rolname=p.login
        WHERE p.wid=NEW.primary_wid AND p.purpose='runtime') THEN RETURN NEW; END IF;
 ELSIF TG_OP='UPDATE' AND pg_trigger_depth()>1 AND NEW.retired
     AND (NOT OLD.detached OR NEW.detached)
     AND (to_jsonb(NEW)-'retired'-'detached')=(to_jsonb(OLD)-'retired'-'detached') THEN
    RETURN NEW;
 END IF;
 RAISE EXCEPTION 'immutable stock origin' USING ERRCODE='42501';
END $$;
CREATE TRIGGER stock_origin_guard BEFORE INSERT OR UPDATE OR DELETE ON control.stock_import_origin
  FOR EACH ROW EXECUTE FUNCTION control.stock_origin_guard();
CREATE TRIGGER stock_origin_guard BEFORE INSERT OR UPDATE OR DELETE ON app.stock_import_origin
  FOR EACH ROW EXECUTE FUNCTION control.stock_origin_guard();

-- Only these triggers can latch loss of authority. The original evidence
-- survives revocation. Reusing the same login id cannot regain even revoke.
CREATE FUNCTION control.retire_stock_origin() RETURNS trigger LANGUAGE plpgsql
 SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE lost boolean := false;
BEGIN
 IF TG_TABLE_SCHEMA='control' THEN
   CASE TG_TABLE_NAME
   WHEN 'user_sessions' THEN
     lost:=TG_OP='DELETE' OR (OLD.id,OLD.user_id,OLD.workspace_id,OLD.protocol,OLD.token_hash,
         OLD.created_at,OLD.revocation_mode,OLD.external_identity_id)
        IS DISTINCT FROM (NEW.id,NEW.user_id,NEW.workspace_id,NEW.protocol,NEW.token_hash,
         NEW.created_at,NEW.revocation_mode,NEW.external_identity_id);
     IF lost OR (OLD.version,OLD.expires_at,OLD.revoked_at) IS DISTINCT FROM
                 (NEW.version,NEW.expires_at,NEW.revoked_at) THEN
       UPDATE control.stock_import_origin SET retired=true,detached=detached OR lost
         WHERE wid=OLD.wid AND session_id=OLD.id AND (NOT retired OR (lost AND NOT detached));
     END IF;
   WHEN 'external_identities' THEN
     IF TG_OP='DELETE' OR OLD IS DISTINCT FROM NEW THEN
       UPDATE control.stock_import_origin SET retired=true WHERE wid=OLD.wid AND NOT retired AND external_id=OLD.id;
     END IF;
   WHEN 'identity_provider' THEN
     IF TG_OP='DELETE' OR (OLD.base_url,OLD.connected,OLD.external_identity_id,OLD.version)
           IS DISTINCT FROM (NEW.base_url,NEW.connected,NEW.external_identity_id,NEW.version) THEN
       UPDATE control.stock_import_origin SET retired=true WHERE wid=OLD.wid AND NOT retired;
     END IF;
   WHEN 'workspaces' THEN
     IF OLD.id='personal' AND (TG_OP='DELETE' OR (OLD.id,OLD.owner_user_id,OLD.status,OLD.core_id)
          IS DISTINCT FROM (NEW.id,NEW.owner_user_id,NEW.status,NEW.core_id)) THEN
       UPDATE control.stock_import_origin SET retired=true WHERE wid=OLD.wid AND NOT retired;
     END IF;
   WHEN 'identity' THEN
     IF TG_OP='DELETE' OR (OLD.issuer,OLD.subject,OLD.version,OLD.revoked_at,OLD.target_wid)
                  IS DISTINCT FROM (NEW.issuer,NEW.subject,NEW.version,NEW.revoked_at,NEW.target_wid) THEN
       UPDATE control.stock_import_origin SET retired=true WHERE wid=OLD.wid AND NOT retired
         AND (issuer,subject)=(OLD.issuer,OLD.subject);
     END IF;
   WHEN 'finance_exchange' THEN
     UPDATE control.stock_import_origin SET retired=true WHERE wid=NEW.wid AND session_id=NEW.session_id AND NOT retired;
   ELSE
     IF TG_OP='DELETE' OR OLD.status IS DISTINCT FROM NEW.status THEN
       UPDATE control.stock_import_origin SET retired=true WHERE wid=OLD.wid AND NOT retired;
     END IF;
   END CASE;
 ELSE
   CASE TG_TABLE_NAME
   WHEN 'user_sessions' THEN
     IF TG_OP='DELETE' OR OLD IS DISTINCT FROM NEW THEN
       UPDATE app.stock_import_origin SET retired=true,detached=true WHERE wid=OLD.wid AND session_id=OLD.id AND NOT detached;
     END IF;
   WHEN 'stock_finance_sessions' THEN
     IF TG_OP='DELETE' OR (OLD.session_id,OLD.instance_id,OLD.grant_id,OLD.lease) IS DISTINCT FROM
                            (NEW.session_id,NEW.instance_id,NEW.grant_id,NEW.lease) THEN
       UPDATE app.stock_import_origin SET retired=true,detached=true WHERE wid=OLD.wid AND session_id=OLD.session_id AND NOT detached;
     END IF;
   WHEN 'stock_finance_bindings' THEN
     IF TG_OP='DELETE' OR (OLD.instance_id,OLD.issuer,OLD.subject,OLD.grant_id,OLD.connector_id)
        IS DISTINCT FROM (NEW.instance_id,NEW.issuer,NEW.subject,NEW.grant_id,NEW.connector_id)
        OR least(OLD.expires_at,NEW.expires_at)<=extract(epoch FROM clock_timestamp())*1000 THEN
       UPDATE app.stock_import_origin SET retired=true WHERE wid=OLD.wid AND instance_id=OLD.instance_id AND NOT retired;
     END IF;
   WHEN 'personal_connectors' THEN
     IF TG_OP='DELETE' OR (OLD.id,OLD.kind,OLD.version,OLD.enabled,OLD.workspace_id,OLD.owner_user_id,OLD.url)
        IS DISTINCT FROM (NEW.id,NEW.kind,NEW.version,NEW.enabled,NEW.workspace_id,NEW.owner_user_id,NEW.url) THEN
       UPDATE app.stock_import_origin SET retired=true WHERE wid=OLD.wid AND connector_id=OLD.id AND NOT retired;
     END IF;
   ELSE
     IF TG_OP='DELETE' OR OLD.status IS DISTINCT FROM NEW.status THEN
       UPDATE app.stock_import_origin SET retired=true WHERE wid=OLD.wid AND NOT retired;
     END IF;
   END CASE;
 END IF;
 RETURN NULL;
END $$;

CREATE TRIGGER stock_identity_retire AFTER UPDATE OR DELETE ON control.identity
  FOR EACH ROW EXECUTE FUNCTION control.retire_stock_origin();
CREATE TRIGGER stock_provider_retire AFTER UPDATE OF base_url,connected,external_identity_id,version OR DELETE ON control.identity_provider
  FOR EACH ROW EXECUTE FUNCTION control.retire_stock_origin();
CREATE TRIGGER stock_external_retire AFTER UPDATE OR DELETE ON control.external_identities
  FOR EACH ROW EXECUTE FUNCTION control.retire_stock_origin();
CREATE TRIGGER stock_exchange_retire AFTER INSERT OR UPDATE OF session_id ON control.finance_exchange
  FOR EACH ROW EXECUTE FUNCTION control.retire_stock_origin();
DO $body$
DECLARE t regclass;
BEGIN
  FOREACH t IN ARRAY ARRAY['control.users'::regclass,'control.memberships','control.workspaces',
      'control.user_sessions','app.users','app.memberships','app.user_sessions','app.personal_connectors',
      'app.stock_finance_sessions','app.stock_finance_bindings'] LOOP
    EXECUTE format('CREATE TRIGGER stock_retire AFTER UPDATE OR DELETE ON %s FOR EACH ROW
                    EXECUTE FUNCTION control.retire_stock_origin()',t);
  END LOOP;
END $body$;

-- Apply after the base provisioner grants on ALL TABLES IN SCHEMA app.
ALTER FUNCTION control.provision(uuid,name,text) RENAME TO provision_before_stock;
CREATE FUNCTION control.provision(w uuid,login_role name,p text) RETURNS void
 LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
DECLARE gateway boolean;
BEGIN
 PERFORM control.provision_before_stock(w,login_role,p);
 SELECT legacy_key='edge' INTO STRICT gateway FROM control.workspace WHERE wid=w;
 EXECUTE format('REVOKE ALL ON control.stock_import_origin,app.stock_import_origin FROM %I',login_role);
 IF p='import' THEN
   EXECUTE format('GRANT SELECT,INSERT ON %I.stock_import_origin TO %I',
         CASE WHEN gateway THEN 'control' ELSE 'app' END,login_role);
   EXECUTE format('GRANT EXECUTE ON FUNCTION app.lock_import_proofs TO %I',login_role);
 ELSIF p IN ('edge','runtime') THEN
   EXECUTE format('GRANT SELECT ON %I.stock_import_origin TO %I',
         CASE WHEN p='edge' THEN 'control' ELSE 'app' END,login_role);
   EXECUTE format('GRANT EXECUTE ON FUNCTION app.stock_origin_live TO %I',login_role);
 END IF;
END $$;
REVOKE ALL ON FUNCTION control.provision(uuid,name,text),control.provision_before_stock(uuid,name,text),
  app.lock_import_proofs(uuid,uuid,uuid,bigint,text),app.stock_origin_live(uuid,uuid,uuid,bigint),
  control.stock_origin_guard(),control.retire_stock_origin() FROM PUBLIC;
