-- One receipt per effect, even when offline mail is retried indefinitely.
-- Only the result digest is needed to distinguish replay from a different
-- response. No message body or device response is retained here.
CREATE TABLE app.cli_team_result_receipts (
    wid uuid NOT NULL,
    effect_key text NOT NULL,
    attempt_id uuid NOT NULL,
    observation_id uuid NOT NULL,
    result_hash bytea NOT NULL CHECK (octet_length(result_hash)=32),
    PRIMARY KEY (wid,effect_key),
    FOREIGN KEY (wid,effect_key) REFERENCES app.outbox(wid,effect_key) ON DELETE CASCADE
);
SELECT control.protect('app.cli_team_result_receipts'), control.guard('app.cli_team_result_receipts');
