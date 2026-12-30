-- A2A phase one. PostgreSQL is the active Core schema. The legacy SQLite
-- importer can leave these additions absent because they are nullable/history-only.
ALTER TABLE app.cli_team_workers ADD COLUMN stop_json jsonb;
ALTER TABLE app.cli_team_workers ADD COLUMN handoff_request_id text;
CREATE TABLE app.cli_team_handoffs (
    wid uuid NOT NULL,
    request_id text NOT NULL,
    run_id text NOT NULL,
    old_worker_id text NOT NULL,
    new_worker_id text NOT NULL,
    created_at bigint NOT NULL,
    PRIMARY KEY (wid, request_id),
    UNIQUE (wid, run_id, old_worker_id)
);
CREATE INDEX cli_team_handoffs_run ON app.cli_team_handoffs(wid, run_id, created_at);
SELECT control.protect('app.cli_team_handoffs'), control.guard('app.cli_team_handoffs');
