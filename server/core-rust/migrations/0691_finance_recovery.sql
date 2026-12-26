-- Preserve the one-use digest after an operator closes an indeterminate
-- exchange. Only a transport failure proven to precede dispatch is reusable.
ALTER TABLE control.finance_exchange
  DROP CONSTRAINT finance_exchange_state_check,
  ADD CHECK(state IN ('sending','sent','failed','unknown','closed','unsent')),
  ADD COLUMN closed_at bigint;

-- Group unresolved attempts independently of the projection digest or the
-- desired channel owner. Existing operation keys follow these same formats.
ALTER TABLE app.finance_receipts ADD COLUMN effect_object text GENERATED ALWAYS AS (
    CASE WHEN operation LIKE 'compact:%' THEN regexp_replace(operation, ':[^:]+$', '')
         WHEN operation LIKE 'channel:%' THEN regexp_replace(operation, ':[0-9]+:[^:]+$', '')
    END
) STORED;
CREATE INDEX finance_object_pending ON app.finance_receipts(wid,effect_object,created_at,attempt)
 WHERE state IN ('sending','unknown');
CREATE INDEX finance_old_renewals ON app.finance_receipts(wid,created_at)
 WHERE operation LIKE 'renew:%' AND state IN ('sending','unknown');

-- One immutable audit entry per abandoned attempt. No source text, upstream
-- response, delegation token or exchange code is copied into this table.
CREATE TABLE app.finance_closed (
    wid uuid REFERENCES control.workspace,
    attempt uuid NOT NULL,
    operation text NOT NULL,
    prior_state text NOT NULL CHECK(prior_state IN ('sending','unknown')),
    reason text NOT NULL CHECK(reason IN ('removed','restarted','cancelled','renewable','unsent')),
    closed_at bigint NOT NULL,
    PRIMARY KEY(wid,attempt)
);
SELECT control.protect('app.finance_closed'),control.guard('app.finance_closed');
CREATE TRIGGER finance_closed_state AFTER INSERT OR UPDATE OR DELETE ON app.finance_closed
 FOR EACH ROW EXECUTE FUNCTION app.state_event();
