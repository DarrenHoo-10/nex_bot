-- D23. Keep legacy JSON as text (request IDs, launch specs and result bytes).
CREATE TABLE app.cli_team_runs (
    wid uuid NOT NULL,
    id text NOT NULL,
    lead_key text NOT NULL,
    device_id text NOT NULL,
    title text NOT NULL,
    cwd text NOT NULL,
    limits_json text NOT NULL,
    status text NOT NULL CHECK (status IN ('active','paused','finished','cancelled')),
    limit_hit text,
    summary text,
    created_at bigint NOT NULL,
    updated_at bigint NOT NULL,
    finished_at bigint,
    legacy_seq bigint NOT NULL,
    PRIMARY KEY (wid, id),
    UNIQUE (wid, legacy_seq)
);
SELECT control.protect('app.cli_team_runs'), control.guard('app.cli_team_runs');
SELECT control.attach_legacy_seq('app.cli_team_runs','legacy_seq');
CREATE INDEX cli_team_runs_lead ON app.cli_team_runs(wid, lead_key, created_at DESC);
CREATE UNIQUE INDEX cli_team_runs_one_live ON app.cli_team_runs(wid, lead_key) WHERE status IN ('active','paused');

CREATE TABLE app.cli_team_workers (
    wid uuid NOT NULL,
    id text NOT NULL,
    run_id text NOT NULL,
    name text NOT NULL,
    engine text NOT NULL,
    device_id text NOT NULL,
    session_key text,
    workbench_id text,
    cwd text NOT NULL,
    base_ref text,
    role text,
    title text NOT NULL DEFAULT '',
    permissions text NOT NULL,
    model text,
    effort text,
    status text NOT NULL CHECK (status IN ('starting','active','stopped','failed')),
    created_at bigint NOT NULL,
    updated_at bigint NOT NULL,
    git_changes_json text,
    review_replaced_by text,
    progress_note text,
    progress_at bigint,
    legacy_seq bigint NOT NULL,
    PRIMARY KEY (wid, id),
    FOREIGN KEY (wid, run_id) REFERENCES app.cli_team_runs(wid, id) DEFERRABLE INITIALLY DEFERRED,
    UNIQUE (wid, run_id, name),
    FOREIGN KEY (wid, review_replaced_by) REFERENCES app.cli_team_workers(wid, id) DEFERRABLE INITIALLY DEFERRED,
    UNIQUE (wid, legacy_seq)
);
SELECT control.protect('app.cli_team_workers'), control.guard('app.cli_team_workers');
SELECT control.attach_legacy_seq('app.cli_team_workers','legacy_seq');
CREATE INDEX cli_team_workers_session ON app.cli_team_workers(wid, session_key);
CREATE INDEX cli_team_workers_run ON app.cli_team_workers(wid, run_id, created_at);

CREATE TABLE app.cli_team_tasks (
    wid uuid NOT NULL,
    id text NOT NULL,
    run_id text NOT NULL,
    worker_id text,
    role text,
    title text NOT NULL,
    spec text NOT NULL,
    launch_json text,
    after_json text NOT NULL DEFAULT '[]',
    status text NOT NULL CHECK (status IN ('waiting','ready','running','succeeded','failed','blocked','cancelled')),
    rounds bigint NOT NULL DEFAULT 0,
    result text,
    created_at bigint NOT NULL,
    updated_at bigint NOT NULL,
    legacy_seq bigint NOT NULL,
    PRIMARY KEY (wid, id),
    FOREIGN KEY (wid, run_id) REFERENCES app.cli_team_runs(wid, id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY (wid, worker_id) REFERENCES app.cli_team_workers(wid, id) DEFERRABLE INITIALLY DEFERRED,
    UNIQUE (wid, legacy_seq)
);
SELECT control.protect('app.cli_team_tasks'), control.guard('app.cli_team_tasks');
SELECT control.attach_legacy_seq('app.cli_team_tasks','legacy_seq');
CREATE INDEX cli_team_tasks_run ON app.cli_team_tasks(wid, run_id, created_at);

CREATE TABLE app.cli_team_dispatches (
    wid uuid NOT NULL,
    id text NOT NULL,
    task_id text NOT NULL,
    worker_id text NOT NULL,
    start_op_id text,
    retry_of text,
    failures bigint NOT NULL DEFAULT 0,
    status text NOT NULL CHECK (status IN ('starting','running','reported','failed','stopped','unknown')),
    nudged_turn bigint,
    last_action_turn bigint,
    created_at bigint NOT NULL,
    updated_at bigint NOT NULL,
    settled_at bigint,
    followup_spec text,
    review_result text,
    legacy_seq bigint NOT NULL,
    PRIMARY KEY (wid, id),
    FOREIGN KEY (wid, task_id) REFERENCES app.cli_team_tasks(wid, id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY (wid, worker_id) REFERENCES app.cli_team_workers(wid, id) DEFERRABLE INITIALLY DEFERRED,
    UNIQUE (wid, legacy_seq)
);
SELECT control.protect('app.cli_team_dispatches'), control.guard('app.cli_team_dispatches');
SELECT control.attach_legacy_seq('app.cli_team_dispatches','legacy_seq');
CREATE INDEX cli_team_dispatches_worker ON app.cli_team_dispatches(wid, worker_id, created_at DESC);
CREATE INDEX cli_team_dispatches_task ON app.cli_team_dispatches(wid, task_id, created_at DESC);

CREATE TABLE app.cli_team_mail (
    wid uuid NOT NULL,
    id text NOT NULL,
    run_id text NOT NULL,
    seq bigint NOT NULL,
    sender text NOT NULL,
    recipient text NOT NULL,
    type text NOT NULL CHECK (type IN ('task','report','question','answer','escalation','message','notice')),
    subject text NOT NULL,
    body text NOT NULL,
    payload_json text,
    status text NOT NULL CHECK (status IN ('pending','queued','delivered','read','held')),
    hold_reason text,
    outbox_id text,
    reply_to text,
    created_at bigint NOT NULL,
    delivered_at bigint,
    read_at bigint,
    delivery_request_id text,
    PRIMARY KEY (wid, id),
    FOREIGN KEY (wid, run_id) REFERENCES app.cli_team_runs(wid, id) DEFERRABLE INITIALLY DEFERRED,
    UNIQUE (wid, run_id, seq)
);
SELECT control.protect('app.cli_team_mail'), control.guard('app.cli_team_mail');
CREATE INDEX cli_team_mail_pending ON app.cli_team_mail(wid, status, created_at);
CREATE INDEX cli_team_mail_recipient ON app.cli_team_mail(wid, run_id, recipient, seq);
CREATE INDEX cli_team_mail_delivery ON app.cli_team_mail(wid, delivery_request_id) WHERE delivery_request_id IS NOT NULL;

CREATE TABLE app.cli_team_settings (
    wid uuid NOT NULL,
    id bigint NOT NULL CHECK (id = 1),
    settings_json text NOT NULL,
    updated_at bigint NOT NULL,
    PRIMARY KEY (wid, id)
);
SELECT control.protect('app.cli_team_settings'), control.guard('app.cli_team_settings');

CREATE TABLE app.cli_team_call_receipts (
    wid uuid NOT NULL,
    caller_key text NOT NULL,
    command text NOT NULL,
    request_id text NOT NULL,
    status text NOT NULL CHECK (status IN ('in_progress','done','unknown')),
    result_json text,
    created_at bigint NOT NULL,
    updated_at bigint NOT NULL,
    PRIMARY KEY (wid, caller_key, command, request_id)
);
SELECT control.protect('app.cli_team_call_receipts'), control.guard('app.cli_team_call_receipts');
CREATE INDEX cli_team_call_receipts_updated ON app.cli_team_call_receipts(wid, updated_at);

CREATE TABLE app.cli_dispatch_defaults (
    wid uuid NOT NULL,
    id bigint NOT NULL CHECK (id = 1),
    settings_json text NOT NULL,
    updated_at bigint NOT NULL,
    PRIMARY KEY (wid, id)
);
SELECT control.protect('app.cli_dispatch_defaults'), control.guard('app.cli_dispatch_defaults');

CREATE TABLE app.bot_cli_sessions (
    wid uuid NOT NULL,
    session_key text NOT NULL,
    workspace_id text NOT NULL,
    owner_user_id text NOT NULL,
    bot_id text NOT NULL,
    origin text NOT NULL CHECK (origin IN ('started','linked','assigned')),
    created_at bigint NOT NULL,
    PRIMARY KEY (wid, session_key)
);
SELECT control.protect('app.bot_cli_sessions'), control.guard('app.bot_cli_sessions');
CREATE INDEX bot_cli_sessions_bot ON app.bot_cli_sessions(wid, bot_id);

CREATE TABLE app.bot_cli_dispatches (
    wid uuid NOT NULL,
    id text NOT NULL,
    bot_id text NOT NULL,
    session_key text NOT NULL,
    conversation_id text,
    session_id text,
    title text NOT NULL,
    done_when_json text NOT NULL DEFAULT '[]',
    status text NOT NULL CHECK (status IN ('running','reviewing','accepted','needs_user','cancelled')),
    rework_count bigint NOT NULL DEFAULT 0 CHECK (rework_count BETWEEN 0 AND 2),
    after_turn bigint NOT NULL DEFAULT 0,
    base_turn bigint,
    base_ended_at bigint,
    prompt_hash text,
    sent_at bigint NOT NULL,
    result_turn bigint,
    result_reason text,
    result_error text,
    result_text text,
    question text,
    delivered_at bigint,
    delivery_task_id text,
    delivery_attempts bigint NOT NULL DEFAULT 0,
    created_at bigint NOT NULL,
    updated_at bigint NOT NULL,
    checks_json text NOT NULL DEFAULT '[]',
    team_runs_json text,
    git_base text,
    git_changes_json text,
    question_id text,
    options_json text,
    answered_id text,
    answer_text text,
    answer_at bigint,
    answer_ref text,
    relay_json text,
    result_at bigint,
    legacy_seq bigint NOT NULL,
    PRIMARY KEY (wid, id),
    UNIQUE (wid, legacy_seq)
);
SELECT control.protect('app.bot_cli_dispatches'), control.guard('app.bot_cli_dispatches');
SELECT control.attach_legacy_seq('app.bot_cli_dispatches','legacy_seq');
CREATE UNIQUE INDEX bot_cli_dispatches_active ON app.bot_cli_dispatches(wid, session_key) WHERE status IN ('running','reviewing');
CREATE INDEX bot_cli_dispatches_bot ON app.bot_cli_dispatches(wid, bot_id,status);
CREATE INDEX bot_cli_dispatches_session ON app.bot_cli_dispatches(wid, session_key,created_at);
CREATE INDEX bot_dispatch_open ON app.bot_cli_dispatches(wid, updated_at) WHERE status IN ('running','reviewing','needs_user');
CREATE INDEX bot_dispatch_ended ON app.bot_cli_dispatches(wid, updated_at) WHERE status IN ('accepted','cancelled');
CREATE INDEX bot_dispatch_bot_ended ON app.bot_cli_dispatches(wid, bot_id,updated_at) WHERE status IN ('accepted','cancelled');

CREATE TABLE app.cli_team_reviews (
    wid uuid NOT NULL,
    run_id text NOT NULL,
    implementer text NOT NULL,
    reviewer text NOT NULL,
    phase text NOT NULL CHECK (phase IN ('waiting','implementing','reviewing','fixing','accepted','needs_decision','failed','cancelled')),
    round bigint NOT NULL DEFAULT 0,
    max_rounds bigint NOT NULL,
    extensions bigint NOT NULL DEFAULT 0 CHECK (extensions BETWEEN 0 AND 2),
    action text CHECK (action IN ('baseline','review','recheck','fix')),
    implementer_inputs bigint NOT NULL DEFAULT 0,
    decision_id text,
    pending_phase text CHECK (pending_phase IN ('waiting','implementing','fixing')),
    decision_kind text CHECK (decision_kind IN ('fail','error')),
    decision_reason text,
    decision_version_json text,
    version_json text,
    stalled_at bigint,
    updated_at bigint NOT NULL,
    PRIMARY KEY (wid, implementer),
    FOREIGN KEY (wid, run_id) REFERENCES app.cli_team_runs(wid, id) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY (wid, implementer) REFERENCES app.cli_team_workers(wid, id) DEFERRABLE INITIALLY DEFERRED,
    UNIQUE (wid, reviewer),
    FOREIGN KEY (wid, reviewer) REFERENCES app.cli_team_workers(wid, id) DEFERRABLE INITIALLY DEFERRED
);
SELECT control.protect('app.cli_team_reviews'), control.guard('app.cli_team_reviews');
CREATE INDEX cli_team_reviews_run ON app.cli_team_reviews(wid, run_id,phase);

CREATE INDEX team_dispatch_recovery ON app.cli_team_dispatches(wid, updated_at,legacy_seq)
  WHERE status IN ('starting','unknown');
CREATE INDEX team_worker_task ON app.cli_team_tasks(wid, worker_id,legacy_seq DESC);
CREATE INDEX team_dependencies ON app.cli_team_tasks(wid, updated_at,legacy_seq)
  WHERE status IN ('waiting','ready');
CREATE INDEX team_live ON app.cli_team_runs(wid,updated_at,legacy_seq)
  WHERE status IN ('active','paused');
CREATE INDEX team_review_recovery ON app.cli_team_reviews(wid,updated_at,implementer)
  WHERE phase NOT IN ('cancelled','accepted','failed');
CREATE INDEX team_running_call ON app.cli_team_call_receipts(wid,created_at,caller_key,command,request_id)
  WHERE status='in_progress';

-- As in migration 105, NULL denotes a dispatch that predates explicit links.
CREATE FUNCTION app.bot_dispatch_team_run() RETURNS trigger LANGUAGE plpgsql
SET search_path=pg_catalog AS $$
BEGIN
  IF NOT app.importing(NEW.wid) THEN
    UPDATE app.bot_cli_dispatches SET team_runs_json=
      (coalesce(team_runs_json::jsonb,'[]') || jsonb_build_array(jsonb_build_object('id',NEW.id,'round',rework_count)))::text
      WHERE wid=NEW.wid AND session_key=NEW.lead_key AND status='running';
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER bot_dispatch_team_run AFTER INSERT ON app.cli_team_runs
  FOR EACH ROW EXECUTE FUNCTION app.bot_dispatch_team_run();
REVOKE EXECUTE ON FUNCTION app.bot_dispatch_team_run() FROM PUBLIC;

-- Integration: (wid,bot_id) on bot_cli_sessions and bot_cli_dispatches -> app.bots(wid,id).

SELECT control.register_bot_table('app.bot_cli_sessions','清理','D25 停止会话并解除绑定，不动共用目录');
SELECT control.register_bot_table('app.bot_cli_dispatches','清理','D23 停止委派并核对结果，结果不明的不重放');
