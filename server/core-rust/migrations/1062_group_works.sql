-- A handoff may reuse a root in another group. A root FK alone cannot
-- establish membership. Anchor each registration to a message in this group.
CREATE UNIQUE INDEX group_message_in_root ON app.group_messages(wid,group_id,root_id,seq);

CREATE TABLE app.group_works (
  wid uuid NOT NULL REFERENCES control.workspace,
  group_id text NOT NULL,
  id text NOT NULL CHECK (id <> ''),
  source_seq bigint NOT NULL,
  title text NOT NULL DEFAULT '',
  goal text NOT NULL DEFAULT '',
  status text NOT NULL DEFAULT 'active' CHECK (status IN ('active','waiting','completed','archived')),
  updated_at bigint NOT NULL,
  PRIMARY KEY (wid,group_id,id),
  FOREIGN KEY (wid,group_id) REFERENCES app.native_groups(wid,id) ON DELETE CASCADE,
  FOREIGN KEY (wid,group_id,id,source_seq)
    REFERENCES app.group_messages(wid,group_id,root_id,seq) ON DELETE CASCADE
);
CREATE INDEX group_works_recent ON app.group_works(wid,group_id,updated_at DESC,id);

CREATE TABLE app.group_work_roots (
  wid uuid NOT NULL REFERENCES control.workspace,
  group_id text NOT NULL,
  root_id text NOT NULL,
  work_id text NOT NULL,
  source_seq bigint NOT NULL,
  PRIMARY KEY (wid,group_id,root_id),
  FOREIGN KEY (wid,group_id,work_id) REFERENCES app.group_works(wid,group_id,id) ON DELETE CASCADE,
  FOREIGN KEY (wid,group_id,root_id,source_seq)
    REFERENCES app.group_messages(wid,group_id,root_id,seq) ON DELETE CASCADE
);
CREATE INDEX group_work_turns ON app.group_work_roots(wid,group_id,work_id,root_id);
CREATE INDEX group_work_deliveries ON app.group_deliveries(wid,group_id,root_id)
  WHERE status IN ('waiting','queued','running');
CREATE INDEX group_work_tasks ON app.group_task_origins(wid,group_id,root_id,task_id)
  WHERE execution=1;
-- Bound the legacy lookup before joining snapshots to work or message rows.
CREATE INDEX group_work_snapshots_recent ON app.board_snapshots(wid,parent_id,updated_at DESC,item_id)
  WHERE scope='work';

-- Leave 1009 snapshots in place. Read transactions can resolve old work
-- without a backfill or a write impersonating a workspace.
SELECT control.protect('app.group_works'), control.guard('app.group_works');
SELECT control.protect('app.group_work_roots'), control.guard('app.group_work_roots');
-- These are user-visible group edits. Background board flushes never touch them.
CREATE TRIGGER groups_state AFTER INSERT OR UPDATE OR DELETE ON app.group_works
  FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE TRIGGER groups_state AFTER INSERT OR UPDATE OR DELETE ON app.group_work_roots
  FOR EACH ROW EXECUTE FUNCTION app.state_event();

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
    EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON app.group_works, app.group_work_roots TO %I',runtime_role);
  END LOOP;
END $$;
