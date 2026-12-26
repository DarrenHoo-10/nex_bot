-- The undo payload is identity-only except for user-authored project names.
-- A forget plan touching these projects invalidates the corresponding undo.
CREATE TABLE app.memory_project_merges(
 wid uuid NOT NULL REFERENCES control.workspace,project_key text,target text NOT NULL,
 history jsonb NOT NULL,created_at bigint NOT NULL,PRIMARY KEY(wid,project_key)
);
CREATE TABLE app.memory_changes(
 wid uuid NOT NULL REFERENCES control.workspace,id uuid NOT NULL,action text NOT NULL,
 actor text NOT NULL,entity text NOT NULL,version bigint NOT NULL,created_at bigint NOT NULL,
 PRIMARY KEY(wid,id)
);
CREATE INDEX memory_change_entity ON app.memory_changes(wid,entity,created_at DESC);
DO $$
DECLARE t regclass;
BEGIN
 FOREACH t IN ARRAY ARRAY['app.memory_project_merges','app.memory_changes']::regclass[] LOOP
  PERFORM control.protect(t);
  PERFORM control.guard(t);
  EXECUTE format('CREATE TRIGGER memory_changed AFTER INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION app.state_event()',t);
 END LOOP;
END $$;
