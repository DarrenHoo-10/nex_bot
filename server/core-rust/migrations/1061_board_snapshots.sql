-- Advisory state only. Execution, consent and approval live in their original
-- tables. A work item is namespaced by its group, even for imported IDs.
CREATE TABLE app.board_snapshots (
  wid uuid NOT NULL REFERENCES control.workspace,
  scope text NOT NULL CHECK (scope IN ('group','work','team')),
  parent_id text NOT NULL,
  item_id text NOT NULL DEFAULT '',
  version bigint NOT NULL CHECK (version >= 0),
  snapshot jsonb NOT NULL CHECK (jsonb_typeof(snapshot) = 'object'),
  updated_at bigint NOT NULL,
  group_id text GENERATED ALWAYS AS (CASE WHEN scope <> 'team' THEN parent_id END) STORED,
  run_id text GENERATED ALWAYS AS (CASE WHEN scope = 'team' THEN parent_id END) STORED,
  CHECK ((scope = 'work') = (item_id <> '')),
  PRIMARY KEY (wid,scope,parent_id,item_id),
  FOREIGN KEY (wid,group_id) REFERENCES app.native_groups(wid,id) ON DELETE CASCADE,
  FOREIGN KEY (wid,run_id) REFERENCES app.cli_team_runs(wid,id) ON DELETE CASCADE
);
CREATE INDEX board_group ON app.board_snapshots(wid,group_id) WHERE group_id IS NOT NULL;
CREATE INDEX board_team ON app.board_snapshots(wid,run_id) WHERE run_id IS NOT NULL;
-- Locate the few snapshots touched by a withdrawal or membership change
-- without loading every past conversation in the group.
CREATE INDEX board_sources ON app.board_snapshots USING gin
  (jsonb_path_query_array(snapshot, '$.entries[*].sources[*]')) WHERE group_id IS NOT NULL;
CREATE INDEX board_holders ON app.board_snapshots USING gin
  (jsonb_path_query_array(snapshot, '$.entries[*].entry.assigneeId')) WHERE group_id IS NOT NULL;
SELECT control.protect('app.board_snapshots'), control.guard('app.board_snapshots');

-- Existing runtime logins predate this table. New ones are granted app tables
-- by the normal provisioning path. Snapshot flushes must not emit state events.
DO $$
DECLARE runtime_role name;
BEGIN
  FOR runtime_role IN
    SELECT p.login FROM control.principal p JOIN pg_roles r
      ON r.oid=p.role_oid AND r.rolname=p.login WHERE p.purpose='runtime'
    UNION
    SELECT p.login FROM control.shared_principal p JOIN pg_roles r
      ON r.oid=p.role_oid AND r.rolname=p.login WHERE p.purpose='runtime'
  LOOP
    EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON app.board_snapshots TO %I',runtime_role);
  END LOOP;
END $$;
