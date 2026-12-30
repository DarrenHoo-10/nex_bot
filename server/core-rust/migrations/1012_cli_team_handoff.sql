-- A2A phase one. PostgreSQL is the active Core schema. The legacy SQLite
-- importer can leave these additions absent because they are nullable/history-only.
ALTER TABLE app.cli_team_workers ADD COLUMN stop_json jsonb;
CREATE TABLE app.cli_team_handoffs (
    wid uuid NOT NULL,
    request_id text NOT NULL,
    run_id text NOT NULL,
    old_worker_id text NOT NULL,
    new_worker_id text NOT NULL,
    status text NOT NULL CHECK (status IN ('requested','stopping','launching','done','failed')),
    engine text NOT NULL,
    account_id text,
    model text,
    effort text,
    note text,
    failure text,
    stop_attempts integer NOT NULL DEFAULT 0,
    stop_confirmed_at bigint,
    gate_role text CHECK (gate_role IS NULL OR gate_role IN ('implementer','reviewer')),
    prev_gate_phase text,
    prev_gate_action text,
    prev_gate_pending_phase text,
    prev_gate_decision_id text,
    prev_gate_decision_kind text,
    prev_gate_decision_reason text,
    created_at bigint NOT NULL,
    updated_at bigint NOT NULL,
    PRIMARY KEY (wid, request_id)
);
CREATE UNIQUE INDEX cli_team_handoffs_open_old
    ON app.cli_team_handoffs(wid, run_id, old_worker_id)
    WHERE status <> 'failed';
CREATE INDEX cli_team_handoffs_run
    ON app.cli_team_handoffs(wid, run_id, status, created_at);
CREATE INDEX cli_team_handoffs_new
    ON app.cli_team_handoffs(wid, new_worker_id);
SELECT control.protect('app.cli_team_handoffs'), control.guard('app.cli_team_handoffs');
