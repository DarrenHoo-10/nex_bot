-- Exchange receipts belong to G. No cleartext code or bearer is retained.
CREATE TABLE control.finance_exchange (
 wid uuid REFERENCES control.workspace, digest text, session_id text NOT NULL,
 state text NOT NULL CHECK(state IN ('sending','sent','failed','unknown')),created_at bigint NOT NULL,
 PRIMARY KEY(wid,digest), UNIQUE(wid,session_id)
);
CREATE INDEX finance_redeem_pending ON control.finance_exchange(wid,created_at) WHERE state='sending';
SELECT control.protect_shared('control.finance_exchange'),control.guard('control.finance_exchange');
CREATE CONSTRAINT TRIGGER edge_changed AFTER INSERT OR UPDATE OR DELETE ON control.finance_exchange
 DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION control.edge_changed();
CREATE FUNCTION control.finance_grants() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
 IF NEW.purpose='edge' THEN EXECUTE format('GRANT SELECT,INSERT,UPDATE ON control.finance_exchange TO %I',NEW.login); END IF;
 RETURN NEW;
END $$;
REVOKE EXECUTE ON FUNCTION control.finance_grants FROM PUBLIC;
CREATE TRIGGER provision_finance AFTER INSERT OR UPDATE ON control.principal FOR EACH ROW EXECUTE FUNCTION control.finance_grants();

CREATE TABLE app.stock_finance_bindings (
 wid uuid REFERENCES control.workspace,instance_id text,issuer text NOT NULL,subject text NOT NULL,
 grant_id text NOT NULL,lease text NOT NULL,expires_at bigint NOT NULL,connector_id text NOT NULL,
 auto_grant boolean NOT NULL DEFAULT true,renewal text,PRIMARY KEY(wid,instance_id)
);
CREATE TABLE app.stock_finance_sessions (
 wid uuid REFERENCES control.workspace,session_id text,instance_id text NOT NULL,grant_id text NOT NULL,
 lease text NOT NULL, PRIMARY KEY(wid,session_id),
 FOREIGN KEY(wid,instance_id) REFERENCES app.stock_finance_bindings
);
CREATE INDEX finance_session_grant ON app.stock_finance_sessions(wid,instance_id,grant_id,session_id);
CREATE TABLE app.stock_report_cursors (
 wid uuid REFERENCES control.workspace,instance_id text,cursor bigint NOT NULL CHECK(cursor>=0),PRIMARY KEY(wid,instance_id)
);
CREATE TABLE app.stock_public_report_cursors (
 wid uuid REFERENCES control.workspace,instance_id text,cursor bigint NOT NULL CHECK(cursor>=0),PRIMARY KEY(wid,instance_id)
);
CREATE TABLE app.stock_history_cursors (
 wid uuid REFERENCES control.workspace,scope_id text,cursor bigint NOT NULL DEFAULT 0,
 has_more boolean NOT NULL DEFAULT false,tombstones boolean NOT NULL DEFAULT false,last_error text,
 updated_at bigint NOT NULL,cursor_version bigint NOT NULL DEFAULT 1 CHECK(cursor_version IN (1,2)),PRIMARY KEY(wid,scope_id)
);
CREATE TABLE app.stock_history_aliases (
 wid uuid REFERENCES control.workspace,scope_id text,session_id text,bot_id text NOT NULL,
 conversation_id text,deleted_at bigint,PRIMARY KEY(wid,scope_id,session_id)
);
CREATE INDEX finance_history_conversation ON app.stock_history_aliases(wid,conversation_id);
CREATE TABLE app.stock_history_messages (
 wid uuid REFERENCES control.workspace,scope_id text,external_id text,session_id text NOT NULL,message_id text,
 source_hash text NOT NULL,source_cursor bigint NOT NULL,deleted_at bigint,PRIMARY KEY(wid,scope_id,external_id)
);
CREATE INDEX finance_message_id ON app.stock_history_messages(wid,message_id);
CREATE INDEX finance_session_alive ON app.stock_history_messages(wid,scope_id,session_id) WHERE deleted_at IS NULL;
CREATE TABLE app.stock_history_compactions (
 wid uuid REFERENCES control.workspace,conversation_id text,entry_id text NOT NULL,summary text NOT NULL,
 covered_count bigint NOT NULL,source_hash text NOT NULL,created_at bigint NOT NULL,PRIMARY KEY(wid,conversation_id)
);
CREATE TABLE app.finance_receipts (
 wid uuid REFERENCES control.workspace,operation text,attempt uuid NOT NULL,claim_epoch bigint NOT NULL,
 state text NOT NULL CHECK(state IN ('sending','sent','failed','unknown')),created_at bigint NOT NULL,
 PRIMARY KEY(wid,operation)
);
CREATE UNIQUE INDEX finance_attempt ON app.finance_receipts(wid,attempt);
CREATE INDEX finance_pending ON app.finance_receipts(wid,created_at) WHERE state='sending';
DO $$ DECLARE t regclass; BEGIN
  FOREACH t IN ARRAY ARRAY['app.stock_finance_bindings','app.stock_finance_sessions','app.stock_report_cursors','app.stock_public_report_cursors','app.stock_history_cursors','app.stock_history_aliases','app.stock_history_messages','app.stock_history_compactions','app.finance_receipts']::regclass[] LOOP
    PERFORM control.protect(t);
    PERFORM control.guard(t);
    EXECUTE format('CREATE TRIGGER finance_state AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
  END LOOP;
END $$;

-- D02 user_sessions belongs to G, validated via short-lived session proof.
-- Integration FKs: stock_history_aliases(wid,bot_id) -> bots; (wid,conversation_id) -> conversations.
-- stock_history_compactions(wid,conversation_id) -> conversations; stock_history_messages(wid,message_id) -> message.
-- Binding retains connector_id after removal to reject reuse of the same delegation.

SELECT control.register_bot_table('app.stock_history_aliases','清理','删除历史会话的对应关系');
