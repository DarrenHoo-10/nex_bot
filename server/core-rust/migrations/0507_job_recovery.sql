-- Reuse 0301's task_history (wid,conversation_id,created_at,legacy_seq)
-- for single-round lookups. Recovery needs only a one-time import scan.
CREATE INDEX tasks_job_backfill ON app.tasks(wid,legacy_seq) INCLUDE (id,conversation_id,status)
  WHERE ended_at IS NOT NULL;
CREATE INDEX job_waiters ON app.agent_job_reports(wid,waiting_for,job_id)
  WHERE state='blocked' AND waiting_for LIKE 'resource:%';
CREATE INDEX job_open_merge ON app.job_splits(wid,legacy_seq) WHERE merged_at IS NULL AND stopped_at IS NULL;
CREATE INDEX job_main_end ON app.job_splits(wid,conversation_id) WHERE merged_at IS NULL AND stopped_at IS NULL;
CREATE TABLE app.job_scan (
    wid uuid REFERENCES control.workspace, name text, cursor_seq bigint, complete boolean NOT NULL,
    PRIMARY KEY(wid,name)
);
CREATE TABLE app.job_pending (
    wid uuid REFERENCES control.workspace, task_id text, due_at bigint NOT NULL DEFAULT 0,
    reason text, PRIMARY KEY(wid,task_id)
);
CREATE INDEX job_pending_due ON app.job_pending(wid,due_at,task_id);
SELECT control.protect('app.job_pending'),control.guard('app.job_pending');
SELECT control.protect('app.job_scan'),control.guard('app.job_scan');
CREATE TRIGGER job_pending_state AFTER INSERT OR UPDATE OR DELETE ON app.job_pending FOR EACH ROW EXECUTE FUNCTION app.state_event();
CREATE TRIGGER job_scan_state AFTER INSERT OR UPDATE OR DELETE ON app.job_scan FOR EACH ROW EXECUTE FUNCTION app.state_event();

-- A crash between terminal state and reporting leaves a durable work item.
-- During import, parent/child load order is unspecified. The bounded bootstrap
-- scan runs once after cutover under the same workflow lock instead.
CREATE FUNCTION app.job_terminal() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT app.importing(NEW.wid) AND EXISTS(SELECT FROM app.agent_jobs j WHERE j.wid=NEW.wid AND j.conversation_id=NEW.conversation_id) THEN
        INSERT INTO app.job_pending(wid,task_id) VALUES(NEW.wid,NEW.id) ON CONFLICT DO NOTHING;
    END IF;
    RETURN NULL;
END $$;
CREATE TRIGGER job_terminal AFTER INSERT OR UPDATE OF ended_at ON app.tasks
FOR EACH ROW WHEN (NEW.ended_at IS NOT NULL) EXECUTE FUNCTION app.job_terminal();
CREATE TABLE app.job_issues(
    wid uuid REFERENCES control.workspace, kind text, object_id text, failed_at bigint NOT NULL,
    PRIMARY KEY(wid,kind,object_id)
);
SELECT control.protect('app.job_issues'),control.guard('app.job_issues');
CREATE TRIGGER job_issue_state AFTER INSERT OR UPDATE OR DELETE ON app.job_issues FOR EACH ROW EXECUTE FUNCTION app.state_event();
