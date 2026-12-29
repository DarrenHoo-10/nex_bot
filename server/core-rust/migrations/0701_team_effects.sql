-- Only unacknowledged envelopes live here. The public outbox holds opaque references.
CREATE TABLE app.cli_team_effects (
    wid uuid NOT NULL, effect_key text NOT NULL, operation text NOT NULL,
    run_id text, worker_id text, mail_id text, payload text NOT NULL,
    due_ms bigint NOT NULL, PRIMARY KEY(wid,effect_key)
);
SELECT control.protect('app.cli_team_effects'),control.guard('app.cli_team_effects');
CREATE INDEX team_effect_due ON app.cli_team_effects(wid,due_ms,effect_key);
CREATE INDEX team_effect_mail ON app.cli_team_effects(wid,mail_id);
CREATE INDEX team_effect_worker ON app.cli_team_effects(wid,worker_id);
