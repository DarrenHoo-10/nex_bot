-- Only real changes advance the edge cursor. Separate transition tables
-- handle zero-row INSERT ON CONFLICT and DELETE as well as ordinary writes.
CREATE FUNCTION control.feishu_statement_changed() RETURNS trigger LANGUAGE plpgsql
 SET search_path=pg_catalog,pg_temp AS $$
BEGIN
 -- The import role cannot write edge_head, even with an empty SELECT.
 IF NOT EXISTS(SELECT FROM changed) OR app.importing(app.current_wid()) THEN RETURN NULL; END IF;
 INSERT INTO control.edge_head(wid,cursor_value)
 SELECT DISTINCT wid,1 FROM changed WHERE NOT app.importing(wid)
 ON CONFLICT(wid) DO UPDATE SET cursor_value=control.edge_head.cursor_value+1;
 RETURN NULL;
END $$;
REVOKE EXECUTE ON FUNCTION control.feishu_statement_changed FROM PUBLIC;
CREATE TABLE control.feishu_cleanup(
 wid uuid REFERENCES control.workspace,issuer text,subject text,PRIMARY KEY(wid,issuer,subject));
SELECT control.protect_shared('control.feishu_cleanup');
SELECT control.guard('control.feishu_cleanup');
CREATE FUNCTION control.feishu_cleanup_grant() RETURNS trigger LANGUAGE plpgsql
 SET search_path=pg_catalog,pg_temp AS $$
BEGIN
 IF NEW.purpose='edge' THEN
   EXECUTE format('GRANT SELECT,INSERT,UPDATE,DELETE ON control.feishu_cleanup TO %I',NEW.login);
 END IF;
 RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION control.feishu_cleanup_grant FROM PUBLIC;
CREATE TRIGGER provision_feishu_cleanup AFTER INSERT OR UPDATE ON control.principal
 FOR EACH ROW EXECUTE FUNCTION control.feishu_cleanup_grant();
DO $$
DECLARE t regclass; login_name name;
BEGIN
 FOR login_name IN SELECT login FROM control.principal WHERE purpose='edge' LOOP
   EXECUTE format('GRANT SELECT,INSERT,UPDATE,DELETE ON control.feishu_cleanup TO %I',login_name);
 END LOOP;
 FOREACH t IN ARRAY ARRAY['control.shared_feishu_apps','control.feishu_account_bindings',
 'control.feishu_account_codes','control.feishu_group_claims','control.feishu_group_members',
 'control.feishu_router_inbox','control.feishu_sends','control.feishu_handoffs',
 'control.feishu_private_chats','control.feishu_cleanup']::regclass[] LOOP
   EXECUTE format('DROP TRIGGER IF EXISTS edge_changed ON %s',t);
   EXECUTE format('CREATE TRIGGER edge_changed AFTER INSERT ON %s REFERENCING NEW TABLE AS changed FOR EACH STATEMENT EXECUTE FUNCTION control.feishu_statement_changed()',t);
   EXECUTE format('CREATE TRIGGER edge_updated AFTER UPDATE ON %s REFERENCING NEW TABLE AS changed FOR EACH STATEMENT EXECUTE FUNCTION control.feishu_statement_changed()',t);
   EXECUTE format('CREATE TRIGGER edge_deleted AFTER DELETE ON %s REFERENCING OLD TABLE AS changed FOR EACH STATEMENT EXECUTE FUNCTION control.feishu_statement_changed()',t);
 END LOOP;
END $$;
ALTER TABLE control.feishu_handoffs ADD COLUMN skip_counts jsonb NOT NULL DEFAULT '{}';
CREATE INDEX feishu_unfixed ON control.feishu_router_inbox(wid,app_id) WHERE state='pending' AND target_wid IS NULL;
CREATE INDEX feishu_lane_due ON control.feishu_router_inbox(wid,target_wid,(kind='card'),next_at,app_id,tenant_key,chat_id,message_id) WHERE state='pending' AND dispatch_count<12;
CREATE INDEX feishu_erase_inbox ON control.feishu_router_inbox(wid,target_issuer,target_subject) WHERE target_issuer IS NOT NULL;
CREATE INDEX feishu_erase_codes ON control.feishu_account_codes(wid,issuer,subject);
CREATE INDEX feishu_erase_claims ON control.feishu_group_claims(wid,issuer,subject);
CREATE INDEX feishu_erase_members ON control.feishu_group_members(wid,app_id,tenant_key,open_id);
CREATE INDEX feishu_erase_private ON control.feishu_private_chats(wid,app_id,tenant_key,open_id);
CREATE INDEX feishu_previous_uuids ON control.feishu_sends USING gin(replacements jsonb_path_ops) WHERE replacements<>'[]'::jsonb;
