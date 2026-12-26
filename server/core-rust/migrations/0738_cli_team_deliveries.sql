CREATE TABLE app.cli_team_deliveries(
 wid uuid NOT NULL REFERENCES control.workspace,
 operation text NOT NULL,
 source text NOT NULL,
 identity_json jsonb NOT NULL,
 op_id text,
 outbox_id text,
 done boolean NOT NULL,
 PRIMARY KEY(wid,operation,source)
);
SELECT control.protect('app.cli_team_deliveries'),control.guard('app.cli_team_deliveries');
CREATE INDEX cli_team_reply_op ON app.cli_team_deliveries(wid,op_id) WHERE op_id IS NOT NULL;
CREATE INDEX cli_team_reply_entry ON app.cli_team_deliveries(wid,outbox_id) WHERE outbox_id IS NOT NULL;
